//! Full-repo dead-code & dead-export sweeps with symbol-keyed ratchet baselines.

use crate::detect::{Language, RepoProfile};
use crate::repo_id::StorePaths;
use crate::tools::{CARGO_MACHETE, GO_DEADCODE, KNIP, RUFF, SKYLOS, ToolSpec, resolve_tool};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Debug, Clone, Default)]
pub struct DeadcodeOutcome {
    pub blocking: Vec<String>,
    pub warnings: Vec<String>,
    pub not_checked: Vec<String>,
    pub ratcheted: usize,
}

/// Diff `current` symbol fingerprints against `baseline`, returning `(net_new, updated_baseline, resolved_count)`.
pub fn ratchet_symbols(
    baseline: &BTreeSet<String>,
    current: &BTreeSet<String>,
) -> (Vec<String>, BTreeSet<String>, usize) {
    let net_new: Vec<String> = current.difference(baseline).cloned().collect();
    let updated: BTreeSet<String> = baseline.intersection(current).cloned().collect();
    let resolved = baseline.len().saturating_sub(updated.len());
    (net_new, updated, resolved)
}

fn read_baseline(path: &Path) -> Option<BTreeSet<String>> {
    let text = std::fs::read_to_string(path).ok()?;
    let list: Vec<String> = serde_json::from_str(&text).ok()?;
    Some(list.into_iter().collect())
}

fn write_baseline(path: &Path, symbols: &BTreeSet<String>) -> Result<(), String> {
    let list: Vec<&String> = symbols.iter().collect();
    let body = serde_json::to_string_pretty(&list).map_err(|err| format!("serialize baseline: {err}"))?;
    std::fs::write(path, format!("{body}\n")).map_err(|err| format!("write baseline {}: {err}", path.display()))
}

fn apply_ratchet(tool_name: &str, paths: &StorePaths, current: BTreeSet<String>, outcome: &mut DeadcodeOutcome) {
    let baseline_path = paths.baselines.join(format!("deadcode.{tool_name}.json"));
    let Some(baseline) = read_baseline(&baseline_path) else {
        if let Err(err) = write_baseline(&baseline_path, &current) {
            outcome.warnings.push(err);
        } else if !current.is_empty() {
            outcome.warnings.push(format!(
                "verify/deadcode ({tool_name}): initialized baseline with {} existing items",
                current.len()
            ));
        }
        return;
    };

    let (net_new, updated, resolved) = ratchet_symbols(&baseline, &current);
    if resolved > 0 && write_baseline(&baseline_path, &updated).is_ok() {
        outcome.ratcheted += resolved;
    }
    for sym in net_new {
        outcome
            .blocking
            .push(format!("verify/deadcode ({tool_name}): net-new unused symbol `{sym}`"));
    }
}

fn run_json_tool(spec: &ToolSpec, args: &[String], cwd: &Path) -> Result<String, String> {
    let Some(cmd) = resolve_tool(spec) else {
        return Err(format!("{} not installed and auto-install unavailable", spec.binary));
    };
    let output = cmd
        .command(args, cwd)
        .output()
        .map_err(|err| format!("spawn {}: {err}", spec.binary))?;
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

fn collect_knip_issue(issue: &Value, syms: &mut BTreeSet<String>) {
    let file = issue["file"].as_str().unwrap_or("<unknown>");
    for field in ["exports", "types", "dependencies", "devDependencies"] {
        let Some(items) = issue[field].as_array() else {
            continue;
        };
        for name in items.iter().filter_map(|entry| entry["name"].as_str()) {
            syms.insert(format!("knip:{field}:{file}:{name}"));
        }
    }
}

fn parse_knip_symbols(stdout: &str) -> BTreeSet<String> {
    let mut syms = BTreeSet::new();
    let Ok(doc) = serde_json::from_str::<Value>(stdout) else {
        return syms;
    };
    if let Some(files) = doc["files"].as_array() {
        for path in files.iter().filter_map(Value::as_str) {
            syms.insert(format!("knip:file:{path}"));
        }
    }
    if let Some(issues) = doc["issues"].as_array() {
        for issue in issues {
            collect_knip_issue(issue, &mut syms);
        }
    }
    syms
}

fn parse_ruff_unused(stdout: &str) -> BTreeSet<String> {
    let mut syms = BTreeSet::new();
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(stdout) else {
        return syms;
    };
    for item in items {
        let code = item["code"].as_str().unwrap_or("F401");
        let file = item["filename"].as_str().unwrap_or("<unknown>");
        let msg = item["message"].as_str().unwrap_or("");
        syms.insert(format!("ruff:{code}:{file}:{msg}"));
    }
    syms
}

fn parse_skylos_symbols(stdout: &str) -> BTreeSet<String> {
    let mut syms = BTreeSet::new();
    let Ok(doc) = serde_json::from_str::<Value>(stdout) else {
        return syms;
    };
    for section in [
        "unused_functions",
        "unused_classes",
        "unused_imports",
        "unused_variables",
    ] {
        if let Some(items) = doc[section].as_array() {
            for item in items {
                let file = item["file"].as_str().unwrap_or("<unknown>");
                let name = item["name"].as_str().unwrap_or("<anon>");
                syms.insert(format!("skylos:{section}:{file}:{name}"));
            }
        }
    }
    syms
}

fn parse_machete_symbols(stdout: &str) -> BTreeSet<String> {
    let mut syms = BTreeSet::new();
    let mut current_crate = String::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.ends_with(':') && !trimmed.starts_with("cargo-machete") {
            current_crate = trimmed.trim_end_matches(':').to_string();
        } else if let Some(dep) = trimmed.strip_prefix("-- ") {
            syms.insert(format!("machete:dep:{current_crate}:{dep}"));
        }
    }
    syms
}

fn parse_go_deadcode(stdout: &str) -> BTreeSet<String> {
    let mut syms = BTreeSet::new();
    let Ok(Value::Array(pkgs)) = serde_json::from_str::<Value>(stdout) else {
        return syms;
    };
    for pkg in pkgs {
        let pkg_path = pkg["Path"].as_str().unwrap_or("");
        if let Some(funcs) = pkg["Funcs"].as_array() {
            for func in funcs {
                if let Some(name) = func["Name"].as_str() {
                    syms.insert(format!("deadcode:func:{pkg_path}:{name}"));
                }
            }
        }
    }
    syms
}

pub fn parse_elixir_unused(deps_out: &str, xref_out: &str) -> BTreeSet<String> {
    let mut syms = BTreeSet::new();
    for line in deps_out.lines() {
        let trimmed = line.trim();
        if let Some(dep) = trimmed.strip_prefix("* ") {
            let name = dep.split_whitespace().next().unwrap_or(dep);
            syms.insert(format!("mix:unused-dep:{name}"));
        }
    }
    for line in xref_out.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() && trimmed.contains(':') {
            syms.insert(format!("mix:xref:{trimmed}"));
        }
    }
    syms
}

fn run_elixir_deadcode(repo_root: &Path, paths: &StorePaths, outcome: &mut DeadcodeOutcome) {
    let Some(mix) = crate::tools::on_path("mix") else {
        outcome
            .not_checked
            .push("verify/deadcode (elixir): mix not installed on PATH".to_string());
        return;
    };
    let deps_out = std::process::Command::new(&mix)
        .args(["deps.unlock", "--check-unused"])
        .current_dir(repo_root)
        .stdin(std::process::Stdio::null())
        .output()
        .map_or_default(|out| {
            format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        });
    let xref_out = std::process::Command::new(&mix)
        .args(["xref", "unreachable"])
        .current_dir(repo_root)
        .stdin(std::process::Stdio::null())
        .output()
        .map_or_default(|out| String::from_utf8_lossy(&out.stdout).to_string());
    apply_ratchet("elixir-mix", paths, parse_elixir_unused(&deps_out, &xref_out), outcome);
}

/// Run full-repo dead-code & dead-export sweeps for every detected language in `profile`.
pub fn run_deadcode_gate(repo_root: &Path, paths: &StorePaths, profile: &RepoProfile) -> DeadcodeOutcome {
    let mut outcome = DeadcodeOutcome::default();
    for lang in &profile.languages {
        match lang {
            Language::TypeScript => {
                let args = vec!["--reporter".to_string(), "json".to_string()];
                match run_json_tool(&KNIP, &args, repo_root) {
                    Ok(out) => apply_ratchet("knip", paths, parse_knip_symbols(&out), &mut outcome),
                    Err(msg) => outcome.not_checked.push(format!("verify/deadcode (knip): {msg}")),
                }
            }
            Language::Python => {
                let ruff_args = vec![
                    "check".to_string(),
                    "--select".to_string(),
                    "F401,F841,ARG".to_string(),
                    "--output-format".to_string(),
                    "json".to_string(),
                    ".".to_string(),
                ];
                match run_json_tool(&RUFF, &ruff_args, repo_root) {
                    Ok(out) => apply_ratchet("ruff", paths, parse_ruff_unused(&out), &mut outcome),
                    Err(msg) => outcome.not_checked.push(format!("verify/deadcode (ruff): {msg}")),
                }
                let skylos_args = vec![
                    ".".to_string(),
                    "--json".to_string(),
                    "--confidence".to_string(),
                    "80".to_string(),
                ];
                match run_json_tool(&SKYLOS, &skylos_args, repo_root) {
                    Ok(out) => apply_ratchet("skylos", paths, parse_skylos_symbols(&out), &mut outcome),
                    Err(msg) => outcome.not_checked.push(format!("verify/deadcode (skylos): {msg}")),
                }
            }
            Language::Rust => {
                let args = vec!["--with-metadata".to_string(), ".".to_string()];
                match run_json_tool(&CARGO_MACHETE, &args, repo_root) {
                    Ok(out) => apply_ratchet("cargo-machete", paths, parse_machete_symbols(&out), &mut outcome),
                    Err(msg) => outcome
                        .not_checked
                        .push(format!("verify/deadcode (cargo-machete): {msg}")),
                }
            }
            Language::Go => {
                let args = vec!["-test".to_string(), "-json".to_string(), "./...".to_string()];
                match run_json_tool(&GO_DEADCODE, &args, repo_root) {
                    Ok(out) => apply_ratchet("go-deadcode", paths, parse_go_deadcode(&out), &mut outcome),
                    Err(msg) => outcome
                        .not_checked
                        .push(format!("verify/deadcode (go-deadcode): {msg}")),
                }
            }
            Language::Elixir => run_elixir_deadcode(repo_root, paths, &mut outcome),
        }
    }
    outcome
}
