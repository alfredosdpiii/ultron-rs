//! SQLite persistence (`workbench.db`) for snapshots, pinned rules, and git-blob-keyed overlay manifests.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};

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
        conn.busy_timeout(Duration::from_secs(30))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(WORKBENCH_SCHEMA)?;
        Ok(Self { conn })
    }

    /// Saves a full snapshot for `(repo, rev)`.
    pub fn save_snapshot(&self, snapshot: &WorkbenchSnapshot, now_unix: i64) -> Result<(), Error> {
        let payload = serde_json::to_string(snapshot)?;
        self.conn.execute(
            "INSERT INTO snapshots (repo, rev, captured_at, payload_json)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(repo, rev) DO UPDATE SET captured_at = excluded.captured_at, payload_json = excluded.payload_json",
            params![snapshot.repo_name, snapshot.revision, now_unix, payload],
        )?;
        Ok(())
    }

    /// Loads the most recently stored snapshot for `repo`.
    pub fn latest_snapshot(&self, repo: &str) -> Result<Option<WorkbenchSnapshot>, Error> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT payload_json FROM snapshots WHERE repo = ?1 ORDER BY captured_at DESC LIMIT 1",
                params![repo],
                |row| row.get(0),
            )
            .optional()?;
        match raw {
            Some(json) => Ok(Some(serde_json::from_str(&json)?)),
            None => Ok(None),
        }
    }

    /// Upserts a batch of code-to-reality overlay entries for `repo`.
    pub fn upsert_overlays(&mut self, repo: &str, entries: &[OverlayEntry], now_unix: i64) -> Result<(), Error> {
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO overlays (id, repo, component_id, symbol_id, blob_sha, kind, title, route_or_command, asset_path, meta_json, captured_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(id) DO UPDATE SET
                   component_id = excluded.component_id,
                   symbol_id = excluded.symbol_id,
                   blob_sha = excluded.blob_sha,
                   kind = excluded.kind,
                   title = excluded.title,
                   route_or_command = excluded.route_or_command,
                   asset_path = excluded.asset_path,
                   meta_json = excluded.meta_json,
                   captured_at = excluded.captured_at",
            )?;
            for entry in entries {
                let kind_str = overlay_kind_str(entry.kind);
                let meta_json = serde_json::to_string(&OverlayMeta {
                    bboxes: entry.bboxes.clone(),
                    flow_steps: entry.flow_steps.clone(),
                    cli_flags: entry.cli_flags.clone(),
                    provenance: Some(entry.provenance),
                    capture_mode: entry.capture_mode,
                    stubbed_deps: entry.stubbed_deps.clone(),
                })?;
                stmt.execute(params![
                    entry.id,
                    repo,
                    entry.component_id,
                    entry.symbol_id,
                    entry.blob_sha,
                    kind_str,
                    entry.title,
                    entry.route_or_command,
                    entry.asset_path,
                    meta_json,
                    now_unix
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Loads all stored overlay entries for `repo`, computing `stale` against `current_blobs`.
    pub fn load_overlays(
        &self,
        repo: &str,
        current_blobs: &std::collections::HashMap<String, String>,
    ) -> Result<Vec<OverlayEntry>, Error> {
        let mut stmt = self.conn.prepare(
            "SELECT id, component_id, symbol_id, blob_sha, kind, title, route_or_command, asset_path, meta_json
             FROM overlays WHERE repo = ?1 ORDER BY component_id, title",
        )?;
        let rows = stmt.query_map(params![repo], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, String>(8)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, component_id, symbol_id, blob_sha, kind_raw, title, route_or_command, asset_path, meta_json) =
                row?;
            let meta: OverlayMeta = serde_json::from_str(&meta_json).unwrap_or_default();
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
        let mut stmt = self.conn.prepare(
            "SELECT item_kind, item_id, reviewed, note, updated_at
             FROM review_progress WHERE progress_key = ?1 ORDER BY updated_at ASC, item_id ASC",
        )?;
        let rows = stmt.query_map(params![progress_key], |row| {
            Ok(StoredProgressRow {
                item_kind: row.get(0)?,
                item_id: row.get(1)?,
                reviewed: row.get::<_, i64>(2)? != 0,
                note: row.get(3)?,
                updated_at: row.get(4)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// Upserts one reviewed story or file state and updates the revision checkpoint when reviewed.
    pub fn save_review_progress_item(&self, item: &ReviewProgressWrite<'_>) -> Result<(), Error> {
        self.conn.execute(
            "INSERT INTO review_progress (progress_key, item_kind, item_id, reviewed, note, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(progress_key, item_kind, item_id) DO UPDATE SET
               reviewed = excluded.reviewed,
               note = COALESCE(excluded.note, review_progress.note),
               updated_at = excluded.updated_at",
            params![
                item.progress_key,
                item.item_kind,
                item.item_id,
                i64::from(item.reviewed),
                item.note,
                item.now_unix,
            ],
        )?;
        if !item.reviewed || item.head_sha.is_empty() || item.head_sha == "WORKING_TREE" {
            return Ok(());
        }
        self.conn.execute(
            "INSERT INTO review_checkpoints (repo_key, scope_key, base_sha, head_sha, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(repo_key, scope_key) DO UPDATE SET
               base_sha = excluded.base_sha,
               head_sha = excluded.head_sha,
               updated_at = excluded.updated_at",
            params![
                item.repo_key,
                item.scope_key,
                item.base_sha,
                item.head_sha,
                item.now_unix,
            ],
        )?;
        Ok(())
    }

    /// Returns the last recorded reviewed head checkpoint for `(repo_key, scope_key)`.
    pub fn latest_review_checkpoint(
        &self,
        repo_key: &str,
        scope_key: &str,
    ) -> Result<Option<StoredReviewCheckpoint>, Error> {
        self.conn
            .query_row(
                "SELECT base_sha, head_sha, updated_at
                 FROM review_checkpoints WHERE repo_key = ?1 AND scope_key = ?2",
                params![repo_key, scope_key],
                |row| {
                    Ok(StoredReviewCheckpoint {
                        base_sha: row.get(0)?,
                        head_sha: row.get(1)?,
                        updated_at: row.get(2)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct OverlayMeta {
    #[serde(default)]
    bboxes: Vec<crate::model::UiBoundingBox>,
    #[serde(default)]
    flow_steps: Vec<crate::model::FlowStep>,
    #[serde(default)]
    cli_flags: Vec<String>,
    #[serde(default)]
    provenance: Option<Provenance>,
    #[serde(default)]
    capture_mode: Option<CaptureMode>,
    #[serde(default)]
    stubbed_deps: Vec<String>,
}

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
