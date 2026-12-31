//! Typed builders for versioned Ultron Roam import/migration fixtures and directory digests.

pub mod builders;

use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

/// Pre-reset Ultron Roam build commit pin supported by the v1 importer.
pub const PRE_RESET_BUILD_PIN: &str = "4b44326bab";
/// Chord store schema version written by the last pre-reset build.
pub const PRE_RESET_STORE_SCHEMA: u32 = 3;
/// Chord store schema version written by the reset (v1) build.
pub const RESET_STORE_SCHEMA: u32 = 4;
/// Synthetic secret sentinel embedded in locked-secret fixtures to verify redaction.
pub const LOCKED_SECRET_SENTINEL: &str = "sk-live-DO-NOT-LEAK-9f8e7d6c5b4a";
/// Synthetic vault token sentinel embedded in locked-secret fixtures to verify redaction.
pub const LOCKED_TOKEN_SENTINEL: &str = "roam_tok_SECRET_VALUE_424242";

/// Error returned while building or hashing an import fixture.
#[derive(Debug)]
pub enum FixtureError {
    Io(std::io::Error),
    Sqlite(rusqlite::Error),
    Schema(String),
}

impl fmt::Display for FixtureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "fixture io error: {err}"),
            Self::Sqlite(err) => write!(f, "fixture sqlite error: {err}"),
            Self::Schema(msg) => write!(f, "fixture schema error: {msg}"),
        }
    }
}

impl std::error::Error for FixtureError {}

impl From<std::io::Error> for FixtureError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<rusqlite::Error> for FixtureError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Sqlite(value)
    }
}

/// Summary of a generated import fixture directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FixtureBuildResult {
    pub root: PathBuf,
    pub server_store: PathBuf,
    pub worker_stores: Vec<PathBuf>,
    pub expected_sessions: Vec<String>,
    pub expected_branches: Vec<String>,
}

/// Deterministic cryptographic digest of every file under a directory tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectoryDigest {
    pub files: BTreeMap<String, String>,
    pub root_sha256: String,
}

/// Computes a deterministic SHA-256 digest of all regular files and symlinks under `root`.
pub fn digest_directory(root: &Path) -> Result<DirectoryDigest, FixtureError> {
    let mut files = BTreeMap::new();
    collect_digest(root, root, &mut files)?;
    let mut hasher = Sha256::new();
    for (rel, digest) in &files {
        hasher.update(rel.as_bytes());
        hasher.update(b"=");
        hasher.update(digest.as_bytes());
        hasher.update(
            b"
",
        );
    }
    Ok(DirectoryDigest {
        files,
        root_sha256: hex_lower(&hasher.finalize()),
    })
}

fn collect_digest(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) -> Result<(), FixtureError> {
    if !dir.exists() {
        return Ok(());
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<Result<Vec<_>, _>>()?;
    entries.sort();
    for path in entries {
        record_entry_digest(root, &path, out)?;
    }
    Ok(())
}

fn record_entry_digest(root: &Path, path: &Path, out: &mut BTreeMap<String, String>) -> Result<(), FixtureError> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() {
        return collect_digest(root, path, out);
    }
    let rel = path
        .strip_prefix(root)
        .map_err(|err| FixtureError::Schema(err.to_string()))?
        .to_string_lossy()
        .replace('\\', "/");
    if let Some(digest) = hash_leaf(path, &meta)? {
        out.insert(rel, digest);
    }
    Ok(())
}

fn hash_leaf(path: &Path, meta: &fs::Metadata) -> Result<Option<String>, FixtureError> {
    if meta.file_type().is_symlink() {
        let target = fs::read_link(path)?;
        let mut h = Sha256::new();
        h.update(b"symlink:");
        h.update(target.to_string_lossy().as_bytes());
        return Ok(Some(hex_lower(&h.finalize())));
    }
    if meta.is_file() {
        let bytes = fs::read(path)?;
        let mut h = Sha256::new();
        h.update(&bytes);
        return Ok(Some(hex_lower(&h.finalize())));
    }
    Ok(None)
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

pub use builders::{
    build_behind_pre_reset_fixture, build_corrupted_sqlite_fixture, build_id_collision_fixture,
    build_interrupted_staging_fixture, build_large_scale_fixture, build_latest_v1_pin_fixture,
    build_locked_secret_fixture, build_missing_plugin_schema_fixture, build_supported_older_versioned_fixture,
    build_supported_pre_reset_fixture, build_unknown_future_schema_fixture, build_user_plugin_preserved_fixture,
};
