//! First-class `session` workspaces (`PR-33`): domain types, durable SQLite storage,
//! real `SessionAccess` evaluation, lifecycle/worker/queue/apply manager, and HTTP/WS routes.

pub mod access;
pub mod manager;
pub mod routes;
pub mod storage;
pub mod stream_turn;
pub mod types;
pub mod ws;

pub use access::SessionAccessEvaluator;
pub use manager::{SessionWorkspaceDeps, SessionWorkspaceManager};
pub use routes::{
    SESSIONS_ACCESS_PATH, SESSIONS_APPLY_PATH, SESSIONS_ARCHIVE_PATH, SESSIONS_BASE_PATH, SESSIONS_CANCEL_PATH,
    SESSIONS_DEFAULTS_PATH, SESSIONS_FORK_PATH, SESSIONS_HISTORY_PATH, SESSIONS_HOLDS_PATH, SESSIONS_ITEM_PATH,
    SESSIONS_MOVE_PATH, SESSIONS_QUEUE_PATH, SESSIONS_REMOVE_PATH, SESSIONS_RENAME_PATH, SESSIONS_RESTORE_PATH,
    SESSIONS_RESUME_PATH, SESSIONS_SETTINGS_PATH, SESSIONS_SUBMIT_PATH, register_session_routes,
};
pub use storage::SessionStorage;
pub use types::{
    AgentDemand, ApplyCoordinationReport, ConversationView, CreateSessionInput, DEFAULT_HISTORY_PAGE_LIMIT,
    ForkSessionInput, HeldResource, HistoryEntry, HistoryPage, MAX_HISTORY_PAGE_LIMIT, MoveSessionInput, QueuedPrompt,
    RemovalReport, SESSION_THING_KIND, SESSION_WS_SUBPROTOCOL, SessionAccessAction, SessionAccessDecision,
    SessionBranch, SessionDefaults, SessionPlacement, SessionRecord, SessionStatus, SessionWorkspaceError,
    SessionWsEvent, SubmitPromptInput, SubmitReceipt, UpdateSessionSettingsInput,
};
pub use ws::{extract_session_ws_id, handle_session_ws_upgrade};
