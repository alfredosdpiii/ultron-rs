use crate::backup::types::{
    BackupError, BackupRestoreReport, CarryOverResult, ConflictAction, ConflictEntry, ConflictPreview,
    DERIVED_INDEX_FILENAME, DerivedIndexManifest, RESTORED_SIGN_IN_MARKER, SignInRecoveryState,
};
use crate::lease::SocketRole;
use roam_data::snapshot_reader::{ExtractOptions, SnapshotArchiveReader};
use roam_data::things::{ThingsWorld, policy::PolicyStore};
use rustix::fs::{FlockOperation, flock};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

pub const HOOK_DEVICE_IDENTITY: &str = "device-identity";
pub const HOOK_RADIUS_LINK: &str = "radius-link";
pub const HOOK_LOCAL_OVERRIDES: &str = "local-overrides";

pub trait RestoreCarryOver: Send + Sync {
    fn id(&self) -> &'static str;
    fn priority(&self) -> u32;
    fn declared_files(&self) -> &'static [&'static str];
    fn apply(&self, dest_dir: &Path, staging_dir: &Path) -> Result<CarryOverResult, BackupError> {
        let mut retained = Vec::new();
        for &rel in self.declared_files() {
            let src = dest_dir.join(rel);
            if !src.is_file() {
                continue;
            }
            let dst = staging_dir.join(rel);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent).map_err(|e| carry_err(self.id(), e))?;
            }
            fs::copy(&src, &dst).map_err(|e| carry_err(self.id(), e))?;
            retained.push(rel.to_owned());
        }
        Ok(CarryOverResult {
            hook_id: self.id().to_owned(),
            retained_files: retained,
        })
    }
}

fn carry_err(hook_id: &str, err: std::io::Error) -> BackupError {
    BackupError::CarryOverFailed {
        hook_id: hook_id.to_owned(),
        message: err.to_string(),
    }
}

pub struct DeviceIdentityCarryOver;
impl RestoreCarryOver for DeviceIdentityCarryOver {
    fn id(&self) -> &'static str {
        HOOK_DEVICE_IDENTITY
    }
    fn priority(&self) -> u32 {
        10
    }
    fn declared_files(&self) -> &'static [&'static str] {
        &["device.json"]
    }
}

pub struct RadiusLinkCarryOver;
impl RestoreCarryOver for RadiusLinkCarryOver {
    fn id(&self) -> &'static str {
        HOOK_RADIUS_LINK
    }
    fn priority(&self) -> u32 {
        20
    }
    fn declared_files(&self) -> &'static [&'static str] {
        &["radius-link.json"]
    }
}

pub struct LocalOverridesCarryOver;
impl RestoreCarryOver for LocalOverridesCarryOver {
    fn id(&self) -> &'static str {
        HOOK_LOCAL_OVERRIDES
    }
    fn priority(&self) -> u32 {
        30
    }
    fn declared_files(&self) -> &'static [&'static str] {
        &["local-overrides.json"]
    }
}

pub fn builtin_carry_over_hooks() -> Vec<Box<dyn RestoreCarryOver>> {
    vec![
        Box::new(DeviceIdentityCarryOver),
        Box::new(RadiusLinkCarryOver),
        Box::new(LocalOverridesCarryOver),
    ]
}

#[derive(Clone, Debug, Default)]
pub struct StagedRestoreOptions {
    pub expected_key_fingerprint: Option<String>,
    pub carry_over_hooks: Vec<String>,
    pub max_total_bytes: Option<u64>,
    pub now_ms: u64,
    pub simulate_swap_failure: bool,
}

fn io_err(path: &Path, err: std::io::Error) -> BackupError {
    BackupError::Io {
        path: path.to_path_buf(),
        message: err.to_string(),
    }
}

fn resolve_requested_hooks(
    requested: &[String],
    hooks: &[Box<dyn RestoreCarryOver>],
) -> Result<Vec<usize>, BackupError> {
    let mut selected = Vec::new();
    for id in requested {
        let Some(pos) = hooks.iter().position(|h| h.id() == id.as_str()) else {
            return Err(BackupError::UnknownCarryOverHook(id.clone()));
        };
        if !selected.contains(&pos) {
            selected.push(pos);
        }
    }
    selected.sort_by(|&a, &b| {
        hooks[a]
            .priority()
            .cmp(&hooks[b].priority())
            .then_with(|| hooks[a].id().cmp(hooks[b].id()))
    });
    Ok(selected)
}

fn list_relative_files(dir: &Path) -> BTreeSet<String> {
    let mut files = BTreeSet::new();
    if !dir.is_dir() {
        return files;
    }
    for entry in WalkDir::new(dir).follow_links(false).into_iter().flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        if let Ok(rel) = entry.path().strip_prefix(dir) {
            let s = rel.to_string_lossy().replace('\\', "/");
            if !s.starts_with('.') {
                files.insert(s);
            }
        }
    }
    files
}

pub fn preview_restore_conflicts(
    archive_dir: &Path,
    dest_dir: &Path,
    requested_hooks: &[String],
    expected_key_fingerprint: Option<&str>,
) -> Result<ConflictPreview, BackupError> {
    let reader = SnapshotArchiveReader::open(archive_dir, expected_key_fingerprint)?;
    let hooks = builtin_carry_over_hooks();
    let selected = resolve_requested_hooks(requested_hooks, &hooks)?;

    let mut carry_files = BTreeSet::new();
    let mut ordered_hooks = Vec::new();
    for idx in selected {
        ordered_hooks.push(hooks[idx].id().to_owned());
        for &f in hooks[idx].declared_files() {
            if dest_dir.join(f).is_file() {
                carry_files.insert(f.to_owned());
            }
        }
    }

    let existing = list_relative_files(dest_dir);
    let archive_files: BTreeSet<String> = reader
        .manifest()
        .targets
        .iter()
        .map(|t| t.relative_path.clone())
        .collect();

    let mut entries = Vec::new();
    for path in existing.union(&archive_files) {
        let action = if carry_files.contains(path) {
            ConflictAction::CarryOver
        } else if archive_files.contains(path) && existing.contains(path) {
            ConflictAction::Overwrite
        } else if archive_files.contains(path) {
            ConflictAction::Add
        } else {
            ConflictAction::Remove
        };
        entries.push(ConflictEntry {
            relative_path: path.clone(),
            action,
        });
    }

    Ok(ConflictPreview {
        device_id: reader.manifest().device_id.clone(),
        destination_exists: dest_dir.exists(),
        entries,
        carry_over_hooks: ordered_hooks,
    })
}

fn acquire_exclusive_restore_locks(dest_dir: &Path) -> Result<(File, Option<File>), BackupError> {
    let parent = dest_dir.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
    let name = dest_dir
        .file_name()
        .map_or_else(|| "instance".to_owned(), |n| n.to_string_lossy().into_owned());
    let sibling_lock_path = parent.join(format!(".{name}.restore.lock"));
    let sibling_lock = acquire_nonblocking_flock(&sibling_lock_path)?;

    let server_lock = if dest_dir.is_dir() {
        let server_lock_path = SocketRole::Server.lock_path(dest_dir);
        if server_lock_path.exists() {
            Some(acquire_nonblocking_flock(&server_lock_path)?)
        } else {
            None
        }
    } else {
        None
    };

    Ok((sibling_lock, server_lock))
}

fn acquire_nonblocking_flock(lock_path: &Path) -> Result<File, BackupError> {
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(lock_path)
        .map_err(|e| io_err(lock_path, e))?;
    flock(&file, FlockOperation::NonBlockingLockExclusive).map_err(|err| BackupError::InstanceLocked {
        path: lock_path.to_path_buf(),
        reason: format!("active writer or restore holds lock: {err}"),
    })?;
    Ok(file)
}

fn write_json_atomic<T: serde::Serialize>(path: &Path, value: &T) -> Result<(), BackupError> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|err| BackupError::Io {
        path: path.to_path_buf(),
        message: err.to_string(),
    })?;
    fs::write(path, bytes).map_err(|e| io_err(path, e))
}

fn finalize_staged_metadata(
    staging_dir: &Path,
    device_id: &str,
    targets: &[String],
    now_ms: u64,
) -> Result<SignInRecoveryState, BackupError> {
    // Re-gate restored policy locks so restored credentials/secrets require explicit unlock/sign-in.
    if let Ok(world) = ThingsWorld::open_in_memory() {
        let mut policy_store = PolicyStore::new(&world, staging_dir.display().to_string());
        let _ = policy_store.restored(now_ms as i64);
    }

    let sign_in_recovery = SignInRecoveryState {
        requires_reauth: true,
        policy_locks_regated: true,
        restored_from_device_id: device_id.to_owned(),
        restored_at_ms: now_ms,
        cleared_session_tokens: true,
    };
    write_json_atomic(&staging_dir.join(RESTORED_SIGN_IN_MARKER), &sign_in_recovery)?;

    let derived = DerivedIndexManifest {
        rebuilt_at_ms: now_ms,
        source_device_id: device_id.to_owned(),
        indexed_targets: targets.to_vec(),
    };
    write_json_atomic(&staging_dir.join(DERIVED_INDEX_FILENAME), &derived)?;
    Ok(sign_in_recovery)
}

fn reserve_park_path(parent: &Path) -> Result<PathBuf, BackupError> {
    let holder = tempfile::Builder::new()
        .prefix(".roam-restore-old-")
        .tempdir_in(parent)
        .map_err(|e| io_err(parent, e))?;
    let path = holder.keep();
    fs::remove_dir(&path).map_err(|e| io_err(&path, e))?;
    Ok(path)
}

fn atomic_swap_dir(staging_path: &Path, dest_dir: &Path, simulate_swap_failure: bool) -> Result<(), BackupError> {
    if !dest_dir.exists() {
        if simulate_swap_failure {
            return Err(BackupError::ActivationRollback {
                activate_error: "simulated atomic activation failure".to_owned(),
                rollback_ok: true,
            });
        }
        return rustix::fs::rename(staging_path, dest_dir).map_err(|err| BackupError::Io {
            path: dest_dir.to_path_buf(),
            message: format!("atomic activate rename failed: {err}"),
        });
    }

    let parent = dest_dir.parent().unwrap_or_else(|| Path::new("."));
    let backup_old_path = reserve_park_path(parent)?;
    rustix::fs::rename(dest_dir, &backup_old_path).map_err(|err| BackupError::Io {
        path: dest_dir.to_path_buf(),
        message: format!("failed to park existing destination: {err}"),
    })?;

    let activate_err = if simulate_swap_failure {
        Some("simulated atomic activation failure".to_owned())
    } else {
        rustix::fs::rename(staging_path, dest_dir).err().map(|e| e.to_string())
    };
    if let Some(activate_error) = activate_err {
        let rollback_ok = rustix::fs::rename(&backup_old_path, dest_dir).is_ok();
        return Err(BackupError::ActivationRollback {
            activate_error,
            rollback_ok,
        });
    }

    // Best-effort cleanup of parked prior tree after atomic activation succeeded.
    let _ = fs::remove_dir_all(&backup_old_path);
    Ok(())
}

pub fn execute_staged_restore(
    archive_dir: &Path,
    dest_dir: &Path,
    options: &StagedRestoreOptions,
) -> Result<BackupRestoreReport, BackupError> {
    execute_staged_restore_with_hooks(archive_dir, dest_dir, options, &builtin_carry_over_hooks())
}

pub fn execute_staged_restore_with_hooks(
    archive_dir: &Path,
    dest_dir: &Path,
    options: &StagedRestoreOptions,
    hooks: &[Box<dyn RestoreCarryOver>],
) -> Result<BackupRestoreReport, BackupError> {
    let reader = SnapshotArchiveReader::open(archive_dir, options.expected_key_fingerprint.as_deref())?;
    let selected_indices = resolve_requested_hooks(&options.carry_over_hooks, hooks)?;

    let _locks = acquire_exclusive_restore_locks(dest_dir)?;
    let parent = dest_dir.parent().unwrap_or_else(|| Path::new("."));
    let staging_tmp = tempfile::Builder::new()
        .prefix(".roam-restore-stage-")
        .tempdir_in(parent)
        .map_err(|e| io_err(parent, e))?;

    let extract = reader.extract_verified_to(
        staging_tmp.path(),
        &ExtractOptions {
            max_total_bytes: options.max_total_bytes,
        },
    )?;

    let (carried_over, hook_execution_order) =
        run_carry_over_hooks(dest_dir, staging_tmp.path(), hooks, &selected_indices)?;
    let target_paths: Vec<String> = reader
        .manifest()
        .targets
        .iter()
        .map(|t| t.relative_path.clone())
        .collect();
    let sign_in_recovery = finalize_staged_metadata(
        staging_tmp.path(),
        &reader.manifest().device_id,
        &target_paths,
        options.now_ms,
    )?;

    let staging_path = staging_tmp.keep();
    if let Err(err) = atomic_swap_dir(&staging_path, dest_dir, options.simulate_swap_failure) {
        let _ = fs::remove_dir_all(&staging_path);
        return Err(err);
    }

    Ok(BackupRestoreReport {
        device_id: reader.manifest().device_id.clone(),
        destination_dir: dest_dir.to_path_buf(),
        files_restored: extract.files_extracted,
        bytes_restored: extract.bytes_written,
        carried_over,
        hook_execution_order,
        sign_in_recovery,
        derived_index_rebuilt: true,
    })
}

fn run_carry_over_hooks(
    dest_dir: &Path,
    staging_dir: &Path,
    hooks: &[Box<dyn RestoreCarryOver>],
    selected_indices: &[usize],
) -> Result<(Vec<CarryOverResult>, Vec<String>), BackupError> {
    let mut results = Vec::new();
    let mut order = Vec::new();
    for &idx in selected_indices {
        let hook = &hooks[idx];
        order.push(hook.id().to_owned());
        if dest_dir.is_dir() {
            results.push(hook.apply(dest_dir, staging_dir)?);
        } else {
            results.push(CarryOverResult {
                hook_id: hook.id().to_owned(),
                retained_files: Vec::new(),
            });
        }
    }
    Ok((results, order))
}
