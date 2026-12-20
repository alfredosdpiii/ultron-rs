use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use proc_shim::command::{Command, Output, Stdio};

use ultron_json::{JsonValue, from_json_str, impl_json_struct};

use crate::ael::{
    AelAuditSummary, AelCodeBinding, AelDiagnostic, AelDiagnosticKind, AelEntity,
    AelEntityKind, AelFileContract, AelForbidRule, AelGlobBind, AelRef, AelSymbolBind,
    AelUseRule,
};
use crate::discover::{DiscoveredComponent, DiscoveredGraph};
use crate::model::{Error, InvariantItem};
use crate::spec::ArchitectureSpec;

const KCL_KEYWORDS: &[&str] = &[
    "all",
    "and",
    "any",
    "as",
    "assert",
    "check",
    "elif",
    "else",
    "false",
    "filter",
    "final",
    "for",
    "if",
    "import",
    "in",
    "is",
    "lambda",
    "map",
    "mixin",
    "none",
    "not",
    "or",
    "protocol",
    "rule",
    "schema",
    "true",
    "type",
    "undefined",
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AelCheckParsed {
    pub status: String,
    pub diagnostics: Vec<AelDiagnostic>,
    pub modeled_public_symbols: usize,
    pub total_public_symbols: usize,
    pub coverage_label: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AelReconcileParsed {
    pub owned_files: usize,
    pub unowned_files: usize,
    pub unowned_prefixes: Vec<String>,
}

struct RawInspectResponse {
    matches: Vec<RawInspectMatch>,
}

impl_json_struct!(RawInspectResponse {
    required matches: "matches",
});

struct RawInspectMatch {
    entity: Option<RawInspectEntity>,
    impl_binding: Option<RawImplBinding>,
}

impl_json_struct!(RawInspectMatch {
    default entity: "entity" = None,
    default impl_binding: "impl_binding" = None,
});

struct RawInspectEntity {
    key: RawEntityKey,
    title: String,
    statement: String,
    description: String,
    rationale: String,
    body: BTreeMap<String, JsonValue>,
    impl_binding: Option<RawImplBinding>,
}

impl_json_struct!(RawInspectEntity {
    required key: "key",
    default title: "title" = String::new(),
    default statement: "statement" = String::new(),
    default description: "description" = String::new(),
    default rationale: "rationale" = String::new(),
    default body: "body" = BTreeMap::new(),
    default impl_binding: "impl_binding" = None,
});

struct RawEntityKey {
    kind: String,
    id: String,
}

impl_json_struct!(RawEntityKey {
    required kind: "kind",
    required id: "id",
});

struct RawImplBinding {
    owns: Vec<JsonValue>,
    code: Vec<JsonValue>,
    verifiers: Vec<JsonValue>,
    verified_by: Vec<JsonValue>,
}

impl_json_struct!(RawImplBinding {
    default owns: "owns" = Vec::new(),
    default code: "code" = Vec::new(),
    default verifiers: "verifiers" = Vec::new(),
    default verified_by: "verified_by" = Vec::new(),
});

struct RawCheckResponse {
    status: String,
    diagnostics: Vec<RawCheckDiagnostic>,
    coverage: Option<RawCoverage>,
    coverage_label: Option<String>,
}

impl_json_struct!(RawCheckResponse {
    required status: "status",
    default diagnostics: "diagnostics" = Vec::new(),
    default coverage: "coverage" = None,
    default coverage_label: "coverage_label" = None,
});

struct RawCoverage {
    modeled_public_symbols: usize,
    total_public_symbols: usize,
}

impl_json_struct!(RawCoverage {
    default modeled_public_symbols: "modeled_public_symbols" = 0,
    default total_public_symbols: "total_public_symbols" = 0,
});

struct RawCheckDiagnostic {
    severity: Option<String>,
    rule: Option<String>,
    message: String,
    entity: Option<JsonValue>,
    loc: Option<RawLoc>,
    fix_in_code: Option<String>,
    escalate_hint: Option<String>,
    doc: Option<String>,
}

impl_json_struct!(RawCheckDiagnostic {
    default severity: "severity" = None,
    default rule: "rule" = None,
    required message: "message",
    default entity: "entity" = None,
    default loc: "loc" = None,
    default fix_in_code: "fix_in_code" = None,
    default escalate_hint: "escalate_hint" = None,
    default doc: "doc" = None,
});

struct RawLoc {
    file: Option<String>,
    line: Option<usize>,
}

impl_json_struct!(RawLoc {
    default file: "file" = None,
    default line: "line" = None,
});

struct RawReconcileResponse {
    owned_files: Option<usize>,
    unowned_files: Option<usize>,
    unowned_prefixes: Option<RawPagedItems>,
}

impl_json_struct!(RawReconcileResponse {
    default owned_files: "owned_files" = None,
    default unowned_files: "unowned_files" = None,
    default unowned_prefixes: "unowned_prefixes" = None,
});

struct RawPagedItems {
    items: Vec<JsonValue>,
}

impl_json_struct!(RawPagedItems {
    default items: "items" = Vec::new(),
});

struct RawMapResponse {
    lock_status: Option<String>,
}

impl_json_struct!(RawMapResponse {
    default lock_status: "lock_status" = None,
});

struct RawScanResponse {
    groups: Option<RawScanGroups>,
}

impl_json_struct!(RawScanResponse {
    default groups: "groups" = None,
});

struct RawScanGroups {
    items: Vec<RawScanGroupItem>,
}

impl_json_struct!(RawScanGroups {
    default items: "items" = Vec::new(),
});

struct RawScanGroupItem {
    group: String,
}

impl_json_struct!(RawScanGroupItem {
    default group: "group" = String::new(),
});

struct RawContractResponse {
    items: Vec<RawContractItem>,
}

impl_json_struct!(RawContractResponse {
    default items: "items" = Vec::new(),
});

struct RawContractItem {
    status: String,
    file: Option<String>,
    error: Option<String>,
    message: Option<String>,
    contract: Option<RawContractBody>,
}

impl_json_struct!(RawContractItem {
    default status: "status" = String::new(),
    default file: "file" = None,
    default error: "error" = None,
    default message: "message" = None,
    default contract: "contract" = None,
});

struct RawContractBody {
    owners: Vec<JsonValue>,
    forbids: Vec<JsonValue>,
    invariants: Vec<JsonValue>,
    verifiers: Vec<JsonValue>,
}

impl_json_struct!(RawContractBody {
    default owners: "owners" = Vec::new(),
    default forbids: "forbids" = Vec::new(),
    default invariants: "invariants" = Vec::new(),
    default verifiers: "verifiers" = Vec::new(),
});

/// Locates the `ael` binary on `PATH`.
#[must_use]
pub fn resolve_ael_bin() -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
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

/// Probes whether `ael` is installed and parses its version string (e.g. `"0.1.0"`).
#[must_use]
pub fn probe_ael_cli() -> (bool, Option<String>) {
    let Some(bin) = resolve_ael_bin() else {
        return (false, None);
    };
    let Ok(output) = Command::new(bin).arg("--version").stdin(Stdio::null()).output() else {
        return (false, None);
    };
    if !output.status.success() {
        return (false, None);
    }
    let raw = String::from_utf8_lossy(&output.stdout);
    let trimmed = raw.trim();
    let version = trimmed
        .strip_prefix("ael ")
        .unwrap_or(trimmed)
        .split_whitespace()
        .next()
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    (true, version)
}

/// Parses `ael inspect --all --json` output into workbench entities and code bindings.
pub fn parse_inspect_all_json(json: &str) -> Result<(Vec<AelEntity>, Vec<AelCodeBinding>), Error> {
    let parsed: RawInspectResponse =
        from_json_str(json).map_err(|err| Error(format!("parse ael inspect JSON: {err}")))?;

    let mut entities = Vec::new();
    let mut bindings = Vec::new();
    for item in parsed.matches {
        let Some(mut raw_entity) = item.entity else {
            continue;
        };
        let raw_binding = item.impl_binding.or_else(|| raw_entity.impl_binding.take());
        let Some(entity) = convert_inspect_entity(raw_entity) else {
            continue;
        };
        let target_ref = AelRef::new(entity.kind.ref_kind(), entity.id.clone());
        if let Some(binding) = raw_binding.and_then(|b| convert_impl_binding(target_ref, b)) {
            bindings.push(binding);
        }
        entities.push(entity);
    }
    Ok((entities, bindings))
}

/// Parses `ael check --json` output into diagnostics and symbol coverage.
pub fn parse_check_json(json: &str) -> Result<AelCheckParsed, Error> {
    let parsed: RawCheckResponse =
        from_json_str(json).map_err(|err| Error(format!("parse ael check JSON: {err}")))?;
    let diagnostics = parsed.diagnostics.into_iter().map(convert_check_diagnostic).collect();
    let cov = parsed.coverage.unwrap_or(RawCoverage {
        modeled_public_symbols: 0,
        total_public_symbols: 0,
    });
    Ok(AelCheckParsed {
        status: parsed.status,
        diagnostics,
        modeled_public_symbols: cov.modeled_public_symbols,
        total_public_symbols: cov.total_public_symbols,
        coverage_label: parsed.coverage_label,
    })
}

/// Parses `ael reconcile --json` output into file ownership counts and unowned prefixes.
pub fn parse_reconcile_json(json: &str) -> Result<AelReconcileParsed, Error> {
    let parsed: RawReconcileResponse =
        from_json_str(json).map_err(|err| Error(format!("parse ael reconcile JSON: {err}")))?;
    if parsed.owned_files.is_none() && parsed.unowned_files.is_none() {
        return Err(Error("ael reconcile JSON missing ownership counts".to_string()));
    }
    let unowned_prefixes = parsed
        .unowned_prefixes
        .map_or_else(Vec::new, |p| p.items.iter().filter_map(extract_prefix_item).collect());
    Ok(AelReconcileParsed {
        owned_files: parsed.owned_files.unwrap_or(0),
        unowned_files: parsed.unowned_files.unwrap_or(0),
        unowned_prefixes,
    })
}

/// Extracts `lock_status` (e.g. `"ok"` | `"missing"` | `"stale"`) from `ael map --json`.
/// Normalizes `ael 0.1.0`'s `"present"` lock status to the wire contract's `"ok"`.
#[must_use]
pub fn parse_map_json(json: &str) -> Option<String> {
    let raw = from_json_str::<RawMapResponse>(json).ok()?.lock_status?;
    Some(if raw == "present" { "ok".to_string() } else { raw })
}

/// Parses `ael scan --group-by file --section groups --limit 0 --git-window 0 --json`
/// into the set of repository-relative file paths indexed by `ael`.
pub fn parse_scan_indexed_files_json(json: &str) -> Result<BTreeSet<String>, Error> {
    let parsed: RawScanResponse =
        from_json_str(json).map_err(|err| Error(format!("parse ael scan JSON: {err}")))?;
    let groups = parsed
        .groups
        .ok_or_else(|| Error("ael scan JSON missing groups".to_string()))?;
    let files = groups
        .items
        .into_iter()
        .map(|item| clean_rel_glob(&item.group))
        .filter(|path| !path.is_empty())
        .collect();
    Ok(files)
}

/// Parses `ael contract --json <file>` into [`AelFileContract`], never panicking on malformed input.
#[must_use]
pub fn parse_contract_json(path: &str, json: &str, raw_markdown: String) -> AelFileContract {
    let parsed: RawContractResponse = match from_json_str(json) {
        Ok(val) => val,
        Err(err) => return contract_error(path, raw_markdown, format!("parse ael contract JSON: {err}")),
    };
    let Some(item) = parsed.items.into_iter().next() else {
        return contract_error(path, raw_markdown, "ael contract JSON returned no items".to_string());
    };
    if item.status != "ok" {
        let msg = item
            .error
            .or(item.message)
            .unwrap_or_else(|| "contract lookup failed".to_string());
        return contract_error(path, raw_markdown, msg);
    }
    let Some(body) = item.contract else {
        return contract_error(
            path,
            raw_markdown,
            "ael contract item missing `contract` payload".to_string(),
        );
    };
    AelFileContract {
        path: item.file.unwrap_or_else(|| path.to_string()),
        available: true,
        owners: body.owners.iter().filter_map(format_contract_owner).collect(),
        forbids: body.forbids.iter().filter_map(format_contract_forbid).collect(),
        invariants: body.invariants.iter().filter_map(format_contract_invariant).collect(),
        verifiers: body.verifiers.iter().filter_map(extract_verifier_entry).collect(),
        raw_markdown,
        error: None,
    }
}

/// Renders valid `ael 0.1.0` KCL (`.ael/system.k`) from a discovered repository graph.
#[must_use]
pub fn render_official_kcl(
    discovered: &DiscoveredGraph,
    spec: Option<&ArchitectureSpec>,
    invariants: &[InvariantItem],
) -> String {
    render_official_kcl_for_indexed_files(discovered, spec, invariants, None)
}

/// Renders valid `ael 0.1.0` KCL (`.ael/system.k`), optionally constraining `impl.Bind` globs
/// to files indexed by `ael scan`.
#[must_use]
pub fn render_official_kcl_for_indexed_files(
    discovered: &DiscoveredGraph,
    spec: Option<&ArchitectureSpec>,
    invariants: &[InvariantItem],
    indexed_files: Option<&BTreeSet<String>>,
) -> String {
    let (forbids_by_comp, paths_by_comp) = index_arch_spec(spec);
    let comp_slugs = build_component_slugs(discovered);
    let mut used_idents = BTreeSet::new();
    let mut out = String::from("import ael\nimport ael.ref\nimport ael.impl\n");

    render_all_components_kcl(&mut out, discovered, &comp_slugs, &forbids_by_comp, &mut used_idents);
    render_invariants_kcl(&mut out, invariants, discovered, &comp_slugs, &mut used_idents);
    render_bindings_kcl(
        &mut out,
        discovered,
        &comp_slugs,
        &paths_by_comp,
        indexed_files,
        &mut used_idents,
    );
    out
}

/// Runs the official `ael` CLI against `repo_root/.ael/` when both `.ael/kcl.mod` and `ael` exist.
pub fn audit_with_ael_cli(
    repo_root: &Path,
    accept_spec_changes: bool,
) -> Result<Option<AelAuditSummary>, Error> {
    if !repo_root.join(".ael/kcl.mod").is_file() {
        return Ok(None);
    }
    let Some(bin) = resolve_ael_bin() else {
        return Ok(None);
    };

    let mut extra_diags = Vec::new();
    let inspect_out = run_ael(&bin, repo_root, &["inspect", "--all", "--json"])?;
    let inspect_json = String::from_utf8_lossy(&inspect_out.stdout);
    let (entities, bindings) = match parse_inspect_all_json(&inspect_json) {
        Ok(parsed) => parsed,
        Err(err) => {
            extra_diags.push(cli_error_diag("ael/inspect-failed", err.to_string()));
            (Vec::new(), Vec::new())
        }
    };

    let check_parsed =
        run_and_parse_check(&bin, repo_root, accept_spec_changes, &mut extra_diags)?;
    let reconcile_parsed = run_ael(&bin, repo_root, &["reconcile", "--json"])
        .ok()
        .and_then(|o| parse_reconcile_json(&String::from_utf8_lossy(&o.stdout)).ok())
        .unwrap_or_default();
    let lock_status = run_ael(&bin, repo_root, &["map", "--json"])
        .ok()
        .and_then(|o| parse_map_json(&String::from_utf8_lossy(&o.stdout)));

    let entity_counts = count_entities_by_kind(&entities);
    let (spec_files, raw_source) = read_ael_dir_sources(repo_root);
    let mut diagnostics = check_parsed.diagnostics;
    diagnostics.extend(extra_diags);

    Ok(Some(AelAuditSummary {
        spec_present: true,
        spec_path: ".ael/".to_string(),
        entity_counts,
        owned_files: reconcile_parsed.owned_files,
        total_files: reconcile_parsed.owned_files + reconcile_parsed.unowned_files,
        unowned_files: reconcile_parsed.unowned_prefixes,
        owned_public_symbols: check_parsed.modeled_public_symbols,
        total_public_symbols: check_parsed.total_public_symbols,
        diagnostics,
        entities,
        bindings,
        raw_source,
        engine: "ael-cli".to_string(),
        cli_available: true,
        cli_version: probe_ael_cli().1,
        lock_status,
        coverage_label: check_parsed.coverage_label,
        spec_files,
    }))
}

/// Initializes `.ael/` via `ael init --no-daemon` (if absent) and writes `.ael/system.k`.
pub fn init_and_draft_official_ael(
    repo_root: &Path,
    discovered: &DiscoveredGraph,
    spec: Option<&ArchitectureSpec>,
    invariants: &[InvariantItem],
) -> Result<PathBuf, Error> {
    let bin = resolve_ael_bin().ok_or_else(|| Error("`ael` CLI not found on PATH".to_string()))?;
    if !repo_root.join(".ael/kcl.mod").is_file() {
        let init_out = run_ael(&bin, repo_root, &["init"])?;
        if !init_out.status.success() {
            let stderr = String::from_utf8_lossy(&init_out.stderr);
            let stdout = String::from_utf8_lossy(&init_out.stdout);
            return Err(Error(format!(
                "ael init failed (exit {:?}): {}{}",
                init_out.status.code(),
                stderr.trim(),
                stdout.trim()
            )));
        }
    }

    let indexed_files = query_ael_indexed_files(&bin, repo_root);
    let kcl_body = render_official_kcl_for_indexed_files(
        discovered,
        spec,
        invariants,
        indexed_files.as_ref(),
    );
    let system_k = repo_root.join(".ael/system.k");
    if let Some(parent) = system_k.parent() {
        fs::create_dir_all(parent)?;
    }
    jsrt::fs::atomic_write(&system_k, kcl_body.as_bytes())
        .map_err(|err| Error(format!("write .ael/system.k: {err}")))?;
    let _ = run_ael(&bin, repo_root, &["lock"]);
    Ok(system_k)
}

/// Runs `ael lock --no-daemon` in `repo_root`.
pub fn run_ael_lock(repo_root: &Path) -> Result<String, Error> {
    let bin = resolve_ael_bin().ok_or_else(|| Error("`ael` CLI not found on PATH".to_string()))?;
    let out = run_ael(&bin, repo_root, &["lock"])?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let detail = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        return Err(Error(format!(
            "ael lock failed (exit {:?}): {detail}",
            out.status.code()
        )));
    }
    Ok(stdout)
}

/// Runs `ael inspect --all --json` (read-only, no token cap) and returns the raw JSON document.
pub fn inspect_all_json(repo_root: &Path) -> Result<String, Error> {
    let bin = resolve_ael_bin().ok_or_else(|| Error("`ael` CLI not found on PATH".to_string()))?;
    let out = run_ael(&bin, repo_root, &["inspect", "--all", "--json", "--max-tokens", "0"])?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(Error(format!(
            "ael inspect failed: {}",
            stderr.lines().next().unwrap_or("no output")
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Queries `ael contract --json --no-daemon <rel_path>` and markdown fallback for one file.
#[must_use]
pub fn query_ael_file_contract(repo_root: &Path, rel_path: &str) -> AelFileContract {
    if !repo_root.join(".ael/kcl.mod").is_file() {
        return contract_error(rel_path, String::new(), ".ael/kcl.mod not found".to_string());
    }
    let Some(bin) = resolve_ael_bin() else {
        return contract_error(rel_path, String::new(), "`ael` CLI not found on PATH".to_string());
    };
    let md = run_ael(&bin, repo_root, &["contract", rel_path])
        .ok()
        .map_or_else(String::new, |o| String::from_utf8_lossy(&o.stdout).into_owned());
    match run_ael(&bin, repo_root, &["contract", "--json", rel_path]) {
        Ok(out) => parse_contract_json(rel_path, &String::from_utf8_lossy(&out.stdout), md),
        Err(err) => contract_error(rel_path, md, err.to_string()),
    }
}

fn contract_error(path: &str, raw_markdown: String, message: String) -> AelFileContract {
    AelFileContract {
        path: path.to_string(),
        available: false,
        raw_markdown,
        error: Some(message),
        ..AelFileContract::default()
    }
}

fn run_ael(bin: &Path, repo_root: &Path, args: &[&str]) -> Result<Output, Error> {
    Command::new(bin)
        .arg("--root")
        .arg(repo_root)
        .arg("--no-daemon")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| Error(format!("spawn ael {args:?}: {err}")))
}

fn query_ael_indexed_files(bin: &Path, repo_root: &Path) -> Option<BTreeSet<String>> {
    let out = run_ael(
        bin,
        repo_root,
        &[
            "scan",
            "--group-by",
            "file",
            "--section",
            "groups",
            "--limit",
            "0",
            "--git-window",
            "0",
            "--json",
        ],
    )
    .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_scan_indexed_files_json(&String::from_utf8_lossy(&out.stdout)).ok()
}

fn run_and_parse_check(
    bin: &Path,
    repo_root: &Path,
    accept_spec_changes: bool,
    extra_diags: &mut Vec<AelDiagnostic>,
) -> Result<AelCheckParsed, Error> {
    let args: &[&str] = if accept_spec_changes {
        &["check", "--json", "--yes"]
    } else {
        &["check", "--json"]
    };
    let out = run_ael(bin, repo_root, args)?;
    match parse_check_json(&String::from_utf8_lossy(&out.stdout)) {
        Ok(parsed) => Ok(parsed),
        Err(err) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let msg = if stderr.is_empty() {
                err.to_string()
            } else {
                format!("{err}: {stderr}")
            };
            extra_diags.push(cli_error_diag("ael/check-failed", msg));
            Ok(AelCheckParsed::default())
        }
    }
}

fn count_entities_by_kind(entities: &[AelEntity]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for entity in entities {
        *counts.entry(entity.kind.ref_kind().to_string()).or_insert(0) += 1;
    }
    counts
}

fn cli_error_diag(rule: &str, message: String) -> AelDiagnostic {
    AelDiagnostic {
        kind: AelDiagnosticKind::CliRule,
        severity: "error".to_string(),
        entity_id: None,
        path: None,
        message,
        rule: Some(rule.to_string()),
        line: None,
        fix_in_code: None,
        escalate_hint: None,
        doc: None,
    }
}

fn convert_inspect_entity(raw: RawInspectEntity) -> Option<AelEntity> {
    let kind = AelEntityKind::from_ref_kind(&raw.key.kind)?;
    let mut entity = AelEntity::new(raw.key.id, kind);
    entity.title = raw.title;
    entity.statement = raw.statement;
    entity.description = raw.description;
    entity.rationale = raw.rationale;

    if let Some(body) = raw.body.get(kind.keyword()).or_else(|| raw.body.values().next()) {
        entity.category = body.get("category").and_then(JsonValue::as_str).map(str::to_string);
        entity.scope = parse_ref_array(body.get("scope"));
        entity.governs = parse_ref_array(body.get("governs"));
        entity.assumes = parse_ref_array(body.get("assumes"));
        entity.implements = parse_ref_array(body.get("implements"));
        entity.uses = parse_uses_array(body.get("uses"));
        entity.forbids = parse_forbids_array(body.get("forbids"));
        entity.when_conditions = parse_when_array(body.get("when"));
    }
    Some(entity)
}

fn parse_ref_value(val: &JsonValue) -> Option<AelRef> {
    let kind = val.get("kind").and_then(JsonValue::as_str)?;
    let id = val.get("id").and_then(JsonValue::as_str)?;
    Some(AelRef::new(kind, id))
}

fn parse_ref_array(val: Option<&JsonValue>) -> Vec<AelRef> {
    val.and_then(JsonValue::as_array)
        .map_or_else(Vec::new, |arr| arr.iter().filter_map(parse_ref_value).collect())
}

fn parse_uses_array(val: Option<&JsonValue>) -> Vec<AelUseRule> {
    let Some(arr) = val.and_then(JsonValue::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            let target = item
                .get("target")
                .and_then(parse_ref_value)
                .or_else(|| parse_ref_value(item))?;
            Some(AelUseRule {
                target,
                purpose: str_field(item, "purpose"),
                via: parse_ref_array(item.get("via")),
            })
        })
        .collect()
}

fn parse_forbids_array(val: Option<&JsonValue>) -> Vec<AelForbidRule> {
    let Some(arr) = val.and_then(JsonValue::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            let target = item
                .get("target")
                .and_then(parse_ref_value)
                .or_else(|| parse_ref_value(item))?;
            Some(AelForbidRule {
                target,
                reason: str_field(item, "reason"),
            })
        })
        .collect()
}

fn parse_when_array(val: Option<&JsonValue>) -> Vec<String> {
    let Some(arr) = val.and_then(JsonValue::as_array) else {
        return Vec::new();
    };
    arr.iter().filter_map(format_when_item).collect()
}

fn format_when_item(item: &JsonValue) -> Option<String> {
    if let Some(s) = item.as_str() {
        return Some(s.to_string());
    }
    let cfg_id = item
        .get("config")
        .and_then(|c| c.get("id"))
        .and_then(JsonValue::as_str)?;
    let values = item
        .get("any_of")
        .and_then(JsonValue::as_array)
        .map_or_else(String::new, |a| {
            a.iter().filter_map(JsonValue::as_str).collect::<Vec<_>>().join(", ")
        });
    Some(if values.is_empty() {
        cfg_id.to_string()
    } else {
        format!("{cfg_id} in [{values}]")
    })
}

fn convert_impl_binding(target: AelRef, raw: RawImplBinding) -> Option<AelCodeBinding> {
    let owns: Vec<AelGlobBind> = raw.owns.iter().filter_map(parse_glob_bind).collect();
    let code: Vec<AelSymbolBind> = raw.code.iter().filter_map(parse_symbol_bind).collect();
    let verified_by: Vec<String> = raw
        .verifiers
        .iter()
        .chain(raw.verified_by.iter())
        .filter_map(extract_verifier_entry)
        .collect();
    if owns.is_empty() && code.is_empty() && verified_by.is_empty() {
        return None;
    }
    Some(AelCodeBinding {
        target,
        owns,
        code,
        verified_by,
    })
}

fn parse_glob_bind(item: &JsonValue) -> Option<AelGlobBind> {
    if let Some(pat) = item.as_str() {
        return Some(AelGlobBind {
            pattern: pat.to_string(),
            purpose: String::new(),
        });
    }
    let pat = item.get("pattern").and_then(JsonValue::as_str)?;
    Some(AelGlobBind {
        pattern: pat.to_string(),
        purpose: str_field(item, "purpose"),
    })
}

fn parse_symbol_bind(item: &JsonValue) -> Option<AelSymbolBind> {
    let symbol = item
        .get("name")
        .or_else(|| item.get("symbol"))
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_string();
    let file = item
        .get("file")
        .or_else(|| item.get("path"))
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_string();
    if symbol.is_empty() && file.is_empty() {
        return None;
    }
    Some(AelSymbolBind { symbol, file })
}

fn extract_verifier_entry(item: &JsonValue) -> Option<String> {
    if let Some(s) = item.as_str() {
        return Some(s.to_string());
    }
    let name = item
        .get("name")
        .or_else(|| item.get("symbol"))
        .and_then(JsonValue::as_str);
    let file = item
        .get("file")
        .or_else(|| item.get("path"))
        .and_then(JsonValue::as_str);
    match (name, file) {
        (Some(n), Some(f)) if !n.is_empty() && !f.is_empty() => Some(format!("{f}::{n}")),
        (Some(n), _) if !n.is_empty() => Some(n.to_string()),
        (_, Some(f)) if !f.is_empty() => Some(f.to_string()),
        _ => None,
    }
}

fn convert_check_diagnostic(raw: RawCheckDiagnostic) -> AelDiagnostic {
    let kind = classify_cli_rule(raw.rule.as_deref());
    let entity_id = raw
        .entity
        .as_ref()
        .and_then(|e| e.get("id").and_then(JsonValue::as_str).or_else(|| e.as_str()))
        .map(str::to_string);
    let (path, line) = match raw.loc {
        Some(loc) => (loc.file, loc.line),
        None => (None, None),
    };
    AelDiagnostic {
        kind,
        severity: raw.severity.unwrap_or_else(|| "warning".to_string()),
        entity_id,
        path,
        message: raw.message,
        rule: raw.rule,
        line,
        fix_in_code: raw.fix_in_code,
        escalate_hint: raw.escalate_hint,
        doc: raw.doc,
    }
}

fn classify_cli_rule(rule: Option<&str>) -> AelDiagnosticKind {
    let Some(r) = rule else {
        return AelDiagnosticKind::CliRule;
    };
    if r == "arch/forbidden-dep" {
        AelDiagnosticKind::ContradictoryBoundary
    } else if r.starts_with("drift/unowned") || r.starts_with("bind/unowned") {
        AelDiagnosticKind::UnownedFile
    } else if r.starts_with("model/dangling") {
        AelDiagnosticKind::DanglingRef
    } else if r.starts_with("drift/missing") || r.starts_with("bind/unresolved") {
        AelDiagnosticKind::MissingBindingTarget
    } else if r.starts_with("lint/unverified") {
        AelDiagnosticKind::UnverifiedInvariant
    } else {
        AelDiagnosticKind::CliRule
    }
}

fn extract_prefix_item(item: &JsonValue) -> Option<String> {
    if let Some(s) = item.as_str() {
        return Some(s.to_string());
    }
    item.get("prefix")
        .or_else(|| item.get("path"))
        .or_else(|| item.get("dir"))
        .and_then(JsonValue::as_str)
        .map(str::to_string)
}

fn format_contract_owner(item: &JsonValue) -> Option<String> {
    if let Some(s) = item.as_str() {
        return Some(s.to_string());
    }
    let entity = item.get("entity").and_then(JsonValue::as_str)?;
    match item.get("glob").and_then(JsonValue::as_str) {
        Some(glob) if !glob.is_empty() => Some(format!("{entity} ({glob})")),
        _ => Some(entity.to_string()),
    }
}

fn format_contract_forbid(item: &JsonValue) -> Option<String> {
    if let Some(s) = item.as_str() {
        return Some(s.to_string());
    }
    let target = item.get("target").and_then(JsonValue::as_str)?;
    match item.get("reason").and_then(JsonValue::as_str) {
        Some(reason) if !reason.is_empty() => Some(format!("{target}: {reason}")),
        _ => Some(target.to_string()),
    }
}

fn format_contract_invariant(item: &JsonValue) -> Option<String> {
    if let Some(s) = item.as_str() {
        return Some(s.to_string());
    }
    let entity = item.get("entity").and_then(JsonValue::as_str)?;
    match item.get("title").and_then(JsonValue::as_str) {
        Some(title) if !title.is_empty() => Some(format!("{entity}: {title}")),
        _ => Some(entity.to_string()),
    }
}

type ArchSpecIndex = (BTreeMap<String, BTreeSet<String>>, BTreeMap<String, Vec<String>>);

fn index_arch_spec(spec: Option<&ArchitectureSpec>) -> ArchSpecIndex {
    let mut forbids: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut paths: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if let Some(arch) = spec {
        for rule in &arch.components {
            forbids
                .entry(rule.id.clone())
                .or_default()
                .extend(rule.forbids.iter().cloned());
            paths.insert(rule.id.clone(), rule.paths.clone());
        }
    }
    (forbids, paths)
}

mod kcl_render;
use kcl_render::*;
