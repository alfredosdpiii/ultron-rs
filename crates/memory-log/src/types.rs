use std::fmt;
use std::io;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Exact pointer to a single immutable event in L2.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EventRef {
    pub session_id: String,
    pub seq: u64,
}

impl EventRef {
    #[must_use]
    pub fn new(session_id: impl Into<String>, seq: u64) -> Self {
        Self {
            session_id: session_id.into(),
            seq,
        }
    }
}

/// Input event appended to a session's L2 log; `seq` is assigned by the store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewEvent {
    pub ts_ms: i64,
    pub role: String,
    pub kind: String,
    pub text: String,
    #[serde(default)]
    pub meta: Map<String, Value>,
}

/// Immutable event stored verbatim in L2.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub seq: u64,
    pub ts_ms: i64,
    pub role: String,
    pub kind: String,
    pub text: String,
    #[serde(default)]
    pub meta: Map<String, Value>,
}

/// L1 directory entry for a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub session_id: String,
    pub started_ms: i64,
    pub ended_ms: i64,
    pub event_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// L1 BM25 search hit with a high-scent snippet pointing into L2.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub session_id: String,
    pub seq: u64,
    pub ts_ms: i64,
    pub role: String,
    pub kind: String,
    pub score: f64,
    pub snippet: String,
}

/// Structured filter over L2 events (replaces ad-hoc SQL WHERE clauses).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventFilter {
    pub session_id: Option<String>,
    pub role: Option<String>,
    pub kind: Option<String>,
    pub contains: Option<String>,
    pub regex: Option<String>,
    pub from_seq: Option<u64>,
    pub to_seq: Option<u64>,
    pub from_ts_ms: Option<i64>,
    pub to_ts_ms: Option<i64>,
    pub limit: Option<usize>,
}

/// Event returned from a cross-session filter query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatchedEvent {
    pub session_id: String,
    pub event: Event,
}

/// Epistemic lifecycle state of an L0 belief/cache entry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BeliefStatus {
    Hypothesis,
    #[default]
    Confirmed,
    Contested,
    Falsified,
    Superseded,
}

impl BeliefStatus {
    #[must_use]
    pub fn is_active(self) -> bool {
        matches!(self, Self::Hypothesis | Self::Confirmed | Self::Contested)
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hypothesis => "hypothesis",
            Self::Confirmed => "confirmed",
            Self::Contested => "contested",
            Self::Falsified => "falsified",
            Self::Superseded => "superseded",
        }
    }
}

fn default_confidence() -> f64 {
    1.0
}

/// L0 materialized hot-cache entry with provenance pointers into L2 and epistemic status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CacheEntry {
    pub key: String,
    pub value: Value,
    pub citations: Vec<EventRef>,
    pub updated_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_ms: Option<i64>,
    #[serde(default)]
    pub access_count: u64,
    #[serde(default)]
    pub status: BeliefStatus,
    #[serde(default = "default_confidence")]
    pub confidence: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_confirmed_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<EventRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contradicts: Vec<String>,
}

/// Errors produced by `MemoryStore`.
#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Json(serde_json::Error),
    Regex(regex::Error),
    InvalidSessionId(String),
    CorruptLog { session_id: String, detail: String },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "memory-log io error: {err}"),
            Self::Json(err) => write!(f, "memory-log json error: {err}"),
            Self::Regex(err) => write!(f, "memory-log regex error: {err}"),
            Self::InvalidSessionId(id) => write!(f, "invalid session id: {id:?}"),
            Self::CorruptLog { session_id, detail } => {
                write!(f, "corrupt log for session {session_id:?}: {detail}")
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Json(err) => Some(err),
            Self::Regex(err) => Some(err),
            Self::InvalidSessionId(_) | Self::CorruptLog { .. } => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<serde_json::Error> for Error {
    fn from(err: serde_json::Error) -> Self {
        Self::Json(err)
    }
}

impl From<regex::Error> for Error {
    fn from(err: regex::Error) -> Self {
        Self::Regex(err)
    }
}

pub type Result<T> = std::result::Result<T, Error>;
