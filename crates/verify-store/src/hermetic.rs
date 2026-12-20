//! Hermetic, sandboxed execution of target-repo CI workflow steps.
//!
//! Uses `bwrap` (`--unshare-net --unshare-pid --die-with-parent --clearenv`) on Linux when
//! available, with clean-environment fallback inside `<store>/worktree`.

use crate::repo_id::StorePaths;
use crate::tools::on_path;
use std::path::{Path, PathBuf};
use proc_shim::command::{Command, Output, Stdio};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowStep {
    pub workflow: String,
    pub command: String,
    pub local_safe: bool,
}

#[derive(Debug, Clone, Default)]
pub struct HermeticCiOutcome {
    pub blocking: Vec<String>,
    pub passed: Vec<String>,
    pub not_checked: Vec<String>,
    pub sandbox_mode: Option<String>,
}

const UNSAFE_PATTERNS: &[&str] = &[
    "${{",
    "docker push",
    "npm publish",
    "cargo publish",
    "gh release",
    "git push",
    "kubectl apply",
    "terraform apply",
];

fn is_local_safe_command(command: &str) -> bool {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    !UNSAFE_PATTERNS.iter().any(|pattern| lower.contains(pattern))
}

fn leading_indent(line: &str) -> usize {
    line.bytes().take_while(|byte| *byte == b' ' || *byte == b'\t').count()
}

fn collect_block_command(lines: &[&str], idx: &mut usize, base_indent: usize) -> String {
    let mut block_lines = Vec::new();
    while *idx < lines.len() {
        let candidate = lines[*idx];
        if candidate.trim().is_empty() {
            *idx += 1;
            continue;
        }
        if leading_indent(candidate) <= base_indent {
            break;
        }
        block_lines.push(candidate.trim());
        *idx += 1;
    }
    block_lines.join("\n")
}

fn parse_workflow_run_steps(workflow_name: &str, content: &str) -> Vec<WorkflowStep> {
    let mut steps = Vec::new();
    let lines: Vec<&str> = content.lines().collect();
    let mut idx = 0;

    while idx < lines.len() {
        let line = lines[idx];
        let trimmed = line.trim();
        let after_dash = trimmed.strip_prefix("- ").map(str::trim).unwrap_or(trimmed);
        let Some(rest) = after_dash.strip_prefix("run:") else {
            idx += 1;
            continue;
        };

        let value = rest.trim();
        let is_block = matches!(value, "|" | "|-" | "|+" | ">" | ">-" | ">+");
        idx += 1;

        let command = if is_block {
            collect_block_command(&lines, &mut idx, leading_indent(line))
        } else {
            value.trim_matches('"').trim_matches('\'').to_string()
        };

        let trimmed_cmd = command.trim();
        if !trimmed_cmd.is_empty() {
            steps.push(WorkflowStep {
                workflow: workflow_name.to_string(),
                command: trimmed_cmd.to_string(),
                local_safe: is_local_safe_command(trimmed_cmd),
            });
        }
    }
    steps
}

/// Discover `run:` steps declared in `.github/workflows/*.{yml,yaml}`.
pub fn discover_workflow_steps(repo_root: &Path) -> Vec<WorkflowStep> {
    let workflows_dir = repo_root.join(".github").join("workflows");
    let Ok(entries) = std::fs::read_dir(&workflows_dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && matches!(
                    path.extension().and_then(|ext| ext.to_str()),
                    Some("yml" | "yaml")
                )
        })
        .collect();
    files.sort();

    let mut steps = Vec::new();
    for path in files {
        let Some(name) = path.file_name().and_then(|file_name| file_name.to_str()) else {
            continue;
        };
        if let Ok(content) = std::fs::read_to_string(&path) {
            steps.extend(parse_workflow_run_steps(name, &content));
        }
    }
    steps
}

fn push_args(args: &mut Vec<String>, items: &[&str]) {
    args.extend(items.iter().map(|item| (*item).to_string()));
}

/// Build a `bwrap` argv that runs `shell_cmd` inside `workdir` with no network and a clean env.
/// `scratch`, a disk-backed directory, is `HOME` and `TMPDIR` and is bound over `/tmp` so the host's stays hidden.
pub fn build_bwrap_args(workdir: &Path, scratch: &Path, shell_cmd: &str) -> Vec<String> {
    let dir = workdir.to_string_lossy().to_string();
    let scratch_dir = scratch.to_string_lossy().to_string();
    let path_env =
        std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".to_string());

    let mut args = Vec::with_capacity(34);
    push_args(&mut args, &["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc"]);
    push_args(&mut args, &["--bind", &scratch_dir, "/tmp"]);
    push_args(&mut args, &["--bind", &scratch_dir, &scratch_dir]);
    push_args(&mut args, &["--bind", &dir, &dir, "--chdir", &dir]);

    push_args(&mut args, &["--unshare-net", "--unshare-pid", "--die-with-parent", "--clearenv"]);
    push_args(&mut args, &["--setenv", "PATH", &path_env]);
    push_args(&mut args, &["--setenv", "HOME", &scratch_dir]);
    push_args(&mut args, &["--setenv", "TMPDIR", &scratch_dir]);
    push_args(&mut args, &["--setenv", "CI", "true"]);

    push_args(&mut args, &["--", "sh", "-c", shell_cmd]);
    args
}

fn run_step_clean_env(
    workdir: &Path,
    scratch: &Path,
    shell_cmd: &str,
) -> Result<Output, String> {
    let path_env =
        std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".to_string());

    Command::new("sh")
        .args(["-c", shell_cmd])
        .current_dir(workdir)
        .env_clear()
        .env("PATH", path_env)
        .env("HOME", scratch)
        .env("TMPDIR", scratch)
        .env("CI", "true")
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("spawn sh: {err}"))
}

fn run_step_hermetic(
    workdir: &Path,
    scratch: &Path,
    shell_cmd: &str,
    use_bwrap: bool,
) -> Result<(), String> {
    std::fs::create_dir_all(scratch)
        .map_err(|err| format!("create {}: {err}", scratch.display()))?;

    let output = if use_bwrap && let Some(bwrap) = on_path("bwrap") {
        Command::new(bwrap)
            .args(build_bwrap_args(workdir, scratch, shell_cmd))
            .stdin(Stdio::null())
            .output()
            .map_err(|err| format!("spawn bwrap: {err}"))?
    } else {
        run_step_clean_env(workdir, scratch, shell_cmd)?
    };

    if output.status.success() {
        Ok(())
    } else {
        Err(format!("exited {}", output.status.code().unwrap_or(1)))
    }
}

/// Discover `.github/workflows/*.yml` steps and execute local-safe ones hermetically.
pub fn run_hermetic_ci(repo_root: &Path, paths: &StorePaths) -> HermeticCiOutcome {
    let mut outcome = HermeticCiOutcome::default();
    let steps = discover_workflow_steps(repo_root);
    if steps.is_empty() {
        return outcome;
    }
    let use_bwrap = on_path("bwrap").is_some();
    outcome.sandbox_mode = Some(if use_bwrap {
        "bwrap-unshare-net".to_string()
    } else {
        "clean-env".to_string()
    });
    let workdir = if paths.worktree.join(".git").exists() {
        paths.worktree.as_path()
    } else {
        repo_root
    };
    for step in steps.into_iter().filter(|step| step.local_safe) {
        let label = format!("{}:{}", step.workflow, step.command);
        match run_step_hermetic(workdir, &paths.root.join("tmp"), &step.command, use_bwrap) {
            Ok(()) => outcome.passed.push(label),
            Err(err) => outcome
                .blocking
                .push(format!("verify/hermetic-ci ({label}): {err}")),
        }
    }
    outcome
}
