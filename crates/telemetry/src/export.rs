//! Export to an Atel-compatible SQLite file: one `events` row per action.

use crate::query::{ActionRow, QueryFilter, actions};
use crate::schema::{db, sql_params};
use std::path::Path;
use ultron_json::{impl_json_struct, to_json_string};
use ultron_sqlite::Connection;

#[derive(Clone, Debug, PartialEq)]
pub struct ExportReport {
    pub target_path: String,
    pub exported_events: usize,
}

impl_json_struct!(ExportReport {
    required target_path: "target_path",
    required exported_events: "exported_events",
});

const EVENTS_DDL: &str = "
DROP TABLE IF EXISTS events;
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
CREATE INDEX events_session_seq ON events(session_id, seq);
";

const INSERT_EVENT_SQL: &str = concat!(
    "INSERT INTO events VALUES (",
    "?1, ?2, ?3, ?4, ?5, ?6, ",
    "?7, ?8, ?9, ?10, ?11",
    ")",
);

/// Writes the actions matching `filter` as the `events` table of the SQLite file at `target_path`,
/// replacing any events already there.
pub fn export_atel(
    conn: &Connection,
    target_path: &Path,
    filter: &QueryFilter,
) -> Result<ExportReport, String> {
    let rows = actions(conn, filter)?;
    if let Some(parent) = target_path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("Failed to create {}: {error}", parent.display()))?;
    }

    let target = Connection::open(target_path).map_err(db)?;
    let tx = target.transaction().map_err(db)?;
    target.execute_batch(EVENTS_DDL).map_err(db)?;

    for action in &rows {
        insert_event(&target, action)?;
    }

    tx.commit().map_err(db)?;

    Ok(ExportReport {
        target_path: target_path.to_string_lossy().into_owned(),
        exported_events: rows.len(),
    })
}

fn insert_event(target: &Connection, action: &ActionRow) -> Result<(), String> {
    let payload = to_json_string(action);
    let values = sql_params![
        &action.id,
        &action.session_id,
        action.seq,
        &action.kind,
        &action.tool_name,
        action.command.as_deref(),
        &action.status,
        action.exit_code,
        action.duration_ms,
        action.started_at,
        payload,
    ];
    target.execute(INSERT_EVENT_SQL, values).map(drop).map_err(db)
}
