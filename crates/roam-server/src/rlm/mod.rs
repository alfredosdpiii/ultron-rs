//! Scoped Ultron Python RLM kernel adapter behind `PR-26`'s `ToolDispatcher`.
//!
//! Python is strictly optional (`ScopedRlmConfig { enabled: false, .. }` spawns zero processes and
//! leaves Pi plugins and JS codemode unimpeded). When enabled, each authorized `(session_id, epoch)`
//! receives one isolated persistent Python kernel with scrubbed environment variables, live
//! `SessionAccess` + `MachineAccess` capability gating, receiver-scoped output handles, and clean
//! cancellation/crash/restart recovery.

pub mod gate;
pub mod handler;
pub mod http;
pub mod manager;

pub use gate::{RlmCapabilityPolicy, RoamCapabilityGate, SessionPolicyState};
pub use handler::{RlmChildCallback, RlmModelCallback, RoamRlmInnerHandler};
pub use http::{
    HARNESS_RLM_CANCEL_PATH, HARNESS_RLM_EXECUTE_PATH, HARNESS_RLM_HANDLE_BY_ID_PATH, HARNESS_RLM_HANDLES_PATH,
    HARNESS_RLM_RESTART_PATH, HARNESS_RLM_STATUS_PATH, mount_rlm_routes,
};
pub use manager::{RlmCancelReport, RlmRestartReport, ScopedRlmManager};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::path::{Path, PathBuf};

pub const DEFAULT_RLM_MAX_OUTPUT_BYTES: usize = 20_000;
pub const DEFAULT_RLM_CALL_DEADLINE_MS: u64 = 30_000;
pub const RLM_TOOL_NAME: &str = "rlm";

/// Configuration for the optional scoped Python RLM kernel adapter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopedRlmConfig {
    pub enabled: bool,
    pub max_output_bytes: usize,
    pub call_deadline_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub python_bin: Option<PathBuf>,
    pub workspace_root: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_path: Option<PathBuf>,
}

impl Default for ScopedRlmConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_output_bytes: DEFAULT_RLM_MAX_OUTPUT_BYTES,
            call_deadline_ms: DEFAULT_RLM_CALL_DEADLINE_MS,
            python_bin: None,
            workspace_root: PathBuf::from("."),
            runtime_path: None,
        }
    }
}

impl ScopedRlmConfig {
    pub fn disabled(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            enabled: false,
            workspace_root: workspace_root.into(),
            ..Self::default()
        }
    }

    pub fn enabled_for(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            enabled: true,
            workspace_root: workspace_root.into(),
            ..Self::default()
        }
    }

    pub fn resolve_runtime_path(&self) -> Result<PathBuf, RlmError> {
        if let Some(path) = &self.runtime_path {
            if path.is_file() {
                return Ok(path.clone());
            }
            return Err(RlmError::KernelFailure(format!(
                "configured runtime.py not found at {}",
                path.display()
            )));
        }
        if let Ok(env_path) = std::env::var("ULTRON_RLM_RUNTIME_PY") {
            let path = PathBuf::from(env_path);
            if path.is_file() {
                return Ok(path);
            }
        }
        let manifest_candidate =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/coding-agent/src/ultron/rlm/runtime.py");
        if manifest_candidate.is_file() {
            return Ok(manifest_candidate);
        }
        let workspace_candidate = self
            .workspace_root
            .join("packages/coding-agent/src/ultron/rlm/runtime.py");
        if workspace_candidate.is_file() {
            return Ok(workspace_candidate);
        }
        Err(RlmError::KernelFailure(
            "Ultron RLM runtime.py not found; set ScopedRlmConfig::runtime_path or ULTRON_RLM_RUNTIME_PY".to_owned(),
        ))
    }
}

/// Structured errors returned by [`ScopedRlmManager`] and its HTTP endpoints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RlmError {
    Disabled,
    AccessDenied(String),
    EpochFenced {
        session_id: String,
        presented: u64,
        current: u64,
    },
    Cancelled(String),
    DeadlineExceeded {
        deadline_ms: u64,
    },
    HandleDenied(String),
    KernelFailure(String),
    InvalidRequest(String),
}

impl RlmError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Disabled => "python_rlm_disabled",
            Self::AccessDenied(_) => "rlm_access_denied",
            Self::EpochFenced { .. } => "rlm_epoch_fenced",
            Self::Cancelled(_) => "rlm_cancelled",
            Self::DeadlineExceeded { .. } => "rlm_deadline_exceeded",
            Self::HandleDenied(_) => "output_handle_denied",
            Self::KernelFailure(_) => "rlm_kernel_error",
            Self::InvalidRequest(_) => "invalid_request",
        }
    }

    pub fn http_status(&self) -> u16 {
        match self {
            Self::Disabled | Self::AccessDenied(_) | Self::HandleDenied(_) => 403,
            Self::EpochFenced { .. } | Self::Cancelled(_) => 409,
            Self::DeadlineExceeded { .. } => 504,
            Self::InvalidRequest(_) => 400,
            Self::KernelFailure(_) => 500,
        }
    }
}

impl fmt::Display for RlmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disabled => write!(f, "Python RLM kernel adapter is disabled in configuration"),
            Self::AccessDenied(msg) => write!(f, "RLM access denied: {msg}"),
            Self::EpochFenced {
                session_id,
                presented,
                current,
            } => write!(
                f,
                "RLM epoch fenced for session `{session_id}`: presented epoch {presented}, active epoch {current}"
            ),
            Self::Cancelled(reason) => write!(f, "RLM execution cancelled: {reason}"),
            Self::DeadlineExceeded { deadline_ms } => {
                write!(f, "RLM execution exceeded deadline of {deadline_ms} ms")
            }
            Self::HandleDenied(msg) => write!(f, "{msg}"),
            Self::KernelFailure(msg) => write!(f, "RLM kernel failure: {msg}"),
            Self::InvalidRequest(msg) => write!(f, "invalid RLM request: {msg}"),
        }
    }
}

impl std::error::Error for RlmError {}

/// Request to execute one Python cell inside a scoped `(session_id, epoch)` kernel.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RlmExecuteRequest {
    pub session_id: String,
    pub epoch: u64,
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
    #[serde(default)]
    pub access: crate::turn::SessionAccessContext,
    #[serde(default)]
    pub policy: Option<RlmCapabilityPolicy>,
}

/// Execution outcome of a scoped Python RLM cell.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RlmExecuteResult {
    pub session_id: String,
    pub epoch: u64,
    pub status: String,
    pub stdout: String,
    pub stderr: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_handle_id: Option<String>,
    pub truncated: bool,
    pub duration_ms: u64,
    pub pid: Option<u32>,
}

/// Status snapshot for one session's isolated Python RLM kernel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RlmSessionStatus {
    pub enabled: bool,
    pub session_id: String,
    pub epoch: u64,
    pub running: bool,
    pub pid: Option<u32>,
    pub spawn_count: u64,
    pub active_handles: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}
