//! Hermetic, sandboxed execution of target-repo CI workflow steps.
//!
//! Uses `bwrap` (`--unshare-net --unshare-pid --die-with-parent --clearenv`) on Linux when
//! available, with clean-environment fallback inside `<store>/worktree`.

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

fn run_step_hermetic(workdir: &Path, scratch: &Path, shell_cmd: &str, use_bwrap: bool) -> Result<(), String> {
    std::fs::create_dir_all(scratch).map_err(|err| format!("create {}: {err}", scratch.display()))?;
    let output = if use_bwrap && let Some(bwrap) = on_path("bwrap") {
        Command::new(bwrap)
            .args(build_bwrap_args(workdir, scratch, shell_cmd))
            .stdin(Stdio::null())
            .output()
            .map_err(|err| format!("spawn bwrap: {err}"))?
    } else {
        let path_env = std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".to_string());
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
            .map_err(|err| format!("spawn sh: {err}"))?
    };
    if output.status.success() {
        Ok(())
    } else {
        Err(format!("exited {}", output.status.code().unwrap_or(1)))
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
        match run_step_hermetic(workdir, &paths.root.join("tmp"), &step.command, use_bwrap) {
            Ok(()) => outcome.passed.push(label),
            Err(err) => outcome.blocking.push(format!("verify/hermetic-ci ({label}): {err}")),
        }
    }
    outcome
}
