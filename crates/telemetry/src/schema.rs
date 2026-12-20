use std::path::Path;
use ultron_sqlite::Connection;

const BUSY_TIMEOUT_MS: usize = 5_000;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS ingested_files (
    path TEXT PRIMARY KEY,
    mtime_ns TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    ino INTEGER NOT NULL,
    session_id TEXT NOT NULL,
    ingested_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS sessions (
    id TEXT PRIMARY KEY,
    cwd TEXT NOT NULL,
    parent_session_id TEXT,
    name TEXT,
    created_at INTEGER NOT NULL,
    modified_at INTEGER NOT NULL,
    model TEXT,
    total_tokens INTEGER NOT NULL DEFAULT 0,
    total_cost REAL NOT NULL DEFAULT 0.0,
    action_count INTEGER NOT NULL DEFAULT 0,
    error_count INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS actions (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    parent_action_id TEXT,
    kind TEXT NOT NULL,
    tool_name TEXT NOT NULL,
    command TEXT,
    normalized_command TEXT,
    input_preview TEXT,
    output_preview TEXT,
    status TEXT NOT NULL,
    exit_code INTEGER,
    error_text TEXT,
    duration_ms INTEGER,
    started_at INTEGER NOT NULL,
    span TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS scopes (
    name TEXT PRIMARY KEY,
    created_at INTEGER NOT NULL,
    cwd TEXT,
    session_ids_json TEXT NOT NULL,
    max_seq_json TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS usage_events (
    session_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    model TEXT,
    total_tokens INTEGER NOT NULL,
    cost REAL NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (session_id, seq)
);
CREATE INDEX IF NOT EXISTS actions_session_seq ON actions(session_id, seq);
CREATE INDEX IF NOT EXISTS actions_tool_name ON actions(tool_name);
CREATE INDEX IF NOT EXISTS actions_status ON actions(status);
CREATE INDEX IF NOT EXISTS actions_normalized_command ON actions(normalized_command);
CREATE INDEX IF NOT EXISTS ingested_files_session ON ingested_files(session_id);
";

pub(crate) fn db(error: ultron_sqlite::Error) -> String {
    format!("Telemetry database error: {error}")
}

macro_rules! sql_params {
    ($($value:expr),* $(,)?) => {
        &[$(ultron_sqlite::Value::from($value)),*]
    };
}

pub(crate) use sql_params;

/// Opens the telemetry store at `path`, creating parent directories and enabling WAL mode.
pub fn open(path: &Path) -> Result<Connection, String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("Failed to create {}: {error}", parent.display()))?;
    }

    let conn = Connection::open(path).map_err(db)?;
    conn.busy_timeout(BUSY_TIMEOUT_MS).map_err(db)?;
    conn.query_row("PRAGMA journal_mode=WAL", &[], |row| row.get::<String>(0))
        .map_err(db)?;
    init(&conn)?;
    Ok(conn)
}

pub fn open_in_memory() -> Result<Connection, String> {
    let conn = Connection::open_in_memory().map_err(db)?;
    init(&conn)?;
    Ok(conn)
}

fn init(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(SCHEMA).map_err(db)
}
