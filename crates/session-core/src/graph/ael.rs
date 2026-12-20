//! Read-only, exploration-safe `.ael/` visibility for `knowledge.contract` and `knowledge.check`.

#[cfg(test)]
use crate::json_ext::JsonExt;
use ultron_json::{JsonMap as Map, JsonValue as Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::env;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use proc_shim::command::{Command, Output, Stdio};

pub const AEL_BIN_ENV: &str = "ULTRON_AEL_BIN";
pub const AEL_AUTO_INIT_ENV: &str = "ULTRON_AEL_AUTO_INIT";
pub const MAX_AEL_PATHS: usize = 32;

const RULE_UNOWNED_FILE: &str = "bind/unowned-file";
const RULE_READONLY_SPEC: &str = "model/readonly-spec";
const STATUS_READONLY_BLOCKED: &str = "readonly_spec_blocked";
const EXIT_READONLY_SPEC: i32 = 3;
const EXIT_NO_SPEC: i32 = 70;
const MAX_SPEC_SCAN_DEPTH: usize = 16;
const MAX_SPEC_SCAN_ENTRIES: usize = 4096;
const SEVERITY_ERROR: &str = "error";
const KEY_SEVERITY: &str = "severity";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AelAvailability {
    NoSpec,
    CliMissing,
    Ready { bin: PathBuf, root: PathBuf },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AelInitOutcome {
    AlreadyInitialized,
    Initialized,
    CliMissing,
    NotGitRepo,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContractForbid {
    pub target: String,
    pub declared_by: String,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContractForbiddenEffect {
    pub entity: String,
    pub effects: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContractVerifier {
    pub entity: String,
    pub kind: String,
    pub target: String,
    pub file: Option<String>,
    pub line: Option<u64>,
    pub scope: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContractLockedAnchor {
    pub symbol: String,
    pub lines: Vec<u64>,
    pub lock_state: String,
    pub signature: Option<String>,
    pub entities: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContractRejectedAlternative {
    pub decision: String,
    pub alternative: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AelContractEntry {
    pub file: String,
    pub owned: bool,
    pub owners: Vec<String>,
    pub boundaries_enforced: bool,
    pub forbids: Vec<ContractForbid>,
    pub forbidden_effects: Vec<ContractForbiddenEffect>,
    pub verifiers: Vec<ContractVerifier>,
    pub locked_anchors: Vec<ContractLockedAnchor>,
    pub rejected_alternatives: Vec<ContractRejectedAlternative>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckDiagnostic {
    pub severity: String,
    pub rule: String,
    pub entity: Option<String>,
    pub file: Option<String>,
    pub line: Option<u64>,
    pub message: String,
    pub fix_in_code: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AelCheckReport {
    pub available: bool,
    pub reason: Option<String>,
    pub ok: bool,
    pub status: String,
    pub diagnostics: Vec<CheckDiagnostic>,
    pub ignored_unowned: usize,
}

impl AelContractEntry {
    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("file".into(), json!(self.file));
        obj.insert("owned".into(), json!(self.owned));
        obj.insert("owners".into(), json!(self.owners));
        obj.insert("boundaries_enforced".into(), json!(self.boundaries_enforced));
        obj.insert(
            "forbids".into(),
            Value::Array(
                self.forbids
                    .iter()
                    .map(|f| {
                        json!({
                            "target": f.target,
                            "declared_by": f.declared_by,
                            "reason": f.reason,
                        })
                    })
                    .collect(),
            ),
        );
        obj.insert(
            "forbidden_effects".into(),
            Value::Array(
                self.forbidden_effects
                    .iter()
                    .map(|e| json!({"entity": e.entity, "effects": e.effects}))
                    .collect(),
            ),
        );
        obj.insert(
            "verifiers".into(),
            Value::Array(
                self.verifiers
                    .iter()
                    .map(|v| {
                        json!({
                            "entity": v.entity,
                            "kind": v.kind,
                            "target": v.target,
                            "file": v.file,
                            "line": v.line,
                            "scope": v.scope,
                        })
                    })
                    .collect(),
            ),
        );
        obj.insert(
            "locked_anchors".into(),
            Value::Array(
                self.locked_anchors
                    .iter()
                    .map(|a| {
                        json!({
                            "symbol": a.symbol,
                            "lines": a.lines,
                            "lock_state": a.lock_state,
                            "signature": a.signature,
                            "entities": a.entities,
                        })
                    })
                    .collect(),
            ),
        );
        obj.insert(
            "rejected_alternatives".into(),
            Value::Array(
                self.rejected_alternatives
                    .iter()
                    .map(|r| {
                        json!({
                            "decision": r.decision,
                            "alternative": r.alternative,
                            "reason": r.reason,
                        })
                    })
                    .collect(),
            ),
        );
        if let Some(error) = &self.error {
            obj.insert("error".into(), json!(error));
        }
        Value::Object(obj)
    }
}

impl AelCheckReport {
    pub fn to_json(&self) -> Value {
        json!({
            "available": self.available,
            "reason": self.reason,
            "ok": self.ok,
            "status": self.status,
            "diagnostics": self.diagnostics.iter().map(|d| {
                json!({
                    "severity": d.severity,
                    "rule": d.rule,
                    "entity": d.entity,
                    "file": d.file,
                    "line": d.line,
                    "message": d.message,
                    "fix_in_code": d.fix_in_code,
                })
            }).collect::<Vec<_>>(),
            "ignored_unowned": self.ignored_unowned,
        })
    }
}

#[must_use]
pub fn resolve_ael_bin_with(ael_bin_env: Option<&OsStr>, path_env: Option<&OsStr>) -> Option<PathBuf> {
    if let Some(raw) = ael_bin_env
        && !raw.is_empty()
    {
        let candidate = PathBuf::from(raw);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    let path_var = path_env?;
    for dir in env::split_paths(path_var) {
        let candidate = dir.join("ael");
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            for ext in ["ael.exe", "ael.cmd"] {
                let win_candidate = dir.join(ext);
                if win_candidate.is_file() {
                    return Some(win_candidate);
                }
            }
        }
    }
    None
}

fn scan_kcl_dir(dir: &Path, depth: usize, visited: &mut usize, stack: &mut Vec<(PathBuf, usize)>) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        *visited += 1;
        if *visited > MAX_SPEC_SCAN_ENTRIES {
            return false;
        }
        if entry.file_name().as_encoded_bytes().starts_with(b".") {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if file_type.is_file() && path.extension() == Some(OsStr::new("k")) {
            return true;
        }
        if file_type.is_dir() && depth < MAX_SPEC_SCAN_DEPTH {
            stack.push((path, depth + 1));
        }
    }
    false
}

fn has_authored_kcl_spec(ael_dir: &Path) -> bool {
    let mut stack = vec![(ael_dir.to_path_buf(), 0usize)];
    let mut visited = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        if scan_kcl_dir(&dir, depth, &mut visited, &mut stack) {
            return true;
        }
        if visited > MAX_SPEC_SCAN_ENTRIES {
            return false;
        }
    }
    false
}

#[must_use]
pub fn resolve_availability_with(
    repo_root: &Path,
    ael_bin_env: Option<&OsStr>,
    path_env: Option<&OsStr>,
) -> AelAvailability {
    let ael_dir = repo_root.join(".ael");
    if !ael_dir.join("kcl.mod").is_file() || !has_authored_kcl_spec(&ael_dir) {
        return AelAvailability::NoSpec;
    }
    match resolve_ael_bin_with(ael_bin_env, path_env) {
        Some(bin) => AelAvailability::Ready {
            bin,
            root: repo_root.to_path_buf(),
        },
        None => AelAvailability::CliMissing,
    }
}

#[must_use]
pub fn resolve_availability(repo_root: &Path) -> AelAvailability {
    let ael_bin = env::var_os(AEL_BIN_ENV);
    let path = env::var_os("PATH");
    resolve_availability_with(repo_root, ael_bin.as_deref(), path.as_deref())
}

#[must_use]
pub fn auto_init_enabled(var: &dyn Fn(&str) -> Option<String>, settings: &Value) -> bool {
    if let Some(raw) = var(AEL_AUTO_INIT_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            match trimmed.to_ascii_lowercase().as_str() {
                "0" | "false" | "off" | "no" => return false,
                "1" | "true" | "on" | "yes" => return true,
                _ => {}
            }
        }
    }
    if let Some(ael) = settings.get("ael") {
        if let Some(enabled) = ael.get("auto_init").and_then(Value::as_bool) {
            return enabled;
        }
        if let Some(enabled) = ael.get("autoInit").and_then(Value::as_bool) {
            return enabled;
        }
    }
    true
}

#[must_use]
pub fn ensure_initialized_with(
    repo_root: &Path,
    ael_bin_env: Option<&OsStr>,
    path_env: Option<&OsStr>,
) -> AelInitOutcome {
    let kcl_mod = repo_root.join(".ael").join("kcl.mod");
    if kcl_mod.is_file() {
        return AelInitOutcome::AlreadyInitialized;
    }
    let Some(bin) = resolve_ael_bin_with(ael_bin_env, path_env) else {
        return AelInitOutcome::CliMissing;
    };
    let output = match run_ael(&bin, repo_root, &["init"]) {
        Ok(output) => output,
        Err(detail) => return AelInitOutcome::Failed(detail),
    };
    if output.status.success() && kcl_mod.is_file() {
        return AelInitOutcome::Initialized;
    }
    if kcl_mod.is_file() {
        return AelInitOutcome::AlreadyInitialized;
    }
    if output.status.success() {
        return AelInitOutcome::Failed("ael init succeeded without creating .ael/kcl.mod".into());
    }
    AelInitOutcome::Failed(format!(
        "ael init failed (exit {:?}): {}",
        output.status.code(),
        error_snippet(&output)
    ))
}

#[must_use]
pub fn ensure_initialized_for_cwd(cwd: &Path, ael_bin_env: Option<&OsStr>, path_env: Option<&OsStr>) -> AelInitOutcome {
    let output = match Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["rev-parse", "--show-toplevel"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        Ok(output) if output.status.success() => output,
        _ => return AelInitOutcome::NotGitRepo,
    };
    let top = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if top.is_empty() {
        return AelInitOutcome::NotGitRepo;
    }
    ensure_initialized_with(Path::new(&top), ael_bin_env, path_env)
}

#[must_use]
pub fn ensure_initialized(repo_root: &Path) -> AelInitOutcome {
    let ael_bin = env::var_os(AEL_BIN_ENV);
    let path = env::var_os("PATH");
    ensure_initialized_with(repo_root, ael_bin.as_deref(), path.as_deref())
}

pub fn validate_paths(op: &str, paths: &[String], require_non_empty: bool) -> Result<(), String> {
    if require_non_empty && paths.is_empty() {
        return Err(format!(
            "{op} paths must be a non-empty list of 1..={MAX_AEL_PATHS} relative paths"
        ));
    }
    if paths.len() > MAX_AEL_PATHS {
        return Err(format!("{op} paths takes at most {MAX_AEL_PATHS} entries"));
    }
    for path in paths {
        if !is_safe_relative_path(path) {
            return Err(format!(
                "{op} paths must be relative to the repository root without '..' or leading '-': {path:?}"
            ));
        }
    }
    Ok(())
}

fn is_safe_relative_path(path: &str) -> bool {
    let invalid_start = path.starts_with('-') || path.starts_with('/') || path.starts_with('\\');
    !path.trim().is_empty()
        && !path.contains('\0')
        && !invalid_start
        && !Path::new(path).is_absolute()
        && !path.split(['/', '\\']).any(|part| part == "..")
}

fn run_ael(bin: &Path, root: &Path, args: &[&str]) -> Result<Output, String> {
    Command::new(bin)
        .arg("--root")
        .arg(root)
        .arg("--no-daemon")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("ael: {error}"))
}

fn error_snippet(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let first = stderr.trim();
    if !first.is_empty() {
        return first.lines().next().unwrap_or(first).to_string();
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let fallback = stdout.trim();
    fallback.lines().next().unwrap_or("no output").to_string()
}

fn is_no_spec_exit(output: &Output) -> bool {
    if output.status.code() != Some(EXIT_NO_SPEC) {
        return false;
    }
    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    let stdout = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
    stderr.contains("no .k files") || stdout.contains("no .k files")
}

pub fn query_contract_with(paths: &[String], availability: AelAvailability) -> Result<Value, String> {
    let (bin, root) = match availability {
        AelAvailability::NoSpec => {
            return Ok(json!({"available": false, "reason": "no_spec", "contracts": []}));
        }
        AelAvailability::CliMissing => {
            return Ok(json!({"available": false, "reason": "cli_missing", "contracts": []}));
        }
        AelAvailability::Ready { bin, root } => (bin, root),
    };

    let mut args = vec!["contract", "--json", "--"];
    args.extend(paths.iter().map(String::as_str));
    let output = run_ael(&bin, &root, &args)?;
    if is_no_spec_exit(&output) {
        return Ok(json!({"available": false, "reason": "no_spec", "contracts": []}));
    }
    let code = output.status.code();
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !matches!(code, Some(0 | 4)) {
        return Err(format!(
            "ael contract failed (exit {code:?}): {}",
            error_snippet(&output)
        ));
    }

    let (mut entries, per_item_decisions) = parse_contract_batch(&stdout)?;
    let unique_decisions = collect_unique_decisions(&per_item_decisions);
    if !unique_decisions.is_empty() {
        let alternatives = fetch_rejected_alternatives(&bin, &root, &unique_decisions);
        attach_rejected_alternatives(&mut entries, &per_item_decisions, &alternatives);
    }

    Ok(json!({
        "available": true,
        "reason": Value::Null,
        "contracts": entries.iter().map(AelContractEntry::to_json).collect::<Vec<_>>(),
    }))
}

pub fn query_check_with(paths: &[String], availability: AelAvailability) -> Result<Value, String> {
    let (bin, root) = match availability {
        AelAvailability::NoSpec => {
            return Ok(unavailable_check("no_spec").to_json());
        }
        AelAvailability::CliMissing => {
            return Ok(unavailable_check("cli_missing").to_json());
        }
        AelAvailability::Ready { bin, root } => (bin, root),
    };

    let output = run_ael(&bin, &root, &["check", "--json"])?;
    if is_no_spec_exit(&output) {
        return Ok(unavailable_check("no_spec").to_json());
    }
    let code = output.status.code();
    if !matches!(code, Some(0 | 1 | EXIT_READONLY_SPEC)) {
        return Err(format!("ael check failed (exit {code:?}): {}", error_snippet(&output)));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let report = parse_check_report_with_stderr(&stdout, code, paths, stderr.trim())?;
    Ok(report.to_json())
}

fn unavailable_check(reason: &str) -> AelCheckReport {
    AelCheckReport {
        available: false,
        reason: Some(reason.to_string()),
        ok: true,
        status: "unavailable".to_string(),
        diagnostics: Vec::new(),
        ignored_unowned: 0,
    }
}

fn fetch_rejected_alternatives(
    bin: &Path,
    root: &Path,
    decision_ids: &[String],
) -> HashMap<String, Vec<(String, String)>> {
    let mut args = vec!["inspect", "--json", "--"];
    args.extend(decision_ids.iter().map(String::as_str));
    let Ok(output) = run_ael(bin, root, &args) else {
        return HashMap::new();
    };
    if !output.status.success() {
        return HashMap::new();
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_inspect_rejected_alternatives(&stdout)
}

fn collect_unique_decisions(per_item: &[Vec<String>]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for ids in per_item {
        for id in ids {
            if seen.insert(id.clone()) {
                out.push(id.clone());
            }
        }
    }
    out
}

pub fn attach_rejected_alternatives(
    entries: &mut [AelContractEntry],
    per_item_decisions: &[Vec<String>],
    alternatives_by_decision: &HashMap<String, Vec<(String, String)>>,
) {
    for (entry, decisions) in entries.iter_mut().zip(per_item_decisions.iter()) {
        let mut sorted = BTreeSet::new();
        for decision_id in decisions {
            if let Some(pairs) = alternatives_by_decision.get(decision_id) {
                for (alternative, reason) in pairs {
                    sorted.insert((decision_id.clone(), alternative.clone(), reason.clone()));
                }
            }
        }
        entry.rejected_alternatives = sorted
            .into_iter()
            .map(|(decision, alternative, reason)| ContractRejectedAlternative {
                decision,
                alternative,
                reason,
            })
            .collect();
    }
}

pub fn parse_contract_batch(raw: &str) -> Result<(Vec<AelContractEntry>, Vec<Vec<String>>), String> {
    let value: Value = ultron_json::from_json_str(raw).map_err(|err| format!("parse ael contract JSON: {err}"))?;
    let items = value
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| "ael contract JSON missing items array".to_string())?;

    let mut entries = Vec::with_capacity(items.len());
    let mut decisions = Vec::with_capacity(items.len());
    for item in items {
        let obj = item
            .as_object()
            .ok_or_else(|| "ael contract item must be a JSON object".to_string())?;
        let (entry, item_decisions) = parse_contract_item(obj)?;
        entries.push(entry);
        decisions.push(item_decisions);
    }
    Ok((entries, decisions))
}

fn parse_contract_item(obj: &Map) -> Result<(AelContractEntry, Vec<String>), String> {
    let file = obj.get("file").and_then(Value::as_str).unwrap_or("").to_string();
    if obj.get("status").and_then(Value::as_str) != Some("ok") {
        return Ok((error_contract_entry(file, extract_item_error(obj)), Vec::new()));
    }
    let contract = obj
        .get("contract")
        .and_then(Value::as_object)
        .ok_or_else(|| "ael contract ok item missing contract object".to_string())?;
    let owners = parse_entity_refs(contract.get("owners"));
    let entry = AelContractEntry {
        file,
        owned: !owners.is_empty(),
        owners,
        boundaries_enforced: contract
            .get("boundaries_enforced")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        forbids: parse_forbids(contract.get("forbids")),
        forbidden_effects: parse_forbidden_effects(contract.get("forbidden_effects")),
        verifiers: parse_verifiers(contract.get("verifiers"), contract.get("component_verifiers")),
        locked_anchors: parse_locked_anchors(contract.get("anchors")),
        rejected_alternatives: Vec::new(),
        error: None,
    };
    Ok((entry, parse_entity_refs(contract.get("decisions"))))
}

fn error_contract_entry(file: String, message: String) -> AelContractEntry {
    AelContractEntry {
        file,
        owned: false,
        owners: Vec::new(),
        boundaries_enforced: false,
        forbids: Vec::new(),
        forbidden_effects: Vec::new(),
        verifiers: Vec::new(),
        locked_anchors: Vec::new(),
        rejected_alternatives: Vec::new(),
        error: Some(message),
    }
}

fn extract_item_error(obj: &Map) -> String {
    match obj.get("error") {
        Some(Value::String(text)) if !text.trim().is_empty() => text.clone(),
        Some(Value::Object(err)) => {
            let code = err.get("code").and_then(Value::as_str).unwrap_or("").trim();
            let message = err.get("message").and_then(Value::as_str).unwrap_or("").trim();
            match (code.is_empty(), message.is_empty()) {
                (false, false) => format!("{code}: {message}"),
                (true, false) => message.to_string(),
                (false, true) => code.to_string(),
                (true, true) => "contract lookup failed".to_string(),
            }
        }
        _ => "contract lookup failed".to_string(),
    }
}

fn parse_entity_refs(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            item.get("entity")
                .and_then(Value::as_str)
                .or_else(|| item.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .collect()
}

fn parse_forbids(value: Option<&Value>) -> Vec<ContractForbid> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let obj = item.as_object()?;
            let target = obj.get("target").and_then(Value::as_str)?.to_string();
            let declared_by = obj.get("declared_by").and_then(Value::as_str).unwrap_or("").to_string();
            let reason = obj.get("reason").and_then(Value::as_str).map(str::to_string);
            Some(ContractForbid {
                target,
                declared_by,
                reason,
            })
        })
        .collect()
}

fn parse_forbidden_effects(value: Option<&Value>) -> Vec<ContractForbiddenEffect> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let obj = item.as_object()?;
            let entity = obj.get("entity").and_then(Value::as_str)?.to_string();
            let effects = obj
                .get("effects")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
            Some(ContractForbiddenEffect { entity, effects })
        })
        .collect()
}

fn parse_verifiers(file_verifiers: Option<&Value>, component_verifiers: Option<&Value>) -> Vec<ContractVerifier> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (raw, scope) in [(file_verifiers, "file"), (component_verifiers, "component")] {
        for item in raw.and_then(Value::as_array).into_iter().flatten() {
            let Some(obj) = item.as_object() else { continue };
            let entity = obj.get("entity").and_then(Value::as_str).unwrap_or("").to_string();
            let target = obj.get("target").and_then(Value::as_str).unwrap_or("").to_string();
            if (entity.is_empty() && target.is_empty()) || !seen.insert((entity.clone(), target.clone())) {
                continue;
            }
            out.push(ContractVerifier {
                entity,
                kind: obj.get("kind").and_then(Value::as_str).unwrap_or("").to_string(),
                target,
                file: obj.get("file").and_then(Value::as_str).map(str::to_string),
                line: obj.get("line").and_then(Value::as_u64),
                scope: scope.to_string(),
            });
        }
    }
    out
}

fn is_locked_anchor(lock_state: &str) -> bool {
    let state = lock_state.trim();
    !state.is_empty() && !matches!(state, "unlocked" | "unavailable" | "none")
}

fn parse_locked_anchors(value: Option<&Value>) -> Vec<ContractLockedAnchor> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let obj = item.as_object()?;
            let lock_state = obj.get("lock_state").and_then(Value::as_str)?.trim();
            if !is_locked_anchor(lock_state) {
                return None;
            }
            let symbol = obj.get("symbol").and_then(Value::as_str)?.to_string();
            Some(ContractLockedAnchor {
                symbol,
                lines: obj
                    .get("lines")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_u64)
                    .collect(),
                lock_state: lock_state.to_string(),
                signature: obj.get("signature").and_then(Value::as_str).map(str::to_string),
                entities: obj
                    .get("entities")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
            })
        })
        .collect()
}

pub fn parse_inspect_rejected_alternatives(raw: &str) -> HashMap<String, Vec<(String, String)>> {
    let Ok(value) = ultron_json::from_json_str::<Value>(raw) else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    for entity in value.get("entities").and_then(Value::as_array).into_iter().flatten() {
        let Some(decision_id) = format_entity_key(entity.get("key")) else {
            continue;
        };
        let Some(map) = entity
            .get("body")
            .and_then(|b| b.get("Decision"))
            .and_then(|d| d.get("rejected_alternatives"))
            .and_then(Value::as_object)
        else {
            continue;
        };
        let pairs: Vec<(String, String)> = map
            .iter()
            .map(|(alt, reason)| (alt.clone(), reason.as_str().unwrap_or("").to_string()))
            .collect();
        if !pairs.is_empty() {
            out.insert(decision_id, pairs);
        }
    }
    out
}

fn format_entity_key(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Object(obj) => {
            let id = obj.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())?;
            let kind = obj.get("kind").and_then(Value::as_str).unwrap_or("");
            if kind.is_empty() || id.starts_with(&format!("{kind}.")) {
                Some(id.to_string())
            } else {
                Some(format!("{kind}.{id}"))
            }
        }
        _ => None,
    }
}

enum DiagOutcome {
    IgnoredUnowned,
    Excluded,
    Keep(CheckDiagnostic),
}

fn classify_diagnostic(item: &Value, filters: &[String]) -> DiagOutcome {
    let Some(diag) = item.as_object() else {
        return DiagOutcome::Excluded;
    };
    let rule = diag.get("rule").and_then(Value::as_str).unwrap_or("");
    if rule == RULE_UNOWNED_FILE {
        return DiagOutcome::IgnoredUnowned;
    }
    if diag.get(KEY_SEVERITY).and_then(Value::as_str) != Some(SEVERITY_ERROR) {
        return DiagOutcome::Excluded;
    }
    let file = diag
        .get("loc")
        .and_then(|l| l.get("file"))
        .and_then(Value::as_str)
        .map(str::to_string);
    if !filters.is_empty()
        && rule != RULE_READONLY_SPEC
        && !file.as_deref().is_some_and(|f| path_matches_filter(f, filters))
    {
        return DiagOutcome::Excluded;
    }
    DiagOutcome::Keep(CheckDiagnostic {
        severity: SEVERITY_ERROR.to_string(),
        rule: rule.to_string(),
        entity: format_entity_key(diag.get("entity")),
        file,
        line: diag.get("loc").and_then(|l| l.get("line")).and_then(Value::as_u64),
        message: diag.get("message").and_then(Value::as_str).unwrap_or("").to_string(),
        fix_in_code: diag.get("fix_in_code").and_then(Value::as_str).map(str::to_string),
    })
}

pub fn parse_check_report(raw: &str, exit_code: Option<i32>, paths: &[String]) -> Result<AelCheckReport, String> {
    parse_check_report_with_stderr(raw, exit_code, paths, "")
}

fn parse_check_report_with_stderr(
    raw: &str,
    exit_code: Option<i32>,
    paths: &[String],
    stderr: &str,
) -> Result<AelCheckReport, String> {
    let readonly_exit = exit_code == Some(EXIT_READONLY_SPEC);
    let parsed = ultron_json::from_json_str::<Value>(raw);
    let obj = match parsed.as_ref().ok().and_then(Value::as_object) {
        Some(obj) => obj,
        None if readonly_exit => return Ok(readonly_spec_fallback(stderr)),
        None => {
            let detail = parsed
                .err()
                .map_or_else(|| "expected JSON object".to_string(), |e| e.to_string());
            return Err(format!("parse ael check JSON: {detail}"));
        }
    };
    let readonly_report = readonly_exit || obj.get("status").and_then(Value::as_str) == Some(STATUS_READONLY_BLOCKED);
    let Some(raw_diags) = obj.get("diagnostics").and_then(Value::as_array) else {
        return if readonly_report {
            Ok(readonly_spec_fallback(stderr))
        } else {
            Err("ael check JSON missing diagnostics array".to_string())
        };
    };

    let filters: Vec<String> = paths.iter().map(|p| normalize_rel_path(p)).collect();
    let mut kept = Vec::new();
    let mut ignored_unowned = 0;
    for item in raw_diags {
        match classify_diagnostic(item, &filters) {
            DiagOutcome::IgnoredUnowned => ignored_unowned += 1,
            DiagOutcome::Excluded => {}
            DiagOutcome::Keep(diag) => kept.push(diag),
        }
    }
    if readonly_report && kept.is_empty() {
        kept.push(readonly_spec_diagnostic(stderr));
    }
    let ok = kept.is_empty();
    let spec_modified = readonly_report || kept.iter().any(|d| d.rule == RULE_READONLY_SPEC);
    let status = match (ok, spec_modified) {
        (true, _) => "ok",
        (false, true) => "spec_modified",
        (false, false) => "violations",
    };

    Ok(AelCheckReport {
        available: true,
        reason: None,
        ok,
        status: status.to_string(),
        diagnostics: kept,
        ignored_unowned,
    })
}

fn readonly_spec_diagnostic(stderr: &str) -> CheckDiagnostic {
    let detail = stderr.lines().next().unwrap_or("").trim();
    let message = if detail.is_empty() {
        ".ael/ spec was modified relative to base (model/readonly-spec)".to_string()
    } else {
        detail.to_string()
    };
    CheckDiagnostic {
        severity: "error".to_string(),
        rule: RULE_READONLY_SPEC.to_string(),
        entity: None,
        file: None,
        line: None,
        message,
        fix_in_code: Some(
            "Revert unintended edits under .ael/ or accept spec changes intentionally outside exploration.".to_string(),
        ),
    }
}

fn readonly_spec_fallback(stderr: &str) -> AelCheckReport {
    AelCheckReport {
        available: true,
        reason: None,
        ok: false,
        status: "spec_modified".to_string(),
        diagnostics: vec![readonly_spec_diagnostic(stderr)],
        ignored_unowned: 0,
    }
}

fn normalize_rel_path(path: &str) -> String {
    let mut s = path.replace('\\', "/");
    while let Some(stripped) = s.strip_prefix("./") {
        s = stripped.to_string();
    }
    while s.ends_with('/') && s.len() > 1 {
        s.pop();
    }
    if s == "." { String::new() } else { s }
}

fn path_matches_filter(file: &str, filters: &[String]) -> bool {
    let norm = normalize_rel_path(file);
    filters.iter().any(|filter| {
        filter.is_empty()
            || norm == *filter
            || norm
                .strip_prefix(filter.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn touch(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, "").unwrap();
    }

    #[test]
    fn availability_detects_no_spec_cli_missing_and_ready() {
        let dir = crate::test_tmp::tempdir_in(jsrt::fs::temp_dir()).unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();

        assert_eq!(
            resolve_availability_with(&repo, None, Some(OsStr::new(""))),
            AelAvailability::NoSpec
        );

        touch(&repo.join(".ael/kcl.mod"));
        touch(&repo.join(".ael/system.k"));
        assert_eq!(
            resolve_availability_with(&repo, None, Some(OsStr::new(""))),
            AelAvailability::CliMissing
        );

        let bin_dir = dir.path().join("bin");
        let path_ael = bin_dir.join("ael");
        touch(&path_ael);
        assert_eq!(
            resolve_availability_with(&repo, None, Some(bin_dir.as_os_str())),
            AelAvailability::Ready {
                bin: path_ael.clone(),
                root: repo.clone(),
            }
        );

        let override_ael = dir.path().join("custom-ael");
        touch(&override_ael);
        assert_eq!(
            resolve_availability_with(&repo, Some(override_ael.as_os_str()), Some(bin_dir.as_os_str())),
            AelAvailability::Ready {
                bin: override_ael,
                root: repo.clone(),
            }
        );

        let missing_override = OsString::from(dir.path().join("does-not-exist"));
        assert_eq!(
            resolve_availability_with(&repo, Some(missing_override.as_os_str()), Some(bin_dir.as_os_str())),
            AelAvailability::Ready {
                bin: path_ael,
                root: repo,
            }
        );
    }

    #[test]
    fn path_validation_rejects_traversal_absolute_flag_empty_and_overflow() {
        assert!(validate_paths("knowledge.contract", &["src/lib.rs".into()], true).is_ok());
        assert!(validate_paths("knowledge.check", &[], false).is_ok());
        assert!(validate_paths("knowledge.contract", &[], true).is_err());

        for bad in [
            "",
            "   ",
            "/etc/passwd",
            "\\windows\\system",
            "..",
            "../outside",
            "src/../secret",
            "src\\..\\secret",
            "-flag",
            "--yes",
            "src/a\0b.rs",
        ] {
            let err = validate_paths("knowledge.contract", &[bad.to_string()], true).unwrap_err();
            assert!(err.contains("relative"), "{bad:?}: {err}");
        }

        let too_many: Vec<String> = (0..=MAX_AEL_PATHS).map(|i| format!("src/f{i}.rs")).collect();
        assert!(validate_paths("knowledge.contract", &too_many, true).is_err());
    }

    #[test]
    fn contract_parser_filters_enforced_slice_and_attaches_rejected_alternatives() {
        let raw = json!({
            "corpus_status": "complete",
            "items": [
                {
                    "status": "ok",
                    "file": "lib/api-client.ts",
                    "contract": {
                        "kind": "source",
                        "exists": true,
                        "owners": [{"entity": "component.api_transport", "glob": "lib/api-client.ts", "primary": true}],
                        "boundaries_enforced": true,
                        "forbids": [{"target": "component.pages", "declared_by": "component.api_transport", "reason": "layering", "per": []}],
                        "forbidden_effects": [{"entity": "component.api_transport", "title": "No FS", "effects": ["fs.write"]}],
                        "invariants": [{"entity": "inv.prose", "statement": "drop me"}],
                        "constraints": [{"entity": "con.prose", "statement": "drop me"}],
                        "uses": ["component.core"],
                        "also_in_scope": {"decisions": ["decision.other"]},
                        "verifiers": [
                            {"entity": "inv.csrf", "kind": "symbol", "target": "tests/a.test.ts#t1", "file": "tests/a.test.ts", "line": 12}
                        ],
                        "component_verifiers": [
                            {"entity": "inv.csrf", "kind": "symbol", "target": "tests/a.test.ts#t1", "file": "tests/a.test.ts", "line": 12},
                            {"entity": "inv.tenant", "kind": "symbol", "target": "tests/b.test.ts#t2", "file": "tests/b.test.ts", "line": 40}
                        ],
                        "anchors": [
                            {"symbol": "apiMutation", "lines": [10, 30], "lock_state": "match", "signature": "fn apiMutation()", "entities": ["op.mutate"]},
                            {"symbol": "apiQuery", "lines": [32, 50], "lock_state": "signature_changed", "signature": "fn apiQuery()", "entities": ["op.query"]},
                            {"symbol": "helper", "lines": [52, 60], "lock_state": "unlocked", "signature": "fn helper()", "entities": []},
                            {"symbol": "ghost", "lines": [62, 70], "lock_state": "unavailable", "signature": null, "entities": []}
                        ],
                        "decisions": [{"entity": "decision.phoenix_api", "via": "component.api_transport"}]
                    }
                },
                {
                    "status": "ok",
                    "file": "src/new-proto.ts",
                    "contract": {
                        "kind": "source",
                        "exists": false,
                        "owners": [],
                        "boundaries_enforced": false
                    }
                }
            ]
        })
        .to_string();

        let (mut entries, decisions) = parse_contract_batch(&raw).unwrap();
        let inspect_raw = json!({
            "entities": [
                {
                    "key": {"kind": "decision", "id": "phoenix_api"},
                    "body": {
                        "Decision": {
                            "rejected_alternatives": {
                                "supabase": "Bypasses backend tenancy",
                                "hand_types": "Drifts from OpenAPI"
                            }
                        }
                    }
                }
            ]
        })
        .to_string();
        let alts = parse_inspect_rejected_alternatives(&inspect_raw);
        attach_rejected_alternatives(&mut entries, &decisions, &alts);

        assert_eq!(entries.len(), 2);
        let owned = entries[0].to_json();
        assert_eq!(*owned.at("owned"), json!(true));
        assert_eq!(*owned.at("owners"), json!(["component.api_transport"]));
        assert_eq!(*owned.at("boundaries_enforced"), json!(true));
        assert!(owned.get("invariants").is_none());
        assert!(owned.get("constraints").is_none());
        assert!(owned.get("uses").is_none());
        assert!(owned.get("also_in_scope").is_none());
        assert!(owned.get("error").is_none());
        assert_eq!(owned.at("verifiers").as_array().unwrap().len(), 2);
        assert_eq!(*owned.at("verifiers").idx(0).at("scope"), json!("file"));
        assert_eq!(*owned.at("verifiers").idx(1).at("scope"), json!("component"));
        assert_eq!(owned.at("locked_anchors").as_array().unwrap().len(), 2);
        assert_eq!(*owned.at("locked_anchors").idx(0).at("symbol"), json!("apiMutation"));
        assert_eq!(*owned.at("locked_anchors").idx(1).at("lock_state"), json!("signature_changed"));
        assert_eq!(
            *owned.at("rejected_alternatives"),
            json!([
                {"decision": "decision.phoenix_api", "alternative": "hand_types", "reason": "Drifts from OpenAPI"},
                {"decision": "decision.phoenix_api", "alternative": "supabase", "reason": "Bypasses backend tenancy"}
            ])
        );

        let unowned = entries[1].to_json();
        assert_eq!(*unowned.at("file"), json!("src/new-proto.ts"));
        assert_eq!(*unowned.at("owned"), json!(false));
        assert_eq!(*unowned.at("owners"), json!([]));
        assert_eq!(*unowned.at("forbids"), json!([]));
        assert!(unowned.get("error").is_none());
    }

    #[test]
    fn contract_parser_preserves_good_items_on_partial_batch_error() {
        let raw = json!({
            "corpus_status": "partial",
            "items": [
                {
                    "status": "ok",
                    "file": "src/good.ts",
                    "contract": {"kind": "source", "exists": true, "owners": [], "boundaries_enforced": false}
                },
                {
                    "status": "error",
                    "file": "src/bad.ts",
                    "error": {"code": "not_found", "message": "path outside corpus"}
                }
            ]
        })
        .to_string();
        let (entries, _) = parse_contract_batch(&raw).unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries[0].error.is_none());
        assert_eq!(entries[1].error.as_deref(), Some("not_found: path outside corpus"));
    }

    #[test]
    fn check_parser_is_exploration_safe_filters_paths_and_handles_exit_3() {
        let raw = json!({
            "status": "evaluated",
            "strict": false,
            "diagnostics": [
                {
                    "severity": "error",
                    "rule": "bind/unowned-file",
                    "message": "unowned prototype",
                    "entity": null,
                    "loc": {"file": "src/proto.ts", "line": 1},
                    "fix_in_code": ""
                },
                {
                    "severity": "warning",
                    "rule": "lint/unverified-invariant",
                    "message": "warning only",
                    "entity": {"kind": "invariant", "id": "i1"},
                    "loc": {"file": "src/a.ts", "line": 2},
                    "fix_in_code": ""
                },
                {
                    "severity": "error",
                    "rule": "arch/forbidden-dep",
                    "message": "forbidden import",
                    "entity": {"kind": "component", "id": "api"},
                    "loc": {"file": "./src/sub/a.ts", "line": 9},
                    "fix_in_code": "Remove forbidden import."
                }
            ]
        })
        .to_string();

        let all = parse_check_report(&raw, Some(1), &[]).unwrap();
        assert!(!all.ok);
        assert_eq!(all.status, "violations");
        assert_eq!(all.ignored_unowned, 1);
        assert_eq!(all.diagnostics.len(), 1);
        assert_eq!(all.diagnostics[0].rule, "arch/forbidden-dep");
        assert_eq!(all.diagnostics[0].entity.as_deref(), Some("component.api"));

        let matched_prefix = parse_check_report(&raw, Some(1), &["./src/sub/".into()]).unwrap();
        assert!(!matched_prefix.ok);
        assert_eq!(matched_prefix.diagnostics.len(), 1);

        let sibling_prefix = parse_check_report(&raw, Some(1), &["src/su".into()]).unwrap();
        assert!(sibling_prefix.ok);
        assert_eq!(sibling_prefix.status, "ok");
        assert_eq!(sibling_prefix.ignored_unowned, 1);

        let unowned_only = json!({
            "status": "evaluated",
            "strict": false,
            "diagnostics": [{
                "severity": "error",
                "rule": "bind/unowned-file",
                "message": "unowned",
                "entity": null,
                "loc": {"file": "src/proto.ts", "line": 1},
                "fix_in_code": ""
            }]
        })
        .to_string();
        let ok_report = parse_check_report(&unowned_only, Some(1), &[]).unwrap();
        assert!(ok_report.ok);
        assert_eq!(ok_report.status, "ok");
        assert_eq!(ok_report.ignored_unowned, 1);

        let exit3_no_json = parse_check_report_with_stderr("", Some(3), &[], ".ael/system.k changed").unwrap();
        assert!(!exit3_no_json.ok);
        assert_eq!(exit3_no_json.status, "spec_modified");
        assert_eq!(exit3_no_json.diagnostics.len(), 1);
        assert_eq!(exit3_no_json.diagnostics[0].rule, RULE_READONLY_SPEC);
        assert!(exit3_no_json.diagnostics[0].message.contains(".ael/system.k"));
    }

    #[test]
    fn parsers_and_path_validator_never_panic_on_fuzzed_inputs() {
        fn next_u64(state: &mut u64) -> u64 {
            *state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            *state
        }
        let mut rng: u64 = 0x5EED_AE10_CAFE_BABEu64;

        let rules = [
            RULE_UNOWNED_FILE,
            "arch/forbidden-dep",
            RULE_READONLY_SPEC,
            "lint/orphan-requirement",
            "",
        ];
        let severities = ["error", "warning", "info", ""];
        let lock_states = ["match", "signature_changed", "unlocked", "unavailable", "none", ""];
        let path_frags = ["src", "lib", "..", ".", "-", "/", "\\", "a.ts", "\0", " ", "sub/"];

        for seed in 0..64u64 {
            rng ^= seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
            for _ in 0..5 {
                let mut raw = String::new();
                let len = (next_u64(&mut rng) % 48) as usize;
                for _ in 0..len {
                    let b = (next_u64(&mut rng) % 95 + 32) as u8;
                    raw.push(b as char);
                }
                let _ = parse_contract_batch(&raw);
                let _ = parse_inspect_rejected_alternatives(&raw);
                let exit_code = match next_u64(&mut rng) % 4 {
                    0 => Some(0),
                    1 => Some(1),
                    2 => Some(3),
                    _ => None,
                };
                let _ = parse_check_report(&raw, exit_code, &[]);

                let diag_count = (next_u64(&mut rng) % 6) as usize;
                let mut diags = Vec::with_capacity(diag_count);
                for _ in 0..diag_count {
                    let rule = rules[(next_u64(&mut rng) as usize) % rules.len()];
                    let sev = severities[(next_u64(&mut rng) as usize) % severities.len()];
                    diags.push(json!({
                        "severity": sev,
                        "rule": rule,
                        "entity": if next_u64(&mut rng) % 2 == 0 {
                            json!({"kind": "component", "id": "c"})
                        } else {
                            Value::Null
                        },
                        "loc": {"file": format!("src/f{}.ts", next_u64(&mut rng) % 4), "line": next_u64(&mut rng) % 100},
                        "message": "m",
                        "fix_in_code": "f",
                    }));
                }
                let report_json = json!({"status": "evaluated", "diagnostics": diags}).to_string();
                let parsed = parse_check_report(&report_json, Some(1), &[]).unwrap();
                assert_eq!(parsed.ok, parsed.diagnostics.is_empty());
                assert!(parsed.diagnostics.iter().all(|d| d.rule != RULE_UNOWNED_FILE));
                assert!(parsed.diagnostics.iter().all(|d| d.severity == "error"));

                let ls = lock_states[(next_u64(&mut rng) as usize) % lock_states.len()];
                let contract_json = json!({
                    "items": [{
                        "status": if next_u64(&mut rng) % 5 == 0 { "error" } else { "ok" },
                        "file": "src/a.ts",
                        "error": {"code": "err", "message": "bad"},
                        "contract": {
                            "owners": [],
                            "boundaries_enforced": next_u64(&mut rng) % 2 == 0,
                            "invariants": [{"statement": "prose"}],
                            "anchors": [{"symbol": "s", "lines": [1, 2], "lock_state": ls, "signature": null, "entities": []}]
                        }
                    }]
                })
                .to_string();
                let (entries, _) = parse_contract_batch(&contract_json).unwrap();
                assert_eq!(entries.len(), 1);
                assert!(entries[0].to_json().get("invariants").is_none());

                let mut candidate = String::new();
                for _ in 0..(next_u64(&mut rng) % 4) {
                    candidate.push_str(path_frags[(next_u64(&mut rng) as usize) % path_frags.len()]);
                }
                let res = validate_paths("knowledge.contract", std::slice::from_ref(&candidate), true);
                let has_parent = candidate.split(['/', '\\']).any(|part| part == "..");
                if candidate.starts_with('-') || candidate.starts_with('/') || has_parent {
                    assert!(res.is_err(), "unsafe path accepted: {candidate:?}");
                }
            }
        }
    }

    #[test]
    fn auto_init_enabled_follows_env_settings_and_default_precedence() {
        let none = |_: &str| -> Option<String> { None };
        let empty_settings = json!({});

        assert!(auto_init_enabled(&none, &empty_settings));
        assert!(!auto_init_enabled(&none, &json!({"ael": {"auto_init": false}})));
        assert!(auto_init_enabled(&none, &json!({"ael": {"auto_init": true}})));
        assert!(!auto_init_enabled(&none, &json!({"ael": {"autoInit": false}})));
        assert!(auto_init_enabled(&none, &json!({"ael": {"autoInit": true}})));

        for off in ["0", "false", "FALSE", "Off", "no", " No "] {
            let var = |k: &str| (k == AEL_AUTO_INIT_ENV).then(|| off.to_string());
            assert!(
                !auto_init_enabled(&var, &json!({"ael": {"auto_init": true}})),
                "env={off:?} should disable auto-init"
            );
        }
        for on in ["1", "true", "TRUE", "On", "yes", " Yes "] {
            let var = |k: &str| (k == AEL_AUTO_INIT_ENV).then(|| on.to_string());
            assert!(
                auto_init_enabled(&var, &json!({"ael": {"auto_init": false}})),
                "env={on:?} should enable auto-init"
            );
        }

        let blank = |k: &str| (k == AEL_AUTO_INIT_ENV).then(|| "   ".to_string());
        assert!(!auto_init_enabled(&blank, &json!({"ael": {"auto_init": false}})));
    }

    #[cfg(unix)]
    fn write_fake_init_ael(bin: &Path, log: &Path, mode: &str) {
        use std::os::unix::fs::PermissionsExt;
        let script = format!(
            r#"#!/bin/sh
printf '%s
' "$*" >> '{log}'
root=""
no_daemon=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --root) root="$2"; shift 2 ;;
    --no-daemon) no_daemon=1; shift ;;
    *) break ;;
  esac
done
if [ -z "$root" ] || [ "$no_daemon" -ne 1 ] || [ "$1" != "init" ] || [ "$#" -ne 1 ]; then
  echo "unexpected args: $*" >&2
  exit 2
fi
case "{mode}" in
  ok)
    mkdir -p "$root/.ael"
    printf '[package]
name = "demo"
' > "$root/.ael/kcl.mod"
    exit 0
    ;;
  no_file)
    exit 0
    ;;
  fail)
    echo "init boom" >&2
    exit 1
    ;;
esac
"#,
            log = log.display(),
            mode = mode,
        );
        std::fs::write(bin, script).unwrap();
        std::fs::set_permissions(bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn ensure_initialized_is_idempotent_checks_cli_and_passes_exact_init_args() {
        let dir = crate::test_tmp::tempdir_in(jsrt::fs::temp_dir()).unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();

        assert_eq!(
            ensure_initialized_with(&repo, None, Some(OsStr::new(""))),
            AelInitOutcome::CliMissing
        );

        let fake_bin = dir.path().join("fake-ael");
        let log_path = dir.path().join("init.log");
        write_fake_init_ael(&fake_bin, &log_path, "ok");

        assert_eq!(
            ensure_initialized_with(&repo, Some(fake_bin.as_os_str()), Some(OsStr::new(""))),
            AelInitOutcome::Initialized
        );
        assert!(repo.join(".ael/kcl.mod").is_file());
        let logged = std::fs::read_to_string(&log_path).unwrap();
        assert_eq!(logged.trim(), format!("--root {} --no-daemon init", repo.display()));

        assert_eq!(
            ensure_initialized_with(&repo, Some(fake_bin.as_os_str()), Some(OsStr::new(""))),
            AelInitOutcome::AlreadyInitialized
        );
        let logged_after = std::fs::read_to_string(&log_path).unwrap();
        assert_eq!(logged_after.lines().count(), 1, "second call must not spawn ael");

        let pre_init = dir.path().join("pre-init");
        touch(&pre_init.join(".ael/kcl.mod"));
        let untouched_log = dir.path().join("untouched.log");
        let pre_bin = dir.path().join("pre-ael");
        write_fake_init_ael(&pre_bin, &untouched_log, "fail");
        assert_eq!(
            ensure_initialized_with(&pre_init, Some(pre_bin.as_os_str()), Some(OsStr::new(""))),
            AelInitOutcome::AlreadyInitialized
        );
        assert!(
            !untouched_log.exists(),
            "existing .ael/kcl.mod must run zero subprocesses"
        );

        let fail_repo = dir.path().join("fail-repo");
        std::fs::create_dir_all(&fail_repo).unwrap();
        let fail_bin = dir.path().join("fail-ael");
        let fail_log = dir.path().join("fail.log");
        write_fake_init_ael(&fail_bin, &fail_log, "fail");
        let failed = ensure_initialized_with(&fail_repo, Some(fail_bin.as_os_str()), Some(OsStr::new("")));
        assert!(
            matches!(failed, AelInitOutcome::Failed(ref msg) if msg.contains("init boom")),
            "{failed:?}"
        );

        let no_file_repo = dir.path().join("no-file-repo");
        std::fs::create_dir_all(&no_file_repo).unwrap();
        let no_file_bin = dir.path().join("no-file-ael");
        let no_file_log = dir.path().join("no-file.log");
        write_fake_init_ael(&no_file_bin, &no_file_log, "no_file");
        let missing_mod = ensure_initialized_with(&no_file_repo, Some(no_file_bin.as_os_str()), Some(OsStr::new("")));
        assert!(matches!(missing_mod, AelInitOutcome::Failed(_)), "{missing_mod:?}");
    }

    #[cfg(unix)]
    #[test]
    fn ensure_initialized_for_cwd_detects_non_git_and_initializes_git_root() {
        let dir = crate::test_tmp::tempdir_in(jsrt::fs::temp_dir()).unwrap();
        let plain = dir.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        let fake_bin = dir.path().join("fake-ael");
        let log_path = dir.path().join("cwd.log");
        write_fake_init_ael(&fake_bin, &log_path, "ok");

        assert_eq!(
            ensure_initialized_for_cwd(&plain, Some(fake_bin.as_os_str()), Some(OsStr::new(""))),
            AelInitOutcome::NotGitRepo
        );
        assert!(!log_path.exists());

        let repo = dir.path().join("git-repo");
        let nested = repo.join("a/b");
        std::fs::create_dir_all(&nested).unwrap();
        let status = Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(&repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());

        assert_eq!(
            ensure_initialized_for_cwd(&nested, Some(fake_bin.as_os_str()), Some(OsStr::new(""))),
            AelInitOutcome::Initialized
        );
        assert!(repo.join(".ael/kcl.mod").is_file());
        assert_eq!(
            ensure_initialized_for_cwd(&nested, Some(fake_bin.as_os_str()), Some(OsStr::new(""))),
            AelInitOutcome::AlreadyInitialized
        );
    }

    #[cfg(unix)]
    #[test]
    fn empty_initialized_ael_reports_no_spec_keeps_init_idempotent_and_handles_exit_70() {
        use std::os::unix::fs::PermissionsExt;

        let dir = crate::test_tmp::tempdir_in(jsrt::fs::temp_dir()).unwrap();
        let repo = dir.path().join("repo");
        touch(&repo.join(".ael/kcl.mod"));
        touch(&repo.join(".ael/.gitignore"));
        touch(&repo.join(".ael/.gen/ael/base.k"));
        touch(&repo.join(".ael/.hidden.k"));

        let fake_bin = dir.path().join("fake-ael-exit70");
        let log_path = dir.path().join("exit70.log");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\necho 'error: no .k files found' >&2\nexit 70\n",
            log_path.display()
        );
        std::fs::write(&fake_bin, script).unwrap();
        std::fs::set_permissions(&fake_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(
            ensure_initialized_with(&repo, Some(fake_bin.as_os_str()), Some(OsStr::new(""))),
            AelInitOutcome::AlreadyInitialized
        );
        assert!(
            !log_path.exists(),
            "already-initialized repo without authored .k files must not re-run ael init"
        );

        let avail = resolve_availability_with(&repo, Some(fake_bin.as_os_str()), Some(OsStr::new("")));
        assert_eq!(avail, AelAvailability::NoSpec);

        let paths = vec!["src/lib.rs".to_string()];
        assert_eq!(
            query_contract_with(&paths, avail.clone()).unwrap(),
            json!({"available": false, "reason": "no_spec", "contracts": []})
        );
        assert_eq!(
            query_check_with(&[], avail).unwrap(),
            unavailable_check("no_spec").to_json()
        );
        assert!(!log_path.exists(), "NoSpec availability must not invoke ael");

        let ready = AelAvailability::Ready {
            bin: fake_bin.clone(),
            root: repo.clone(),
        };
        assert_eq!(
            query_contract_with(&paths, ready.clone()).unwrap(),
            json!({"available": false, "reason": "no_spec", "contracts": []})
        );
        assert_eq!(
            query_check_with(&[], ready).unwrap(),
            unavailable_check("no_spec").to_json()
        );
        let logged = std::fs::read_to_string(&log_path).unwrap();
        assert_eq!(
            logged.lines().count(),
            2,
            "expected direct exit-70 fallback calls: {logged}"
        );

        touch(&repo.join(".ael/specs/system.k"));
        assert_eq!(
            resolve_availability_with(&repo, Some(fake_bin.as_os_str()), Some(OsStr::new(""))),
            AelAvailability::Ready {
                bin: fake_bin,
                root: repo,
            }
        );
    }
}
