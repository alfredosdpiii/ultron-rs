use crate::snapshot_reader::verifier::{check_entry_digest, hex_encode, io_err};
use crate::snapshot_reader::{
    BACKUP_SCHEMA_VERSION, BackupManifest, BackupTargetEntry, BackupTargetKind, MANIFEST_FILENAME, PAYLOAD_DIRNAME,
    SnapshotError, VerifiedArchive, compute_file_sha256, validate_relative_path, verify_archive_directory,
    verify_no_symlink_escape,
};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const STREAM_BUF_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtractOptions {
    pub max_total_bytes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractReport {
    pub files_extracted: usize,
    pub bytes_written: u64,
}

#[derive(Clone, Debug)]
pub struct SnapshotArchiveReader {
    verified: VerifiedArchive,
}

#[derive(Clone, Copy)]
struct ByteBudget {
    limit: Option<u64>,
    used: u64,
}

impl ByteBudget {
    fn record(&mut self, added: u64) -> Result<(), SnapshotError> {
        self.used = self.used.saturating_add(added);
        if let Some(max_bytes) = self.limit
            && self.used > max_bytes
        {
            return Err(SnapshotError::SpaceLimitExceeded {
                limit_bytes: max_bytes,
                attempted_bytes: self.used,
            });
        }
        Ok(())
    }
}

impl SnapshotArchiveReader {
    pub fn open(archive_root: &Path, expected_key_fingerprint: Option<&str>) -> Result<Self, SnapshotError> {
        let verified = verify_archive_directory(archive_root, expected_key_fingerprint)?;
        Ok(Self { verified })
    }

    pub fn manifest(&self) -> &BackupManifest {
        &self.verified.manifest
    }

    pub fn archive_root(&self) -> &Path {
        &self.verified.archive_root
    }

    pub fn total_verified_bytes(&self) -> u64 {
        self.verified.total_verified_bytes
    }

    pub fn extract_verified_to(
        &self,
        staging_dir: &Path,
        options: &ExtractOptions,
    ) -> Result<ExtractReport, SnapshotError> {
        fs::create_dir_all(staging_dir).map_err(|e| io_err(staging_dir, e))?;
        let payload_root = self.verified.archive_root.join(PAYLOAD_DIRNAME);
        let mut budget = ByteBudget {
            limit: options.max_total_bytes,
            used: 0,
        };
        for entry in &self.verified.manifest.targets {
            extract_one_entry(&payload_root, staging_dir, entry, &mut budget)?;
        }
        Ok(ExtractReport {
            files_extracted: self.verified.manifest.targets.len(),
            bytes_written: budget.used,
        })
    }
}

fn extract_one_entry(
    payload_root: &Path,
    staging_dir: &Path,
    entry: &BackupTargetEntry,
    budget: &mut ByteBudget,
) -> Result<(), SnapshotError> {
    let rel = validate_relative_path(&entry.relative_path)?;
    let src_path = verify_no_symlink_escape(payload_root, &rel)?;
    let dst_path = verify_no_symlink_escape(staging_dir, &rel)?;
    if let Some(parent) = dst_path.parent() {
        fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
    }
    if entry.compressed {
        extract_compressed_entry(&src_path, &dst_path, entry, budget)
    } else {
        let (written, digest) = stream_copy_with_sha256(&src_path, &dst_path, budget)?;
        check_entry_digest(entry, written, &digest)
    }
}

fn copy_reader_bounded<R: Read>(
    reader: &mut R,
    dst_path: &Path,
    budget: &mut ByteBudget,
    mut hasher: Option<&mut Sha256>,
) -> Result<u64, SnapshotError> {
    let mut dst = File::create(dst_path).map_err(|e| io_err(dst_path, e))?;
    let mut buf = [0u8; STREAM_BUF_BYTES];
    let mut written = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(|e| io_err(dst_path, e))?;
        if n == 0 {
            break;
        }
        budget.record(n as u64)?;
        written = written.saturating_add(n as u64);
        if let Some(h) = hasher.as_deref_mut() {
            h.update(&buf[..n]);
        }
        dst.write_all(&buf[..n]).map_err(|e| io_err(dst_path, e))?;
    }
    dst.sync_all().map_err(|e| io_err(dst_path, e))?;
    Ok(written)
}

fn extract_compressed_entry(
    src_path: &Path,
    dst_path: &Path,
    entry: &BackupTargetEntry,
    budget: &mut ByteBudget,
) -> Result<(), SnapshotError> {
    let (raw_bytes, digest) = compute_file_sha256(src_path)?;
    check_entry_digest(entry, raw_bytes, &digest)?;
    let src = File::open(src_path).map_err(|e| io_err(src_path, e))?;
    let mut decoder = GzDecoder::new(src);
    copy_reader_bounded(&mut decoder, dst_path, budget, None).map_err(|err| match err {
        SnapshotError::Io { message, .. } => SnapshotError::InvalidCompression {
            relative_path: entry.relative_path.clone(),
            message,
        },
        other => other,
    })?;
    Ok(())
}

fn stream_copy_with_sha256(
    src_path: &Path,
    dst_path: &Path,
    budget: &mut ByteBudget,
) -> Result<(u64, String), SnapshotError> {
    let mut src = File::open(src_path).map_err(|e| io_err(src_path, e))?;
    let mut hasher = Sha256::new();
    let written = copy_reader_bounded(&mut src, dst_path, budget, Some(&mut hasher))?;
    Ok((written, hex_encode(&hasher.finalize())))
}

pub struct SnapshotArchiveWriter {
    archive_root: PathBuf,
    payload_root: PathBuf,
    manifest: BackupManifest,
    budget: ByteBudget,
}

impl SnapshotArchiveWriter {
    pub fn create(
        archive_root: &Path,
        device_id: impl Into<String>,
        created_at_ms: u64,
        encryption_key_fingerprint: Option<String>,
        barrier_epoch: u64,
        max_total_bytes: Option<u64>,
    ) -> Result<Self, SnapshotError> {
        let payload_root = archive_root.join(PAYLOAD_DIRNAME);
        fs::create_dir_all(&payload_root).map_err(|e| io_err(&payload_root, e))?;
        Ok(Self {
            archive_root: archive_root.to_path_buf(),
            payload_root,
            manifest: BackupManifest {
                schema_version: BACKUP_SCHEMA_VERSION,
                device_id: device_id.into(),
                created_at_ms,
                encryption_key_fingerprint,
                barrier_epoch,
                targets: Vec::new(),
            },
            budget: ByteBudget {
                limit: max_total_bytes,
                used: 0,
            },
        })
    }

    pub fn add_file_from_path(
        &mut self,
        relative_path: &str,
        source_path: &Path,
        kind: BackupTargetKind,
    ) -> Result<BackupTargetEntry, SnapshotError> {
        let rel = validate_relative_path(relative_path)?;
        if self.manifest.targets.iter().any(|t| t.relative_path == relative_path) {
            return Err(SnapshotError::DuplicateTarget(relative_path.to_owned()));
        }
        let dst_path = verify_no_symlink_escape(&self.payload_root, &rel)?;
        if let Some(parent) = dst_path.parent() {
            fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
        }
        let (size, sha256) = stream_copy_with_sha256(source_path, &dst_path, &mut self.budget)?;
        let entry = BackupTargetEntry {
            relative_path: relative_path.to_owned(),
            size,
            sha256,
            kind,
            compressed: false,
        };
        self.manifest.targets.push(entry.clone());
        Ok(entry)
    }

    pub fn finish(mut self) -> Result<BackupManifest, SnapshotError> {
        self.manifest.canonicalize();
        self.manifest.validate_structure()?;
        let manifest_path = self.archive_root.join(MANIFEST_FILENAME);
        let json =
            serde_json::to_vec_pretty(&self.manifest).map_err(|err| SnapshotError::InvalidManifest(err.to_string()))?;
        let mut file = File::create(&manifest_path).map_err(|e| io_err(&manifest_path, e))?;
        file.write_all(&json).map_err(|e| io_err(&manifest_path, e))?;
        file.sync_all().map_err(|e| io_err(&manifest_path, e))?;
        Ok(self.manifest)
    }
}
