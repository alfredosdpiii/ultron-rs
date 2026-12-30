use crate::wire::codec_error::ChordError;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const PRIVATE_DIR_MODE: u32 = 0o700;
pub const LINUX_SUN_PATH_MAX: usize = 108;
pub const MACOS_SUN_PATH_MAX: usize = 103;
pub const MAX_SYMLINK_HOPS: usize = 40;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalSocketConfig {
    pub socket_path: PathBuf,
    pub runtime_dir: Option<PathBuf>,
    pub max_sun_path_bytes: usize,
    pub required_dir_mode: u32,
}

impl LocalSocketConfig {
    pub fn platform_default(socket_path: PathBuf, runtime_dir: Option<PathBuf>) -> Self {
        let max_sun_path_bytes = if cfg!(target_os = "macos") {
            MACOS_SUN_PATH_MAX
        } else {
            LINUX_SUN_PATH_MAX
        };
        Self {
            socket_path,
            runtime_dir,
            max_sun_path_bytes,
            required_dir_mode: PRIVATE_DIR_MODE,
        }
    }

    pub fn needs_short_link(&self) -> bool {
        self.socket_path.as_os_str().len() >= self.max_sun_path_bytes
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerCredentials {
    pub uid: u32,
    pub gid: u32,
    pub pid: Option<i32>,
}

/// Gate C local Unix socket endpoint with `0o700` dir enforcement, short-link routing, and `SO_PEERCRED`.
pub trait LocalSocketEndpoint: Send + Sync {
    fn config(&self) -> &LocalSocketConfig;
    fn effective_bind_path(&self) -> Result<PathBuf, ChordError>;
    fn verify_peer(&self, peer: PeerCredentials) -> Result<(), ChordError>;
    fn verify_dir_mode(&self, dir: &Path) -> Result<(), ChordError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustRole {
    File,
    Link,
    Listing,
    Traversed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStamp {
    pub dev: u64,
    pub ino: u64,
    pub uid: u32,
    pub mode: u32,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigTrustPolicy {
    pub trusted_owners: Vec<u32>,
    pub max_symlink_hops: usize,
    pub allow_sticky_traversed: bool,
    pub allow_sticky_listing: bool,
}

impl ConfigTrustPolicy {
    pub fn for_owners(trusted_owners: Vec<u32>) -> Self {
        Self {
            trusted_owners,
            max_symlink_hops: MAX_SYMLINK_HOPS,
            allow_sticky_traversed: true,
            allow_sticky_listing: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedFileRead {
    pub resolved_path: PathBuf,
    pub stamp: FileStamp,
    pub bytes: Vec<u8>,
}

/// Gate C symlink-ancestor config trust walker (`lstat` + `readlink` + `O_NOFOLLOW` + `fstat` stamp check).
pub trait ConfigTrustWalker: Send + Sync {
    fn read_trusted_file(
        &self,
        path: &Path,
        role: TrustRole,
        policy: &ConfigTrustPolicy,
    ) -> Result<VerifiedFileRead, ChordError>;

    fn verify_directory_listing(&self, dir: &Path, policy: &ConfigTrustPolicy) -> Result<FileStamp, ChordError>;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpAdmissionRequest {
    pub host_headers: Vec<String>,
    pub origin_header: Option<String>,
    pub forwarded_for: Option<String>,
    pub local_is_loopback: bool,
    pub verified_relay: bool,
    pub is_chord_websocket: bool,
    pub local_port: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdmittedOrigin {
    pub host: String,
    pub origin: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum HttpAdmissionDecision {
    Admit(AdmittedOrigin),
    Reject { status: u16, reason: String },
}

/// Gate C HTTP `Host` admission and `/chord` WebSocket `Origin` CSWSH enforcement.
pub trait HttpAdmissionPolicy: Send + Sync {
    fn public_hosts(&self) -> &[String];
    fn admit_request(&self, req: &HttpAdmissionRequest) -> HttpAdmissionDecision;
}
