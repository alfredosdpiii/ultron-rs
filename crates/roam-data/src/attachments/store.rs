//! Content-addressed binary attachment store with authorization hooks, range reads, and orphan GC.

use super::stream::{AttachmentDownloadStream, UploadInit, UploadSession};
use crate::files::{FileError, LocalSyncFileSystem, SyncFileKind, SyncFileSystem};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const BLOBS_DIR: &str = "blobs";
const META_DIR: &str = "meta";
const STAGING_DIR: &str = "staging";

/// Validated lowercase 64-character hex SHA-256 content identifier.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct AttachmentId(String);

impl AttachmentId {
    pub fn parse(raw: &str) -> Result<Self, AttachmentError> {
        if raw.len() != 64 || !raw.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
            return Err(AttachmentError::InvalidId(raw.to_owned()));
        }
        Ok(Self(raw.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn shard(&self) -> &str {
        &self.0[..2]
    }
}

impl fmt::Display for AttachmentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Metadata persisted alongside each content-addressed attachment blob.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentMeta {
    pub sha256: String,
    pub size_bytes: u64,
    pub content_type: String,
    pub owner_scope: String,
    pub created_at_ms: u64,
}

/// Size and concurrency caps enforced by [`AttachmentStore`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttachmentLimits {
    pub max_bytes: u64,
    pub max_chunk_bytes: usize,
    pub max_concurrent_uploads: usize,
}

impl Default for AttachmentLimits {
    fn default() -> Self {
        Self {
            max_bytes: 32 * 1024 * 1024,
            max_chunk_bytes: 1024 * 1024,
            max_concurrent_uploads: 32,
        }
    }
}

/// Half-open byte range `[start, end)` for bounds-checked attachment reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByteRange {
    pub start: u64,
    pub end: u64,
}

impl ByteRange {
    pub const fn new(start: u64, end: u64) -> Self {
        Self { start, end }
    }

    pub fn len(&self) -> u64 {
        self.end.saturating_sub(self.start)
    }

    pub fn is_empty(&self) -> bool {
        self.start >= self.end
    }
}

/// Operation evaluated by [`AttachmentAuthorizer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachmentAction {
    Upload,
    Download,
    RangeRead,
    Delete,
}

/// Caller identity and scope presented to [`AttachmentAuthorizer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentContext {
    pub principal: Option<String>,
    pub scope: String,
}

impl AttachmentContext {
    pub fn new(scope: impl Into<String>, principal: Option<String>) -> Self {
        Self {
            principal,
            scope: scope.into(),
        }
    }
}

/// Pluggable authorization policy guarding upload, download, range read, and delete operations.
pub trait AttachmentAuthorizer: Send + Sync {
    fn authorize(
        &self,
        ctx: &AttachmentContext,
        action: AttachmentAction,
        id: Option<&AttachmentId>,
        meta: Option<&AttachmentMeta>,
    ) -> Result<(), AttachmentError>;
}

/// Authorizer allowing every operation (intended for trusted local harnesses).
#[derive(Clone, Copy, Debug, Default)]
pub struct AllowAllAuthorizer;

impl AttachmentAuthorizer for AllowAllAuthorizer {
    fn authorize(
        &self,
        _ctx: &AttachmentContext,
        _action: AttachmentAction,
        _id: Option<&AttachmentId>,
        _meta: Option<&AttachmentMeta>,
    ) -> Result<(), AttachmentError> {
        Ok(())
    }
}

/// Scope-based authorizer mapping principals to allowed scopes and enforcing owner-scope isolation.
#[derive(Clone, Debug, Default)]
pub struct ScopeAuthorizer {
    principal_scopes: HashMap<String, HashSet<String>>,
    readonly_principals: HashSet<String>,
}

impl ScopeAuthorizer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn grant_scope(mut self, principal: impl Into<String>, scope: impl Into<String>) -> Self {
        self.principal_scopes
            .entry(principal.into())
            .or_default()
            .insert(scope.into());
        self
    }

    pub fn mark_readonly(mut self, principal: impl Into<String>) -> Self {
        self.readonly_principals.insert(principal.into());
        self
    }
}

impl AttachmentAuthorizer for ScopeAuthorizer {
    fn authorize(
        &self,
        ctx: &AttachmentContext,
        action: AttachmentAction,
        _id: Option<&AttachmentId>,
        meta: Option<&AttachmentMeta>,
    ) -> Result<(), AttachmentError> {
        let Some(principal) = ctx.principal.as_deref() else {
            return Err(AttachmentError::Unauthorized(
                "missing principal for scope-authorized attachment request".to_owned(),
            ));
        };
        let allowed = self
            .principal_scopes
            .get(principal)
            .is_some_and(|scopes| scopes.contains(&ctx.scope));
        if !allowed {
            return Err(AttachmentError::Unauthorized(format!(
                "principal '{principal}' is not authorized for scope '{}'",
                ctx.scope
            )));
        }
        if matches!(action, AttachmentAction::Upload | AttachmentAction::Delete)
            && self.readonly_principals.contains(principal)
        {
            return Err(AttachmentError::Unauthorized(format!(
                "principal '{principal}' is read-only"
            )));
        }
        if let Some(meta) = meta
            && meta.owner_scope != ctx.scope
        {
            return Err(AttachmentError::Unauthorized(format!(
                "attachment belongs to scope '{}', not '{}'",
                meta.owner_scope, ctx.scope
            )));
        }
        Ok(())
    }
}

/// Summary returned by [`AttachmentStore::gc_orphans`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GcReport {
    pub staging_removed: usize,
    pub blobs_removed: usize,
    pub meta_removed: usize,
    pub bytes_reclaimed: u64,
}

/// Errors returned by [`AttachmentStore`] and [`UploadSession`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttachmentError {
    InvalidId(String),
    NotFound(String),
    Unauthorized(String),
    MaxBytesExceeded { bytes: u64, max_bytes: u64 },
    ChunkTooLarge { bytes: usize, max_chunk_bytes: usize },
    TooManyConcurrentUploads { max_concurrent_uploads: usize },
    InvalidRange { start: u64, end: u64, size_bytes: u64 },
    DigestMismatch { expected: String, actual: String },
    InvalidState(String),
    Serialization(String),
    File(FileError),
}

impl From<FileError> for AttachmentError {
    fn from(value: FileError) -> Self {
        Self::File(value)
    }
}

impl fmt::Display for AttachmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidId(id) => write!(f, "invalid sha256 attachment id '{id}'"),
            Self::NotFound(id) => write!(f, "attachment '{id}' not found"),
            Self::Unauthorized(msg) => write!(f, "unauthorized attachment operation: {msg}"),
            Self::MaxBytesExceeded { bytes, max_bytes } => {
                write!(f, "attachment size {bytes} bytes exceeds limit {max_bytes}")
            }
            Self::ChunkTooLarge { bytes, max_chunk_bytes } => {
                write!(f, "chunk size {bytes} bytes exceeds limit {max_chunk_bytes}")
            }
            Self::TooManyConcurrentUploads { max_concurrent_uploads } => {
                write!(f, "concurrent upload limit ({max_concurrent_uploads}) reached")
            }
            Self::InvalidRange { start, end, size_bytes } => {
                write!(f, "invalid byte range [{start}, {end}) for size {size_bytes}")
            }
            Self::DigestMismatch { expected, actual } => {
                write!(f, "sha256 digest mismatch: expected {expected}, got {actual}")
            }
            Self::InvalidState(msg) => write!(f, "invalid attachment state: {msg}"),
            Self::Serialization(msg) => write!(f, "attachment metadata error: {msg}"),
            Self::File(err) => write!(f, "attachment file error: {err}"),
        }
    }
}

impl std::error::Error for AttachmentError {}

pub(crate) struct AttachmentStoreInner {
    pub(crate) fs: LocalSyncFileSystem,
    pub(crate) limits: AttachmentLimits,
    authorizer: Arc<dyn AttachmentAuthorizer>,
    active_uploads: Mutex<HashMap<String, u64>>,
    next_upload_seq: AtomicU64,
}

impl AttachmentStoreInner {
    pub(crate) fn release_upload(&self, upload_id: &str) {
        self.active_uploads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(upload_id);
    }
}

/// Content-addressed binary attachment store built on [`LocalSyncFileSystem`].
#[derive(Clone)]
pub struct AttachmentStore {
    inner: Arc<AttachmentStoreInner>,
}

impl AttachmentStore {
    /// Open or initialize an attachment store rooted at `root` (an existing directory).
    pub fn open(
        root: impl AsRef<Path>,
        limits: AttachmentLimits,
        authorizer: Arc<dyn AttachmentAuthorizer>,
    ) -> Result<Self, AttachmentError> {
        let fs = LocalSyncFileSystem::open(root)?.with_max_read_bytes(limits.max_chunk_bytes.max(1024 * 1024));
        fs.create_dir(Path::new(BLOBS_DIR), true)?;
        fs.create_dir(Path::new(META_DIR), true)?;
        fs.create_dir(Path::new(STAGING_DIR), true)?;
        Ok(Self {
            inner: Arc::new(AttachmentStoreInner {
                fs,
                limits,
                authorizer,
                active_uploads: Mutex::new(HashMap::new()),
                next_upload_seq: AtomicU64::new(1),
            }),
        })
    }

    pub fn limits(&self) -> AttachmentLimits {
        self.inner.limits
    }

    pub fn active_upload_count(&self) -> usize {
        self.inner
            .active_uploads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Start a chunked binary upload after authorization, declared-size, and concurrency checks.
    pub fn begin_upload(
        &self,
        ctx: &AttachmentContext,
        content_type: impl Into<String>,
        expected_sha256: Option<String>,
        declared_size: Option<u64>,
        now_ms: u64,
    ) -> Result<UploadSession, AttachmentError> {
        if ctx.scope.is_empty() {
            return Err(AttachmentError::Unauthorized("empty attachment scope".to_owned()));
        }
        self.inner
            .authorizer
            .authorize(ctx, AttachmentAction::Upload, None, None)?;

        if let Some(expected) = &expected_sha256 {
            let _ = AttachmentId::parse(expected)?;
        }
        if let Some(size) = declared_size
            && size > self.inner.limits.max_bytes
        {
            return Err(AttachmentError::MaxBytesExceeded {
                bytes: size,
                max_bytes: self.inner.limits.max_bytes,
            });
        }

        let seq = self.inner.next_upload_seq.fetch_add(1, Ordering::Relaxed);
        let upload_id = format!("u{now_ms}_{seq}");
        {
            let mut active = self
                .inner
                .active_uploads
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if active.len() >= self.inner.limits.max_concurrent_uploads.max(1) {
                return Err(AttachmentError::TooManyConcurrentUploads {
                    max_concurrent_uploads: self.inner.limits.max_concurrent_uploads.max(1),
                });
            }
            active.insert(upload_id.clone(), now_ms);
        }

        let staging_rel = PathBuf::from(STAGING_DIR).join(format!("{upload_id}.part"));
        Ok(UploadSession::new(UploadInit {
            inner: self.inner.clone(),
            upload_id,
            staging_rel,
            owner_scope: ctx.scope.clone(),
            content_type: content_type.into(),
            expected_sha256,
            created_at_ms: now_ms,
        }))
    }

    /// Read attachment metadata after authorization.
    pub fn metadata(&self, ctx: &AttachmentContext, id: &AttachmentId) -> Result<AttachmentMeta, AttachmentError> {
        let meta = self.read_meta_unchecked(id)?;
        self.inner
            .authorizer
            .authorize(ctx, AttachmentAction::Download, Some(id), Some(&meta))?;
        Ok(meta)
    }

    /// Perform a bounds-checked half-open range read `[range.start, range.end)`.
    pub fn read_range(
        &self,
        ctx: &AttachmentContext,
        id: &AttachmentId,
        range: ByteRange,
    ) -> Result<Vec<u8>, AttachmentError> {
        let meta = self.read_meta_unchecked(id)?;
        self.inner
            .authorizer
            .authorize(ctx, AttachmentAction::RangeRead, Some(id), Some(&meta))?;

        if range.start > range.end || range.end > meta.size_bytes {
            return Err(AttachmentError::InvalidRange {
                start: range.start,
                end: range.end,
                size_bytes: meta.size_bytes,
            });
        }
        let len = range.len();
        if len > self.inner.limits.max_chunk_bytes as u64 {
            return Err(AttachmentError::ChunkTooLarge {
                bytes: usize::try_from(len).unwrap_or(usize::MAX),
                max_chunk_bytes: self.inner.limits.max_chunk_bytes,
            });
        }
        if len == 0 {
            return Ok(Vec::new());
        }
        let mut reader = self.inner.fs.open_binary_reader(&blob_rel_path(id), true)?;
        let data = reader.read_at(range.start, usize::try_from(len).unwrap_or(0))?;
        reader.close()?;
        Ok(data)
    }

    /// Open a bounded streaming downloader that verifies SHA-256 on completion.
    pub fn open_download(
        &self,
        ctx: &AttachmentContext,
        id: &AttachmentId,
        chunk_size: usize,
    ) -> Result<AttachmentDownloadStream, AttachmentError> {
        let meta = self.read_meta_unchecked(id)?;
        self.inner
            .authorizer
            .authorize(ctx, AttachmentAction::Download, Some(id), Some(&meta))?;
        let bounded_chunk = chunk_size.max(1).min(self.inner.limits.max_chunk_bytes.max(1));
        let reader = self.inner.fs.open_binary_reader(&blob_rel_path(id), true)?;
        Ok(AttachmentDownloadStream::new(meta, reader, bounded_chunk))
    }

    /// Delete an attachment blob and metadata after authorization.
    pub fn delete(&self, ctx: &AttachmentContext, id: &AttachmentId) -> Result<bool, AttachmentError> {
        let meta = match self.read_meta_unchecked(id) {
            Ok(meta) => meta,
            Err(AttachmentError::NotFound(_)) => return Ok(false),
            Err(err) => return Err(err),
        };
        self.inner
            .authorizer
            .authorize(ctx, AttachmentAction::Delete, Some(id), Some(&meta))?;
        self.inner.fs.remove(&blob_rel_path(id), false, true)?;
        self.inner.fs.remove(&meta_rel_path(id), false, true)?;
        Ok(true)
    }

    /// Mark-and-sweep garbage collector removing stale staging files and unreferenced blobs beyond `grace_window_ms`.
    pub fn gc_orphans(
        &self,
        referenced: &BTreeSet<AttachmentId>,
        now_ms: u64,
        grace_window_ms: u64,
    ) -> Result<GcReport, AttachmentError> {
        let mut report = GcReport::default();
        self.sweep_abandoned_staging(now_ms, grace_window_ms, &mut report)?;
        let mut candidates = BTreeSet::new();
        self.collect_ids_in_base(BLOBS_DIR, ".bin", &mut candidates)?;
        self.collect_ids_in_base(META_DIR, ".json", &mut candidates)?;
        self.sweep_unreferenced_ids(&candidates, referenced, now_ms, grace_window_ms, &mut report)?;
        Ok(report)
    }

    fn sweep_abandoned_staging(
        &self,
        now_ms: u64,
        grace_window_ms: u64,
        report: &mut GcReport,
    ) -> Result<(), AttachmentError> {
        let active: HashSet<String> = self
            .inner
            .active_uploads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
            .cloned()
            .collect();
        for entry in self.inner.fs.list_dir(Path::new(STAGING_DIR))? {
            if entry.kind != SyncFileKind::File {
                continue;
            }
            let stem = entry.name.strip_suffix(".part").unwrap_or(&entry.name);
            if active.contains(stem) {
                continue;
            }
            let created_ms = parse_staging_created_ms(stem).unwrap_or(0);
            if created_ms.saturating_add(grace_window_ms) > now_ms {
                continue;
            }
            let rel = PathBuf::from(STAGING_DIR).join(&entry.name);
            report.bytes_reclaimed += self.file_size_or_zero(&rel);
            self.inner.fs.remove(&rel, false, true)?;
            report.staging_removed += 1;
        }
        Ok(())
    }

    fn collect_ids_in_base(
        &self,
        base: &str,
        suffix: &str,
        out: &mut BTreeSet<AttachmentId>,
    ) -> Result<(), AttachmentError> {
        for shard in self.inner.fs.list_dir(Path::new(base))? {
            if shard.kind != SyncFileKind::Directory {
                continue;
            }
            let shard_rel = PathBuf::from(base).join(&shard.name);
            for file in self.inner.fs.list_dir(&shard_rel)? {
                if file.kind == SyncFileKind::File
                    && let Some(hex) = file.name.strip_suffix(suffix)
                    && let Ok(id) = AttachmentId::parse(hex)
                {
                    out.insert(id);
                }
            }
        }
        Ok(())
    }

    fn sweep_unreferenced_ids(
        &self,
        candidates: &BTreeSet<AttachmentId>,
        referenced: &BTreeSet<AttachmentId>,
        now_ms: u64,
        grace_window_ms: u64,
        report: &mut GcReport,
    ) -> Result<(), AttachmentError> {
        for id in candidates {
            if referenced.contains(id) {
                continue;
            }
            let (created_at_ms, has_meta) = match self.read_meta_unchecked(id) {
                Ok(meta) => (meta.created_at_ms, true),
                Err(AttachmentError::NotFound(_)) => (0, false),
                Err(err) => return Err(err),
            };
            if created_at_ms.saturating_add(grace_window_ms) > now_ms {
                continue;
            }
            let blob_path = blob_rel_path(id);
            if let Ok(reader) = self.inner.fs.open_binary_reader(&blob_path, true) {
                report.bytes_reclaimed += reader.size();
                let _ = reader.close();
                self.inner.fs.remove(&blob_path, false, true)?;
                report.blobs_removed += 1;
            }
            if has_meta {
                self.inner.fs.remove(&meta_rel_path(id), false, true)?;
                report.meta_removed += 1;
            }
        }
        Ok(())
    }

    fn file_size_or_zero(&self, rel: &Path) -> u64 {
        match self.inner.fs.open_binary_reader(rel, true) {
            Ok(reader) => {
                let sz = reader.size();
                let _ = reader.close();
                sz
            }
            Err(_) => 0,
        }
    }

    /// List all finalized attachment IDs currently present in metadata storage.
    pub fn list_ids(&self) -> Result<Vec<AttachmentId>, AttachmentError> {
        let mut ids = Vec::new();
        for shard in self.inner.fs.list_dir(Path::new(META_DIR))? {
            if shard.kind != SyncFileKind::Directory {
                continue;
            }
            let shard_rel = PathBuf::from(META_DIR).join(&shard.name);
            for file in self.inner.fs.list_dir(&shard_rel)? {
                if let Some(hex) = file.name.strip_suffix(".json")
                    && let Ok(id) = AttachmentId::parse(hex)
                {
                    ids.push(id);
                }
            }
        }
        ids.sort();
        Ok(ids)
    }

    fn read_meta_unchecked(&self, id: &AttachmentId) -> Result<AttachmentMeta, AttachmentError> {
        let path = meta_rel_path(id);
        let bytes = match self.inner.fs.read_binary_file(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.is_not_found() => return Err(AttachmentError::NotFound(id.to_string())),
            Err(err) => return Err(AttachmentError::File(err)),
        };
        serde_json::from_slice(&bytes).map_err(|err| AttachmentError::Serialization(err.to_string()))
    }
}

/// Compute lowercase hex SHA-256 digest for `data`.
pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    format_sha256_hex(&digest)
}

pub(crate) fn format_sha256_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub(crate) fn blob_shard_dir(id: &AttachmentId) -> PathBuf {
    PathBuf::from(BLOBS_DIR).join(id.shard())
}

pub(crate) fn meta_shard_dir(id: &AttachmentId) -> PathBuf {
    PathBuf::from(META_DIR).join(id.shard())
}

pub(crate) fn blob_rel_path(id: &AttachmentId) -> PathBuf {
    blob_shard_dir(id).join(format!("{}.bin", id.as_str()))
}

pub(crate) fn meta_rel_path(id: &AttachmentId) -> PathBuf {
    meta_shard_dir(id).join(format!("{}.json", id.as_str()))
}

fn parse_staging_created_ms(stem: &str) -> Option<u64> {
    let rest = stem.strip_prefix('u')?;
    let (ts, _) = rest.split_once('_')?;
    ts.parse::<u64>().ok()
}
