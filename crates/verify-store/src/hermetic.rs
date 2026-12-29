//! Hermetic, sandboxed execution of target-repo CI workflow steps.
//!
//! Uses `bwrap` (`--unshare-net --unshare-pid --die-with-parent --clearenv`) on Linux when
//! available, with clean-environment fallback inside `<store>/worktree`.

use crate::StepResult;
use crate::repo_id::StorePaths;
use crate::tools::on_path;
use loki::pre_pr::{PrePrOptions, PrePrReport, WorkflowStep};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Default)]
pub struct HermeticCiOutcome {
    pub blocking: Vec<String>,
    pub passed: Vec<String>,
    pub not_checked: Vec<String>,
    pub sandbox_mode: Option<String>,
}

const PYTHON_VENV_TOOLS: [&str; 4] = ["pytest", "ruff", "mypy", "pip-audit"];

fn default_path() -> String {
    std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".to_string())
}

/// Build a `bwrap` argv that runs `shell_cmd` inside `workdir` with no network and a clean env. `scratch`, a
/// disk-backed directory, is `HOME` and `TMPDIR` and is bound over `/tmp` so the host's stays hidden.
pub fn build_bwrap_args(workdir: &Path, scratch: &Path, shell_cmd: &str) -> Vec<String> {
    build_bwrap_args_in(workdir, workdir, scratch, &default_path(), shell_cmd)
}

/// Like [`build_bwrap_args`], but binds `bind_root` writable and starts in `chdir` with `path_env` as `PATH`.
pub fn build_bwrap_args_in(
    bind_root: &Path,
    chdir: &Path,
    scratch: &Path,
    path_env: &str,
    shell_cmd: &str,
) -> Vec<String> {
    let dir = bind_root.to_string_lossy().to_string();
    let chdir = chdir.to_string_lossy().to_string();
    let scratch = scratch.to_string_lossy().to_string();
    let mut args: Vec<String> = ["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--bind"]
        .map(String::from)
        .into();
    args.extend([
        scratch.clone(),
        "/tmp".into(),
        "--bind".into(),
        scratch.clone(),
        scratch.clone(),
    ]);
    args.extend(["--bind".into(), dir.clone(), dir, "--chdir".into(), chdir]);
    args.extend(
        [
            "--unshare-net",
            "--unshare-pid",
            "--die-with-parent",
            "--clearenv",
            "--setenv",
            "PATH",
        ]
        .map(String::from),
    );
    args.extend([path_env.to_string(), "--setenv".into(), "HOME".into(), scratch.clone()]);
    args.extend([
        "--setenv".into(),
        "TMPDIR".into(),
        scratch,
        "--setenv".into(),
        "CI".into(),
        "true".into(),
    ]);
    args.extend(["--", "sh", "-c"].map(String::from));
    args.push(shell_cmd.to_string());
    args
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
    run_step_hermetic_in(workdir, workdir, scratch, &default_path(), shell_cmd, use_bwrap)
}

/// Like [`run_step_hermetic`], but binds `bind_root` writable, starts in `cwd` and uses `path_env` as `PATH`.
fn run_step_hermetic_in(
    bind_root: &Path,
    cwd: &Path,
    scratch: &Path,
    path_env: &str,
    shell_cmd: &str,
    use_bwrap: bool,
) -> StepResult {
    if let Err(err) = std::fs::create_dir_all(scratch) {
        return StepResult::Failed(format!("create {}: {err}", scratch.display()));
    }
    let mut cmd = if use_bwrap && let Some(bwrap) = on_path("bwrap") {
        let mut cmd = Command::new(bwrap);
        cmd.args(build_bwrap_args_in(bind_root, cwd, scratch, path_env, shell_cmd));
        cmd
    } else {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", shell_cmd])
            .current_dir(cwd)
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

/// Resolves a workflow `working-directory` to an existing directory inside `root`.
fn step_dir(root: &Path, working_directory: Option<&str>) -> Result<PathBuf, String> {
    let Some(wd) = working_directory else {
        return Ok(root.to_path_buf());
    };
    if wd.contains("${{") {
        return Err(format!("working-directory `{wd}` is an Actions expression"));
    }
    let outside = || format!("working-directory `{wd}` is outside the repository");
    if !Path::new(wd)
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(outside());
    }
    let Ok(dir) = root.join(wd).canonicalize() else {
        return Err(format!("working-directory `{wd}` does not exist"));
    };
    match root.canonicalize() {
        Ok(real_root) if dir.starts_with(&real_root) => Ok(dir),
        _ => Err(outside()),
    }
}

/// The main checkout of a linked git worktree, read from its `.git` file; `None` for a main checkout.
fn main_worktree_root(root: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(root.join(".git")).ok()?;
    let gitdir_raw = text.lines().next()?.trim().strip_prefix("gitdir:")?.trim();
    let gitdir = root.join(gitdir_raw);
    let common_raw = std::fs::read_to_string(gitdir.join("commondir")).ok()?;
    let common_dir = gitdir.join(common_raw.trim());
    let main_root = common_dir.canonicalize().ok()?.parent()?.to_path_buf();
    (main_root != root.canonicalize().ok()?).then_some(main_root)
}

/// Directories under `real_root` that the path arguments in `argv[1..]` sit in, most specific first.
fn argument_ancestors(real_root: &Path, cwd: &Path, argv: &[&str]) -> Vec<PathBuf> {
    let mut rels = Vec::new();
    for arg in argv.iter().skip(1).filter(|a| !a.is_empty() && !a.starts_with('-')) {
        let Ok(target) = cwd.join(arg).canonicalize() else {
            continue;
        };
        let start = if target.is_dir() {
            Some(target.as_path())
        } else {
            target.parent()
        };
        for ancestor in start.into_iter().flat_map(Path::ancestors) {
            let Ok(rel) = ancestor.strip_prefix(real_root) else {
                break;
            };
            if !rel.as_os_str().is_empty() {
                rels.push(rel.to_path_buf());
            }
        }
    }
    rels
}

/// Project-local directories holding the step's tool, nearest first: the step dir, then each root, each also
/// mirrored into the main checkout of a linked worktree.
fn local_bin_dirs(roots: &[&Path], cwd: &Path, argv: &[&str], tool: &str) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for root in roots {
        let Ok(real_root) = root.canonicalize() else { continue };
        let mut rels = argument_ancestors(&real_root, cwd, argv);
        rels.extend(cwd.strip_prefix(&real_root).ok().map(Path::to_path_buf));
        rels.push(PathBuf::new());
        let mut bases = vec![(*root).to_path_buf()];
        bases.extend(main_worktree_root(root));
        for base in bases {
            for rel in &rels {
                let dir = base.join(rel);
                if !dirs.contains(&dir) {
                    dirs.push(dir);
                }
            }
        }
    }
    let mut bins = Vec::new();
    for dir in dirs {
        if PYTHON_VENV_TOOLS.contains(&tool) {
            for venv in [".venv", "venv"] {
                bins.push(dir.join(venv).join("bin"));
            }
        }
        bins.push(dir.join("node_modules").join(".bin"));
    }
    bins
}

fn npm_script_name<'a>(argv: &[&'a str]) -> Option<&'a str> {
    if argv.first() != Some(&"npm") {
        return None;
    }
    match argv.get(1) {
        Some(&("test" | "t")) => Some("test"),
        Some(&"run") => argv.get(2).copied().filter(|s| !s.is_empty() && !s.starts_with('-')),
        _ => None,
    }
}

fn has_npm_script(dir: &Path, script: &str) -> bool {
    let Ok(raw) = std::fs::read_to_string(dir.join("package.json")) else {
        return false;
    };
    let Ok(pkg) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    pkg.get("scripts")
        .and_then(|s| s.get(script))
        .and_then(serde_json::Value::as_str)
        .is_some_and(|cmd| !cmd.trim().is_empty() && (script != "test" || !cmd.contains("no test specified")))
}

fn version_matches(output: &str, expected: &str) -> bool {
    output.split_whitespace().any(|tok| {
        let trimmed = tok.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.');
        trimmed == expected || trimmed.strip_prefix('v') == Some(expected)
    })
}

/// `Some(reason)` when CI pinned `tool==expected` and the tool that would run reports another version.
fn pin_mismatch(tool: &str, expected: &str, cwd: &Path, path_env: &str) -> Option<String> {
    let out = Command::new(tool)
        .arg("--version")
        .current_dir(cwd)
        .env("PATH", path_env)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if version_matches(&text, expected) {
        return None;
    }
    let actual = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("unknown").trim();
    Some(format!("CI pins {tool}=={expected}, local tool reports `{actual}`"))
}

/// The sandbox `PATH` for a step, or why it cannot be checked here.
fn prepare_step(workdir: &Path, repo_root: &Path, cwd: &Path, step: &WorkflowStep) -> Result<String, String> {
    let argv: Vec<&str> = step.command.split_whitespace().collect();
    let Some(&tool) = argv.first() else {
        return Ok(default_path());
    };
    let dir_label = step.working_directory.as_deref().unwrap_or(".");
    if matches!(tool, "npm" | "npx") && !cwd.join("node_modules").is_dir() {
        return Err(format!(
            "{dir_label}/node_modules is absent and the sandbox has no network to install it"
        ));
    }
    if let Some(script) = npm_script_name(&argv)
        && !has_npm_script(cwd, script)
    {
        return Err(format!("{dir_label}/package.json has no `{script}` script"));
    }
    let roots = [workdir, repo_root];
    let local = local_bin_dirs(&roots, cwd, &argv, tool)
        .into_iter()
        .find(|dir| dir.join(tool).is_file());
    let path_env = std::env::join_paths(local.into_iter().chain(std::env::split_paths(&default_path())))
        .map_or_else(|_| default_path(), |p| p.to_string_lossy().into_owned());
    match step
        .pinned_version
        .as_deref()
        .and_then(|expected| pin_mismatch(tool, expected, cwd, &path_env))
    {
        Some(why) => Err(why),
        None => Ok(path_env),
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
    let scratch = paths.root.join("tmp");
    for step in steps.into_iter().filter(|step| step.local_safe) {
        let label = format!("{}:{}", step.workflow, step.command);
        let result = match unrunnable_reason(&step, &skipped_inputs) {
            Some(reason) => StepResult::NotChecked(reason),
            None => run_prepared_step(workdir, repo_root, &scratch, &step, use_bwrap),
        };
        outcome.record(label, result);
    }
    outcome
}

fn run_prepared_step(
    workdir: &Path,
    repo_root: &Path,
    scratch: &Path,
    step: &WorkflowStep,
    use_bwrap: bool,
) -> StepResult {
    let cwd = match step_dir(workdir, step.working_directory.as_deref()) {
        Ok(cwd) => cwd,
        Err(why) => return StepResult::NotChecked(why),
    };
    match prepare_step(workdir, repo_root, &cwd, step) {
        Ok(path_env) => run_step_hermetic_in(workdir, &cwd, scratch, &path_env, &step.command, use_bwrap),
        Err(why) => StepResult::NotChecked(why),
    }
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
