//! SQLite WAL Durable store implementing both `durable::Storage` and `roam_core::ports::storage::DurableStoragePort`.

pub mod commit;
pub mod pending;
pub mod port;
pub mod queries;
pub mod rows;
pub mod schema;

pub use schema::{CURRENT_SCHEMA_VERSION, DurableStoreError, SqliteSchema};

use crate::durable_store::commit::{abort_mid_commit_for_recovery_test, execute_commit_batches, read_durable_metadata};
use crate::sqlite::{
    SqliteError, SqliteOpenOptions, checkpoint_truncate, integrity_check, open_connection, open_memory_connection,
    snapshot_connection,
};
use durable::{
    BatchCommitResult, ConversationId, ConversationQuery, ConversationRecord, Cursor, DocumentAddress, DocumentId,
    DocumentPoint, DocumentQuery, DocumentRecord, EntryId, EntryQuery, EntryRecord, MAX_SAFE_ID, Page, Seq, Storage,
    StorageError, StorageWrite, StoredDocument, StoredEntry, SubmissionId, SubmissionQuery, SubmissionRecord, TaskId,
    TaskQuery, TaskRecord,
};
use rusqlite::Connection;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

struct StoreInner {
    conn: Option<Connection>,
    schema: SqliteSchema,
    schema_version: u32,
    next_id: u64,
    is_memory: bool,
    read_only: bool,
    closed: bool,
}

impl StoreInner {
    fn conn(&self) -> Result<&Connection, StorageError> {
        if self.closed {
            return Err(StorageError::Failed("SqliteStorage is closed".to_owned()));
        }
        self.conn
            .as_ref()
            .ok_or_else(|| StorageError::Failed("SqliteStorage is closed".to_owned()))
    }

    fn close_conn(&mut self) -> Result<(), StorageError> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        if let Some(conn) = self.conn.take() {
            if !self.is_memory && !self.read_only {
                let _ = checkpoint_truncate(&conn);
            }
            conn.close()
                .map_err(|(_, err)| StorageError::Failed(format!("sqlite close failed: {err}")))?;
        }
        Ok(())
    }
}

impl Drop for StoreInner {
    fn drop(&mut self) {
        if !self.closed
            && let Some(conn) = self.conn.take()
            && !self.is_memory
            && !self.read_only
        {
            let _ = checkpoint_truncate(&conn);
        }
    }
}

/// Thread-safe, cloneable SQLite WAL implementation of Durable storage.
#[derive(Clone)]
pub struct SqliteDurableStore {
    inner: Arc<Mutex<StoreInner>>,
}

impl SqliteDurableStore {
    /// Open or create a file-backed SQLite WAL Durable store.
    pub fn open(path: &Path, options: SqliteOpenOptions) -> Result<Self, DurableStoreError> {
        let schema = SqliteSchema::new(options.prefix.as_deref())?;
        let conn = open_connection(path, &options)?;
        Self::from_connection(conn, schema, false, options.read_only)
    }

    /// Open an in-memory SQLite Durable store (schema v3).
    pub fn open_in_memory(options: SqliteOpenOptions) -> Result<Self, DurableStoreError> {
        let schema = SqliteSchema::new(options.prefix.as_deref())?;
        let conn = open_memory_connection(&options)?;
        Self::from_connection(conn, schema, true, false)
    }

    fn from_connection(
        conn: Connection,
        schema: SqliteSchema,
        is_memory: bool,
        read_only: bool,
    ) -> Result<Self, DurableStoreError> {
        let schema_version = schema::ensure_schema(&conn, &schema, read_only)?;
        let (next_id, _) = read_durable_metadata(&conn, &schema)?;
        Ok(Self {
            inner: Arc::new(Mutex::new(StoreInner {
                conn: Some(conn),
                schema,
                schema_version,
                next_id,
                is_memory,
                read_only,
                closed: false,
            })),
        })
    }

    fn lock_inner(&self) -> Result<MutexGuard<'_, StoreInner>, StorageError> {
        self.inner
            .lock()
            .map_err(|_| StorageError::Failed("SqliteStorage lock poisoned".to_owned()))
    }

    /// Active schema version verified at open (always `3` for this build).
    pub fn schema_version_number(&self) -> Result<u32, StorageError> {
        let guard = self.lock_inner()?;
        let _ = guard.conn()?;
        Ok(guard.schema_version)
    }

    /// Write a consistent point-in-time SQLite backup snapshot to `dest_path`.
    pub fn snapshot_to(&self, dest_path: &Path) -> Result<(), DurableStoreError> {
        let guard = self.lock_inner()?;
        let conn = guard.conn()?;
        snapshot_connection(conn, dest_path)?;
        Ok(())
    }

    /// Execute `PRAGMA integrity_check` on the underlying connection.
    pub fn integrity_check(&self) -> Result<Vec<String>, DurableStoreError> {
        let guard = self.lock_inner()?;
        let conn = guard.conn()?;
        Ok(integrity_check(conn)?)
    }

    /// Run `PRAGMA wal_checkpoint(TRUNCATE)` explicitly.
    pub fn checkpoint_truncate(&self) -> Result<(), SqliteError> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| SqliteError::Sql("SqliteStorage lock poisoned".to_owned()))?;
        let conn = guard
            .conn
            .as_ref()
            .ok_or_else(|| SqliteError::Sql("SqliteStorage is closed".to_owned()))?;
        checkpoint_truncate(conn)
    }

    /// Shared-reference multi-batch commit: releases the lock after SQLite `COMMIT` and before
    /// invoking `on_receipt` so receipt handlers can safely read back committed rows.
    pub fn commit_batches_shared(
        &self,
        batches: &[Vec<StorageWrite>],
        on_receipt: &mut dyn FnMut(usize, Seq),
    ) -> Result<BatchCommitResult, StorageError> {
        let outcome = {
            let mut guard = self.lock_inner()?;
            let conn = guard.conn()?;
            let outcome = execute_commit_batches(conn, &guard.schema, guard.next_id, batches)?;
            guard.next_id = guard.next_id.max(outcome.next_id);
            outcome
        };
        let stored = outcome.seqs.len();
        for (index, seq) in outcome.seqs.into_iter().enumerate() {
            on_receipt(index, seq);
        }
        Ok(match outcome.refused {
            None => BatchCommitResult::Stored { stored },
            Some(error) => BatchCommitResult::Refused { stored, error },
        })
    }

    /// Abort the current process inside an uncommitted `BEGIN IMMEDIATE` transaction (crash-recovery CLI).
    pub fn abort_mid_commit(&self, writes: &[StorageWrite]) -> Result<(), StorageError> {
        let guard = self.lock_inner()?;
        let conn = guard.conn()?;
        abort_mid_commit_for_recovery_test(conn, &guard.schema, writes)
    }
}

impl Storage for SqliteDurableStore {
    fn commit(&mut self, writes: Vec<StorageWrite>) -> durable::Result<Seq> {
        let outcome = {
            let mut guard = self.lock_inner()?;
            let conn = guard.conn()?;
            let batches = [writes];
            let outcome = execute_commit_batches(conn, &guard.schema, guard.next_id, &batches)?;
            guard.next_id = guard.next_id.max(outcome.next_id);
            outcome
        };
        if let Some(err) = outcome.refused {
            return Err(err);
        }
        outcome
            .seqs
            .into_iter()
            .next()
            .ok_or_else(|| StorageError::Failed("commit produced no sequence".to_owned()))
    }

    fn commit_batches(
        &mut self,
        batches: Vec<Vec<StorageWrite>>,
        on_receipt: &mut dyn FnMut(usize, Seq),
    ) -> durable::Result<BatchCommitResult> {
        self.commit_batches_shared(&batches, on_receipt)
    }

    fn mint_id(&mut self) -> durable::Result<u64> {
        let mut guard = self.lock_inner()?;
        let _ = guard.conn()?;
        if guard.next_id > MAX_SAFE_ID {
            return Err(StorageError::Failed("ID space is exhausted".to_owned()));
        }
        let id = guard.next_id;
        guard.next_id += 1;
        Ok(id)
    }

    fn conversation(&self, id: ConversationId) -> durable::Result<Option<ConversationRecord>> {
        let guard = self.lock_inner()?;
        queries::read_conversation(guard.conn()?, &guard.schema, id)
    }

    fn scan_conversations(
        &self,
        query: &ConversationQuery,
        limit: usize,
        cursor: Option<&Cursor>,
    ) -> durable::Result<Page<ConversationRecord>> {
        let guard = self.lock_inner()?;
        queries::scan_conversations(guard.conn()?, &guard.schema, query, limit, cursor)
    }

    fn entry(&self, id: EntryId) -> durable::Result<Option<StoredEntry>> {
        let guard = self.lock_inner()?;
        queries::read_entry(guard.conn()?, &guard.schema, id)
    }

    fn visible_entry(&self, conversation_id: ConversationId, id: EntryId) -> durable::Result<Option<StoredEntry>> {
        let guard = self.lock_inner()?;
        queries::read_visible_entry(guard.conn()?, &guard.schema, conversation_id, id)
    }

    fn find_latest_head_marker(
        &self,
        conversation_id: ConversationId,
        at_or_before: Option<EntryId>,
    ) -> durable::Result<Option<EntryRecord>> {
        let guard = self.lock_inner()?;
        queries::find_latest_head_marker(guard.conn()?, &guard.schema, conversation_id, at_or_before)
    }

    fn scan_entries(
        &self,
        query: &EntryQuery,
        limit: usize,
        cursor: Option<&Cursor>,
    ) -> durable::Result<Page<EntryRecord>> {
        let guard = self.lock_inner()?;
        queries::scan_entries(guard.conn()?, &guard.schema, query, limit, cursor)
    }

    fn task(&self, id: TaskId) -> durable::Result<Option<TaskRecord>> {
        let guard = self.lock_inner()?;
        queries::read_task(guard.conn()?, &guard.schema, id)
    }

    fn scan_tasks(
        &self,
        query: &TaskQuery,
        limit: usize,
        cursor: Option<&Cursor>,
    ) -> durable::Result<Page<TaskRecord>> {
        let guard = self.lock_inner()?;
        queries::scan_tasks(guard.conn()?, &guard.schema, query, limit, cursor)
    }

    fn submission(&self, id: SubmissionId) -> durable::Result<Option<SubmissionRecord>> {
        let guard = self.lock_inner()?;
        queries::read_submission(guard.conn()?, &guard.schema, id)
    }

    fn scan_submissions(
        &self,
        query: &SubmissionQuery,
        limit: usize,
        cursor: Option<&Cursor>,
    ) -> durable::Result<Page<SubmissionRecord>> {
        let guard = self.lock_inner()?;
        queries::scan_submissions(guard.conn()?, &guard.schema, query, limit, cursor)
    }

    fn submission_by_request(
        &self,
        conversation_id: ConversationId,
        request_id: &str,
    ) -> durable::Result<Option<SubmissionRecord>> {
        let guard = self.lock_inner()?;
        queries::read_submission_by_request(guard.conn()?, &guard.schema, conversation_id, request_id)
    }

    fn find_document(&self, address: &DocumentAddress, at: DocumentPoint) -> durable::Result<Option<DocumentRecord>> {
        let guard = self.lock_inner()?;
        queries::find_document(guard.conn()?, &guard.schema, address, at)
    }

    fn document(&self, id: DocumentId, at: DocumentPoint) -> durable::Result<Option<StoredDocument>> {
        let guard = self.lock_inner()?;
        queries::read_document(guard.conn()?, &guard.schema, id, at)
    }

    fn scan_documents(
        &self,
        query: &DocumentQuery,
        limit: usize,
        cursor: Option<&Cursor>,
    ) -> durable::Result<Page<DocumentRecord>> {
        let guard = self.lock_inner()?;
        queries::scan_documents(guard.conn()?, &guard.schema, query, limit, cursor)
    }

    fn close(&mut self) -> durable::Result<()> {
        let mut guard = self.lock_inner()?;
        guard.close_conn()
    }
}
