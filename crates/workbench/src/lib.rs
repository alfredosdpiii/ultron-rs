//! Ultron Architecture Workbench engine: zero-config discovery, Reflexion boundary verification,
//! PR architectural diffs, state machine & invariant extraction, and code-to-reality overlay manifests.

pub mod actions;
pub mod ael;
pub mod ael_cli;
pub mod bootstrap;
pub mod capture;
pub mod diff;
pub mod discover;
pub mod effects;
pub mod fsm;

pub mod invariants;
pub mod model;
pub mod projections;
pub mod reflexion;
pub mod review;
pub mod serve;
pub mod spec;
pub mod store;

pub(crate) mod toml_parse;
pub(crate) mod walk;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ultron_hash::Sha256;

use crate::model::{Error, OverlayEntry, RevisionDiff, WorkbenchSnapshot};
pub use crate::review::ask_review_question;
pub use crate::review::load_review_file_diff;
pub use crate::review::load_review_session;
pub use crate::review::load_review_story_detail;
pub use crate::review::save_review_progress;
use crate::spec::{ArchitectureSpec, load_spec, save_spec};
use crate::store::{WorkbenchStore, default_db_path};
use crate::walk::walk_dir;

/// Controls automatic spec bootstrap and AEL CLI behavior during [`scan_repo_with_options`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanOptions {
    pub write_spec_if_missing: bool,
    pub auto_init_ael: bool,
    pub accept_spec_changes: bool,
}

/// Scans `repo_root`, auto-bootstraps `.ultron/architecture.toml` if requested, persists to `workbench.db`,
/// and returns a complete [`WorkbenchSnapshot`].
pub fn scan_repo(
    repo_root: &Path,
    agent_dir: &Path,
    write_spec_if_missing: bool,
) -> Result<WorkbenchSnapshot, Error> {
    scan_repo_with_options(
        repo_root,
        agent_dir,
        ScanOptions {
            write_spec_if_missing,
            auto_init_ael: false,
            accept_spec_changes: false,
        },
    )
}

/// Scans `repo_root` with explicit AEL CLI options (e.g. `accept_spec_changes` for `ael check --yes`).
pub fn scan_repo_with_ael_options(
    repo_root: &Path,
    agent_dir: &Path,
    write_spec_if_missing: bool,
    accept_spec_changes: bool,
) -> Result<WorkbenchSnapshot, Error> {
    scan_repo_with_options(
        repo_root,
        agent_dir,
        ScanOptions {
            write_spec_if_missing,
            auto_init_ael: false,
            accept_spec_changes,
        },
    )
}

/// Scans `repo_root` using explicit [`ScanOptions`] for spec bootstrap and AEL CLI behavior.
pub fn scan_repo_with_options(
    repo_root: &Path,
    agent_dir: &Path,
    options: ScanOptions,
) -> Result<WorkbenchSnapshot, Error> {
    let (discovered, effective_spec) =
        load_discovered_and_spec(repo_root, options.write_spec_if_missing)?;
    let wb_store = WorkbenchStore::open(&default_db_path(agent_dir))?;
    let repo_name = repo_root
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("repo")
        .to_string();
    let overlays = load_repo_overlays(&wb_store, &repo_name, &discovered)?;
    let mut snapshot = assemble_snapshot(repo_root, &discovered, &effective_spec, overlays);
    snapshot.repo_name = repo_name;
    snapshot.ael = Some(resolve_ael_audit(
        repo_root,
        &discovered,
        &effective_spec,
        &snapshot.invariants,
        options,
    )?);
    snapshot.projections = projections::extract_all_projections(repo_root, &snapshot);
    let _ = wb_store.save_snapshot(&snapshot, unix_now());
    Ok(snapshot)
}

fn load_discovered_and_spec(
    repo_root: &Path,
    write_spec_if_missing: bool,
) -> Result<(discover::DiscoveredGraph, ArchitectureSpec), Error> {
    let existing_spec = load_spec(repo_root)?;
    let discovered = discover::discover_working_tree(repo_root, existing_spec.as_ref())?;
    let effective_spec = match existing_spec {
        Some(spec) => spec,
        None => {
            let bootstrapped = discover::bootstrap_spec(&discovered);
            if write_spec_if_missing {
                let _ = save_spec(repo_root, &bootstrapped)?;
            }
            bootstrapped
        }
    };
    Ok((discovered, effective_spec))
}

fn load_repo_overlays(
    wb_store: &WorkbenchStore,
    repo_name: &str,
    discovered: &discover::DiscoveredGraph,
) -> Result<Vec<OverlayEntry>, Error> {
    let mut current_blobs: HashMap<String, String> = HashMap::new();
    for file in &discovered.files {
        for sym in &file.symbols {
            current_blobs.insert(sym.id.clone(), file.blob_sha.clone());
        }
    }
    let mut overlays = wb_store.load_overlays(repo_name, &current_blobs)?;
    for static_ov in &discovered.static_overlays {
        if !overlays.iter().any(|existing| existing.id == static_ov.id) {
            overlays.push(static_ov.clone());
        }
    }
    Ok(overlays)
}

fn resolve_ael_audit(
    repo_root: &Path,
    discovered: &discover::DiscoveredGraph,
    effective_spec: &ArchitectureSpec,
    invariants: &[model::InvariantItem],
    options: ScanOptions,
) -> Result<ael::AelAuditSummary, Error> {
    let cli_audit = if repo_root.join(".ael/kcl.mod").is_file() {
        ael_cli::audit_with_ael_cli(repo_root, options.accept_spec_changes)?
    } else if options.auto_init_ael
        && ael_cli::resolve_ael_bin().is_some()
        && ael_cli::init_and_draft_official_ael(
            repo_root,
            discovered,
            Some(effective_spec),
            invariants,
        )
        .is_ok()
    {
        ael_cli::audit_with_ael_cli(repo_root, true)?
    } else {
        None
    };
    if let Some(cli_audit) = cli_audit {
        return Ok(cli_audit);
    }
    let ael_spec = match ael::load_ael_spec(repo_root)? {
        Some((loaded, _)) => loaded,
        None => ael::draft_ael_from_scan(discovered, Some(effective_spec), invariants),
    };
    let mut summary = ael::audit_ael(repo_root, discovered, &ael_spec);
    let (cli_available, cli_version) = ael_cli::probe_ael_cli();
    summary.cli_available = cli_available;
    summary.cli_version = cli_version;
    Ok(summary)
}

fn assemble_snapshot(
    repo_root: &Path,
    discovered: &discover::DiscoveredGraph,
    effective_spec: &ArchitectureSpec,
    overlays: Vec<OverlayEntry>,
) -> WorkbenchSnapshot {
    let evaluated = reflexion::evaluate(discovered, Some(effective_spec), &overlays);
    let state_machines = fsm::extract_state_machines(&discovered.files);
    let invariants = invariants::discover_invariants(repo_root, discovered, Some(effective_spec));
    let health = reflexion::summarize_health(
        &evaluated,
        invariants.len(),
        state_machines.len(),
        overlays.len(),
    );
    let effects_index = effects::extract_effects_and_flows(&discovered.files, &overlays);
    let mut snapshot = WorkbenchSnapshot {
        repo_name: String::new(),
        repo_root: repo_root.to_string_lossy().into_owned(),
        branch: String::new(),
        revision: String::new(),
        is_dirty: false,
        components: evaluated.components,
        edges: evaluated.edges,
        cross_function_edges: discovered.cross_function_edges.clone(),
        effects: effects_index.effects,
        auth_boundaries: effects_index.auth_boundaries,
        entity_flows: effects_index.entity_flows,
        invariants,
        state_machines,
        overlays,
        health,
        ael: None,
        projections: Vec::new(),
    };
    let git_head = diff::read_git_head(repo_root);
    snapshot.branch = git_head.branch;
    snapshot.revision = git_head.revision;
    snapshot.is_dirty = git_head.is_dirty;
    snapshot
}

/// Synthesizes an official `.ael/system.k` spec when `ael` is on `PATH` (or falls back to `.ultron/spec.ael`),
/// writes it atomically, and returns a refreshed snapshot.
pub fn draft_and_save_ael(repo_root: &Path, agent_dir: &Path) -> Result<WorkbenchSnapshot, Error> {
    let (discovered, effective_spec) = load_discovered_and_spec(repo_root, false)?;
    let invariant_items =
        invariants::discover_invariants(repo_root, &discovered, Some(&effective_spec));
    if ael_cli::resolve_ael_bin().is_some() {
        let _ = ael_cli::init_and_draft_official_ael(
            repo_root,
            &discovered,
            Some(&effective_spec),
            &invariant_items,
        )?;
        return scan_repo_with_ael_options(repo_root, agent_dir, false, true);
    }
    let drafted = ael::draft_ael_from_scan(&discovered, Some(&effective_spec), &invariant_items);
    let _ = ael::save_ael_spec(repo_root, &drafted)?;
    scan_repo(repo_root, agent_dir, false)
}

/// Runs a fresh repository scan and AEL check, optionally passing `--yes` to accept spec edits.
pub fn run_ael_check(
    repo_root: &Path,
    agent_dir: &Path,
    accept_spec_changes: bool,
) -> Result<WorkbenchSnapshot, Error> {
    scan_repo_with_ael_options(repo_root, agent_dir, false, accept_spec_changes)
}

/// Runs `ael lock --no-daemon` in `repo_root` and returns a refreshed snapshot.
pub fn run_ael_lock(repo_root: &Path, agent_dir: &Path) -> Result<WorkbenchSnapshot, Error> {
    let _ = ael_cli::run_ael_lock(repo_root)?;
    scan_repo_with_ael_options(repo_root, agent_dir, false, false)
}

/// Queries the live AEL edit contract for `rel_path` via `ael contract --json`.
#[must_use]
pub fn get_ael_file_contract(repo_root: &Path, rel_path: &str) -> ael::AelFileContract {
    ael_cli::query_ael_file_contract(repo_root, rel_path)
}

/// Computes a checkout-free comparison for one [`projections::ProjectionKind`] between `base_rev` and `head_rev`.
pub fn compare_projection(
    repo_root: &Path,
    _agent_dir: &Path,
    base_rev: &str,
    head_rev: &str,
    kind: projections::ProjectionKind,
) -> Result<projections::ProjectionComparison, Error> {
    let spec = load_spec(repo_root)?;
    diff::compare_projection_revisions(repo_root, base_rev, head_rev, spec.as_ref(), kind)
}

/// Computes the structural architecture diff between `base_rev` and `head_rev`.
pub fn diff_revisions(
    repo_root: &Path,
    agent_dir: &Path,
    base_rev: &str,
    head_rev: &str,
) -> Result<RevisionDiff, Error> {
    let existing_spec = load_spec(repo_root)?;
    let discovered = discover::discover_working_tree(repo_root, existing_spec.as_ref())?;
    let repo_name = repo_root
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("repo")
        .to_string();
    let wb_store = WorkbenchStore::open(&default_db_path(agent_dir))?;
    let overlays = load_repo_overlays(&wb_store, &repo_name, &discovered)?;
    drop(wb_store);

    let mut live = match existing_spec.as_ref() {
        Some(spec) => assemble_snapshot(repo_root, &discovered, spec, overlays),
        None => {
            let bootstrapped = discover::bootstrap_spec(&discovered);
            assemble_snapshot(repo_root, &discovered, &bootstrapped, overlays)
        }
    };
    live.repo_name = repo_name;
    diff::compute_revision_diff(repo_root, base_rev, head_rev, existing_spec.as_ref(), &live)
}

/// Pins a `uses` or `forbids` boundary rule into `.ultron/architecture.toml` and rescans.
pub fn pin_boundary_rule(
    repo_root: &Path,
    agent_dir: &Path,
    source_id: &str,
    target_id: &str,
    forbid: bool,
) -> Result<WorkbenchSnapshot, Error> {
    let mut spec = match load_spec(repo_root)? {
        Some(existing) => existing,
        None => {
            let discovered = discover::discover_working_tree(repo_root, None)?;
            discover::bootstrap_spec(&discovered)
        }
    };
    if let Some(comp) = spec.components.iter_mut().find(|comp| comp.id == source_id) {
        if forbid {
            comp.uses.retain(|item| item != target_id);
            if !comp.forbids.iter().any(|item| item == target_id) {
                comp.forbids.push(target_id.to_string());
            }
        } else {
            comp.forbids.retain(|item| item != target_id);
            if !comp.uses.iter().any(|item| item == target_id) {
                comp.uses.push(target_id.to_string());
            }
        }
    }
    save_spec(repo_root, &spec)?;
    scan_repo(repo_root, agent_dir, false)
}

/// Runs configured CLI + Flashwright overlay captures and stores them in `workbench.db`.
pub fn capture_overlays(
    repo_root: &Path,
    agent_dir: &Path,
    flashwright_script: Option<&Path>,
) -> Result<Vec<OverlayEntry>, Error> {
    let repo_name = repo_root
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("repo")
        .to_string();
    let assets_dir = overlay_assets_dir(agent_dir, &repo_name);
    let mut captured = Vec::new();

    let cfg = match capture::load_capture_config(repo_root)? {
        Some(existing) => existing,
        None => bootstrap::bootstrap_capture_config(repo_root)?,
    };
    captured.extend(capture::capture_cli_overlays(repo_root, &cfg, &assets_dir)?);
    if let Some(script) = flashwright_script {
        captured.extend(capture::run_flashwright_capture(repo_root, script, &assets_dir)?);
    }

    if !captured.is_empty() {
        let mut store = WorkbenchStore::open(&default_db_path(agent_dir))?;
        store.upsert_overlays(&repo_name, &captured, unix_now())?;
    }
    Ok(captured)
}

/// Fast mtime/size fingerprint of source files in `repo_root` for live self-updating change detection.
#[must_use]
pub fn workspace_fingerprint(repo_root: &Path) -> String {
    let mut hasher = Sha256::new();
    let entries = walk_dir(repo_root, |path, _| {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        !matches!(
            name,
            ".git" | "target" | "node_modules" | "dist" | "build" | ".venv" | "__pycache__"
        )
    });
    for entry in entries {
        if !entry.is_file() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let mtime = meta
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |dur| dur.as_nanos());
        hasher.update(entry.path().to_string_lossy().as_bytes());
        hasher.update(&meta.len().to_le_bytes());
        hasher.update(&mtime.to_le_bytes());
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Directory holding captured UI screenshots and CLI SVGs for `repo_name`.
#[must_use]
pub fn overlay_assets_dir(agent_dir: &Path, repo_name: &str) -> PathBuf {
    agent_dir.join("knowledge").join("overlays").join(repo_name)
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |dur| dur.as_secs() as i64)
}
