use roam_data::snapshot_reader::{BackupManifest, BackupTargetKind, SnapshotError};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;

pub const DEFAULT_MAX_RETRIES: u32 = 3;
pub const RESTORED_SIGN_IN_MARKER: &str = "restored-sign-in.json";
pub const DERIVED_INDEX_FILENAME: &str = "derived-index.json";

#[derive(Debug)]
pub enum BackupError {
    Snapshot(SnapshotError),
    Io { path: PathBuf, message: String },
    Sqlite(String),
    InvalidTarget(String),
    TargetNotFound(String),
    InstanceLocked { path: PathBuf, reason: String },
    UploadVerificationFailed(String),
    RetryExhausted { attempts: u32, last_error: String },
    CarryOverFailed { hook_id: String, message: String },
    UnknownCarryOverHook(String),
    ActivationRollback { activate_error: String, rollback_ok: bool },
    DeviceNotFound(String),
    Unauthorized(String),
    BadRequest(String),
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Snapshot(err) => write!(f, "{err}"),
            Self::Io { path, message } => write!(f, "backup I/O error at {}: {message}", path.display()),
            Self::Sqlite(msg) => write!(f, "sqlite snapshot error: {msg}"),
            Self::InvalidTarget(msg) => write!(f, "invalid backup target: {msg}"),
            Self::TargetNotFound(rel) => write!(f, "backup target not found: {rel}"),
            Self::InstanceLocked { path, reason } => {
                write!(f, "destination instance is locked ({}): {reason}", path.display())
            }
            Self::UploadVerificationFailed(msg) => write!(f, "upload verification failed: {msg}"),
            Self::RetryExhausted { attempts, last_error } => {
                write!(f, "backup failed after {attempts} attempts: {last_error}")
            }
            Self::CarryOverFailed { hook_id, message } => {
                write!(f, "carry-over hook {hook_id} failed: {message}")
            }
            Self::UnknownCarryOverHook(hook) => write!(f, "unknown carry-over hook: {hook}"),
            Self::ActivationRollback {
                activate_error,
                rollback_ok,
            } => write!(
                f,
                "atomic activation failed ({activate_error}); rollback succeeded: {rollback_ok}"
            ),
            Self::DeviceNotFound(id) => write!(f, "backup device not found: {id}"),
            Self::Unauthorized(msg) => write!(f, "unauthorized: {msg}"),
            Self::BadRequest(msg) => write!(f, "bad request: {msg}"),
        }
    }
}

impl std::error::Error for BackupError {}

impl From<SnapshotError> for BackupError {
    fn from(value: SnapshotError) -> Self {
        Self::Snapshot(value)
    }
}

impl BackupError {
    pub fn code_str(&self) -> &'static str {
        match self {
            Self::Snapshot(SnapshotError::UnsupportedSchemaVersion { .. }) => "unsupported_schema_version",
            Self::Snapshot(SnapshotError::UnsafePath { .. } | SnapshotError::SymlinkEscape { .. }) => "unsafe_path",
            Self::Snapshot(SnapshotError::KeyFingerprintMismatch { .. }) => "wrong_key_fingerprint",
            Self::Snapshot(SnapshotError::SpaceLimitExceeded { .. }) => "space_limit_exceeded",
            Self::Snapshot(_) => "corrupt_archive",
            Self::Io { .. } => "io_error",
            Self::Sqlite(_) => "sqlite_error",
            Self::InvalidTarget(_) => "invalid_target",
            Self::TargetNotFound(_) => "target_not_found",
            Self::InstanceLocked { .. } => "instance_locked",
            Self::UploadVerificationFailed(_) => "upload_verification_failed",
            Self::RetryExhausted { .. } => "retry_exhausted",
            Self::CarryOverFailed { .. } => "carry_over_failed",
            Self::UnknownCarryOverHook(_) => "unknown_carry_over_hook",
            Self::ActivationRollback { .. } => "activation_rollback",
            Self::DeviceNotFound(_) => "device_not_found",
            Self::Unauthorized(_) => "unauthorized",
            Self::BadRequest(_) => "bad_request",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupTargetSpec {
    pub relative_path: String,
    pub kind: BackupTargetKind,
    #[serde(default)]
    pub optional: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupPhase {
    Idle,
    BarrierWaiting,
    Snapshotting,
    Uploading,
    VerifyingUpload,
    Completed,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupProgress {
    pub phase: BackupPhase,
    pub attempt: u32,
    pub max_retries: u32,
    pub targets_total: usize,
    pub targets_done: usize,
    pub bytes_processed: u64,
    pub barrier_epoch: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl Default for BackupProgress {
    fn default() -> Self {
        Self {
            phase: BackupPhase::Idle,
            attempt: 0,
            max_retries: DEFAULT_MAX_RETRIES,
            targets_total: 0,
            targets_done: 0,
            bytes_processed: 0,
            barrier_epoch: 0,
            last_error: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupRetryPolicy {
    pub max_attempts: u32,
}

impl Default for BackupRetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: DEFAULT_MAX_RETRIES,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadVerificationReport {
    pub ok: bool,
    pub device_id: String,
    pub verified_targets: usize,
    pub verified_bytes: u64,
    pub barrier_epoch: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupRunResult {
    pub manifest: BackupManifest,
    pub archive_dir: PathBuf,
    pub upload_report: UploadVerificationReport,
    pub attempts_used: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictAction {
    Add,
    Overwrite,
    Remove,
    CarryOver,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictEntry {
    pub relative_path: String,
    pub action: ConflictAction,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictPreview {
    pub device_id: String,
    pub destination_exists: bool,
    pub entries: Vec<ConflictEntry>,
    pub carry_over_hooks: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CarryOverResult {
    pub hook_id: String,
    pub retained_files: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignInRecoveryState {
    pub requires_reauth: bool,
    pub policy_locks_regated: bool,
    pub restored_from_device_id: String,
    pub restored_at_ms: u64,
    pub cleared_session_tokens: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DerivedIndexManifest {
    pub rebuilt_at_ms: u64,
    pub source_device_id: String,
    pub indexed_targets: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceBackupSummary {
    pub device_id: String,
    pub created_at_ms: u64,
    pub target_count: usize,
    pub total_bytes: u64,
    pub barrier_epoch: u64,
    #[serde(default)]
    pub encryption_key_fingerprint: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupRestoreReport {
    pub device_id: String,
    pub destination_dir: PathBuf,
    pub files_restored: usize,
    pub bytes_restored: u64,
    pub carried_over: Vec<CarryOverResult>,
    pub hook_execution_order: Vec<String>,
    pub sign_in_recovery: SignInRecoveryState,
    pub derived_index_rebuilt: bool,
}
