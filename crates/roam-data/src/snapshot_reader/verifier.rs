use crate::snapshot_reader::{
    BackupManifest, BackupTargetEntry, MANIFEST_FILENAME, PAYLOAD_DIRNAME, SnapshotError, validate_relative_path,
};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

const STREAM_BUF_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedArchive {
    pub archive_root: PathBuf,
    pub manifest: BackupManifest,
    pub total_verified_bytes: u64,
}

pub(crate) fn io_err(path: &Path, err: io::Error) -> SnapshotError {
    SnapshotError::Io {
        path: path.to_path_buf(),
        message: err.to_string(),
    }
}

pub fn compute_file_sha256(path: &Path) -> Result<(u64, String), SnapshotError> {
    let mut file = File::open(path).map_err(|e| io_err(path, e))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; STREAM_BUF_BYTES];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf).map_err(|e| io_err(path, e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    Ok((total, hex_encode(&hasher.finalize())))
}

pub(crate) fn check_entry_digest(
    entry: &BackupTargetEntry,
    actual_size: u64,
    actual_sha: &str,
) -> Result<(), SnapshotError> {
    if actual_size != entry.size {
        return Err(SnapshotError::SizeMismatch {
            relative_path: entry.relative_path.clone(),
            expected: entry.size,
            actual: actual_size,
        });
    }
    if !actual_sha.eq_ignore_ascii_case(&entry.sha256) {
        return Err(SnapshotError::ChecksumMismatch {
            relative_path: entry.relative_path.clone(),
            expected: entry.sha256.clone(),
            actual: actual_sha.to_owned(),
        });
    }
    Ok(())
}

fn walk_no_symlink(root: &Path, relative: &Path) -> Result<(PathBuf, Option<Metadata>), SnapshotError> {
    let root_meta = fs::symlink_metadata(root).map_err(|e| io_err(root, e))?;
    if root_meta.file_type().is_symlink() {
        return Err(SnapshotError::SymlinkEscape {
            path: root.to_path_buf(),
        });
    }
    let mut current = root.to_path_buf();
    let mut last_meta = Some(root_meta);
    for component in relative.components() {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(SnapshotError::SymlinkEscape { path: current });
                }
                last_meta = Some(meta);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                last_meta = None;
            }
            Err(err) => return Err(io_err(&current, err)),
        }
    }
    Ok((current, last_meta))
}

pub fn verify_no_symlink_escape(root: &Path, relative: &Path) -> Result<PathBuf, SnapshotError> {
    walk_no_symlink(root, relative).map(|(path, _)| path)
}

fn verify_target_entry(payload_root: &Path, entry: &BackupTargetEntry) -> Result<u64, SnapshotError> {
    let rel = validate_relative_path(&entry.relative_path)?;
    let (full_path, meta_opt) = walk_no_symlink(payload_root, &rel)?;
    let Some(meta) = meta_opt else {
        return Err(SnapshotError::MissingPayload {
            relative_path: entry.relative_path.clone(),
        });
    };
    if !meta.file_type().is_file() {
        return Err(SnapshotError::InvalidManifest(format!(
            "payload {} is not a regular file",
            entry.relative_path
        )));
    }
    let (actual_size, actual_sha) = compute_file_sha256(&full_path)?;
    check_entry_digest(entry, actual_size, &actual_sha)?;
    if entry.compressed {
        verify_gzip_stream(&full_path, &entry.relative_path)?;
    }
    Ok(actual_size)
}

pub fn verify_archive_directory(
    archive_root: &Path,
    expected_key_fingerprint: Option<&str>,
) -> Result<VerifiedArchive, SnapshotError> {
    let manifest_path = verify_no_symlink_escape(archive_root, Path::new(MANIFEST_FILENAME))?;
    let raw_manifest = fs::read_to_string(&manifest_path).map_err(|e| io_err(&manifest_path, e))?;
    let manifest: BackupManifest =
        serde_json::from_str(&raw_manifest).map_err(|err| SnapshotError::InvalidManifest(err.to_string()))?;
    manifest.validate_structure()?;
    if let Some(expected) = expected_key_fingerprint {
        let found = manifest.encryption_key_fingerprint.as_deref().unwrap_or("<none>");
        if found != expected {
            return Err(SnapshotError::KeyFingerprintMismatch {
                expected: expected.to_owned(),
                found: found.to_owned(),
            });
        }
    }

    let payload_root = verify_no_symlink_escape(archive_root, Path::new(PAYLOAD_DIRNAME))?;
    let mut total_verified_bytes = 0u64;
    for entry in &manifest.targets {
        let size = verify_target_entry(&payload_root, entry)?;
        total_verified_bytes = total_verified_bytes.saturating_add(size);
    }

    Ok(VerifiedArchive {
        archive_root: archive_root.to_path_buf(),
        manifest,
        total_verified_bytes,
    })
}

fn verify_gzip_stream(path: &Path, relative_path: &str) -> Result<(), SnapshotError> {
    let file = File::open(path).map_err(|e| io_err(path, e))?;
    let mut decoder = GzDecoder::new(file);
    let mut sink = io::sink();
    io::copy(&mut decoder, &mut sink).map_err(|err| SnapshotError::InvalidCompression {
        relative_path: relative_path.to_owned(),
        message: err.to_string(),
    })?;
    Ok(())
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}
