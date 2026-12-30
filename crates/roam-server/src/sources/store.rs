use flate2::read::GzDecoder;
use roam_core::source::{SourceKey, SourceLedgerSnapshot};
use rustix::fs::{Mode, chmod, lstat, readlink, rename, unlink};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceStoreError {
    Io(String),
    PathEscape(String),
    InvalidArchive(String),
    CorruptLedger(String),
}

impl fmt::Display for SourceStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "source store I/O error: {msg}"),
            Self::PathEscape(path) => write!(f, "path-escape refused: `{path}` escapes source root"),
            Self::InvalidArchive(msg) => write!(f, "invalid archive: {msg}"),
            Self::CorruptLedger(msg) => write!(f, "corrupt source ledger: {msg}"),
        }
    }
}

impl std::error::Error for SourceStoreError {}

/// Per-source concurrency lock serializing conflicting install/update/retry/remove operations.
#[derive(Clone, Default)]
pub struct SourceLockMap {
    locks: Arc<Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>>,
}

impl SourceLockMap {
    pub fn lock_for(&self, key: &SourceKey) -> Arc<tokio::sync::Mutex<()>> {
        let mut guard = self.locks.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .entry(key.as_str().to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }
}

#[derive(Clone, Debug)]
pub struct SourceLedgerStore {
    root_dir: PathBuf,
}

impl SourceLedgerStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            root_dir: data_dir.join("sources"),
        }
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub fn ledger_path(&self) -> PathBuf {
        self.root_dir.join("ledger.json")
    }

    pub fn copies_dir(&self) -> PathBuf {
        self.root_dir.join("copies")
    }

    pub fn staging_root(&self) -> PathBuf {
        self.root_dir.join("staging")
    }

    pub fn create_staging_dir(&self, prefix: &str) -> Result<StagingGuard, SourceStoreError> {
        let root = self.staging_root();
        fs::create_dir_all(&root).map_err(|e| SourceStoreError::Io(e.to_string()))?;
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = root.join(format!("{prefix}-{}-{seq}", std::process::id()));
        fs::create_dir_all(&dir).map_err(|e| SourceStoreError::Io(e.to_string()))?;
        Ok(StagingGuard { path: dir, armed: true })
    }

    pub fn load_ledger(&self) -> Result<SourceLedgerSnapshot, SourceStoreError> {
        let path = self.ledger_path();
        if !path.exists() {
            return Ok(SourceLedgerSnapshot::default());
        }
        let text = fs::read_to_string(&path).map_err(|e| SourceStoreError::Io(e.to_string()))?;
        serde_json::from_str(&text).map_err(|e| SourceStoreError::CorruptLedger(e.to_string()))
    }

    pub fn save_ledger(&self, snapshot: &SourceLedgerSnapshot) -> Result<(), SourceStoreError> {
        fs::create_dir_all(&self.root_dir).map_err(|e| SourceStoreError::Io(e.to_string()))?;
        let bytes = serde_json::to_vec_pretty(snapshot).map_err(|e| SourceStoreError::Io(e.to_string()))?;
        write_atomic_file(&self.root_dir, "ledger.json", &bytes)
    }

    /// Commits a validated staging directory into `<root>/copies/<digest>` as an immutable copy.
    pub fn commit_immutable_copy(&self, staging_dir: &Path, digest: &str) -> Result<PathBuf, SourceStoreError> {
        let copies = self.copies_dir();
        fs::create_dir_all(&copies).map_err(|e| SourceStoreError::Io(e.to_string()))?;
        let dest = copies.join(digest);
        if dest.exists() {
            return Ok(dest);
        }
        if let Err(err) = rename(staging_dir, &dest) {
            if dest.exists() {
                return Ok(dest);
            }
            return Err(SourceStoreError::Io(format!("immutable copy rename failed: {err}")));
        }
        Ok(dest)
    }
}

/// RAII guard that removes temporary staging directories on drop unless disarmed after commit.
pub struct StagingGuard {
    path: PathBuf,
    armed: bool,
}

impl StagingGuard {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// Atomically writes a file using a sibling temporary file, `sync_all`, and `rustix::fs::rename`.
pub fn write_atomic_file(dir: &Path, file_name: &str, contents: &[u8]) -> Result<(), SourceStoreError> {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{file_name}.tmp-{}-{seq}", std::process::id()));
    let dest = dir.join(file_name);

    let mut file = File::create(&tmp).map_err(|e| SourceStoreError::Io(e.to_string()))?;
    if let Err(e) = file.write_all(contents).and_then(|()| file.sync_all()) {
        let _ = unlink(&tmp);
        return Err(SourceStoreError::Io(e.to_string()));
    }
    drop(file);

    let _ = chmod(&tmp, Mode::RUSR | Mode::WUSR);
    if let Err(err) = rename(&tmp, &dest) {
        let _ = unlink(&tmp);
        return Err(SourceStoreError::Io(format!("atomic rename failed: {err}")));
    }
    Ok(())
}

/// Recursively copies `src` into `dst`, rejecting any symlink or component escaping `src`.
pub fn copy_dir_checked(src: &Path, dst: &Path) -> Result<(), SourceStoreError> {
    let canonical_src = fs::canonicalize(src).map_err(|e| SourceStoreError::Io(e.to_string()))?;
    fs::create_dir_all(dst).map_err(|e| SourceStoreError::Io(e.to_string()))?;
    copy_dir_recursive(&canonical_src, &canonical_src, dst)
}

fn copy_dir_recursive(root: &Path, current: &Path, dst: &Path) -> Result<(), SourceStoreError> {
    let entries = fs::read_dir(current).map_err(|e| SourceStoreError::Io(e.to_string()))?;
    for entry_res in entries {
        let entry = entry_res.map_err(|e| SourceStoreError::Io(e.to_string()))?;
        let name = entry.file_name();
        if name == ".git" {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        let st = lstat(&src_path).map_err(|e| SourceStoreError::Io(e.to_string()))?;
        let file_type = rustix::fs::FileType::from_raw_mode(st.st_mode);

        let effective_src = if file_type == rustix::fs::FileType::Symlink {
            verify_symlink_within_root(root, &src_path)?
        } else {
            src_path
        };

        if effective_src.is_dir() {
            fs::create_dir_all(&dst_path).map_err(|e| SourceStoreError::Io(e.to_string()))?;
            copy_dir_recursive(root, &effective_src, &dst_path)?;
        } else if effective_src.is_file() {
            fs::copy(&effective_src, &dst_path).map_err(|e| SourceStoreError::Io(e.to_string()))?;
        }
    }
    Ok(())
}

fn verify_symlink_within_root(root: &Path, link_path: &Path) -> Result<PathBuf, SourceStoreError> {
    let raw_target = readlink(link_path, Vec::new()).map_err(|e| SourceStoreError::Io(e.to_string()))?;
    let target_str = raw_target.to_string_lossy();
    let Ok(resolved) = fs::canonicalize(link_path) else {
        return Err(SourceStoreError::PathEscape(target_str.into_owned()));
    };
    if !resolved.starts_with(root) {
        return Err(SourceStoreError::PathEscape(target_str.into_owned()));
    }
    Ok(resolved)
}

/// Computes a deterministic SHA-256 hex digest over sorted relative paths and file bytes.
pub fn hash_directory(root: &Path) -> Result<String, SourceStoreError> {
    let mut files = Vec::new();
    collect_relative_files(root, root, &mut files)?;
    files.sort();
    let mut hasher = Sha256::new();
    for rel in files {
        hasher.update(rel.to_string_lossy().as_bytes());
        hasher.update([0u8]);
        let bytes = fs::read(root.join(&rel)).map_err(|e| SourceStoreError::Io(e.to_string()))?;
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
    }
    Ok(hex_lower(&hasher.finalize()))
}

fn collect_relative_files(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), SourceStoreError> {
    let entries = fs::read_dir(dir).map_err(|e| SourceStoreError::Io(e.to_string()))?;
    for entry_res in entries {
        let entry = entry_res.map_err(|e| SourceStoreError::Io(e.to_string()))?;
        let path = entry.path();
        if path.is_dir() {
            collect_relative_files(root, &path, out)?;
        } else if path.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push(rel.to_path_buf());
        }
    }
    Ok(())
}

/// Extracts a gzipped POSIX ustar `.tgz` archive into `dst`, rejecting path traversal and symlinks.
pub fn extract_tgz_checked(tgz_bytes: &[u8], dst: &Path) -> Result<(), SourceStoreError> {
    let mut decoder = GzDecoder::new(tgz_bytes);
    let mut tar_bytes = Vec::new();
    decoder
        .read_to_end(&mut tar_bytes)
        .map_err(|e| SourceStoreError::InvalidArchive(format!("gzip decode failed: {e}")))?;

    fs::create_dir_all(dst).map_err(|e| SourceStoreError::Io(e.to_string()))?;
    let mut offset = 0usize;
    while let Some((entry, next_offset)) = TarEntry::next(&tar_bytes, offset)? {
        entry.write_to(dst)?;
        offset = next_offset;
    }
    Ok(())
}

struct TarEntry<'a> {
    raw_name: String,
    typeflag: u8,
    body: &'a [u8],
}

impl<'a> TarEntry<'a> {
    fn next(tar_bytes: &'a [u8], offset: usize) -> Result<Option<(Self, usize)>, SourceStoreError> {
        if offset + 512 > tar_bytes.len() {
            return Ok(None);
        }
        let header = &tar_bytes[offset..offset + 512];
        if header.iter().all(|b| *b == 0) {
            return Ok(None);
        }
        let data_start = offset + 512;
        let size_str = cstr_from_slice(&header[124..136]);
        let size = if size_str.trim().is_empty() {
            0
        } else {
            usize::from_str_radix(size_str.trim(), 8)
                .map_err(|e| SourceStoreError::InvalidArchive(format!("bad tar size `{size_str}`: {e}")))?
        };
        if data_start + size > tar_bytes.len() {
            return Err(SourceStoreError::InvalidArchive("truncated tar entry".to_owned()));
        }
        let name = cstr_from_slice(&header[0..100]);
        let prefix = cstr_from_slice(&header[345..500]);
        let raw_name = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let next_offset = data_start.saturating_add(size.div_ceil(512) * 512);
        Ok(Some((
            Self {
                raw_name,
                typeflag: header[156],
                body: &tar_bytes[data_start..data_start + size],
            },
            next_offset,
        )))
    }

    fn write_to(&self, dst: &Path) -> Result<(), SourceStoreError> {
        if self.typeflag == b'2' || self.typeflag == b'1' {
            return Err(SourceStoreError::PathEscape(format!(
                "archive link refused: {}",
                self.raw_name
            )));
        }
        let clean_rel = sanitize_archive_rel_path(&self.raw_name)?;
        if clean_rel.as_os_str().is_empty() {
            return Ok(());
        }
        let target = dst.join(&clean_rel);
        if self.typeflag == b'5' {
            fs::create_dir_all(&target).map_err(|e| SourceStoreError::Io(e.to_string()))?;
            return Ok(());
        }
        if self.typeflag == 0 || self.typeflag == b'0' {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| SourceStoreError::Io(e.to_string()))?;
            }
            fs::write(&target, self.body).map_err(|e| SourceStoreError::Io(e.to_string()))?;
        }
        Ok(())
    }
}

fn sanitize_archive_rel_path(raw: &str) -> Result<PathBuf, SourceStoreError> {
    let trimmed = raw.strip_prefix("package/").unwrap_or(raw);
    let mut clean = PathBuf::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(SourceStoreError::PathEscape(raw.to_owned()));
            }
        }
    }
    Ok(clean)
}

fn cstr_from_slice(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

pub fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = fmt::write(&mut out, format_args!("{b:02x}"));
    }
    out
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}
