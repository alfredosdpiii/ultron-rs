//! Scoped machine file browsing, mention lookup, safe previewing, and chunked range streaming.
//!
//! Every operation is bound to `(machine_id, sign_in_id, work_lease_id)` + `MachineRule` +
//! `ProtectedPaths`, never the HTTP origin. Range and preview reads re-verify the active grant
//! before every chunk so revoking a lease mid-transfer stops output immediately with zero trailing
//! bytes.

use super::protocol::MachineLeaseId;
use roam_core::access::Audience;
use roam_core::machine::{MachineAccessError, MachineRule, ProtectedPaths, resolve_best_effort};
use roam_core::ports::machine::MachineAccess;
use rustix::fs::fstat;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::fs::{self, DirEntry, File};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::UNIX_EPOCH;
use walkdir::WalkDir;

pub const STAGE_FILE_PREFIX: &str = ".roam-upload-stage-";
pub const DEFAULT_WINDOW_LIMIT: usize = 100;
pub const MAX_WINDOW_LIMIT: usize = 1000;
pub const DEFAULT_PREVIEW_BYTES: usize = 64 * 1024;
pub const MAX_PREVIEW_BYTES: usize = 512 * 1024;
pub const DEFAULT_STREAM_CHUNK_BYTES: usize = 16 * 1024;
pub const UNTRUSTED_PREVIEW_CSP: &str = "sandbox";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileStreamScope {
    pub machine_id: String,
    pub sign_in_id: String,
    pub work_lease_id: MachineLeaseId,
}

pub struct FileStreamContext<'a> {
    pub root: &'a Path,
    pub protected: &'a ProtectedPaths,
    pub checker: &'a dyn WorkGrantChecker,
    pub scope: &'a FileStreamScope,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FileStreamError {
    Forbidden { message: String },
    InvalidPath { path: String, reason: String },
    ProtectedPath { path: String },
    SymlinkRace { path: String },
    NotFound { path: String },
    RangeNotSatisfiable { total_bytes: u64 },
    InvalidRange { header: String },
    Conflict { path: String, message: String },
    BadRequest { message: String },
    Io { message: String },
}

impl FileStreamError {
    pub fn http_status(&self) -> u16 {
        match self {
            Self::Forbidden { .. } | Self::ProtectedPath { .. } | Self::SymlinkRace { .. } => 403,
            Self::InvalidPath { .. } | Self::InvalidRange { .. } | Self::BadRequest { .. } => 400,
            Self::NotFound { .. } => 404,
            Self::Conflict { .. } => 409,
            Self::RangeNotSatisfiable { .. } => 416,
            Self::Io { .. } => 500,
        }
    }
}

impl fmt::Display for FileStreamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Forbidden { message } => write!(f, "forbidden: {message}"),
            Self::InvalidPath { path, reason } => write!(f, "invalid path `{path}`: {reason}"),
            Self::ProtectedPath { path } => write!(f, "protected path hidden: {path}"),
            Self::SymlinkRace { path } => write!(f, "symlink escape or race detected: {path}"),
            Self::NotFound { path } => write!(f, "not found: {path}"),
            Self::RangeNotSatisfiable { total_bytes } => {
                write!(f, "range not satisfiable for file of {total_bytes} bytes")
            }
            Self::InvalidRange { header } => write!(f, "invalid Range header: {header}"),
            Self::Conflict { path, message } => write!(f, "conflict at `{path}`: {message}"),
            Self::BadRequest { message } => write!(f, "bad request: {message}"),
            Self::Io { message } => write!(f, "i/o error: {message}"),
        }
    }
}

impl std::error::Error for FileStreamError {}

pub trait WorkGrantChecker: Send + Sync {
    fn check_read(&self, scope: &FileStreamScope) -> Result<MachineAccess, FileStreamError>;
    fn check_write(&self, scope: &FileStreamScope) -> Result<MachineAccess, FileStreamError>;
}

#[derive(Clone, Debug)]
struct GrantEntry {
    machine_id: String,
    sign_in_id: String,
    audience: Audience,
    ticks: Vec<String>,
    revoked: Arc<AtomicBool>,
}

/// Authoritative lease registry binding `(machine_id, sign_in_id, work_lease_id)` to `MachineRule`.
#[derive(Clone, Default)]
pub struct WorkGrantRegistry {
    grants: Arc<RwLock<HashMap<MachineLeaseId, GrantEntry>>>,
}

impl WorkGrantRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn issue(
        &self,
        machine_id: impl Into<String>,
        sign_in_id: impl Into<String>,
        work_lease_id: MachineLeaseId,
        audience: Audience,
        ticks: Vec<String>,
    ) -> Result<(), FileStreamError> {
        let mut guard = self.grants.write().map_err(|_| FileStreamError::Io {
            message: "work grant registry poisoned".to_owned(),
        })?;
        guard.insert(
            work_lease_id,
            GrantEntry {
                machine_id: machine_id.into(),
                sign_in_id: sign_in_id.into(),
                audience,
                ticks,
                revoked: Arc::new(AtomicBool::new(false)),
            },
        );
        Ok(())
    }

    pub fn revoke_lease(&self, work_lease_id: &MachineLeaseId) -> bool {
        let Ok(guard) = self.grants.read() else {
            return false;
        };
        if let Some(entry) = guard.get(work_lease_id) {
            entry.revoked.store(true, Ordering::SeqCst);
            true
        } else {
            false
        }
    }

    pub fn revoke_sign_in(&self, sign_in_id: &str) -> usize {
        let Ok(guard) = self.grants.read() else {
            return 0;
        };
        let mut count = 0usize;
        for entry in guard.values() {
            if entry.sign_in_id == sign_in_id {
                entry.revoked.store(true, Ordering::SeqCst);
                count += 1;
            }
        }
        count
    }

    fn lookup_active(&self, scope: &FileStreamScope) -> Result<GrantEntry, FileStreamError> {
        let guard = self.grants.read().map_err(|_| FileStreamError::Io {
            message: "work grant registry poisoned".to_owned(),
        })?;
        let Some(entry) = guard.get(&scope.work_lease_id) else {
            return Err(FileStreamError::Forbidden {
                message: "unknown work lease".to_owned(),
            });
        };
        if entry.revoked.load(Ordering::SeqCst) {
            return Err(FileStreamError::Forbidden {
                message: "work lease revoked".to_owned(),
            });
        }
        if entry.machine_id != scope.machine_id || entry.sign_in_id != scope.sign_in_id {
            return Err(FileStreamError::Forbidden {
                message: "lease scope mismatch for machine_id or sign_in_id".to_owned(),
            });
        }
        Ok(entry.clone())
    }
}

impl WorkGrantChecker for WorkGrantRegistry {
    fn check_read(&self, scope: &FileStreamScope) -> Result<MachineAccess, FileStreamError> {
        let entry = self.lookup_active(scope)?;
        let ticks: Vec<&str> = entry.ticks.iter().map(String::as_str).collect();
        MachineRule::authorize_read(entry.audience, Some(&ticks)).map_err(map_access_error)
    }

    fn check_write(&self, scope: &FileStreamScope) -> Result<MachineAccess, FileStreamError> {
        let entry = self.lookup_active(scope)?;
        let ticks: Vec<&str> = entry.ticks.iter().map(String::as_str).collect();
        MachineRule::authorize_exec(entry.audience, Some(&ticks)).map_err(map_access_error)
    }
}

fn map_access_error(err: MachineAccessError) -> FileStreamError {
    FileStreamError::Forbidden {
        message: err.to_string(),
    }
}

pub fn is_staging_name(name: &str) -> bool {
    name.starts_with(STAGE_FILE_PREFIX)
}

pub fn is_hidden_name(name: &str) -> bool {
    if is_staging_name(name) {
        return true;
    }
    if name.eq_ignore_ascii_case("thumbs.db") || name.eq_ignore_ascii_case("desktop.ini") {
        return true;
    }
    if !name.starts_with('.') {
        return false;
    }
    const SHOWN_DOTFILES: &[&str] = &[
        ".gitignore",
        ".gitattributes",
        ".gitmodules",
        ".mailmap",
        ".github",
        ".gitlab",
        ".gitlab-ci.yml",
        ".pi",
        ".editorconfig",
        ".prettierignore",
        ".eslintignore",
        ".stylelintignore",
        ".markdownlint.json",
        ".browserslistrc",
        ".babelrc",
        ".npmrc",
        ".nvmrc",
        ".node-version",
        ".python-version",
        ".ruby-version",
        ".tool-versions",
        ".dockerignore",
        ".devcontainer",
        ".husky",
        ".pre-commit-config.yaml",
        ".env",
    ];
    const SHOWN_PREFIXES: &[&str] = &[".env.", ".prettierrc", ".eslintrc", ".stylelintrc"];
    !SHOWN_DOTFILES.contains(&name) && !SHOWN_PREFIXES.iter().any(|p| name.starts_with(p))
}

fn canon_root_of(root: &Path) -> PathBuf {
    fs::canonicalize(root).unwrap_or_else(|_| resolve_best_effort(root))
}

fn append_safe_components(base: PathBuf, rel_input: &str, raw: &str) -> Result<PathBuf, FileStreamError> {
    let mut joined = base;
    for comp in Path::new(rel_input).components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(FileStreamError::InvalidPath {
                    path: raw.to_owned(),
                    reason: "parent traversal `..` is forbidden".to_owned(),
                });
            }
            Component::Normal(part) => {
                if is_staging_name(&part.to_string_lossy()) {
                    return Err(FileStreamError::ProtectedPath { path: raw.to_owned() });
                }
                joined.push(part);
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(FileStreamError::InvalidPath {
                    path: raw.to_owned(),
                    reason: "absolute prefix is forbidden".to_owned(),
                });
            }
        }
    }
    Ok(joined)
}

/// Canonicalizes `raw` within `root`, rejecting `..` traversal, staging names, symlink escapes,
/// and any path inside `protected` (`data_dir`/`state_dir`).
pub fn resolve_scoped_path(root: &Path, protected: &ProtectedPaths, raw: &str) -> Result<PathBuf, FileStreamError> {
    if raw.contains('\0') {
        return Err(FileStreamError::InvalidPath {
            path: raw.to_owned(),
            reason: "path contains NUL byte".to_owned(),
        });
    }
    let trimmed = raw.trim();
    let rel_input = if trimmed.is_empty() || trimmed == "." || trimmed == "/" {
        ""
    } else {
        trimmed.trim_start_matches('/')
    };
    let canon_root = canon_root_of(root);
    let joined = append_safe_components(canon_root.clone(), rel_input, raw)?;
    let resolved = resolve_best_effort(&joined);
    if !resolved.starts_with(&canon_root) {
        return Err(FileStreamError::SymlinkRace { path: raw.to_owned() });
    }
    if protected.is_protected(&joined) || protected.is_protected(&resolved) {
        return Err(FileStreamError::ProtectedPath { path: raw.to_owned() });
    }
    Ok(resolved)
}

/// Opens a file after verifying path scope, non-protected status, and `(dev, ino)` identity
/// against the opened descriptor to catch symlink swap races.
pub fn open_verified_file(
    root: &Path,
    protected: &ProtectedPaths,
    raw: &str,
) -> Result<(PathBuf, File, u64), FileStreamError> {
    let resolved = resolve_scoped_path(root, protected, raw)?;
    let pre_meta = fs::metadata(&resolved).map_err(|err| map_io_not_found(raw, &err))?;
    if !pre_meta.is_file() {
        return Err(FileStreamError::InvalidPath {
            path: raw.to_owned(),
            reason: "target is not a regular file".to_owned(),
        });
    }
    let file = File::open(&resolved).map_err(|err| map_io_not_found(raw, &err))?;
    let fd_stat = fstat(&file).map_err(|err| FileStreamError::Io {
        message: format!("fstat failed: {err}"),
    })?;
    let post_canon = verify_post_open(&resolved, root, protected, raw)?;
    let post_meta = fs::metadata(&post_canon).map_err(|_| FileStreamError::SymlinkRace { path: raw.to_owned() })?;
    if fd_stat.st_dev != post_meta.dev() || fd_stat.st_ino != post_meta.ino() {
        return Err(FileStreamError::SymlinkRace { path: raw.to_owned() });
    }
    Ok((post_canon, file, post_meta.len()))
}

fn verify_post_open(
    resolved: &Path,
    root: &Path,
    protected: &ProtectedPaths,
    raw: &str,
) -> Result<PathBuf, FileStreamError> {
    let post_canon = fs::canonicalize(resolved).map_err(|_| FileStreamError::SymlinkRace { path: raw.to_owned() })?;
    if !post_canon.starts_with(canon_root_of(root)) || protected.is_protected(&post_canon) {
        return Err(FileStreamError::SymlinkRace { path: raw.to_owned() });
    }
    Ok(post_canon)
}

fn map_io_not_found(raw: &str, err: &std::io::Error) -> FileStreamError {
    if err.kind() == std::io::ErrorKind::NotFound {
        FileStreamError::NotFound { path: raw.to_owned() }
    } else {
        FileStreamError::Io {
            message: format!("{raw}: {err}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    Directory,
    Text,
    Markdown,
    Image,
    Binary,
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified_ms: u64,
    pub kind: FileKind,
    pub mime: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryWindow {
    pub machine_id: String,
    pub dir: String,
    pub entries: Vec<DirectoryEntry>,
    pub total: usize,
    pub offset: usize,
    pub limit: usize,
    pub has_more: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListWindowQuery<'a> {
    pub rel_dir: &'a str,
    pub offset: usize,
    pub limit: usize,
    pub filter: Option<&'a str>,
    pub include_hidden: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileMention {
    pub machine_id: String,
    pub path: String,
    pub name: String,
    pub is_dir: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilePreview {
    pub machine_id: String,
    pub path: String,
    pub name: String,
    pub kind: FileKind,
    pub mime: String,
    pub total_bytes: u64,
    pub offset: u64,
    pub window_bytes: usize,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

pub fn classify_by_name(name: &str, is_dir: bool) -> (FileKind, &'static str) {
    if is_dir {
        return (FileKind::Directory, "inode/directory");
    }
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("md" | "markdown") => (FileKind::Markdown, "text/markdown; charset=utf-8"),
        Some("png") => (FileKind::Image, "image/png"),
        Some("jpg" | "jpeg") => (FileKind::Image, "image/jpeg"),
        Some("gif") => (FileKind::Image, "image/gif"),
        Some("webp") => (FileKind::Image, "image/webp"),
        Some("avif") => (FileKind::Image, "image/avif"),
        Some("bmp") => (FileKind::Image, "image/bmp"),
        Some("ico") => (FileKind::Image, "image/x-icon"),
        Some("txt" | "log" | "csv") => (FileKind::Text, "text/plain; charset=utf-8"),
        Some("json") => (FileKind::Text, "application/json; charset=utf-8"),
        Some(
            "rs" | "ts" | "tsx" | "js" | "mjs" | "py" | "go" | "c" | "h" | "sh" | "toml" | "yaml" | "yml" | "css"
            | "xml",
        ) => (FileKind::Text, "text/plain; charset=utf-8"),
        Some("html" | "htm") => (FileKind::Text, "text/html; charset=utf-8"),
        Some("pdf") => (FileKind::Unsupported, "application/pdf"),
        Some("zip") => (FileKind::Unsupported, "application/zip"),
        Some("gz") => (FileKind::Unsupported, "application/gzip"),
        Some("tar") => (FileKind::Unsupported, "application/x-tar"),
        Some("mp3") => (FileKind::Unsupported, "audio/mpeg"),
        Some("mp4") => (FileKind::Unsupported, "video/mp4"),
        Some("webm") => (FileKind::Unsupported, "video/webm"),
        Some("wasm") => (FileKind::Unsupported, "application/wasm"),
        Some("bin" | "exe" | "dll" | "so" | "dylib" | "o" | "a" | "sqlite" | "db") => {
            (FileKind::Binary, "application/octet-stream")
        }
        _ => (FileKind::Text, "text/plain; charset=utf-8"),
    }
}

pub fn classify_with_sample(name: &str, sample: &[u8]) -> (FileKind, &'static str) {
    let (by_name, mime) = classify_by_name(name, false);
    if matches!(by_name, FileKind::Image | FileKind::Unsupported | FileKind::Binary) {
        return (by_name, mime);
    }
    let slice = &sample[..sample.len().min(8192)];
    if slice.contains(&0) {
        return (FileKind::Binary, "application/octet-stream");
    }
    if std::str::from_utf8(slice).is_err() {
        let has_ctrl = slice.iter().any(|&b| b < 0x09 || (b > 0x0d && b < 0x20));
        if has_ctrl || slice.len() >= 16 {
            return (FileKind::Binary, "application/octet-stream");
        }
    }
    (by_name, mime)
}

struct DirScanFilter<'a> {
    canon_root: &'a Path,
    protected: &'a ProtectedPaths,
    protected_roots: &'a [PathBuf],
    needle: Option<&'a str>,
    include_hidden: bool,
}

impl DirScanFilter<'_> {
    fn accept(&self, entry: &DirEntry) -> Option<(bool, String, PathBuf)> {
        let name = entry.file_name().to_string_lossy().into_owned();
        let hidden_skip = is_staging_name(&name) || (!self.include_hidden && is_hidden_name(&name));
        let filter_skip = self.needle.is_some_and(|q| !name.to_ascii_lowercase().contains(q));
        if hidden_skip || filter_skip {
            return None;
        }
        let path = entry.path();
        if self.protected_roots.iter().any(|p| path.starts_with(p)) {
            return None;
        }
        let ft = entry.file_type().ok()?;
        let is_dir = if !ft.is_symlink() {
            ft.is_dir()
        } else {
            let resolved = resolve_best_effort(&path);
            if !resolved.starts_with(self.canon_root) || self.protected.is_protected(&resolved) {
                return None;
            }
            fs::metadata(&resolved).is_ok_and(|m| m.is_dir())
        };
        Some((is_dir, name, path))
    }
}

fn entry_size_and_mtime(path: &Path, is_dir: bool) -> (u64, u64) {
    let Ok(meta) = fs::metadata(path) else {
        return (0, 0);
    };
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    (if is_dir { 0 } else { meta.len() }, mtime)
}

fn stat_window_entry(is_dir: bool, name: &str, path: &Path, rel_prefix: &str) -> DirectoryEntry {
    let (size, modified_ms) = entry_size_and_mtime(path, is_dir);
    let (kind, mime) = classify_by_name(name, is_dir);
    DirectoryEntry {
        name: name.to_owned(),
        path: if rel_prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{rel_prefix}/{name}")
        },
        is_dir,
        size,
        modified_ms,
        kind,
        mime: mime.to_owned(),
    }
}

/// Lists a single directory window (`offset`, `limit`, optional case-insensitive `filter`).
///
/// Only calls `stat` on the sliced window so a 10,000-file directory returns its first 100 rows
/// in a few milliseconds.
pub fn list_window(
    ctx: &FileStreamContext<'_>,
    query: &ListWindowQuery<'_>,
) -> Result<DirectoryWindow, FileStreamError> {
    ctx.checker.check_read(ctx.scope)?;
    let dir_path = resolve_scoped_path(ctx.root, ctx.protected, query.rel_dir)?;
    if !fs::metadata(&dir_path)
        .map_err(|err| map_io_not_found(query.rel_dir, &err))?
        .is_dir()
    {
        return Err(FileStreamError::InvalidPath {
            path: query.rel_dir.to_owned(),
            reason: "target is not a directory".to_owned(),
        });
    }
    let canon_root = canon_root_of(ctx.root);
    let protected_roots = ctx.protected.all_roots();
    let needle = query
        .filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    let scan = DirScanFilter {
        canon_root: &canon_root,
        protected: ctx.protected,
        protected_roots: &protected_roots,
        needle: needle.as_deref(),
        include_hidden: query.include_hidden,
    };
    let mut candidates: Vec<(bool, String, PathBuf)> = fs::read_dir(&dir_path)
        .map_err(|err| map_io_not_found(query.rel_dir, &err))?
        .flatten()
        .filter_map(|e| scan.accept(&e))
        .collect();
    candidates.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let total = candidates.len();
    let limit = query.limit.clamp(1, MAX_WINDOW_LIMIT);
    let end = query.offset.saturating_add(limit).min(total);
    let rel_prefix = dir_path
        .strip_prefix(&canon_root)
        .ok()
        .map_or_default(|p| p.to_string_lossy().into_owned());
    let entries = if query.offset < total {
        candidates[query.offset..end]
            .iter()
            .map(|(is_dir, name, path)| stat_window_entry(*is_dir, name, path, &rel_prefix))
            .collect()
    } else {
        Vec::new()
    };

    Ok(DirectoryWindow {
        machine_id: ctx.scope.machine_id.clone(),
        dir: rel_prefix,
        entries,
        total,
        offset: query.offset,
        limit,
        has_more: end < total,
    })
}

pub fn lookup_mentions(
    ctx: &FileStreamContext<'_>,
    query: &str,
    limit: usize,
) -> Result<Vec<FileMention>, FileStreamError> {
    ctx.checker.check_read(ctx.scope)?;
    let canon_root = canon_root_of(ctx.root);
    let needle = query.trim().to_ascii_lowercase();
    let max_results = limit.clamp(1, 200);
    let mut results = Vec::new();

    let walker = WalkDir::new(&canon_root)
        .follow_links(false)
        .max_depth(6)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let name = e.file_name().to_string_lossy();
            !is_staging_name(&name) && !is_hidden_name(&name) && !ctx.protected.is_protected(e.path())
        });

    for entry in walker.flatten().filter(|e| e.depth() > 0).take(4000) {
        let Ok(rel) = entry.path().strip_prefix(&canon_root) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().into_owned();
        if !needle.is_empty() && !rel_str.to_ascii_lowercase().contains(&needle) {
            continue;
        }
        results.push(FileMention {
            machine_id: ctx.scope.machine_id.clone(),
            path: rel_str,
            name: entry.file_name().to_string_lossy().into_owned(),
            is_dir: entry.file_type().is_dir(),
        });
        if results.len() >= max_results {
            break;
        }
    }
    Ok(results)
}

fn read_checked_window(
    file: &mut File,
    checker: &dyn WorkGrantChecker,
    scope: &FileStreamScope,
    limit: usize,
) -> Result<Vec<u8>, FileStreamError> {
    let mut buf = Vec::with_capacity(limit.min(64 * 1024));
    let mut scratch = [0u8; DEFAULT_STREAM_CHUNK_BYTES];
    while buf.len() < limit {
        checker.check_read(scope)?;
        let to_read = (limit - buf.len()).min(scratch.len());
        let n = file.read(&mut scratch[..to_read]).map_err(|err| FileStreamError::Io {
            message: format!("read failed: {err}"),
        })?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&scratch[..n]);
    }
    Ok(buf)
}

pub fn read_preview(
    ctx: &FileStreamContext<'_>,
    raw: &str,
    offset: u64,
    max_bytes: Option<usize>,
) -> Result<FilePreview, FileStreamError> {
    ctx.checker.check_read(ctx.scope)?;
    let (canon_path, mut file, total_bytes) = open_verified_file(ctx.root, ctx.protected, raw)?;
    let clamped_offset = offset.min(total_bytes);
    file.seek(SeekFrom::Start(clamped_offset))
        .map_err(|err| FileStreamError::Io {
            message: format!("seek failed: {err}"),
        })?;
    let limit = max_bytes.unwrap_or(DEFAULT_PREVIEW_BYTES).clamp(1, MAX_PREVIEW_BYTES);
    let buf = read_checked_window(&mut file, ctx.checker, ctx.scope, limit)?;

    let name = canon_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file")
        .to_owned();
    let (kind, mime) = classify_with_sample(&name, &buf);
    let text = matches!(kind, FileKind::Text | FileKind::Markdown).then(|| String::from_utf8_lossy(&buf).into_owned());
    let rel_path = canon_path.strip_prefix(canon_root_of(ctx.root)).ok().map_or_else(
        || raw.trim_start_matches('/').to_owned(),
        |p| p.to_string_lossy().into_owned(),
    );

    Ok(FilePreview {
        machine_id: ctx.scope.machine_id.clone(),
        path: rel_path,
        name,
        kind,
        mime: mime.to_owned(),
        total_bytes,
        offset: clamped_offset,
        window_bytes: buf.len(),
        truncated: clamped_offset.saturating_add(buf.len() as u64) < total_bytes,
        text,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileByteRange {
    pub start: u64,
    pub end_inclusive: u64,
}

impl FileByteRange {
    pub fn len(self) -> u64 {
        self.end_inclusive.saturating_sub(self.start).saturating_add(1)
    }

    pub fn is_empty(self) -> bool {
        self.end_inclusive < self.start
    }

    pub fn content_range_header(self, total_bytes: u64) -> String {
        format!("bytes {}-{}/{total_bytes}", self.start, self.end_inclusive)
    }
}

pub fn parse_http_range(header: &str, total_bytes: u64) -> Result<FileByteRange, FileStreamError> {
    let invalid = || FileStreamError::InvalidRange {
        header: header.to_owned(),
    };
    let spec = header.trim().strip_prefix("bytes=").ok_or_else(invalid)?;
    if spec.contains(',') {
        return Err(invalid());
    }
    let (start_s, end_s) = spec.split_once('-').ok_or_else(invalid)?;
    if total_bytes == 0 {
        return Err(FileStreamError::RangeNotSatisfiable { total_bytes: 0 });
    }
    let last_valid = total_bytes - 1;
    if start_s.is_empty() {
        let suffix: u64 = end_s.parse().map_err(|_| invalid())?;
        if suffix == 0 {
            return Err(FileStreamError::RangeNotSatisfiable { total_bytes });
        }
        return Ok(FileByteRange {
            start: total_bytes.saturating_sub(suffix),
            end_inclusive: last_valid,
        });
    }
    let start: u64 = start_s.parse().map_err(|_| invalid())?;
    if start >= total_bytes {
        return Err(FileStreamError::RangeNotSatisfiable { total_bytes });
    }
    let end_inclusive = if end_s.is_empty() {
        last_valid
    } else {
        let parsed: u64 = end_s.parse().map_err(|_| invalid())?;
        if parsed < start {
            return Err(FileStreamError::RangeNotSatisfiable { total_bytes });
        }
        parsed.min(last_valid)
    };
    Ok(FileByteRange { start, end_inclusive })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RangeReadSummary {
    pub total_bytes: u64,
    pub range: Option<FileByteRange>,
    pub bytes_emitted: u64,
    pub chunks_emitted: usize,
    pub mime: String,
    pub file_name: String,
}

/// Reads a full file or HTTP byte range in bounded chunks, re-verifying `WorkGrantChecker::check_read`
/// before EVERY chunk so mid-range revocation aborts immediately with `403` and zero trailing bytes.
pub fn read_range_chunked<F>(
    ctx: &FileStreamContext<'_>,
    raw: &str,
    range_header: Option<&str>,
    chunk_size: usize,
    mut on_chunk: F,
) -> Result<RangeReadSummary, FileStreamError>
where
    F: FnMut(&[u8]) -> Result<(), FileStreamError>,
{
    ctx.checker.check_read(ctx.scope)?;
    let (canon_path, mut file, total_bytes) = open_verified_file(ctx.root, ctx.protected, raw)?;
    let (parsed_range, start, mut remaining) = match range_header {
        Some(hdr) => {
            let r = parse_http_range(hdr, total_bytes)?;
            (Some(r), r.start, r.len())
        }
        None => (None, 0u64, total_bytes),
    };
    if start > 0 {
        file.seek(SeekFrom::Start(start)).map_err(|err| FileStreamError::Io {
            message: format!("seek failed: {err}"),
        })?;
    }

    let step = chunk_size.clamp(1, MAX_PREVIEW_BYTES);
    let mut buf = vec![0u8; step];
    let mut bytes_emitted = 0u64;
    let mut chunks_emitted = 0usize;

    while remaining > 0 {
        ctx.checker.check_read(ctx.scope)?;
        let to_read = usize::try_from(remaining).unwrap_or(step).min(step);
        let n = file.read(&mut buf[..to_read]).map_err(|err| FileStreamError::Io {
            message: format!("read failed: {err}"),
        })?;
        if n == 0 {
            break;
        }
        ctx.checker.check_read(ctx.scope)?;
        on_chunk(&buf[..n])?;
        bytes_emitted = bytes_emitted.saturating_add(n as u64);
        chunks_emitted += 1;
        remaining = remaining.saturating_sub(n as u64);
    }

    let file_name = canon_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("download")
        .to_owned();
    let (_, mime) = classify_by_name(&file_name, false);

    Ok(RangeReadSummary {
        total_bytes,
        range: parsed_range,
        bytes_emitted,
        chunks_emitted,
        mime: mime.to_owned(),
        file_name,
    })
}
