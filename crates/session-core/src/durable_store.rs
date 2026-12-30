//! Pi Durable storage embedded in the session's storage port: commits validate against an in-memory
//! [`MemoryStorage`] and append `{seq, writes}` to `ultron.module/durable` via [`SessionStoragePort`].
//! Reopening replays the list so durable records survive crashes alongside the transcript.

use crate::storage_port::ns::{DURABLE_KEY, MODULE};
use crate::storage_port::{IntoSharedSessionStorage, SessionStoragePort, StorageWriteOp};
use durable::{
    BatchCommitResult, ConversationId, ConversationQuery, ConversationRecord, Cursor, DocumentAddress, DocumentId,
    DocumentPoint, DocumentQuery, DocumentRecord, EntryId, EntryQuery, EntryRecord, MemoryStorage, Page,
    PreparedCommit, Result as DurableResult, Seq, Storage, StorageError, StorageWrite, StoredDocument, StoredEntry,
    SubmissionId, SubmissionQuery, SubmissionRecord, TaskId, TaskQuery, TaskRecord,
};
use serde_json::json;
use std::sync::Arc;

/// Legacy shared journal session handle alias retained for external callers (`claude-root`).
pub use crate::storage_port::journal_adapter::{SharedJournalSession as SharedSession, lock_journal_session as lock};

/// Sees every durable commit after it is persisted (on the committing thread; it must not block).
pub type Observer = Arc<dyn Fn(&[StorageWrite]) + Send + Sync>;

fn failed(message: impl Into<String>) -> StorageError {
    StorageError::Failed(message.into())
}

/// The durable commits a session holds in `ultron.module/durable`, in order, as `(seq, writes)`.
pub fn stored_commits(storage: &dyn SessionStoragePort) -> Result<Vec<(u64, Vec<StorageWrite>)>, StorageError> {
    storage
        .read_list(MODULE, DURABLE_KEY, None)
        .map_err(|err| failed(err.to_string()))?
        .into_iter()
        .map(|element| {
            let seq = element.value["seq"]
                .as_u64()
                .ok_or_else(|| StorageError::Corrupt("A durable record has no seq".into()))?;
            let writes: Vec<StorageWrite> = serde_json::from_value(element.value["writes"].clone())
                .map_err(|e| StorageError::Corrupt(format!("A durable record does not parse: {e}")))?;
            Ok((seq, writes))
        })
        .collect()
}

/// Pi Durable storage over a [`SessionStoragePort`]: replays existing commits from `ultron.module/durable`
/// into a [`MemoryStorage`] and appends every subsequent commit before applying it.
pub fn open(storage: impl IntoSharedSessionStorage, observer: Option<Observer>) -> Result<MemoryStorage, StorageError> {
    let storage = storage.into_shared_storage();
    let mut memory = MemoryStorage::new();
    for (seq, writes) in stored_commits(storage.as_ref())? {
        let prepared = memory.prepare_commit(writes, Some(Seq(seq)))?;
        memory.apply_commit(prepared);
    }
    Ok(memory.with_commit_sink(Box::new(move |prepared: &PreparedCommit| {
        let record = json!({
            "seq": prepared.seq.0,
            "writes": serde_json::to_value(&prepared.writes).map_err(|e| failed(e.to_string()))?,
        });
        storage
            .commit(&[StorageWriteOp::append_list(MODULE, DURABLE_KEY, record)])
            .map_err(|err| failed(err.to_string()))?;
        if let Some(observer) = &observer {
            observer(&prepared.writes);
        }
        Ok(())
    })))
}

pub fn has_records(storage: &dyn SessionStoragePort) -> bool {
    storage
        .read_list(MODULE, DURABLE_KEY, Some(1))
        .is_ok_and(|items| !items.is_empty())
}

/// Wraps any `Box<dyn durable::Storage + Send>` so [`ChatHarness::open`] can use either the embedded
/// session-list store or an external durable store (e.g. Roam SQLite) while still notifying `observer`.
pub struct ObservedDurableStorage {
    inner: Box<dyn Storage + Send>,
    observer: Option<Observer>,
}

impl ObservedDurableStorage {
    pub fn wrap(inner: Box<dyn Storage + Send>, observer: Option<Observer>) -> Self {
        Self { inner, observer }
    }
}

impl Storage for ObservedDurableStorage {
    fn commit(&mut self, writes: Vec<StorageWrite>) -> DurableResult<Seq> {
        let observed = self.observer.is_some().then(|| writes.clone());
        let seq = self.inner.commit(writes)?;
        if let (Some(observer), Some(writes)) = (&self.observer, observed.as_deref()) {
            observer(writes);
        }
        Ok(seq)
    }

    fn commit_batches(
        &mut self,
        batches: Vec<Vec<StorageWrite>>,
        on_receipt: &mut dyn FnMut(usize, Seq),
    ) -> DurableResult<BatchCommitResult> {
        let observed = self.observer.is_some().then(|| batches.clone());
        let outcome = self.inner.commit_batches(batches, on_receipt)?;
        if let (Some(observer), Some(batches)) = (&self.observer, observed.as_deref()) {
            let stored = match &outcome {
                BatchCommitResult::Stored { stored } | BatchCommitResult::Refused { stored, .. } => *stored,
            };
            for batch in batches.iter().take(stored) {
                observer(batch);
            }
        }
        Ok(outcome)
    }

    fn mint_id(&mut self) -> DurableResult<u64> {
        self.inner.mint_id()
    }
    fn conversation(&self, id: ConversationId) -> DurableResult<Option<ConversationRecord>> {
        self.inner.conversation(id)
    }
    fn scan_conversations(
        &self,
        query: &ConversationQuery,
        limit: usize,
        cursor: Option<&Cursor>,
    ) -> DurableResult<Page<ConversationRecord>> {
        self.inner.scan_conversations(query, limit, cursor)
    }
    fn entry(&self, id: EntryId) -> DurableResult<Option<StoredEntry>> {
        self.inner.entry(id)
    }
    fn visible_entry(&self, conversation_id: ConversationId, id: EntryId) -> DurableResult<Option<StoredEntry>> {
        self.inner.visible_entry(conversation_id, id)
    }
    fn find_latest_head_marker(
        &self,
        conversation_id: ConversationId,
        at_or_before: Option<EntryId>,
    ) -> DurableResult<Option<EntryRecord>> {
        self.inner.find_latest_head_marker(conversation_id, at_or_before)
    }
    fn scan_entries(
        &self,
        query: &EntryQuery,
        limit: usize,
        cursor: Option<&Cursor>,
    ) -> DurableResult<Page<EntryRecord>> {
        self.inner.scan_entries(query, limit, cursor)
    }
    fn task(&self, id: TaskId) -> DurableResult<Option<TaskRecord>> {
        self.inner.task(id)
    }
    fn scan_tasks(&self, query: &TaskQuery, limit: usize, cursor: Option<&Cursor>) -> DurableResult<Page<TaskRecord>> {
        self.inner.scan_tasks(query, limit, cursor)
    }
    fn submission(&self, id: SubmissionId) -> DurableResult<Option<SubmissionRecord>> {
        self.inner.submission(id)
    }
    fn scan_submissions(
        &self,
        query: &SubmissionQuery,
        limit: usize,
        cursor: Option<&Cursor>,
    ) -> DurableResult<Page<SubmissionRecord>> {
        self.inner.scan_submissions(query, limit, cursor)
    }
    fn submission_by_request(
        &self,
        conversation_id: ConversationId,
        request_id: &str,
    ) -> DurableResult<Option<SubmissionRecord>> {
        self.inner.submission_by_request(conversation_id, request_id)
    }
    fn find_document(&self, address: &DocumentAddress, at: DocumentPoint) -> DurableResult<Option<DocumentRecord>> {
        self.inner.find_document(address, at)
    }
    fn document(&self, id: DocumentId, at: DocumentPoint) -> DurableResult<Option<StoredDocument>> {
        self.inner.document(id, at)
    }
    fn scan_documents(
        &self,
        query: &DocumentQuery,
        limit: usize,
        cursor: Option<&Cursor>,
    ) -> DurableResult<Page<DocumentRecord>> {
        self.inner.scan_documents(query, limit, cursor)
    }
    fn close(&mut self) -> DurableResult<()> {
        self.inner.close()
    }
}

/// Open Pi Durable storage using either an explicit external store override or the session storage port's
/// embedded `ultron.module/durable` list.
pub fn open_with_override(
    storage: impl IntoSharedSessionStorage,
    durable_override: Option<Box<dyn Storage + Send>>,
    observer: Option<Observer>,
) -> Result<ObservedDurableStorage, StorageError> {
    match durable_override {
        Some(custom) => Ok(ObservedDurableStorage::wrap(custom, observer)),
        None => {
            let embedded = open(storage, observer)?;
            Ok(ObservedDurableStorage::wrap(Box::new(embedded), None))
        }
    }
}
