//! Text storage source, log checkpointing, and SQLite persistence matching `text-source.ts`.

use super::log::{
    OwnerState, StoredSnapshot, TextLog, TextLogError, TextRow, apply_row_owner, state_of_stored, stored_of,
};
use super::mutations::state_of;
use crate::sqlite::{SqliteOpenOptions, open_connection, open_memory_connection};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Rows kept in the log window after a checkpoint so slightly lagging clients avoid a full snapshot open.
pub const KEPT_AFTER_CHECKPOINT: usize = 16 * 1024;

/// Minimum accumulated row weight after snapshot before triggering a checkpoint.
pub const CHECKPOINT_AT_LEAST: usize = 64 * 1024;

static LINEAGE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Generates a unique monotonic lineage identifier (`l-<ms>-<seq>`).
pub fn fresh_lineage() -> String {
    let seq = LINEAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    format!("l-{ms:013x}-{seq:08x}")
}

/// Storage key for thing `thing` and optional sub-key `key` (`""` -> `thing`, else `"{thing}/{key}"`).
pub fn stored_as(thing: &str, key: &str) -> String {
    if key.is_empty() {
        thing.to_owned()
    } else {
        format!("{thing}/{key}")
    }
}

/// Estimated wire/storage weight of one [`TextRow`], matching `weightOf` in `text-source.ts`.
pub fn weight_of(row: &TextRow) -> usize {
    match row {
        TextRow::Join { mark, .. } => 16 + mark.len(),
        TextRow::Fold { .. } | TextRow::Leave { .. } => 16,
        TextRow::Edit { mutations, .. } => 16 + mutations.iter().map(|m| 24 + m.inserted_utf16_len()).sum::<usize>(),
    }
}

fn trim_log_window(log: &mut TextLog) -> usize {
    let mut kept_weight = 0usize;
    let mut keep = log.rows.len();
    while keep > 0 {
        let w = weight_of(&log.rows[keep - 1]);
        if kept_weight + w > KEPT_AFTER_CHECKPOINT {
            break;
        }
        kept_weight += w;
        keep -= 1;
    }
    if keep > 0 {
        log.rows.drain(0..keep);
        log.first += keep as u64;
    }
    kept_weight
}

/// Appends `row` (which produced `state`) to `log`, checkpointing into `snapshot` on every `FoldRow`
/// or once accumulated row weight reaches `max(CHECKPOINT_AT_LEAST, state.text.utf16_len())`.
/// Returns the weight of the rows kept after the snapshot.
pub fn appended(
    log: &mut TextLog,
    snapshot: &mut StoredSnapshot,
    state: &OwnerState,
    row: TextRow,
    weight: usize,
) -> usize {
    let is_fold = matches!(row, TextRow::Fold { .. });
    let after = weight + weight_of(&row);
    log.rows.push(row);
    log.lineage = state.lineage.clone();
    if is_fold || after >= CHECKPOINT_AT_LEAST.max(state.text.text.utf16_len()) {
        *snapshot = stored_of(state);
        return trim_log_window(log);
    }
    after
}

/// Builds a text's initial [`OwnerState`] before any row.
pub fn fresh_owner_state(text: &str, lineage: String) -> OwnerState {
    OwnerState {
        lineage,
        counter: 0,
        clients: 0,
        text: state_of(text, "0.0"),
        members: super::log::OrderedMembers::new(),
    }
}

/// Rebuilds `(OwnerState, weight)` from a persisted `(TextLog, StoredSnapshot)`, or seeds fresh state if empty.
pub fn rebuild_kept(log: &TextLog, snapshot: &StoredSnapshot, seed: &str) -> Result<(OwnerState, usize), TextLogError> {
    if log.lineage.is_empty() {
        return Ok((fresh_owner_state(seed, fresh_lineage()), 0));
    }
    let mut state = state_of_stored(snapshot)?;
    let mut weight = 0usize;
    for row in &log.rows {
        if row.counter() <= state.counter {
            continue;
        }
        state = apply_row_owner(&state, row)?;
        weight += weight_of(row);
    }
    Ok((state, weight))
}

/// Result returned by a synchronous step callback executed inside [`DocumentTextSource::commit`].
pub struct TextStep<R> {
    pub state: OwnerState,
    pub row: Option<TextRow>,
    pub result: R,
}

/// Errors returned by SQLite text persistence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextStoreError {
    Storage(String),
    Codec(String),
    Log(TextLogError),
    LockPoisoned,
}

impl fmt::Display for TextStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Storage(msg) => write!(f, "text store sqlite error: {msg}"),
            Self::Codec(msg) => write!(f, "text store json error: {msg}"),
            Self::Log(err) => write!(f, "text store log error: {err}"),
            Self::LockPoisoned => f.write_str("text store mutex poisoned"),
        }
    }
}

impl std::error::Error for TextStoreError {}

impl From<TextLogError> for TextStoreError {
    fn from(err: TextLogError) -> Self {
        Self::Log(err)
    }
}

impl From<rusqlite::Error> for TextStoreError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Storage(err.to_string())
    }
}

impl From<serde_json::Error> for TextStoreError {
    fn from(err: serde_json::Error) -> Self {
        Self::Codec(err.to_string())
    }
}

fn storage_err(err: impl fmt::Display) -> TextStoreError {
    TextStoreError::Storage(err.to_string())
}

const TEXT_STORE_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS thing_text_logs (
    store_key TEXT PRIMARY KEY,
    lineage TEXT NOT NULL,
    first_counter INTEGER NOT NULL,
    tip_counter INTEGER NOT NULL,
    version INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS thing_text_log_rows (
    store_key TEXT NOT NULL,
    counter INTEGER NOT NULL,
    row_json TEXT NOT NULL,
    PRIMARY KEY (store_key, counter)
);

CREATE TABLE IF NOT EXISTS thing_text_snapshots (
    store_key TEXT PRIMARY KEY,
    snapshot_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS thing_text_keys (
    thing TEXT NOT NULL,
    text_key TEXT NOT NULL,
    PRIMARY KEY (thing, text_key)
);
";

/// Initializes the Things text persistence tables on an existing SQLite connection (idempotent).
pub fn init_text_store_schema(conn: &Connection) -> Result<(), TextStoreError> {
    conn.execute_batch(TEXT_STORE_SCHEMA_SQL)?;
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LogMeta {
    lineage: String,
    first: u64,
    version: u64,
}

/// SQLite-backed durable store for Things collaborative texts (logs, snapshots, and tracked keys).
#[derive(Clone)]
pub struct SqliteTextStore {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteTextStore {
    pub fn open(path: &Path, options: SqliteOpenOptions) -> Result<Self, TextStoreError> {
        let conn = open_connection(path, &options).map_err(storage_err)?;
        init_text_store_schema(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn open_in_memory() -> Result<Self, TextStoreError> {
        let conn = open_memory_connection(&SqliteOpenOptions::normal()).map_err(storage_err)?;
        init_text_store_schema(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn from_connection(conn: Connection) -> Result<Self, TextStoreError> {
        init_text_store_schema(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn read_log(&self, store_key: &str) -> Result<TextLog, TextStoreError> {
        let conn = self.conn.lock().map_err(|_| TextStoreError::LockPoisoned)?;
        load_log_row(&conn, store_key)
    }

    pub fn read_snapshot(&self, store_key: &str) -> Result<StoredSnapshot, TextStoreError> {
        let conn = self.conn.lock().map_err(|_| TextStoreError::LockPoisoned)?;
        load_snapshot_row(&conn, store_key)
    }

    /// Runs `fn_tx` atomically inside an `IMMEDIATE` SQLite transaction over `(log, snapshot)`.
    pub fn change<R, E: From<TextStoreError>>(
        &self,
        store_key: &str,
        fn_tx: impl FnOnce(&mut TextLog, &mut StoredSnapshot) -> Result<R, E>,
    ) -> Result<R, E> {
        let mut conn = self.conn.lock().map_err(|_| TextStoreError::LockPoisoned)?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(TextStoreError::from)?;
        let next_ver = query_log_meta(&tx, store_key)?.map_or(1, |m| m.version + 1);
        let mut log = load_log_row(&tx, store_key)?;
        let mut snapshot = load_snapshot_row(&tx, store_key)?;
        let result = fn_tx(&mut log, &mut snapshot)?;
        save_log_full(&tx, store_key, &log, next_ver)?;
        save_snapshot_row(&tx, store_key, &snapshot)?;
        tx.commit().map_err(TextStoreError::from)?;
        Ok(result)
    }

    /// Records a non-empty sub-key `key` on `thing` so retiring `thing` retires it too (idempotent).
    pub fn track_key(&self, thing: &str, key: &str) -> Result<(), TextStoreError> {
        if key.is_empty() {
            return Ok(());
        }
        let conn = self.conn.lock().map_err(|_| TextStoreError::LockPoisoned)?;
        conn.execute(
            "INSERT OR IGNORE INTO thing_text_keys (thing, text_key) VALUES (?1, ?2)",
            params![thing, key],
        )?;
        Ok(())
    }

    pub fn tracked_keys(&self, thing: &str) -> Result<Vec<String>, TextStoreError> {
        let conn = self.conn.lock().map_err(|_| TextStoreError::LockPoisoned)?;
        load_tracked_keys(&conn, thing)
    }

    /// Retires `thing`'s own text and every tracked keyed text (`key = None`), or only `key` (`Some(k)`).
    pub fn retire(&self, thing: &str, key: Option<&str>) -> Result<(), TextStoreError> {
        let mut conn = self.conn.lock().map_err(|_| TextStoreError::LockPoisoned)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let targets: Vec<String> = match key {
            Some(k) => vec![stored_as(thing, k)],
            None => std::iter::once(stored_as(thing, ""))
                .chain(load_tracked_keys(&tx, thing)?.into_iter().map(|s| stored_as(thing, &s)))
                .collect(),
        };
        for target in &targets {
            delete_store_key_rows(&tx, target)?;
        }
        match key {
            None => tx.execute("DELETE FROM thing_text_keys WHERE thing = ?1", params![thing])?,
            Some(k) => tx.execute(
                "DELETE FROM thing_text_keys WHERE thing = ?1 AND text_key = ?2",
                params![thing, k],
            )?,
        };
        tx.commit()?;
        Ok(())
    }
}

fn delete_store_key_rows(conn: &Connection, store_key: &str) -> Result<(), TextStoreError> {
    for sql in [
        "DELETE FROM thing_text_logs WHERE store_key = ?1",
        "DELETE FROM thing_text_log_rows WHERE store_key = ?1",
        "DELETE FROM thing_text_snapshots WHERE store_key = ?1",
    ] {
        conn.execute(sql, params![store_key])?;
    }
    Ok(())
}

fn query_log_meta(conn: &Connection, store_key: &str) -> Result<Option<LogMeta>, TextStoreError> {
    let mut stmt =
        conn.prepare_cached("SELECT lineage, first_counter, version FROM thing_text_logs WHERE store_key = ?1")?;
    let meta = stmt
        .query_row(params![store_key], |row| {
            Ok(LogMeta {
                lineage: row.get(0)?,
                first: row.get::<_, i64>(1)? as u64,
                version: row.get::<_, i64>(2)? as u64,
            })
        })
        .optional()?;
    Ok(meta)
}

fn load_log_row(conn: &Connection, store_key: &str) -> Result<TextLog, TextStoreError> {
    let Some(meta) = query_log_meta(conn, store_key)? else {
        return Ok(TextLog::empty());
    };
    let mut stmt =
        conn.prepare_cached("SELECT row_json FROM thing_text_log_rows WHERE store_key = ?1 ORDER BY counter ASC")?;
    let raw_rows = stmt.query_map(params![store_key], |row| row.get::<_, String>(0))?;
    let mut rows = Vec::new();
    for raw in raw_rows {
        let json = raw?;
        rows.push(serde_json::from_str(&json)?);
    }
    Ok(TextLog {
        lineage: meta.lineage,
        first: meta.first,
        rows,
    })
}

fn load_snapshot_row(conn: &Connection, store_key: &str) -> Result<StoredSnapshot, TextStoreError> {
    let mut stmt = conn.prepare_cached("SELECT snapshot_json FROM thing_text_snapshots WHERE store_key = ?1")?;
    let raw: Option<String> = stmt.query_row(params![store_key], |row| row.get(0)).optional()?;
    match raw {
        None => Ok(StoredSnapshot::default()),
        Some(json) => Ok(serde_json::from_str(&json)?),
    }
}

fn upsert_log_header(conn: &Connection, store_key: &str, log: &TextLog, version: u64) -> Result<(), TextStoreError> {
    let mut stmt = conn.prepare_cached(
        "INSERT OR REPLACE INTO thing_text_logs (store_key, lineage, first_counter, tip_counter, version) \
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    stmt.execute(params![
        store_key,
        log.lineage,
        log.first as i64,
        log.tip_counter() as i64,
        version as i64
    ])?;
    Ok(())
}

fn insert_log_row(conn: &Connection, store_key: &str, row: &TextRow) -> Result<(), TextStoreError> {
    let json = serde_json::to_string(row)?;
    let mut stmt = conn.prepare_cached(
        "INSERT OR REPLACE INTO thing_text_log_rows (store_key, counter, row_json) VALUES (?1, ?2, ?3)",
    )?;
    stmt.execute(params![store_key, row.counter() as i64, json])?;
    Ok(())
}

fn prune_log_rows(conn: &Connection, store_key: &str, through_counter: u64) -> Result<(), TextStoreError> {
    let mut stmt = conn.prepare_cached("DELETE FROM thing_text_log_rows WHERE store_key = ?1 AND counter <= ?2")?;
    stmt.execute(params![store_key, through_counter as i64])?;
    Ok(())
}

fn save_log_full(conn: &Connection, store_key: &str, log: &TextLog, version: u64) -> Result<(), TextStoreError> {
    conn.execute(
        "DELETE FROM thing_text_log_rows WHERE store_key = ?1",
        params![store_key],
    )?;
    for row in &log.rows {
        insert_log_row(conn, store_key, row)?;
    }
    upsert_log_header(conn, store_key, log, version)
}

fn save_snapshot_row(conn: &Connection, store_key: &str, snapshot: &StoredSnapshot) -> Result<(), TextStoreError> {
    let json = serde_json::to_string(snapshot)?;
    let mut stmt =
        conn.prepare_cached("INSERT OR REPLACE INTO thing_text_snapshots (store_key, snapshot_json) VALUES (?1, ?2)")?;
    stmt.execute(params![store_key, json])?;
    Ok(())
}

fn load_tracked_keys(conn: &Connection, thing: &str) -> Result<Vec<String>, TextStoreError> {
    let mut stmt = conn.prepare("SELECT text_key FROM thing_text_keys WHERE thing = ?1 ORDER BY text_key")?;
    let rows = stmt.query_map(params![thing], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

struct KeptDoc {
    state: OwnerState,
    log: TextLog,
    weight: usize,
    version: u64,
}

impl KeptDoc {
    fn matches(&self, meta: Option<&LogMeta>) -> bool {
        meta.is_some_and(|m| m.version == self.version && m.lineage == self.log.lineage)
    }
}

/// Cached per-text document source backed by [`SqliteTextStore`], matching `documentSource` in `text-source.ts`.
pub struct DocumentTextSource {
    store: SqliteTextStore,
    store_key: String,
    seed: String,
    kept: Mutex<Option<KeptDoc>>,
}

impl DocumentTextSource {
    pub fn new(store: SqliteTextStore, thing: &str, key: &str, seed: impl Into<String>) -> Self {
        Self {
            store,
            store_key: stored_as(thing, key),
            seed: seed.into(),
            kept: Mutex::new(None),
        }
    }

    pub fn store(&self) -> &SqliteTextStore {
        &self.store
    }

    pub fn store_key(&self) -> &str {
        &self.store_key
    }

    pub fn log(&self) -> Result<TextLog, TextStoreError> {
        let kept_guard = self.kept.lock().map_err(|_| TextStoreError::LockPoisoned)?;
        let conn = self.store.conn.lock().map_err(|_| TextStoreError::LockPoisoned)?;
        let meta = query_log_meta(&conn, &self.store_key)?;
        if let Some(kept) = kept_guard.as_ref()
            && kept.matches(meta.as_ref())
        {
            return Ok(kept.log.clone());
        }
        load_log_row(&conn, &self.store_key)
    }

    /// Gives a text with no persisted state its first state `text`; returns `false` if already stored.
    pub fn start(&self, text: &str) -> Result<bool, TextStoreError> {
        let mut kept_guard = self.kept.lock().map_err(|_| TextStoreError::LockPoisoned)?;
        let mut conn = self.store.conn.lock().map_err(|_| TextStoreError::LockPoisoned)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if query_log_meta(&tx, &self.store_key)?.is_some() {
            return Ok(false);
        }
        let seeded = fresh_owner_state(text, fresh_lineage());
        let log = TextLog {
            lineage: seeded.lineage.clone(),
            first: 0,
            rows: Vec::new(),
        };
        save_snapshot_row(&tx, &self.store_key, &stored_of(&seeded))?;
        upsert_log_header(&tx, &self.store_key, &log, 1)?;
        tx.commit()?;
        *kept_guard = Some(KeptDoc {
            state: seeded,
            log,
            weight: 0,
            version: 1,
        });
        Ok(true)
    }

    fn ensure_kept<'a>(
        &self,
        conn: &Connection,
        kept_guard: &'a mut Option<KeptDoc>,
        meta: Option<&LogMeta>,
    ) -> Result<&'a mut KeptDoc, TextStoreError> {
        if !kept_guard.as_ref().is_some_and(|k| k.matches(meta)) {
            let log = load_log_row(conn, &self.store_key)?;
            let snapshot = load_snapshot_row(conn, &self.store_key)?;
            let (state, weight) = rebuild_kept(&log, &snapshot, &self.seed)?;
            *kept_guard = Some(KeptDoc {
                state,
                log,
                weight,
                version: meta.map_or(0, |m| m.version),
            });
        }
        kept_guard.as_mut().ok_or(TextStoreError::LockPoisoned)
    }

    fn persist_row(
        &self,
        conn: &Connection,
        kept: &mut KeptDoc,
        next_state: OwnerState,
        row: TextRow,
    ) -> Result<(), TextStoreError> {
        if kept.log.lineage.is_empty() {
            save_snapshot_row(conn, &self.store_key, &stored_of(&kept.state))?;
            kept.log.lineage = kept.state.lineage.clone();
            kept.log.first = 0;
        }
        let is_fold = matches!(row, TextRow::Fold { .. });
        let after = kept.weight + weight_of(&row);
        insert_log_row(conn, &self.store_key, &row)?;
        kept.log.rows.push(row);
        kept.log.lineage = next_state.lineage.clone();
        if is_fold || after >= CHECKPOINT_AT_LEAST.max(next_state.text.text.utf16_len()) {
            save_snapshot_row(conn, &self.store_key, &stored_of(&next_state))?;
            let old_first = kept.log.first;
            kept.weight = trim_log_window(&mut kept.log);
            if kept.log.first > old_first {
                prune_log_rows(conn, &self.store_key, kept.log.first)?;
            }
        } else {
            kept.weight = after;
        }
        kept.version += 1;
        upsert_log_header(conn, &self.store_key, &kept.log, kept.version)?;
        kept.state = next_state;
        Ok(())
    }

    fn commit_in_tx<R, E: From<TextStoreError>>(
        &self,
        conn: &mut Connection,
        kept_guard: &mut Option<KeptDoc>,
        step: impl FnOnce(&OwnerState) -> Result<TextStep<R>, E>,
    ) -> Result<R, E> {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(TextStoreError::from)?;
        let meta = query_log_meta(&tx, &self.store_key)?;
        let kept = self.ensure_kept(&tx, kept_guard, meta.as_ref())?;
        let out = step(&kept.state)?;
        if let Some(row) = out.row {
            let committed = self
                .persist_row(&tx, kept, out.state, row)
                .and_then(|()| tx.commit().map_err(TextStoreError::from));
            if let Err(err) = committed {
                *kept_guard = None;
                return Err(err.into());
            }
        } else if meta.is_none() {
            *kept_guard = None;
        }
        Ok(out.result)
    }

    /// Runs `step` atomically against the committed state, persisting any emitted row and checkpointing when due.
    pub fn commit<R, E: From<TextStoreError>>(
        &self,
        step: impl FnOnce(&OwnerState) -> Result<TextStep<R>, E>,
    ) -> Result<R, E> {
        let mut kept_guard = self.kept.lock().map_err(|_| TextStoreError::LockPoisoned)?;
        let mut conn = self.store.conn.lock().map_err(|_| TextStoreError::LockPoisoned)?;
        self.commit_in_tx(&mut conn, &mut kept_guard, step)
    }

    /// Reads the committed state without writing a row.
    pub fn read<R>(&self, look: impl FnOnce(&OwnerState) -> R) -> Result<R, TextStoreError> {
        {
            let kept_guard = self.kept.lock().map_err(|_| TextStoreError::LockPoisoned)?;
            let conn = self.store.conn.lock().map_err(|_| TextStoreError::LockPoisoned)?;
            let meta = query_log_meta(&conn, &self.store_key)?;
            if let Some(kept) = kept_guard.as_ref()
                && kept.matches(meta.as_ref())
            {
                return Ok(look(&kept.state));
            }
        }
        self.commit::<R, TextStoreError>(|cur| {
            Ok(TextStep {
                state: cur.clone(),
                row: None,
                result: look(cur),
            })
        })
    }
}
