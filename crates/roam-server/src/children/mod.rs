//! PR-41 · Scoped child-agent delegation bridge, durable lineage store, tools, and HTTP routes.

pub mod http;
pub mod manager;
pub mod store;
pub mod tools;
pub mod types;

pub use http::{
    CHILDREN_CANCEL_PARENT_PATH, CHILDREN_CANCEL_PATH, CHILDREN_COLLECT_PATH, CHILDREN_LIST_PATH,
    CHILDREN_PROGRESS_BY_ID_PATH, CHILDREN_PROGRESS_PATH, CHILDREN_RECONCILE_PATH, CHILDREN_START_PATH,
    CHILDREN_STATUS_PATH, register_children_routes,
};
pub use manager::ChildDelegationManager;
pub use store::ChildDelegationStore;
pub use tools::{
    CANCEL_SUBAGENT_TOOL, COLLECT_SUBAGENT_TOOL, START_SUBAGENT_TOOL, SUBAGENT_PROGRESS_TOOL, register_subagent_tools,
};
pub use types::{
    CancelChildResponse, CancelParentResponse, ChildDelegationError, ChildHandle, ChildLimits, ChildLineage,
    ChildProgressView, ChildResultRef, ChildState, ChildrenStatusView, ChildrenStoreSnapshot, CollectChildResponse,
    DEFAULT_CHILD_TIMEOUT_MS, DEFAULT_MAX_CONCURRENT_PER_PARENT, DEFAULT_MAX_DEPTH, ReconcileReport, StartChildRequest,
};
