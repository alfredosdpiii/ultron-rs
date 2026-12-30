//! Durable SQLite storage for first-class `session` workspaces (`PR-33`).

use super::types::{
    DEFAULT_HISTORY_PAGE_LIMIT, HeldResource, HistoryEntry, HistoryPage, MAX_HISTORY_PAGE_LIMIT, QueuedPrompt,
    SESSION_THING_KIND, SessionBranch, SessionDefaults, SessionPlacement, SessionRecord, SessionStatus,
    SessionWorkspaceError, SubmitReceipt,
};
use crate::things_admin::ShareRole;
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;
use std::sync::Mutex;

const SCHEMA_SQL: &str = "
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA foreign_keys = ON;
CREATE TABLE IF NOT EXISTS sessions (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    thing_id TEXT NOT NULL,
    name TEXT NOT NULL,
    status TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    folder_path TEXT NOT NULL,
    machine TEXT NOT NULL,
    is_private INTEGER NOT NULL,
    model TEXT,
    account_id TEXT,
    active_branch_id TEXT NOT NULL,
    active_epoch INTEGER NOT NULL,
    forked_from_session_id TEXT,
    forked_at_seq INTEGER,
    in_flight_turn_id TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    archived_at_ms INTEGER,
    removed_at_ms INTEGER,
    access_version INTEGER NOT NULL DEFAULT 1
);
CREATE INDEX IF NOT EXISTS idx_sessions_status ON sessions(status, updated_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_sessions_workspace ON sessions(workspace_id, status);

CREATE TABLE IF NOT EXISTS session_defaults (
    scope_id TEXT PRIMARY KEY,
    model TEXT,
    account_id TEXT,
    folder_path TEXT,
    machine TEXT,
    is_private INTEGER NOT NULL DEFAULT 0,
    updated_at_ms INTEGER NOT NULL,
    updated_by TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS session_branches (
    session_id TEXT NOT NULL,
    id TEXT NOT NULL,
    name TEXT NOT NULL,
    parent_branch_id TEXT,
    fork_seq INTEGER NOT NULL DEFAULT 0,
    head_seq INTEGER NOT NULL DEFAULT 0,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (session_id, id)
);

CREATE TABLE IF NOT EXISTS session_history (
    session_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    entry_id TEXT NOT NULL,
    branch_id TEXT NOT NULL,
    turn_id TEXT,
    epoch INTEGER NOT NULL,
    role TEXT NOT NULL,
    content TEXT NOT NULL,
    model TEXT,
    submit_id TEXT,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (session_id, seq)
);
CREATE INDEX IF NOT EXISTS idx_session_history_branch
    ON session_history(session_id, branch_id, seq DESC);

CREATE TABLE IF NOT EXISTS session_queue (
    queue_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    submit_id TEXT NOT NULL,
    author_id TEXT NOT NULL,
    prompt TEXT NOT NULL,
    resolved_prompt TEXT NOT NULL,
    model_override TEXT,
    enqueued_at_ms INTEGER NOT NULL,
    status TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_session_queue_fifo
    ON session_queue(session_id, status, enqueued_at_ms ASC, queue_id ASC);

CREATE TABLE IF NOT EXISTS session_submits (
    session_id TEXT NOT NULL,
    submit_id TEXT NOT NULL,
    receipt_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (session_id, submit_id)
);

CREATE TABLE IF NOT EXISTS session_holds (
    hold_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    label TEXT NOT NULL,
    acquired_at_ms INTEGER NOT NULL,
    released_at_ms INTEGER
);
CREATE INDEX IF NOT EXISTS idx_session_holds_session
    ON session_holds(session_id, released_at_ms);

CREATE TABLE IF NOT EXISTS session_access_grants (
    session_id TEXT NOT NULL,
    person_id TEXT NOT NULL,
    role TEXT NOT NULL,
    PRIMARY KEY (session_id, person_id)
);
";

const SELECT_SESSION_COLS: &str = "id, kind, thing_id, name, status, owner_id, workspace_id, folder_path, machine, \
     is_private, model, account_id, active_branch_id, active_epoch, \
     forked_from_session_id, forked_at_seq, in_flight_turn_id, \
     created_at_ms, updated_at_ms, archived_at_ms, removed_at_ms, access_version";

const UPSERT_SESSION_SQL: &str = "
INSERT INTO sessions (
    id, kind, thing_id, name, status, owner_id, workspace_id, folder_path, machine,
    is_private, model, account_id, active_branch_id, active_epoch,
    forked_from_session_id, forked_at_seq, in_flight_turn_id,
    created_at_ms, updated_at_ms, archived_at_ms, removed_at_ms, access_version
) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)
ON CONFLICT(id) DO UPDATE SET
    name = excluded.name,
    status = excluded.status,
    workspace_id = excluded.workspace_id,
    folder_path = excluded.folder_path,
    machine = excluded.machine,
    is_private = excluded.is_private,
    model = excluded.model,
    account_id = excluded.account_id,
    active_branch_id = excluded.active_branch_id,
    active_epoch = excluded.active_epoch,
    in_flight_turn_id = excluded.in_flight_turn_id,
    updated_at_ms = excluded.updated_at_ms,
    archived_at_ms = excluded.archived_at_ms,
    removed_at_ms = excluded.removed_at_ms,
    access_version = excluded.access_version";

const INSERT_HISTORY_SQL: &str = "
INSERT INTO session_history (
    session_id, seq, entry_id, branch_id, turn_id, epoch, role, content, model, submit_id, created_at_ms
) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)";

fn to_db_i64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

fn from_db_u64(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

fn map_storage_err(ctx: &str, err: rusqlite::Error) -> SessionWorkspaceError {
    SessionWorkspaceError::Storage(format!("{ctx}: {err}"))
}

pub struct SessionStorage {
    conn: Mutex<Connection>,
}

impl SessionStorage {
    pub fn open_path(path: &Path) -> Result<Self, SessionWorkspaceError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|err| SessionWorkspaceError::Storage(format!("create session db dir: {err}")))?;
        }
        let conn = Connection::open(path).map_err(|err| map_storage_err("open session db", err))?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self, SessionWorkspaceError> {
        let conn = Connection::open_in_memory().map_err(|err| map_storage_err("open in-memory session db", err))?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self, SessionWorkspaceError> {
        conn.execute_batch(SCHEMA_SQL)
            .map_err(|err| map_storage_err("init session schema", err))?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, SessionWorkspaceError> {
        self.conn
            .lock()
            .map_err(|_| SessionWorkspaceError::Storage("session storage lock poisoned".to_owned()))
    }

    pub fn upsert_session(&self, rec: &SessionRecord) -> Result<(), SessionWorkspaceError> {
        let conn = self.lock()?;
        exec_upsert_session(&conn, rec)
    }

    pub fn get_session(&self, id: &str) -> Result<Option<SessionRecord>, SessionWorkspaceError> {
        let conn = self.lock()?;
        let sql = format!("SELECT {SELECT_SESSION_COLS} FROM sessions WHERE id = ?1");
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|err| map_storage_err("prepare get_session", err))?;
        stmt.query_row(params![id], row_to_session)
            .optional()
            .map_err(|err| map_storage_err("query get_session", err))
    }

    pub fn list_sessions(&self, include_removed: bool) -> Result<Vec<SessionRecord>, SessionWorkspaceError> {
        let conn = self.lock()?;
        let filter = if include_removed {
            ""
        } else {
            "WHERE status != 'removed' "
        };
        let sql = format!("SELECT {SELECT_SESSION_COLS} FROM sessions {filter}ORDER BY updated_at_ms DESC, id ASC");
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|err| map_storage_err("prepare list_sessions", err))?;
        let rows = stmt
            .query_map([], row_to_session)
            .map_err(|err| map_storage_err("query list_sessions", err))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|err| map_storage_err("decode session row", err))
    }

    pub fn upsert_defaults(&self, defaults: &SessionDefaults) -> Result<(), SessionWorkspaceError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO session_defaults (scope_id, model, account_id, folder_path, machine, is_private, updated_at_ms, updated_by)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(scope_id) DO UPDATE SET
                model = excluded.model, account_id = excluded.account_id,
                folder_path = excluded.folder_path, machine = excluded.machine,
                is_private = excluded.is_private, updated_at_ms = excluded.updated_at_ms,
                updated_by = excluded.updated_by",
            params![
                defaults.scope_id,
                defaults.model,
                defaults.account_id,
                defaults.folder_path,
                defaults.machine,
                i64::from(defaults.is_private),
                to_db_i64(defaults.updated_at_ms),
                defaults.updated_by,
            ],
        )
        .map_err(|err| map_storage_err("upsert defaults", err))?;
        Ok(())
    }

    pub fn get_defaults(&self, scope_id: &str) -> Result<Option<SessionDefaults>, SessionWorkspaceError> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT scope_id, model, account_id, folder_path, machine, is_private, updated_at_ms, updated_by
             FROM session_defaults WHERE scope_id = ?1",
            params![scope_id],
            row_to_defaults,
        )
        .optional()
        .map_err(|err| map_storage_err("get defaults", err))
    }

    pub fn upsert_branch(&self, session_id: &str, branch: &SessionBranch) -> Result<(), SessionWorkspaceError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO session_branches (session_id, id, name, parent_branch_id, fork_seq, head_seq, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(session_id, id) DO UPDATE SET name = excluded.name, head_seq = excluded.head_seq",
            params![
                session_id,
                branch.id,
                branch.name,
                branch.parent_branch_id,
                to_db_i64(branch.fork_seq),
                to_db_i64(branch.head_seq),
                to_db_i64(branch.created_at_ms),
            ],
        )
        .map_err(|err| map_storage_err("upsert branch", err))?;
        Ok(())
    }

    pub fn list_branches(&self, session_id: &str) -> Result<Vec<SessionBranch>, SessionWorkspaceError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, name, parent_branch_id, fork_seq, head_seq, created_at_ms
                 FROM session_branches WHERE session_id = ?1 ORDER BY created_at_ms ASC, id ASC",
            )
            .map_err(|err| map_storage_err("prepare list_branches", err))?;
        let rows = stmt
            .query_map(params![session_id], row_to_branch)
            .map_err(|err| map_storage_err("query list_branches", err))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|err| map_storage_err("decode branch row", err))
    }

    pub fn append_history(&self, mut entry: HistoryEntry) -> Result<HistoryEntry, SessionWorkspaceError> {
        let conn = self.lock()?;
        let next_seq: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(seq), 0) + 1 FROM session_history WHERE session_id = ?1",
                params![entry.session_id],
                |row| row.get(0),
            )
            .map_err(|err| map_storage_err("next history seq", err))?;
        entry.seq = from_db_u64(next_seq);
        insert_history_row(&conn, &entry, next_seq)?;
        conn.execute(
            "UPDATE session_branches SET head_seq = ?1 WHERE session_id = ?2 AND id = ?3",
            params![next_seq, entry.session_id, entry.branch_id],
        )
        .map_err(|err| map_storage_err("update branch head_seq", err))?;
        Ok(entry)
    }

    fn in_tx<T>(
        &self,
        label: &str,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, SessionWorkspaceError>,
    ) -> Result<T, SessionWorkspaceError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|err| map_storage_err(label, err))?;
        let out = f(&tx)?;
        tx.commit().map_err(|err| map_storage_err(label, err))?;
        Ok(out)
    }

    /// Bulk-inserts history entries inside one SQLite transaction.
    pub fn seed_history_entries(
        &self,
        session_id: &str,
        entries: &[HistoryEntry],
    ) -> Result<u64, SessionWorkspaceError> {
        self.in_tx("seed history tx", |tx| seed_entries_in_tx(tx, session_id, entries))
    }

    pub fn fork_history_prefix(
        &self,
        src_session_id: &str,
        src_branch_id: &str,
        dst_session_id: &str,
        dst_branch_id: &str,
        up_to_seq: Option<u64>,
    ) -> Result<u64, SessionWorkspaceError> {
        let spec = ForkPrefixSpec {
            src_session_id,
            src_branch_id,
            dst_session_id,
            dst_branch_id,
            limit_seq: up_to_seq.map_or(i64::MAX, to_db_i64),
        };
        self.in_tx("fork prefix tx", |tx| copy_prefix_in_tx(tx, &spec))
    }

    pub fn paged_history(
        &self,
        session_id: &str,
        branch_id: &str,
        before_seq: Option<u64>,
        limit: Option<usize>,
    ) -> Result<HistoryPage, SessionWorkspaceError> {
        let conn = self.lock()?;
        let page_limit = limit
            .unwrap_or(DEFAULT_HISTORY_PAGE_LIMIT)
            .clamp(1, MAX_HISTORY_PAGE_LIMIT);
        let total_entries = count_branch_history(&conn, session_id, branch_id)?;
        let mut entries = fetch_history_desc(&conn, session_id, branch_id, before_seq, page_limit.saturating_add(1))?;
        let has_more = entries.len() > page_limit;
        if has_more {
            entries.truncate(page_limit);
        }
        entries.reverse();
        let next_before_seq = has_more.then(|| entries.first().map(|e| e.seq)).flatten();
        Ok(HistoryPage {
            session_id: session_id.to_owned(),
            branch_id: branch_id.to_owned(),
            entries,
            total_entries,
            has_more,
            next_before_seq,
        })
    }

    pub fn list_all_history(&self, session_id: &str) -> Result<Vec<HistoryEntry>, SessionWorkspaceError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare_cached(
                "SELECT seq, entry_id, session_id, branch_id, turn_id, epoch, role, content, model, submit_id, created_at_ms
                 FROM session_history
                 WHERE session_id = ?1
                 ORDER BY seq ASC",
            )
            .map_err(|err| map_storage_err("prepare list_all_history", err))?;
        let rows = stmt
            .query_map(params![session_id], row_to_history)
            .map_err(|err| map_storage_err("query list_all_history", err))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|err| map_storage_err("decode list_all_history", err))
    }

    pub fn get_history_by_entry_id(
        &self,
        session_id: &str,
        entry_id: &str,
    ) -> Result<Option<HistoryEntry>, SessionWorkspaceError> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT seq, entry_id, session_id, branch_id, turn_id, epoch, role, content, model, submit_id, created_at_ms
             FROM session_history
             WHERE session_id = ?1 AND entry_id = ?2",
            params![session_id, entry_id],
            row_to_history,
        )
        .optional()
        .map_err(|err| map_storage_err("get_history_by_entry_id", err))
    }

    pub fn delete_history_entry(&self, session_id: &str, seq: u64) -> Result<bool, SessionWorkspaceError> {
        let conn = self.lock()?;
        let changed = conn
            .execute(
                "DELETE FROM session_history WHERE session_id = ?1 AND seq = ?2",
                params![session_id, to_db_i64(seq)],
            )
            .map_err(|err| map_storage_err("delete_history_entry", err))?;
        Ok(changed > 0)
    }

    pub fn get_submit_receipt(
        &self,
        session_id: &str,
        submit_id: &str,
    ) -> Result<Option<SubmitReceipt>, SessionWorkspaceError> {
        let conn = self.lock()?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT receipt_json FROM session_submits WHERE session_id = ?1 AND submit_id = ?2",
                params![session_id, submit_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|err| map_storage_err("get submit receipt", err))?;
        raw.map(|s| {
            serde_json::from_str(&s)
                .map_err(|err| SessionWorkspaceError::Storage(format!("parse submit receipt: {err}")))
        })
        .transpose()
    }

    pub fn save_submit_receipt(
        &self,
        receipt: &SubmitReceipt,
        created_at_ms: u64,
    ) -> Result<(), SessionWorkspaceError> {
        let conn = self.lock()?;
        let raw = serde_json::to_string(receipt)
            .map_err(|err| SessionWorkspaceError::Storage(format!("serialize submit receipt: {err}")))?;
        conn.execute(
            "INSERT INTO session_submits (session_id, submit_id, receipt_json, created_at_ms)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(session_id, submit_id) DO UPDATE SET receipt_json = excluded.receipt_json",
            params![receipt.session_id, receipt.submit_id, raw, to_db_i64(created_at_ms)],
        )
        .map_err(|err| map_storage_err("save submit receipt", err))?;
        Ok(())
    }

    pub fn enqueue_prompt(&self, item: &QueuedPrompt) -> Result<(), SessionWorkspaceError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO session_queue (
                queue_id, session_id, submit_id, author_id, prompt, resolved_prompt, model_override, enqueued_at_ms, status
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                item.queue_id,
                item.session_id,
                item.submit_id,
                item.author_id,
                item.prompt,
                item.resolved_prompt,
                item.model_override,
                to_db_i64(item.enqueued_at_ms),
                item.status,
            ],
        )
        .map_err(|err| map_storage_err("enqueue prompt", err))?;
        Ok(())
    }

    pub fn list_pending_queue(&self, session_id: &str) -> Result<Vec<QueuedPrompt>, SessionWorkspaceError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT queue_id, session_id, submit_id, author_id, prompt, resolved_prompt, model_override, enqueued_at_ms, status
                 FROM session_queue WHERE session_id = ?1 AND status = 'queued'
                 ORDER BY enqueued_at_ms ASC, queue_id ASC",
            )
            .map_err(|err| map_storage_err("prepare list_pending_queue", err))?;
        let rows = stmt
            .query_map(params![session_id], row_to_queued)
            .map_err(|err| map_storage_err("query list_pending_queue", err))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|err| map_storage_err("decode queued prompt", err))
    }

    pub fn pop_next_queued(&self, session_id: &str) -> Result<Option<QueuedPrompt>, SessionWorkspaceError> {
        let mut conn = self.lock()?;
        let tx = conn
            .transaction()
            .map_err(|err| map_storage_err("begin pop queue tx", err))?;
        let next = tx
            .query_row(
                "SELECT queue_id, session_id, submit_id, author_id, prompt, resolved_prompt, model_override, enqueued_at_ms, status
                 FROM session_queue WHERE session_id = ?1 AND status = 'queued'
                 ORDER BY enqueued_at_ms ASC, queue_id ASC LIMIT 1",
                params![session_id],
                row_to_queued,
            )
            .optional()
            .map_err(|err| map_storage_err("select next queued", err))?;
        if let Some(ref item) = next {
            tx.execute(
                "UPDATE session_queue SET status = 'dispatched' WHERE queue_id = ?1",
                params![item.queue_id],
            )
            .map_err(|err| map_storage_err("mark queued dispatched", err))?;
        }
        tx.commit().map_err(|err| map_storage_err("commit pop queue tx", err))?;
        Ok(next)
    }

    pub fn insert_hold(&self, hold: &HeldResource) -> Result<(), SessionWorkspaceError> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO session_holds (hold_id, session_id, kind, label, acquired_at_ms, released_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                hold.hold_id,
                hold.session_id,
                hold.kind,
                hold.label,
                to_db_i64(hold.acquired_at_ms),
                hold.released_at_ms.map(to_db_i64),
            ],
        )
        .map_err(|err| map_storage_err("insert hold", err))?;
        Ok(())
    }

    pub fn release_hold(&self, hold_id: &str, now_ms: u64) -> Result<bool, SessionWorkspaceError> {
        let conn = self.lock()?;
        let changed = conn
            .execute(
                "UPDATE session_holds SET released_at_ms = ?1 WHERE hold_id = ?2 AND released_at_ms IS NULL",
                params![to_db_i64(now_ms), hold_id],
            )
            .map_err(|err| map_storage_err("release hold", err))?;
        Ok(changed > 0)
    }

    pub fn release_all_holds(&self, session_id: &str, now_ms: u64) -> Result<usize, SessionWorkspaceError> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE session_holds SET released_at_ms = ?1 WHERE session_id = ?2 AND released_at_ms IS NULL",
            params![to_db_i64(now_ms), session_id],
        )
        .map_err(|err| map_storage_err("release all holds", err))
    }

    pub fn list_active_holds(&self, session_id: &str) -> Result<Vec<HeldResource>, SessionWorkspaceError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT hold_id, session_id, kind, label, acquired_at_ms, released_at_ms
                 FROM session_holds WHERE session_id = ?1 AND released_at_ms IS NULL
                 ORDER BY acquired_at_ms ASC",
            )
            .map_err(|err| map_storage_err("prepare list_active_holds", err))?;
        let rows = stmt
            .query_map(params![session_id], row_to_hold)
            .map_err(|err| map_storage_err("query list_active_holds", err))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|err| map_storage_err("decode hold row", err))
    }

    pub fn set_access_grant(
        &self,
        session_id: &str,
        person_id: &str,
        role: ShareRole,
    ) -> Result<(), SessionWorkspaceError> {
        let conn = self.lock()?;
        if role == ShareRole::None {
            conn.execute(
                "DELETE FROM session_access_grants WHERE session_id = ?1 AND person_id = ?2",
                params![session_id, person_id],
            )
            .map_err(|err| map_storage_err("delete access grant", err))?;
            return Ok(());
        }
        conn.execute(
            "INSERT INTO session_access_grants (session_id, person_id, role)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(session_id, person_id) DO UPDATE SET role = excluded.role",
            params![session_id, person_id, share_role_to_db(role)],
        )
        .map_err(|err| map_storage_err("upsert access grant", err))?;
        Ok(())
    }

    pub fn get_access_grant(
        &self,
        session_id: &str,
        person_id: &str,
    ) -> Result<Option<ShareRole>, SessionWorkspaceError> {
        let conn = self.lock()?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT role FROM session_access_grants WHERE session_id = ?1 AND person_id = ?2",
                params![session_id, person_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|err| map_storage_err("get access grant", err))?;
        Ok(raw.as_deref().map(share_role_from_db))
    }

    pub fn clear_non_owner_grants(&self, session_id: &str, owner_id: &str) -> Result<(), SessionWorkspaceError> {
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM session_access_grants WHERE session_id = ?1 AND person_id != ?2",
            params![session_id, owner_id],
        )
        .map_err(|err| map_storage_err("clear non-owner grants", err))?;
        Ok(())
    }
}

fn exec_upsert_session(conn: &Connection, rec: &SessionRecord) -> Result<(), SessionWorkspaceError> {
    conn.execute(
        UPSERT_SESSION_SQL,
        params![
            rec.id,
            SESSION_THING_KIND,
            rec.thing_id,
            rec.name,
            rec.status.as_str(),
            rec.owner_id,
            rec.placement.workspace_id,
            rec.placement.folder_path,
            rec.placement.machine,
            i64::from(rec.placement.is_private),
            rec.model,
            rec.account_id,
            rec.active_branch_id,
            to_db_i64(rec.active_epoch),
            rec.forked_from_session_id,
            rec.forked_at_seq.map(to_db_i64),
            rec.in_flight_turn_id,
            to_db_i64(rec.created_at_ms),
            to_db_i64(rec.updated_at_ms),
            rec.archived_at_ms.map(to_db_i64),
            rec.removed_at_ms.map(to_db_i64),
            to_db_i64(rec.access_version),
        ],
    )
    .map_err(|err| map_storage_err("upsert session", err))?;
    Ok(())
}

fn insert_history_row(conn: &Connection, entry: &HistoryEntry, seq: i64) -> Result<(), SessionWorkspaceError> {
    conn.execute(
        INSERT_HISTORY_SQL,
        params![
            entry.session_id,
            seq,
            entry.entry_id,
            entry.branch_id,
            entry.turn_id,
            to_db_i64(entry.epoch),
            entry.role,
            entry.content,
            entry.model,
            entry.submit_id,
            to_db_i64(entry.created_at_ms),
        ],
    )
    .map_err(|err| map_storage_err("insert history entry", err))?;
    Ok(())
}

struct ForkPrefixSpec<'a> {
    src_session_id: &'a str,
    src_branch_id: &'a str,
    dst_session_id: &'a str,
    dst_branch_id: &'a str,
    limit_seq: i64,
}

fn seed_entries_in_tx(
    tx: &rusqlite::Transaction<'_>,
    session_id: &str,
    entries: &[HistoryEntry],
) -> Result<u64, SessionWorkspaceError> {
    let base: i64 = tx
        .query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM session_history WHERE session_id = ?1",
            params![session_id],
            |row| row.get(0),
        )
        .map_err(|err| map_storage_err("read max seq", err))?;
    let mut seq = from_db_u64(base);
    for entry in entries {
        seq = seq.saturating_add(1);
        insert_history_row(tx, entry, to_db_i64(seq))?;
    }
    let last_branch = entries.last().map_or("main", |e| e.branch_id.as_str());
    update_branch_head(tx, session_id, last_branch, to_db_i64(seq))?;
    Ok(seq)
}

fn update_branch_head(
    conn: &Connection,
    session_id: &str,
    branch_id: &str,
    head_seq: i64,
) -> Result<(), SessionWorkspaceError> {
    conn.execute(
        "UPDATE session_branches SET head_seq = ?1 WHERE session_id = ?2 AND id = ?3",
        params![head_seq, session_id, branch_id],
    )
    .map_err(|err| map_storage_err("update branch head", err))?;
    Ok(())
}

fn copy_prefix_in_tx(tx: &rusqlite::Transaction<'_>, spec: &ForkPrefixSpec<'_>) -> Result<u64, SessionWorkspaceError> {
    tx.execute(
        "INSERT INTO session_history (
            session_id, seq, entry_id, branch_id, turn_id, epoch, role, content, model, submit_id, created_at_ms
         )
         SELECT ?1, seq, entry_id, ?2, turn_id, epoch, role, content, model, submit_id, created_at_ms
         FROM session_history
         WHERE session_id = ?3 AND branch_id = ?4 AND seq <= ?5
         ORDER BY seq ASC",
        params![
            spec.dst_session_id,
            spec.dst_branch_id,
            spec.src_session_id,
            spec.src_branch_id,
            spec.limit_seq,
        ],
    )
    .map_err(|err| map_storage_err("copy fork prefix", err))?;
    let copied_head: i64 = tx
        .query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM session_history WHERE session_id = ?1 AND branch_id = ?2",
            params![spec.dst_session_id, spec.dst_branch_id],
            |row| row.get(0),
        )
        .map_err(|err| map_storage_err("read fork head seq", err))?;
    update_branch_head(tx, spec.dst_session_id, spec.dst_branch_id, copied_head)?;
    Ok(from_db_u64(copied_head))
}

fn count_branch_history(conn: &Connection, session_id: &str, branch_id: &str) -> Result<u64, SessionWorkspaceError> {
    conn.query_row(
        "SELECT COUNT(*) FROM session_history WHERE session_id = ?1 AND branch_id = ?2",
        params![session_id, branch_id],
        |row| row.get::<_, i64>(0),
    )
    .map(from_db_u64)
    .map_err(|err| map_storage_err("count history", err))
}

fn fetch_history_desc(
    conn: &Connection,
    session_id: &str,
    branch_id: &str,
    before_seq: Option<u64>,
    fetch_limit: usize,
) -> Result<Vec<HistoryEntry>, SessionWorkspaceError> {
    let before = before_seq.map_or(i64::MAX, to_db_i64);
    let mut stmt = conn
        .prepare_cached(
            "SELECT seq, entry_id, session_id, branch_id, turn_id, epoch, role, content, model, submit_id, created_at_ms
             FROM session_history
             WHERE session_id = ?1 AND branch_id = ?2 AND seq < ?3
             ORDER BY seq DESC
             LIMIT ?4",
        )
        .map_err(|err| map_storage_err("prepare paged_history", err))?;
    let rows = stmt
        .query_map(
            params![session_id, branch_id, before, to_db_i64(fetch_limit as u64)],
            row_to_history,
        )
        .map_err(|err| map_storage_err("query paged_history", err))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|err| map_storage_err("decode history", err))
}

fn share_role_to_db(role: ShareRole) -> &'static str {
    match role {
        ShareRole::None => "none",
        ShareRole::Viewer => "viewer",
        ShareRole::Editor => "editor",
        ShareRole::Admin => "admin",
    }
}

fn share_role_from_db(raw: &str) -> ShareRole {
    match raw {
        "viewer" => ShareRole::Viewer,
        "editor" => ShareRole::Editor,
        "admin" => ShareRole::Admin,
        _ => ShareRole::None,
    }
}

fn row_to_defaults(row: &rusqlite::Row<'_>) -> rusqlite::Result<SessionDefaults> {
    Ok(SessionDefaults {
        scope_id: row.get(0)?,
        model: row.get(1)?,
        account_id: row.get(2)?,
        folder_path: row.get(3)?,
        machine: row.get(4)?,
        is_private: row.get::<_, i64>(5)? != 0,
        updated_at_ms: from_db_u64(row.get(6)?),
        updated_by: row.get(7)?,
    })
}

fn row_to_branch(row: &rusqlite::Row<'_>) -> rusqlite::Result<SessionBranch> {
    Ok(SessionBranch {
        id: row.get(0)?,
        name: row.get(1)?,
        parent_branch_id: row.get(2)?,
        fork_seq: from_db_u64(row.get(3)?),
        head_seq: from_db_u64(row.get(4)?),
        created_at_ms: from_db_u64(row.get(5)?),
    })
}

fn row_to_queued(row: &rusqlite::Row<'_>) -> rusqlite::Result<QueuedPrompt> {
    Ok(QueuedPrompt {
        queue_id: row.get(0)?,
        session_id: row.get(1)?,
        submit_id: row.get(2)?,
        author_id: row.get(3)?,
        prompt: row.get(4)?,
        resolved_prompt: row.get(5)?,
        model_override: row.get(6)?,
        enqueued_at_ms: from_db_u64(row.get(7)?),
        status: row.get(8)?,
    })
}

fn row_to_hold(row: &rusqlite::Row<'_>) -> rusqlite::Result<HeldResource> {
    Ok(HeldResource {
        hold_id: row.get(0)?,
        session_id: row.get(1)?,
        kind: row.get(2)?,
        label: row.get(3)?,
        acquired_at_ms: from_db_u64(row.get(4)?),
        released_at_ms: row.get::<_, Option<i64>>(5)?.map(from_db_u64),
    })
}

fn row_to_session(row: &rusqlite::Row<'_>) -> rusqlite::Result<SessionRecord> {
    Ok(SessionRecord {
        id: row.get(0)?,
        kind: row.get(1)?,
        thing_id: row.get(2)?,
        name: row.get(3)?,
        status: SessionStatus::from_db(&row.get::<_, String>(4)?),
        owner_id: row.get(5)?,
        placement: SessionPlacement {
            workspace_id: row.get(6)?,
            folder_path: row.get(7)?,
            machine: row.get(8)?,
            is_private: row.get::<_, i64>(9)? != 0,
        },
        model: row.get(10)?,
        account_id: row.get(11)?,
        active_branch_id: row.get(12)?,
        active_epoch: from_db_u64(row.get(13)?),
        forked_from_session_id: row.get(14)?,
        forked_at_seq: row.get::<_, Option<i64>>(15)?.map(from_db_u64),
        in_flight_turn_id: row.get(16)?,
        created_at_ms: from_db_u64(row.get(17)?),
        updated_at_ms: from_db_u64(row.get(18)?),
        archived_at_ms: row.get::<_, Option<i64>>(19)?.map(from_db_u64),
        removed_at_ms: row.get::<_, Option<i64>>(20)?.map(from_db_u64),
        access_version: from_db_u64(row.get(21)?),
    })
}

fn row_to_history(row: &rusqlite::Row<'_>) -> rusqlite::Result<HistoryEntry> {
    Ok(HistoryEntry {
        seq: from_db_u64(row.get(0)?),
        entry_id: row.get(1)?,
        session_id: row.get(2)?,
        branch_id: row.get(3)?,
        turn_id: row.get(4)?,
        epoch: from_db_u64(row.get(5)?),
        role: row.get(6)?,
        content: row.get(7)?,
        model: row.get(8)?,
        submit_id: row.get(9)?,
        created_at_ms: from_db_u64(row.get(10)?),
    })
}
