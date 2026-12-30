use crate::machine::protocol::MachineError;
use crate::prompt_sources::discovery::DiscoveredAgentsFile;
use crate::prompt_sources::types::PromptDiagnostic;
use roam_core::id::{MachineId, SecretId};
use roam_core::ports::machine::{MachinePlatform, MachineStatus};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;

pub const SSH_HOST_KIND: &str = "pi.ssh.host";
pub const SUPPORTED_DAEMON_PROTOCOL_MIN: u32 = 1;
pub const SUPPORTED_DAEMON_PROTOCOL_MAX: u32 = 1;
pub const CURRENT_DAEMON_VERSION: &str = "1.0.0";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SshHostState {
    Unapproved,
    Bootstrapping,
    Connected,
    Disconnected,
    KeyMismatch,
}

impl SshHostState {
    pub fn to_machine_status(self) -> MachineStatus {
        match self {
            Self::Connected => MachineStatus::Online,
            Self::Bootstrapping => MachineStatus::Connecting,
            Self::KeyMismatch => MachineStatus::Degraded,
            Self::Unapproved | Self::Disconnected => MachineStatus::Offline,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshKeyRef {
    pub secret_id: SecretId,
    pub fingerprint: String,
    pub key_type: String,
    #[serde(default)]
    pub encrypted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passphrase_secret_id: Option<SecretId>,
}

impl SshKeyRef {
    pub fn unencrypted(secret_id: SecretId, fingerprint: impl Into<String>, key_type: impl Into<String>) -> Self {
        Self {
            secret_id,
            fingerprint: fingerprint.into(),
            key_type: key_type.into(),
            encrypted: false,
            passphrase_secret_id: None,
        }
    }

    pub fn encrypted(
        secret_id: SecretId,
        fingerprint: impl Into<String>,
        key_type: impl Into<String>,
        passphrase_secret_id: Option<SecretId>,
    ) -> Self {
        Self {
            secret_id,
            fingerprint: fingerprint.into(),
            key_type: key_type.into(),
            encrypted: true,
            passphrase_secret_id,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PinnedHostKey {
    pub algorithm: String,
    pub fingerprint: String,
    pub approved_by: String,
    pub approved_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshHost {
    pub id: MachineId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    pub user: String,
    pub host: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jump_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_ref: Option<SshKeyRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_host_key: Option<PinnedHostKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_host_key: Option<String>,
    pub state: SshHostState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_version: Option<String>,
    pub reconnect_epoch: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_home: Option<PathBuf>,
    pub platform: MachinePlatform,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl SshHost {
    pub fn new(id: MachineId, user: impl Into<String>, host: impl Into<String>, port: u16) -> Self {
        Self {
            id,
            alias: None,
            user: user.into(),
            host: host.into(),
            port,
            jump_host: None,
            key_ref: None,
            pinned_host_key: None,
            observed_host_key: None,
            state: SshHostState::Unapproved,
            daemon_version: None,
            reconnect_epoch: 0,
            remote_home: None,
            platform: MachinePlatform::Posix,
            last_error: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshConfigAlias {
    pub alias: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_jump: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BootstrapStage {
    ProbeBinary,
    StageDaemon,
    VersionHandshake,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshProbeResult {
    pub host_id: MachineId,
    pub state: SshHostState,
    pub presented_fingerprint: String,
    pub key_algorithm: String,
    pub key_trusted: bool,
    pub key_mismatch: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_home: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_version: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshBootstrapResult {
    pub host_id: MachineId,
    pub state: SshHostState,
    pub daemon_version: String,
    pub protocol_version: u32,
    pub reconnect_epoch: u64,
    pub remote_home: PathBuf,
    pub platform: MachinePlatform,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshDiscoveryResult {
    pub host_id: MachineId,
    pub remote_home: PathBuf,
    pub working_dir: PathBuf,
    pub agents_files: Vec<DiscoveredAgentsFile>,
    pub diagnostics: Vec<PromptDiagnostic>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SshError {
    HostNotFound {
        host_id: String,
    },
    InvalidConfig {
        message: String,
    },
    UnapprovedHostKey {
        host_id: String,
        presented_fingerprint: String,
    },
    HostKeyMismatch {
        host_id: String,
        pinned_fingerprint: String,
        presented_fingerprint: String,
    },
    Disconnected {
        host_id: String,
        reason: String,
    },
    EncryptedKeyNeedsPassphrase {
        host_id: String,
        secret_id: String,
    },
    AuthDenied {
        host_id: String,
        user: String,
        reason: String,
    },
    MissingRemoteBinary {
        host_id: String,
        binary: String,
    },
    IncompatibleDaemonVersion {
        host_id: String,
        remote_version: String,
        supported_min: u32,
        supported_max: u32,
    },
    BootstrapInterrupted {
        host_id: String,
        stage: BootstrapStage,
        cleaned_up: bool,
    },
    StaleReconnectEpoch {
        host_id: String,
        request_epoch: u64,
        current_epoch: u64,
    },
    JumpHostInvalid {
        jump_host: String,
        reason: String,
    },
    WorkRuleDenied {
        error: MachineError,
    },
    ProtectedPath {
        path: String,
    },
    Transport {
        message: String,
    },
    Machine {
        error: MachineError,
    },
}

impl fmt::Display for SshError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HostNotFound { host_id } => write!(f, "ssh host not found: {host_id}"),
            Self::InvalidConfig { message } => write!(f, "invalid ssh host config: {message}"),
            Self::UnapprovedHostKey {
                host_id,
                presented_fingerprint,
            } => write!(
                f,
                "ssh host {host_id} host key not approved (presented {presented_fingerprint})"
            ),
            Self::HostKeyMismatch {
                host_id,
                pinned_fingerprint,
                presented_fingerprint,
            } => write!(
                f,
                "ssh host {host_id} host key changed (pinned {pinned_fingerprint}, presented {presented_fingerprint})"
            ),
            Self::Disconnected { host_id, reason } => {
                write!(
                    f,
                    "ssh host {host_id} disconnected (never falling back local): {reason}"
                )
            }
            Self::EncryptedKeyNeedsPassphrase { host_id, secret_id } => {
                write!(f, "ssh host {host_id} encrypted key {secret_id} requires passphrase")
            }
            Self::AuthDenied { host_id, user, reason } => {
                write!(f, "ssh host {host_id} denied user {user}: {reason}")
            }
            Self::MissingRemoteBinary { host_id, binary } => {
                write!(f, "ssh host {host_id} missing remote binary: {binary}")
            }
            Self::IncompatibleDaemonVersion {
                host_id,
                remote_version,
                supported_min,
                supported_max,
            } => write!(
                f,
                "ssh host {host_id} daemon version {remote_version} incompatible with protocol {supported_min}..={supported_max}"
            ),
            Self::BootstrapInterrupted {
                host_id,
                stage,
                cleaned_up,
            } => write!(
                f,
                "ssh host {host_id} bootstrap interrupted at {stage:?} (cleaned_up={cleaned_up})"
            ),
            Self::StaleReconnectEpoch {
                host_id,
                request_epoch,
                current_epoch,
            } => write!(
                f,
                "ssh host {host_id} rejected stale epoch {request_epoch} (current {current_epoch})"
            ),
            Self::JumpHostInvalid { jump_host, reason } => {
                write!(f, "invalid ssh jump host {jump_host}: {reason}")
            }
            Self::WorkRuleDenied { error } => write!(f, "remote work rule denied: {error}"),
            Self::ProtectedPath { path } => write!(f, "remote protected path blocked: {path}"),
            Self::Transport { message } => write!(f, "ssh transport error: {message}"),
            Self::Machine { error } => write!(f, "remote machine error: {error}"),
        }
    }
}

impl std::error::Error for SshError {}
