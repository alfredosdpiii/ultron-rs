//! Default `session-journal` and in-memory `session-file` adapter for `SessionStoragePort`.
//!
//! This module is the sole adapter boundary inside `session-core` (aside from legacy `migration.rs`)
//! that imports `session_journal` or `session_file`.

use super::{
    BranchScanQuery, CommitReceipt, DurableBackingMode, IntoSharedSessionStorage, PortResult, SessionForkOptions,
    SessionLocator, SessionMetadata, SessionRepositoryPort, SessionStorageAccess, SessionStoragePort, SessionSummary,
    SharedSessionStorage, StoragePortError, StorageWriteOp, StoredListItem, StoredScalar, is_pending_assistant_write,
};
use serde_json::{Map, Value, json};
use session_file::{SessionManager, SessionTree, SystemEnv};
use session_journal::state::BranchScan;
use session_journal::{ForkOptions, Metadata, Session, SessionRepo, SharedClock, SystemClock, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

pub use session_file::js as pi_js;
pub use session_journal::catalog::session_directory_name;
pub use session_journal::context;
pub use session_journal::names::{
    AUTO_NAME_KEY, AUTO_NAME_MAX, TITLE_MAX, auto_name, clean_title, normalize_session_name,
};
pub use session_journal::run::{FrameEncoder, OpAt, default_settings, lane_config, stream_options};

/// Legacy mutex-guarded `session_journal::Session` handle retained for external callers (`claude-root`, `a07`).
pub type SharedJournalSession = Arc<Mutex<Session>>;

/// Legacy `session_journal::Session` alias retained for `core::lane_config` callers.
pub type JournalSession = Session;

/// Legacy `session_journal::repo::Metadata` alias retained for `Core::open` (`OpenOptions`).
pub type JournalMetadata = Metadata;

/// Lock a legacy shared journal session.
pub fn lock_journal_session(session: &SharedJournalSession) -> MutexGuard<'_, Session> {
    jsrt::sync::lock(session)
}

/// Optional handle returned by legacy `SessionValues::session()` for external callers (`a07`).
#[derive(Clone)]
pub struct JournalSessionHandle(pub(crate) Option<SharedJournalSession>);

impl JournalSessionHandle {
    pub fn lock(&self) -> Result<MutexGuard<'_, Session>, String> {
        self.0
            .as_ref()
            .map(lock_journal_session)
            .ok_or_else(|| "SessionValues is not backed by session_journal".to_string())
    }
}

/// Find a stored session across `roots` for `Op::ContinueFrom`, returning its metadata and optional display name.
pub fn find_session_for_continue(roots: &[PathBuf], id: &str) -> Result<(SessionMetadata, Option<String>), String> {
    let old = session_journal::search::find(roots, id)?;
    let name = session_journal::names::listing(old.clone()).name;
    Ok((metadata_to_port(&old), name))
}

fn metadata_to_port(meta: &Metadata) -> SessionMetadata {
    SessionMetadata {
        id: meta.id.clone(),
        created_at: meta.created_at,
        storage_version: meta.storage_version,
        cwd: meta.cwd.clone(),
        modified_at: meta.modified_at as i64,
        parent_session_id: meta.parent_session_id.clone(),
        backing_path: Some(meta.path.display().to_string()),
    }
}

fn metadata_from_port(meta: &SessionMetadata) -> PortResult<Metadata> {
    let backing = meta
        .backing_path
        .as_deref()
        .ok_or_else(|| StoragePortError::NotFound(format!("Session {} has no backing file path", meta.id)))?;
    Ok(Metadata {
        id: meta.id.clone(),
        created_at: meta.created_at,
        storage_version: meta.storage_version,
        cwd: meta.cwd.clone(),
        path: PathBuf::from(backing),
        modified_at: meta.modified_at as f64,
        parent_session_id: meta.parent_session_id.clone(),
        legacy_parent_session_path: None,
    })
}

fn to_journal_write(op: &StorageWriteOp) -> Write {
    match op {
        StorageWriteOp::InsertEntry(entry) => Write::Entry(entry.clone()),
        StorageWriteOp::InsertUsage(row) => Write::Usage(row.clone()),
        StorageWriteOp::SetValue { namespace, key, value } => Write::ValueSet {
            namespace: namespace.clone(),
            key: key.clone(),
            value: value.clone(),
        },
        StorageWriteOp::DeleteValue { namespace, key } => Write::ValueDelete {
            namespace: namespace.clone(),
            key: key.clone(),
        },
        StorageWriteOp::AppendList { namespace, key, value } => Write::ListAppend {
            namespace: namespace.clone(),
            key: key.clone(),
            value: value.clone(),
        },
        StorageWriteOp::DeleteList { namespace, key } => Write::ListDelete {
            namespace: namespace.clone(),
            key: key.clone(),
        },
    }
}

fn map_journal_error(message: String) -> StoragePortError {
    if message.contains("Cannot persist a pending assistant message") {
        StoragePortError::PendingAssistantMessage
    } else if let Some(branch) = message
        .strip_prefix("Unknown branch: ")
        .or_else(|| message.strip_prefix("Unknown source branch: "))
    {
        StoragePortError::UnknownBranch(branch.to_string())
    } else if message.starts_with("Duplicate entry or usage id:")
        || message.starts_with("Missing parent entry:")
        || message.starts_with("Non-monotonic storage sequence:")
        || message.contains("is not a configured AgentLane")
    {
        StoragePortError::InvalidWrite(message)
    } else if message.starts_with("Corrupt ") || message.starts_with("Invalid JSONL storage") {
        StoragePortError::Corrupt(message)
    } else if message.starts_with("Unknown branch start:")
        || message.starts_with("Session file does not exist:")
        || message.starts_with("Unknown fork entry ")
        || message.starts_with("Fork entry ")
    {
        StoragePortError::NotFound(message)
    } else {
        StoragePortError::Backend(message)
    }
}

enum JournalBacking<'a> {
    Shared(SharedJournalSession),
    Borrowed(Mutex<&'a mut Session>),
}

/// Storage adapter backed by either an owned `Arc<Mutex<Session>>` or a scoped `&mut Session`.
pub struct JournalPort<'a> {
    backing: JournalBacking<'a>,
    handed_over: Arc<AtomicBool>,
}

/// Default [`SessionStoragePort`] adapter backed by `session_journal::Session`.
pub type JournalSessionStorageAdapter = JournalPort<'static>;

impl JournalSessionStorageAdapter {
    pub fn new(session: Session) -> Self {
        Self::from_shared(Arc::new(Mutex::new(session)))
    }

    pub fn from_shared(session: SharedJournalSession) -> Self {
        Self {
            backing: JournalBacking::Shared(session),
            handed_over: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn shared_journal(&self) -> Option<SharedJournalSession> {
        match &self.backing {
            JournalBacking::Shared(session) => Some(session.clone()),
            JournalBacking::Borrowed(_) => None,
        }
    }
}

impl JournalPort<'_> {
    fn with_session<R>(&self, f: impl FnOnce(&mut Session) -> R) -> R {
        match &self.backing {
            JournalBacking::Shared(session) => {
                let mut guard = lock_journal_session(session);
                f(&mut guard)
            }
            JournalBacking::Borrowed(session) => {
                let mut guard = jsrt::sync::lock(session);
                f(&mut guard)
            }
        }
    }

    fn commit_locked(session: &mut Session, writes: &[StorageWriteOp]) -> PortResult<CommitReceipt> {
        if writes.iter().any(is_pending_assistant_write) {
            return Err(StoragePortError::PendingAssistantMessage);
        }
        let converted: Vec<Write> = writes.iter().map(to_journal_write).collect();
        let result = session.commit(&converted).map_err(map_journal_error)?;
        Ok(CommitReceipt {
            first_seq: result.first_seq,
            seqs: result.seqs,
            timestamp: result.timestamp,
            stats: result.stats,
        })
    }
}

impl SessionStoragePort for JournalPort<'_> {
    fn metadata(&self) -> SessionMetadata {
        self.with_session(|s| metadata_to_port(s.metadata()))
    }

    fn durable_backing_mode(&self) -> DurableBackingMode {
        DurableBackingMode::EmbeddedInSessionList
    }

    fn now_ms(&self) -> i64 {
        let clock = self.with_session(|s| s.clock());
        session_journal::lock_clock(&clock).now()
    }

    fn next_id(&self) -> String {
        let clock = self.with_session(|s| s.clock());
        session_journal::lock_clock(&clock).next_id()
    }

    fn uuidv7(&self, at_ms: i64) -> String {
        let clock = self.with_session(|s| s.clock());
        session_journal::lock_clock(&clock).uuidv7(at_ms)
    }

    fn commit(&self, writes: &[StorageWriteOp]) -> PortResult<CommitReceipt> {
        if self.is_handed_over() {
            return Err(StoragePortError::Closed);
        }
        self.with_session(|session| {
            if self.is_handed_over() {
                return Err(StoragePortError::Closed);
            }
            Self::commit_locked(session, writes)
        })
    }

    fn append_branch_entry(
        &self,
        branch: &str,
        fields: Map<String, Value>,
        extra_writes: &[StorageWriteOp],
    ) -> PortResult<(String, CommitReceipt)> {
        if self.is_handed_over() {
            return Err(StoragePortError::Closed);
        }
        self.with_session(|session| {
            if self.is_handed_over() {
                return Err(StoragePortError::Closed);
            }
            let tip = session
                .branch_tip(branch)
                .ok_or_else(|| StoragePortError::UnknownBranch(branch.to_string()))?;
            let id = session_journal::lock_clock(&session.clock()).next_id();
            let mut all = Vec::with_capacity(extra_writes.len() + 2);
            all.push(StorageWriteOp::entry(&id, tip.as_deref(), fields));
            all.push(StorageWriteOp::set_value(
                session_journal::ns::BRANCH_TIP,
                branch,
                Value::String(id.clone()),
            ));
            all.extend_from_slice(extra_writes);
            let receipt = Self::commit_locked(session, &all)?;
            Ok((id, receipt))
        })
    }

    fn entry(&self, id: &str) -> PortResult<Option<Value>> {
        Ok(self.with_session(|s| s.state().entry(id).cloned()))
    }

    fn entries(&self) -> PortResult<Vec<Value>> {
        Ok(self.with_session(|s| s.state().entries().to_vec()))
    }

    fn entry_count(&self) -> PortResult<usize> {
        Ok(self.with_session(|s| s.state().entries().len()))
    }

    fn branch_tip(&self, branch: &str) -> PortResult<Option<Option<String>>> {
        Ok(self.with_session(|s| s.branch_tip(branch)))
    }

    fn branch_entries(&self, branch: &str) -> PortResult<Vec<Value>> {
        self.with_session(|s| s.branch_entries(branch).map_err(map_journal_error))
    }

    fn branch_path(&self, tip: Option<&str>) -> PortResult<Vec<Value>> {
        self.with_session(|s| s.state().branch_path(tip).map_err(map_journal_error))
    }

    fn scan_branch(&self, query: &BranchScanQuery) -> PortResult<Vec<Value>> {
        let scan = BranchScan {
            start: query.start.clone(),
            stop_at_type: query.stop_at_type.clone(),
            stop_at_id: query.stop_at_id.clone(),
            entry_type: query.entry_type.clone(),
            custom_type: query.custom_type.clone(),
            oldest_first: query.oldest_first,
            limit: query.limit,
            cursor: query.cursor,
        };
        self.with_session(|s| s.state().scan_branch(&scan).map_err(map_journal_error))
    }

    fn value(&self, namespace: &str, key: &str) -> PortResult<Option<Value>> {
        Ok(self.with_session(|s| s.value(namespace, key).cloned()))
    }

    fn scan_values(&self, namespace: &str, prefix: &str) -> PortResult<Vec<StoredScalar>> {
        Ok(self.with_session(|s| {
            s.state()
                .scan_values(namespace, prefix)
                .into_iter()
                .map(|stored| StoredScalar {
                    namespace: stored.namespace.clone(),
                    key: stored.key.clone(),
                    value: stored.value.clone(),
                    seq: stored.seq,
                })
                .collect()
        }))
    }

    fn read_list(&self, namespace: &str, key: &str, limit: Option<usize>) -> PortResult<Vec<StoredListItem>> {
        Ok(self.with_session(|s| {
            let items = s.state().list(namespace, key);
            let count = limit.map_or(items.len(), |n| n.min(items.len()));
            items[..count]
                .iter()
                .map(|item| StoredListItem {
                    seq: item.seq,
                    value: item.value.clone(),
                })
                .collect()
        }))
    }

    fn usage_rows(&self) -> PortResult<Vec<Value>> {
        Ok(self.with_session(|s| s.state().usage_rows().into_iter().cloned().collect()))
    }

    fn stats(&self) -> PortResult<Value> {
        Ok(self.with_session(|s| s.storage().stats()))
    }

    fn hand_over(&self) {
        self.handed_over.store(true, Ordering::SeqCst);
    }

    fn is_handed_over(&self) -> bool {
        self.handed_over.load(Ordering::SeqCst)
    }
}

impl IntoSharedSessionStorage for Session {
    fn into_shared_storage(self) -> SharedSessionStorage {
        Arc::new(JournalSessionStorageAdapter::new(self))
    }
}

impl IntoSharedSessionStorage for SharedJournalSession {
    fn into_shared_storage(self) -> SharedSessionStorage {
        Arc::new(JournalSessionStorageAdapter::from_shared(self))
    }
}

impl SessionStorageAccess for Session {
    fn with_storage<R>(&mut self, f: impl FnOnce(&dyn SessionStoragePort) -> R) -> R {
        let adapter = JournalPort {
            backing: JournalBacking::Borrowed(Mutex::new(self)),
            handed_over: Arc::new(AtomicBool::new(false)),
        };
        f(&adapter)
    }
}

/// Default [`SessionRepositoryPort`] adapter backed by `session_journal::SessionRepo`.
pub struct JournalSessionRepositoryAdapter {
    repo: SessionRepo,
}

impl JournalSessionRepositoryAdapter {
    pub fn new(root: &Path) -> Self {
        Self::with_clock(root, SystemClock::shared())
    }

    pub fn with_clock(root: &Path, clock: SharedClock) -> Self {
        Self {
            repo: SessionRepo::new(root, clock),
        }
    }

    pub fn open_legacy_metadata(&self, metadata: &JournalMetadata) -> Result<SharedSessionStorage, String> {
        self.open(&SessionLocator::ByMetadata(metadata_to_port(metadata)))
            .map_err(|err| err.to_string())
    }

    fn resolve_locator(&self, locator: &SessionLocator) -> PortResult<Metadata> {
        match locator {
            SessionLocator::ByMetadata(meta) => metadata_from_port(meta),
            SessionLocator::ByBackingPath(path) => session_journal::catalog::read_metadata(Path::new(path))
                .ok_or_else(|| StoragePortError::NotFound(format!("Target session is not a session file: {path}"))),
            SessionLocator::ById(id) => session_journal::catalog::find(Path::new(self.repo.root()), id)
                .map_err(map_journal_error)?
                .ok_or_else(|| StoragePortError::NotFound(format!("Session not found: {id}"))),
        }
    }
}

impl SessionRepositoryPort for JournalSessionRepositoryAdapter {
    fn create(&self, cwd: &str, id: Option<&str>, parent_session_id: Option<&str>) -> PortResult<SharedSessionStorage> {
        let session = self
            .repo
            .create(cwd, id, parent_session_id)
            .map_err(map_journal_error)?;
        Ok(Arc::new(JournalSessionStorageAdapter::new(session)))
    }

    fn open(&self, locator: &SessionLocator) -> PortResult<SharedSessionStorage> {
        let metadata = self.resolve_locator(locator)?;
        let session = self.repo.open(&metadata).map_err(map_journal_error)?;
        Ok(Arc::new(JournalSessionStorageAdapter::new(session)))
    }

    fn list(&self, cwd: Option<&str>) -> PortResult<Vec<SessionSummary>> {
        let listings = match cwd {
            Some(cwd) => session_journal::names::list_sessions(Path::new(self.repo.root()), cwd),
            None => session_journal::names::list_all_sessions(&self.repo),
        };
        Ok(listings
            .into_iter()
            .map(|listing| SessionSummary {
                metadata: metadata_to_port(&listing.metadata),
                name: listing.name,
                message_count: listing.message_count,
                first_message: (!listing.first_message.is_empty()).then_some(listing.first_message),
                all_messages_text: listing.all_messages_text,
            })
            .collect())
    }

    fn find(&self, id: &str) -> PortResult<Option<SessionMetadata>> {
        let found = session_journal::catalog::find(Path::new(self.repo.root()), id).map_err(map_journal_error)?;
        Ok(found.as_ref().map(metadata_to_port))
    }

    fn fork(
        &self,
        source: &SessionLocator,
        options: &SessionForkOptions,
        new_id: Option<&str>,
    ) -> PortResult<SharedSessionStorage> {
        let metadata = self.resolve_locator(source)?;
        let converted = match options {
            SessionForkOptions::Tree => ForkOptions::Tree,
            SessionForkOptions::Branch {
                branch,
                entry_id,
                any_tree_entry,
                before,
            } => ForkOptions::Branch {
                branch: branch.clone(),
                entry_id: entry_id.clone(),
                any_tree_entry: *any_tree_entry,
                before: *before,
            },
        };
        let forked = self
            .repo
            .fork(&metadata, &converted, new_id)
            .map_err(map_journal_error)?;
        Ok(Arc::new(JournalSessionStorageAdapter::new(forked)))
    }

    fn delete(&self, locator: &SessionLocator) -> PortResult<()> {
        let metadata = self.resolve_locator(locator)?;
        self.repo.delete(&metadata).map_err(map_journal_error)
    }
}

/// Pure in-memory Pi read view backed by `session_file::SessionManager::in_memory` (zero disk I/O).
pub struct PiSessionView(Option<SessionManager>);

impl PiSessionView {
    pub fn from_entries(id: &str, cwd: &str, entries: Vec<Value>, leaf: Option<&str>) -> Self {
        let header = json!({
            "type": "session",
            "version": 3,
            "id": id,
            "timestamp": jsrt::date::iso_string(0),
            "cwd": cwd,
        });
        let manager = SessionManager::in_memory(
            Box::new(SystemEnv),
            cwd,
            None,
            Some(std::iter::once(header).chain(entries).collect()),
        )
        .or_else(|_| SessionManager::in_memory(Box::new(SystemEnv), cwd, None, None))
        .ok()
        .map(|mut mgr| {
            match leaf {
                Some(leaf) => {
                    let _ = mgr.branch(leaf);
                }
                None => mgr.reset_leaf(),
            }
            mgr
        });
        Self(manager)
    }

    pub fn entry(&self, id: &str) -> Option<Value> {
        self.0.as_ref().and_then(|mgr| mgr.entry(id).cloned())
    }

    pub fn leaf_id(&self) -> Option<Value> {
        self.0.as_ref().and_then(|mgr| mgr.leaf_id().cloned())
    }

    pub fn collect_entries_for_branch_summary(&self, from: Option<&str>, target: &str) -> (Vec<Value>, Option<String>) {
        self.0
            .as_ref()
            .map_or_default(|mgr| compaction::collect_entries_for_branch_summary(mgr, from, target))
    }

    pub fn entries(&self) -> Vec<Value> {
        self.0
            .as_ref()
            .map_or_default(|mgr| mgr.entries().into_iter().cloned().collect())
    }

    pub fn messages(&self) -> Vec<Value> {
        self.0
            .as_ref()
            .map_or_default(|mgr| mgr.build_session_context().messages)
    }

    pub fn build_session_projection(&self) -> Option<session_file::SessionProjection<'_>> {
        self.0.as_ref().map(|mgr| mgr.build_session_projection())
    }

    pub fn branch_entries(&self) -> Vec<Value> {
        self.0
            .as_ref()
            .map_or_default(|mgr| mgr.branch_entries(None).into_iter().cloned().collect())
    }

    pub fn tree_json(&self) -> Value {
        let Some(mgr) = self.0.as_ref() else {
            return Value::Array(Vec::new());
        };
        let tree = mgr.tree();
        fn build_node(tree: &SessionTree<'_>, index: usize) -> Value {
            let node = &tree.nodes[index];
            let mut out = Map::new();
            out.insert("entry".into(), node.entry.clone());
            out.insert(
                "children".into(),
                Value::Array(node.children.iter().map(|child| build_node(tree, *child)).collect()),
            );
            if let Some(label) = node.label {
                out.insert("label".into(), label.clone());
            }
            if let Some(timestamp) = node.label_timestamp {
                out.insert("labelTimestamp".into(), timestamp.clone());
            }
            Value::Object(out)
        }
        Value::Array(tree.roots.iter().map(|root| build_node(&tree, *root)).collect())
    }
}

/// Legacy `SessionValues` constructors & accessor kept in the journal adapter boundary so external
/// callers (`a07_branch_fork_resume`, `a32_skill_proposals`) compile unchanged.
impl crate::services::SessionValues {
    pub fn new(session: Session) -> Self {
        let shared = Arc::new(Mutex::new(session));
        let storage: SharedSessionStorage = Arc::new(JournalSessionStorageAdapter::from_shared(shared.clone()));
        Self::from_storage_with_journal(storage, Some(shared), false)
    }

    pub fn session(&self) -> JournalSessionHandle {
        JournalSessionHandle(self.legacy_journal_ref().cloned())
    }
}
