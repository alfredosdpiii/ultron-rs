//! Cache path resolution, filesystem stat fingerprints, and bounded parallel scanner.

use super::{DirFingerprint, FileFingerprint};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) const RACY_WINDOW_NS: i128 = 50_000_000;
const MAX_SCAN_WORKERS: usize = 8;
const PARALLEL_THRESHOLD: usize = 4;

pub(super) fn now_ns() -> i128 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    }
}

pub(super) fn is_racy(mtime_ns: i128, saved_at_ns: i128) -> bool {
    mtime_ns >= saved_at_ns.saturating_sub(RACY_WINDOW_NS)
}

#[cfg(unix)]
pub(super) fn file_fingerprint(meta: &fs::Metadata) -> (FileFingerprint, f64) {
    use std::os::unix::fs::MetadataExt;
    let mtime_ns = i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec());
    let modified_at_ms = meta.modified().ok().map_or(0.0, jsrt::date::mtime_ms);
    (
        FileFingerprint {
            mtime_ns,
            size_bytes: meta.len(),
            ino: meta.ino(),
        },
        modified_at_ms,
    )
}

#[cfg(not(unix))]
pub(super) fn file_fingerprint(meta: &fs::Metadata) -> (FileFingerprint, f64) {
    let modified = meta.modified().ok();
    let mtime_ns = modified
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos() as i128);
    let modified_at_ms = modified.map_or(0.0, jsrt::date::mtime_ms);
    (
        FileFingerprint {
            mtime_ns,
            size_bytes: meta.len(),
            ino: 0,
        },
        modified_at_ms,
    )
}

#[cfg(unix)]
pub(super) fn dir_fingerprint(meta: &fs::Metadata) -> DirFingerprint {
    use std::os::unix::fs::MetadataExt;
    DirFingerprint {
        mtime_ns: i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec()),
        ctime_ns: i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec()),
        ino: meta.ino(),
    }
}

#[cfg(not(unix))]
pub(super) fn dir_fingerprint(meta: &fs::Metadata) -> DirFingerprint {
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos() as i128);
    DirFingerprint {
        mtime_ns,
        ctime_ns: mtime_ns,
        ino: 0,
    }
}

fn env_agent_cache_dir(home: Option<&Path>) -> Option<PathBuf> {
    let agent_env = std::env::var(config::paths::ENV_AGENT_DIR).ok()?;
    if agent_env.is_empty() {
        return None;
    }
    let agent_dir = match home {
        Some(h) => config::paths::expand_tilde(&agent_env, h),
        None => PathBuf::from(agent_env),
    };
    Some(agent_dir.join("cache").join("session-index"))
}

fn default_agent_cache_dir(home: Option<&Path>, root_key: &str) -> Option<PathBuf> {
    let default_agent = home?.join(config::paths::AGENT_CONFIG_DIR_NAME).join("agent");
    let canonical_agent =
        fs::canonicalize(&default_agent).unwrap_or_else(|_| default_agent.clone());
    let canonical_root = Path::new(root_key);
    let under_agent =
        canonical_root.starts_with(&canonical_agent) || canonical_root.starts_with(&default_agent);
    under_agent.then(|| default_agent.join("cache").join("session-index"))
}

/// Keep directories named `sessions` free of non-directory entries.
fn sessions_parent_cache_dir(root: &Path) -> Option<PathBuf> {
    if root.file_name() != Some(OsStr::new("sessions")) {
        return None;
    }
    let parent = root.parent().filter(|p| !p.as_os_str().is_empty())?;
    Some(parent.join("cache").join("session-index"))
}

pub(super) enum CacheLayout {
    ExternalDir { dir: PathBuf, root_hash: String },
    RootDotfiles { root: PathBuf, root_hash: String },
}

impl CacheLayout {
    pub(super) fn resolve(root: &Path, root_key: &str) -> Self {
        let root_hash = jsrt::hash::sha256_hex(root_key.as_bytes())[..16].to_string();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let external = env_agent_cache_dir(home.as_deref())
            .or_else(|| default_agent_cache_dir(home.as_deref(), root_key))
            .or_else(|| sessions_parent_cache_dir(root));
        match external {
            Some(dir) => Self::ExternalDir { dir, root_hash },
            None => Self::RootDotfiles {
                root: root.to_path_buf(),
                root_hash,
            },
        }
    }

    pub(super) fn meta_path(&self) -> PathBuf {
        match self {
            Self::ExternalDir { dir, root_hash } => dir.join(format!("{root_hash}.meta.idx")),
            Self::RootDotfiles { root, root_hash } => {
                root.join(format!(".ultron-session-meta-{root_hash}.idx"))
            }
        }
    }

    pub(super) fn details_path(&self, dir_name: &str) -> PathBuf {
        let dir_hash = &jsrt::hash::sha256_hex(dir_name.as_bytes())[..16];
        match self {
            Self::ExternalDir { dir, root_hash } => {
                dir.join(format!("{root_hash}.details.{dir_hash}.idx"))
            }
            Self::RootDotfiles { root, root_hash } => {
                root.join(format!(".ultron-session-details-{root_hash}-{dir_hash}.idx"))
            }
        }
    }
}

pub(super) fn canonical_root_key(root: &Path) -> String {
    fs::canonicalize(root)
        .unwrap_or_else(|_| root.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

fn worker_loop<T, R, F>(items: &[T], next: &AtomicUsize, work: &F) -> Vec<(usize, R)>
where
    F: Fn(&T, &mut Vec<u8>) -> R,
{
    let mut buf = Vec::with_capacity(64 * 1024);
    let mut local = Vec::new();
    loop {
        let idx = next.fetch_add(1, Ordering::Relaxed);
        let Some(item) = items.get(idx) else {
            return local;
        };
        local.push((idx, work(item, &mut buf)));
    }
}

pub(super) fn run_parallel<T, R, F>(items: Vec<T>, work: F) -> Vec<R>
where
    T: Send + Sync,
    R: Send,
    F: Fn(&T, &mut Vec<u8>) -> R + Sync,
{
    if items.is_empty() {
        return Vec::new();
    }
    if items.len() <= PARALLEL_THRESHOLD {
        let mut buf = Vec::with_capacity(64 * 1024);
        return items.iter().map(|item| work(item, &mut buf)).collect();
    }
    let workers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .clamp(1, MAX_SCAN_WORKERS)
        .min(items.len());
    let next = AtomicUsize::new(0);
    let mut indexed: Vec<(usize, R)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| scope.spawn(|| worker_loop(&items, &next, &work)))
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap_or_default())
            .collect()
    });
    indexed.sort_unstable_by_key(|(idx, _)| *idx);
    indexed.into_iter().map(|(_, val)| val).collect()
}
