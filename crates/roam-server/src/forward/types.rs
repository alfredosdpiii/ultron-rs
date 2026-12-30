//! Core data shapes, target validation, and error types for scoped port forwards.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::net::IpAddr;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForwardVisibility {
    Private,
    Public,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForwardState {
    Active,
    Withdrawn,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortForward {
    pub id: String,
    pub owner_id: String,
    pub machine_id: String,
    pub target_host: String,
    pub target_port: u16,
    pub public_addr: String,
    pub visibility: ForwardVisibility,
    pub carrier_id: String,
    pub state: ForwardState,
    pub grant_epoch: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub public_exposure_confirmed: bool,
}

impl PortForward {
    pub fn private_url(&self) -> String {
        format!("http://{}", self.public_addr)
    }

    pub fn public_url(&self) -> Option<String> {
        if self.visibility == ForwardVisibility::Public && self.state == ForwardState::Active {
            Some(format!("http://{}", self.public_addr))
        } else {
            None
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenForwardRequest {
    pub owner_id: String,
    pub machine_id: String,
    pub target_host: String,
    pub target_port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_public_addr: Option<String>,
    #[serde(default = "default_private")]
    pub visibility: ForwardVisibility,
    #[serde(default)]
    pub public_exposure_confirmed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carrier_id: Option<String>,
}

fn default_private() -> ForwardVisibility {
    ForwardVisibility::Private
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForwardError {
    InvalidTarget { reason: String },
    AddressCollision { public_addr: String, existing_id: String },
    CarrierUnavailable { carrier_id: String, reason: String },
    ForwardNotFound { forward_id: String },
    ForwardWithdrawn { forward_id: String },
    PublicConfirmationRequired,
    Unauthorized { reason: String },
    Forbidden { reason: String },
    OwnerRemoved { owner_id: String },
    ShuttingDown,
    ProxyFailed { reason: String },
    UpstreamUnavailable { reason: String },
}

impl ForwardError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidTarget { .. } => "invalid_target",
            Self::AddressCollision { .. } => "address_collision",
            Self::CarrierUnavailable { .. } => "carrier_unavailable",
            Self::ForwardNotFound { .. } => "forward_not_found",
            Self::ForwardWithdrawn { .. } => "forward_withdrawn",
            Self::PublicConfirmationRequired => "public_confirmation_required",
            Self::Unauthorized { .. } => "unauthorized",
            Self::Forbidden { .. } => "forbidden",
            Self::OwnerRemoved { .. } => "owner_removed",
            Self::ShuttingDown => "shutting_down",
            Self::ProxyFailed { .. } => "proxy_failed",
            Self::UpstreamUnavailable { .. } => "upstream_unavailable",
        }
    }

    pub fn http_status(&self) -> u16 {
        match self {
            Self::InvalidTarget { .. } | Self::PublicConfirmationRequired => 400,
            Self::Unauthorized { .. } => 401,
            Self::Forbidden { .. } | Self::OwnerRemoved { .. } => 403,
            Self::ForwardNotFound { .. } => 404,
            Self::AddressCollision { .. } => 409,
            Self::ForwardWithdrawn { .. } => 410,
            Self::UpstreamUnavailable { .. } | Self::ProxyFailed { .. } => 502,
            Self::CarrierUnavailable { .. } | Self::ShuttingDown => 503,
        }
    }
}

impl fmt::Display for ForwardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTarget { reason } => write!(f, "invalid forward target: {reason}"),
            Self::AddressCollision {
                public_addr,
                existing_id,
            } => write!(
                f,
                "public address `{public_addr}` already bound by forward `{existing_id}`"
            ),
            Self::CarrierUnavailable { carrier_id, reason } => {
                write!(f, "port carrier `{carrier_id}` unavailable: {reason}")
            }
            Self::ForwardNotFound { forward_id } => write!(f, "port forward `{forward_id}` not found"),
            Self::ForwardWithdrawn { forward_id } => write!(f, "port forward `{forward_id}` has been withdrawn"),
            Self::PublicConfirmationRequired => {
                f.write_str("public port exposure requires explicit public_exposure_confirmed=true")
            }
            Self::Unauthorized { reason } => write!(f, "unauthorized forward access: {reason}"),
            Self::Forbidden { reason } => write!(f, "forbidden forward access: {reason}"),
            Self::OwnerRemoved { owner_id } => write!(f, "forward owner `{owner_id}` has been removed"),
            Self::ShuttingDown => f.write_str("port forward manager is shutting down"),
            Self::ProxyFailed { reason } => write!(f, "forward proxy failed: {reason}"),
            Self::UpstreamUnavailable { reason } => write!(f, "forward upstream unavailable: {reason}"),
        }
    }
}

impl std::error::Error for ForwardError {}

pub const MAX_FORWARD_NAME_LEN: usize = 40;

fn has_forbidden_host_chars(host: &str) -> bool {
    host.contains("://")
        || host.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
        || host.chars().any(|c| matches!(c, '/' | '?' | '#' | '@'))
}

fn is_valid_hostname_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

pub fn validate_target(host: &str, port: u16) -> Result<String, ForwardError> {
    if port == 0 {
        return Err(ForwardError::InvalidTarget {
            reason: "target port must be between 1 and 65535".to_owned(),
        });
    }
    let trimmed = host.trim();
    if trimmed.is_empty() || trimmed.len() > 253 {
        return Err(ForwardError::InvalidTarget {
            reason: "target host must be between 1 and 253 characters".to_owned(),
        });
    }
    if has_forbidden_host_chars(trimmed) {
        return Err(ForwardError::InvalidTarget {
            reason: format!("target host `{trimmed}` contains invalid URI or control characters"),
        });
    }
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    if unbracketed.parse::<IpAddr>().is_ok() {
        return Ok(unbracketed.to_owned());
    }
    if trimmed.contains(':') || !trimmed.split('.').all(is_valid_hostname_label) {
        return Err(ForwardError::InvalidTarget {
            reason: format!("target host `{trimmed}` is not a valid hostname or IP address"),
        });
    }
    Ok(trimmed.to_ascii_lowercase())
}

pub fn validate_forward_name(name: Option<&str>) -> Result<Option<String>, ForwardError> {
    let Some(raw) = name else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > MAX_FORWARD_NAME_LEN {
        return Err(ForwardError::InvalidTarget {
            reason: format!("forward name exceeds {MAX_FORWARD_NAME_LEN} characters"),
        });
    }
    if trimmed.chars().any(char::is_control) {
        return Err(ForwardError::InvalidTarget {
            reason: "forward name must not contain control characters".to_owned(),
        });
    }
    Ok(Some(trimmed.to_owned()))
}

pub fn normalize_public_addr(raw: &str) -> Result<String, ForwardError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains("://")
        || trimmed.contains('/')
        || trimmed.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(ForwardError::InvalidTarget {
            reason: format!("invalid public address `{raw}`"),
        });
    }
    Ok(trimmed.to_ascii_lowercase())
}
