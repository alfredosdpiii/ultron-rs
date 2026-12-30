//! Chunked attachment upload (incremental SHA-256 + hard size bounds) and bounded download stream.

use super::store::{
    AttachmentError, AttachmentId, AttachmentMeta, AttachmentStoreInner, blob_rel_path, blob_shard_dir,
    format_sha256_hex, meta_rel_path, meta_shard_dir,
};
use crate::files::{SyncFileReader, SyncFileSystem};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;

pub(crate) struct UploadInit {
    pub(crate) inner: Arc<AttachmentStoreInner>,
    pub(crate) upload_id: String,
    pub(crate) staging_rel: PathBuf,
    pub(crate) owner_scope: String,
    pub(crate) content_type: String,
    pub(crate) expected_sha256: Option<String>,
    pub(crate) created_at_ms: u64,
}

/// Active chunked upload enforcing `max_chunk_bytes` and `max_bytes` before writing to disk.
pub struct UploadSession {
    inner: Arc<AttachmentStoreInner>,
    upload_id: String,
    staging_rel: PathBuf,
    owner_scope: String,
    content_type: String,
    expected_sha256: Option<String>,
    created_at_ms: u64,
    hasher: Sha256,
    bytes_written: u64,
    staging_written: bool,
    finished: bool,
}

impl UploadSession {
    pub(crate) fn new(init: UploadInit) -> Self {
        Self {
            inner: init.inner,
            upload_id: init.upload_id,
            staging_rel: init.staging_rel,
            owner_scope: init.owner_scope,
            content_type: init.content_type,
            expected_sha256: init.expected_sha256,
            created_at_ms: init.created_at_ms,
            hasher: Sha256::new(),
            bytes_written: 0,
            staging_written: false,
            finished: false,
        }
    }

    pub fn upload_id(&self) -> &str {
        &self.upload_id
    }

    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    /// Append one binary chunk, verifying `max_chunk_bytes` and `max_bytes` BEFORE touching disk or memory.
    pub fn write_chunk(&mut self, chunk: &[u8]) -> Result<u64, AttachmentError> {
        if self.finished {
            return Err(AttachmentError::InvalidState(
                "upload session is already closed".to_owned(),
            ));
        }
        let limits = self.inner.limits;
        if chunk.len() > limits.max_chunk_bytes {
            self.cleanup_aborted();
            return Err(AttachmentError::ChunkTooLarge {
                bytes: chunk.len(),
                max_chunk_bytes: limits.max_chunk_bytes,
            });
        }
        let next_total =
            self.bytes_written
                .checked_add(chunk.len() as u64)
                .ok_or(AttachmentError::MaxBytesExceeded {
                    bytes: u64::MAX,
                    max_bytes: limits.max_bytes,
                })?;
        if next_total > limits.max_bytes {
            self.cleanup_aborted();
            return Err(AttachmentError::MaxBytesExceeded {
                bytes: next_total,
                max_bytes: limits.max_bytes,
            });
        }

        if let Err(err) = self.inner.fs.append_file(&self.staging_rel, chunk) {
            self.cleanup_aborted();
            return Err(AttachmentError::File(err));
        }
        self.staging_written = true;
        self.hasher.update(chunk);
        self.bytes_written = next_total;
        Ok(self.bytes_written)
    }

    /// Verify final SHA-256 digest and atomically promote the staged blob and metadata into place.
    pub fn finalize(mut self) -> Result<(AttachmentId, AttachmentMeta), AttachmentError> {
        if self.finished {
            return Err(AttachmentError::InvalidState(
                "upload session is already closed".to_owned(),
            ));
        }
        let digest = format_sha256_hex(&self.hasher.clone().finalize());
        if let Some(expected) = &self.expected_sha256
            && expected != &digest
        {
            let expected_copy = expected.clone();
            self.cleanup_aborted();
            return Err(AttachmentError::DigestMismatch {
                expected: expected_copy,
                actual: digest,
            });
        }

        if !self.staging_written
            && let Err(err) = self.inner.fs.append_file(&self.staging_rel, &[])
        {
            self.cleanup_aborted();
            return Err(AttachmentError::File(err));
        }
        self.staging_written = true;

        let id = AttachmentId::parse(&digest)?;
        let blob_dir = blob_shard_dir(&id);
        let meta_dir = meta_shard_dir(&id);
        let blob_dst = blob_rel_path(&id);
        let meta_dst = meta_rel_path(&id);

        let promote = (|| -> Result<AttachmentMeta, AttachmentError> {
            self.inner.fs.flush_file(&self.staging_rel)?;
            self.inner.fs.create_dir(&blob_dir, true)?;
            self.inner.fs.create_dir(&meta_dir, true)?;
            self.inner.fs.rename_file(&self.staging_rel, &blob_dst)?;
            self.staging_written = false;

            let meta = AttachmentMeta {
                sha256: digest.clone(),
                size_bytes: self.bytes_written,
                content_type: self.content_type.clone(),
                owner_scope: self.owner_scope.clone(),
                created_at_ms: self.created_at_ms,
            };
            let meta_bytes =
                serde_json::to_vec(&meta).map_err(|err| AttachmentError::Serialization(err.to_string()))?;
            self.inner.fs.atomic_write_file(&meta_dst, &meta_bytes)?;
            Ok(meta)
        })();

        match promote {
            Ok(meta) => {
                self.finished = true;
                self.inner.release_upload(&self.upload_id);
                Ok((id, meta))
            }
            Err(err) => {
                self.cleanup_aborted();
                Err(err)
            }
        }
    }

    /// Abort the upload, deleting any staging file and releasing the active upload slot.
    pub fn abort(mut self) -> Result<(), AttachmentError> {
        self.cleanup_aborted();
        Ok(())
    }

    fn cleanup_aborted(&mut self) {
        if !self.finished {
            self.finished = true;
            if self.staging_written {
                let _ = self.inner.fs.remove(&self.staging_rel, false, true);
                self.staging_written = false;
            }
            self.inner.release_upload(&self.upload_id);
        }
    }
}

impl Drop for UploadSession {
    fn drop(&mut self) {
        self.cleanup_aborted();
    }
}

/// Bounded streaming downloader yielding fixed-size chunks from a verified [`SyncFileReader`].
pub struct AttachmentDownloadStream {
    meta: AttachmentMeta,
    reader: Box<dyn SyncFileReader>,
    chunk_size: usize,
    offset: u64,
    hasher: Sha256,
    verified: bool,
}

impl AttachmentDownloadStream {
    pub(crate) fn new(meta: AttachmentMeta, reader: Box<dyn SyncFileReader>, chunk_size: usize) -> Self {
        Self {
            meta,
            reader,
            chunk_size: chunk_size.max(1),
            offset: 0,
            hasher: Sha256::new(),
            verified: false,
        }
    }

    pub fn meta(&self) -> &AttachmentMeta {
        &self.meta
    }

    /// Read the next bounded chunk; verifies the full SHA-256 digest when reaching EOF.
    pub fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, AttachmentError> {
        if self.offset >= self.meta.size_bytes {
            self.verify_complete()?;
            return Ok(None);
        }
        let remaining = self.meta.size_bytes - self.offset;
        let to_read = usize::try_from(remaining.min(self.chunk_size as u64)).unwrap_or(self.chunk_size);
        let bytes = self.reader.read_at(self.offset, to_read)?;
        if bytes.is_empty() && remaining > 0 {
            return Err(AttachmentError::InvalidState(
                "attachment truncated before declared size".to_owned(),
            ));
        }
        self.offset += bytes.len() as u64;
        self.hasher.update(&bytes);
        if self.offset >= self.meta.size_bytes {
            self.verify_complete()?;
        }
        Ok(Some(bytes))
    }

    fn verify_complete(&mut self) -> Result<(), AttachmentError> {
        if self.verified {
            return Ok(());
        }
        let actual = format_sha256_hex(&self.hasher.clone().finalize());
        if actual != self.meta.sha256 {
            return Err(AttachmentError::DigestMismatch {
                expected: self.meta.sha256.clone(),
                actual,
            });
        }
        self.verified = true;
        Ok(())
    }
}
