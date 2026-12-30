use crate::backup::types::{
    BackupError, BackupPhase, BackupProgress, BackupRetryPolicy, BackupRunResult, BackupTargetSpec,
    UploadVerificationReport,
};
use roam_data::snapshot_reader::{
    BackupManifest, BackupTargetKind, SnapshotArchiveWriter, SnapshotError, verify_archive_directory,
};
use roam_data::sqlite::{DEFAULT_BUSY_TIMEOUT_MS, snapshot_path_read_only};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, RwLock, RwLockReadGuard};

#[derive(Clone, Debug, Default)]
pub struct BackupRunOptions {
    pub device_id: String,
    pub created_at_ms: u64,
    pub encryption_key_fingerprint: Option<String>,
    pub retry_policy: BackupRetryPolicy,
    pub max_total_bytes: Option<u64>,
    pub fail_first_n_attempts: u32,
}

struct AttemptCtx<'a> {
    source_dir: &'a Path,
    archive_dir: &'a Path,
    targets: &'a [BackupTargetSpec],
    options: &'a BackupRunOptions,
}

pub struct SnapshotBarrier {
    gate: RwLock<()>,
    epoch: AtomicU64,
    progress: Mutex<BackupProgress>,
}

impl Default for SnapshotBarrier {
    fn default() -> Self {
        Self::new()
    }
}

impl SnapshotBarrier {
    pub fn new() -> Self {
        Self {
            gate: RwLock::new(()),
            epoch: AtomicU64::new(0),
            progress: Mutex::new(BackupProgress::default()),
        }
    }

    pub fn acquire_writer_guard(&self) -> Result<RwLockReadGuard<'_, ()>, BackupError> {
        self.gate.read().map_err(|_| BackupError::Io {
            path: PathBuf::new(),
            message: "snapshot barrier lock poisoned".to_owned(),
        })
    }

    pub fn current_epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    pub fn progress(&self) -> BackupProgress {
        self.progress.lock().map_or_default(|guard| guard.clone())
    }

    fn update_progress(&self, f: impl FnOnce(&mut BackupProgress)) {
        if let Ok(mut guard) = self.progress.lock() {
            f(&mut guard);
        }
    }

    pub fn run_backup(
        &self,
        source_dir: &Path,
        archive_dir: &Path,
        targets: &[BackupTargetSpec],
        options: &BackupRunOptions,
    ) -> Result<BackupRunResult, BackupError> {
        let ctx = AttemptCtx {
            source_dir,
            archive_dir,
            targets,
            options,
        };
        let max_attempts = options.retry_policy.max_attempts.max(1);
        let mut last_error = String::new();

        for attempt in 1..=max_attempts {
            self.begin_attempt_progress(attempt, max_attempts, targets.len());
            if attempt <= options.fail_first_n_attempts {
                last_error = format!("simulated transient upload failure on attempt {attempt}");
                self.record_failure(&last_error);
                continue;
            }
            match self.execute_single_attempt(&ctx) {
                Ok((manifest, upload_report)) => {
                    self.record_completion(manifest.targets.len(), upload_report.verified_bytes);
                    return Ok(BackupRunResult {
                        manifest,
                        archive_dir: archive_dir.to_path_buf(),
                        upload_report,
                        attempts_used: attempt,
                    });
                }
                Err(err) => {
                    last_error = err.to_string();
                    self.record_failure(&last_error);
                    if matches!(err, BackupError::Snapshot(SnapshotError::SpaceLimitExceeded { .. })) {
                        return Err(err);
                    }
                }
            }
        }

        Err(BackupError::RetryExhausted {
            attempts: max_attempts,
            last_error,
        })
    }

    fn begin_attempt_progress(&self, attempt: u32, max_retries: u32, total: usize) {
        self.update_progress(|p| {
            p.phase = BackupPhase::BarrierWaiting;
            p.attempt = attempt;
            p.max_retries = max_retries;
            p.targets_total = total;
            p.targets_done = 0;
            p.bytes_processed = 0;
            p.last_error = None;
        });
    }

    fn record_failure(&self, msg: &str) {
        self.update_progress(|p| {
            p.phase = BackupPhase::Failed;
            p.last_error = Some(msg.to_owned());
        });
    }

    fn record_completion(&self, done: usize, bytes: u64) {
        self.update_progress(|p| {
            p.phase = BackupPhase::Completed;
            p.targets_done = done;
            p.bytes_processed = bytes;
        });
    }

    fn execute_single_attempt(
        &self,
        ctx: &AttemptCtx<'_>,
    ) -> Result<(BackupManifest, UploadVerificationReport), BackupError> {
        let parent = ctx.archive_dir.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
        let stage_tmp = tempfile::Builder::new()
            .prefix(".roam-backup-cut-")
            .tempdir_in(parent)
            .map_err(|e| io_err(parent, e))?;

        let manifest = self.capture_under_barrier(ctx, stage_tmp.path())?;
        self.update_progress(|p| p.phase = BackupPhase::Uploading);
        let stage_path = stage_tmp.keep();
        if let Err(err) = publish_archive_dir(&stage_path, ctx.archive_dir) {
            let _ = fs::remove_dir_all(&stage_path);
            return Err(err);
        }

        self.update_progress(|p| p.phase = BackupPhase::VerifyingUpload);
        let report = verify_uploaded_bundle(ctx.archive_dir, ctx.options.encryption_key_fingerprint.as_deref())?;
        Ok((manifest, report))
    }

    fn capture_under_barrier(&self, ctx: &AttemptCtx<'_>, stage_dir: &Path) -> Result<BackupManifest, BackupError> {
        let _barrier_guard = self.gate.write().map_err(|_| BackupError::Io {
            path: ctx.source_dir.to_path_buf(),
            message: "snapshot barrier write lock poisoned".to_owned(),
        })?;
        let epoch = self.epoch.fetch_add(1, Ordering::SeqCst) + 1;
        self.update_progress(|p| {
            p.phase = BackupPhase::Snapshotting;
            p.barrier_epoch = epoch;
        });

        let scratch_parent = stage_dir.parent().unwrap_or(stage_dir);
        let sqlite_scratch = tempfile::Builder::new()
            .prefix(".roam-sqlite-snap-")
            .tempdir_in(scratch_parent)
            .map_err(|e| io_err(scratch_parent, e))?;

        let mut writer = SnapshotArchiveWriter::create(
            stage_dir,
            ctx.options.device_id.clone(),
            ctx.options.created_at_ms,
            ctx.options.encryption_key_fingerprint.clone(),
            epoch,
            ctx.options.max_total_bytes,
        )?;

        for (idx, target) in ctx.targets.iter().enumerate() {
            let src = ctx.source_dir.join(&target.relative_path);
            if !src.exists() {
                if target.optional {
                    continue;
                }
                return Err(BackupError::TargetNotFound(target.relative_path.clone()));
            }
            let captured = if target.kind == BackupTargetKind::Sqlite {
                snapshot_sqlite_file(&src, sqlite_scratch.path(), idx)?
            } else {
                src
            };
            let entry = writer.add_file_from_path(&target.relative_path, &captured, target.kind)?;
            self.update_progress(|p| {
                p.targets_done = idx + 1;
                p.bytes_processed = p.bytes_processed.saturating_add(entry.size);
            });
        }

        Ok(writer.finish()?)
    }
}

fn io_err(path: &Path, err: std::io::Error) -> BackupError {
    BackupError::Io {
        path: path.to_path_buf(),
        message: err.to_string(),
    }
}

fn snapshot_sqlite_file(src: &Path, scratch_dir: &Path, idx: usize) -> Result<PathBuf, BackupError> {
    let snap_path = scratch_dir.join(format!("snap-{idx}.sqlite"));
    snapshot_path_read_only(src, &snap_path, DEFAULT_BUSY_TIMEOUT_MS)
        .map_err(|err| BackupError::Sqlite(err.to_string()))?;
    Ok(snap_path)
}

fn publish_archive_dir(stage_dir: &Path, archive_dir: &Path) -> Result<(), BackupError> {
    if archive_dir.exists() {
        fs::remove_dir_all(archive_dir).map_err(|e| io_err(archive_dir, e))?;
    }
    rustix::fs::rename(stage_dir, archive_dir).map_err(|err| BackupError::Io {
        path: archive_dir.to_path_buf(),
        message: format!("atomic publish rename failed: {err}"),
    })
}

pub fn verify_uploaded_bundle(
    archive_dir: &Path,
    expected_key_fingerprint: Option<&str>,
) -> Result<UploadVerificationReport, BackupError> {
    let verified = verify_archive_directory(archive_dir, expected_key_fingerprint)
        .map_err(|err| BackupError::UploadVerificationFailed(err.to_string()))?;
    Ok(UploadVerificationReport {
        ok: true,
        device_id: verified.manifest.device_id.clone(),
        verified_targets: verified.manifest.targets.len(),
        verified_bytes: verified.total_verified_bytes,
        barrier_epoch: verified.manifest.barrier_epoch,
    })
}
