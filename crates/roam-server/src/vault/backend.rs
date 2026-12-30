use roam_core::id::{SecretId, ThingId};
use roam_core::vault::{SecretKey, VaultError};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const FILE_VAULT_KIND: &str = "pi.secrets.file-vault";
pub const OS_KEYCHAIN_KIND: &str = "pi.secrets.os-keychain";

/// Identifies which key custody backend owns a vault's key.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum VaultBackendKind {
    File,
    OsKeychain,
    Plugin { name: String },
}

impl VaultBackendKind {
    pub fn as_kind_name(&self) -> String {
        match self {
            Self::File => FILE_VAULT_KIND.to_owned(),
            Self::OsKeychain => OS_KEYCHAIN_KIND.to_owned(),
            Self::Plugin { name } => name.clone(),
        }
    }

    pub fn from_kind_name(name: &str) -> Self {
        match name {
            FILE_VAULT_KIND => Self::File,
            OS_KEYCHAIN_KIND => Self::OsKeychain,
            other => Self::Plugin { name: other.to_owned() },
        }
    }
}

/// Observable vault health state published without exposing secret material.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VaultHealthState {
    Ready,
    Locked,
    KeyMissing,
    PermissionsChanged,
    Unavailable,
    MigrationInProgress,
}

/// Public reference to a stored secret row (metadata only, zero plaintext).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretReference {
    pub token: SecretId,
    pub thing: ThingId,
    pub vault: ThingId,
}

/// Public summary of an in-flight migration stage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingMigrationSummary {
    pub target_vault: ThingId,
    pub target_kind: VaultBackendKind,
    pub stage: String,
}

/// Public health and reference snapshot safe for page data, logs, and diagnostics.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultHealthSnapshot {
    pub active_vault: ThingId,
    pub active_kind: VaultBackendKind,
    pub active_fingerprint: String,
    pub health: VaultHealthState,
    pub locked: bool,
    pub secret_refs: Vec<SecretReference>,
    pub pending_migration: Option<PendingMigrationSummary>,
}

/// Pluggable key custody backend; never receives or stores secret plaintext values.
pub trait VaultBackend: Send + Sync {
    fn kind(&self) -> VaultBackendKind;
    fn provision_key(&self, vault: &ThingId) -> Result<String, VaultError>;
    fn load_key(&self, vault: &ThingId, expected_fingerprint: &str) -> Result<SecretKey, VaultError>;
    fn health(&self, vault: Option<&ThingId>, expected_fingerprint: Option<&str>) -> VaultHealthState;
    fn supports_recovery_key(&self) -> bool {
        false
    }
}

/// Returns `true` when `candidate` is a vault key file or staging temporary that must be excluded
/// from standard database backups unless the operator explicitly exports a recovery key.
pub fn is_backup_excluded(data_dir: &Path, candidate: &Path) -> bool {
    let data_name = data_dir.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let key_dir_prefix = format!(".{data_name}.secrets-key-");

    for component in candidate.components() {
        let Some(part) = component.as_os_str().to_str() else {
            continue;
        };
        if part.contains(".secrets-key-")
            || (!data_name.is_empty() && part.starts_with(&key_dir_prefix))
            || part.starts_with(".key-")
        {
            return true;
        }
    }
    false
}
