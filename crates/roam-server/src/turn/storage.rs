//! Roam `SessionStoragePort` adapter over Roam's SQLite Durable store.
//!
//! Enforces worker lease epoch fencing on every mutating commit and performs ZERO writes
//! to legacy `session_journal` files or tables (`DurableBackingMode::ExternalDurableStore`).

use super::types::OutputRef;
use roam_core::ports::session_storage::{
    BranchScanQuery, CommitReceipt, DurableBackingMode, MAIN_BRANCH, PortResult, SessionMetadata, SessionStoragePort,
    StoragePortError, StorageWriteOp, StoredListItem, StoredScalar, ns,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const ROAM_STORAGE_VERSION: i64 = 4;

fn wall_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn db_err(err: impl std::fmt::Display) -> StoragePortError {
    StoragePortError::Backend(err.to_string())
}

fn is_pending_assistant_entry(entry: &Map<String, Value>) -> bool {
    if entry.get("type").and_then(Value::as_str) != Some("message") {
        return false;
    }
    let Some(msg) = entry.get("message") else {
        return false;
    };
    msg.get("role").and_then(Value::as_str) == Some("assistant")
        && msg.get("stopReason").and_then(Value::as_str) == Some("pending")
}

/// Shared worker lease epoch fence enforcing single-owner appends across worker restarts.
#[derive(Debug)]
pub struct EpochFence {
    current_epoch: AtomicU64,
    stale_rejections: AtomicU64,
}

impl EpochFence {
    pub fn new(initial_epoch: u64) -> Self {
        Self {
            current_epoch: AtomicU64::new(initial_epoch.max(1)),
            stale_rejections: AtomicU64::new(0),
        }
    }

    pub fn current(&self) -> u64 {
        self.current_epoch.load(Ordering::Acquire)
    }

    pub fn advance(&self) -> u64 {
        self.current_epoch.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn check(&self, presented_epoch: u64) -> PortResult<()> {
        let current = self.current();
        if presented_epoch != current {
            self.stale_rejections.fetch_add(1, Ordering::AcqRel);
            return Err(StoragePortError::Closed);
        }
        Ok(())
    }

    pub fn stale_rejections(&self) -> u64 {
        self.stale_rejections.load(Ordering::Acquire)
    }
}

/// SQLite-backed `SessionStoragePort` adapter for Roam workers.
///
/// Uses dedicated `roam_turn_*` tables in Roam's SQLite store, enforces `EpochFence` on every
/// mutation, and never touches legacy `session_journal`.
pub struct RoamSessionStorage {
    session_id: String,
    cwd: String,
    parent_session_id: Option<String>,
    created_at: i64,
    modified_at: AtomicI64,
    epoch: u64,
    fence: Arc<EpochFence>,
    handed_over: AtomicBool,
    db_path: Option<PathBuf>,
    conn: Mutex<Connection>,
    last_ms: AtomicI64,
    id_counter: AtomicU64,
}

impl RoamSessionStorage {
    pub fn open_in_memory(
        session_id: impl Into<String>,
        cwd: impl Into<String>,
        epoch: u64,
        fence: Arc<EpochFence>,
    ) -> PortResult<Self> {
        let conn = Connection::open_in_memory().map_err(db_err)?;
        Self::init_with_conn(conn, None, session_id.into(), cwd.into(), None, epoch, fence)
    }

    pub fn open_file(
        db_path: &Path,
        session_id: impl Into<String>,
        cwd: impl Into<String>,
        epoch: u64,
        fence: Arc<EpochFence>,
    ) -> PortResult<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).map_err(db_err)?;
        }
        let conn = Connection::open(db_path).map_err(db_err)?;
        Self::init_with_conn(
            conn,
            Some(db_path.to_path_buf()),
            session_id.into(),
            cwd.into(),
            None,
            epoch,
            fence,
        )
    }

    fn init_with_conn(
        conn: Connection,
        db_path: Option<PathBuf>,
        session_id: String,
        cwd: String,
        parent_session_id: Option<String>,
        epoch: u64,
        fence: Arc<EpochFence>,
    ) -> PortResult<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;
             CREATE TABLE IF NOT EXISTS roam_turn_sessions (
                 session_id TEXT PRIMARY KEY,
                 cwd TEXT NOT NULL,
                 parent_session_id TEXT,
                 created_at INTEGER NOT NULL,
                 modified_at INTEGER NOT NULL,
                 next_seq INTEGER NOT NULL DEFAULT 1
             );
             CREATE TABLE IF NOT EXISTS roam_turn_entries (
                 session_id TEXT NOT NULL,
                 seq INTEGER NOT NULL,
                 entry_id TEXT NOT NULL,
                 parent_id TEXT,
                 entry_type TEXT NOT NULL,
                 custom_type TEXT,
                 timestamp INTEGER NOT NULL,
                 payload TEXT NOT NULL,
                 PRIMARY KEY (session_id, entry_id)
             );
             CREATE INDEX IF NOT EXISTS idx_roam_turn_entries_seq
                 ON roam_turn_entries (session_id, seq);
             CREATE TABLE IF NOT EXISTS roam_turn_usage (
                 session_id TEXT NOT NULL,
                 seq INTEGER NOT NULL,
                 usage_id TEXT NOT NULL,
                 payload TEXT NOT NULL,
                 PRIMARY KEY (session_id, usage_id)
             );
             CREATE INDEX IF NOT EXISTS idx_roam_turn_usage_seq
                 ON roam_turn_usage (session_id, seq);
             CREATE TABLE IF NOT EXISTS roam_turn_values (
                 session_id TEXT NOT NULL,
                 namespace TEXT NOT NULL,
                 key_name TEXT NOT NULL,
                 seq INTEGER NOT NULL,
                 value_json TEXT NOT NULL,
                 PRIMARY KEY (session_id, namespace, key_name)
             );
             CREATE TABLE IF NOT EXISTS roam_turn_lists (
                 session_id TEXT NOT NULL,
                 namespace TEXT NOT NULL,
                 key_name TEXT NOT NULL,
                 seq INTEGER NOT NULL,
                 value_json TEXT NOT NULL,
                 PRIMARY KEY (session_id, namespace, key_name, seq)
             );
             CREATE TABLE IF NOT EXISTS roam_turn_blobs (
                 digest TEXT PRIMARY KEY,
                 content_type TEXT NOT NULL,
                 byte_len INTEGER NOT NULL,
                 payload BLOB NOT NULL
             );",
        )
        .map_err(db_err)?;

        let now = wall_now_ms();
        let existing: Option<(i64, i64, String, Option<String>)> = conn
            .query_row(
                "SELECT created_at, modified_at, cwd, parent_session_id
                 FROM roam_turn_sessions WHERE session_id = ?1",
                params![session_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
            .map_err(db_err)?;

        let (created_at, modified_at, eff_cwd, eff_parent) = match existing {
            Some((c, m, existing_cwd, existing_parent)) => (c, m, existing_cwd, existing_parent),
            None => {
                conn.execute(
                    "INSERT INTO roam_turn_sessions (session_id, cwd, parent_session_id, created_at, modified_at, next_seq)
                     VALUES (?1, ?2, ?3, ?4, ?4, 1)",
                    params![session_id, cwd, parent_session_id, now],
                )
                .map_err(db_err)?;
                // Seed main branch tip as null so `branch_tip("main")` returns `Some(None)`.
                conn.execute(
                    "INSERT OR IGNORE INTO roam_turn_values (session_id, namespace, key_name, seq, value_json)
                     VALUES (?1, ?2, ?3, 0, 'null')",
                    params![session_id, ns::BRANCH_TIP, MAIN_BRANCH],
                )
                .map_err(db_err)?;
                (now, now, cwd, parent_session_id)
            }
        };

        Ok(Self {
            session_id,
            cwd: eff_cwd,
            parent_session_id: eff_parent,
            created_at,
            modified_at: AtomicI64::new(modified_at),
            epoch,
            fence,
            handed_over: AtomicBool::new(false),
            db_path,
            conn: Mutex::new(conn),
            last_ms: AtomicI64::new(now),
            id_counter: AtomicU64::new(1),
        })
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn fence(&self) -> &Arc<EpochFence> {
        &self.fence
    }

    pub fn db_path(&self) -> Option<&Path> {
        self.db_path.as_deref()
    }

    fn check_writable(&self) -> PortResult<()> {
        if self.handed_over.load(Ordering::Acquire) {
            return Err(StoragePortError::Closed);
        }
        self.fence.check(self.epoch)
    }

    /// Spills a large payload into content-addressed SQLite blob storage and returns its `OutputRef`.
    pub fn spill_large_output(&self, bytes: &[u8], content_type: &str) -> PortResult<OutputRef> {
        self.check_writable()?;
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        let digest = format!("sha256:{:x}", hasher.finalize());
        let byte_len = bytes.len();
        let preview_raw = String::from_utf8_lossy(&bytes[..byte_len.min(160)]).into_owned();
        let preview = if byte_len > 160 {
            format!("{preview_raw}...")
        } else {
            preview_raw
        };
        let conn = self
            .conn
            .lock()
            .map_err(|_| StoragePortError::Backend("storage lock poisoned".into()))?;
        conn.execute(
            "INSERT OR IGNORE INTO roam_turn_blobs (digest, content_type, byte_len, payload)
             VALUES (?1, ?2, ?3, ?4)",
            params![digest, content_type, i64::try_from(byte_len).unwrap_or(i64::MAX), bytes],
        )
        .map_err(db_err)?;
        Ok(OutputRef {
            digest,
            byte_len,
            content_type: content_type.to_owned(),
            preview,
        })
    }

    pub fn read_output_ref(&self, digest: &str) -> PortResult<Option<Vec<u8>>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| StoragePortError::Backend("storage lock poisoned".into()))?;
        conn.query_row(
            "SELECT payload FROM roam_turn_blobs WHERE digest = ?1",
            params![digest],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .optional()
        .map_err(db_err)
    }

    fn compute_stats_locked(conn: &Connection, session_id: &str) -> PortResult<Value> {
        let message_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM roam_turn_entries WHERE session_id = ?1 AND entry_type = 'message'",
                params![session_id],
                |row| row.get(0),
            )
            .map_err(db_err)?;
        let mut stmt = conn
            .prepare("SELECT payload FROM roam_turn_usage WHERE session_id = ?1 ORDER BY seq ASC")
            .map_err(db_err)?;
        let mut input_tokens: u64 = 0;
        let mut output_tokens: u64 = 0;
        let rows = stmt
            .query_map(params![session_id], |row| row.get::<_, String>(0))
            .map_err(db_err)?;
        for row in rows {
            let raw = row.map_err(db_err)?;
            if let Ok(val) = serde_json::from_str::<Value>(&raw)
                && let Some(u) = val.get("usage")
            {
                input_tokens = input_tokens.saturating_add(
                    u.get("inputTokens")
                        .or_else(|| u.get("input"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                );
                output_tokens = output_tokens.saturating_add(
                    u.get("outputTokens")
                        .or_else(|| u.get("output"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                );
            }
        }
        Ok(json!({
            "messageCount": message_count,
            "usage": {
                "inputTokens": input_tokens,
                "outputTokens": output_tokens,
                "totalTokens": input_tokens.saturating_add(output_tokens),
            }
        }))
    }

    fn commit_locked(&self, conn: &mut Connection, writes: &[StorageWriteOp]) -> PortResult<CommitReceipt> {
        let now = self.now_ms();
        if writes.is_empty() {
            let stats = Self::compute_stats_locked(conn, &self.session_id)?;
            return Ok(CommitReceipt {
                first_seq: 0,
                seqs: Vec::new(),
                timestamp: now,
                stats,
            });
        }

        for op in writes {
            if let StorageWriteOp::InsertEntry(entry) = op
                && is_pending_assistant_entry(entry)
            {
                return Err(StoragePortError::PendingAssistantMessage);
            }
        }

        let tx = conn.transaction().map_err(db_err)?;
        let mut next_seq: i64 = tx
            .query_row(
                "SELECT next_seq FROM roam_turn_sessions WHERE session_id = ?1",
                params![self.session_id],
                |row| row.get(0),
            )
            .map_err(db_err)?;

        let first_seq = next_seq;
        let mut seqs = Vec::with_capacity(writes.len());

        for op in writes {
            let seq = next_seq;
            next_seq += 1;
            seqs.push(seq);
            match op {
                StorageWriteOp::InsertEntry(fields) => {
                    let Some(id) = fields.get("id").and_then(Value::as_str) else {
                        return Err(StoragePortError::InvalidWrite("entry missing string `id`".into()));
                    };
                    let parent_id = fields.get("parentId").and_then(Value::as_str).map(str::to_owned);
                    if let Some(ref pid) = parent_id {
                        let parent_exists: bool = tx
                            .query_row(
                                "SELECT 1 FROM roam_turn_entries WHERE session_id = ?1 AND entry_id = ?2",
                                params![self.session_id, pid],
                                |_| Ok(true),
                            )
                            .optional()
                            .map_err(db_err)?
                            .unwrap_or(false);
                        if !parent_exists {
                            return Err(StoragePortError::InvalidWrite(format!("missing parentId `{pid}`")));
                        }
                    }
                    let entry_type = fields
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("custom")
                        .to_owned();
                    let custom_type = fields.get("customType").and_then(Value::as_str).map(str::to_owned);
                    let mut stored = fields.clone();
                    stored.insert("seq".into(), Value::from(seq));
                    stored.insert("timestamp".into(), Value::from(now));
                    let payload = serde_json::to_string(&Value::Object(stored)).map_err(db_err)?;
                    let inserted = tx
                        .execute(
                            "INSERT OR IGNORE INTO roam_turn_entries
                             (session_id, seq, entry_id, parent_id, entry_type, custom_type, timestamp, payload)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                            params![
                                self.session_id,
                                seq,
                                id,
                                parent_id,
                                entry_type,
                                custom_type,
                                now,
                                payload
                            ],
                        )
                        .map_err(db_err)?;
                    if inserted == 0 {
                        return Err(StoragePortError::InvalidWrite(format!("duplicate entry id `{id}`")));
                    }
                }
                StorageWriteOp::InsertUsage(row) => {
                    let Some(id) = row.get("id").and_then(Value::as_str) else {
                        return Err(StoragePortError::InvalidWrite("usage row missing string `id`".into()));
                    };
                    let mut stored = row.clone();
                    stored.insert("seq".into(), Value::from(seq));
                    let payload = serde_json::to_string(&Value::Object(stored)).map_err(db_err)?;
                    let inserted = tx
                        .execute(
                            "INSERT OR IGNORE INTO roam_turn_usage (session_id, seq, usage_id, payload)
                             VALUES (?1, ?2, ?3, ?4)",
                            params![self.session_id, seq, id, payload],
                        )
                        .map_err(db_err)?;
                    if inserted == 0 {
                        return Err(StoragePortError::InvalidWrite(format!("duplicate usage id `{id}`")));
                    }
                }
                StorageWriteOp::SetValue { namespace, key, value } => {
                    let value_json = serde_json::to_string(value).map_err(db_err)?;
                    tx.execute(
                        "INSERT INTO roam_turn_values (session_id, namespace, key_name, seq, value_json)
                         VALUES (?1, ?2, ?3, ?4, ?5)
                         ON CONFLICT(session_id, namespace, key_name)
                         DO UPDATE SET seq = excluded.seq, value_json = excluded.value_json",
                        params![self.session_id, namespace, key, seq, value_json],
                    )
                    .map_err(db_err)?;
                }
                StorageWriteOp::DeleteValue { namespace, key } => {
                    tx.execute(
                        "DELETE FROM roam_turn_values WHERE session_id = ?1 AND namespace = ?2 AND key_name = ?3",
                        params![self.session_id, namespace, key],
                    )
                    .map_err(db_err)?;
                }
                StorageWriteOp::AppendList { namespace, key, value } => {
                    let value_json = serde_json::to_string(value).map_err(db_err)?;
                    tx.execute(
                        "INSERT INTO roam_turn_lists (session_id, namespace, key_name, seq, value_json)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![self.session_id, namespace, key, seq, value_json],
                    )
                    .map_err(db_err)?;
                }
                StorageWriteOp::DeleteList { namespace, key } => {
                    tx.execute(
                        "DELETE FROM roam_turn_lists WHERE session_id = ?1 AND namespace = ?2 AND key_name = ?3",
                        params![self.session_id, namespace, key],
                    )
                    .map_err(db_err)?;
                }
            }
        }

        tx.execute(
            "UPDATE roam_turn_sessions SET next_seq = ?1, modified_at = ?2 WHERE session_id = ?3",
            params![next_seq, now, self.session_id],
        )
        .map_err(db_err)?;
        let stats = Self::compute_stats_locked(&tx, &self.session_id)?;
        tx.commit().map_err(db_err)?;
        self.modified_at.store(now, Ordering::Release);

        Ok(CommitReceipt {
            first_seq,
            seqs,
            timestamp: now,
            stats,
        })
    }
}

impl SessionStoragePort for RoamSessionStorage {
    fn metadata(&self) -> SessionMetadata {
        SessionMetadata {
            id: self.session_id.clone(),
            created_at: self.created_at,
            storage_version: ROAM_STORAGE_VERSION,
            cwd: self.cwd.clone(),
            modified_at: self.modified_at.load(Ordering::Acquire),
            parent_session_id: self.parent_session_id.clone(),
            backing_path: None,
        }
    }

    fn durable_backing_mode(&self) -> DurableBackingMode {
        DurableBackingMode::ExternalDurableStore
    }

    fn now_ms(&self) -> i64 {
        let now = wall_now_ms();
        let prev = self.last_ms.fetch_max(now, Ordering::AcqRel);
        now.max(prev)
    }

    fn next_id(&self) -> String {
        self.uuidv7(self.now_ms())
    }

    fn uuidv7(&self, at_ms: i64) -> String {
        let ts = u64::try_from(at_ms.max(0)).unwrap_or(0);
        let seq = self.id_counter.fetch_add(1, Ordering::AcqRel);
        let hi = (ts << 16) | 0x7000 | (seq & 0x0fff);
        let lo = 0x8000_0000_0000_0000u64 | ((seq >> 12) & 0x3fff_ffff_ffff_ffff);
        format!(
            "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
            (hi >> 32) as u32,
            ((hi >> 16) & 0xffff) as u16,
            (hi & 0xffff) as u16,
            ((lo >> 48) & 0xffff) as u16,
            lo & 0xffff_ffff_ffff
        )
    }

    fn commit(&self, writes: &[StorageWriteOp]) -> PortResult<CommitReceipt> {
        self.check_writable()?;
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| StoragePortError::Backend("storage lock poisoned".into()))?;
        self.commit_locked(&mut conn, writes)
    }

    fn append_branch_entry(
        &self,
        branch: &str,
        fields: Map<String, Value>,
        extra_writes: &[StorageWriteOp],
    ) -> PortResult<(String, CommitReceipt)> {
        self.check_writable()?;
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| StoragePortError::Backend("storage lock poisoned".into()))?;
        let tip_raw: Option<String> = conn
            .query_row(
                "SELECT value_json FROM roam_turn_values
                 WHERE session_id = ?1 AND namespace = ?2 AND key_name = ?3",
                params![self.session_id, ns::BRANCH_TIP, branch],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_err)?;
        let Some(tip_json) = tip_raw else {
            return Err(StoragePortError::UnknownBranch(branch.to_owned()));
        };
        let parent: Option<String> = serde_json::from_str::<Value>(&tip_json)
            .map_err(db_err)?
            .as_str()
            .map(str::to_owned);
        let id = self.next_id();
        let mut ops = Vec::with_capacity(extra_writes.len() + 2);
        ops.push(StorageWriteOp::entry(&id, parent.as_deref(), fields));
        ops.push(StorageWriteOp::set_value(
            ns::BRANCH_TIP,
            branch,
            Value::String(id.clone()),
        ));
        ops.extend_from_slice(extra_writes);
        let receipt = self.commit_locked(&mut conn, &ops)?;
        Ok((id, receipt))
    }

    fn entry(&self, id: &str) -> PortResult<Option<Value>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| StoragePortError::Backend("storage lock poisoned".into()))?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT payload FROM roam_turn_entries WHERE session_id = ?1 AND entry_id = ?2",
                params![self.session_id, id],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_err)?;
        raw.map(|s| serde_json::from_str(&s).map_err(db_err)).transpose()
    }

    fn entries(&self) -> PortResult<Vec<Value>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| StoragePortError::Backend("storage lock poisoned".into()))?;
        let mut stmt = conn
            .prepare("SELECT payload FROM roam_turn_entries WHERE session_id = ?1 ORDER BY seq ASC")
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![self.session_id], |row| row.get::<_, String>(0))
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            let raw = row.map_err(db_err)?;
            out.push(serde_json::from_str(&raw).map_err(db_err)?);
        }
        Ok(out)
    }

    fn entry_count(&self) -> PortResult<usize> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| StoragePortError::Backend("storage lock poisoned".into()))?;
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM roam_turn_entries WHERE session_id = ?1",
                params![self.session_id],
                |row| row.get(0),
            )
            .map_err(db_err)?;
        Ok(usize::try_from(count.max(0)).unwrap_or(0))
    }

    fn branch_tip(&self, branch: &str) -> PortResult<Option<Option<String>>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| StoragePortError::Backend("storage lock poisoned".into()))?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT value_json FROM roam_turn_values
                 WHERE session_id = ?1 AND namespace = ?2 AND key_name = ?3",
                params![self.session_id, ns::BRANCH_TIP, branch],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_err)?;
        let Some(json_str) = raw else {
            return Ok(None);
        };
        let val: Value = serde_json::from_str(&json_str).map_err(db_err)?;
        Ok(Some(val.as_str().map(str::to_owned)))
    }

    fn branch_entries(&self, branch: &str) -> PortResult<Vec<Value>> {
        let Some(tip) = self.branch_tip(branch)? else {
            return Err(StoragePortError::UnknownBranch(branch.to_owned()));
        };
        self.branch_path(tip.as_deref())
    }

    fn branch_path(&self, tip: Option<&str>) -> PortResult<Vec<Value>> {
        let Some(tip_id) = tip else {
            return Ok(Vec::new());
        };
        let all = self.entries()?;
        let by_id: HashMap<String, Value> = all
            .into_iter()
            .filter_map(|v| {
                let id = v.get("id").and_then(Value::as_str)?.to_owned();
                Some((id, v))
            })
            .collect();
        let mut path = Vec::new();
        let mut seen = HashSet::new();
        let mut cur = Some(tip_id.to_owned());
        while let Some(id) = cur {
            if !seen.insert(id.clone()) {
                return Err(StoragePortError::Corrupt(format!("cycle detected at entry `{id}`")));
            }
            let Some(entry) = by_id.get(&id) else {
                return Err(StoragePortError::NotFound(format!("entry `{id}` not found")));
            };
            let next = entry.get("parentId").and_then(Value::as_str).map(str::to_owned);
            path.push(entry.clone());
            cur = next;
        }
        path.reverse();
        Ok(path)
    }

    fn scan_branch(&self, query: &BranchScanQuery) -> PortResult<Vec<Value>> {
        let mut path = self.branch_path(Some(&query.start))?;
        path.reverse();
        let mut matched = Vec::new();
        for entry in path {
            let id = entry.get("id").and_then(Value::as_str).unwrap_or("");
            let etype = entry.get("type").and_then(Value::as_str).unwrap_or("");
            let ctype = entry.get("customType").and_then(Value::as_str);
            let seq = entry.get("seq").and_then(Value::as_i64).unwrap_or(0);
            if query.cursor.is_some_and(|c| seq >= c) {
                continue;
            }
            let type_ok = query.entry_type.as_deref().is_none_or(|t| t == etype);
            let custom_ok = query.custom_type.as_deref().is_none_or(|c| Some(c) == ctype);
            if type_ok && custom_ok {
                matched.push(entry.clone());
                if query.limit.is_some_and(|l| matched.len() >= l) {
                    break;
                }
            }
            if query.stop_at_id.as_deref() == Some(id) || query.stop_at_type.as_deref() == Some(etype) {
                break;
            }
        }
        if query.oldest_first {
            matched.reverse();
        }
        Ok(matched)
    }

    fn value(&self, namespace: &str, key: &str) -> PortResult<Option<Value>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| StoragePortError::Backend("storage lock poisoned".into()))?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT value_json FROM roam_turn_values
                 WHERE session_id = ?1 AND namespace = ?2 AND key_name = ?3",
                params![self.session_id, namespace, key],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_err)?;
        raw.map(|s| serde_json::from_str(&s).map_err(db_err)).transpose()
    }

    fn scan_values(&self, namespace: &str, prefix: &str) -> PortResult<Vec<StoredScalar>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| StoragePortError::Backend("storage lock poisoned".into()))?;
        let mut stmt = conn
            .prepare(
                "SELECT key_name, seq, value_json FROM roam_turn_values
                 WHERE session_id = ?1 AND namespace = ?2
                 ORDER BY key_name ASC",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![self.session_id, namespace], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            let (key, seq, raw) = row.map_err(db_err)?;
            if key.starts_with(prefix) {
                out.push(StoredScalar {
                    namespace: namespace.to_owned(),
                    key,
                    value: serde_json::from_str(&raw).map_err(db_err)?,
                    seq,
                });
            }
        }
        Ok(out)
    }

    fn read_list(&self, namespace: &str, key: &str, limit: Option<usize>) -> PortResult<Vec<StoredListItem>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| StoragePortError::Backend("storage lock poisoned".into()))?;
        let mut stmt = conn
            .prepare(
                "SELECT seq, value_json FROM roam_turn_lists
                 WHERE session_id = ?1 AND namespace = ?2 AND key_name = ?3
                 ORDER BY seq ASC",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![self.session_id, namespace, key], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            let (seq, raw) = row.map_err(db_err)?;
            out.push(StoredListItem {
                seq,
                value: serde_json::from_str(&raw).map_err(db_err)?,
            });
            if limit.is_some_and(|l| out.len() >= l) {
                break;
            }
        }
        Ok(out)
    }

    fn usage_rows(&self) -> PortResult<Vec<Value>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| StoragePortError::Backend("storage lock poisoned".into()))?;
        let mut stmt = conn
            .prepare("SELECT payload FROM roam_turn_usage WHERE session_id = ?1 ORDER BY seq ASC")
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![self.session_id], |row| row.get::<_, String>(0))
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            let raw = row.map_err(db_err)?;
            out.push(serde_json::from_str(&raw).map_err(db_err)?);
        }
        Ok(out)
    }

    fn stats(&self) -> PortResult<Value> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| StoragePortError::Backend("storage lock poisoned".into()))?;
        Self::compute_stats_locked(&conn, &self.session_id)
    }

    fn hand_over(&self) {
        self.handed_over.store(true, Ordering::Release);
    }

    fn is_handed_over(&self) -> bool {
        self.handed_over.load(Ordering::Acquire) || self.fence.current() != self.epoch
    }
}
