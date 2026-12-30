//! Framed NDJSON/JSON-RPC stdio protocol and structured refusal codes for `ThirdPartyNodeHost`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;

pub const MAX_BRIDGE_FRAME_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RefusalCode {
    Disposed,
    Reentrant,
    NonSerializable,
    Cancelled,
    ReservedNamespace,
    UnsupportedModule,
    RegistrationOrder,
    GenerationFenced,
    TxBoundExceeded,
    MalformedFrame,
    Internal,
}

impl RefusalCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disposed => "disposed",
            Self::Reentrant => "reentrant",
            Self::NonSerializable => "non-serializable",
            Self::Cancelled => "cancelled",
            Self::ReservedNamespace => "reserved-namespace",
            Self::UnsupportedModule => "unsupported-module",
            Self::RegistrationOrder => "registration-order",
            Self::GenerationFenced => "generation-fenced",
            Self::TxBoundExceeded => "tx-bound-exceeded",
            Self::MalformedFrame => "malformed-frame",
            Self::Internal => "internal",
        }
    }
}

impl fmt::Display for RefusalCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeError {
    pub code: RefusalCode,
    pub message: String,
}

impl BridgeError {
    pub fn new(code: RefusalCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for BridgeError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BridgeTxId(pub u64);

impl fmt::Display for BridgeTxId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "tx-{}", self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GuestFrame {
    GuestRequest {
        id: String,
        method: String,
        #[serde(default)]
        params: Value,
    },
    GuestResponse {
        id: Option<String>,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<BridgeError>,
    },
    HostRequest {
        id: String,
        method: String,
        #[serde(default)]
        params: Value,
    },
    HostResponse {
        id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<BridgeError>,
    },
}

pub fn encode_ndjson_frame(frame: &GuestFrame) -> Result<String, BridgeError> {
    let mut line = serde_json::to_string(frame)
        .map_err(|err| BridgeError::new(RefusalCode::NonSerializable, format!("encode frame failed: {err}")))?;
    if line.len() > MAX_BRIDGE_FRAME_BYTES {
        return Err(BridgeError::new(
            RefusalCode::MalformedFrame,
            format!("frame exceeds {MAX_BRIDGE_FRAME_BYTES} bytes (got {})", line.len()),
        ));
    }
    line.push('\n');
    Ok(line)
}

pub fn decode_ndjson_frame(line: &str) -> Result<GuestFrame, BridgeError> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Err(BridgeError::new(RefusalCode::MalformedFrame, "empty frame"));
    }
    if trimmed.len() > MAX_BRIDGE_FRAME_BYTES {
        return Err(BridgeError::new(
            RefusalCode::MalformedFrame,
            format!("frame exceeds {MAX_BRIDGE_FRAME_BYTES} bytes (got {})", trimmed.len()),
        ));
    }
    serde_json::from_str::<GuestFrame>(trimmed)
        .map_err(|err| BridgeError::new(RefusalCode::MalformedFrame, format!("invalid NDJSON frame: {err}")))
}
