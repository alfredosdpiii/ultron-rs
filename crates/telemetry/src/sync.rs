//! Incremental projection of session files into the store: a file is re-read only when its
//! fingerprint changed.

use crate::extract::{ExtractedSession, extract};
use crate::query::ActionRow;
use crate::schema::{db, sql_params};
use session_journal::Metadata;
use session_journal::search::{self, MAX_SEARCH_BYTES};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use ultron_json::impl_json_struct;
use ultron_sqlite::Connection;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SyncReport {
    pub scanned: usize,
    pub ingested: usize,
    /// Unchanged since the last sync.
    pub skipped: usize,
    pub errors: Vec<String>,
}

impl_json_struct!(SyncReport {
    required scanned: "scanned",
    required ingested: "ingested",
    required skipped: "skipped",
    required errors: "errors",
});

/// A file's identity for change detection.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Fingerprint {
    mtime_ns: String,
    size_bytes: i64,
    ino: i64,
}

fn fingerprint(path: &Path) -> Result<Fingerprint, String> {
    let metadata = std::fs::metadata(path)
        .map_err(|error| format!("Failed to stat {}: {error}", path.display()))?;
    let mtime_ns = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |dur| dur.as_nanos());

    #[cfg(unix)]
    let ino = std::os::unix::fs::MetadataExt::ino(&metadata) as i64;
    #[cfg(not(unix))]
    let ino = 0;

    Ok(Fingerprint {
        mtime_ns: mtime_ns.to_string(),
        size_bytes: metadata.len() as i64,
        ino,
    })
}

fn stored_fingerprint(conn: &Connection, path: &str) -> Result<Option<Fingerprint>, String> {
    conn.query_row(
        "SELECT mtime_ns, size_bytes, ino FROM ingested_files WHERE path = ?",
        sql_params![path],
        |row| {
            Ok(Fingerprint {
                mtime_ns: row.get(0)?,
                size_bytes: row.get(1)?,
                ino: row.get(2)?,
            })
        },
    )
    .map_err(db)
}

/// Projects sessions under `roots` (filtered by `cwd_filter` and `since_ms`) whose files changed
/// since they were last ingested. Unreadable files are recorded in `errors` and skipped.
pub fn sync(
    conn: &mut Connection,
    roots: &[PathBuf],
    cwd_filter: Option<&str>,
    since_ms: Option<i64>,
    now_ms: i64,
) -> Result<SyncReport, String> {
    let mut report = SyncReport::default();

    for metadata in search::list(roots, cwd_filter, since_ms.map(|val| val as f64)) {
        report.scanned += 1;
        if let Some(reason) = search::over_bound(&metadata, MAX_SEARCH_BYTES) {
            report.errors.push(reason);
            continue;
        }

        let path = metadata.path.to_string_lossy().into_owned();
        let current = match fingerprint(&metadata.path) {
            Ok(current) => current,
            Err(error) => {
                report.errors.push(error);
                continue;
            }
        };

        if stored_fingerprint(conn, &path)?.as_ref() == Some(&current) {
            report.skipped += 1;
            continue;
        }

        match ingest(conn, &metadata, &path, &current, now_ms) {
            Ok(()) => report.ingested += 1,
            Err(error) => report.errors.push(format!("{}: {error}", metadata.id)),
        }
    }

    Ok(report)
}

const UPSERT_INGESTED_SQL: &str = concat!(
    "INSERT INTO ingested_files ",
    "(path, mtime_ns, size_bytes, ino, session_id, ingested_at) ",
    "VALUES (?1, ?2, ?3, ?4, ?5, ?6) ",
    "ON CONFLICT(path) DO UPDATE SET ",
    "mtime_ns = excluded.mtime_ns, ",
    "size_bytes = excluded.size_bytes, ",
    "ino = excluded.ino, ",
    "session_id = excluded.session_id, ",
    "ingested_at = excluded.ingested_at",
);

const INSERT_SESSION_SQL: &str = concat!(
    "INSERT OR REPLACE INTO sessions ",
    "(id, cwd, parent_session_id, name, created_at, modified_at, ",
    "model, total_tokens, total_cost, action_count, error_count) ",
    "VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
);

const INSERT_ACTION_SQL: &str = concat!(
    "INSERT OR REPLACE INTO actions ",
    "(id, session_id, seq, parent_action_id, kind, tool_name, command, ",
    "normalized_command, input_preview, output_preview, status, exit_code, ",
    "error_text, duration_ms, started_at, span) ",
    "VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ",
    "?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
);

const INSERT_USAGE_SQL: &str = concat!(
    "INSERT OR REPLACE INTO usage_events ",
    "(session_id, seq, model, total_tokens, cost, at) ",
    "VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
);

fn ingest(
    conn: &mut Connection,
    metadata: &Metadata,
    path: &str,
    print: &Fingerprint,
    now_ms: i64,
) -> Result<(), String> {
    let extracted = extract(metadata)?;
    let tx = conn.transaction().map_err(db)?;

    replace_session(conn, &extracted)?;
    conn.execute(
        UPSERT_INGESTED_SQL,
        sql_params![
            path,
            &print.mtime_ns,
            print.size_bytes,
            print.ino,
            &metadata.id,
            now_ms,
        ],
    )
    .map_err(db)?;

    tx.commit().map_err(db)
}

fn replace_session(conn: &Connection, extracted: &ExtractedSession) -> Result<(), String> {
    let session = &extracted.session;
    conn.execute(
        "DELETE FROM actions WHERE session_id = ?",
        sql_params![&session.id],
    )
    .map_err(db)?;
    conn.execute(
        "DELETE FROM usage_events WHERE session_id = ?",
        sql_params![&session.id],
    )
    .map_err(db)?;

    conn.execute(
        INSERT_SESSION_SQL,
        sql_params![
            &session.id,
            &session.cwd,
            session.parent_session_id.as_deref(),
            session.name.as_deref(),
            session.created_at,
            session.modified_at,
            session.model.as_deref(),
            session.total_tokens,
            session.total_cost,
            session.action_count,
            session.error_count,
        ],
    )
    .map_err(db)?;

    for action in &extracted.actions {
        insert_action(conn, action)?;
    }

    for usage in &extracted.usage {
        conn.execute(
            INSERT_USAGE_SQL,
            sql_params![
                &usage.session_id,
                usage.seq,
                usage.model.as_deref(),
                usage.total_tokens,
                usage.cost,
                usage.at,
            ],
        )
        .map_err(db)?;
    }

    Ok(())
}

fn insert_action(conn: &Connection, action: &ActionRow) -> Result<(), String> {
    let values = sql_params![
        &action.id,
        &action.session_id,
        action.seq,
        action.parent_action_id.as_deref(),
        &action.kind,
        &action.tool_name,
        action.command.as_deref(),
        action.normalized_command.as_deref(),
        action.input_preview.as_deref(),
        action.output_preview.as_deref(),
        &action.status,
        action.exit_code,
        action.error_text.as_deref(),
        action.duration_ms,
        action.started_at,
        &action.span,
    ];
    conn.execute(INSERT_ACTION_SQL, values).map(drop).map_err(db)
}
