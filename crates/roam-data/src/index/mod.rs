//! Disposable FTS5 search index (`server/search.sqlite`) built strictly from committed
//! transcript history with per-conversation watermarks, incremental repair, and atomic rebuild.

mod query;
mod search;
mod store;
mod types;

pub use query::{
    ParsedQuery, QueryTerm, build_extra_tokens, compute_branch_lineage, derive_authorized_suggestions,
    entry_on_lineage, extract_snippet, parse_query,
};
pub use search::full_scan_search;
pub use store::SearchIndexStore;
pub use types::{
    BranchInfo, ConversationSource, ConversationWatermark, DEFAULT_SEARCH_LIMIT, DEFAULT_SNIPPET_CHARS, IndexableEntry,
    MAX_SEARCH_LIMIT, RepairReport, SEARCH_INDEX_SCHEMA_VERSION, SearchCursor, SearchHit, SearchIndexError,
    SearchIndexStatus, SearchPage, SearchQuery, format_entry_ref,
};
