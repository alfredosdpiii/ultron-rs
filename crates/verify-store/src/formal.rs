//! Diff-triggered formal verification runner (`everystate`/TLA+, Z3Py, Alloy 6, Kani, Lean 4).

use crate::repo_id::StorePaths;
use crate::toml_parse::from_toml_str;
use crate::tools::{CARGO_ANNEAL, EVERYSTATE, on_path, resolve_tool};
use std::path::Path;
use proc_shim::command::{Command, Output, Stdio};
use ultron_json::{
    JsonDecode, JsonDecodeError, JsonEncode, JsonMap, JsonValue, expect_object, optional_field,
    optional_field_or, require_field,
};

#[derive(Debug, Clone, Default)]
pub struct FormalManifest {
    pub spec: Vec<FormalSpecEntry>,
}

impl JsonEncode for FormalManifest {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::with_capacity(1);
        map.insert("spec".to_string(), self.spec.to_json());
        JsonValue::Object(map)
    }
}

impl JsonDecode for FormalManifest {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let obj = expect_object(value)?;
        Ok(Self {
            spec: optional_field_or(obj, "spec", Vec::new())?,
        })
    }
}

#[derive(Debug, Clone)]
pub struct FormalSpecEntry {
    pub name: String,
    pub tool: String,
    pub path: String,
    pub config: Option<String>,
    pub harness: Option<String>,
    pub trace: Option<String>,
    pub watch_prefixes: Vec<String>,
}

impl JsonEncode for FormalSpecEntry {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::with_capacity(7);
        map.insert("name".to_string(), self.name.to_json());
        map.insert("tool".to_string(), self.tool.to_json());
        map.insert("path".to_string(), self.path.to_json());
        map.insert("config".to_string(), self.config.to_json());
        map.insert("harness".to_string(), self.harness.to_json());
        map.insert("trace".to_string(), self.trace.to_json());
        map.insert("watch_prefixes".to_string(), self.watch_prefixes.to_json());
        JsonValue::Object(map)
    }
}

impl JsonDecode for FormalSpecEntry {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let obj = expect_object(value)?;
        Ok(Self {
            name: require_field(obj, "name")?,
            tool: require_field(obj, "tool")?,
            path: require_field(obj, "path")?,
            config: optional_field(obj, "config")?,
            harness: optional_field(obj, "harness")?,
            trace: optional_field(obj, "trace")?,
            watch_prefixes: optional_field_or(obj, "watch_prefixes", Vec::new())?,
        })
    }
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

fn check_exit(tool: &str, output: &Output) -> Result<(), String> {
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
    let doc = ultron_json::parse(receipt_json)
        .map_err(|err| format!("invalid alloy receipt.json: {err}"))?;
    let Some(commands) = doc.get("commands").and_then(JsonValue::as_object) else {
        return Ok(());
    };
    let mut counterexamples = Vec::new();
    for (cmd_name, entry) in commands.iter() {
        let is_check = entry.get("check").and_then(JsonValue::as_bool).unwrap_or(false)
            || cmd_name.starts_with("check");
        let has_solution = entry
            .get("solution")
            .and_then(JsonValue::as_array)
            .is_some_and(|arr| !arr.is_empty());

        if is_check && has_solution {
            counterexamples.push(cmd_name.to_string());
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
    let jar = std::env::var("ALLOY_JAR")
        .ok()
        .filter(|val| !val.trim().is_empty());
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
    let receipt_text = std::fs::read_to_string(&receipt_path)
        .map_err(|err| format!("read {}: {err}", receipt_path.display()))?;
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

fn run_everystate_conform(
    spec_path: &Path,
    trace_path: Option<&Path>,
    cache: &Path,
) -> Result<(), String> {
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
    let is_cargo_manifest = spec_path.is_file()
        && spec_path.file_name().and_then(|name| name.to_str()) == Some("Cargo.toml");
    let mut args = vec!["anneal".to_string()];
    let cwd = if is_cargo_manifest {
        args.extend(["--manifest-path".to_string(), spec_path.display().to_string()]);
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

/// Run all impacted formal specs declared in `<store>/formal/manifest.toml`.
pub fn run_formal_gate(
    repo_root: &Path,
    paths: &StorePaths,
    changed_files: &[String],
) -> FormalOutcome {
    let mut outcome = FormalOutcome::default();
    if !paths.formal_manifest.is_file() {
        return outcome;
    }
    let text = match std::fs::read_to_string(&paths.formal_manifest) {
        Ok(content) => content,
        Err(err) => {
            outcome
                .blocking
                .push(format!("verify/formal: cannot read manifest: {err}"));
            return outcome;
        }
    };
    let manifest: FormalManifest = match from_toml_str(&text) {
        Ok(parsed) => parsed,
        Err(err) => {
            outcome
                .blocking
                .push(format!("verify/formal: invalid manifest.toml: {err}"));
            return outcome;
        }
    };

    for entry in &manifest.spec {
        if !spec_matches_diff(entry, changed_files) {
            continue;
        }
        let spec_path = paths.formal.join(&entry.path);
        let cfg_path = entry.config.as_ref().map(|cfg| paths.formal.join(cfg));
        let trace_path = entry.trace.as_ref().map(|tr| paths.cache.join(tr));
        let result = match entry.tool.as_str() {
            "tla" | "everystate" => run_everystate(&spec_path, cfg_path.as_deref(), &paths.cache),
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
            Err(err) => outcome
                .blocking
                .push(format!("verify/formal ({}): {err}", entry.name)),
        }
    }
    outcome
}
