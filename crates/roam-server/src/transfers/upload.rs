//! Atomic streamed upload sessions with `0o600` private staging files, running SHA-256 digest,
//! conflict policies (`fail | overwrite | rename`), and `rustix::fs::rename` promotion.

use crate::machine::file_stream::{
    FileStreamContext, FileStreamError, FileStreamScope, STAGE_FILE_PREFIX, is_staging_name, resolve_scoped_path,
};
use crate::machine::protocol::MachineLeaseId;
use roam_core::machine::{ProtectedPaths, resolve_best_effort};
use rustix::fs::rename as atomic_rename;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub const MAX_UPLOAD_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictPolicy {
    #[default]
    Fail,
    Overwrite,
    Rename,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadStartRequest {
    #[serde(default)]
    pub dir: String,
    pub filename: String,
    #[serde(default)]
    pub total_bytes: Option<u64>,
    #[serde(default)]
    pub conflict: ConflictPolicy,
    #[serde(default)]
    pub expected_sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadProgress {
    pub upload_id: String,
    pub machine_id: String,
    pub target_dir: String,
    pub filename: String,
    pub received_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    pub percent: u8,
    pub state: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadFinalizeResult {
    pub upload_id: String,
    pub machine_id: String,
    pub dir: String,
    pub path: String,
    pub name: String,
    pub size: u64,
    pub sha256: String,
    pub renamed: bool,
}

struct ActiveUpload {
    upload_id: String,
    scope: FileStreamScope,
    target_dir_rel: String,
    target_dir_abs: PathBuf,
    filename: String,
    staging_path: PathBuf,
    file: Option<File>,
    hasher: Sha256,
    received_bytes: u64,
    total_bytes: Option<u64>,
    conflict: ConflictPolicy,
    expected_sha256: Option<String>,
    finalized: bool,
}

impl ActiveUpload {
    fn progress(&self, state: &str) -> UploadProgress {
        let percent = match self.total_bytes {
            Some(0) => 100,
            Some(total) => u8::try_from((self.received_bytes.saturating_mul(100) / total).min(100)).unwrap_or(100),
            None => 0,
        };
        UploadProgress {
            upload_id: self.upload_id.clone(),
            machine_id: self.scope.machine_id.clone(),
            target_dir: self.target_dir_rel.clone(),
            filename: self.filename.clone(),
            received_bytes: self.received_bytes,
            total_bytes: self.total_bytes,
            percent,
            state: state.to_owned(),
        }
    }

    fn verify_and_sync(&mut self) -> Result<String, FileStreamError> {
        if let Some(expected_len) = self.total_bytes
            && self.received_bytes != expected_len
        {
            return Err(FileStreamError::BadRequest {
                message: format!(
                    "incomplete upload: received {} of {expected_len} bytes",
                    self.received_bytes
                ),
            });
        }
        if let Some(file) = self.file.take() {
            file.sync_all().map_err(|err| FileStreamError::Io {
                message: format!("failed syncing staging file: {err}"),
            })?;
        }
        let digest_hex = format_sha256_hex(&self.hasher.clone().finalize());
        if let Some(ref expected_hex) = self.expected_sha256
            && expected_hex != &digest_hex
        {
            return Err(FileStreamError::BadRequest {
                message: format!("sha256 mismatch: expected {expected_hex}, got {digest_hex}"),
            });
        }
        Ok(digest_hex)
    }
}

impl Drop for ActiveUpload {
    fn drop(&mut self) {
        self.file.take();
        if !self.finalized {
            // Best-effort cleanup of unfinalized staging file on cancel/drop.
            drop(fs::remove_file(&self.staging_path));
        }
    }
}

#[derive(Clone, Default)]
pub struct UploadManager {
    next_id: Arc<AtomicU64>,
    sessions: Arc<Mutex<HashMap<String, ActiveUpload>>>,
}

impl UploadManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active_count(&self) -> usize {
        self.sessions.lock().map_or(0, |guard| guard.len())
    }

    pub fn start(
        &self,
        ctx: &FileStreamContext<'_>,
        req: &UploadStartRequest,
    ) -> Result<UploadProgress, FileStreamError> {
        ctx.checker.check_write(ctx.scope)?;
        let target_dir_abs = validate_start_target(ctx, req)?;
        let upload_id = self.allocate_upload_id();
        let staging_path = target_dir_abs.join(format!("{STAGE_FILE_PREFIX}{upload_id}.part"));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&staging_path)
            .map_err(|err| FileStreamError::Io {
                message: format!("failed to create staging file: {err}"),
            })?;
        let target_dir_rel = relative_dir_str(ctx.root, &target_dir_abs);
        let session = ActiveUpload {
            upload_id: upload_id.clone(),
            scope: ctx.scope.clone(),
            target_dir_rel,
            target_dir_abs,
            filename: req.filename.clone(),
            staging_path,
            file: Some(file),
            hasher: Sha256::new(),
            received_bytes: 0,
            total_bytes: req.total_bytes,
            conflict: req.conflict,
            expected_sha256: req.expected_sha256.as_ref().map(|s| s.to_ascii_lowercase()),
            finalized: false,
        };
        let progress = session.progress("uploading");
        self.sessions
            .lock()
            .map_err(|_| FileStreamError::Io {
                message: "upload session lock poisoned".to_owned(),
            })?
            .insert(upload_id, session);
        Ok(progress)
    }

    pub fn append_chunk(
        &self,
        ctx: &FileStreamContext<'_>,
        upload_id: &str,
        offset: u64,
        bytes: &[u8],
    ) -> Result<UploadProgress, FileStreamError> {
        if let Err(err) = ctx.checker.check_write(ctx.scope) {
            self.discard_session(upload_id);
            return Err(err);
        }
        let mut guard = self.sessions.lock().map_err(|_| FileStreamError::Io {
            message: "upload session lock poisoned".to_owned(),
        })?;
        let Some(session) = guard.get_mut(upload_id) else {
            return Err(FileStreamError::NotFound {
                path: upload_id.to_owned(),
            });
        };
        if &session.scope != ctx.scope {
            return Err(FileStreamError::Forbidden {
                message: "upload belongs to a different scope".to_owned(),
            });
        }
        if offset != session.received_bytes {
            return Err(FileStreamError::BadRequest {
                message: format!(
                    "chunk offset mismatch: expected {}, got {offset}",
                    session.received_bytes
                ),
            });
        }
        let next_total = session.received_bytes.saturating_add(bytes.len() as u64);
        if next_total > MAX_UPLOAD_BYTES || session.total_bytes.is_some_and(|cap| next_total > cap) {
            guard.remove(upload_id);
            return Err(FileStreamError::BadRequest {
                message: "upload chunk exceeds declared or maximum byte limit".to_owned(),
            });
        }
        let Some(file) = session.file.as_mut() else {
            return Err(FileStreamError::Io {
                message: "staging file already closed".to_owned(),
            });
        };
        if let Err(err) = file.write_all(bytes) {
            guard.remove(upload_id);
            return Err(FileStreamError::Io {
                message: format!("failed writing upload chunk: {err}"),
            });
        }
        session.hasher.update(bytes);
        session.received_bytes = next_total;
        Ok(session.progress("uploading"))
    }

    pub fn finish(
        &self,
        ctx: &FileStreamContext<'_>,
        upload_id: &str,
    ) -> Result<UploadFinalizeResult, FileStreamError> {
        if let Err(err) = ctx.checker.check_write(ctx.scope) {
            self.discard_session(upload_id);
            return Err(err);
        }
        let mut session = self.take_owned_session(upload_id, ctx.scope)?;
        let digest_hex = session.verify_and_sync()?;
        let (final_path, final_name, renamed) = resolve_destination_path(
            &session.target_dir_abs,
            &session.filename,
            session.conflict,
            ctx.protected,
        )?;
        // Promote atomically via rustix::fs::rename (never std::fs::rename).
        atomic_rename(&session.staging_path, &final_path).map_err(|err| FileStreamError::Io {
            message: format!("atomic promote failed: {err}"),
        })?;
        session.finalized = true;
        let path = if session.target_dir_rel.is_empty() {
            final_name.clone()
        } else {
            format!("{}/{final_name}", session.target_dir_rel)
        };
        Ok(UploadFinalizeResult {
            upload_id: session.upload_id.clone(),
            machine_id: session.scope.machine_id.clone(),
            dir: session.target_dir_rel.clone(),
            path,
            name: final_name,
            size: session.received_bytes,
            sha256: digest_hex,
            renamed,
        })
    }

    pub fn cancel(&self, ctx: &FileStreamContext<'_>, upload_id: &str) -> Result<bool, FileStreamError> {
        let mut guard = self.sessions.lock().map_err(|_| FileStreamError::Io {
            message: "upload session lock poisoned".to_owned(),
        })?;
        let Some(existing) = guard.get(upload_id) else {
            return Ok(false);
        };
        if &existing.scope != ctx.scope {
            return Err(FileStreamError::Forbidden {
                message: "upload belongs to a different scope".to_owned(),
            });
        }
        Ok(guard.remove(upload_id).is_some())
    }

    pub fn abort_for_lease(&self, work_lease_id: &MachineLeaseId) -> usize {
        let Ok(mut guard) = self.sessions.lock() else {
            return 0;
        };
        let before = guard.len();
        guard.retain(|_, s| &s.scope.work_lease_id != work_lease_id);
        before - guard.len()
    }

    fn allocate_upload_id(&self) -> String {
        let seq = self.next_id.fetch_add(1, Ordering::SeqCst);
        let mut rand_bytes = [0u8; 8];
        if getrandom::fill(&mut rand_bytes).is_err() {
            rand_bytes = seq.to_le_bytes();
        }
        let suffix = format_sha256_hex(&rand_bytes);
        format!("up-{seq}-{suffix}")
    }

    fn discard_session(&self, upload_id: &str) {
        if let Ok(mut guard) = self.sessions.lock() {
            guard.remove(upload_id);
        }
    }

    fn take_owned_session(&self, upload_id: &str, scope: &FileStreamScope) -> Result<ActiveUpload, FileStreamError> {
        let mut guard = self.sessions.lock().map_err(|_| FileStreamError::Io {
            message: "upload session lock poisoned".to_owned(),
        })?;
        let Some(existing) = guard.get(upload_id) else {
            return Err(FileStreamError::NotFound {
                path: upload_id.to_owned(),
            });
        };
        if &existing.scope != scope {
            return Err(FileStreamError::Forbidden {
                message: "upload belongs to a different scope".to_owned(),
            });
        }
        guard.remove(upload_id).ok_or_else(|| FileStreamError::NotFound {
            path: upload_id.to_owned(),
        })
    }
}

fn relative_dir_str(root: &Path, dir_abs: &Path) -> String {
    let canon_root = fs::canonicalize(root).unwrap_or_else(|_| resolve_best_effort(root));
    dir_abs
        .strip_prefix(&canon_root)
        .ok()
        .map_or_default(|p| p.to_string_lossy().into_owned())
}

fn validate_start_target(ctx: &FileStreamContext<'_>, req: &UploadStartRequest) -> Result<PathBuf, FileStreamError> {
    validate_upload_filename(&req.filename)?;
    if req.total_bytes.is_some_and(|n| n > MAX_UPLOAD_BYTES) {
        return Err(FileStreamError::BadRequest {
            message: format!("upload exceeds maximum size of {MAX_UPLOAD_BYTES} bytes"),
        });
    }
    let target_dir_abs = resolve_scoped_path(ctx.root, ctx.protected, &req.dir)?;
    if !target_dir_abs.is_dir() {
        return Err(FileStreamError::NotFound { path: req.dir.clone() });
    }
    let intended_dest = target_dir_abs.join(&req.filename);
    if ctx.protected.is_protected(&intended_dest) {
        return Err(FileStreamError::ProtectedPath {
            path: req.filename.clone(),
        });
    }
    if req.conflict == ConflictPolicy::Fail && intended_dest.exists() {
        return Err(FileStreamError::Conflict {
            path: req.filename.clone(),
            message: "destination already exists".to_owned(),
        });
    }
    Ok(target_dir_abs)
}

pub fn validate_upload_filename(filename: &str) -> Result<(), FileStreamError> {
    if filename.is_empty()
        || filename == "."
        || filename == ".."
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains('\0')
    {
        return Err(FileStreamError::InvalidPath {
            path: filename.to_owned(),
            reason: "upload filename must be a single safe file name".to_owned(),
        });
    }
    if is_staging_name(filename) {
        return Err(FileStreamError::ProtectedPath {
            path: filename.to_owned(),
        });
    }
    Ok(())
}

pub fn resolve_destination_path(
    dir_abs: &Path,
    filename: &str,
    policy: ConflictPolicy,
    protected: &ProtectedPaths,
) -> Result<(PathBuf, String, bool), FileStreamError> {
    let direct = dir_abs.join(filename);
    if protected.is_protected(&direct) {
        return Err(FileStreamError::ProtectedPath {
            path: filename.to_owned(),
        });
    }
    if !direct.exists() || policy == ConflictPolicy::Overwrite {
        return Ok((direct, filename.to_owned(), false));
    }
    if policy == ConflictPolicy::Fail {
        return Err(FileStreamError::Conflict {
            path: filename.to_owned(),
            message: "destination already exists".to_owned(),
        });
    }
    let (stem, ext) = filename
        .rsplit_once('.')
        .filter(|(s, _)| !s.is_empty())
        .map_or((filename, None), |(s, e)| (s, Some(e)));
    for idx in 1..=9999u32 {
        let candidate_name = match ext {
            Some(e) => format!("{stem} ({idx}).{e}"),
            None => format!("{stem} ({idx})"),
        };
        let candidate = dir_abs.join(&candidate_name);
        if !candidate.exists() && !protected.is_protected(&candidate) {
            return Ok((candidate, candidate_name, true));
        }
    }
    Err(FileStreamError::Conflict {
        path: filename.to_owned(),
        message: "unable to allocate unique renamed filename".to_owned(),
    })
}

pub fn format_sha256_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    out
}
