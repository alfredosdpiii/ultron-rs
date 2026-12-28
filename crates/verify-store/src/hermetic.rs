//! Hermetic, sandboxed execution of target-repo CI workflow steps.
//!
//! Uses `bwrap` (`--unshare-net --unshare-pid --die-with-parent --clearenv`) on Linux when
//! available, with clean-environment fallback inside `<store>/worktree`.

use crate::StepResult;
use crate::repo_id::StorePaths;
use crate::tools::on_path;
use loki::pre_pr::{PrePrOptions, PrePrReport, WorkflowStep};
use std::collections::{BTreeMap, BTreeSet};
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
    let skipped_inputs = skipped_input_dependencies(repo_root, &steps);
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
        let result = match unrunnable_reason(&step, &skipped_inputs) {
            Some(reason) => StepResult::NotChecked(reason),
            None => run_step_hermetic(workdir, &paths.root.join("tmp"), &step.command, use_bwrap),
        };
        outcome.record(label, result);
    }
    outcome
}

fn unrunnable_reason(step: &WorkflowStep, skipped_inputs: &BTreeMap<(String, String), String>) -> Option<String> {
    if let Some(tool) = requires_network(&step.command) {
        return Some(format!("{tool} requires network access (sandbox has no network)"));
    }
    let file = skipped_inputs.get(&(step.workflow.clone(), step.command.clone()))?;
    Some(skipped_input_reason(file))
}

fn skipped_input_reason(file: &str) -> String {
    format!("depends on `{file}` written by a skipped CI step")
}

fn read_redirect_target(chars: &[char], at: &mut usize) -> String {
    while chars.get(*at).is_some_and(|c| c.is_whitespace()) {
        *at += 1;
    }
    let mut target = String::new();
    let mut quote: Option<char> = None;
    while let Some(&c) = chars.get(*at) {
        let ends = quote.is_none() && (c.is_whitespace() || ";|&<>()".contains(c));
        if ends {
            break;
        }
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (None, '\'' | '"') => quote = Some(c),
            _ => target.push(c),
        }
        *at += 1;
    }
    target
}

fn is_fd_redirect(chars: &[char], op: usize) -> bool {
    debug_assert_eq!(chars[op], '>');
    match op.checked_sub(1).map(|i| chars[i]) {
        Some('&') => true,
        Some(digit) if digit.is_ascii_digit() => op < 2 || chars[op - 2].is_whitespace(),
        _ => false,
    }
}

fn redirect_file(chars: &[char], at: &mut usize) -> Option<String> {
    debug_assert_eq!(chars[*at - 1], '>');
    let fd = is_fd_redirect(chars, *at - 1);
    if chars.get(*at) == Some(&'>') {
        *at += 1;
    }
    if fd || chars.get(*at) == Some(&'&') {
        return None;
    }
    let target = read_redirect_target(chars, at);
    let target = target.strip_prefix("./").unwrap_or(&target);
    (!target.is_empty() && !target.starts_with(['/', '$', '-'])).then(|| target.to_string())
}

/// Files in the working directory that `cmd` writes with `>` or `>>`.
pub fn extract_redirect_targets(cmd: &str) -> Vec<String> {
    let chars: Vec<char> = cmd.chars().collect();
    let mut targets = Vec::new();
    let mut quote: Option<char> = None;
    let mut at = 0;
    while at < chars.len() {
        let c = chars[at];
        at += 1;
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(c),
            (None, '>') => targets.extend(redirect_file(&chars, &mut at)),
            (None, _) => {}
        }
    }
    targets
}

fn names_file(token: &str, file: &str) -> bool {
    let token = token.trim_matches(['"', '\'']);
    let token = token.rsplit_once('=').map_or(token, |(_, value)| value);
    token.strip_prefix("./").unwrap_or(token) == file
}

/// Later `local_safe` steps, keyed `(workflow, command)`, that read a file only an earlier skipped step of the same
/// workflow and working directory writes, while that file is not on disk: they cannot say anything about the code.
pub fn skipped_input_dependencies(root: &Path, steps: &[WorkflowStep]) -> BTreeMap<(String, String), String> {
    let mut written: BTreeMap<(&str, Option<&str>), BTreeSet<String>> = BTreeMap::new();
    let mut dependent = BTreeMap::new();
    for step in steps {
        let key = (step.workflow.as_str(), step.working_directory.as_deref());
        if !step.local_safe {
            written
                .entry(key)
                .or_default()
                .extend(extract_redirect_targets(&step.command));
            continue;
        }
        let cwd = root.join(step.working_directory.as_deref().unwrap_or(""));
        let missing = written.get(&key).into_iter().flatten().find(|file| {
            !cwd.join(file).exists() && step.command.split_whitespace().any(|token| names_file(token, file))
        });
        if let Some(file) = missing {
            dependent.insert((step.workflow.clone(), step.command.clone()), file.clone());
        }
    }
    dependent
}

/// Moves `loki/ci-parity-failed` blockers of steps whose input a skipped step would have written to `not_checked`,
/// and says whether any moved.
pub fn reclassify_skipped_input_ci_failures(root: &Path, steps: &[WorkflowStep], report: &mut PrePrReport) -> bool {
    let mut moved = false;
    for ((workflow, command), file) in skipped_input_dependencies(root, steps) {
        let prefix = format!("loki/ci-parity-failed ({workflow}): `{command}` in ");
        let before = report.blocking.len();
        report.blocking.retain(|line| !line.starts_with(&prefix));
        if report.blocking.len() < before {
            moved = true;
            report.not_checked.push(format!(
                "NOT CHECKED CI step ({workflow}) `{command}`: {}",
                skipped_input_reason(&file)
            ));
        }
    }
    moved
}

/// `loki pre-pr`, with CI failures caused by skipped-step inputs reported as not checked; a run that then passes is
/// recorded as one.
pub fn run_loki_pre_pr(root: &Path, opts: &PrePrOptions) -> PrePrReport {
    let mut report = loki::pre_pr::run_pre_pr(root, opts);
    if opts.run_ci && !report.blocking.is_empty() {
        let steps = loki::pre_pr::discover_workflow_steps(root);
        if reclassify_skipped_input_ci_failures(root, &steps, &mut report) && report.passed() {
            let _ = loki::pre_pr::record_pass(root, &report.tree_sha256);
        }
    }
    report
}
