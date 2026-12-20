use std::fmt;
use std::io;

use ultron_json::{
    expect_object, from_json_str, optional_field, optional_field_or, require_field, JsonDecode,
    JsonDecodeError, JsonEncode, JsonError, JsonMap, JsonValue,
};

/// Exact pointer to a single immutable event in L2.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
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
#[derive(Debug, Clone, PartialEq)]
pub struct NewEvent {
    pub ts_ms: i64,
    pub role: String,
    pub kind: String,
    pub text: String,
    pub meta: JsonMap,
}

/// Immutable event stored verbatim in L2.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub seq: u64,
    pub ts_ms: i64,
    pub role: String,
    pub kind: String,
    pub text: String,
    pub meta: JsonMap,
}

/// L1 directory entry for a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    pub session_id: String,
    pub started_ms: i64,
    pub ended_ms: i64,
    pub event_count: u64,
    pub summary: Option<String>,
}

/// L1 BM25 search hit with a high-scent snippet pointing into L2.
#[derive(Debug, Clone, PartialEq)]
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
#[derive(Debug, Clone, Default, PartialEq, Eq)]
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
#[derive(Debug, Clone, PartialEq)]
pub struct MatchedEvent {
    pub session_id: String,
    pub event: Event,
}

/// Epistemic lifecycle state of an L0 belief/cache entry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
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

impl JsonEncode for BeliefStatus {
    fn to_json(&self) -> JsonValue {
        JsonValue::String(String::from(self.as_str()))
    }
}

impl JsonDecode for BeliefStatus {
    fn from_json(value: &JsonValue) -> std::result::Result<Self, JsonDecodeError> {
        ultron_json::codec::decode_string_enum(
            value,
            "BeliefStatus",
            &[
                ("hypothesis", Self::Hypothesis),
                ("confirmed", Self::Confirmed),
                ("contested", Self::Contested),
                ("falsified", Self::Falsified),
                ("superseded", Self::Superseded),
            ],
        )
    }
}

/// L0 materialized hot-cache entry with provenance pointers into L2 and epistemic status.
#[derive(Debug, Clone, PartialEq)]
pub struct CacheEntry {
    pub key: String,
    pub value: JsonValue,
    pub citations: Vec<EventRef>,
    pub updated_ms: i64,
    pub expires_ms: Option<i64>,
    pub access_count: u64,
    pub status: BeliefStatus,
    pub confidence: f64,
    pub last_confirmed_ms: Option<i64>,
    pub supersedes: Option<EventRef>,
    pub contradicts: Vec<String>,
}

/// Errors produced by `MemoryStore`.
#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Json(JsonError),
    Regex(ultron_regex::RegexError),
    InvalidSessionId(String),
    CorruptLog {
        session_id: String,
        detail: String,
    },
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

impl From<JsonError> for Error {
    fn from(err: JsonError) -> Self {
        Self::Json(err)
    }
}

impl From<ultron_json::JsonParseError> for Error {
    fn from(err: ultron_json::JsonParseError) -> Self {
        Self::Json(JsonError::from(err))
    }
}

impl From<JsonDecodeError> for Error {
    fn from(err: JsonDecodeError) -> Self {
        Self::Json(JsonError::from(err))
    }
}

impl From<ultron_regex::RegexError> for Error {
    fn from(err: ultron_regex::RegexError) -> Self {
        Self::Regex(err)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Decodes a JSON document from raw bytes, rejecting invalid UTF-8 like a strict parser.
pub(crate) fn decode_json_bytes<T: JsonDecode>(bytes: &[u8]) -> Result<T> {
    let text = std::str::from_utf8(bytes).map_err(|err| {
        Error::Json(JsonError::Decode(JsonDecodeError::new(format!("invalid UTF-8: {err}"))))
    })?;
    from_json_str(text).map_err(Error::from)
}

fn encode_vec<T: JsonEncode>(items: &[T]) -> JsonValue {
    JsonValue::Array(items.iter().map(|item| item.to_json()).collect())
}

fn decode_vec<T: JsonDecode>(value: &JsonValue) -> std::result::Result<Vec<T>, JsonDecodeError> {
    let items = value.as_array().ok_or_else(|| {
        JsonDecodeError::new(format!("expected array, got {}", value.kind_name()))
    })?;
    items.iter().map(T::from_json).collect()
}

fn require_vec<T: JsonDecode>(
    object: &JsonMap,
    field: &str,
) -> std::result::Result<Vec<T>, JsonDecodeError> {
    let entry = object
        .get(field)
        .ok_or_else(|| JsonDecodeError::new(format!("missing required field '{field}'")))?;
    decode_vec(entry).map_err(|error| error.at_field(field))
}

fn optional_vec<T: JsonDecode>(
    object: &JsonMap,
    field: &str,
) -> std::result::Result<Vec<T>, JsonDecodeError> {
    match object.get(field) {
        Some(entry) if !entry.is_null() => decode_vec(entry).map_err(|error| error.at_field(field)),
        _ => Ok(Vec::new()),
    }
}

fn encode_opt<T: JsonEncode>(value: &Option<T>) -> JsonValue {
    match value {
        Some(inner) => inner.to_json(),
        None => JsonValue::Null,
    }
}

impl JsonEncode for EventRef {
    fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        object.insert(String::from("session_id"), self.session_id.to_json());
        object.insert(String::from("seq"), self.seq.to_json());
        JsonValue::Object(object)
    }
}

impl JsonDecode for EventRef {
    fn from_json(value: &JsonValue) -> std::result::Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(Self {
            session_id: require_field(object, "session_id")?,
            seq: require_field(object, "seq")?,
        })
    }
}

impl JsonEncode for NewEvent {
    fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        object.insert(String::from("ts_ms"), self.ts_ms.to_json());
        object.insert(String::from("role"), self.role.to_json());
        object.insert(String::from("kind"), self.kind.to_json());
        object.insert(String::from("text"), self.text.to_json());
        object.insert(String::from("meta"), self.meta.to_json());
        JsonValue::Object(object)
    }
}

impl JsonDecode for NewEvent {
    fn from_json(value: &JsonValue) -> std::result::Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(Self {
            ts_ms: require_field(object, "ts_ms")?,
            role: require_field(object, "role")?,
            kind: require_field(object, "kind")?,
            text: require_field(object, "text")?,
            meta: optional_field_or(object, "meta", JsonMap::new())?,
        })
    }
}

impl JsonEncode for Event {
    fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        object.insert(String::from("seq"), self.seq.to_json());
        object.insert(String::from("ts_ms"), self.ts_ms.to_json());
        object.insert(String::from("role"), self.role.to_json());
        object.insert(String::from("kind"), self.kind.to_json());
        object.insert(String::from("text"), self.text.to_json());
        object.insert(String::from("meta"), self.meta.to_json());
        JsonValue::Object(object)
    }
}

impl JsonDecode for Event {
    fn from_json(value: &JsonValue) -> std::result::Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(Self {
            seq: require_field(object, "seq")?,
            ts_ms: require_field(object, "ts_ms")?,
            role: require_field(object, "role")?,
            kind: require_field(object, "kind")?,
            text: require_field(object, "text")?,
            meta: optional_field_or(object, "meta", JsonMap::new())?,
        })
    }
}

impl JsonEncode for SessionSummary {
    fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        object.insert(String::from("session_id"), self.session_id.to_json());
        object.insert(String::from("started_ms"), self.started_ms.to_json());
        object.insert(String::from("ended_ms"), self.ended_ms.to_json());
        object.insert(String::from("event_count"), self.event_count.to_json());
        if let Some(summary) = &self.summary {
            object.insert(String::from("summary"), summary.to_json());
        }
        JsonValue::Object(object)
    }
}

impl JsonDecode for SessionSummary {
    fn from_json(value: &JsonValue) -> std::result::Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(Self {
            session_id: require_field(object, "session_id")?,
            started_ms: require_field(object, "started_ms")?,
            ended_ms: require_field(object, "ended_ms")?,
            event_count: require_field(object, "event_count")?,
            summary: optional_field(object, "summary")?,
        })
    }
}

impl JsonEncode for SearchHit {
    fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        object.insert(String::from("session_id"), self.session_id.to_json());
        object.insert(String::from("seq"), self.seq.to_json());
        object.insert(String::from("ts_ms"), self.ts_ms.to_json());
        object.insert(String::from("role"), self.role.to_json());
        object.insert(String::from("kind"), self.kind.to_json());
        object.insert(String::from("score"), self.score.to_json());
        object.insert(String::from("snippet"), self.snippet.to_json());
        JsonValue::Object(object)
    }
}

impl JsonDecode for SearchHit {
    fn from_json(value: &JsonValue) -> std::result::Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(Self {
            session_id: require_field(object, "session_id")?,
            seq: require_field(object, "seq")?,
            ts_ms: require_field(object, "ts_ms")?,
            role: require_field(object, "role")?,
            kind: require_field(object, "kind")?,
            score: require_field(object, "score")?,
            snippet: require_field(object, "snippet")?,
        })
    }
}

impl JsonEncode for EventFilter {
    fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        object.insert(String::from("session_id"), encode_opt(&self.session_id));
        object.insert(String::from("role"), encode_opt(&self.role));
        object.insert(String::from("kind"), encode_opt(&self.kind));
        object.insert(String::from("contains"), encode_opt(&self.contains));
        object.insert(String::from("regex"), encode_opt(&self.regex));
        object.insert(String::from("from_seq"), encode_opt(&self.from_seq));
        object.insert(String::from("to_seq"), encode_opt(&self.to_seq));
        object.insert(String::from("from_ts_ms"), encode_opt(&self.from_ts_ms));
        object.insert(String::from("to_ts_ms"), encode_opt(&self.to_ts_ms));
        object.insert(String::from("limit"), encode_opt(&self.limit));
        JsonValue::Object(object)
    }
}

impl JsonDecode for EventFilter {
    fn from_json(value: &JsonValue) -> std::result::Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(Self {
            session_id: optional_field(object, "session_id")?,
            role: optional_field(object, "role")?,
            kind: optional_field(object, "kind")?,
            contains: optional_field(object, "contains")?,
            regex: optional_field(object, "regex")?,
            from_seq: optional_field(object, "from_seq")?,
            to_seq: optional_field(object, "to_seq")?,
            from_ts_ms: optional_field(object, "from_ts_ms")?,
            to_ts_ms: optional_field(object, "to_ts_ms")?,
            limit: optional_field(object, "limit")?,
        })
    }
}

impl JsonEncode for MatchedEvent {
    fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        object.insert(String::from("session_id"), self.session_id.to_json());
        object.insert(String::from("event"), self.event.to_json());
        JsonValue::Object(object)
    }
}

impl JsonDecode for MatchedEvent {
    fn from_json(value: &JsonValue) -> std::result::Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(Self {
            session_id: require_field(object, "session_id")?,
            event: require_field(object, "event")?,
        })
    }
}

impl JsonEncode for CacheEntry {
    fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        object.insert(String::from("key"), self.key.to_json());
        object.insert(String::from("value"), self.value.to_json());
        object.insert(String::from("citations"), encode_vec(&self.citations));
        object.insert(String::from("updated_ms"), self.updated_ms.to_json());
        if let Some(deadline) = self.expires_ms {
            object.insert(String::from("expires_ms"), deadline.to_json());
        }
        object.insert(String::from("access_count"), self.access_count.to_json());
        object.insert(String::from("status"), self.status.to_json());
        object.insert(String::from("confidence"), self.confidence.to_json());
        if let Some(confirmed) = self.last_confirmed_ms {
            object.insert(String::from("last_confirmed_ms"), confirmed.to_json());
        }
        if let Some(supersedes) = &self.supersedes {
            object.insert(String::from("supersedes"), supersedes.to_json());
        }
        if !self.contradicts.is_empty() {
            object.insert(String::from("contradicts"), encode_vec(&self.contradicts));
        }
        JsonValue::Object(object)
    }
}

impl JsonDecode for CacheEntry {
    fn from_json(value: &JsonValue) -> std::result::Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(Self {
            key: require_field(object, "key")?,
            value: require_field(object, "value")?,
            citations: require_vec(object, "citations")?,
            updated_ms: require_field(object, "updated_ms")?,
            expires_ms: optional_field(object, "expires_ms")?,
            access_count: optional_field_or(object, "access_count", 0)?,
            status: optional_field_or(object, "status", BeliefStatus::Confirmed)?,
            confidence: optional_field_or(object, "confidence", 1.0)?,
            last_confirmed_ms: optional_field(object, "last_confirmed_ms")?,
            supersedes: optional_field(object, "supersedes")?,
            contradicts: optional_vec(object, "contradicts")?,
        })
    }
}
