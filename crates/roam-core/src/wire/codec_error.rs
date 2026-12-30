use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;

pub const PROTOCOL_VERSION: u32 = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChordErrorCode {
    Invalid,
    ContractMismatch,
    Forbidden,
    Gone,
    NotReady,
    Released,
    TooLarge,
    Unavailable,
    Aborted,
}

impl ChordErrorCode {
    pub const ALL: [Self; 9] = [
        Self::Invalid,
        Self::ContractMismatch,
        Self::Forbidden,
        Self::Gone,
        Self::NotReady,
        Self::Released,
        Self::TooLarge,
        Self::Unavailable,
        Self::Aborted,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Invalid => "invalid",
            Self::ContractMismatch => "contract_mismatch",
            Self::Forbidden => "forbidden",
            Self::Gone => "gone",
            Self::NotReady => "not_ready",
            Self::Released => "released",
            Self::TooLarge => "too_large",
            Self::Unavailable => "unavailable",
            Self::Aborted => "aborted",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "invalid" => Some(Self::Invalid),
            "contract_mismatch" => Some(Self::ContractMismatch),
            "forbidden" => Some(Self::Forbidden),
            "gone" => Some(Self::Gone),
            "not_ready" => Some(Self::NotReady),
            "released" => Some(Self::Released),
            "too_large" => Some(Self::TooLarge),
            "unavailable" => Some(Self::Unavailable),
            "aborted" => Some(Self::Aborted),
            _ => None,
        }
    }

    pub const fn requires_reason(self) -> bool {
        matches!(self, Self::Invalid)
    }

    pub const fn allowed_reasons(self) -> &'static [ChordErrorReason] {
        match self {
            Self::Invalid => &[
                ChordErrorReason::Args,
                ChordErrorReason::Params,
                ChordErrorReason::Member,
                ChordErrorReason::HostAddress,
                ChordErrorReason::Reentrant,
                ChordErrorReason::ReadAfterBulk,
                ChordErrorReason::Cycle,
            ],
            Self::ContractMismatch => &[ChordErrorReason::Updating],
            Self::Forbidden => &[ChordErrorReason::Revoked],
            Self::Gone | Self::NotReady | Self::Aborted => &[],
            Self::Released => &[
                ChordErrorReason::Ended,
                ChordErrorReason::Closed,
                ChordErrorReason::Settled,
                ChordErrorReason::Version,
                ChordErrorReason::Discarded,
            ],
            Self::TooLarge => &[ChordErrorReason::Part],
            Self::Unavailable => &[
                ChordErrorReason::Locked,
                ChordErrorReason::ParkTimeout,
                ChordErrorReason::Busy,
                ChordErrorReason::StorageFailed,
                ChordErrorReason::Undeclared,
                ChordErrorReason::Version,
                ChordErrorReason::ReloadCycle,
            ],
        }
    }

    pub fn accepts_reason(self, reason: Option<ChordErrorReason>) -> bool {
        match reason {
            None => !self.requires_reason(),
            Some(r) => self.allowed_reasons().contains(&r),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChordErrorReason {
    Args,
    Params,
    Member,
    HostAddress,
    Reentrant,
    ReadAfterBulk,
    Cycle,
    Updating,
    Revoked,
    Ended,
    Closed,
    Settled,
    Version,
    Discarded,
    Part,
    Locked,
    ParkTimeout,
    Busy,
    StorageFailed,
    Undeclared,
    ReloadCycle,
}

impl ChordErrorReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Args => "args",
            Self::Params => "params",
            Self::Member => "member",
            Self::HostAddress => "host_address",
            Self::Reentrant => "reentrant",
            Self::ReadAfterBulk => "read_after_bulk",
            Self::Cycle => "cycle",
            Self::Updating => "updating",
            Self::Revoked => "revoked",
            Self::Ended => "ended",
            Self::Closed => "closed",
            Self::Settled => "settled",
            Self::Version => "version",
            Self::Discarded => "discarded",
            Self::Part => "part",
            Self::Locked => "locked",
            Self::ParkTimeout => "park_timeout",
            Self::Busy => "busy",
            Self::StorageFailed => "storage_failed",
            Self::Undeclared => "undeclared",
            Self::ReloadCycle => "reload_cycle",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "args" => Some(Self::Args),
            "params" => Some(Self::Params),
            "member" => Some(Self::Member),
            "host_address" => Some(Self::HostAddress),
            "reentrant" => Some(Self::Reentrant),
            "read_after_bulk" => Some(Self::ReadAfterBulk),
            "cycle" => Some(Self::Cycle),
            "updating" => Some(Self::Updating),
            "revoked" => Some(Self::Revoked),
            "ended" => Some(Self::Ended),
            "closed" => Some(Self::Closed),
            "settled" => Some(Self::Settled),
            "version" => Some(Self::Version),
            "discarded" => Some(Self::Discarded),
            "part" => Some(Self::Part),
            "locked" => Some(Self::Locked),
            "park_timeout" => Some(Self::ParkTimeout),
            "busy" => Some(Self::Busy),
            "storage_failed" => Some(Self::StorageFailed),
            "undeclared" => Some(Self::Undeclared),
            "reload_cycle" => Some(Self::ReloadCycle),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CauseKind {
    Transient,
    Broken,
    Waiting,
    Denied,
}

impl CauseKind {
    pub const fn to_byte(self) -> u8 {
        match self {
            Self::Transient => 0,
            Self::Broken => 1,
            Self::Waiting => 2,
            Self::Denied => 3,
        }
    }

    pub const fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Transient),
            1 => Some(Self::Broken),
            2 => Some(Self::Waiting),
            3 => Some(Self::Denied),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChordError {
    pub code: ChordErrorCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<ChordErrorReason>,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

impl ChordError {
    pub fn new(
        code: ChordErrorCode,
        reason: Option<ChordErrorReason>,
        message: impl Into<String>,
    ) -> Result<Self, WireCodecError> {
        if !code.accepts_reason(reason) {
            return Err(WireCodecError::new(
                ChordErrorCode::Invalid,
                Some(ChordErrorReason::Args),
                "invalid_error_pairing",
                format!(
                    "chord error code '{}' does not accept reason {:?}",
                    code.as_str(),
                    reason.map(ChordErrorReason::as_str)
                ),
            ));
        }
        Ok(Self {
            code,
            reason,
            message: message.into(),
            details: None,
        })
    }

    pub fn validate(&self) -> Result<(), WireCodecError> {
        if !self.code.accepts_reason(self.reason) {
            return Err(WireCodecError::new(
                ChordErrorCode::Invalid,
                Some(ChordErrorReason::Args),
                "invalid_error_pairing",
                format!(
                    "chord error code '{}' does not accept reason {:?}",
                    self.code.as_str(),
                    self.reason.map(ChordErrorReason::as_str)
                ),
            ));
        }
        Ok(())
    }
}

impl fmt::Display for ChordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.reason {
            Some(reason) => write!(f, "{}/{}: {}", self.code.as_str(), reason.as_str(), self.message),
            None => write!(f, "{}: {}", self.code.as_str(), self.message),
        }
    }
}

impl std::error::Error for ChordError {}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WireError {
    Chord {
        error: ChordError,
    },
    Plugin {
        code: String,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        details: Option<Value>,
    },
}

impl WireError {
    pub fn validate(&self) -> Result<(), WireCodecError> {
        match self {
            Self::Chord { error } => error.validate(),
            Self::Plugin { .. } => Ok(()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireCodecError {
    pub code: ChordErrorCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<ChordErrorReason>,
    pub kind: String,
    pub message: String,
}

impl WireCodecError {
    pub fn new(
        code: ChordErrorCode,
        reason: Option<ChordErrorReason>,
        kind: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            code,
            reason,
            kind: kind.into(),
            message: message.into(),
        }
    }

    pub fn invalid_args(kind: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(ChordErrorCode::Invalid, Some(ChordErrorReason::Args), kind, message)
    }

    pub fn unsupported_version(expected: u32, found: u64) -> Self {
        Self::new(
            ChordErrorCode::ContractMismatch,
            None,
            "unsupported_protocol_version",
            format!("unsupported Chord protocol version: expected {expected}, got {found}"),
        )
    }

    pub fn too_large(kind: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(ChordErrorCode::TooLarge, Some(ChordErrorReason::Part), kind, message)
    }
}

impl fmt::Display for WireCodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.reason {
            Some(reason) => write!(
                f,
                "{}/{} ({}): {}",
                self.code.as_str(),
                reason.as_str(),
                self.kind,
                self.message
            ),
            None => write!(f, "{} ({}): {}", self.code.as_str(), self.kind, self.message),
        }
    }
}

impl std::error::Error for WireCodecError {}
