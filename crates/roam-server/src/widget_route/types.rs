use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;

pub const WIDGET_BYTES_MAX: usize = 2 * 1024 * 1024;
pub const STATE_BYTES_MAX: usize = 1024 * 1024;
pub const STATE_OPS_MAX: usize = 4_096;
pub const SEND_MAX: usize = 64 * 1024;
pub const PRESENCE_MAX: usize = 4 * 1024;
pub const PRESENCE_MS: u64 = 100;
pub const ERROR_MAX: usize = 2_000;
pub const ERRORS_MAX: usize = 20;
pub const RUN_CODE_MAX: usize = 256 * 1024;
pub const RUN_VALUE_MAX: usize = 1024 * 1024;
pub const DEFAULT_TOKEN_TTL_MS: u64 = 60_000;
pub const DEFAULT_PRESENCE_TTL_MS: u64 = 30_000;
pub const BRIDGE_CHANNEL: &str = "pi.html-widgets";
pub const STATE_GLOBAL: &str = "__piWidgetState";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetVersionRecord {
    pub version: u64,
    pub sha256: String,
    pub written_at_ms: u64,
    pub html: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetVersionSummary {
    pub version: u64,
    pub sha256: String,
    pub written_at_ms: u64,
    pub bytes: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetSummary {
    pub widget_id: String,
    pub title: String,
    pub latest_version: u64,
    pub versions: Vec<WidgetVersionSummary>,
    pub revision: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetState {
    pub value: BTreeMap<String, Value>,
    pub revision: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum StateDeltaOp {
    Set { key: String, value: Value },
    Delete { key: String },
    Merge { values: BTreeMap<String, Value> },
    Increment { key: String, delta: f64 },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetPresenceEntry {
    pub frame: String,
    pub principal: String,
    pub name: String,
    pub since: u64,
    pub updated_at_ms: u64,
    pub visible: bool,
    pub value: Value,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenFrameRecord {
    pub frame_id: String,
    pub widget_id: String,
    pub version: u64,
    pub principal: String,
    pub name: String,
    pub opened_at_ms: u64,
    pub width: u32,
    pub height: u32,
    pub visible: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WidgetErrorKind {
    Console,
    Uncaught,
    Blocked,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetErrorReport {
    pub kind: WidgetErrorKind,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredWidgetError {
    pub kind: WidgetErrorKind,
    pub text: String,
    pub reported_by: String,
    pub count: u64,
    pub first_seen_ms: u64,
    pub last_seen_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetSendRecord {
    pub id: String,
    pub frame_id: String,
    pub principal: String,
    pub json: String,
    pub sent_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingAsk {
    pub id: String,
    pub frame_id: String,
    pub code: String,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AskAnswer {
    pub id: String,
    pub ok: bool,
    pub json: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssuedLoadToken {
    pub token: String,
    pub widget_id: String,
    pub version: u64,
    pub principal: String,
    pub framer_origin: Option<String>,
    pub load_url: String,
    pub issued_at_ms: u64,
    pub expires_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WidgetRouteError {
    Forbidden(String),
    NotFound(String),
    BadRequest(String),
    PayloadTooLarge(String),
    Internal(String),
}

impl WidgetRouteError {
    pub fn status_code(&self) -> u16 {
        match self {
            Self::Forbidden(_) => 403,
            Self::NotFound(_) => 404,
            Self::BadRequest(_) => 400,
            Self::PayloadTooLarge(_) => 413,
            Self::Internal(_) => 500,
        }
    }
}

impl fmt::Display for WidgetRouteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Forbidden(msg)
            | Self::NotFound(msg)
            | Self::BadRequest(msg)
            | Self::PayloadTooLarge(msg)
            | Self::Internal(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for WidgetRouteError {}
