//! Core data shapes, origins, errors, and constants for MCP server discovery and invocation.

use crate::oauth::scrub_oauth_code;
use roam_core::id::{SecretId, ThingId};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;

pub const DEFAULT_CALL_TIMEOUT_MS: u64 = 5_000;
pub const DEFAULT_SHUTDOWN_WAIT_MS: u64 = 250;
pub const MCP_MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_NAME_PART_LEN: usize = 30;
pub const MAX_SUMMARY_CHARS: usize = 250;

pub const SAFE_STDIO_ENV_KEYS: &[&str] = &["PATH", "HOME", "LANG", "LC_ALL", "LC_CTYPE", "TERM", "TMPDIR", "USER"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpSourceKind {
    MachineGlobalFile,
    ProjectFile,
    ConfiguredThing,
}

impl McpSourceKind {
    pub const fn precedence_rank(self) -> u8 {
        match self {
            Self::MachineGlobalFile => 1,
            Self::ProjectFile => 2,
            Self::ConfiguredThing => 3,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpOrigin {
    pub source_kind: McpSourceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<PathBuf>,
    pub machine_id: String,
    pub trusted: bool,
    pub launch_consent: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shadowed_sources: Vec<McpSourceKind>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum McpTransportConfig {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<PathBuf>,
        #[serde(default)]
        env_allowlist: Vec<String>,
        #[serde(default)]
        extra_env: BTreeMap<String, String>,
    },
    Http {
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        credential_id: Option<String>,
        #[serde(default = "default_true")]
        sse_enabled: bool,
    },
}

fn default_true() -> bool {
    true
}

fn default_call_timeout_ms() -> u64 {
    DEFAULT_CALL_TIMEOUT_MS
}

fn default_machine_id() -> String {
    "local".to_owned()
}

impl McpTransportConfig {
    pub const fn kind_label(&self) -> &'static str {
        match self {
            Self::Stdio { .. } => "stdio",
            Self::Http { sse_enabled: true, .. } => "http_sse",
            Self::Http { sse_enabled: false, .. } => "http",
        }
    }

    pub fn credential_id(&self) -> Option<&str> {
        match self {
            Self::Stdio { .. } => None,
            Self::Http { credential_id, .. } => credential_id.as_deref(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerConfig {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub instructions: String,
    pub transport: McpTransportConfig,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub disabled_tools: BTreeSet<String>,
    #[serde(default = "default_machine_id")]
    pub machine_id: String,
    #[serde(default)]
    pub launch_consent: bool,
    #[serde(default = "default_call_timeout_ms")]
    pub call_timeout_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpResolvedServer {
    pub config: McpServerConfig,
    pub origin: McpOrigin,
    pub namespace: String,
    pub namespace_part: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpCredentialRecord {
    pub credential_id: String,
    pub thing_id: ThingId,
    pub secret_id: SecretId,
    pub expires_at_ms: Option<u64>,
    pub revoked: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolSpec {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_object_schema")]
    pub input_schema: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
}

fn default_object_schema() -> Value {
    serde_json::json!({ "type": "object", "properties": {} })
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpNamedTool {
    pub canonical_name: String,
    pub namespace: String,
    pub member_name: String,
    pub server_id: String,
    pub raw_tool_name: String,
    pub description: String,
    pub input_schema: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
    pub origin: McpOrigin,
    pub config_epoch: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolCallRequest {
    pub tool_name: String,
    #[serde(default = "default_empty_args")]
    pub arguments: Value,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub expected_epoch: Option<u64>,
}

fn default_empty_args() -> Value {
    serde_json::json!({})
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolCallResult {
    pub server_id: String,
    pub raw_tool_name: String,
    pub canonical_name: String,
    pub content: Value,
    pub is_error: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Value>,
    pub config_epoch: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpRefreshReport {
    pub server_id: String,
    pub tool_count: usize,
    pub schema_hash: String,
    pub schema_changed: bool,
    pub tools: Vec<McpNamedTool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerSummary {
    pub id: String,
    pub name: String,
    pub namespace: String,
    pub transport_kind: String,
    pub enabled: bool,
    pub origin: McpOrigin,
    pub connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_pid: Option<u32>,
    pub tool_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_hash: Option<String>,
    pub disabled_tools: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpError {
    InvalidConfig(String),
    ServerNotFound(String),
    TrustOrConsentDenied {
        server_id: String,
        reason: String,
    },
    ToolNotFound {
        tool: String,
    },
    ToolDisabled {
        server_id: String,
        tool: String,
    },
    CredentialMissing {
        server_id: String,
        credential_id: String,
    },
    CredentialExpired {
        server_id: String,
        credential_id: String,
    },
    CredentialRevoked {
        server_id: String,
        credential_id: String,
    },
    OAuthUnauthorized {
        server_id: String,
        status: u16,
        detail: String,
    },
    ConfigRemoved {
        server_id: String,
    },
    StaleConfigEpoch {
        expected: u64,
        actual: u64,
    },
    BadFrame {
        server_id: String,
        detail: String,
    },
    Timeout {
        server_id: String,
        timeout_ms: u64,
    },
    Cancelled {
        server_id: String,
    },
    Transport {
        server_id: String,
        detail: String,
    },
    RpcError {
        server_id: String,
        code: i64,
        message: String,
    },
    Io(String),
}

impl McpError {
    pub const fn code_str(&self) -> &'static str {
        match self {
            Self::InvalidConfig(_) => "invalid_config",
            Self::ServerNotFound(_) => "server_not_found",
            Self::TrustOrConsentDenied { .. } => "trust_or_consent_denied",
            Self::ToolNotFound { .. } => "tool_not_found",
            Self::ToolDisabled { .. } => "tool_disabled",
            Self::CredentialMissing { .. } => "credential_missing",
            Self::CredentialExpired { .. } => "credential_expired",
            Self::CredentialRevoked { .. } => "credential_revoked",
            Self::OAuthUnauthorized { .. } => "oauth_unauthorized",
            Self::ConfigRemoved { .. } => "config_removed",
            Self::StaleConfigEpoch { .. } => "stale_config_epoch",
            Self::BadFrame { .. } => "bad_frame",
            Self::Timeout { .. } => "timeout",
            Self::Cancelled { .. } => "cancelled",
            Self::Transport { .. } => "transport_error",
            Self::RpcError { .. } => "rpc_error",
            Self::Io(_) => "io_error",
        }
    }

    pub const fn http_status(&self) -> u16 {
        match self {
            Self::InvalidConfig(_) => 400,
            Self::ServerNotFound(_) | Self::ToolNotFound { .. } => 404,
            Self::TrustOrConsentDenied { .. }
            | Self::ToolDisabled { .. }
            | Self::CredentialMissing { .. }
            | Self::CredentialExpired { .. }
            | Self::CredentialRevoked { .. }
            | Self::OAuthUnauthorized { .. } => 403,
            Self::ConfigRemoved { .. } | Self::StaleConfigEpoch { .. } => 409,
            Self::Timeout { .. } => 504,
            Self::Cancelled { .. } => 499,
            Self::BadFrame { .. } | Self::Transport { .. } | Self::RpcError { .. } | Self::Io(_) => 502,
        }
    }
}

impl fmt::Display for McpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg) => write!(f, "invalid mcp config: {}", scrub_oauth_code(msg)),
            Self::ServerNotFound(id) => write!(f, "mcp server `{id}` not found"),
            Self::TrustOrConsentDenied { server_id, reason } => {
                write!(f, "mcp server `{server_id}` denied by trust/consent policy: {reason}")
            }
            Self::ToolNotFound { tool } => write!(f, "mcp tool `{tool}` not found"),
            Self::ToolDisabled { server_id, tool } => {
                write!(f, "mcp tool `{tool}` on server `{server_id}` is disabled")
            }
            Self::CredentialMissing {
                server_id,
                credential_id,
            } => write!(f, "mcp server `{server_id}` missing credential `{credential_id}`"),
            Self::CredentialExpired {
                server_id,
                credential_id,
            } => write!(f, "mcp server `{server_id}` credential `{credential_id}` expired"),
            Self::CredentialRevoked {
                server_id,
                credential_id,
            } => write!(f, "mcp server `{server_id}` credential `{credential_id}` revoked"),
            Self::OAuthUnauthorized {
                server_id,
                status,
                detail,
            } => write!(
                f,
                "mcp server `{server_id}` rejected oauth credential (HTTP {status}): {}",
                scrub_oauth_code(detail)
            ),
            Self::ConfigRemoved { server_id } => {
                write!(f, "mcp server `{server_id}` config was removed or reconfigured")
            }
            Self::StaleConfigEpoch { expected, actual } => {
                write!(f, "stale mcp config epoch: expected {expected}, actual {actual}")
            }
            Self::BadFrame { server_id, detail } => {
                write!(
                    f,
                    "mcp server `{server_id}` sent invalid frame: {}",
                    scrub_oauth_code(detail)
                )
            }
            Self::Timeout { server_id, timeout_ms } => {
                write!(f, "mcp server `{server_id}` timed out after {timeout_ms} ms")
            }
            Self::Cancelled { server_id } => write!(f, "mcp call to `{server_id}` was cancelled"),
            Self::Transport { server_id, detail } => {
                write!(f, "mcp transport error for `{server_id}`: {}", scrub_oauth_code(detail))
            }
            Self::RpcError {
                server_id,
                code,
                message,
            } => write!(
                f,
                "mcp server `{server_id}` rpc error {code}: {}",
                scrub_oauth_code(message)
            ),
            Self::Io(msg) => write!(f, "mcp io error: {}", scrub_oauth_code(msg)),
        }
    }
}

impl std::error::Error for McpError {}
