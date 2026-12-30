//! Snapshot-barrier backup creation, target registration, progress/retry tracking,
//! manifest & upload verification, and offline staged restore with explicit carry-over hooks.

pub mod barrier;
pub mod radius_client;
pub mod routes;
pub mod staging;
pub mod targets;
pub mod types;

pub use barrier::{BackupRunOptions, SnapshotBarrier, verify_uploaded_bundle};
pub use radius_client::{download_radius_device_bundle, list_radius_device_backups};
pub use routes::{
    BACKUP_DEVICES_DOWNLOAD_PATH, BACKUP_DEVICES_PATH, BACKUP_RESTORE_APPLY_PATH, BACKUP_RESTORE_PREVIEW_PATH,
    BACKUP_RUN_PATH, BACKUP_STATUS_PATH, BACKUP_TARGETS_PATH, dispatch_backup_local_command, register_backup_routes,
};
pub use staging::{
    DeviceIdentityCarryOver, HOOK_DEVICE_IDENTITY, HOOK_LOCAL_OVERRIDES, HOOK_RADIUS_LINK, LocalOverridesCarryOver,
    RadiusLinkCarryOver, RestoreCarryOver, StagedRestoreOptions, builtin_carry_over_hooks, execute_staged_restore,
    execute_staged_restore_with_hooks, preview_restore_conflicts,
};
pub use targets::BackupTargetRegistry;
pub use types::{
    BackupError, BackupPhase, BackupProgress, BackupRestoreReport, BackupRetryPolicy, BackupRunResult,
    BackupTargetSpec, CarryOverResult, ConflictAction, ConflictEntry, ConflictPreview, DEFAULT_MAX_RETRIES,
    DERIVED_INDEX_FILENAME, DerivedIndexManifest, DeviceBackupSummary, RESTORED_SIGN_IN_MARKER, SignInRecoveryState,
    UploadVerificationReport,
};

use roam_data::snapshot_reader::{BackupManifest, MANIFEST_FILENAME, SnapshotArchiveReader};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLockReadGuard};

pub struct BackupService {
    data_dir: PathBuf,
    backup_root: PathBuf,
    device_id: String,
    registry: Mutex<BackupTargetRegistry>,
    barrier: SnapshotBarrier,
}

impl BackupService {
    pub fn new(data_dir: PathBuf, backup_root: PathBuf, device_id: impl Into<String>) -> Self {
        Self {
            data_dir,
            backup_root,
            device_id: device_id.into(),
            registry: Mutex::new(BackupTargetRegistry::with_pinned_defaults()),
            barrier: SnapshotBarrier::new(),
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn backup_root(&self) -> &Path {
        &self.backup_root
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn acquire_writer_guard(&self) -> Result<RwLockReadGuard<'_, ()>, BackupError> {
        self.barrier.acquire_writer_guard()
    }

    pub fn register_target(&self, spec: BackupTargetSpec) -> Result<(), BackupError> {
        let mut reg = self.registry.lock().map_err(|_| BackupError::Io {
            path: self.data_dir.clone(),
            message: "backup target registry lock poisoned".to_owned(),
        })?;
        reg.register(spec)
    }

    pub fn unregister_target(&self, relative_path: &str) -> Result<bool, BackupError> {
        let mut reg = self.registry.lock().map_err(|_| BackupError::Io {
            path: self.data_dir.clone(),
            message: "backup target registry lock poisoned".to_owned(),
        })?;
        Ok(reg.unregister(relative_path))
    }

    pub fn list_targets(&self) -> Vec<BackupTargetSpec> {
        self.registry.lock().map_or_default(|reg| reg.list())
    }

    pub fn progress(&self) -> BackupProgress {
        self.barrier.progress()
    }

    pub fn barrier_epoch(&self) -> u64 {
        self.barrier.current_epoch()
    }

    pub fn run_backup(&self, options: &BackupRunOptions) -> Result<BackupRunResult, BackupError> {
        let targets = self.list_targets();
        let effective_device = if options.device_id.trim().is_empty() {
            self.device_id.clone()
        } else {
            options.device_id.clone()
        };
        let mut effective = options.clone();
        effective.device_id = effective_device.clone();
        let archive_dir = self.backup_root.join(&effective_device);
        self.barrier
            .run_backup(&self.data_dir, &archive_dir, &targets, &effective)
    }

    pub fn list_device_backups(&self) -> Result<Vec<DeviceBackupSummary>, BackupError> {
        list_device_backups_in_dir(&self.backup_root)
    }

    pub fn archive_dir_for_device(&self, device_id: &str) -> Result<PathBuf, BackupError> {
        resolve_device_archive_dir(&self.backup_root, device_id)
    }

    pub fn status_payload(&self) -> Value {
        json!({
            "ok": true,
            "deviceId": self.device_id,
            "backupRoot": self.backup_root.display().to_string(),
            "targetsCount": self.list_targets().len(),
            "barrierEpoch": self.barrier_epoch(),
            "progress": self.progress(),
        })
    }
}

pub fn list_device_backups_in_dir(root: &Path) -> Result<Vec<DeviceBackupSummary>, BackupError> {
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut devices = Vec::new();
    if root.join(MANIFEST_FILENAME).is_file() {
        if let Some(summary) = read_device_summary(root) {
            devices.push(summary);
        }
        return Ok(devices);
    }
    let entries = fs::read_dir(root).map_err(|err| BackupError::Io {
        path: root.to_path_buf(),
        message: err.to_string(),
    })?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir()
            && path.join(MANIFEST_FILENAME).is_file()
            && let Some(summary) = read_device_summary(&path)
        {
            devices.push(summary);
        }
    }
    devices.sort_by(|a, b| a.device_id.cmp(&b.device_id));
    Ok(devices)
}

fn read_device_summary(archive_dir: &Path) -> Option<DeviceBackupSummary> {
    let raw = fs::read_to_string(archive_dir.join(MANIFEST_FILENAME)).ok()?;
    let manifest: BackupManifest = serde_json::from_str(&raw).ok()?;
    manifest.validate_structure().ok()?;
    Some(DeviceBackupSummary {
        device_id: manifest.device_id.clone(),
        created_at_ms: manifest.created_at_ms,
        target_count: manifest.targets.len(),
        total_bytes: manifest.total_bytes(),
        barrier_epoch: manifest.barrier_epoch,
        encryption_key_fingerprint: manifest.encryption_key_fingerprint,
    })
}

pub fn resolve_device_archive_dir(root: &Path, device_id: &str) -> Result<PathBuf, BackupError> {
    if root.join(MANIFEST_FILENAME).is_file() {
        let reader = SnapshotArchiveReader::open(root, None)?;
        if reader.manifest().device_id == device_id {
            return Ok(root.to_path_buf());
        }
    }
    let direct = root.join(device_id);
    if direct.is_dir() && direct.join(MANIFEST_FILENAME).is_file() {
        return Ok(direct);
    }
    Err(BackupError::DeviceNotFound(device_id.to_owned()))
}
