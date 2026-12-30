use super::query::{build_extra_tokens, compute_branch_lineage, entry_on_lineage, parse_query};
use super::search::{empty_page, execute_fast_fts_search, execute_verified_search, normalize_limit};
use super::types::{
    BranchInfo, ConversationSource, ConversationWatermark, IndexableEntry, RepairReport, SEARCH_INDEX_SCHEMA_VERSION,
    SearchCursor, SearchIndexError, SearchIndexStatus, SearchPage, SearchQuery,
};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS search_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS search_watermarks (
    session_id TEXT PRIMARY KEY,
    last_indexed_seq INTEGER NOT NULL,
    active_branch_id TEXT NOT NULL,
    indexed_count INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS search_branches (
    session_id TEXT NOT NULL,
    branch_id TEXT NOT NULL,
    parent_branch_id TEXT,
    fork_seq INTEGER NOT NULL,
    PRIMARY KEY (session_id, branch_id)
);

CREATE TABLE IF NOT EXISTS search_entries (
    rowid INTEGER PRIMARY KEY,
    session_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    entry_id TEXT NOT NULL,
    branch_id TEXT NOT NULL,
    role TEXT NOT NULL,
    author_id TEXT,
    content TEXT NOT NULL,
    content_lower TEXT NOT NULL,
    extra_tokens TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    on_active_lineage INTEGER NOT NULL DEFAULT 1,
    UNIQUE(session_id, seq)
);

CREATE INDEX IF NOT EXISTS idx_search_entries_order
    ON search_entries(created_at_ms DESC, session_id ASC, seq DESC);
CREATE INDEX IF NOT EXISTS idx_search_entries_session_seq
    ON search_entries(session_id, seq DESC);
CREATE INDEX IF NOT EXISTS idx_search_entries_entry_id
    ON search_entries(session_id, entry_id);

CREATE VIRTUAL TABLE IF NOT EXISTS search_entries_fts USING fts5(
    content,
    extra_tokens,
    content='search_entries',
    content_rowid='rowid',
    tokenize='unicode61 remove_diacritics 0'
);
";

const INSERT_FTS_SQL: &str = "
INSERT INTO search_entries_fts(rowid, content, extra_tokens)
VALUES (?1, ?2, ?3)";

const DELETE_FTS_SQL: &str = "
INSERT INTO search_entries_fts(search_entries_fts, rowid, content, extra_tokens)
VALUES ('delete', ?1, ?2, ?3)";

pub(super) fn to_db_i64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

pub(super) fn from_db_u64(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

pub(super) fn map_sql(ctx: &str, err: rusqlite::Error) -> SearchIndexError {
    SearchIndexError::Sqlite(format!("{ctx}: {err}"))
}

fn map_io(ctx: &str, err: std::io::Error) -> SearchIndexError {
    SearchIndexError::Io(format!("{ctx}: {err}"))
}

fn cleanup_sidecars(db_path: &Path) {
    let mut wal = db_path.as_os_str().to_os_string();
    wal.push("-wal");
    let mut shm = db_path.as_os_str().to_os_string();
    shm.push("-shm");
    let _ = std::fs::remove_file(PathBuf::from(wal));
    let _ = std::fs::remove_file(PathBuf::from(shm));
}

fn validate_open_connection(conn: &Connection) -> Result<(), SearchIndexError> {
    let check: String = conn
        .query_row("PRAGMA quick_check", [], |r| r.get(0))
        .map_err(|err| SearchIndexError::Corrupt(format!("quick_check failed: {err}")))?;
    if !check.eq_ignore_ascii_case("ok") {
        return Err(SearchIndexError::Corrupt(format!("quick_check reported: {check}")));
    }
    let meta_exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'search_meta'",
            [],
            |r| r.get(0),
        )
        .map_err(|err| SearchIndexError::Corrupt(format!("inspect sqlite_master: {err}")))?;
    if meta_exists == 0 {
        return Err(SearchIndexError::SchemaMismatch {
            found: "missing_meta".to_owned(),
            expected: SEARCH_INDEX_SCHEMA_VERSION,
        });
    }
    let found_ver: Option<String> = conn
        .query_row("SELECT value FROM search_meta WHERE key = 'schema_version'", [], |r| {
            r.get(0)
        })
        .optional()
        .map_err(|err| SearchIndexError::Corrupt(format!("read schema_version: {err}")))?;
    let expected_str = SEARCH_INDEX_SCHEMA_VERSION.to_string();
    match found_ver {
        Some(v) if v == expected_str => Ok(()),
        Some(v) => Err(SearchIndexError::SchemaMismatch {
            found: v,
            expected: SEARCH_INDEX_SCHEMA_VERSION,
        }),
        None => Err(SearchIndexError::SchemaMismatch {
            found: "missing".to_owned(),
            expected: SEARCH_INDEX_SCHEMA_VERSION,
        }),
    }
}

fn init_fresh_schema(conn: &Connection) -> Result<(), SearchIndexError> {
    conn.execute_batch(SCHEMA_SQL)
        .map_err(|err| map_sql("init search schema", err))?;
    conn.execute(
        "INSERT OR REPLACE INTO search_meta (key, value) VALUES ('schema_version', ?1)",
        params![SEARCH_INDEX_SCHEMA_VERSION.to_string()],
    )
    .map_err(|err| map_sql("write schema_version", err))?;
    Ok(())
}

fn configure_live_connection(conn: &Connection) -> Result<(), SearchIndexError> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA temp_store = MEMORY;
         PRAGMA busy_timeout = 5000;",
    )
    .map_err(|err| map_sql("configure live search conn", err))
}

struct InnerState {
    conn: Option<Connection>,
}

pub struct SearchIndexStore {
    db_path: PathBuf,
    inner: Mutex<InnerState>,
    needs_rebuild: AtomicBool,
    rebuild_count: AtomicU64,
    staging_seq: AtomicU64,
}

impl SearchIndexStore {
    /// Opens `db_path` (typically `server/search.sqlite`). If the file does not exist yet,
    /// atomically creates an empty schema via staging + `rustix::fs::rename`. If the existing
    /// file is corrupt or has a schema mismatch, preserves it until `rebuild_atomic` swaps in a
    /// complete replacement (`InvAtomicRebuildComplete`).
    pub fn open(db_path: &Path) -> Result<Self, SearchIndexError> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).map_err(|err| map_io("create search index dir", err))?;
        }
        let store = Self {
            db_path: db_path.to_path_buf(),
            inner: Mutex::new(InnerState { conn: None }),
            needs_rebuild: AtomicBool::new(false),
            rebuild_count: AtomicU64::new(0),
            staging_seq: AtomicU64::new(1),
        };
        if !db_path.exists() {
            store.rebuild_atomic(&[], 0)?;
            store.rebuild_count.store(0, Ordering::Relaxed);
            return Ok(store);
        }
        match Connection::open(db_path) {
            Ok(conn) => {
                if validate_open_connection(&conn).is_ok() && configure_live_connection(&conn).is_ok() {
                    let mut guard = store.inner.lock().map_err(|_| SearchIndexError::LockPoisoned)?;
                    guard.conn = Some(conn);
                    store.needs_rebuild.store(false, Ordering::Relaxed);
                } else {
                    store.needs_rebuild.store(true, Ordering::Relaxed);
                }
            }
            Err(_) => {
                store.needs_rebuild.store(true, Ordering::Relaxed);
            }
        }
        Ok(store)
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn needs_rebuild(&self) -> bool {
        if self.needs_rebuild.load(Ordering::Acquire) || !self.db_path.exists() {
            return true;
        }
        let Ok(guard) = self.inner.lock() else {
            return true;
        };
        match guard.conn.as_ref() {
            Some(conn) => validate_open_connection(conn).is_err(),
            None => true,
        }
    }

    fn next_staging_path(&self) -> PathBuf {
        let seq = self.staging_seq.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let file_name = self
            .db_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("search.sqlite");
        let staging_name = format!("{file_name}.staging.{pid}.{seq}");
        match self.db_path.parent() {
            Some(parent) => parent.join(staging_name),
            None => PathBuf::from(staging_name),
        }
    }

    /// Writes a partial staging file without renaming it into place, simulating an interrupted
    /// rebuild so tests can verify the live index remains intact (`InvAtomicRebuildComplete`).
    pub fn write_interrupted_staging_file(
        &self,
        sources: &[ConversationSource],
        now_ms: u64,
    ) -> Result<PathBuf, SearchIndexError> {
        let staging = self.next_staging_path();
        let conn = Connection::open(&staging).map_err(|err| map_sql("open staging", err))?;
        init_fresh_schema(&conn)?;
        if let Some(first) = sources.first() {
            let tx = conn
                .unchecked_transaction()
                .map_err(|err| map_sql("begin staging tx", err))?;
            write_conversation_full(&tx, first, now_ms)?;
            tx.commit().map_err(|err| map_sql("commit staging tx", err))?;
        }
        drop(conn);
        Ok(staging)
    }

    /// Atomically builds a complete replacement index in a staging file and swaps it into
    /// `self.db_path` using `rustix::fs::rename`. Zero half-built index is ever visible.
    pub fn rebuild_atomic(
        &self,
        sources: &[ConversationSource],
        now_ms: u64,
    ) -> Result<RepairReport, SearchIndexError> {
        let mut guard = self.inner.lock().map_err(|_| SearchIndexError::LockPoisoned)?;
        let staging = self.next_staging_path();

        let build_result: Result<(u64, usize), SearchIndexError> = (|| {
            let mut conn = Connection::open(&staging).map_err(|err| map_sql("open staging db", err))?;
            conn.execute_batch(
                "PRAGMA journal_mode = DELETE;
                 PRAGMA synchronous = OFF;
                 PRAGMA temp_store = MEMORY;",
            )
            .map_err(|err| map_sql("configure staging db", err))?;
            init_fresh_schema(&conn)?;

            let mut entries_indexed = 0u64;
            let mut watermarks_advanced = 0usize;
            let tx = conn.transaction().map_err(|err| map_sql("begin rebuild tx", err))?;
            for source in sources {
                if source.deleted {
                    continue;
                }
                let count = write_conversation_full(&tx, source, now_ms)?;
                entries_indexed = entries_indexed.saturating_add(count);
                if count > 0 {
                    watermarks_advanced += 1;
                }
            }
            tx.commit().map_err(|err| map_sql("commit rebuild tx", err))?;
            conn.execute_batch("PRAGMA synchronous = NORMAL;")
                .map_err(|err| map_sql("finalize staging db", err))?;
            Ok((entries_indexed, watermarks_advanced))
        })();

        let (entries_indexed, watermarks_advanced) = match build_result {
            Ok(stats) => stats,
            Err(err) => {
                let _ = std::fs::remove_file(&staging);
                cleanup_sidecars(&staging);
                return Err(err);
            }
        };

        // Close live connection before swapping so no stale WAL sidecar replays over the new DB.
        guard.conn = None;
        cleanup_sidecars(&self.db_path);
        if let Err(err) = rustix::fs::rename(&staging, &self.db_path) {
            let _ = std::fs::remove_file(&staging);
            return Err(SearchIndexError::Io(format!(
                "atomic rename staging -> live failed: {err}"
            )));
        }

        let live_conn = Connection::open(&self.db_path).map_err(|err| map_sql("reopen live search db", err))?;
        configure_live_connection(&live_conn)?;
        guard.conn = Some(live_conn);
        self.needs_rebuild.store(false, Ordering::Release);
        self.rebuild_count.fetch_add(1, Ordering::Relaxed);

        let conversations_purged = sources.iter().filter(|s| s.deleted).count();
        Ok(RepairReport {
            rebuilt: true,
            conversations_checked: sources.len(),
            entries_indexed,
            conversations_purged,
            watermarks_advanced,
        })
    }

    /// Incrementally catches up or repairs conversations from read-only committed transcripts.
    /// Automatically triggers `rebuild_atomic` if the index file is missing, corrupt, or has a
    /// mismatched schema version.
    pub fn sync_conversations(
        &self,
        sources: &[ConversationSource],
        now_ms: u64,
    ) -> Result<RepairReport, SearchIndexError> {
        if self.needs_rebuild() {
            return self.rebuild_atomic(sources, now_ms);
        }
        let mut guard = self.inner.lock().map_err(|_| SearchIndexError::LockPoisoned)?;
        let Some(conn) = guard.conn.as_mut() else {
            drop(guard);
            return self.rebuild_atomic(sources, now_ms);
        };
        if validate_open_connection(conn).is_err() {
            drop(guard);
            return self.rebuild_atomic(sources, now_ms);
        }

        let tx = conn.transaction().map_err(|err| map_sql("begin sync tx", err))?;
        let mut entries_indexed = 0u64;
        let mut conversations_purged = 0usize;
        let mut watermarks_advanced = 0usize;

        for source in sources {
            if source.deleted {
                if purge_conversation(&tx, &source.session_id)? > 0 {
                    conversations_purged += 1;
                }
                continue;
            }
            let existing = load_watermark(&tx, &source.session_id)?;
            let max_source_seq = source.entries.iter().map(|e| e.seq).max().unwrap_or(0);
            let stored_branches = load_branches(&tx, &source.session_id)?;
            let branches_same = branches_equal(&stored_branches, &source.branches);

            let can_append_only = match &existing {
                Some(wm)
                    if wm.active_branch_id == source.active_branch_id
                        && branches_same
                        && wm.last_indexed_seq <= max_source_seq =>
                {
                    let source_prefix_count =
                        source.entries.iter().filter(|e| e.seq <= wm.last_indexed_seq).count() as u64;
                    source_prefix_count == wm.indexed_count
                }
                _ => false,
            };

            if can_append_only {
                let wm = existing.as_ref().map_or(0, |w| w.last_indexed_seq);
                let lineage = compute_branch_lineage(&source.branches, &source.active_branch_id);
                let mut added = 0u64;
                for entry in &source.entries {
                    if entry.seq > wm {
                        insert_entry_row(&tx, entry, entry_on_lineage(entry, &lineage))?;
                        added += 1;
                    }
                }
                if added > 0 {
                    let new_count = existing.as_ref().map_or(0, |w| w.indexed_count) + added;
                    upsert_watermark(
                        &tx,
                        &source.session_id,
                        max_source_seq,
                        &source.active_branch_id,
                        new_count,
                        now_ms,
                    )?;
                    entries_indexed = entries_indexed.saturating_add(added);
                    watermarks_advanced += 1;
                }
            } else {
                purge_conversation(&tx, &source.session_id)?;
                let count = write_conversation_full(&tx, source, now_ms)?;
                entries_indexed = entries_indexed.saturating_add(count);
                if existing.as_ref().is_none_or(|w| max_source_seq > w.last_indexed_seq) && count > 0 {
                    watermarks_advanced += 1;
                }
            }
        }

        tx.commit().map_err(|err| map_sql("commit sync tx", err))?;
        Ok(RepairReport {
            rebuilt: false,
            conversations_checked: sources.len(),
            entries_indexed,
            conversations_purged,
            watermarks_advanced,
        })
    }

    pub fn status(&self, allowed_sessions: Option<&BTreeSet<String>>) -> Result<SearchIndexStatus, SearchIndexError> {
        let needs_rebuild = self.needs_rebuild();
        let rebuild_count = self.rebuild_count.load(Ordering::Relaxed);
        if needs_rebuild {
            return Ok(SearchIndexStatus {
                db_path: self.db_path.display().to_string(),
                schema_version: SEARCH_INDEX_SCHEMA_VERSION,
                healthy: false,
                needs_rebuild: true,
                conversation_count: 0,
                indexed_entries: 0,
                watermarks: Vec::new(),
                rebuild_count,
            });
        }
        let guard = self.inner.lock().map_err(|_| SearchIndexError::LockPoisoned)?;
        let Some(conn) = guard.conn.as_ref() else {
            return Ok(SearchIndexStatus {
                db_path: self.db_path.display().to_string(),
                schema_version: SEARCH_INDEX_SCHEMA_VERSION,
                healthy: false,
                needs_rebuild: true,
                conversation_count: 0,
                indexed_entries: 0,
                watermarks: Vec::new(),
                rebuild_count,
            });
        };

        let mut stmt = conn
            .prepare_cached(
                "SELECT session_id, last_indexed_seq, active_branch_id, indexed_count, updated_at_ms
                 FROM search_watermarks
                 ORDER BY session_id ASC",
            )
            .map_err(|err| map_sql("prepare status watermarks", err))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(ConversationWatermark {
                    session_id: r.get(0)?,
                    last_indexed_seq: from_db_u64(r.get(1)?),
                    active_branch_id: r.get(2)?,
                    indexed_count: from_db_u64(r.get(3)?),
                    updated_at_ms: from_db_u64(r.get(4)?),
                })
            })
            .map_err(|err| map_sql("query status watermarks", err))?;

        let mut watermarks = Vec::new();
        let mut indexed_entries = 0u64;
        for row in rows {
            let wm = row.map_err(|err| map_sql("decode watermark", err))?;
            if allowed_sessions.is_none_or(|set| set.contains(&wm.session_id)) {
                indexed_entries = indexed_entries.saturating_add(wm.indexed_count);
                watermarks.push(wm);
            }
        }
        Ok(SearchIndexStatus {
            db_path: self.db_path.display().to_string(),
            schema_version: SEARCH_INDEX_SCHEMA_VERSION,
            healthy: true,
            needs_rebuild: false,
            conversation_count: watermarks.len() as u64,
            indexed_entries,
            watermarks,
            rebuild_count,
        })
    }

    pub fn search(&self, query: &SearchQuery) -> Result<SearchPage, SearchIndexError> {
        let parsed = parse_query(&query.query)?;
        let limit = normalize_limit(query.limit);
        let cursor = match query.cursor.as_deref() {
            Some(c) if !c.is_empty() => Some(SearchCursor::decode(c)?),
            _ => None,
        };
        if let Some(filter) = &query.session_filter
            && filter.is_empty()
        {
            return Ok(empty_page(false));
        }

        let guard = self.inner.lock().map_err(|_| SearchIndexError::LockPoisoned)?;
        let Some(conn) = guard.conn.as_ref() else {
            return Ok(empty_page(true));
        };

        if parsed.is_pure_fts_exact() && query.branch_id.is_none() {
            return execute_fast_fts_search(conn, &parsed, query, cursor.as_ref(), limit);
        }
        execute_verified_search(conn, &parsed, query, cursor.as_ref(), limit)
    }
}

fn write_conversation_full(
    conn: &Connection,
    source: &ConversationSource,
    now_ms: u64,
) -> Result<u64, SearchIndexError> {
    let lineage = compute_branch_lineage(&source.branches, &source.active_branch_id);
    for br in &source.branches {
        conn.execute(
            "INSERT OR REPLACE INTO search_branches (session_id, branch_id, parent_branch_id, fork_seq)
             VALUES (?1, ?2, ?3, ?4)",
            params![source.session_id, br.id, br.parent_branch_id, to_db_i64(br.fork_seq)],
        )
        .map_err(|err| map_sql("insert search_branches", err))?;
    }
    let mut max_seq = 0u64;
    let mut count = 0u64;
    for entry in &source.entries {
        insert_entry_row(conn, entry, entry_on_lineage(entry, &lineage))?;
        max_seq = max_seq.max(entry.seq);
        count += 1;
    }
    upsert_watermark(
        conn,
        &source.session_id,
        max_seq,
        &source.active_branch_id,
        count,
        now_ms,
    )?;
    Ok(count)
}

fn insert_entry_row(
    conn: &Connection,
    entry: &IndexableEntry,
    on_active_lineage: bool,
) -> Result<(), SearchIndexError> {
    let content_lower = entry.content.to_lowercase();
    let extra_tokens = build_extra_tokens(&content_lower);
    let mut stmt = conn
        .prepare_cached(
            "INSERT INTO search_entries
                (session_id, seq, entry_id, branch_id, role, author_id, content, content_lower, extra_tokens, created_at_ms, on_active_lineage)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        )
        .map_err(|err| map_sql("prepare insert search_entries", err))?;
    stmt.execute(params![
        entry.session_id,
        to_db_i64(entry.seq),
        entry.entry_id,
        entry.branch_id,
        entry.role,
        entry.author_id,
        entry.content,
        content_lower,
        extra_tokens,
        to_db_i64(entry.created_at_ms),
        i64::from(on_active_lineage),
    ])
    .map_err(|err| map_sql("insert search_entries", err))?;
    let rowid = conn.last_insert_rowid();
    let mut fts_stmt = conn
        .prepare_cached(INSERT_FTS_SQL)
        .map_err(|err| map_sql("prepare insert fts", err))?;
    fts_stmt
        .execute(params![rowid, entry.content, extra_tokens])
        .map_err(|err| map_sql("insert fts", err))?;
    Ok(())
}

fn purge_conversation(conn: &Connection, session_id: &str) -> Result<usize, SearchIndexError> {
    let mut select_stmt = conn
        .prepare_cached("SELECT rowid, content, extra_tokens FROM search_entries WHERE session_id = ?1")
        .map_err(|err| map_sql("prepare purge select", err))?;
    let rows = select_stmt
        .query_map(params![session_id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
        })
        .map_err(|err| map_sql("query purge select", err))?;
    let mut to_delete = Vec::new();
    for row in rows {
        to_delete.push(row.map_err(|err| map_sql("decode purge row", err))?);
    }
    let mut del_fts = conn
        .prepare_cached(DELETE_FTS_SQL)
        .map_err(|err| map_sql("prepare delete fts", err))?;
    for (rowid, content, extra) in &to_delete {
        del_fts
            .execute(params![rowid, content, extra])
            .map_err(|err| map_sql("delete fts row", err))?;
    }
    let deleted_entries = conn
        .execute("DELETE FROM search_entries WHERE session_id = ?1", params![session_id])
        .map_err(|err| map_sql("delete search_entries", err))?;
    conn.execute("DELETE FROM search_branches WHERE session_id = ?1", params![session_id])
        .map_err(|err| map_sql("delete search_branches", err))?;
    let deleted_wm = conn
        .execute(
            "DELETE FROM search_watermarks WHERE session_id = ?1",
            params![session_id],
        )
        .map_err(|err| map_sql("delete search_watermarks", err))?;
    Ok(deleted_entries.max(deleted_wm))
}

fn upsert_watermark(
    conn: &Connection,
    session_id: &str,
    last_indexed_seq: u64,
    active_branch_id: &str,
    indexed_count: u64,
    updated_at_ms: u64,
) -> Result<(), SearchIndexError> {
    conn.execute(
        "INSERT OR REPLACE INTO search_watermarks
            (session_id, last_indexed_seq, active_branch_id, indexed_count, updated_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            session_id,
            to_db_i64(last_indexed_seq),
            active_branch_id,
            to_db_i64(indexed_count),
            to_db_i64(updated_at_ms),
        ],
    )
    .map_err(|err| map_sql("upsert watermark", err))?;
    Ok(())
}

fn load_watermark(conn: &Connection, session_id: &str) -> Result<Option<ConversationWatermark>, SearchIndexError> {
    conn.query_row(
        "SELECT session_id, last_indexed_seq, active_branch_id, indexed_count, updated_at_ms
         FROM search_watermarks
         WHERE session_id = ?1",
        params![session_id],
        |r| {
            Ok(ConversationWatermark {
                session_id: r.get(0)?,
                last_indexed_seq: from_db_u64(r.get(1)?),
                active_branch_id: r.get(2)?,
                indexed_count: from_db_u64(r.get(3)?),
                updated_at_ms: from_db_u64(r.get(4)?),
            })
        },
    )
    .optional()
    .map_err(|err| map_sql("load watermark", err))
}

pub(super) fn load_branches(conn: &Connection, session_id: &str) -> Result<Vec<BranchInfo>, SearchIndexError> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT branch_id, parent_branch_id, fork_seq
             FROM search_branches
             WHERE session_id = ?1
             ORDER BY branch_id ASC",
        )
        .map_err(|err| map_sql("prepare load branches", err))?;
    let rows = stmt
        .query_map(params![session_id], |r| {
            Ok(BranchInfo {
                id: r.get(0)?,
                parent_branch_id: r.get(1)?,
                fork_seq: from_db_u64(r.get(2)?),
            })
        })
        .map_err(|err| map_sql("query load branches", err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sql("decode branch", err))?);
    }
    Ok(out)
}

fn branches_equal(stored: &[BranchInfo], incoming: &[BranchInfo]) -> bool {
    if stored.len() != incoming.len() {
        return false;
    }
    let mut a: Vec<&BranchInfo> = stored.iter().collect();
    let mut b: Vec<&BranchInfo> = incoming.iter().collect();
    a.sort_by(|x, y| x.id.cmp(&y.id));
    b.sort_by(|x, y| x.id.cmp(&y.id));
    a == b
}
