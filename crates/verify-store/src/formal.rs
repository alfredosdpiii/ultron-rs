//! Diff-triggered formal verification runner (`everystate`/TLA+, TLA-ts, tla-py, Quint, Lynx/Lean 4 for Elixir, Z3Py, Alloy 6, Kani, Lean 4).

use crate::repo_id::StorePaths;
use crate::tools::{CARGO_ANNEAL, EVERYSTATE, QUINT, TLA_PY, TLA_TS, find_mise_node_binary, on_path, resolve_tool};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FormalManifest {
    #[serde(default)]
    pub spec: Vec<FormalSpecEntry>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FormalSpecEntry {
    pub name: String,
    pub tool: String,
    pub path: String,
    #[serde(default)]
    pub config: Option<String>,
    #[serde(default)]
    pub harness: Option<String>,
    #[serde(default)]
    pub trace: Option<String>,
    #[serde(default)]
    pub invariant: Option<String>,
    #[serde(default)]
    pub watch_prefixes: Vec<String>,
    #[serde(default)]
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct FormalOutcome {
    pub blocking: Vec<String>,
    pub passed: Vec<String>,
    pub not_checked: Vec<String>,
}

/// True when any `changed_files` path starts with any prefix in `watch_prefixes` (or prefixes empty).
pub fn spec_matches_diff(entry: &FormalSpecEntry, changed_files: &[String]) -> bool {
    if entry.watch_prefixes.is_empty() {
        return true;
    }
    changed_files.iter().any(|changed| {
        entry
            .watch_prefixes
            .iter()
            .any(|prefix| changed.starts_with(prefix.as_str()))
    })
}

fn check_exit(tool: &str, output: &std::process::Output) -> Result<(), String> {
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let detail = if stderr.trim().is_empty() {
        stdout.trim()
    } else {
        stderr.trim()
    };
    Err(format!(
        "{tool} exited {} ({detail})",
        output.status.code().unwrap_or(1)
    ))
}

fn run_everystate(spec_path: &Path, cfg_path: Option<&Path>, cache: &Path) -> Result<(), String> {
    let Some(cmd_spec) = resolve_tool(&EVERYSTATE) else {
        return Err("everystate not installed and npx unavailable".to_string());
    };
    let meta_dir = cache.join("everystate");
    let _ = std::fs::create_dir_all(&meta_dir);
    let mut args = vec![
        "-workers".to_string(),
        "auto".to_string(),
        "-deadlock".to_string(),
        "-metadir".to_string(),
        meta_dir.to_string_lossy().to_string(),
    ];
    if let Some(cfg) = cfg_path {
        args.push("-config".to_string());
        args.push(cfg.to_string_lossy().to_string());
    }
    args.push(spec_path.to_string_lossy().to_string());
    let output = cmd_spec
        .command(&args, spec_path.parent().unwrap_or(cache))
        .output()
        .map_err(|err| format!("spawn everystate: {err}"))?;
    check_exit("everystate", &output)
}

fn run_z3py(spec_path: &Path, repo_root: &Path) -> Result<(), String> {
    let mut cmd = if let Some(uvx) = on_path("uvx") {
        let mut proc_cmd = Command::new(uvx);
        proc_cmd.args(["--with", "z3-solver", "python3"]);
        proc_cmd
    } else if let Some(py) = on_path("python3") {
        Command::new(py)
    } else {
        return Err("neither uvx nor python3 found for Z3Py spec".to_string());
    };
    let output = cmd
        .arg(spec_path)
        .env("TARGET_REPO_ROOT", repo_root)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("spawn z3py: {err}"))?;
    check_exit("z3py", &output)
}

/// Parse Alloy 6 `receipt.json` and return any counterexamples from `check` commands.
pub fn parse_alloy_receipt(receipt_json: &str) -> Result<(), String> {
    let doc: serde_json::Value =
        serde_json::from_str(receipt_json).map_err(|err| format!("invalid alloy receipt.json: {err}"))?;
    let Some(commands) = doc["commands"].as_object() else {
        return Ok(());
    };
    let mut counterexamples = Vec::new();
    for (cmd_name, entry) in commands {
        let is_check = entry["check"].as_bool().unwrap_or(false) || cmd_name.starts_with("check");
        let has_solution = entry["solution"].as_array().is_some_and(|arr| !arr.is_empty());
        if is_check && has_solution {
            counterexamples.push(cmd_name.clone());
        }
    }
    if counterexamples.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "alloy counterexample(s) found in: {}",
            counterexamples.join(", ")
        ))
    }
}

fn run_alloy(spec_path: &Path, cache: &Path) -> Result<(), String> {
    let jar = std::env::var("ALLOY_JAR").ok().filter(|val| !val.trim().is_empty());
    let Some(jar_path) = jar else {
        return Err("ALLOY_JAR not set for Alloy 6 spec".to_string());
    };
    let Some(java) = on_path("java") else {
        return Err("java not found on PATH for Alloy 6".to_string());
    };
    let out_dir = cache.join("alloy");
    let _ = std::fs::create_dir_all(&out_dir);
    let output = Command::new(java)
        .args(["-jar", &jar_path, "exec", "-f", "-o"])
        .arg(&out_dir)
        .args(["-t", "table"])
        .arg(spec_path)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("spawn alloy: {err}"))?;
    check_exit("alloy", &output)?;
    let receipt_path = out_dir.join("receipt.json");
    let receipt_text =
        std::fs::read_to_string(&receipt_path).map_err(|err| format!("read {}: {err}", receipt_path.display()))?;
    parse_alloy_receipt(&receipt_text)
}

fn run_kani(spec_path: &Path, harness: Option<&str>) -> Result<(), String> {
    let Some(cargo) = on_path("cargo") else {
        return Err("cargo not found on PATH for Kani".to_string());
    };
    let mut args = vec![
        "kani".to_string(),
        "--manifest-path".to_string(),
        spec_path.to_string_lossy().to_string(),
        "--default-unwind".to_string(),
        "5".to_string(),
    ];
    if let Some(name) = harness {
        args.push("--harness".to_string());
        args.push(name.to_string());
    }
    let output = Command::new(cargo)
        .args(&args)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("spawn cargo kani: {err}"))?;
    check_exit("cargo kani", &output)
}

fn run_everystate_conform(spec_path: &Path, trace_path: Option<&Path>, cache: &Path) -> Result<(), String> {
    let Some(trace) = trace_path else {
        return Err("everystate conform spec requires `trace` path in manifest.toml".to_string());
    };
    if !trace.is_file() {
        return Err(format!("trace file {} not found", trace.display()));
    }
    let Some(cmd_spec) = resolve_tool(&EVERYSTATE) else {
        return Err("everystate not installed and npx unavailable".to_string());
    };
    let args = vec![
        "conform".to_string(),
        spec_path.to_string_lossy().to_string(),
        trace.to_string_lossy().to_string(),
    ];
    let output = cmd_spec
        .command(&args, spec_path.parent().unwrap_or(cache))
        .output()
        .map_err(|err| format!("spawn everystate conform: {err}"))?;
    check_exit("everystate conform", &output)
}

fn run_anneal(spec_path: &Path, repo_root: &Path) -> Result<(), String> {
    let Some(cmd_spec) = resolve_tool(&CARGO_ANNEAL) else {
        return Err("cargo-anneal not installed and mise unavailable".to_string());
    };
    let mut args = vec!["anneal".to_string()];
    let cwd = if spec_path.is_file() && spec_path.file_name().and_then(|n| n.to_str()) == Some("Cargo.toml") {
        args.push("--manifest-path".to_string());
        args.push(spec_path.to_string_lossy().to_string());
        spec_path.parent().unwrap_or(repo_root)
    } else if spec_path.is_dir() {
        spec_path
    } else {
        repo_root
    };
    let output = cmd_spec
        .command(&args, cwd)
        .output()
        .map_err(|err| format!("spawn cargo-anneal: {err}"))?;
    check_exit("cargo-anneal", &output)
}

fn run_lean(spec_path: &Path) -> Result<(), String> {
    let Some(lake) = on_path("lake") else {
        return Err("lake (Lean 4) not installed on PATH".to_string());
    };
    let workdir = spec_path.parent().unwrap_or(Path::new("."));
    let output = Command::new(lake)
        .args(["build", "--wfail"])
        .current_dir(workdir)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| format!("spawn lake: {err}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "lake build --wfail failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

fn run_quint(spec_path: &Path, invariant: Option<&str>, cache: &Path) -> Result<(), String> {
    let workdir = spec_path.parent().unwrap_or(cache);
    let mut args = vec!["run".to_string()];
    if let Some(inv) = invariant.filter(|s| !s.trim().is_empty()) {
        args.push("--invariant".to_string());
        args.push(inv.trim().to_string());
    }
    args.extend([
        "--max-samples".to_string(),
        "2000".to_string(),
        "--max-steps".to_string(),
        "20".to_string(),
        spec_path.to_string_lossy().to_string(),
    ]);

    let mut cmd = if let Some((bin, node_dir)) = find_mise_node_binary("quint") {
        let mut proc_cmd = Command::new(bin);
        proc_cmd.args(&args).current_dir(workdir).stdin(Stdio::null());
        let current_path = std::env::var("PATH").unwrap_or_default();
        proc_cmd.env("PATH", format!("{node_dir}:{current_path}"));
        proc_cmd
    } else if let Some(cmd_spec) = resolve_tool(&QUINT) {
        cmd_spec.command(&args, workdir)
    } else {
        return Err("quint not installed and npx unavailable".to_string());
    };
    cmd.env("NO_COLOR", "1");
    let output = cmd.output().map_err(|err| format!("spawn quint: {err}"))?;
    check_exit("quint", &output)
}

/// Build TLC-compatible CLI arguments for `tla` (`tla-ts`).
pub fn build_tla_ts_args(
    spec_path: &Path,
    cfg_path: Option<&Path>,
    invariant: Option<&str>,
    meta_dir: &Path,
) -> Vec<String> {
    let mut args = vec![
        "-deadlock".to_string(),
        "-metadir".to_string(),
        meta_dir.to_string_lossy().to_string(),
    ];
    if let Some(cfg) = cfg_path {
        args.push("-config".to_string());
        args.push(cfg.to_string_lossy().to_string());
    }
    if let Some(inv) = invariant.filter(|s| !s.trim().is_empty()) {
        args.push("-inv".to_string());
        args.push(inv.trim().to_string());
    }
    args.push(spec_path.to_string_lossy().to_string());
    args
}

fn run_tla_ts(
    spec_path: &Path,
    cfg_path: Option<&Path>,
    invariant: Option<&str>,
    repo_root: &Path,
    cache: &Path,
) -> Result<(), String> {
    let workdir = spec_path.parent().unwrap_or(repo_root);
    let meta_dir = cache.join("tla-ts");
    let _ = std::fs::create_dir_all(&meta_dir);
    let args = build_tla_ts_args(spec_path, cfg_path, invariant, &meta_dir);

    let mut cmd = if let Some((bin, node_dir)) = find_mise_node_binary("tla") {
        let mut proc_cmd = Command::new(bin);
        proc_cmd.args(&args).current_dir(workdir).stdin(Stdio::null());
        let current_path = std::env::var("PATH").unwrap_or_default();
        proc_cmd.env("PATH", format!("{node_dir}:{current_path}"));
        proc_cmd
    } else if let Some(cmd_spec) = resolve_tool(&TLA_TS) {
        cmd_spec.command(&args, workdir)
    } else {
        return Err("tla (tla-ts) not installed and npx unavailable".to_string());
    };
    cmd.env("TARGET_REPO_ROOT", repo_root).env("NO_COLOR", "1");
    let output = cmd.output().map_err(|err| format!("spawn tla-ts: {err}"))?;
    check_exit("tla-ts", &output)
}

/// Arguments for `tla-py`. Python models reject `-config`, `-inv` and `-metadir`, so the config is only passed for `.tla` specs.
pub fn build_tla_py_args(spec_path: &Path, cfg_path: Option<&Path>, extra_args: &[String]) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(cfg) = cfg_path
        && spec_path.extension().is_none_or(|ext| ext != "py")
    {
        args.push("-config".to_string());
        args.push(cfg.to_string_lossy().to_string());
    }
    args.extend(extra_args.iter().cloned());
    args.push(spec_path.to_string_lossy().to_string());
    args
}

/// Prefer a repo-local virtualenv binary so the model imports the project's installed dependencies.
pub fn find_venv_binary(repo_root: &Path, name: &str) -> Option<PathBuf> {
    [".venv", "venv"]
        .iter()
        .map(|dir| repo_root.join(dir).join("bin").join(name))
        .find(|candidate| candidate.is_file())
}

/// `PYTHONPATH` that lets a store-hosted model import the repo's own modules.
pub fn build_tla_py_pythonpath(
    repo_root: &Path,
    spec_path: &Path,
    existing: Option<&std::ffi::OsStr>,
) -> std::ffi::OsString {
    let mut entries = vec![repo_root.to_path_buf()];
    let src = repo_root.join("src");
    if src.is_dir() {
        entries.push(src);
    }
    entries.extend(spec_path.parent().map(Path::to_path_buf));
    if let Some(existing) = existing {
        entries.extend(std::env::split_paths(existing));
    }
    let mut seen = BTreeSet::new();
    entries.retain(|entry| seen.insert(entry.clone()));
    std::env::join_paths(&entries).unwrap_or_else(|_| {
        entries
            .iter()
            .map(|entry| entry.to_string_lossy())
            .collect::<Vec<_>>()
            .join(":")
            .into()
    })
}

fn run_tla_py(
    spec_path: &Path,
    cfg_path: Option<&Path>,
    extra_args: &[String],
    repo_root: &Path,
) -> Result<(), String> {
    let workdir = spec_path.parent().unwrap_or(repo_root);
    let args = build_tla_py_args(spec_path, cfg_path, extra_args);
    let mut cmd = if let Some(bin) = find_venv_binary(repo_root, "tla-py") {
        let mut proc_cmd = Command::new(bin);
        proc_cmd.args(&args).current_dir(workdir).stdin(Stdio::null());
        proc_cmd
    } else if let Some(cmd_spec) = resolve_tool(&TLA_PY) {
        cmd_spec.command(&args, workdir)
    } else {
        return Err("tla-py not installed and uvx unavailable".to_string());
    };
    cmd.env("TARGET_REPO_ROOT", repo_root).env("NO_COLOR", "1").env(
        "PYTHONPATH",
        build_tla_py_pythonpath(repo_root, spec_path, std::env::var_os("PYTHONPATH").as_deref()),
    );
    let output = cmd.output().map_err(|err| format!("spawn tla-py: {err}"))?;
    check_exit("tla-py", &output)
}

/// Resolved command invocation for a Lynx (Elixir/Erlang + embedded Lean 4) proof target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LynxInvocation {
    pub program: &'static str,
    pub args: Vec<String>,
    pub workdir: PathBuf,
    pub build_root: Option<PathBuf>,
}

/// Decide how to run a Lynx proof stored either in `<store>/formal/lynx/` or in-repo `test/laws/`.
pub fn resolve_lynx_invocation(spec_path: &Path, repo_root: &Path, cache: &Path) -> LynxInvocation {
    if spec_path.is_dir() && spec_path.join("mix.exs").is_file() {
        let name = spec_path.file_name().and_then(|n| n.to_str()).unwrap_or("harness");
        return LynxInvocation {
            program: "mix",
            args: vec!["test".to_string(), "--only".to_string(), "laws".to_string()],
            workdir: spec_path.to_path_buf(),
            build_root: Some(cache.join("lynx").join(name)),
        };
    }

    if spec_path.is_file() {
        if let Some(parent) = spec_path.parent()
            && parent.join("mix.exs").is_file()
        {
            let name = parent.file_name().and_then(|n| n.to_str()).unwrap_or("harness");
            return LynxInvocation {
                program: "mix",
                args: vec!["test".to_string(), spec_path.to_string_lossy().to_string()],
                workdir: parent.to_path_buf(),
                build_root: Some(cache.join("lynx").join(name)),
            };
        }
        let content = std::fs::read_to_string(spec_path).unwrap_or_default();
        if content.contains("Mix.install") {
            return LynxInvocation {
                program: "elixir",
                args: vec![spec_path.to_string_lossy().to_string()],
                workdir: repo_root.to_path_buf(),
                build_root: None,
            };
        }
        return LynxInvocation {
            program: "mix",
            args: vec!["test".to_string(), spec_path.to_string_lossy().to_string()],
            workdir: repo_root.to_path_buf(),
            build_root: None,
        };
    }

    LynxInvocation {
        program: "mix",
        args: vec!["test".to_string(), "--only".to_string(), "laws".to_string()],
        workdir: repo_root.to_path_buf(),
        build_root: None,
    }
}

fn run_lynx(spec_path: &Path, repo_root: &Path, cache: &Path) -> Result<(), String> {
    let inv = resolve_lynx_invocation(spec_path, repo_root, cache);
    let Some(bin) = on_path(inv.program) else {
        return Err(format!("{} (Elixir/Lynx) not installed on PATH", inv.program));
    };
    let mut cmd = Command::new(bin);
    cmd.args(&inv.args)
        .current_dir(&inv.workdir)
        .env("TARGET_REPO_ROOT", repo_root)
        .env("NO_COLOR", "1")
        .stdin(Stdio::null());
    if inv.program == "mix" && std::env::var_os("MIX_ENV").is_none() {
        cmd.env("MIX_ENV", "test");
    }
    if let Some(build_root) = &inv.build_root {
        let _ = std::fs::create_dir_all(build_root);
        cmd.env("MIX_BUILD_ROOT", build_root);
    }
    let output = cmd
        .output()
        .map_err(|err| format!("spawn lynx ({}): {err}", inv.program))?;
    check_exit("lynx", &output)
}

fn is_ts_js_path(path: &str) -> bool {
    [".ts", ".tsx", ".js", ".jsx", ".mts", ".cts", ".mjs", ".cjs"]
        .iter()
        .any(|ext| path.ends_with(ext))
}

fn is_python_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    path.ends_with(".py") || path.ends_with(".pyi") || ["pyproject.toml", "requirements.txt", "uv.lock"].contains(&name)
}

fn is_elixir_path(path: &str) -> bool {
    path == "mix.exs"
        || path.ends_with("/mix.exs")
        || [".ex", ".exs", ".heex", ".leex", ".erl", ".hrl"]
            .iter()
            .any(|ext| path.ends_with(ext))
}

/// Auto-discover unregistered `*.tla.ts` models in `<store>/formal/tla-ts/` when TS/JS files changed.
pub fn discover_unregistered_tla_ts(paths: &StorePaths, registered: &BTreeSet<PathBuf>) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(&paths.formal_tla_ts) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(".tla.ts"))
                && !registered.contains(p)
        })
        .collect();
    found.sort();
    found
}

/// Auto-discover unregistered `*.py` models in `<store>/formal/tla-py/`; `_`-prefixed files are helpers.
pub fn discover_unregistered_tla_py(paths: &StorePaths, registered: &BTreeSet<PathBuf>) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(&paths.formal_tla_py) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(".py") && !n.starts_with('_'))
                && !registered.contains(p)
        })
        .collect();
    found.sort();
    found
}

/// Auto-discover unregistered Lynx harnesses (Mix project dirs or `*.exs` files) in `<store>/formal/lynx/`.
pub fn discover_unregistered_lynx(paths: &StorePaths, registered: &BTreeSet<PathBuf>) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(&paths.formal_lynx) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            let is_mix_project = p.is_dir() && p.join("mix.exs").is_file();
            let is_exs_law = p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(".exs"));
            (is_mix_project || is_exs_law) && !registered.contains(p)
        })
        .collect();
    found.sort();
    found
}

/// Run all impacted formal specs declared in `<store>/formal/manifest.toml`, plus any drop-in
/// `formal/tla-ts/*.tla.ts` (for TS/JS diffs), `formal/tla-py/*.py` (for Python diffs) and `formal/lynx/` harnesses (for Elixir/Phoenix diffs).
pub fn run_formal_gate(repo_root: &Path, paths: &StorePaths, changed_files: &[String]) -> FormalOutcome {
    let mut outcome = FormalOutcome::default();
    let mut registered_paths = BTreeSet::new();

    if paths.formal_manifest.is_file() {
        let text = match std::fs::read_to_string(&paths.formal_manifest) {
            Ok(content) => content,
            Err(err) => {
                outcome
                    .blocking
                    .push(format!("verify/formal: cannot read manifest: {err}"));
                return outcome;
            }
        };
        let manifest: FormalManifest = match toml::from_str(&text) {
            Ok(parsed) => parsed,
            Err(err) => {
                outcome
                    .blocking
                    .push(format!("verify/formal: invalid manifest.toml: {err}"));
                return outcome;
            }
        };

        for entry in &manifest.spec {
            let spec_path = paths.formal.join(&entry.path);
            registered_paths.insert(spec_path.clone());
            if !spec_matches_diff(entry, changed_files) {
                continue;
            }
            let cfg_path = entry.config.as_ref().map(|cfg| paths.formal.join(cfg));
            let trace_path = entry.trace.as_ref().map(|tr| paths.cache.join(tr));
            let result = match entry.tool.as_str() {
                "tla" | "everystate" => run_everystate(&spec_path, cfg_path.as_deref(), &paths.cache),
                "tla-ts" | "tlats" => run_tla_ts(
                    &spec_path,
                    cfg_path.as_deref(),
                    entry.invariant.as_deref(),
                    repo_root,
                    &paths.cache,
                ),
                "tla-py" | "tlapy" | "tla-python" => {
                    run_tla_py(&spec_path, cfg_path.as_deref(), &entry.args, repo_root)
                }
                "quint" | "qnt" => run_quint(&spec_path, entry.invariant.as_deref(), &paths.cache),
                "lynx" | "elixir-lean" | "lean-elixir" => run_lynx(&spec_path, repo_root, &paths.cache),
                "conform" | "everystate-conform" => {
                    run_everystate_conform(&spec_path, trace_path.as_deref(), &paths.cache)
                }
                "z3" | "z3py" | "smt" => run_z3py(&spec_path, repo_root),
                "alloy" | "alloy6" => run_alloy(&spec_path, &paths.cache),
                "kani" => run_kani(&spec_path, entry.harness.as_deref()),
                "anneal" | "cargo-anneal" => run_anneal(&spec_path, repo_root),
                "lean" | "lean4" => run_lean(&spec_path),
                other => {
                    outcome
                        .not_checked
                        .push(format!("verify/formal ({}): unsupported tool `{other}`", entry.name));
                    continue;
                }
            };
            match result {
                Ok(()) => outcome.passed.push(entry.name.clone()),
                Err(err) => outcome.blocking.push(format!("verify/formal ({}): {err}", entry.name)),
            }
        }
    }

    let ts_changed = changed_files.is_empty() || changed_files.iter().any(|f| is_ts_js_path(f));
    if ts_changed {
        for spec_path in discover_unregistered_tla_ts(paths, &registered_paths) {
            let label = spec_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("tla-ts")
                .to_string();
            match run_tla_ts(&spec_path, None, None, repo_root, &paths.cache) {
                Ok(()) => outcome.passed.push(label),
                Err(err) => outcome.blocking.push(format!("verify/formal ({label}): {err}")),
            }
        }
    }

    let elixir_changed = changed_files.is_empty() || changed_files.iter().any(|f| is_elixir_path(f));
    if elixir_changed {
        for spec_path in discover_unregistered_lynx(paths, &registered_paths) {
            let label = spec_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("lynx")
                .to_string();
            match run_lynx(&spec_path, repo_root, &paths.cache) {
                Ok(()) => outcome.passed.push(label),
                Err(err) => outcome.blocking.push(format!("verify/formal ({label}): {err}")),
            }
        }
    }

    let py_changed = changed_files.is_empty() || changed_files.iter().any(|f| is_python_path(f));
    if py_changed {
        for spec_path in discover_unregistered_tla_py(paths, &registered_paths) {
            let label = spec_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("tla-py")
                .to_string();
            match run_tla_py(&spec_path, None, &[], repo_root) {
                Ok(()) => outcome.passed.push(label),
                Err(err) => outcome.blocking.push(format!("verify/formal ({label}): {err}")),
            }
        }
    }

    outcome
}
