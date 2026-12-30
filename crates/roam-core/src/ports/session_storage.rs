//! Frozen `SessionStoragePort` & `SessionRepositoryPort` contract candidate for `PR-03`
//! (`crates/roam-core/src/ports/session_storage.rs`).
//!
//! Leaf-crate invariant: depends ONLY on `std`, `serde`, and `serde_json` (`preserve_order`).
//! Zero dependency on `session-journal`, `session-file`, `ultron-durable`, `rusqlite`, or `tokio`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fmt;
use std::sync::Arc;

/// Default main lane / branch name (`session_journal::run::MAIN_LANE`).
pub const MAIN_BRANCH: &str = "main";

/// Well-known session value namespaces mirrored from `session_journal::ns`.
pub mod ns {
    pub const SESSION_NAME: &str = "ultron.session.name";
    pub const ENTRY_LABEL: &str = "ultron.entry.label";
    pub const BRANCH_TIP: &str = "ultron.branch.tip";
    pub const LANE_CONFIG: &str = "ultron.lane.config";
    pub const LANE_STATE: &str = "ultron.lane.state";
    pub const OP_META: &str = "ultron.op.meta";
    pub const OP_STATE: &str = "ultron.op.state";
    pub const OP_RESULT: &str = "ultron.result";
    pub const OP_TOOL_ARGS: &str = "ultron.op.tool_args";
    pub const OP_PREPARATION: &str = "ultron.op.preparation";
    pub const PENDING_ENTRY: &str = "ultron.pending.entry";
    pub const PENDING_TOOL_OUTPUT: &str = "ultron.pending.tool_output";
    pub const PENDING_FRAMES: &str = "ultron.pending.assistant_frame";
    pub const RLM_FRAMES: &str = "ultron.rlm.frames";
    pub const CHECKPOINTS: &str = "ultron.checkpoint";
    pub const USAGE: &str = "ultron.usage";
    pub const TASKS: &str = "ultron.tasks";
    pub const DEFINITIONS: &str = "ultron.definitions";
    pub const MEMORY_STATE: &str = "ultron.memory.state";
    pub const MODULE: &str = "ultron.module";
    pub const DURABLE_KEY: &str = "durable";
    pub const LOCAL: &str = "ultron.local";
}

/// Typed error surface for `SessionStoragePort` and `SessionRepositoryPort`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StoragePortError {
    /// Mutation refused because the session was closed or handed over to a successor worker.
    Closed,
    /// Attempted to persist a pending assistant message (`stopReason == "pending"`).
    PendingAssistantMessage,
    /// Named branch does not exist.
    UnknownBranch(String),
    /// Referenced session, entry, or fork target was not found.
    NotFound(String),
    /// Write violated an invariant (duplicate entry id, missing parentId, already exists).
    InvalidWrite(String),
    /// Stored state is corrupt or unreadable.
    Corrupt(String),
    /// Underlying persistence failure (I/O, SQLite error, serialization error).
    Backend(String),
}

impl fmt::Display for StoragePortError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Closed => f.write_str("Session storage is closed or handed over"),
            Self::PendingAssistantMessage => f.write_str("Cannot persist a pending assistant message"),
            Self::UnknownBranch(branch) => write!(f, "Unknown branch: {branch}"),
            Self::NotFound(msg) | Self::InvalidWrite(msg) | Self::Corrupt(msg) | Self::Backend(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for StoragePortError {}

pub type PortResult<T> = Result<T, StoragePortError>;

/// Storage-agnostic identity and header metadata of one session.
///
/// Filesystem paths are strictly optional (`backing_path: None` for Roam SQLite/in-memory sessions).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMetadata {
    pub id: String,
    pub created_at: i64,
    pub storage_version: i64,
    pub cwd: String,
    pub modified_at: i64,
    pub parent_session_id: Option<String>,
    /// Opaque display/compat locator for JSONL CLI/daemon callers (`view::stats`, `Op::ListSessions`).
    pub backing_path: Option<String>,
}

/// One atomic write operation inside a [`SessionStoragePort::commit`] batch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum StorageWriteOp {
    /// Insert an immutable tree entry (`id`, `parentId`, `type`, ...; storage assigns `seq` and `timestamp`).
    InsertEntry(Map<String, Value>),
    /// Append one usage row (`id`, `usage`, `entryId?`, `adjustment`, `details?`; storage assigns `seq`).
    InsertUsage(Map<String, Value>),
    /// Set or overwrite a namespaced scalar value.
    SetValue {
        namespace: String,
        key: String,
        value: Value,
    },
    /// Delete a namespaced scalar value.
    DeleteValue { namespace: String, key: String },
    /// Append one element to a namespaced list.
    AppendList {
        namespace: String,
        key: String,
        value: Value,
    },
    /// Delete an entire namespaced list.
    DeleteList { namespace: String, key: String },
}

impl StorageWriteOp {
    pub fn set_value(namespace: impl Into<String>, key: impl Into<String>, value: Value) -> Self {
        Self::SetValue {
            namespace: namespace.into(),
            key: key.into(),
            value,
        }
    }

    pub fn delete_value(namespace: impl Into<String>, key: impl Into<String>) -> Self {
        Self::DeleteValue {
            namespace: namespace.into(),
            key: key.into(),
        }
    }

    pub fn append_list(namespace: impl Into<String>, key: impl Into<String>, value: Value) -> Self {
        Self::AppendList {
            namespace: namespace.into(),
            key: key.into(),
            value,
        }
    }

    pub fn delete_list(namespace: impl Into<String>, key: impl Into<String>) -> Self {
        Self::DeleteList {
            namespace: namespace.into(),
            key: key.into(),
        }
    }

    /// Construct an entry write preserving field insertion order (`id`, `parentId`, then `fields`).
    pub fn entry(id: &str, parent: Option<&str>, mut fields: Map<String, Value>) -> Self {
        let mut entry = Map::new();
        entry.insert("id".into(), id.into());
        entry.insert("parentId".into(), parent.map_or(Value::Null, Value::from));
        entry.append(&mut fields);
        Self::InsertEntry(entry)
    }

    pub fn message_entry(id: &str, parent: Option<&str>, message: Value) -> Self {
        let mut fields = Map::new();
        fields.insert("type".into(), "message".into());
        fields.insert("message".into(), message);
        Self::entry(id, parent, fields)
    }

    pub fn custom_entry(id: &str, parent: Option<&str>, custom_type: &str, data: Option<Value>) -> Self {
        let mut fields = Map::new();
        fields.insert("type".into(), "custom".into());
        fields.insert("customType".into(), custom_type.into());
        if let Some(data) = data {
            fields.insert("data".into(), data);
        }
        Self::entry(id, parent, fields)
    }

    pub fn usage_row(id: &str, usage: Value, entry_id: Option<&str>, adjustment: bool, details: Option<Value>) -> Self {
        let mut row = Map::new();
        row.insert("id".into(), id.into());
        row.insert("usage".into(), usage);
        if let Some(entry_id) = entry_id {
            row.insert("entryId".into(), entry_id.into());
        }
        row.insert("adjustment".into(), adjustment.into());
        if let Some(details) = details {
            row.insert("details".into(), details);
        }
        Self::InsertUsage(row)
    }
}

/// Result of one atomic [`SessionStoragePort::commit`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommitReceipt {
    pub first_seq: i64,
    pub seqs: Vec<i64>,
    pub timestamp: i64,
    pub stats: Value,
}

/// One materialized scalar value returned by [`SessionStoragePort::scan_values`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoredScalar {
    pub namespace: String,
    pub key: String,
    pub value: Value,
    pub seq: i64,
}

/// One materialized list item returned by [`SessionStoragePort::read_list`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoredListItem {
    pub seq: i64,
    pub value: Value,
}

/// Parameters for bounded ancestry traversal (`session_journal::state::BranchScan`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchScanQuery {
    pub start: String,
    pub stop_at_type: Option<String>,
    pub stop_at_id: Option<String>,
    pub entry_type: Option<String>,
    pub custom_type: Option<String>,
    pub oldest_first: bool,
    pub limit: Option<usize>,
    pub cursor: Option<i64>,
}

/// Whether `session-core`'s Durable runtime embeds commits inside `ultron.module/durable` or uses an external store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DurableBackingMode {
    /// Classic JSONL journal mode: Durable commits append to `ultron.module/durable` via `SessionStoragePort`.
    EmbeddedInSessionList,
    /// Roam mode: Durable commits go directly to Roam's SQLite Durable store (zero dual journal append).
    ExternalDurableStore,
}

/// Object-safe, synchronous, `Send + Sync` storage port for one open session.
///
/// Every method acquires and releases any internal synchronization before returning owned DTOs,
/// so async callers can freely hold `Arc<dyn SessionStoragePort>` across `.await` points without
/// ever holding a lock or SQLite transaction across an `.await`.
pub trait SessionStoragePort: Send + Sync {
    /// Immutable/current metadata of this session.
    fn metadata(&self) -> SessionMetadata;

    /// Declares whether `ultron-durable` commits should be embedded in `ultron.module/durable` or routed externally.
    fn durable_backing_mode(&self) -> DurableBackingMode;

    /// Monotonic session clock (milliseconds since epoch).
    fn now_ms(&self) -> i64;

    /// Next monotonic UUIDv7 entry/operation identifier.
    fn next_id(&self) -> String;

    /// Follower UUIDv7 anchored at exact timestamp `at_ms`.
    fn uuidv7(&self, at_ms: i64) -> String;

    /// Atomically validate and commit `writes` in one transaction.
    ///
    /// Empty `writes` commits nothing and returns a zero-length receipt.
    fn commit(&self, writes: &[StorageWriteOp]) -> PortResult<CommitReceipt>;

    /// Atomically read `branch`'s current tip, mint an entry id, insert the entry with `fields`
    /// (`type` first), advance `BRANCH_TIP[branch]`, and apply `extra_writes` in one transaction.
    ///
    /// Prevents TOCTOU races between reading `branch_tip` and committing a child entry.
    fn append_branch_entry(
        &self,
        branch: &str,
        fields: Map<String, Value>,
        extra_writes: &[StorageWriteOp],
    ) -> PortResult<(String, CommitReceipt)>;

    /// Fetch one entry by id.
    fn entry(&self, id: &str) -> PortResult<Option<Value>>;

    /// Fetch every entry in commit sequence order.
    fn entries(&self) -> PortResult<Vec<Value>>;

    /// Number of committed entries (for incremental announcement without cloning the full log).
    fn entry_count(&self) -> PortResult<usize>;

    /// Current tip of `branch`: `None` if branch is unknown, `Some(None)` if empty, `Some(Some(id))` if non-empty.
    fn branch_tip(&self, branch: &str) -> PortResult<Option<Option<String>>>;

    /// Entries from root to `branch`'s tip, oldest first.
    fn branch_entries(&self, branch: &str) -> PortResult<Vec<Value>>;

    /// Entries from root to arbitrary `tip` entry id, oldest first (empty for `None`).
    fn branch_path(&self, tip: Option<&str>) -> PortResult<Vec<Value>>;

    /// Bounded walk over ancestry starting at `query.start`.
    fn scan_branch(&self, query: &BranchScanQuery) -> PortResult<Vec<Value>>;

    /// Read one namespaced scalar value.
    fn value(&self, namespace: &str, key: &str) -> PortResult<Option<Value>>;

    /// Scan all scalar values in `namespace` whose key starts with `prefix`, ordered by key code points.
    fn scan_values(&self, namespace: &str, prefix: &str) -> PortResult<Vec<StoredScalar>>;

    /// Read items of a namespaced list in append order (`limit: None` returns the whole list).
    fn read_list(&self, namespace: &str, key: &str, limit: Option<usize>) -> PortResult<Vec<StoredListItem>>;

    /// All usage rows in commit sequence order.
    fn usage_rows(&self) -> PortResult<Vec<Value>>;

    /// Materialized `{ messageCount, usage }` statistics (including legacy v3 imported usage where applicable).
    fn stats(&self) -> PortResult<Value>;

    /// Fence all future mutations on this handle (successor worker hand-over or session close).
    fn hand_over(&self);

    /// Whether this handle has been closed / handed over.
    fn is_handed_over(&self) -> bool;

    // -- Non-generic convenience helpers (all object-safe) --

    fn session_id(&self) -> String {
        self.metadata().id
    }

    fn session_name(&self) -> PortResult<Option<String>> {
        Ok(self
            .value(ns::SESSION_NAME, "")?
            .and_then(|v| v.as_str().map(str::to_string)))
    }

    fn set_session_name(&self, name: Option<&str>) -> PortResult<()> {
        let write = match name {
            Some(name) => StorageWriteOp::set_value(ns::SESSION_NAME, "", Value::String(name.to_string())),
            None => StorageWriteOp::delete_value(ns::SESSION_NAME, ""),
        };
        self.commit(&[write]).map(|_| ())
    }

    fn entry_label(&self, target: &str) -> PortResult<Option<String>> {
        Ok(self
            .value(ns::ENTRY_LABEL, target)?
            .and_then(|v| v.as_str().map(str::to_string)))
    }

    fn set_entry_label(&self, target: &str, label: Option<&str>) -> PortResult<()> {
        let write = match label {
            Some(label) => StorageWriteOp::set_value(ns::ENTRY_LABEL, target, Value::String(label.to_string())),
            None => StorageWriteOp::delete_value(ns::ENTRY_LABEL, target),
        };
        self.commit(&[write]).map(|_| ())
    }

    fn append_message(&self, branch: &str, message: Value) -> PortResult<String> {
        let mut fields = Map::new();
        fields.insert("type".into(), "message".into());
        fields.insert("message".into(), message);
        self.append_branch_entry(branch, fields, &[]).map(|(id, _)| id)
    }

    fn append_custom(&self, branch: &str, custom_type: &str, data: Option<Value>) -> PortResult<String> {
        let mut fields = Map::new();
        fields.insert("type".into(), "custom".into());
        fields.insert("customType".into(), custom_type.into());
        if let Some(data) = data {
            fields.insert("data".into(), data);
        }
        self.append_branch_entry(branch, fields, &[]).map(|(id, _)| id)
    }
}

/// Shared handle used by `Core`, `SessionValues`, `TurnCheckpoints`, `SessionStats`, and `DurableChildren`.
pub type SharedSessionStorage = Arc<dyn SessionStoragePort>;

/// Multi-session locator passed to [`SessionRepositoryPort`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionLocator {
    ById(String),
    ByMetadata(SessionMetadata),
    ByBackingPath(String),
}

/// Summary row returned by [`SessionRepositoryPort::list`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub metadata: SessionMetadata,
    pub name: Option<String>,
    pub message_count: usize,
    pub first_message: Option<String>,
    pub all_messages_text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionForkOptions {
    /// Copy every entry and branch tip (resetting transient op/pending/result state).
    Tree,
    /// Copy one branch path up to `entry_id` (default: branch tip), excluding the entry when `before` is true.
    Branch {
        branch: String,
        entry_id: Option<String>,
        any_tree_entry: bool,
        before: bool,
    },
}

/// Object-safe repository port for multi-session lifecycle (`create`, `open`, `list`, `find`, `fork`, `delete`).
///
/// Kept separate from [`SessionStoragePort`] so per-session runtimes and Roam workers without directory
/// discovery never carry filesystem or repository assumptions.
pub trait SessionRepositoryPort: Send + Sync {
    fn create(&self, cwd: &str, id: Option<&str>, parent_session_id: Option<&str>) -> PortResult<SharedSessionStorage>;

    fn open(&self, locator: &SessionLocator) -> PortResult<SharedSessionStorage>;

    fn list(&self, cwd: Option<&str>) -> PortResult<Vec<SessionSummary>>;

    fn find(&self, id: &str) -> PortResult<Option<SessionMetadata>>;

    fn fork(
        &self,
        source: &SessionLocator,
        options: &SessionForkOptions,
        new_id: Option<&str>,
    ) -> PortResult<SharedSessionStorage>;

    fn delete(&self, locator: &SessionLocator) -> PortResult<()>;
}
