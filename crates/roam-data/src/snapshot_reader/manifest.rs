use crate::snapshot_reader::SnapshotError;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

pub const BACKUP_SCHEMA_VERSION: u32 = 1;
pub const MANIFEST_FILENAME: &str = "manifest.json";
pub const PAYLOAD_DIRNAME: &str = "files";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupTargetKind {
    Sqlite,
    Blob,
    Config,
    SecretBundle,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupTargetEntry {
    pub relative_path: String,
    pub size: u64,
    pub sha256: String,
    pub kind: BackupTargetKind,
    #[serde(default)]
    pub compressed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupManifest {
    pub schema_version: u32,
    pub device_id: String,
    pub created_at_ms: u64,
    #[serde(default)]
    pub encryption_key_fingerprint: Option<String>,
    #[serde(default)]
    pub barrier_epoch: u64,
    pub targets: Vec<BackupTargetEntry>,
}

impl BackupManifest {
    pub fn canonicalize(&mut self) {
        self.targets.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    }

    pub fn validate_structure(&self) -> Result<(), SnapshotError> {
        if self.schema_version != BACKUP_SCHEMA_VERSION {
            return Err(SnapshotError::UnsupportedSchemaVersion {
                found: self.schema_version,
                supported: BACKUP_SCHEMA_VERSION,
            });
        }
        if self.device_id.trim().is_empty() {
            return Err(SnapshotError::InvalidManifest("deviceId must not be empty".to_owned()));
        }
        let mut seen = BTreeSet::new();
        for entry in &self.targets {
            validate_relative_path(&entry.relative_path)?;
            if !seen.insert(entry.relative_path.as_str()) {
                return Err(SnapshotError::DuplicateTarget(entry.relative_path.clone()));
            }
            if entry.sha256.len() != 64 || !entry.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(SnapshotError::InvalidManifest(format!(
                    "target {} has invalid sha256 digest",
                    entry.relative_path
                )));
            }
        }
        Ok(())
    }

    pub fn total_bytes(&self) -> u64 {
        self.targets.iter().fold(0u64, |acc, e| acc.saturating_add(e.size))
    }
}

pub fn validate_relative_path(raw: &str) -> Result<PathBuf, SnapshotError> {
    if raw.is_empty() {
        return Err(SnapshotError::UnsafePath {
            path: raw.to_owned(),
            reason: "path is empty".to_owned(),
        });
    }
    if raw.bytes().any(|b| b == 0) {
        return Err(SnapshotError::UnsafePath {
            path: raw.to_owned(),
            reason: "path contains NUL byte".to_owned(),
        });
    }
    if raw.contains('\\') {
        return Err(SnapshotError::UnsafePath {
            path: raw.to_owned(),
            reason: "backslashes are not permitted in archive paths".to_owned(),
        });
    }
    if raw.starts_with('/') {
        return Err(SnapshotError::UnsafePath {
            path: raw.to_owned(),
            reason: "absolute paths are forbidden".to_owned(),
        });
    }
    let path = Path::new(raw);
    let mut normalized = PathBuf::new();
    let mut count = 0usize;
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                if part.is_empty() {
                    return Err(SnapshotError::UnsafePath {
                        path: raw.to_owned(),
                        reason: "empty path component".to_owned(),
                    });
                }
                normalized.push(part);
                count += 1;
            }
            Component::ParentDir => {
                return Err(SnapshotError::UnsafePath {
                    path: raw.to_owned(),
                    reason: "parent directory traversal (..) is forbidden".to_owned(),
                });
            }
            Component::CurDir => {
                return Err(SnapshotError::UnsafePath {
                    path: raw.to_owned(),
                    reason: "current directory (.) segment is forbidden".to_owned(),
                });
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(SnapshotError::UnsafePath {
                    path: raw.to_owned(),
                    reason: "root or drive prefix is forbidden".to_owned(),
                });
            }
        }
    }
    if count == 0 {
        return Err(SnapshotError::UnsafePath {
            path: raw.to_owned(),
            reason: "no normal path components".to_owned(),
        });
    }
    Ok(normalized)
}
