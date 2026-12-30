//! Session storage port boundary for `session-core`.
//!
//! Re-exports the frozen `roam_core::ports::session_storage` contract and supplies:
//! - [`journal_adapter`]: the default `session-journal` / `session-file` adapter;
//! - [`memory_adapter`]: an in-memory `SessionStoragePort` and `SessionRepositoryPort` without filesystem I/O;
//! - [`helpers`]: port-based helpers for checkpoints, usage ledger, session naming, and usage totals;
//! - [`run`]: the format-4 harness operation journal over `&dyn SessionStoragePort`.

use serde_json::Value;
use std::sync::Arc;

pub mod helpers;
pub mod journal_adapter;
pub mod memory_adapter;
pub mod run;

pub use roam_core::ports::session_storage::{
    BranchScanQuery, CommitReceipt, DurableBackingMode, MAIN_BRANCH, PortResult, SessionForkOptions, SessionLocator,
    SessionMetadata, SessionRepositoryPort, SessionStoragePort, SessionSummary, SharedSessionStorage, StoragePortError,
    StorageWriteOp, StoredListItem, StoredScalar,
};

pub const MAIN_LANE: &str = MAIN_BRANCH;

/// Well-known session value namespaces and versioned document descriptors.
pub mod ns {
    pub use roam_core::ports::session_storage::ns::*;

    /// A versioned Ultron document stored at `namespace`/`key` whose `version_field` names its format.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Document {
        pub namespace: &'static str,
        pub key: &'static str,
        pub version_field: &'static str,
    }

    impl Document {
        const fn root(namespace: &'static str) -> Document {
            Document {
                namespace,
                key: "root",
                version_field: "version",
            }
        }

        const fn local(key: &'static str) -> Document {
            Document {
                namespace: LOCAL,
                key,
                version_field: "formatVersion",
            }
        }

        pub fn address(&self) -> String {
            format!("{}/{}", self.namespace, self.key)
        }
    }

    pub const TASKS_ROOT: Document = Document::root(TASKS);
    pub const DEFINITIONS_ROOT: Document = Document::root(DEFINITIONS);
    pub const USAGE_ROOT: Document = Document::root(USAGE);
    pub const MEMORY_ROOT: Document = Document::root(MEMORY_STATE);
    pub const REFINEMENTS: Document = Document::local("ultron.refinements");
    pub const EXPERIMENTS: Document = Document::local("ultron.experiments");
    pub const ARTIFACT_REFS: Document = Document::local("ultron.artifact-refs");

    pub const VERSIONED: [Document; 7] = [
        TASKS_ROOT,
        DEFINITIONS_ROOT,
        USAGE_ROOT,
        MEMORY_ROOT,
        REFINEMENTS,
        EXPERIMENTS,
        ARTIFACT_REFS,
    ];

    pub fn module_version_field(key: &str) -> &'static str {
        if key == "skills" { "format" } else { "version" }
    }
}

pub use helpers::{checkpoints, ledger, names, usage};
pub use journal_adapter::context;
pub use journal_adapter::{JournalSessionRepositoryAdapter, JournalSessionStorageAdapter, PiSessionView};
pub use memory_adapter::{MemorySessionRepository, MemorySessionStorage};

/// Shared repository handle (`Option<SharedSessionRepository>` on `Core`).
pub type SharedSessionRepository = Arc<dyn SessionRepositoryPort>;

const MESSAGE_ENTRY_TYPE: &str = "message";
const PENDING_STOP_REASON: &str = "pending";
const ASSISTANT_MESSAGE_ROLE: &str = "assistant";

/// Returns true when `op` attempts to persist a pending assistant message.
pub fn is_pending_assistant_write(op: &StorageWriteOp) -> bool {
    let StorageWriteOp::InsertEntry(entry) = op else {
        return false;
    };
    if entry.get("type").and_then(Value::as_str) != Some(MESSAGE_ENTRY_TYPE) {
        return false;
    }
    let Some(message) = entry.get("message") else {
        return false;
    };
    let role = message.get("role").and_then(Value::as_str);
    let stop_reason = message.get("stopReason").and_then(Value::as_str);
    role == Some(ASSISTANT_MESSAGE_ROLE) && stop_reason == Some(PENDING_STOP_REASON)
}

/// Converts a storage handle (or legacy journal session wrapper) into a [`SharedSessionStorage`].
pub trait IntoSharedSessionStorage {
    fn into_shared_storage(self) -> SharedSessionStorage;
}

impl IntoSharedSessionStorage for SharedSessionStorage {
    fn into_shared_storage(self) -> SharedSessionStorage {
        self
    }
}

impl IntoSharedSessionStorage for Arc<MemorySessionStorage> {
    fn into_shared_storage(self) -> SharedSessionStorage {
        self
    }
}

impl IntoSharedSessionStorage for Arc<JournalSessionStorageAdapter> {
    fn into_shared_storage(self) -> SharedSessionStorage {
        self
    }
}

/// Borrows any storage handle (or mutable legacy journal session) as `&dyn SessionStoragePort`.
pub trait SessionStorageAccess {
    fn with_storage<R>(&mut self, f: impl FnOnce(&dyn SessionStoragePort) -> R) -> R;
}

impl SessionStorageAccess for SharedSessionStorage {
    fn with_storage<R>(&mut self, f: impl FnOnce(&dyn SessionStoragePort) -> R) -> R {
        f(self.as_ref())
    }
}

impl SessionStorageAccess for &dyn SessionStoragePort {
    fn with_storage<R>(&mut self, f: impl FnOnce(&dyn SessionStoragePort) -> R) -> R {
        f(*self)
    }
}

impl SessionStorageAccess for MemorySessionStorage {
    fn with_storage<R>(&mut self, f: impl FnOnce(&dyn SessionStoragePort) -> R) -> R {
        f(self)
    }
}

impl SessionStorageAccess for JournalSessionStorageAdapter {
    fn with_storage<R>(&mut self, f: impl FnOnce(&dyn SessionStoragePort) -> R) -> R {
        f(self)
    }
}
