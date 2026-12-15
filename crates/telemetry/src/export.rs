//! Export to an Atel-compatible SQLite file: one `events` row per action.

use crate::query::{QueryFilter, actions};
use crate::schema::db;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExportReport {
    pub target_path: String,
    pub exported_events: usize,
}

/// Writes the actions matching `filter` as the `events` table of the SQLite file at `target_path`, replacing any
/// events already there.
pub fn export_atel(conn: &Connection, target_path: &Path, filter: &QueryFilter) -> Result<ExportReport, String> {
    let rows = actions(conn, filter)?;
    if let Some(parent) = target_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
    }
    let mut target = Connection::open(target_path).map_err(db)?;
    let tx = target.transaction().map_err(db)?;
    tx.execute_batch(
        "DROP TABLE IF EXISTS events;
         CREATE TABLE events (
             id TEXT PRIMARY KEY,
             session_id TEXT NOT NULL,
             seq INTEGER NOT NULL,
             kind TEXT NOT NULL,
             tool_name TEXT NOT NULL,
             command TEXT,
             status TEXT NOT NULL,
             exit_code INTEGER,
             duration_ms INTEGER,
             started_at INTEGER NOT NULL,
             payload_json TEXT NOT NULL
         );
         CREATE INDEX events_session_seq ON events(session_id, seq);",
    )
    .map_err(db)?;
    {
        let mut insert = tx
            .prepare("INSERT INTO events VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
            .map_err(db)?;
        for a in &rows {
            let payload = serde_json::to_string(a).map_err(|e| e.to_string())?;
            insert
                .execute(params![
                    a.id,
                    a.session_id,
                    a.seq,
                    a.kind,
                    a.tool_name,
                    a.command,
                    a.status,
                    a.exit_code,
                    a.duration_ms,
                    a.started_at,
                    payload
                ])
                .map_err(db)?;
        }
    }
    tx.commit().map_err(db)?;
    Ok(ExportReport {
        target_path: target_path.to_string_lossy().into_owned(),
        exported_events: rows.len(),
    })
}
