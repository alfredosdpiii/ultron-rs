use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;

pub const SEARCH_INDEX_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_SEARCH_LIMIT: usize = 20;
pub const MAX_SEARCH_LIMIT: usize = 100;
pub const DEFAULT_SNIPPET_CHARS: usize = 180;

#[derive(Debug)]
pub enum SearchIndexError {
    Io(String),
    Sqlite(String),
    InvalidQuery(String),
    InvalidCursor(String),
    SchemaMismatch { found: String, expected: u32 },
    Corrupt(String),
    LockPoisoned,
}

impl fmt::Display for SearchIndexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "search index io error: {msg}"),
            Self::Sqlite(msg) => write!(f, "search index sqlite error: {msg}"),
            Self::InvalidQuery(msg) => write!(f, "invalid search query: {msg}"),
            Self::InvalidCursor(msg) => write!(f, "invalid search cursor: {msg}"),
            Self::SchemaMismatch { found, expected } => {
                write!(f, "search index schema mismatch: found {found}, expected {expected}")
            }
            Self::Corrupt(msg) => write!(f, "search index corrupt: {msg}"),
            Self::LockPoisoned => write!(f, "search index lock poisoned"),
        }
    }
}

impl std::error::Error for SearchIndexError {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexableEntry {
    pub session_id: String,
    pub seq: u64,
    pub entry_id: String,
    pub branch_id: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_id: Option<String>,
    pub content: String,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchInfo {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_branch_id: Option<String>,
    pub fork_seq: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationSource {
    pub session_id: String,
    pub active_branch_id: String,
    pub branches: Vec<BranchInfo>,
    pub entries: Vec<IndexableEntry>,
    pub deleted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationWatermark {
    pub session_id: String,
    pub last_indexed_seq: u64,
    pub active_branch_id: String,
    pub indexed_count: u64,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SearchQuery {
    pub query: String,
    pub session_filter: Option<BTreeSet<String>>,
    pub branch_id: Option<String>,
    pub include_orphaned_branches: bool,
    pub before_seq: Option<u64>,
    pub limit: usize,
    pub cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub session_id: String,
    pub seq: u64,
    pub entry_id: String,
    pub entry_ref: String,
    pub branch_id: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_id: Option<String>,
    pub snippet: String,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchPage {
    pub hits: Vec<SearchHit>,
    pub total_hits: u64,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub suggestions: Vec<String>,
    pub stale: bool,
    pub schema_version: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchIndexStatus {
    pub db_path: String,
    pub schema_version: u32,
    pub healthy: bool,
    pub needs_rebuild: bool,
    pub conversation_count: u64,
    pub indexed_entries: u64,
    pub watermarks: Vec<ConversationWatermark>,
    pub rebuild_count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepairReport {
    pub rebuilt: bool,
    pub conversations_checked: usize,
    pub entries_indexed: u64,
    pub conversations_purged: usize,
    pub watermarks_advanced: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchCursor {
    pub created_at_ms: u64,
    pub session_id: String,
    pub seq: u64,
}

impl SearchCursor {
    pub fn encode(&self) -> String {
        let raw = format!("{}|{}|{}", self.created_at_ms, self.seq, self.session_id);
        base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, raw.as_bytes())
    }

    pub fn decode(encoded: &str) -> Result<Self, SearchIndexError> {
        let bytes = base64::Engine::decode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, encoded)
            .map_err(|err| SearchIndexError::InvalidCursor(format!("base64 decode failed: {err}")))?;
        let text = String::from_utf8(bytes)
            .map_err(|err| SearchIndexError::InvalidCursor(format!("utf8 decode failed: {err}")))?;
        let mut parts = text.splitn(3, '|');
        let created_raw = parts
            .next()
            .ok_or_else(|| SearchIndexError::InvalidCursor("missing timestamp".to_owned()))?;
        let seq_raw = parts
            .next()
            .ok_or_else(|| SearchIndexError::InvalidCursor("missing seq".to_owned()))?;
        let session_id = parts
            .next()
            .ok_or_else(|| SearchIndexError::InvalidCursor("missing session_id".to_owned()))?;
        if session_id.is_empty() {
            return Err(SearchIndexError::InvalidCursor("empty session_id".to_owned()));
        }
        let created_at_ms = created_raw
            .parse::<u64>()
            .map_err(|err| SearchIndexError::InvalidCursor(format!("invalid timestamp: {err}")))?;
        let seq = seq_raw
            .parse::<u64>()
            .map_err(|err| SearchIndexError::InvalidCursor(format!("invalid seq: {err}")))?;
        Ok(Self {
            created_at_ms,
            session_id: session_id.to_owned(),
            seq,
        })
    }
}

pub fn format_entry_ref(session_id: &str, entry_id: &str) -> String {
    format!("{session_id}:{entry_id}")
}
