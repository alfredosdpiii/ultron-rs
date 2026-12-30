//! Private instance location resolution, platform defaults, and zero-`unsafe` local socket endpoint.

use crate::trust::{
    PosixConfigTrustWalker, TrustError, check_own_place, detect_user_private_group, ensure_private_dir,
    user_trust_policy, verify_private_dir_0700,
};
use roam_core::PiName;
use roam_core::ports::security::{
    LINUX_SUN_PATH_MAX, LocalSocketConfig, LocalSocketEndpoint, MACOS_SUN_PATH_MAX, PRIVATE_DIR_MODE, PeerCredentials,
    TrustRole,
};
use roam_core::wire::codec_error::{ChordError, ChordErrorCode, ChordErrorReason};
use rustix::fs::{CWD, lstat, readlink, renameat, symlinkat};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const DEFAULT_INSTANCE_NAME: &str = "default";
pub const LINUX_APP_DIR: &str = "ultron-roam";
pub const MACOS_APP_DIR: &str = "UltronRoam";
pub const LINUX_DEVICE_POLICY_DIR: &str = "/etc/ultron-roam";
pub const MACOS_DEVICE_POLICY_DIR: &str = "/Library/Application Support/UltronRoam";
pub const SERVER_SOCKET_FILE: &str = "server.sock";
pub const SHORT_LINK_HEX_LEN: usize = 16;

static LINK_SEQ: AtomicU64 = AtomicU64::new(1);

const CAPTURED_ENV_KEYS: [&str; 9] = [
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
    "XDG_RUNTIME_DIR",
    "DARWIN_USER_TEMP_DIR",
    "ULTRON_ROAM_VERSION",
    "ULTRON_ROAM_DEVICE_POLICY_DIR",
    "ULTRON_ROAM_DEVICE_POLICY_TRUSTED_OWNERS",
];

/// Host platform selector for pure, deterministic path resolution across Linux, macOS, and Windows hooks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostPlatform {
    Linux,
    MacOs,
    /// Explicit deferred Windows known-folder hook (`ERNDL-1059`); never fabricates fake paths.
    WindowsHook,
}

impl HostPlatform {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "windows") {
            Self::WindowsHook
        } else {
            Self::Linux
        }
    }

    pub const fn max_sun_path_bytes(self) -> usize {
        match self {
            Self::MacOs => MACOS_SUN_PATH_MAX,
            Self::Linux | Self::WindowsHook => LINUX_SUN_PATH_MAX,
        }
    }
}

/// Deferred Windows known-folder path hook (`ERNDL-1059`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowsKnownFolderHook;

impl WindowsKnownFolderHook {
    pub const TRACKING_ISSUE: &'static str = "ERNDL-1059";
}

/// Injectable environment snapshot for deterministic path resolution and trust checks without mutating process env.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathEnv {
    pub platform: HostPlatform,
    pub home: PathBuf,
    pub cwd: PathBuf,
    pub uid: u32,
    pub gid: u32,
    pub private_group: Option<u32>,
    pub vars: BTreeMap<String, String>,
}

impl PathEnv {
    pub fn from_process() -> Self {
        let lookup = |key: &str| std::env::var(key).ok();
        let home = std::env::var_os("HOME").map_or_else(PathBuf::new, PathBuf::from);
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
        Self::from_env_lookup(home, cwd, &lookup)
    }

    pub fn from_env_lookup(home: PathBuf, cwd: PathBuf, lookup: &dyn Fn(&str) -> Option<String>) -> Self {
        let uid = rustix::process::getuid().as_raw();
        let gid = rustix::process::getgid().as_raw();
        Self::from_lookup(HostPlatform::current(), home, cwd, uid, gid, lookup)
    }

    pub fn from_lookup(
        platform: HostPlatform,
        home: PathBuf,
        cwd: PathBuf,
        uid: u32,
        gid: u32,
        lookup: &dyn Fn(&str) -> Option<String>,
    ) -> Self {
        let mut vars = BTreeMap::new();
        for key in CAPTURED_ENV_KEYS {
            if let Some(val) = lookup(key) {
                vars.insert(key.to_owned(), val);
            }
        }
        let private_group = if platform == HostPlatform::WindowsHook {
            None
        } else {
            detect_user_private_group(uid, gid)
        };
        Self {
            platform,
            home,
            cwd,
            uid,
            gid,
            private_group,
            vars,
        }
    }

    pub fn var(&self, key: &str) -> Option<&str> {
        self.vars.get(key).map(String::as_str)
    }
}

/// Which Ultron Roam instance a CLI command selects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstanceSelector {
    Default,
    Named(PiName),
    PortableDir(PathBuf),
}

impl InstanceSelector {
    pub fn instance_name(&self) -> Option<&str> {
        match self {
            Self::Default => Some(DEFAULT_INSTANCE_NAME),
            Self::Named(name) => Some(name.as_str()),
            Self::PortableDir(_) => None,
        }
    }
}

/// Family root directories before per-instance suffixing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FamilyRoots {
    pub config: PathBuf,
    pub data: PathBuf,
    pub state: PathBuf,
    pub cache: PathBuf,
    pub runtime: Option<PathBuf>,
    pub device_policy: PathBuf,
}

/// Resolved private locations for a single Ultron Roam instance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstancePaths {
    pub instance_name: Option<String>,
    pub portable: bool,
    pub config_dir: PathBuf,
    pub plugin_roots: Vec<PathBuf>,
    pub data_dir: PathBuf,
    pub state_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub log_path: PathBuf,
    pub runtime_dir: Option<PathBuf>,
    pub socket_path: PathBuf,
    pub short_socket_link: Option<PathBuf>,
    pub device_policy_dir: PathBuf,
    pub agent_hidden_roots: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathError {
    WindowsDeferred,
    InvalidHome(PathBuf),
    InvalidPath {
        path: PathBuf,
        reason: String,
    },
    SocketPathTooLong {
        path: PathBuf,
        len: usize,
        max: usize,
        detail: String,
    },
    Trust(TrustError),
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WindowsDeferred => write!(
                f,
                "Ultron Roam on Windows is deferred under {} (known-folder path hook not yet enabled)",
                WindowsKnownFolderHook::TRACKING_ISSUE
            ),
            Self::InvalidHome(path) => write!(f, "HOME must be an absolute path, got `{}`", path.display()),
            Self::InvalidPath { path, reason } => write!(f, "invalid path `{}`: {reason}", path.display()),
            Self::SocketPathTooLong { path, len, max, detail } => write!(
                f,
                "socket path `{}` is {len} bytes (limit {max}): {detail}",
                path.display()
            ),
            Self::Trust(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for PathError {}

impl From<TrustError> for PathError {
    fn from(value: TrustError) -> Self {
        Self::Trust(value)
    }
}

/// Resolves the platform family roots without touching the filesystem.
pub fn resolve_family_roots(env: &PathEnv) -> Result<FamilyRoots, PathError> {
    if env.platform == HostPlatform::WindowsHook {
        return Err(PathError::WindowsDeferred);
    }
    let home = validate_abs_path(&env.home, "HOME").map_err(|_| PathError::InvalidHome(env.home.clone()))?;

    match env.platform {
        HostPlatform::Linux => {
            let config = xdg_dir(env.var("XDG_CONFIG_HOME"), &home, ".config").join(LINUX_APP_DIR);
            let data = xdg_dir(env.var("XDG_DATA_HOME"), &home, ".local/share").join(LINUX_APP_DIR);
            let state = xdg_dir(env.var("XDG_STATE_HOME"), &home, ".local/state").join(LINUX_APP_DIR);
            let cache = xdg_dir(env.var("XDG_CACHE_HOME"), &home, ".cache").join(LINUX_APP_DIR);
            let runtime = env
                .var("XDG_RUNTIME_DIR")
                .and_then(parse_abs_env_path)
                .map(|dir| dir.join(LINUX_APP_DIR));
            Ok(FamilyRoots {
                config,
                data,
                state,
                cache,
                runtime,
                device_policy: PathBuf::from(LINUX_DEVICE_POLICY_DIR),
            })
        }
        HostPlatform::MacOs => {
            let library = home.join("Library");
            let app_support = library.join("Application Support").join(MACOS_APP_DIR);
            let runtime = env
                .var("DARWIN_USER_TEMP_DIR")
                .and_then(parse_abs_env_path)
                .map(|dir| dir.join(LINUX_APP_DIR));
            Ok(FamilyRoots {
                config: app_support.join("config"),
                data: app_support,
                state: library.join("Logs").join(MACOS_APP_DIR),
                cache: library.join("Caches").join(MACOS_APP_DIR),
                runtime,
                device_policy: PathBuf::from(MACOS_DEVICE_POLICY_DIR),
            })
        }
        HostPlatform::WindowsHook => Err(PathError::WindowsDeferred),
    }
}

/// Pure, filesystem-free resolution of all private locations for `selector` under `env`.
pub fn resolve_instance_paths(selector: &InstanceSelector, env: &PathEnv) -> Result<InstancePaths, PathError> {
    let family = resolve_family_roots(env)?;
    let home = lexical_normalize(&env.home);
    let max_sun = env.platform.max_sun_path_bytes();

    match selector {
        InstanceSelector::Default | InstanceSelector::Named(_) => {
            let name = selector.instance_name().unwrap_or(DEFAULT_INSTANCE_NAME);
            let config_dir = family.config.join("instances").join(name);
            let data_dir = family.data.join("instances").join(name);
            let state_dir = family.state.join("instances").join(name);
            let cache_dir = family.cache.join("instances").join(name);
            let log_path = state_dir.join("logs").join("server.log");
            let socket_path = data_dir.join(SERVER_SOCKET_FILE);
            let short_socket_link =
                compute_short_socket_link(&socket_path, &data_dir, family.runtime.as_deref(), max_sun);
            let plugin_roots = vec![config_dir.join("plugins"), family.config.join("plugins")];
            let agent_hidden_roots = dedup_paths(vec![data_dir.clone(), state_dir.clone(), cache_dir.clone()]);

            Ok(InstancePaths {
                instance_name: Some(name.to_owned()),
                portable: false,
                config_dir,
                plugin_roots,
                data_dir,
                state_dir,
                cache_dir,
                log_path,
                runtime_dir: family.runtime,
                socket_path,
                short_socket_link,
                device_policy_dir: family.device_policy,
                agent_hidden_roots,
            })
        }
        InstanceSelector::PortableDir(raw_dir) => {
            if raw_dir.as_os_str().as_bytes().contains(&0) {
                return Err(PathError::InvalidPath {
                    path: raw_dir.clone(),
                    reason: "path contains NUL byte".to_owned(),
                });
            }
            let joined = if raw_dir.is_absolute() {
                raw_dir.clone()
            } else {
                let cwd = validate_abs_path(&env.cwd, "cwd")?;
                cwd.join(raw_dir)
            };
            let dir = lexical_normalize(&joined);
            if dir == Path::new("/") || dir == home {
                return Err(PathError::Trust(TrustError::ForbiddenOwnPlace(dir)));
            }
            let cache_dir = dir.join("cache");
            let log_path = dir.join("logs").join("server.log");
            let socket_path = dir.join(SERVER_SOCKET_FILE);
            let short_socket_link = compute_short_socket_link(&socket_path, &dir, family.runtime.as_deref(), max_sun);
            let plugin_roots = vec![dir.join("plugins")];
            let agent_hidden_roots = dedup_paths(vec![dir.clone(), cache_dir.clone()]);

            Ok(InstancePaths {
                instance_name: None,
                portable: true,
                config_dir: dir.clone(),
                plugin_roots,
                data_dir: dir.clone(),
                state_dir: dir,
                cache_dir,
                log_path,
                runtime_dir: family.runtime,
                socket_path,
                short_socket_link,
                device_policy_dir: family.device_policy,
                agent_hidden_roots,
            })
        }
    }
}

/// Validates existing ancestors, private `0o700` data dir (if present), and short-socket link safety without creating
/// any files or `chmod`-ing user config.
pub fn verify_paths_readonly(paths: &InstancePaths, env: &PathEnv) -> Result<(), PathError> {
    let walker = PosixConfigTrustWalker::for_user(env.private_group);
    let policy = user_trust_policy(env.uid);

    if paths.portable {
        check_own_place(&paths.data_dir, &env.home)?;
    }

    let _cfg = walker.walk_existing_ancestors(&paths.config_dir, &policy, TrustRole::Listing)?;
    let data_walk = walker.walk_existing_ancestors(&paths.data_dir, &policy, TrustRole::Listing)?;
    let _state = walker.walk_existing_ancestors(&paths.state_dir, &policy, TrustRole::Listing)?;
    let _cache = walker.walk_existing_ancestors(&paths.cache_dir, &policy, TrustRole::Listing)?;

    if data_walk.exists {
        verify_private_dir_0700(&paths.data_dir, env.uid, env.private_group)?;
    }

    let endpoint = PosixLocalSocketEndpoint::from_instance_paths(paths, env);
    if endpoint.config().needs_short_link() {
        verify_short_link_readonly(&endpoint, env)?;
    }
    Ok(())
}

/// State of a short-socket symlink in `runtime_dir` for a long `socket_path`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShortLinkState {
    NotNeeded,
    Missing {
        link_dir: PathBuf,
        socket_path: PathBuf,
    },
    Ready {
        link_dir: PathBuf,
        socket_path: PathBuf,
    },
    Stale {
        link_dir: PathBuf,
        actual_target: Option<PathBuf>,
        expected_target: PathBuf,
    },
}

/// Zero-`unsafe` implementation of `roam_core::ports::security::LocalSocketEndpoint`.
#[derive(Clone, Debug)]
pub struct PosixLocalSocketEndpoint {
    config: LocalSocketConfig,
    expected_uid: u32,
    private_group: Option<u32>,
}

impl PosixLocalSocketEndpoint {
    pub fn new(config: LocalSocketConfig, expected_uid: u32, private_group: Option<u32>) -> Self {
        Self {
            config,
            expected_uid,
            private_group,
        }
    }

    pub fn from_instance_paths(paths: &InstancePaths, env: &PathEnv) -> Self {
        Self {
            config: LocalSocketConfig {
                socket_path: paths.socket_path.clone(),
                runtime_dir: paths.runtime_dir.clone(),
                max_sun_path_bytes: env.platform.max_sun_path_bytes(),
                required_dir_mode: PRIVATE_DIR_MODE,
            },
            expected_uid: env.uid,
            private_group: env.private_group,
        }
    }

    /// Inspects the short-link state without creating or modifying anything on disk.
    ///
    /// Refuses foreign-UID symlinks and non-`0o700` runtime directories.
    pub fn inspect_short_link(&self) -> Result<ShortLinkState, ChordError> {
        if !self.config.needs_short_link() {
            return Ok(ShortLinkState::NotNeeded);
        }
        let Some(runtime_dir) = &self.config.runtime_dir else {
            return Err(ChordError {
                code: ChordErrorCode::Unavailable,
                reason: None,
                message: format!(
                    "socket path {} is {} bytes (>= {}), and no private runtime directory is configured",
                    self.config.socket_path.display(),
                    self.config.socket_path.as_os_str().as_bytes().len(),
                    self.config.max_sun_path_bytes
                ),
                details: None,
            });
        };
        let (data_dir, sock_name) = split_socket_path(&self.config.socket_path)?;
        let walker = PosixConfigTrustWalker::for_user(self.private_group);
        let policy = user_trust_policy(self.expected_uid);
        let rt_walk = walker
            .walk_existing_ancestors(runtime_dir, &policy, TrustRole::Listing)
            .map_err(TrustError::into_chord_error)?;
        if rt_walk.exists {
            self.verify_dir_mode(runtime_dir)?;
        }

        let link_dir = short_link_dir(runtime_dir, data_dir);
        let short_socket = link_dir.join(sock_name);
        if short_socket.as_os_str().as_bytes().len() >= self.config.max_sun_path_bytes {
            return Err(ChordError {
                code: ChordErrorCode::TooLarge,
                reason: Some(ChordErrorReason::Part),
                message: format!(
                    "short socket link {} is still {} bytes (limit {})",
                    short_socket.display(),
                    short_socket.as_os_str().as_bytes().len(),
                    self.config.max_sun_path_bytes
                ),
                details: None,
            });
        }

        match lstat(&link_dir) {
            Err(rustix::io::Errno::NOENT | rustix::io::Errno::NOTDIR) => Ok(ShortLinkState::Missing {
                link_dir,
                socket_path: short_socket,
            }),
            Err(err) => Err(ChordError {
                code: ChordErrorCode::Unavailable,
                reason: None,
                message: format!("lstat short link {} failed ({err})", link_dir.display()),
                details: None,
            }),
            Ok(st) => {
                if st.st_uid != self.expected_uid {
                    return Err(ChordError {
                        code: ChordErrorCode::Forbidden,
                        reason: None,
                        message: format!(
                            "refusing short link {} owned by uid {}, expected uid {}",
                            link_dir.display(),
                            st.st_uid,
                            self.expected_uid
                        ),
                        details: None,
                    });
                }
                let is_link = (st.st_mode & 0o170000) == 0o120000;
                if !is_link {
                    return Ok(ShortLinkState::Stale {
                        link_dir,
                        actual_target: None,
                        expected_target: data_dir.to_path_buf(),
                    });
                }
                let target_raw = readlink(&link_dir, Vec::new()).map_err(|err| ChordError {
                    code: ChordErrorCode::Unavailable,
                    reason: None,
                    message: format!("readlink {} failed ({err})", link_dir.display()),
                    details: None,
                })?;
                let target = PathBuf::from(OsStr::from_bytes(target_raw.as_bytes()));
                if target == data_dir {
                    Ok(ShortLinkState::Ready {
                        link_dir,
                        socket_path: short_socket,
                    })
                } else {
                    Ok(ShortLinkState::Stale {
                        link_dir,
                        actual_target: Some(target),
                        expected_target: data_dir.to_path_buf(),
                    })
                }
            }
        }
    }

    /// Ensures the private `0o700` runtime directory and short-socket symlink exist and point to `data_dir`,
    /// atomically replacing any stale owned link without following another user's link.
    pub fn ensure_short_link(&self, home: &Path) -> Result<PathBuf, ChordError> {
        if !self.config.needs_short_link() {
            return Ok(self.config.socket_path.clone());
        }
        let state = self.inspect_short_link()?;
        let Some(runtime_dir) = &self.config.runtime_dir else {
            return Err(ChordError {
                code: ChordErrorCode::Unavailable,
                reason: None,
                message: "no runtime directory configured for short socket link".to_owned(),
                details: None,
            });
        };
        let (data_dir, sock_name) = split_socket_path(&self.config.socket_path)?;
        ensure_private_dir(runtime_dir, home, self.expected_uid, self.private_group)
            .map_err(TrustError::into_chord_error)?;

        match state {
            ShortLinkState::NotNeeded => Ok(self.config.socket_path.clone()),
            ShortLinkState::Ready { socket_path, .. } => Ok(socket_path),
            ShortLinkState::Missing { link_dir, socket_path } => {
                atomic_replace_symlink(runtime_dir, data_dir, &link_dir)?;
                Ok(socket_path)
            }
            ShortLinkState::Stale { link_dir, .. } => {
                atomic_replace_symlink(runtime_dir, data_dir, &link_dir)?;
                Ok(link_dir.join(sock_name))
            }
        }
    }
}

impl LocalSocketEndpoint for PosixLocalSocketEndpoint {
    fn config(&self) -> &LocalSocketConfig {
        &self.config
    }

    fn effective_bind_path(&self) -> Result<PathBuf, ChordError> {
        match self.inspect_short_link()? {
            ShortLinkState::NotNeeded => Ok(self.config.socket_path.clone()),
            ShortLinkState::Ready { socket_path, .. } | ShortLinkState::Missing { socket_path, .. } => Ok(socket_path),
            ShortLinkState::Stale {
                link_dir,
                actual_target,
                expected_target,
            } => Err(ChordError {
                code: ChordErrorCode::Gone,
                reason: None,
                message: format!(
                    "stale short link {} points to {:?}, expected {}",
                    link_dir.display(),
                    actual_target,
                    expected_target.display()
                ),
                details: None,
            }),
        }
    }

    fn verify_peer(&self, peer: PeerCredentials) -> Result<(), ChordError> {
        if peer.uid == self.expected_uid {
            return Ok(());
        }
        Err(ChordError {
            code: ChordErrorCode::Forbidden,
            reason: None,
            message: format!("peer uid {} denied; expected uid {}", peer.uid, self.expected_uid),
            details: None,
        })
    }

    fn verify_dir_mode(&self, dir: &Path) -> Result<(), ChordError> {
        verify_private_dir_0700(dir, self.expected_uid, self.private_group)
            .map(|_| ())
            .map_err(TrustError::into_chord_error)
    }
}

fn verify_short_link_readonly(endpoint: &PosixLocalSocketEndpoint, env: &PathEnv) -> Result<(), PathError> {
    let socket = &endpoint.config().socket_path;
    let max = env.platform.max_sun_path_bytes();
    let len = socket.as_os_str().as_bytes().len();

    match endpoint.inspect_short_link() {
        Ok(ShortLinkState::NotNeeded | ShortLinkState::Ready { .. } | ShortLinkState::Missing { .. }) => Ok(()),
        Ok(ShortLinkState::Stale {
            link_dir,
            actual_target,
            expected_target,
        }) => Err(PathError::InvalidPath {
            path: link_dir,
            reason: format!(
                "stale short link points to {:?}, expected {}",
                actual_target,
                expected_target.display()
            ),
        }),
        Err(err) => Err(PathError::SocketPathTooLong {
            path: socket.clone(),
            len,
            max,
            detail: err.message,
        }),
    }
}

fn atomic_replace_symlink(runtime_dir: &Path, target: &Path, dest: &Path) -> Result<(), ChordError> {
    let seq = LINK_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let staging = runtime_dir.join(format!(".roam-link-{pid}-{seq}"));
    symlinkat(target, CWD, &staging).map_err(|err| ChordError {
        code: ChordErrorCode::Unavailable,
        reason: None,
        message: format!("symlinkat {} -> {} failed ({err})", staging.display(), target.display()),
        details: None,
    })?;
    if let Err(err) = renameat(CWD, &staging, CWD, dest) {
        let _ = std::fs::remove_file(&staging);
        return Err(ChordError {
            code: ChordErrorCode::Unavailable,
            reason: None,
            message: format!("renameat {} -> {} failed ({err})", staging.display(), dest.display()),
            details: None,
        });
    }
    Ok(())
}

fn split_socket_path(socket_path: &Path) -> Result<(&Path, &OsStr), ChordError> {
    let Some(data_dir) = socket_path.parent() else {
        return Err(ChordError {
            code: ChordErrorCode::Invalid,
            reason: Some(ChordErrorReason::Args),
            message: format!("socket path {} has no parent directory", socket_path.display()),
            details: None,
        });
    };
    let Some(file_name) = socket_path.file_name() else {
        return Err(ChordError {
            code: ChordErrorCode::Invalid,
            reason: Some(ChordErrorReason::Args),
            message: format!("socket path {} has no file name", socket_path.display()),
            details: None,
        });
    };
    Ok((data_dir, file_name))
}

fn compute_short_socket_link(
    socket_path: &Path,
    data_dir: &Path,
    runtime_dir: Option<&Path>,
    max_sun_path_bytes: usize,
) -> Option<PathBuf> {
    if socket_path.as_os_str().as_bytes().len() < max_sun_path_bytes {
        return None;
    }
    let rt = runtime_dir?;
    let file_name = socket_path
        .file_name()
        .unwrap_or_else(|| OsStr::new(SERVER_SOCKET_FILE));
    Some(short_link_dir(rt, data_dir).join(file_name))
}

pub use roam_server::short_link_dir;

fn xdg_dir(raw: Option<&str>, home: &Path, fallback_rel: &str) -> PathBuf {
    raw.and_then(parse_abs_env_path)
        .unwrap_or_else(|| lexical_normalize(&home.join(fallback_rel)))
}

fn parse_abs_env_path(raw: &str) -> Option<PathBuf> {
    if raw.is_empty() || raw.contains('\0') || !raw.starts_with('/') {
        return None;
    }
    Some(lexical_normalize(Path::new(raw)))
}

fn validate_abs_path(path: &Path, label: &str) -> Result<PathBuf, PathError> {
    let bytes = path.as_os_str().as_bytes();
    if bytes.is_empty() || !path.is_absolute() || bytes.contains(&0) {
        return Err(PathError::InvalidPath {
            path: path.to_path_buf(),
            reason: format!("{label} must be an absolute path without NUL bytes"),
        });
    }
    Ok(lexical_normalize(path))
}

/// Pure lexical path normalization that collapses `.` and `..` without dereferencing symlinks.
pub fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(out.components().next_back(), Some(Component::RootDir) | None) {
                    out.pop();
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

fn dedup_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        if !out.contains(&path) {
            out.push(path);
        }
    }
    out
}
