//! Consistent backup archive manifest, strict path/checksum verification, and streaming snapshot reader.

pub mod manifest;
pub mod reader;
pub mod verifier;

pub use manifest::{
    BACKUP_SCHEMA_VERSION, BackupManifest, BackupTargetEntry, BackupTargetKind, MANIFEST_FILENAME, PAYLOAD_DIRNAME,
    validate_relative_path,
};
pub use reader::{ExtractOptions, ExtractReport, SnapshotArchiveReader, SnapshotArchiveWriter};
pub use verifier::{VerifiedArchive, compute_file_sha256, verify_archive_directory, verify_no_symlink_escape};

use std::fmt;
use std::path::PathBuf;

#[derive(Debug)]
pub enum SnapshotError {
    Io {
        path: PathBuf,
        message: String,
    },
    InvalidManifest(String),
    UnsupportedSchemaVersion {
        found: u32,
        supported: u32,
    },
    UnsafePath {
        path: String,
        reason: String,
    },
    DuplicateTarget(String),
    SymlinkEscape {
        path: PathBuf,
    },
    KeyFingerprintMismatch {
        expected: String,
        found: String,
    },
    MissingPayload {
        relative_path: String,
    },
    SizeMismatch {
        relative_path: String,
        expected: u64,
        actual: u64,
    },
    ChecksumMismatch {
        relative_path: String,
        expected: String,
        actual: String,
    },
    SpaceLimitExceeded {
        limit_bytes: u64,
        attempted_bytes: u64,
    },
    InvalidCompression {
        relative_path: String,
        message: String,
    },
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, message } => write!(f, "snapshot I/O error at {}: {message}", path.display()),
            Self::InvalidManifest(msg) => write!(f, "invalid backup manifest: {msg}"),
            Self::UnsupportedSchemaVersion { found, supported } => {
                write!(f, "unsupported backup schema version {found} (supported: {supported})")
            }
            Self::UnsafePath { path, reason } => write!(f, "unsafe backup path {path:?}: {reason}"),
            Self::DuplicateTarget(path) => write!(f, "duplicate backup target path: {path}"),
            Self::SymlinkEscape { path } => write!(f, "symlink escape rejected at {}", path.display()),
            Self::KeyFingerprintMismatch { expected, found } => {
                write!(
                    f,
                    "encryption key fingerprint mismatch: expected {expected}, found {found}"
                )
            }
            Self::MissingPayload { relative_path } => write!(f, "missing backup payload file: {relative_path}"),
            Self::SizeMismatch {
                relative_path,
                expected,
                actual,
            } => write!(
                f,
                "backup payload size mismatch for {relative_path}: expected {expected} bytes, got {actual}"
            ),
            Self::ChecksumMismatch {
                relative_path,
                expected,
                actual,
            } => write!(
                f,
                "backup payload SHA-256 mismatch for {relative_path}: expected {expected}, got {actual}"
            ),
            Self::SpaceLimitExceeded {
                limit_bytes,
                attempted_bytes,
            } => write!(
                f,
                "backup space limit exceeded: attempted {attempted_bytes} bytes with limit {limit_bytes}"
            ),
            Self::InvalidCompression { relative_path, message } => {
                write!(f, "corrupt compressed payload {relative_path}: {message}")
            }
        }
    }
}

impl std::error::Error for SnapshotError {}
