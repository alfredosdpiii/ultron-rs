//! Wire and storage types for Things requests (`request-contract.ts`, `request-deadlines.ts`).

use crate::things::requests::rules::RequestRule;
use roam_core::id::{PrincipalId, WorkspaceId};
use roam_core::world::{Party, WorldError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;

/// Default lifetime of an open request: 7 days in milliseconds.
pub const DEFAULT_REQUEST_LIFETIME_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// Validated non-empty identifier for a request.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RequestId(String);

impl RequestId {
    pub fn parse(raw: impl Into<String>) -> Result<Self, RequestError> {
        let s = raw.into();
        if s.is_empty() || s.len() > 128 || s.contains('\0') {
            return Err(RequestError::InvalidArgs("invalid request id".to_owned()));
        }
        Ok(Self(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestStatus {
    Open,
    Resolved,
    Declined,
    Expired,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CloseWhy {
    Withdrawn,
    PlaceGone,
    AskerGone,
    NoAddressees,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestTallyVisibility {
    Hidden,
    Counts,
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestDeliveryStatus {
    Pending,
    Confirmed,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestOrigin {
    pub conversation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestAnswerRecord {
    pub person: PrincipalId,
    pub name: String,
    pub at_ms: i64,
    pub answer: Value,
}

/// Terminal settlement outcome of a request (written at most once: single-settlement invariant).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RequestOutcome {
    Resolved {
        request: RequestId,
        at_ms: i64,
        result: Value,
        answers: Vec<RequestAnswerRecord>,
    },
    Declined {
        request: RequestId,
        at_ms: i64,
        by: PrincipalId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        why: Option<String>,
    },
    Expired {
        request: RequestId,
        at_ms: i64,
        answers: Vec<RequestAnswerRecord>,
    },
    Closed {
        request: RequestId,
        at_ms: i64,
        why: CloseWhy,
    },
}

impl RequestOutcome {
    pub const fn status(&self) -> RequestStatus {
        match self {
            Self::Resolved { .. } => RequestStatus::Resolved,
            Self::Declined { .. } => RequestStatus::Declined,
            Self::Expired { .. } => RequestStatus::Expired,
            Self::Closed { .. } => RequestStatus::Closed,
        }
    }

    pub const fn at_ms(&self) -> i64 {
        match self {
            Self::Resolved { at_ms, .. }
            | Self::Declined { at_ms, .. }
            | Self::Expired { at_ms, .. }
            | Self::Closed { at_ms, .. } => *at_ms,
        }
    }
}

/// Latest response stored for one addressee while the request is open.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AddresseeReply {
    Answer { version: u64, value: Value },
    Decline { why: Option<String> },
}

/// Indexed head deadline of the earliest open request (`request-deadlines.ts`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestDeadline {
    pub request: RequestId,
    pub at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRequestReceipt {
    pub request: RequestId,
    pub status: RequestStatus,
}

/// Snapshot view of a stored request and its current electorate progress.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestView {
    pub request: RequestId,
    pub workspace: WorkspaceId,
    pub session: Option<WorkspaceId>,
    pub request_type: String,
    pub version: u64,
    pub input: Value,
    pub why: String,
    pub by: Party,
    pub rule: RequestRule,
    pub raised_at_ms: i64,
    pub expires_at_ms: i64,
    pub closed_at_ms: i64,
    pub outcome: Option<RequestOutcome>,
    pub addressees: Vec<PrincipalId>,
    pub answered_count: usize,
    pub declined_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestError {
    NotGiven,
    AlreadySettled,
    Expired,
    UnavailableType(String),
    FormSchemaMismatch { request_type: String, version: u64 },
    InvalidArgs(String),
    Forbidden(String),
    World(WorldError),
}

impl fmt::Display for RequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotGiven => f.write_str("things: request not given to caller"),
            Self::AlreadySettled => f.write_str("things: this request is already settled"),
            Self::Expired => f.write_str("things: this request has expired"),
            Self::UnavailableType(t) => write!(f, "things: request type {t} is not available"),
            Self::FormSchemaMismatch { request_type, version } => {
                write!(
                    f,
                    "things: request form {request_type} v{version} schema fingerprint mismatch"
                )
            }
            Self::InvalidArgs(msg) => write!(f, "things: {msg}"),
            Self::Forbidden(msg) => write!(f, "things: {msg}"),
            Self::World(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for RequestError {}
