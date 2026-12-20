//! Persistent property-based and model-based (stateful) test runner
//! stored externally in `~/.ultron/verify/<repo-id>/generative/pbt/{py,ts,rs,go,ex,tear}`.

use crate::repo_id::StorePaths;
use crate::toml_parse::parse_toml;
use crate::tools::{ResolvedCommand, TEAR, on_path, resolve_tool};
use std::path::{Path, PathBuf};
use proc_shim::command::{Command, Stdio};
use ultron_json::JsonValue;

#[derive(Debug, Clone, Default)]
pub struct PbtOutcome {
    pub blocking: Vec<String>,
    pub passed: Vec<String>,
    pub not_checked: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TearExitClass {
    Pass,
    Counterexample {
        replay_token: Option<String>,
        summary: String,
    },
    BoundedInconclusive {
        summary: String,
    },
    InfraError {
        summary: String,
    },
}

pub fn extract_replay_token(text: &str) -> Option<String> {
    const PREFIX: &str = "tpbt1_";
    let mut rest = text;
    while let Some(idx) = rest.find(PREFIX) {
        let after = &rest[idx + PREFIX.len()..];
        let tail_len = after
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_' || *byte == b'-')
            .count();
        if tail_len > 0 {
            return Some(rest[idx..idx + PREFIX.len() + tail_len].to_string());
        }
        rest = after;
    }
    None
}

fn truncate_summary(text: &str, max_chars: usize) -> String {
    let compact: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() <= max_chars {
        return compact;
    }
    let mut out: String = compact.chars().take(max_chars.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

fn json_summary_field(val: &JsonValue) -> Option<String> {
    const KEYS: [&str; 6] = ["failure", "error", "message", "summary", "reason", "verdict"];
    let obj = val.as_object()?;
    let direct = KEYS
        .iter()
        .filter_map(|key| obj.get(key).and_then(JsonValue::as_str))
        .map(str::trim)
        .find(|text| !text.is_empty());
    if let Some(text) = direct {
        return Some(text.to_string());
    }
    ["failures", "tests", "results"]
        .iter()
        .filter_map(|key| obj.get(key).and_then(JsonValue::as_array))
        .flatten()
        .find_map(json_summary_field)
}

fn json_summary_from_text(trimmed_out: &str) -> Option<String> {
    if let Ok(val) = ultron_json::parse(trimmed_out)
        && let Some(summary) = json_summary_field(&val)
    {
        return Some(summary);
    }
    trimmed_out
        .lines()
        .rev()
        .map(str::trim)
        .filter(|line| line.starts_with('{'))
        .filter_map(|line| ultron_json::parse(line).ok())
        .find_map(|val| json_summary_field(&val))
}

fn is_diagnostic_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.starts_with("failure:")
        || lower.starts_with("failed:")
        || line.starts_with("FAIL")
        || lower.starts_with("error:")
}

fn summarize_tear_output(exit_code: i32, stdout: &str, stderr: &str) -> String {
    let trimmed_out = stdout.trim();
    if let Some(summary) = json_summary_from_text(trimmed_out) {
        return truncate_summary(&summary, 240);
    }
    let diag = trimmed_out
        .lines()
        .map(str::trim)
        .find(|line| is_diagnostic_line(line));
    if let Some(line) = diag {
        return truncate_summary(line, 240);
    }
    if let Some(line) = stderr.lines().map(str::trim).find(|line| !line.is_empty()) {
        return truncate_summary(line, 240);
    }
    if let Some(line) = trimmed_out
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
    {
        return truncate_summary(line, 240);
    }
    format!("tear exited with code {exit_code}")
}

pub fn parse_tear_output(exit_code: i32, stdout: &str, stderr: &str) -> TearExitClass {
    if exit_code == 0 {
        return TearExitClass::Pass;
    }
    let summary = summarize_tear_output(exit_code, stdout, stderr);
    match exit_code {
        1 => TearExitClass::Counterexample {
            replay_token: extract_replay_token(stdout).or_else(|| extract_replay_token(stderr)),
            summary,
        },
        2 => TearExitClass::BoundedInconclusive { summary },
        _ => TearExitClass::InfraError { summary },
    }
}

fn is_tear_script(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|file_name| file_name.to_str()) else {
        return false;
    };
    name.ends_with(".tear.ts") || name.ends_with(".system.ts") || name.ends_with(".tear.tsx")
}

fn should_skip_dir(path: &Path) -> bool {
    matches!(
        path.file_name().and_then(|file_name| file_name.to_str()),
        Some("target" | "node_modules" | ".git" | ".tear-failures")
    )
}

fn cargo_toml_has_dep(manifest: &Path, dep: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(manifest) else {
        return false;
    };
    if let Ok(val) = parse_toml(&text) {
        for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
            if val
                .get(section)
                .and_then(JsonValue::as_object)
                .is_some_and(|tbl| tbl.contains_key(dep))
            {
                return true;
            }
        }
        if val
            .get("workspace")
            .and_then(|ws| ws.get("dependencies"))
            .and_then(JsonValue::as_object)
            .is_some_and(|tbl| tbl.contains_key(dep))
        {
            return true;
        }
        return false;
    }
    text.contains(dep)
}

fn collect_tear_scripts(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if !should_skip_dir(&path) {
                collect_tear_scripts(&path, out);
            }
        } else if path.is_file() && is_tear_script(&path) {
            out.push(path);
        }
    }
}

fn collect_rust_tear_hosts(dir: &Path, out: &mut Vec<PathBuf>) {
    if !dir.is_dir() {
        return;
    }
    let manifest = dir.join("Cargo.toml");
    if manifest.is_file() && cargo_toml_has_dep(&manifest, "tear-host") {
        out.push(dir.to_path_buf());
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() && !should_skip_dir(&path) {
            collect_rust_tear_hosts(&path, out);
        }
    }
}

pub fn discover_tear_targets(paths: &StorePaths) -> Vec<PathBuf> {
    let mut targets = Vec::new();
    collect_tear_scripts(&paths.pbt_tear, &mut targets);
    collect_tear_scripts(&paths.pbt.join("ts"), &mut targets);
    collect_rust_tear_hosts(&paths.pbt_tear, &mut targets);
    targets.sort();
    targets.dedup();
    targets
}

fn dir_has_files(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| entry.path().is_file())
}

fn dir_has_non_tear_files(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries
        .flatten()
        .any(|entry| entry.path().is_file() && !is_tear_script(&entry.path()))
}

fn run_python_pbt(repo_root: &Path, paths: &StorePaths, py_dir: &Path) -> Result<(), String> {
    let cache_dir = paths.cache.join("pytest");
    let hyp_dir = paths.cache.join("hypothesis");
    let _ = std::fs::create_dir_all(&cache_dir);
    let _ = std::fs::create_dir_all(&hyp_dir);

    let mut cmd = if let Some(uv) = on_path("uv") {
        let mut proc_cmd = Command::new(uv);
        proc_cmd.args(["run", "--project"]);
        proc_cmd.arg(repo_root);
        proc_cmd.args(["--with", "hypothesis", "--with", "pytest", "pytest"]);
        proc_cmd
    } else if let Some(pytest) = on_path("pytest") {
        Command::new(pytest)
    } else {
        return Err("neither uv nor pytest found on PATH".to_string());
    };

    let py_path = format!("{}:{}", repo_root.join("src").display(), repo_root.display());
    let out = cmd
        .arg(py_dir)
        .args(["-o", &format!("cache_dir={}", cache_dir.display())])
        .current_dir(repo_root)
        .env("PYTHONPATH", py_path)
        .env("HYPOTHESIS_STORAGE_DIRECTORY", &hyp_dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("spawn python pbt: {err}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "python pbt failed (exit {})",
            out.status.code().unwrap_or(1)
        ))
    }
}

fn run_ts_pbt(repo_root: &Path, ts_dir: &Path) -> Result<(), String> {
    let Some(npx) = on_path("npx") else {
        return Err("npx not found on PATH".to_string());
    };
    let config = ts_dir.join("vitest.config.ts");
    let mut cmd = Command::new(npx);
    cmd.args(["--yes", "vitest", "run"]);
    if config.is_file() {
        cmd.arg("--config").arg(&config);
    }
    let out = cmd
        .current_dir(ts_dir)
        .env("TARGET_REPO_ROOT", repo_root)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("spawn ts pbt: {err}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "ts pbt failed (exit {})",
            out.status.code().unwrap_or(1)
        ))
    }
}

fn run_rust_pbt(paths: &StorePaths, rs_dir: &Path) -> Result<(), String> {
    let manifest = rs_dir.join("Cargo.toml");
    if !manifest.is_file() {
        return Ok(());
    }
    let Some(cargo) = on_path("cargo") else {
        return Err("cargo not found on PATH".to_string());
    };

    let failure_dir = paths.cache.join("tear-failures");
    let _ = std::fs::create_dir_all(&failure_dir);

    let out = Command::new(cargo)
        .args(["test", "--manifest-path"])
        .arg(&manifest)
        .env("CARGO_TARGET_DIR", paths.cache.join("pbt-target"))
        .env("PBT_FAILURE_DIR", &failure_dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("spawn rust pbt: {err}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "rust pbt failed (exit {})",
            out.status.code().unwrap_or(1)
        ))
    }
}

fn run_go_pbt(go_dir: &Path) -> Result<(), String> {
    if !go_dir.join("go.mod").is_file() {
        return Ok(());
    }
    let Some(go_bin) = on_path("go") else {
        return Err("go not found on PATH".to_string());
    };
    let out = Command::new(go_bin)
        .args(["test", "./..."])
        .current_dir(go_dir)
        .env("GOWORK", "off")
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("spawn go pbt: {err}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "go pbt failed (exit {})",
            out.status.code().unwrap_or(1)
        ))
    }
}

fn run_elixir_pbt(paths: &StorePaths, ex_dir: &Path) -> Result<(), String> {
    if !ex_dir.join("mix.exs").is_file() {
        return Ok(());
    }
    let Some(mix) = on_path("mix") else {
        return Err("mix not found on PATH".to_string());
    };
    let out = Command::new(mix)
        .arg("test")
        .current_dir(ex_dir)
        .env("MIX_BUILD_PATH", paths.cache.join("pbt-build"))
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("spawn elixir pbt: {err}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "elixir pbt failed (exit {})",
            out.status.code().unwrap_or(1)
        ))
    }
}

fn format_tear_counterexample(
    label: &str,
    target: &Path,
    replay_token: Option<&str>,
    summary: &str,
) -> String {
    let Some(token) = replay_token else {
        return format!("verify/pbt (tear:{label}): counterexample ({summary})");
    };
    let target_display = target.display();
    let prefix = format!("verify/pbt (tear:{label}): counterexample ({summary})");
    format!("{prefix}; replay token={token}; run: tear test {target_display} --replay {token}")
}

fn run_tear_target(
    cmd: &ResolvedCommand,
    repo_root: &Path,
    paths: &StorePaths,
    target: &Path,
    outcome: &mut PbtOutcome,
) {
    let failure_dir = paths.cache.join("tear-failures");
    let _ = std::fs::create_dir_all(&failure_dir);

    let label = target
        .strip_prefix(&paths.pbt)
        .unwrap_or(target)
        .display()
        .to_string();
    let args = vec![
        "test".to_string(),
        target.display().to_string(),
        "--json".to_string(),
    ];

    let output = cmd
        .command(&args, repo_root)
        .env("TARGET_REPO_ROOT", repo_root)
        .env("PBT_FAILURE_DIR", &failure_dir)
        .output();
    let out = match output {
        Ok(out) => out,
        Err(err) => {
            outcome
                .blocking
                .push(format!("verify/pbt (tear:{label}): spawn tear failed: {err}"));
            return;
        }
    };
    let exit_code = out.status.code().unwrap_or(3);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    match parse_tear_output(exit_code, &stdout, &stderr) {
        TearExitClass::Pass => outcome.passed.push(format!("tear:{label}")),
        TearExitClass::Counterexample {
            replay_token,
            summary,
        } => {
            outcome.blocking.push(format_tear_counterexample(
                &label,
                target,
                replay_token.as_deref(),
                &summary,
            ));
        }
        TearExitClass::BoundedInconclusive { summary } => {
            outcome
                .blocking
                .push(format!("verify/pbt (tear:{label}): bounded/inconclusive ({summary})"));
        }
        TearExitClass::InfraError { summary } => {
            outcome
                .blocking
                .push(format!("verify/pbt (tear:{label}): infra error ({summary})"));
        }
    }
}

pub fn run_tear_replay_with(
    cmd: &ResolvedCommand,
    repo_root: &Path,
    target: &Path,
    token: &str,
) -> Result<String, String> {
    if extract_replay_token(token).as_deref() != Some(token) {
        return Err(format!(
            "invalid Tear replay token (expected tpbt1_...): {token}"
        ));
    }
    let args = vec![
        "test".to_string(),
        target.display().to_string(),
        "--replay".to_string(),
        token.to_string(),
    ];

    let out = cmd
        .command(&args, repo_root)
        .env("TARGET_REPO_ROOT", repo_root)
        .output()
        .map_err(|err| format!("spawn tear replay: {err}"))?;

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let combined = match (stdout.trim().is_empty(), stderr.trim().is_empty()) {
        (false, false) => format!("{}\n{}", stdout.trim_end(), stderr.trim_end()),
        (false, true) => stdout.trim_end().to_string(),
        (true, false) => stderr.trim_end().to_string(),
        (true, true) => String::new(),
    };
    if out.status.success() {
        Ok(combined)
    } else {
        let code = out.status.code().unwrap_or(1);
        let detail = if combined.is_empty() {
            format!("tear replay exited with code {code}")
        } else {
            combined
        };
        Err(detail)
    }
}

pub fn run_tear_replay(repo_root: &Path, target: &Path, token: &str) -> Result<String, String> {
    let cmd = resolve_tool(&TEAR).ok_or_else(|| "neither tear nor npx found on PATH".to_string())?;
    run_tear_replay_with(&cmd, repo_root, target, token)
}

fn record_result(label: &str, result: Result<(), String>, outcome: &mut PbtOutcome) {
    match result {
        Ok(()) => outcome.passed.push(label.to_string()),
        Err(msg) if msg.contains("not found") => {
            outcome
                .not_checked
                .push(format!("verify/pbt ({label}): {msg}"));
        }
        Err(msg) => outcome.blocking.push(format!("verify/pbt ({label}): {msg}")),
    }
}

pub fn run_pbt_gate_with_resolver<F>(
    repo_root: &Path,
    paths: &StorePaths,
    resolve_tear: F,
) -> PbtOutcome
where
    F: FnOnce() -> Option<ResolvedCommand>,
{
    let mut outcome = PbtOutcome::default();

    let py_dir = paths.pbt.join("py");
    if dir_has_files(&py_dir) {
        record_result("python", run_python_pbt(repo_root, paths, &py_dir), &mut outcome);
    }
    let ts_dir = paths.pbt.join("ts");
    if dir_has_non_tear_files(&ts_dir) {
        record_result("ts", run_ts_pbt(repo_root, &ts_dir), &mut outcome);
    }
    let rs_dir = paths.pbt.join("rs");
    if rs_dir.join("Cargo.toml").is_file() {
        record_result("rust", run_rust_pbt(paths, &rs_dir), &mut outcome);
    }
    let tear_manifest = paths.pbt_tear.join("Cargo.toml");
    if tear_manifest.is_file()
        && !cargo_toml_has_dep(&tear_manifest, "tear-host")
        && cargo_toml_has_dep(&tear_manifest, "tear-pbt")
    {
        record_result(
            "rust-tear-pbt",
            run_rust_pbt(paths, &paths.pbt_tear),
            &mut outcome,
        );
    }
    let go_dir = paths.pbt.join("go");
    if go_dir.join("go.mod").is_file() {
        record_result("go", run_go_pbt(&go_dir), &mut outcome);
    }
    let ex_dir = paths.pbt.join("ex");
    if ex_dir.join("mix.exs").is_file() {
        record_result("elixir", run_elixir_pbt(paths, &ex_dir), &mut outcome);
    }

    let tear_targets = discover_tear_targets(paths);
    if !tear_targets.is_empty() {
        if let Some(cmd) = resolve_tear() {
            for target in tear_targets {
                run_tear_target(&cmd, repo_root, paths, &target, &mut outcome);
            }
        } else {
            outcome
                .not_checked
                .push("verify/pbt (tear): neither tear nor npx found on PATH".to_string());
        }
    }

    outcome
}

/// Run any persistent property-based / model-based suites present under `<store>/generative/pbt/`.
pub fn run_pbt_gate(repo_root: &Path, paths: &StorePaths) -> PbtOutcome {
    run_pbt_gate_with_resolver(repo_root, paths, || resolve_tool(&TEAR))
}
