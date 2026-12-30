//! Atomic single-owner Unix socket election (`InstanceLease`) and `SO_PEERCRED` peer authentication.
//!
//! Election uses a short-lived exclusive `flock` guard on `<data>/.<role>.lock`, binds a temporary
//! socket in the private `0o700` data directory (via a short symlink under `runtime_dir` when the
//! path would exceed the OS `sun_path` limit), probes any existing socket path, and publishes the
//! listener atomically via `rustix::fs::rename`. On release, the socket is unlinked only if `lstat`
//! still matches its `(dev, ino)` so a losing or delayed release can never delete a live winner's socket.

use roam_core::ports::security::{LINUX_SUN_PATH_MAX, MACOS_SUN_PATH_MAX, PRIVATE_DIR_MODE, PeerCredentials};
use rustix::fs::{CWD, FlockOperation, Mode, Stat, chmod, flock, lstat, readlink, rename, renameat, symlinkat, unlink};
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::{UnixListener as StdUnixListener, UnixStream as StdUnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::net::{UnixListener, UnixStream};

pub const SERVER_SOCKET_FILE: &str = "server.sock";
pub const SUPERVISOR_SOCKET_FILE: &str = "supervisor.sock";
pub const SERVER_LOCK_FILE: &str = ".server.sock.lock";
pub const SUPERVISOR_LOCK_FILE: &str = ".supervisor.sock.lock";
pub const SHORT_LINK_HEX_LEN: usize = 16;
pub const GUARD_TIMEOUT: Duration = Duration::from_secs(10);

const FILE_TYPE_MASK: u32 = 0o170000;
const S_IFDIR: u32 = 0o040000;
const S_IFLNK: u32 = 0o120000;
const PERM_MASK: u32 = 0o7777;
const OTHER_BITS_MASK: u32 = 0o077;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Platform `sun_path` byte limit.
pub const fn default_max_sun_path_bytes() -> usize {
    if cfg!(target_os = "macos") {
        MACOS_SUN_PATH_MAX
    } else {
        LINUX_SUN_PATH_MAX
    }
}

/// Strictly separated local Unix socket roles inside an instance's private data directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SocketRole {
    Server,
    Supervisor,
}

impl SocketRole {
    pub const fn socket_filename(self) -> &'static str {
        match self {
            Self::Server => SERVER_SOCKET_FILE,
            Self::Supervisor => SUPERVISOR_SOCKET_FILE,
        }
    }

    pub const fn lock_filename(self) -> &'static str {
        match self {
            Self::Server => SERVER_LOCK_FILE,
            Self::Supervisor => SUPERVISOR_LOCK_FILE,
        }
    }

    pub fn socket_path(self, data_dir: &Path) -> PathBuf {
        data_dir.join(self.socket_filename())
    }

    pub fn lock_path(self, data_dir: &Path) -> PathBuf {
        data_dir.join(self.lock_filename())
    }
}

/// Device/inode identity of a published socket file, verified before unlink on release.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SocketIdentity {
    pub dev: u64,
    pub ino: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LeaseError {
    NotPrivateDir {
        path: PathBuf,
        reason: String,
    },
    ShortLinkUnavailable {
        path: PathBuf,
        reason: String,
    },
    GuardTimeout {
        lock_path: PathBuf,
    },
    PeerRejected {
        expected_uid: u32,
        actual_uid: u32,
        pid: Option<i32>,
    },
    Io {
        path: PathBuf,
        message: String,
    },
}

impl fmt::Display for LeaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotPrivateDir { path, reason } => {
                write!(f, "directory {} is not private 0700: {reason}", path.display())
            }
            Self::ShortLinkUnavailable { path, reason } => {
                write!(f, "short socket link unavailable for {}: {reason}", path.display())
            }
            Self::GuardTimeout { lock_path } => {
                write!(f, "timed out waiting for election guard {}", lock_path.display())
            }
            Self::PeerRejected {
                expected_uid,
                actual_uid,
                pid,
            } => {
                write!(
                    f,
                    "peer credential rejected: expected uid {expected_uid}, got uid {actual_uid} (pid {pid:?})"
                )
            }
            Self::Io { path, message } => write!(f, "socket i/o error at {}: {message}", path.display()),
        }
    }
}

impl std::error::Error for LeaseError {}

/// Injectable peer credential verifier for testing foreign-UID rejection alongside real `SO_PEERCRED`.
pub trait PeerVerifier: Send + Sync {
    fn verify(&self, peer: PeerCredentials) -> Result<(), LeaseError>;
}

/// Safe `SO_PEERCRED` peer authentication policy for local Unix sockets.
#[derive(Clone)]
pub struct PeerAuthPolicy {
    expected_uid: u32,
    verifier: Option<Arc<dyn PeerVerifier>>,
}

impl fmt::Debug for PeerAuthPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PeerAuthPolicy")
            .field("expected_uid", &self.expected_uid)
            .field("custom_verifier", &self.verifier.is_some())
            .finish()
    }
}

impl PeerAuthPolicy {
    pub fn same_uid(expected_uid: u32) -> Self {
        Self {
            expected_uid,
            verifier: None,
        }
    }

    pub fn current_user() -> Self {
        Self::same_uid(rustix::process::getuid().as_raw())
    }

    pub fn with_verifier(expected_uid: u32, verifier: Arc<dyn PeerVerifier>) -> Self {
        Self {
            expected_uid,
            verifier: Some(verifier),
        }
    }

    pub fn expected_uid(&self) -> u32 {
        self.expected_uid
    }

    pub fn verify_credentials(&self, peer: PeerCredentials) -> Result<(), LeaseError> {
        if let Some(custom) = &self.verifier {
            return custom.verify(peer);
        }
        if peer.uid != self.expected_uid {
            return Err(LeaseError::PeerRejected {
                expected_uid: self.expected_uid,
                actual_uid: peer.uid,
                pid: peer.pid,
            });
        }
        Ok(())
    }

    /// Reads OS-verified `SO_PEERCRED` from `stream` (zero `unsafe`) and enforces this policy.
    pub fn verify_stream(&self, stream: &UnixStream) -> Result<PeerCredentials, LeaseError> {
        let cred = stream.peer_cred().map_err(|err| LeaseError::Io {
            path: PathBuf::from("<unix-peer>"),
            message: format!("peer_cred failed ({err})"),
        })?;
        let peer = PeerCredentials {
            uid: cred.uid(),
            gid: cred.gid(),
            pid: cred.pid(),
        };
        self.verify_credentials(peer)?;
        Ok(peer)
    }
}

/// Result of attempting to elect this process as the sole owner of a socket role.
#[derive(Debug)]
pub enum ElectionOutcome {
    Acquired(InstanceLease),
    Held,
}

/// Owned Unix listener lease bound atomically to `<data>/<role>.sock`.
#[derive(Debug)]
pub struct InstanceLease {
    role: SocketRole,
    socket_path: PathBuf,
    bind_path: PathBuf,
    identity: SocketIdentity,
    listener: Option<UnixListener>,
    released: bool,
}

impl InstanceLease {
    /// Attempts single-owner election on `role` under `data_dir`.
    pub async fn acquire(
        role: SocketRole,
        data_dir: &Path,
        runtime_dir: Option<&Path>,
        max_sun_path_bytes: usize,
    ) -> Result<ElectionOutcome, LeaseError> {
        let data_dir = data_dir.to_path_buf();
        let runtime_dir = runtime_dir.map(Path::to_path_buf);
        let outcome = tokio::task::spawn_blocking(move || {
            acquire_blocking(role, &data_dir, runtime_dir.as_deref(), max_sun_path_bytes)
        })
        .await
        .map_err(|err| LeaseError::Io {
            path: role.socket_path(Path::new(".")),
            message: format!("election task failed ({err})"),
        })??;

        let BlockingElection::Acquired(bound) = outcome else {
            return Ok(ElectionOutcome::Held);
        };
        let listener = into_tokio_listener(bound.std_listener, &bound.bind_path)?;
        Ok(ElectionOutcome::Acquired(Self {
            role,
            socket_path: bound.socket_path,
            bind_path: bound.bind_path,
            identity: bound.identity,
            listener: Some(listener),
            released: false,
        }))
    }

    pub fn role(&self) -> SocketRole {
        self.role
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn bind_path(&self) -> &Path {
        &self.bind_path
    }

    pub fn identity(&self) -> SocketIdentity {
        self.identity
    }

    pub fn listener(&self) -> Result<&UnixListener, LeaseError> {
        self.listener.as_ref().ok_or_else(|| LeaseError::Io {
            path: self.socket_path.clone(),
            message: "lease already released".to_owned(),
        })
    }

    /// Accepts one connection and enforces `auth` (`SO_PEERCRED`) before returning the stream.
    pub async fn accept_authenticated(
        &self,
        auth: &PeerAuthPolicy,
    ) -> Result<(UnixStream, PeerCredentials), LeaseError> {
        let listener = self.listener()?;
        let (stream, _addr) = listener.accept().await.map_err(|err| LeaseError::Io {
            path: self.socket_path.clone(),
            message: format!("accept failed ({err})"),
        })?;
        let peer = auth.verify_stream(&stream)?;
        Ok((stream, peer))
    }

    /// Closes the listener and unlinks `<data>/<role>.sock` only if `lstat` still matches its own `(dev, ino)`.
    pub fn release(&mut self) -> Result<(), LeaseError> {
        if self.released {
            return Ok(());
        }
        self.released = true;
        drop(self.listener.take());
        unlink_if_same_inode(&self.socket_path, self.identity)
    }
}

impl Drop for InstanceLease {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

struct BoundLease {
    socket_path: PathBuf,
    bind_path: PathBuf,
    identity: SocketIdentity,
    std_listener: StdUnixListener,
}

enum BlockingElection {
    Held,
    Acquired(BoundLease),
}

fn into_tokio_listener(std_listener: StdUnixListener, bind_path: &Path) -> Result<UnixListener, LeaseError> {
    std_listener.set_nonblocking(true).map_err(|err| LeaseError::Io {
        path: bind_path.to_path_buf(),
        message: format!("set_nonblocking failed ({err})"),
    })?;
    UnixListener::from_std(std_listener).map_err(|err| LeaseError::Io {
        path: bind_path.to_path_buf(),
        message: format!("tokio UnixListener conversion failed ({err})"),
    })
}

fn acquire_blocking(
    role: SocketRole,
    data_dir: &Path,
    runtime_dir: Option<&Path>,
    max_sun_path_bytes: usize,
) -> Result<BlockingElection, LeaseError> {
    let expected_uid = rustix::process::getuid().as_raw();
    verify_private_0700(data_dir, expected_uid)?;

    let socket_path = role.socket_path(data_dir);
    let _guard = acquire_flock_guard(&role.lock_path(data_dir), GUARD_TIMEOUT)?;

    let effective_dir = resolve_effective_dir(data_dir, role.socket_filename(), runtime_dir, max_sun_path_bytes, true)?;
    let effective_socket_path = effective_dir.join(role.socket_filename());
    if is_live_socket(&effective_socket_path)? {
        return Ok(BlockingElection::Held);
    }

    let (std_listener, temp_canonical, identity) = bind_temp_listener(data_dir, &effective_dir)?;
    if let Err(err) = rename(&temp_canonical, &socket_path) {
        drop(std_listener);
        let _ = unlink(&temp_canonical);
        return Err(LeaseError::Io {
            path: socket_path,
            message: format!("atomic rename failed ({err})"),
        });
    }

    Ok(BlockingElection::Acquired(BoundLease {
        socket_path,
        bind_path: effective_socket_path,
        identity,
        std_listener,
    }))
}

fn acquire_flock_guard(lock_path: &Path, timeout: Duration) -> Result<File, LeaseError> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(lock_path)
        .map_err(|err| LeaseError::Io {
            path: lock_path.to_path_buf(),
            message: format!("open election lock failed ({err})"),
        })?;
    let _ = chmod(lock_path, Mode::from_raw_mode(0o600));

    let deadline = Instant::now() + timeout;
    loop {
        match flock(&file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(file),
            Err(rustix::io::Errno::WOULDBLOCK | rustix::io::Errno::INTR) => {
                if Instant::now() >= deadline {
                    return Err(LeaseError::GuardTimeout {
                        lock_path: lock_path.to_path_buf(),
                    });
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(err) => {
                return Err(LeaseError::Io {
                    path: lock_path.to_path_buf(),
                    message: format!("flock failed ({err})"),
                });
            }
        }
    }
}

fn is_live_socket(effective_socket_path: &Path) -> Result<bool, LeaseError> {
    match StdUnixStream::connect(effective_socket_path) {
        Ok(_stream) => Ok(true),
        Err(err) => {
            if err.kind() == ErrorKind::WouldBlock
                || err.raw_os_error() == Some(rustix::io::Errno::AGAIN.raw_os_error())
            {
                return Ok(true);
            }
            if matches!(
                err.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused | ErrorKind::NotConnected
            ) || err.raw_os_error() == Some(rustix::io::Errno::NOTSOCK.raw_os_error())
            {
                return Ok(false);
            }
            Err(LeaseError::Io {
                path: effective_socket_path.to_path_buf(),
                message: format!("probe existing socket failed ({err})"),
            })
        }
    }
}

fn bind_temp_listener(
    data_dir: &Path,
    effective_dir: &Path,
) -> Result<(StdUnixListener, PathBuf, SocketIdentity), LeaseError> {
    let pid_part = std::process::id() & 0xffff;
    for _ in 0..32 {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed) & 0xffff;
        let name = format!(".t{pid_part:04x}{seq:04x}");
        let temp_bind = effective_dir.join(&name);
        let listener = match StdUnixListener::bind(&temp_bind) {
            Ok(l) => l,
            Err(err) if err.kind() == ErrorKind::AddrInUse => continue,
            Err(err) => {
                return Err(LeaseError::Io {
                    path: temp_bind,
                    message: format!("bind temp socket failed ({err})"),
                });
            }
        };
        let temp_canonical = data_dir.join(&name);
        let identity = finalize_temp_socket(&temp_canonical, &listener)?;
        return Ok((listener, temp_canonical, identity));
    }
    Err(LeaseError::Io {
        path: effective_dir.to_path_buf(),
        message: "exhausted temporary socket names".to_owned(),
    })
}

fn finalize_temp_socket(temp_canonical: &Path, _listener: &StdUnixListener) -> Result<SocketIdentity, LeaseError> {
    if let Err(err) = chmod(temp_canonical, Mode::from_raw_mode(0o600)) {
        let _ = unlink(temp_canonical);
        return Err(LeaseError::Io {
            path: temp_canonical.to_path_buf(),
            message: format!("chmod temp socket failed ({err})"),
        });
    }
    let st = lstat(temp_canonical).map_err(|err| {
        let _ = unlink(temp_canonical);
        LeaseError::Io {
            path: temp_canonical.to_path_buf(),
            message: format!("lstat temp socket failed ({err})"),
        }
    })?;
    Ok(SocketIdentity {
        dev: st.st_dev,
        ino: st.st_ino,
    })
}

fn unlink_if_same_inode(socket_path: &Path, expected: SocketIdentity) -> Result<(), LeaseError> {
    let st = match lstat(socket_path) {
        Ok(st) => st,
        Err(rustix::io::Errno::NOENT) => return Ok(()),
        Err(err) => {
            return Err(LeaseError::Io {
                path: socket_path.to_path_buf(),
                message: format!("lstat on release failed ({err})"),
            });
        }
    };
    if st.st_dev != expected.dev || st.st_ino != expected.ino {
        return Ok(());
    }
    match unlink(socket_path) {
        Ok(()) | Err(rustix::io::Errno::NOENT) => Ok(()),
        Err(err) => Err(LeaseError::Io {
            path: socket_path.to_path_buf(),
            message: format!("unlink on release failed ({err})"),
        }),
    }
}

fn check_owned_dir_stat(dir: &Path, st: &Stat, expected_uid: u32) -> Result<(), LeaseError> {
    let file_type = st.st_mode & FILE_TYPE_MASK;
    if file_type == S_IFLNK {
        return Err(LeaseError::NotPrivateDir {
            path: dir.to_path_buf(),
            reason: "must not be a symlink".to_owned(),
        });
    }
    if file_type != S_IFDIR {
        return Err(LeaseError::NotPrivateDir {
            path: dir.to_path_buf(),
            reason: "not a directory".to_owned(),
        });
    }
    if st.st_uid != expected_uid {
        return Err(LeaseError::NotPrivateDir {
            path: dir.to_path_buf(),
            reason: format!("owned by uid {}, expected {expected_uid}", st.st_uid),
        });
    }
    Ok(())
}

/// Ensures `dir` exists as a real (non-symlink) directory owned by the current user with `0o700` permissions.
pub fn ensure_private_0700(dir: &Path) -> Result<(), LeaseError> {
    let expected_uid = rustix::process::getuid().as_raw();
    match lstat(dir) {
        Ok(st) => {
            check_owned_dir_stat(dir, &st, expected_uid)?;
            if (st.st_mode & OTHER_BITS_MASK) != 0 {
                chmod(dir, Mode::from_raw_mode(PRIVATE_DIR_MODE)).map_err(|err| LeaseError::Io {
                    path: dir.to_path_buf(),
                    message: format!("chmod 0700 failed ({err})"),
                })?;
            }
        }
        Err(rustix::io::Errno::NOENT) => {
            std::fs::create_dir_all(dir).map_err(|err| LeaseError::Io {
                path: dir.to_path_buf(),
                message: format!("create_dir_all failed ({err})"),
            })?;
            chmod(dir, Mode::from_raw_mode(PRIVATE_DIR_MODE)).map_err(|err| LeaseError::Io {
                path: dir.to_path_buf(),
                message: format!("chmod 0700 failed ({err})"),
            })?;
        }
        Err(err) => {
            return Err(LeaseError::Io {
                path: dir.to_path_buf(),
                message: format!("lstat failed ({err})"),
            });
        }
    }
    verify_private_0700(dir, expected_uid)
}

/// Verifies `dir` exists as a non-symlink directory owned by `expected_uid` with no group/other access bits.
pub fn verify_private_0700(dir: &Path, expected_uid: u32) -> Result<(), LeaseError> {
    let st = lstat(dir).map_err(|err| LeaseError::NotPrivateDir {
        path: dir.to_path_buf(),
        reason: format!("lstat failed ({err})"),
    })?;
    check_owned_dir_stat(dir, &st, expected_uid)?;
    if (st.st_mode & OTHER_BITS_MASK) != 0 {
        return Err(LeaseError::NotPrivateDir {
            path: dir.to_path_buf(),
            reason: format!("mode {:04o} allows group/other access", st.st_mode & PERM_MASK),
        });
    }
    Ok(())
}

/// Deterministic 16-hex-char SHA-256 short link path under `runtime_dir` pointing to `data_dir`.
pub fn short_link_dir(runtime_dir: &Path, data_dir: &Path) -> PathBuf {
    let digest = Sha256::digest(data_dir.as_os_str().as_bytes());
    let mut hex = String::with_capacity(SHORT_LINK_HEX_LEN);
    for byte in digest.iter().take(SHORT_LINK_HEX_LEN / 2) {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    runtime_dir.join(hex)
}

/// Resolves the socket connect path without creating or mutating any filesystem entry.
pub fn resolve_connect_path(
    socket_path: &Path,
    runtime_dir: Option<&Path>,
    max_sun_path_bytes: usize,
) -> Result<PathBuf, LeaseError> {
    if socket_path.as_os_str().as_bytes().len() < max_sun_path_bytes {
        return Ok(socket_path.to_path_buf());
    }
    let data_dir = socket_path.parent().ok_or_else(|| LeaseError::ShortLinkUnavailable {
        path: socket_path.to_path_buf(),
        reason: "socket path has no parent directory".to_owned(),
    })?;
    let file_name =
        socket_path
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or_else(|| LeaseError::ShortLinkUnavailable {
                path: socket_path.to_path_buf(),
                reason: "socket path has no valid file name".to_owned(),
            })?;
    let effective_dir = resolve_effective_dir(data_dir, file_name, runtime_dir, max_sun_path_bytes, false)?;
    Ok(effective_dir.join(file_name))
}

fn resolve_effective_dir(
    data_dir: &Path,
    socket_filename: &str,
    runtime_dir: Option<&Path>,
    max_sun_path_bytes: usize,
    create_if_missing: bool,
) -> Result<PathBuf, LeaseError> {
    let max_entry_len = socket_filename.len().max(10);
    let direct_len = data_dir.as_os_str().as_bytes().len() + 1 + max_entry_len;
    if direct_len < max_sun_path_bytes {
        return Ok(data_dir.to_path_buf());
    }
    let rt = runtime_dir.ok_or_else(|| LeaseError::ShortLinkUnavailable {
        path: data_dir.join(socket_filename),
        reason: format!(
            "path length {direct_len} >= {max_sun_path_bytes} and no private runtime directory is configured"
        ),
    })?;
    let expected_uid = rustix::process::getuid().as_raw();
    prepare_runtime_dir(rt, expected_uid, create_if_missing)?;

    let link_dir = short_link_dir(rt, data_dir);
    let link_socket_len = link_dir.as_os_str().as_bytes().len() + 1 + max_entry_len;
    if link_socket_len >= max_sun_path_bytes {
        return Err(LeaseError::ShortLinkUnavailable {
            path: link_dir,
            reason: format!("short link path length {link_socket_len} still >= {max_sun_path_bytes}"),
        });
    }
    ensure_or_verify_short_link(rt, data_dir, &link_dir, expected_uid, create_if_missing)?;
    Ok(link_dir)
}

fn prepare_runtime_dir(rt: &Path, expected_uid: u32, create_if_missing: bool) -> Result<(), LeaseError> {
    if create_if_missing {
        ensure_private_0700(rt)
    } else if lstat(rt).is_ok() {
        verify_private_0700(rt, expected_uid)
    } else {
        Ok(())
    }
}

fn ensure_or_verify_short_link(
    rt: &Path,
    data_dir: &Path,
    link_dir: &Path,
    expected_uid: u32,
    create_if_missing: bool,
) -> Result<(), LeaseError> {
    let st = match lstat(link_dir) {
        Ok(st) => st,
        Err(rustix::io::Errno::NOENT) => {
            if create_if_missing {
                atomic_replace_symlink(rt, data_dir, link_dir)?;
            }
            return Ok(());
        }
        Err(err) => {
            return Err(LeaseError::Io {
                path: link_dir.to_path_buf(),
                message: format!("lstat short link failed ({err})"),
            });
        }
    };
    if st.st_uid != expected_uid {
        return Err(LeaseError::ShortLinkUnavailable {
            path: link_dir.to_path_buf(),
            reason: format!("short link owned by uid {}, expected {expected_uid}", st.st_uid),
        });
    }
    if (st.st_mode & FILE_TYPE_MASK) != S_IFLNK {
        return Err(LeaseError::ShortLinkUnavailable {
            path: link_dir.to_path_buf(),
            reason: "short link path exists and is not a symlink".to_owned(),
        });
    }
    let target = readlink(link_dir, Vec::new()).map_err(|err| LeaseError::Io {
        path: link_dir.to_path_buf(),
        message: format!("readlink failed ({err})"),
    })?;
    let target_path = PathBuf::from(OsStr::from_bytes(target.as_bytes()));
    if target_path == data_dir {
        return Ok(());
    }
    if !create_if_missing {
        return Err(LeaseError::ShortLinkUnavailable {
            path: link_dir.to_path_buf(),
            reason: format!(
                "stale short link points to {}, expected {}",
                target_path.display(),
                data_dir.display()
            ),
        });
    }
    atomic_replace_symlink(rt, data_dir, link_dir)
}

fn atomic_replace_symlink(runtime_dir: &Path, target: &Path, dest: &Path) -> Result<(), LeaseError> {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let staging = runtime_dir.join(format!(".roam-sl-{pid}-{seq}"));
    symlinkat(target, CWD, &staging).map_err(|err| LeaseError::Io {
        path: staging.clone(),
        message: format!("symlinkat failed ({err})"),
    })?;
    if let Err(err) = renameat(CWD, &staging, CWD, dest) {
        let _ = unlink(&staging);
        return Err(LeaseError::Io {
            path: dest.to_path_buf(),
            message: format!("renameat short link failed ({err})"),
        });
    }
    Ok(())
}
