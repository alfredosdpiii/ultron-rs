//! Contract & golden/snapshot test runner stored in `<store>/contracts/`.
//!
//! Supports:
//! - Automatic OpenAPI breaking-change detection via `oasdiff` when an OpenAPI spec changed
//! - Custom contract/golden commands declared in `<store>/contracts/manifest.toml`

use crate::repo_id::StorePaths;
use crate::toml_parse::from_toml_str;
use crate::tools::{OASDIFF, resolve_tool};
use std::path::Path;
use proc_shim::command::{Command, Stdio};
use ultron_json::{
    JsonDecode, JsonDecodeError, JsonEncode, JsonMap, JsonValue, expect_object, optional_field_or,
    require_field,
};

#[derive(Debug, Clone, Default)]
pub struct ContractsManifest {
    pub check: Vec<ContractCheck>,
}

impl JsonEncode for ContractsManifest {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::with_capacity(1);
        map.insert("check".to_string(), self.check.to_json());
        JsonValue::Object(map)
    }
}

impl JsonDecode for ContractsManifest {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let obj = expect_object(value)?;
        Ok(Self {
            check: optional_field_or(obj, "check", Vec::new())?,
        })
    }
}

#[derive(Debug, Clone)]
pub struct ContractCheck {
    pub name: String,
    pub command: String,
    pub watch_prefixes: Vec<String>,
}

impl JsonEncode for ContractCheck {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::with_capacity(3);
        map.insert("name".to_string(), self.name.to_json());
        map.insert("command".to_string(), self.command.to_json());
        map.insert("watch_prefixes".to_string(), self.watch_prefixes.to_json());
        JsonValue::Object(map)
    }
}

impl JsonDecode for ContractCheck {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let obj = expect_object(value)?;
        Ok(Self {
            name: require_field(obj, "name")?,
            command: require_field(obj, "command")?,
            watch_prefixes: optional_field_or(obj, "watch_prefixes", Vec::new())?,
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct ContractsOutcome {
    pub blocking: Vec<String>,
    pub passed: Vec<String>,
    pub not_checked: Vec<String>,
}

/// True when `path` looks like an OpenAPI/Swagger specification file.
pub fn is_openapi_spec(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let is_schema_ext =
        lower.ends_with(".yaml") || lower.ends_with(".yml") || lower.ends_with(".json");
    is_schema_ext && (lower.contains("openapi") || lower.contains("swagger"))
}

fn check_openapi_breaking(
    repo_root: &Path,
    paths: &StorePaths,
    base: &str,
    rel_path: &str,
    outcome: &mut ContractsOutcome,
) {
    let Some(cmd_spec) = resolve_tool(&OASDIFF) else {
        outcome.not_checked.push(format!(
            "verify/contracts ({rel_path}): oasdiff not installed and mise unavailable"
        ));
        return;
    };

    let Ok(base_out) = Command::new("git")
        .args(["show", &format!("{base}:{rel_path}")])
        .current_dir(repo_root)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return;
    };

    if !base_out.status.success() {
        return;
    }

    let ext = Path::new(rel_path)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("yaml");
    let base_file = paths.cache.join(format!("openapi-base.{ext}"));
    if std::fs::write(&base_file, &base_out.stdout).is_err() {
        return;
    }

    let head_file = repo_root.join(rel_path);
    let args = vec![
        "breaking".to_string(),
        "--fail-on".to_string(),
        "ERR".to_string(),
        base_file.to_string_lossy().to_string(),
        head_file.to_string_lossy().to_string(),
    ];

    match cmd_spec.command(&args, repo_root).output() {
        Ok(out) if out.status.success() => outcome.passed.push(format!("openapi:{rel_path}")),
        Ok(out) => {
            let detail = String::from_utf8_lossy(&out.stdout);
            outcome.blocking.push(format!(
                "verify/contracts (openapi:{rel_path}): breaking API change detected ({})",
                detail.lines().next().unwrap_or("oasdiff failed").trim()
            ));
        }
        Err(err) => outcome
            .not_checked
            .push(format!("verify/contracts (openapi:{rel_path}): spawn oasdiff: {err}")),
    }
}

fn matches_diff(prefixes: &[String], changed_files: &[String]) -> bool {
    prefixes.is_empty()
        || changed_files
            .iter()
            .any(|path| prefixes.iter().any(|pref| path.starts_with(pref.as_str())))
}

/// Run OpenAPI breaking-change checks and `<store>/contracts/manifest.toml` checks.
pub fn run_contracts_gate(
    repo_root: &Path,
    paths: &StorePaths,
    base: &str,
    changed_files: &[String],
) -> ContractsOutcome {
    let mut outcome = ContractsOutcome::default();

    for rel in changed_files.iter().filter(|path| is_openapi_spec(path)) {
        check_openapi_breaking(repo_root, paths, base, rel, &mut outcome);
    }

    let manifest_path = paths.contracts.join("manifest.toml");
    if !manifest_path.is_file() {
        return outcome;
    }
    let Ok(text) = std::fs::read_to_string(&manifest_path) else {
        outcome
            .blocking
            .push("verify/contracts: cannot read contracts/manifest.toml".to_string());
        return outcome;
    };
    let manifest: ContractsManifest = match from_toml_str(&text) {
        Ok(parsed) => parsed,
        Err(err) => {
            outcome
                .blocking
                .push(format!("verify/contracts: invalid manifest.toml: {err}"));
            return outcome;
        }
    };

    for check in &manifest.check {
        if !matches_diff(&check.watch_prefixes, changed_files) {
            continue;
        }
        let out = Command::new("sh")
            .args(["-c", &check.command])
            .current_dir(repo_root)
            .env("ULTRON_CONTRACTS_DIR", &paths.contracts)
            .stdin(Stdio::null())
            .output();
        match out {
            Ok(res) if res.status.success() => outcome.passed.push(check.name.clone()),
            Ok(res) => outcome.blocking.push(format!(
                "verify/contracts ({}): failed (exit {})",
                check.name,
                res.status.code().unwrap_or(1)
            )),
            Err(err) => outcome
                .blocking
                .push(format!("verify/contracts ({}): spawn failed: {err}", check.name)),
        }
    }
    outcome
}
