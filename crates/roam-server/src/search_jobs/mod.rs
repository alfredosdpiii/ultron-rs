//! Search indexing jobs, authorized global search, agent-local earlier-message retrieval, and
//! HTTP routes (`/_pi-roam/search/*`, `/_pi-roam/context/*`, mirrored under `/_p4/*`).

mod routes;
mod service;
mod tools;

pub use routes::{
    CONTEXT_READ_PATH, CONTEXT_SEARCH_PATH, SEARCH_QUERY_PATH, SEARCH_REBUILD_PATH, SEARCH_REPAIR_PATH,
    SEARCH_STATUS_PATH, register_search_context_routes,
};
pub use service::{
    ContextReadRequest, ContextReadResponse, ContextSearchHit, ContextSearchRequest, ContextSearchResponse,
    DEFAULT_CONTEXT_SEARCH_LIMIT, GlobalSearchRequest, MAX_CONTEXT_AROUND, MAX_CONTEXT_RANGE_LIMIT,
    MAX_CONTEXT_READ_CHARS, MAX_CONTEXT_READ_ITEMS, MAX_CONTEXT_SEARCH_LIMIT, MAX_CONTEXT_TAIL_COUNT, QuotedMessage,
    SearchJobsService, SearchServiceError,
};
pub use tools::{CONTEXT_READ_MESSAGE_TOOL, CONTEXT_SEARCH_HISTORY_TOOL, register_context_tools};
