//! Incremental projection of session files into the store: a file is re-read only when its fingerprint changed.

use crate::extract::{ExtractedSession, extract};
use crate::query::ActionRow;
use crate::schema::db;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use session_journal::Metadata;
use session_journal::search::{self, MAX_SEARCH_BYTES};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SyncReport {
    pub scanned: usize,
    pub ingested: usize,
    /// Unchanged since the last sync.
    pub skipped: usize,
    pub errors: Vec<String>,
}

/// A file's identity for change detection.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Fingerprint {
    mtime_ns: String,
    size_bytes: i64,
    ino: i64,
}

fn fingerprint(path: &Path) -> Result<Fingerprint, String> {
    let metadata = std::fs::metadata(path).map_err(|e| format!("Failed to stat {}: {e}", path.display()))?;
    let mtime_ns = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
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
        [path],
        |row| {
            Ok(Fingerprint {
                mtime_ns: row.get(0)?,
                size_bytes: row.get(1)?,
                ino: row.get(2)?,
            })
        },
    )
    .optional()
    .map_err(db)
}

/// Projects the sessions under `roots` (started in `cwd_filter`, modified at or after `since_ms`) whose files changed
/// since they were last ingested. A file that cannot be read is named in `errors` and the rest go on.
pub fn sync(
    conn: &mut Connection,
    roots: &[PathBuf],
    cwd_filter: Option<&str>,
    since_ms: Option<i64>,
    now_ms: i64,
) -> Result<SyncReport, String> {
    let mut report = SyncReport::default();
    for metadata in search::list(roots, cwd_filter, since_ms.map(|v| v as f64)) {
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

fn ingest(
    conn: &mut Connection,
    metadata: &Metadata,
    path: &str,
    print: &Fingerprint,
    now_ms: i64,
) -> Result<(), String> {
    let extracted = extract(metadata)?;
    let tx = conn.transaction().map_err(db)?;
    replace_session(&tx, &extracted)?;
    tx.execute(
        "INSERT INTO ingested_files (path, mtime_ns, size_bytes, ino, session_id, ingested_at) \
         VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT(path) DO UPDATE SET mtime_ns = excluded.mtime_ns, \
         size_bytes = excluded.size_bytes, ino = excluded.ino, session_id = excluded.session_id, \
         ingested_at = excluded.ingested_at",
        params![path, print.mtime_ns, print.size_bytes, print.ino, metadata.id, now_ms],
    )
    .map_err(db)?;
    tx.commit().map_err(db)
}

fn replace_session(tx: &Transaction, extracted: &ExtractedSession) -> Result<(), String> {
    let s = &extracted.session;
    tx.execute("DELETE FROM actions WHERE session_id = ?", [&s.id])
        .map_err(db)?;
    tx.execute("DELETE FROM usage_events WHERE session_id = ?", [&s.id])
        .map_err(db)?;
    tx.execute(
        "INSERT OR REPLACE INTO sessions (id, cwd, parent_session_id, name, created_at, modified_at, model, \
         total_tokens, total_cost, action_count, error_count) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        params![
            s.id,
            s.cwd,
            s.parent_session_id,
            s.name,
            s.created_at,
            s.modified_at,
            s.model,
            s.total_tokens,
            s.total_cost,
            s.action_count,
            s.error_count
        ],
    )
    .map_err(db)?;
    let mut insert = tx
        .prepare(
            "INSERT OR REPLACE INTO actions (id, session_id, seq, parent_action_id, kind, tool_name, command, \
             normalized_command, input_preview, output_preview, status, exit_code, error_text, duration_ms, \
             started_at, span) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .map_err(db)?;
    for a in &extracted.actions {
        insert_action(&mut insert, a)?;
    }
    let mut usage = tx
        .prepare(
            "INSERT OR REPLACE INTO usage_events (session_id, seq, model, total_tokens, cost, at) \
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .map_err(db)?;
    for u in &extracted.usage {
        usage
            .execute(params![u.session_id, u.seq, u.model, u.total_tokens, u.cost, u.at])
            .map_err(db)?;
    }
    Ok(())
}

fn insert_action(insert: &mut rusqlite::Statement, a: &ActionRow) -> Result<(), String> {
    insert
        .execute(params![
            a.id,
            a.session_id,
            a.seq,
            a.parent_action_id,
            a.kind,
            a.tool_name,
            a.command,
            a.normalized_command,
            a.input_preview,
            a.output_preview,
            a.status,
            a.exit_code,
            a.error_text,
            a.duration_ms,
            a.started_at,
            a.span
        ])
        .map(drop)
        .map_err(db)
}
