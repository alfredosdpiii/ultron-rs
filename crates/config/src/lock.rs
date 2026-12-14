//! `proper-lockfile`-compatible locks: the lock is the directory `<file>.lock`, created atomically with `mkdir`.
//! A lock directory whose mtime is older than `stale` is taken over, as `proper-lockfile` does; a holder that asks
//! for it refreshes the mtime while it holds the lock (`update`), so a long hold never goes stale. TypeScript and
//! Rust holders exclude each other.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirIdentity {
    dev: u64,
    ino: u64,
}

#[cfg(unix)]
fn dir_identity(meta: &fs::Metadata) -> Option<DirIdentity> {
    use std::os::unix::fs::MetadataExt;
    Some(DirIdentity {
        dev: meta.dev(),
        ino: meta.ino(),
    })
}

#[cfg(not(unix))]
fn dir_identity(_meta: &fs::Metadata) -> Option<DirIdentity> {
    None
}

fn path_identity(path: &Path) -> Option<DirIdentity> {
    fs::symlink_metadata(path).ok().and_then(|m| dir_identity(&m))
}

fn recover_path_for(lock_path: &Path) -> PathBuf {
    let mut name = lock_path.as_os_str().to_os_string();
    name.push(".recover");
    PathBuf::from(name)
}

struct RecoverGuard(PathBuf);

impl Drop for RecoverGuard {
    fn drop(&mut self) {
        // Best-effort cleanup of the transient recovery directory; stale recovery handles leftovers if killed.
        let _ = fs::remove_dir(&self.0);
    }
}

fn try_recover_guard(lock_path: &Path, stale: Duration) -> Option<RecoverGuard> {
    let recover = recover_path_for(lock_path);
    if fs::create_dir(&recover).is_ok() {
        return Some(RecoverGuard(recover));
    }
    if is_stale(&recover, stale).ok() == Some(true) {
        // Safe to ignore remove failure: if another process already removed it, create_dir below decides ownership.
        let _ = fs::remove_dir_all(&recover);
        if fs::create_dir(&recover).is_ok() {
            return Some(RecoverGuard(recover));
        }
    }
    None
}

#[derive(Debug)]
pub struct LockGuard {
    path: PathBuf,
    identity: Option<DirIdentity>,
    /// Dropped to stop the mtime refresh.
    refresh: Option<mpsc::Sender<()>>,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        self.refresh.take();
        if let Some(expected) = self.identity
            && path_identity(&self.path) != Some(expected)
        {
            return;
        }
        // Best-effort release in Drop; a concurrent stale takeover may have already removed the directory.
        let _ = fs::remove_dir(&self.path);
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// A lock directory not refreshed for longer is taken over.
    pub stale: Duration,
    pub retry: Retry,
    /// While held, the lock's mtime is refreshed this often (`proper-lockfile`'s `update`); `None`: never.
    pub update: Option<Duration>,
}

/// How long another holder is waited for: tries `delay` apart (a lock directory has no event to wait on).
#[derive(Clone, Copy, Debug)]
pub struct Retry {
    pub delay: Duration,
    /// The delay doubles after each try, up to this; `None`: it stays `delay`.
    pub backoff_to: Option<Duration>,
    pub until: Until,
}

#[derive(Clone, Copy, Debug)]
pub enum Until {
    Tries(u32),
    Elapsed(Duration),
}

/// Settings and trust locks: `lockSync` retried 10 times, 20 ms apart, stale after 10 s.
pub const SYNC: Options = Options {
    stale: Duration::from_secs(10),
    retry: Retry {
        delay: Duration::from_millis(20),
        backoff_to: None,
        until: Until::Tries(10),
    },
    update: None,
};

fn would_block() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, "Lock file is already being held")
}

fn is_stale(path: &Path, stale: Duration) -> io::Result<bool> {
    let modified = fs::metadata(path).and_then(|m| m.modified())?;
    let age = SystemTime::now().duration_since(modified).unwrap_or_default();
    Ok(age > stale)
}

fn create_lock_dir(lock_path: &Path) -> io::Result<Option<DirIdentity>> {
    fs::create_dir(lock_path)?;
    Ok(path_identity(lock_path))
}

fn create_or_would_block(lock_path: &Path) -> io::Result<Option<DirIdentity>> {
    match create_lock_dir(lock_path) {
        Ok(id) => Ok(id),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(would_block()),
        Err(e) => Err(e),
    }
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn recover_stale(lock_path: &Path, stale: Duration) -> io::Result<Option<DirIdentity>> {
    let Some(_guard) = try_recover_guard(lock_path, stale) else {
        return Err(would_block());
    };
    match is_stale(lock_path, stale) {
        Ok(true) => remove_if_present(lock_path)?,
        Ok(false) => return Err(would_block()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    create_or_would_block(lock_path)
}

fn try_acquire(lock_path: &Path, stale: Duration) -> io::Result<Option<DirIdentity>> {
    match create_lock_dir(lock_path) {
        Ok(id) => return Ok(id),
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        Err(_) => {}
    }
    match is_stale(lock_path, stale) {
        Ok(false) => Err(would_block()),
        Ok(true) => recover_stale(lock_path, stale),
        Err(e) if e.kind() == io::ErrorKind::NotFound => create_or_would_block(lock_path),
        Err(e) => Err(e),
    }
}

fn spawn_refresh(lock_path: &Path, identity: Option<DirIdentity>, every: Duration) -> mpsc::Sender<()> {
    let (stop, stopped) = mpsc::channel::<()>();
    let touch = lock_path.to_path_buf();
    std::thread::spawn(move || {
        while let Err(mpsc::RecvTimeoutError::Timeout) = stopped.recv_timeout(every) {
            let Ok(dir) = fs::File::open(&touch) else {
                return;
            };
            if let Some(expected) = identity
                && dir.metadata().ok().and_then(|m| dir_identity(&m)) != Some(expected)
            {
                return;
            }
            if dir.set_modified(SystemTime::now()).is_err() {
                return;
            }
        }
    });
    stop
}

/// Locks `lock_path` (the `.lock` directory), retrying as `options.retry` says while another holder has it. A lock
/// still held after the last try is an error of kind `WouldBlock`.
pub fn acquire(lock_path: &Path, options: Options) -> io::Result<LockGuard> {
    let started = Instant::now();
    let mut tries = 1;
    let mut delay = options.retry.delay;
    let identity = loop {
        match try_acquire(lock_path, options.stale) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                let more = match options.retry.until {
                    Until::Tries(count) => tries < count,
                    Until::Elapsed(wait) => started.elapsed() < wait,
                };
                if !more {
                    return Err(e);
                }
                tries += 1;
                sleep(delay);
                if let Some(most) = options.retry.backoff_to {
                    delay = (delay * 2).min(most);
                }
            }
            Err(e) => return Err(e),
            Ok(id) => break id,
        }
    };
    let refresh = options.update.map(|every| spawn_refresh(lock_path, identity, every));
    Ok(LockGuard {
        path: lock_path.to_path_buf(),
        identity,
        refresh,
    })
}

/// The lock directory `proper-lockfile` uses for `file` with `realpath: false`.
pub fn lock_path_for(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_os_string();
    name.push(".lock");
    PathBuf::from(name)
}
