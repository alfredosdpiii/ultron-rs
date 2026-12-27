//! Hermetic, sandboxed execution of target-repo CI workflow steps.
//!
//! Uses `bwrap` (`--unshare-net --unshare-pid --die-with-parent --clearenv`) on Linux when
//! available, with clean-environment fallback inside `<store>/worktree`.

use crate::StepResult;
use crate::repo_id::StorePaths;
use crate::tools::on_path;
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Default)]
pub struct HermeticCiOutcome {
    pub blocking: Vec<String>,
    pub passed: Vec<String>,
    pub not_checked: Vec<String>,
    pub sandbox_mode: Option<String>,
}

/// Build a `bwrap` argv that runs `shell_cmd` inside `workdir` with no network and a clean env. `scratch`, a
/// disk-backed directory, is `HOME` and `TMPDIR` and is bound over `/tmp` so the host's stays hidden.
pub fn build_bwrap_args(workdir: &Path, scratch: &Path, shell_cmd: &str) -> Vec<String> {
    let dir = workdir.to_string_lossy().to_string();
    let scratch = scratch.to_string_lossy().to_string();
    let path_env = std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".to_string());
    vec![
        "--ro-bind".to_string(),
        "/".to_string(),
        "/".to_string(),
        "--dev".to_string(),
        "/dev".to_string(),
        "--proc".to_string(),
        "/proc".to_string(),
        "--bind".to_string(),
        scratch.clone(),
        "/tmp".to_string(),
        "--bind".to_string(),
        scratch.clone(),
        scratch.clone(),
        "--bind".to_string(),
        dir.clone(),
        dir.clone(),
        "--chdir".to_string(),
        dir,
        "--unshare-net".to_string(),
        "--unshare-pid".to_string(),
        "--die-with-parent".to_string(),
        "--clearenv".to_string(),
        "--setenv".to_string(),
        "PATH".to_string(),
        path_env,
        "--setenv".to_string(),
        "HOME".to_string(),
        scratch.clone(),
        "--setenv".to_string(),
        "TMPDIR".to_string(),
        scratch,
        "--setenv".to_string(),
        "CI".to_string(),
        "true".to_string(),
        "--".to_string(),
        "sh".to_string(),
        "-c".to_string(),
        shell_cmd.to_string(),
    ]
}

/// Exit 127 is the shell's "command not found": the tool is missing from the sandbox, not failing on the code.
fn classify_exit(shell_cmd: &str, code: Option<i32>) -> StepResult {
    match code {
        Some(0) => StepResult::Passed,
        Some(127) => {
            let tool = shell_cmd.split_whitespace().next().unwrap_or(shell_cmd);
            StepResult::NotChecked(format!("{tool} not available in the sandbox"))
        }
        other => StepResult::Failed(format!("exited {}", other.unwrap_or(1))),
    }
}

const NETWORK_TOOLS: &[&str] = &["pip-audit"];

fn requires_network(shell_cmd: &str) -> Option<&str> {
    let tool = shell_cmd.split_whitespace().next()?;
    NETWORK_TOOLS.contains(&tool).then_some(tool)
}

/// Run `shell_cmd` in `workdir` with a clean env, isolating network and PIDs with `bwrap` when `use_bwrap` is true
/// and `bwrap` is on PATH.
pub fn run_step_hermetic(workdir: &Path, scratch: &Path, shell_cmd: &str, use_bwrap: bool) -> StepResult {
    if let Err(err) = std::fs::create_dir_all(scratch) {
        return StepResult::Failed(format!("create {}: {err}", scratch.display()));
    }
    let mut cmd = if use_bwrap && let Some(bwrap) = on_path("bwrap") {
        let mut cmd = Command::new(bwrap);
        cmd.args(build_bwrap_args(workdir, scratch, shell_cmd));
        cmd
    } else {
        let path_env = std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".to_string());
        let mut cmd = Command::new("sh");
        cmd.args(["-c", shell_cmd])
            .current_dir(workdir)
            .env_clear()
            .env("PATH", path_env)
            .env("HOME", scratch)
            .env("TMPDIR", scratch)
            .env("CI", "true");
        cmd
    };
    match cmd.stdin(Stdio::null()).output() {
        Ok(output) => classify_exit(shell_cmd, output.status.code()),
        Err(err) => StepResult::Failed(format!("spawn: {err}")),
    }
}

impl HermeticCiOutcome {
    fn record(&mut self, label: String, result: StepResult) {
        match result {
            StepResult::Passed => self.passed.push(label),
            StepResult::NotChecked(reason) => self.not_checked.push(format!("verify/hermetic-ci ({label}): {reason}")),
            StepResult::Failed(err) => self.blocking.push(format!("verify/hermetic-ci ({label}): {err}")),
        }
    }
}

/// Discover `.github/workflows/*.yml` steps via Loki and execute them hermetically.
pub fn run_hermetic_ci(repo_root: &Path, paths: &StorePaths) -> HermeticCiOutcome {
    let mut outcome = HermeticCiOutcome::default();
    let steps = loki::pre_pr::discover_workflow_steps(repo_root);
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
        let result = match requires_network(&step.command) {
            Some(tool) => StepResult::NotChecked(format!("{tool} requires network access (sandbox has no network)")),
            None => run_step_hermetic(workdir, &paths.root.join("tmp"), &step.command, use_bwrap),
        };
        outcome.record(label, result);
    }
    outcome
}
