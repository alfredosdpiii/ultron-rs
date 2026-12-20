//! SQLite persistence (`workbench.db`) for snapshots, pinned rules, and git-blob-keyed overlay manifests.

use std::path::{Path, PathBuf};

use ultron_json::{from_json_str, impl_json_struct, to_json_string};
use ultron_sqlite::{Connection, Value};

use crate::model::{CaptureMode, Error, OverlayEntry, OverlayKind, Provenance, WorkbenchSnapshot};

const WORKBENCH_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS snapshots (
    repo TEXT NOT NULL,
    rev TEXT NOT NULL,
    captured_at INTEGER NOT NULL,
    payload_json TEXT NOT NULL,
    PRIMARY KEY (repo, rev)
);
CREATE TABLE IF NOT EXISTS overlays (
    id TEXT PRIMARY KEY,
    repo TEXT NOT NULL,
    component_id TEXT NOT NULL,
    symbol_id TEXT,
    blob_sha TEXT NOT NULL,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    route_or_command TEXT NOT NULL,
    asset_path TEXT,
    meta_json TEXT NOT NULL,
    captured_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS overlays_repo_component ON overlays (repo, component_id);
CREATE INDEX IF NOT EXISTS overlays_repo_symbol ON overlays (repo, symbol_id);
CREATE TABLE IF NOT EXISTS review_progress (
    progress_key TEXT NOT NULL,
    item_kind TEXT NOT NULL,
    item_id TEXT NOT NULL,
    reviewed INTEGER NOT NULL,
    note TEXT,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (progress_key, item_kind, item_id)
);
CREATE TABLE IF NOT EXISTS review_checkpoints (
    repo_key TEXT NOT NULL,
    scope_key TEXT NOT NULL,
    base_sha TEXT NOT NULL,
    head_sha TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (repo_key, scope_key)
);
";

const BUSY_TIMEOUT_MS: usize = 30_000;

const SAVE_SNAPSHOT_SQL: &str = concat!(
    "INSERT INTO snapshots (repo, rev, captured_at, payload_json) ",
    "VALUES (?1, ?2, ?3, ?4) ",
    "ON CONFLICT(repo, rev) DO UPDATE SET ",
    "captured_at = excluded.captured_at, ",
    "payload_json = excluded.payload_json",
);

const LATEST_SNAPSHOT_SQL: &str = concat!(
    "SELECT payload_json FROM snapshots ",
    "WHERE repo = ?1 ORDER BY captured_at DESC LIMIT 1",
);

const UPSERT_OVERLAY_SQL: &str = concat!(
    "INSERT INTO overlays (",
    "id, repo, component_id, symbol_id, blob_sha, kind, title, ",
    "route_or_command, asset_path, meta_json, captured_at",
    ") VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11) ",
    "ON CONFLICT(id) DO UPDATE SET ",
    "component_id = excluded.component_id, ",
    "symbol_id = excluded.symbol_id, ",
    "blob_sha = excluded.blob_sha, ",
    "kind = excluded.kind, ",
    "title = excluded.title, ",
    "route_or_command = excluded.route_or_command, ",
    "asset_path = excluded.asset_path, ",
    "meta_json = excluded.meta_json, ",
    "captured_at = excluded.captured_at",
);

const LOAD_OVERLAYS_SQL: &str = concat!(
    "SELECT id, component_id, symbol_id, blob_sha, kind, title, ",
    "route_or_command, asset_path, meta_json ",
    "FROM overlays WHERE repo = ?1 ORDER BY component_id, title",
);

const LOAD_REVIEW_PROGRESS_SQL: &str = concat!(
    "SELECT item_kind, item_id, reviewed, note, updated_at ",
    "FROM review_progress WHERE progress_key = ?1 ",
    "ORDER BY updated_at ASC, item_id ASC",
);

const UPSERT_REVIEW_PROGRESS_SQL: &str = concat!(
    "INSERT INTO review_progress (",
    "progress_key, item_kind, item_id, reviewed, note, updated_at",
    ") VALUES (?1, ?2, ?3, ?4, ?5, ?6) ",
    "ON CONFLICT(progress_key, item_kind, item_id) DO UPDATE SET ",
    "reviewed = excluded.reviewed, ",
    "note = COALESCE(excluded.note, review_progress.note), ",
    "updated_at = excluded.updated_at",
);

const UPSERT_REVIEW_CHECKPOINT_SQL: &str = concat!(
    "INSERT INTO review_checkpoints (",
    "repo_key, scope_key, base_sha, head_sha, updated_at",
    ") VALUES (?1, ?2, ?3, ?4, ?5) ",
    "ON CONFLICT(repo_key, scope_key) DO UPDATE SET ",
    "base_sha = excluded.base_sha, ",
    "head_sha = excluded.head_sha, ",
    "updated_at = excluded.updated_at",
);

const LATEST_REVIEW_CHECKPOINT_SQL: &str = concat!(
    "SELECT base_sha, head_sha, updated_at ",
    "FROM review_checkpoints WHERE repo_key = ?1 AND scope_key = ?2",
);

/// Stored progress row for a single reviewed story or file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredProgressRow {
    pub item_kind: String,
    pub item_id: String,
    pub reviewed: bool,
    pub note: Option<String>,
    pub updated_at: i64,
}

/// Stored last-reviewed revision checkpoint for `(repo_key, scope_key)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredReviewCheckpoint {
    pub base_sha: String,
    pub head_sha: String,
    pub updated_at: i64,
}

/// Parameters for persisting a single review progress mark and optional checkpoint.
pub struct ReviewProgressWrite<'a> {
    pub repo_key: &'a str,
    pub scope_key: &'a str,
    pub base_sha: &'a str,
    pub head_sha: &'a str,
    pub progress_key: &'a str,
    pub item_kind: &'a str,
    pub item_id: &'a str,
    pub reviewed: bool,
    pub note: Option<&'a str>,
    pub now_unix: i64,
}

/// Default sibling SQLite path next to `graph.db`.
#[must_use]
pub fn default_db_path(agent_dir: &Path) -> PathBuf {
    agent_dir.join("knowledge").join("workbench.db")
}

/// Persistent SQLite store for workbench snapshots and overlay manifests.
pub struct WorkbenchStore {
    conn: Connection,
}

impl WorkbenchStore {
    /// Opens or creates `workbench.db` with WAL mode and busy timeout.
    pub fn open(path: &Path) -> Result<Self, Error> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(BUSY_TIMEOUT_MS)?;
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")?;
        conn.execute_batch(WORKBENCH_SCHEMA)?;
        Ok(Self { conn })
    }

    /// Saves a full snapshot for `(repo, rev)`.
    pub fn save_snapshot(&self, snapshot: &WorkbenchSnapshot, now_unix: i64) -> Result<(), Error> {
        let payload = to_json_string(snapshot);
        self.conn.execute(
            SAVE_SNAPSHOT_SQL,
            &[
                Value::from(snapshot.repo_name.as_str()),
                Value::from(snapshot.revision.as_str()),
                Value::from(now_unix),
                Value::from(payload.as_str()),
            ],
        )?;
        Ok(())
    }

    /// Loads the most recently stored snapshot for `repo`.
    pub fn latest_snapshot(&self, repo: &str) -> Result<Option<WorkbenchSnapshot>, Error> {
        let raw: Option<String> = self.conn.query_row(
            LATEST_SNAPSHOT_SQL,
            &[Value::from(repo)],
            |row| row.get::<String>(0),
        )?;
        match raw {
            Some(json) => Ok(Some(from_json_str(&json)?)),
            None => Ok(None),
        }
    }

    /// Upserts a batch of code-to-reality overlay entries for `repo`.
    pub fn upsert_overlays(
        &mut self,
        repo: &str,
        entries: &[OverlayEntry],
        now_unix: i64,
    ) -> Result<(), Error> {
        let tx = self.conn.transaction()?;
        for entry in entries {
            self.upsert_single_overlay(repo, entry, now_unix)?;
        }
        tx.commit()?;
        Ok(())
    }

    fn upsert_single_overlay(
        &self,
        repo: &str,
        entry: &OverlayEntry,
        now_unix: i64,
    ) -> Result<(), Error> {
        let kind_str = overlay_kind_str(entry.kind);
        let meta = OverlayMeta {
            bboxes: entry.bboxes.clone(),
            flow_steps: entry.flow_steps.clone(),
            cli_flags: entry.cli_flags.clone(),
            provenance: Some(entry.provenance),
            capture_mode: entry.capture_mode,
            stubbed_deps: entry.stubbed_deps.clone(),
        };
        let meta_json = to_json_string(&meta);

        let params = [
            Value::from(entry.id.as_str()),
            Value::from(repo),
            Value::from(entry.component_id.as_str()),
            Value::from(entry.symbol_id.as_deref()),
            Value::from(entry.blob_sha.as_str()),
            Value::from(kind_str),
            Value::from(entry.title.as_str()),
            Value::from(entry.route_or_command.as_str()),
            Value::from(entry.asset_path.as_deref()),
            Value::from(meta_json.as_str()),
            Value::from(now_unix),
        ];
        self.conn.execute(UPSERT_OVERLAY_SQL, &params)?;
        Ok(())
    }

    /// Loads all stored overlay entries for `repo`, computing `stale` against `current_blobs`.
    pub fn load_overlays(
        &self,
        repo: &str,
        current_blobs: &std::collections::HashMap<String, String>,
    ) -> Result<Vec<OverlayEntry>, Error> {
        let stmt = self.conn.prepare(LOAD_OVERLAYS_SQL)?;
        let rows = stmt.query(&[Value::from(repo)])?;
        let mut out = Vec::new();
        for row_res in rows {
            let row = row_res?;
            let id: String = row.get(0)?;
            let component_id: String = row.get(1)?;
            let symbol_id: Option<String> = row.get(2)?;
            let blob_sha: String = row.get(3)?;
            let kind_raw: String = row.get(4)?;
            let title: String = row.get(5)?;
            let route_or_command: String = row.get(6)?;
            let asset_path: Option<String> = row.get(7)?;
            let meta_json: String = row.get(8)?;

            let meta: OverlayMeta = from_json_str(&meta_json).unwrap_or_default();
            let stale = symbol_id
                .as_deref()
                .and_then(|sym| current_blobs.get(sym))
                .is_some_and(|live_blob| !blob_sha.is_empty() && live_blob != &blob_sha);
            out.push(OverlayEntry {
                id,
                component_id,
                symbol_id,
                blob_sha,
                kind: parse_overlay_kind(&kind_raw),
                provenance: meta.provenance.unwrap_or(Provenance::Heuristic),
                capture_mode: meta.capture_mode,
                stubbed_deps: meta.stubbed_deps,
                title,
                route_or_command,
                asset_path,
                bboxes: meta.bboxes,
                flow_steps: meta.flow_steps,
                cli_flags: meta.cli_flags,
                stale,
            });
        }
        Ok(out)
    }

    /// Loads persisted review progress items for a revision-keyed `progress_key`.
    pub fn load_review_progress(&self, progress_key: &str) -> Result<Vec<StoredProgressRow>, Error> {
        let stmt = self.conn.prepare(LOAD_REVIEW_PROGRESS_SQL)?;
        let rows = stmt.query(&[Value::from(progress_key)])?;
        let mut out = Vec::new();
        for row_res in rows {
            let row = row_res?;
            out.push(StoredProgressRow {
                item_kind: row.get(0)?,
                item_id: row.get(1)?,
                reviewed: row.get::<i64>(2)? != 0,
                note: row.get(3)?,
                updated_at: row.get(4)?,
            });
        }
        Ok(out)
    }

    /// Upserts one reviewed story or file state and updates the revision checkpoint when reviewed.
    pub fn save_review_progress_item(&self, item: &ReviewProgressWrite<'_>) -> Result<(), Error> {
        let progress_params = [
            Value::from(item.progress_key),
            Value::from(item.item_kind),
            Value::from(item.item_id),
            Value::from(i64::from(item.reviewed)),
            Value::from(item.note),
            Value::from(item.now_unix),
        ];
        self.conn.execute(UPSERT_REVIEW_PROGRESS_SQL, &progress_params)?;

        if !item.reviewed || item.head_sha.is_empty() || item.head_sha == "WORKING_TREE" {
            return Ok(());
        }

        let checkpoint_params = [
            Value::from(item.repo_key),
            Value::from(item.scope_key),
            Value::from(item.base_sha),
            Value::from(item.head_sha),
            Value::from(item.now_unix),
        ];
        self.conn.execute(UPSERT_REVIEW_CHECKPOINT_SQL, &checkpoint_params)?;
        Ok(())
    }

    /// Returns the last recorded reviewed head checkpoint for `(repo_key, scope_key)`.
    pub fn latest_review_checkpoint(
        &self,
        repo_key: &str,
        scope_key: &str,
    ) -> Result<Option<StoredReviewCheckpoint>, Error> {
        let row = self.conn.query_row(
            LATEST_REVIEW_CHECKPOINT_SQL,
            &[Value::from(repo_key), Value::from(scope_key)],
            |row| {
                Ok(StoredReviewCheckpoint {
                    base_sha: row.get(0)?,
                    head_sha: row.get(1)?,
                    updated_at: row.get(2)?,
                })
            },
        )?;
        Ok(row)
    }
}

#[derive(Default)]
struct OverlayMeta {
    bboxes: Vec<crate::model::UiBoundingBox>,
    flow_steps: Vec<crate::model::FlowStep>,
    cli_flags: Vec<String>,
    provenance: Option<Provenance>,
    capture_mode: Option<CaptureMode>,
    stubbed_deps: Vec<String>,
}

impl_json_struct!(OverlayMeta {
    default bboxes: "bboxes" = Vec::new(),
    default flow_steps: "flow_steps" = Vec::new(),
    default cli_flags: "cli_flags" = Vec::new(),
    default provenance: "provenance" = None,
    default capture_mode: "capture_mode" = None,
    default stubbed_deps: "stubbed_deps" = Vec::new(),
});

fn overlay_kind_str(kind: OverlayKind) -> &'static str {
    match kind {
        OverlayKind::UiScreenshot => "ui_screenshot",
        OverlayKind::BlueprintSvg => "blueprint_svg",
        OverlayKind::CliSnapshot => "cli_snapshot",
        OverlayKind::BackendFlow => "backend_flow",
    }
}

fn parse_overlay_kind(raw: &str) -> OverlayKind {
    match raw {
        "ui_screenshot" => OverlayKind::UiScreenshot,
        "blueprint_svg" => OverlayKind::BlueprintSvg,
        "cli_snapshot" => OverlayKind::CliSnapshot,
        _ => OverlayKind::BackendFlow,
    }
}
