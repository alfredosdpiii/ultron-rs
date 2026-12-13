//! Diff-triggered Antithesis Bombadil UI property-based fuzzing runner (`browser` and `terminal`).

use crate::repo_id::StorePaths;
use crate::tools::{BOMBADIL, ResolvedCommand, resolve_tool};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum UiFuzzDriver {
    Browser,
    Terminal,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct UiFuzzManifest {
    #[serde(default)]
    pub target: Vec<UiFuzzTarget>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct UiFuzzTarget {
    pub name: String,
    pub driver: UiFuzzDriver,
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub spec: Option<String>,
    #[serde(default = "default_true")]
    pub headless: bool,
    #[serde(default = "default_true")]
    pub exit_on_violation: bool,
    #[serde(default)]
    pub time_limit: Option<String>,
    #[serde(default)]
    pub columns: Option<u16>,
    #[serde(default)]
    pub rows: Option<u16>,
    #[serde(default)]
    pub extra_args: Vec<String>,
    #[serde(default)]
    pub watch_prefixes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BombadilExitClass {
    Pass,
    Violation { summary: String },
    Error { exit_code: i32, summary: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiFuzzRunRecord {
    pub name: String,
    pub driver: UiFuzzDriver,
    pub status: String,
    pub exit_code: i32,
    pub summary: String,
    pub trace_path: String,
    pub reproduce_cmd: String,
    pub shrink_cmd: String,
    pub inspect_cmd: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct UiFuzzReport {
    pub blocking: Vec<String>,
    pub passed: Vec<String>,
    pub not_checked: Vec<String>,
    pub records: Vec<UiFuzzRunRecord>,
}

pub fn sanitize_target_name(name: &str) -> String {
    let mut slug = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            slug.push(ch.to_ascii_lowercase());
        } else {
            slug.push('-');
        }
    }
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        "target".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn trace_path_for(paths: &StorePaths, target_name: &str) -> PathBuf {
    paths
        .ui_fuzz_traces
        .join(format!("{}.bin", sanitize_target_name(target_name)))
}

pub fn shrunk_trace_path_for(paths: &StorePaths, target_name: &str) -> PathBuf {
    paths
        .ui_fuzz_traces
        .join(format!("{}.shrunk.bin", sanitize_target_name(target_name)))
}

pub fn target_matches_diff(target: &UiFuzzTarget, changed_files: &[String]) -> bool {
    if target.watch_prefixes.is_empty() {
        return true;
    }
    changed_files.iter().any(|changed| {
        target
            .watch_prefixes
            .iter()
            .any(|prefix| changed.starts_with(prefix.as_str()))
    })
}

fn summarize_output(stdout: &str, stderr: &str) -> String {
    let preferred = if stderr.trim().is_empty() { stdout } else { stderr };
    let line = preferred
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    const MAX_LEN: usize = 240;
    if line.len() <= MAX_LEN {
        line.to_string()
    } else {
        let mut end = MAX_LEN;
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &line[..end])
    }
}

fn combined_output(stdout: &str, stderr: &str) -> String {
    match (stdout.trim().is_empty(), stderr.trim().is_empty()) {
        (false, false) => format!("{}\n{}", stdout.trim_end(), stderr.trim_end()),
        (false, true) => stdout.trim_end().to_string(),
        (true, false) => stderr.trim_end().to_string(),
        (true, true) => String::new(),
    }
}

/// Bombadil v0.8.1 exit contract: 0 = pass, 2 = property violation, 1/other = error.
pub fn classify_bombadil_exit(exit_code: Option<i32>, stdout: &str, stderr: &str) -> BombadilExitClass {
    match exit_code {
        Some(0) => BombadilExitClass::Pass,
        Some(2) => {
            let summary = summarize_output(stdout, stderr);
            BombadilExitClass::Violation {
                summary: if summary.is_empty() {
                    "property violation".to_string()
                } else {
                    summary
                },
            }
        }
        other => {
            let code = other.unwrap_or(1);
            let summary = summarize_output(stdout, stderr);
            BombadilExitClass::Error {
                exit_code: code,
                summary: if summary.is_empty() {
                    format!("bombadil exited with code {code}")
                } else {
                    summary
                },
            }
        }
    }
}

fn resolve_spec_path(paths: &StorePaths, raw: &str) -> PathBuf {
    let candidate = Path::new(raw);
    if candidate.is_absolute() {
        return candidate.to_path_buf();
    }
    let under_root = paths.ui_fuzz.join(candidate);
    if under_root.exists() {
        return under_root;
    }
    let under_specs = paths.ui_fuzz_specs.join(candidate);
    if under_specs.exists() {
        return under_specs;
    }
    under_root
}

fn push_terminal_common_args(args: &mut Vec<String>, target: &UiFuzzTarget, paths: &StorePaths) -> Result<(), String> {
    if target.command.is_empty() {
        return Err(format!(
            "ui-fuzz target '{}' (terminal) requires non-empty `command`",
            target.name
        ));
    }
    if let Some(spec) = &target.spec {
        args.push("--specification".to_string());
        args.push(resolve_spec_path(paths, spec).display().to_string());
    }
    if let Some(cols) = target.columns {
        args.push("--columns".to_string());
        args.push(cols.to_string());
    }
    if let Some(rows) = target.rows {
        args.push("--rows".to_string());
        args.push(rows.to_string());
    }
    args.extend(target.extra_args.iter().cloned());
    args.push("--".to_string());
    args.extend(target.command.iter().cloned());
    Ok(())
}

fn push_browser_tail_args(args: &mut Vec<String>, target: &UiFuzzTarget, paths: &StorePaths) -> Result<(), String> {
    let origin = target
        .origin
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("ui-fuzz target '{}' (browser) requires non-empty `origin`", target.name))?;
    args.extend(target.extra_args.iter().cloned());
    args.push(origin.to_string());
    if let Some(spec) = &target.spec {
        args.push(resolve_spec_path(paths, spec).display().to_string());
    }
    Ok(())
}

pub fn build_test_args(
    target: &UiFuzzTarget,
    paths: &StorePaths,
    trace_path: &Path,
    reproduce: Option<&Path>,
) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    match target.driver {
        UiFuzzDriver::Browser => {
            args.push("browser".to_string());
            args.push("test".to_string());
            if target.headless {
                args.push("--headless".to_string());
            }
        }
        UiFuzzDriver::Terminal => {
            args.push("terminal".to_string());
            args.push("test".to_string());
        }
    }
    if target.exit_on_violation {
        args.push("--exit-on-violation".to_string());
    }
    if let Some(limit) = target.time_limit.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--time-limit".to_string());
        args.push(limit.to_string());
    }
    if let Some(repro) = reproduce {
        args.push("--reproduce".to_string());
        args.push(repro.display().to_string());
    } else {
        args.push("--output-path".to_string());
        args.push(trace_path.display().to_string());
        args.push("--output-path-overwrite".to_string());
    }
    match target.driver {
        UiFuzzDriver::Browser => push_browser_tail_args(&mut args, target, paths)?,
        UiFuzzDriver::Terminal => push_terminal_common_args(&mut args, target, paths)?,
    }
    Ok(args)
}

pub fn build_shrink_args(
    target: &UiFuzzTarget,
    paths: &StorePaths,
    trace_path: &Path,
    output_path: &Path,
) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    match target.driver {
        UiFuzzDriver::Browser => {
            args.push("browser".to_string());
            args.push("shrink".to_string());
            if target.headless {
                args.push("--headless".to_string());
            }
        }
        UiFuzzDriver::Terminal => {
            args.push("terminal".to_string());
            args.push("shrink".to_string());
        }
    }
    args.push("--trace".to_string());
    args.push(trace_path.display().to_string());
    args.push("--output-path".to_string());
    args.push(output_path.display().to_string());
    args.push("--output-path-overwrite".to_string());
    match target.driver {
        UiFuzzDriver::Browser => push_browser_tail_args(&mut args, target, paths)?,
        UiFuzzDriver::Terminal => push_terminal_common_args(&mut args, target, paths)?,
    }
    Ok(args)
}

fn format_shell_cmd(args: &[String]) -> String {
    let mut parts = Vec::with_capacity(args.len() + 1);
    parts.push("bombadil".to_string());
    for arg in args {
        if arg.is_empty()
            || arg
                .bytes()
                .any(|b| !(b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/' | b':' | b'=')))
        {
            parts.push(format!("'{}'", arg.replace('\'', "'\\''")));
        } else {
            parts.push(arg.clone());
        }
    }
    parts.join(" ")
}

fn inspect_command(driver: UiFuzzDriver, trace_path: &Path) -> String {
    let trace_arg = trace_path.display().to_string();
    match driver {
        UiFuzzDriver::Browser => format_shell_cmd(&["browser".to_string(), "inspect".to_string(), trace_arg]),
        UiFuzzDriver::Terminal => format_shell_cmd(&["trace".to_string(), "--screen".to_string(), trace_arg]),
    }
}

fn load_manifest(paths: &StorePaths) -> Result<Option<UiFuzzManifest>, String> {
    if !paths.ui_fuzz_manifest.is_file() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(&paths.ui_fuzz_manifest)
        .map_err(|err| format!("read {}: {err}", paths.ui_fuzz_manifest.display()))?;
    let manifest: UiFuzzManifest =
        toml::from_str(&raw).map_err(|err| format!("invalid {}: {err}", paths.ui_fuzz_manifest.display()))?;
    Ok(Some(manifest))
}

fn find_target<'a>(manifest: &'a UiFuzzManifest, target_name: &str) -> Result<&'a UiFuzzTarget, String> {
    manifest
        .target
        .iter()
        .find(|t| t.name == target_name)
        .ok_or_else(|| format!("ui-fuzz target '{target_name}' not found in manifest"))
}

struct TargetCommands {
    trace_path: PathBuf,
    reproduce: String,
    shrink: String,
    inspect: String,
}

fn build_target_commands(target: &UiFuzzTarget, paths: &StorePaths) -> TargetCommands {
    let trace_path = trace_path_for(paths, &target.name);
    let shrunk_path = shrunk_trace_path_for(paths, &target.name);
    let reproduce =
        build_test_args(target, paths, &trace_path, Some(&trace_path)).map_or_default(|a| format_shell_cmd(&a));
    let shrink = build_shrink_args(target, paths, &trace_path, &shrunk_path).map_or_default(|a| format_shell_cmd(&a));
    let inspect = inspect_command(target.driver, &trace_path);
    TargetCommands {
        trace_path,
        reproduce,
        shrink,
        inspect,
    }
}

fn run_single_target(
    cmd: &ResolvedCommand,
    repo_root: &Path,
    paths: &StorePaths,
    target: &UiFuzzTarget,
    report: &mut UiFuzzReport,
) {
    let cmds = build_target_commands(target, paths);
    let args = match build_test_args(target, paths, &cmds.trace_path, None) {
        Ok(built) => built,
        Err(err) => {
            report.blocking.push(format!("verify/ui-fuzz ({}): {err}", target.name));
            return;
        }
    };

    let output = match cmd
        .command(&args, repo_root)
        .env("TARGET_REPO_ROOT", repo_root)
        .output()
    {
        Ok(out) => out,
        Err(err) => {
            report
                .blocking
                .push(format!("verify/ui-fuzz ({}): spawn bombadil: {err}", target.name));
            return;
        }
    };

    let exit_code = output.status.code().unwrap_or(1);
    let class = classify_bombadil_exit(
        output.status.code(),
        &String::from_utf8_lossy(&output.stdout),
        &String::from_utf8_lossy(&output.stderr),
    );
    let (status, summary) = match &class {
        BombadilExitClass::Pass => ("pass", "ok".to_string()),
        BombadilExitClass::Violation { summary } => ("violation", summary.clone()),
        BombadilExitClass::Error { summary, .. } => ("error", summary.clone()),
    };

    report.records.push(UiFuzzRunRecord {
        name: target.name.clone(),
        driver: target.driver,
        status: status.to_string(),
        exit_code,
        summary,
        trace_path: cmds.trace_path.display().to_string(),
        reproduce_cmd: cmds.reproduce.clone(),
        shrink_cmd: cmds.shrink.clone(),
        inspect_cmd: cmds.inspect,
    });

    match class {
        BombadilExitClass::Pass => report.passed.push(target.name.clone()),
        BombadilExitClass::Violation { summary } => report.blocking.push(format!(
            "verify/ui-fuzz ({}): violation ({summary}); trace={}; reproduce: {}; shrink: {}",
            target.name,
            cmds.trace_path.display(),
            cmds.reproduce,
            cmds.shrink
        )),
        BombadilExitClass::Error { exit_code, summary } => report.blocking.push(format!(
            "verify/ui-fuzz ({}): error exit {exit_code} ({summary})",
            target.name
        )),
    }
}

pub fn run_ui_fuzz_gate_with_resolver<F>(
    repo_root: &Path,
    paths: &StorePaths,
    changed_files: &[String],
    resolve_bombadil: F,
) -> UiFuzzReport
where
    F: FnOnce() -> Option<ResolvedCommand>,
{
    let mut report = UiFuzzReport::default();
    let manifest = match load_manifest(paths) {
        Ok(Some(m)) => m,
        Ok(None) => return report,
        Err(err) => {
            report.blocking.push(format!("verify/ui-fuzz: {err}"));
            return report;
        }
    };

    let impacted: Vec<&UiFuzzTarget> = manifest
        .target
        .iter()
        .filter(|target| target_matches_diff(target, changed_files))
        .collect();
    if impacted.is_empty() {
        return report;
    }

    let Some(cmd) = resolve_bombadil() else {
        report
            .not_checked
            .push("verify/ui-fuzz (bombadil): neither bombadil nor npx found on PATH".to_string());
        return report;
    };

    if let Err(err) = std::fs::create_dir_all(&paths.ui_fuzz_traces) {
        report.blocking.push(format!(
            "verify/ui-fuzz: create {}: {err}",
            paths.ui_fuzz_traces.display()
        ));
        return report;
    }

    for target in impacted {
        run_single_target(&cmd, repo_root, paths, target, &mut report);
    }

    let latest_path = paths.ui_fuzz_traces.join("latest.json");
    match serde_json::to_string_pretty(&report.records) {
        Ok(json) => {
            if let Err(err) = std::fs::write(&latest_path, json) {
                report
                    .blocking
                    .push(format!("verify/ui-fuzz: write {}: {err}", latest_path.display()));
            }
        }
        Err(err) => {
            report
                .blocking
                .push(format!("verify/ui-fuzz: serialize latest.json: {err}"));
        }
    }

    report
}

pub fn run_ui_fuzz_gate(repo_root: &Path, paths: &StorePaths, changed_files: &[String]) -> UiFuzzReport {
    run_ui_fuzz_gate_with_resolver(repo_root, paths, changed_files, || resolve_tool(&BOMBADIL))
}

pub fn run_ui_fuzz_reproduce_with(
    cmd: &ResolvedCommand,
    repo_root: &Path,
    paths: &StorePaths,
    target_name: &str,
    trace_override: Option<&Path>,
) -> Result<String, String> {
    let manifest = load_manifest(paths)?
        .ok_or_else(|| format!("ui-fuzz manifest not found: {}", paths.ui_fuzz_manifest.display()))?;
    let target = find_target(&manifest, target_name)?;
    let trace_path = trace_override.map_or_else(|| trace_path_for(paths, target_name), Path::to_path_buf);
    if !trace_path.is_file() {
        return Err(format!("trace file not found: {}", trace_path.display()));
    }
    let args = build_test_args(target, paths, &trace_path, Some(&trace_path))?;
    let output = cmd
        .command(&args, repo_root)
        .env("TARGET_REPO_ROOT", repo_root)
        .output()
        .map_err(|err| format!("spawn bombadil reproduce: {err}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = combined_output(&stdout, &stderr);
    match classify_bombadil_exit(output.status.code(), &stdout, &stderr) {
        BombadilExitClass::Pass => Ok(combined),
        BombadilExitClass::Violation { summary } => Err(if combined.is_empty() {
            format!("violation reproduced ({target_name}): {summary}")
        } else {
            combined
        }),
        BombadilExitClass::Error { exit_code, summary } => Err(if combined.is_empty() {
            format!("bombadil reproduce exited {exit_code}: {summary}")
        } else {
            combined
        }),
    }
}

pub fn run_ui_fuzz_reproduce(
    repo_root: &Path,
    paths: &StorePaths,
    target_name: &str,
    trace_override: Option<&Path>,
) -> Result<String, String> {
    let cmd = resolve_tool(&BOMBADIL).ok_or_else(|| "neither bombadil nor npx found on PATH".to_string())?;
    run_ui_fuzz_reproduce_with(&cmd, repo_root, paths, target_name, trace_override)
}

pub fn run_ui_fuzz_shrink_with(
    cmd: &ResolvedCommand,
    repo_root: &Path,
    paths: &StorePaths,
    target_name: &str,
    trace_override: Option<&Path>,
) -> Result<PathBuf, String> {
    let manifest = load_manifest(paths)?
        .ok_or_else(|| format!("ui-fuzz manifest not found: {}", paths.ui_fuzz_manifest.display()))?;
    let target = find_target(&manifest, target_name)?;
    let trace_path = trace_override.map_or_else(|| trace_path_for(paths, target_name), Path::to_path_buf);
    if !trace_path.is_file() {
        return Err(format!("trace file not found: {}", trace_path.display()));
    }
    std::fs::create_dir_all(&paths.ui_fuzz_traces)
        .map_err(|err| format!("create {}: {err}", paths.ui_fuzz_traces.display()))?;
    let out_path = shrunk_trace_path_for(paths, target_name);
    let args = build_shrink_args(target, paths, &trace_path, &out_path)?;
    let output = cmd
        .command(&args, repo_root)
        .env("TARGET_REPO_ROOT", repo_root)
        .output()
        .map_err(|err| format!("spawn bombadil shrink: {err}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if output.status.success() {
        Ok(out_path)
    } else {
        let combined = combined_output(&stdout, &stderr);
        let code = output.status.code().unwrap_or(1);
        Err(if combined.is_empty() {
            format!("bombadil shrink exited with code {code}")
        } else {
            combined
        })
    }
}

pub fn run_ui_fuzz_shrink(
    repo_root: &Path,
    paths: &StorePaths,
    target_name: &str,
    trace_override: Option<&Path>,
) -> Result<PathBuf, String> {
    let cmd = resolve_tool(&BOMBADIL).ok_or_else(|| "neither bombadil nor npx found on PATH".to_string())?;
    run_ui_fuzz_shrink_with(&cmd, repo_root, paths, target_name, trace_override)
}
