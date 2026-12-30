//! Peer-authenticated newline-delimited JSON local control protocol (`<data>/server.sock`),
//! persisted `ListenConfig` (`<state>/listen.json`), monotonic epoch, and value-free `StartFailure` (`<state>/start.json`).

use crate::lease::{LeaseError, PeerAuthPolicy, resolve_connect_path};
use rustix::fs::{Mode, chmod, rename, unlink};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

pub const LOCAL_PROTOCOL_VERSION: u32 = 1;
pub const MAX_FRAME_BYTES: usize = 65_536;
pub const ASK_TIMEOUT: Duration = Duration::from_secs(5);
pub const LISTEN_CONFIG_FILE: &str = "listen.json";
pub const START_FAILURE_FILE: &str = "start.json";
pub const EPOCH_STATE_FILE: &str = "epoch.txt";
pub const DEFAULT_HOST: &str = "127.0.0.1";

static WRITE_SEQ: AtomicU64 = AtomicU64::new(1);

fn default_host() -> String {
    DEFAULT_HOST.to_owned()
}

/// Request sent from a local CLI process to a running or starting instance over `<data>/server.sock`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LocalRequest {
    Status,
    Command {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        args: Option<serde_json::Value>,
    },
}

/// Metadata for an in-flight plugin apply reported in `LocalAnswer::Running`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyingStatus {
    pub on: String,
    pub since: u64,
}

/// Value-free summary of a failed start attempt prior to the current running server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedStartEntry {
    pub at: u64,
    #[serde(default)]
    pub exit: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

/// Response returned by `<data>/server.sock`.
///
/// Evolutionary fields carry `#[serde(default)]` so newer CLIs remain backward-compatible with
/// minimal payloads from earlier server builds.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LocalAnswer {
    Starting {
        pid: u32,
        #[serde(default)]
        epoch: u64,
        #[serde(default, alias = "startedAt")]
        started_at_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<String>,
    },
    Running {
        pid: u32,
        #[serde(default)]
        epoch: u64,
        port: u16,
        #[serde(default = "default_host")]
        host: String,
        #[serde(default, alias = "publicHosts")]
        public_hosts: Vec<String>,
        #[serde(default)]
        data_dir: PathBuf,
        version: String,
        #[serde(default)]
        build: Option<String>,
        #[serde(default, alias = "startedAt")]
        started_at_ms: u64,
        #[serde(default)]
        supervisor_pid: Option<u32>,
        #[serde(default)]
        applying: Option<ApplyingStatus>,
        #[serde(default, alias = "failedStarts")]
        failed_starts: Vec<FailedStartEntry>,
        #[serde(default)]
        failing: Vec<String>,
    },
    Stopping {
        pid: u32,
        #[serde(default)]
        epoch: u64,
    },
    Stopped,
    Answer {
        value: serde_json::Value,
    },
    Error {
        code: String,
        message: String,
    },
}

/// Client-side outcome of querying a local Unix socket.
#[derive(Clone, Debug, PartialEq)]
pub enum LocalReply {
    None,
    Silent,
    Unproven,
    Answered(Box<LocalAnswer>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalError {
    FrameTooLarge { limit: usize },
    InvalidFrame(String),
    Lease(LeaseError),
    Io { path: PathBuf, message: String },
}

impl fmt::Display for LocalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FrameTooLarge { limit } => write!(f, "local socket frame exceeds {limit} bytes"),
            Self::InvalidFrame(msg) => write!(f, "invalid local socket frame: {msg}"),
            Self::Lease(err) => write!(f, "{err}"),
            Self::Io { path, message } => write!(f, "local control i/o error at {}: {message}", path.display()),
        }
    }
}

impl std::error::Error for LocalError {}

impl From<LeaseError> for LocalError {
    fn from(value: LeaseError) -> Self {
        Self::Lease(value)
    }
}

/// Persisted listen flags in `<state>/listen.json`, retained across restarts until `stop` or explicit override.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListenConfig {
    pub port: u16,
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default)]
    pub public_hosts: Vec<String>,
    #[serde(default)]
    pub epoch: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartFailureCode {
    Config,
    Policy,
    Sources,
    Plugins,
    Port,
    Other,
}

/// Value-free diagnostic problem recorded in `<state>/start.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartProblem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartFailure {
    pub code: StartFailureCode,
    pub problems: Vec<StartProblem>,
}

/// Persisted last failed start (`<state>/start.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptFailure {
    pub v: u32,
    pub at_ms: u64,
    pub failure: StartFailure,
}

/// Current wall clock timestamp in milliseconds since UNIX epoch.
pub fn epoch_now_ms() -> u64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    u64::try_from(millis).unwrap_or(u64::MAX)
}

/// Encodes a single newline-delimited JSON frame and validates its byte bound.
pub fn encode_frame<T: Serialize>(value: &T) -> Result<Vec<u8>, LocalError> {
    let mut bytes = serde_json::to_vec(value).map_err(|err| LocalError::InvalidFrame(err.to_string()))?;
    if bytes.contains(&b'\n') {
        return Err(LocalError::InvalidFrame(
            "encoded JSON contains embedded newline".to_owned(),
        ));
    }
    bytes.push(b'\n');
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(LocalError::FrameTooLarge { limit: MAX_FRAME_BYTES });
    }
    Ok(bytes)
}

/// Decodes a single newline-stripped `LocalRequest` frame.
pub fn decode_request(line: &[u8]) -> Result<LocalRequest, LocalError> {
    let trimmed = validate_frame_slice(line)?;
    serde_json::from_slice(trimmed).map_err(|err| LocalError::InvalidFrame(err.to_string()))
}

/// Decodes a single newline-stripped `LocalAnswer` frame.
pub fn decode_answer(line: &[u8]) -> Result<LocalAnswer, LocalError> {
    let trimmed = validate_frame_slice(line)?;
    serde_json::from_slice(trimmed).map_err(|err| LocalError::InvalidFrame(err.to_string()))
}

fn validate_frame_slice(line: &[u8]) -> Result<&[u8], LocalError> {
    if line.len() > MAX_FRAME_BYTES {
        return Err(LocalError::FrameTooLarge { limit: MAX_FRAME_BYTES });
    }
    let trimmed = match line.last() {
        Some(b'\n') => &line[..line.len() - 1],
        _ => line,
    };
    let trimmed = match trimmed.last() {
        Some(b'\r') => &trimmed[..trimmed.len() - 1],
        _ => trimmed,
    };
    if trimmed.is_empty() {
        return Err(LocalError::InvalidFrame("empty frame".to_owned()));
    }
    if std::str::from_utf8(trimmed).is_err() {
        return Err(LocalError::InvalidFrame("frame is not valid UTF-8".to_owned()));
    }
    Ok(trimmed)
}

/// Reads one newline-terminated line with a strict `max_bytes` ceiling to prevent unbounded buffering.
///
/// Returns `Ok(None)` on clean EOF before any byte was read.
pub async fn read_bounded_line<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, LocalError> {
    let mut buf = Vec::with_capacity(256.min(max_bytes));
    let mut byte = [0u8; 1];
    loop {
        let n = reader.read(&mut byte).await.map_err(|err| LocalError::Io {
            path: PathBuf::from("<unix-stream>"),
            message: format!("read failed ({err})"),
        })?;
        if n == 0 {
            return Ok((!buf.is_empty()).then_some(buf));
        }
        if byte[0] == b'\n' {
            return Ok(Some(buf));
        }
        if buf.len() >= max_bytes {
            return Err(LocalError::FrameTooLarge { limit: max_bytes });
        }
        buf.push(byte[0]);
    }
}

/// Queries a local control socket within one overall `timeout`, authenticating the server's peer UID.
pub async fn ask_socket(
    socket_path: &Path,
    runtime_dir: Option<&Path>,
    max_sun_path_bytes: usize,
    request: &LocalRequest,
    timeout: Duration,
) -> Result<LocalReply, LocalError> {
    let auth = PeerAuthPolicy::current_user();
    ask_socket_with_auth(socket_path, runtime_dir, max_sun_path_bytes, request, timeout, &auth).await
}

/// Same as `ask_socket`, with an explicit `PeerAuthPolicy` (for testing foreign-UID rejection).
pub async fn ask_socket_with_auth(
    socket_path: &Path,
    runtime_dir: Option<&Path>,
    max_sun_path_bytes: usize,
    request: &LocalRequest,
    timeout: Duration,
    auth: &PeerAuthPolicy,
) -> Result<LocalReply, LocalError> {
    let connect_path = resolve_connect_path(socket_path, runtime_dir, max_sun_path_bytes)?;
    let frame = encode_frame(request)?;
    let deadline = Instant::now() + timeout.max(Duration::from_millis(1));

    let Ok(connect_res) = tokio::time::timeout(
        deadline.saturating_duration_since(Instant::now()),
        UnixStream::connect(&connect_path),
    )
    .await
    else {
        return Ok(LocalReply::Silent);
    };

    let mut stream = match connect_res {
        Ok(s) => s,
        Err(err) if is_nobody_error(&err) => return Ok(LocalReply::None),
        Err(err) => {
            return Err(LocalError::Io {
                path: connect_path,
                message: format!("connect failed ({err})"),
            });
        }
    };

    if auth.verify_stream(&stream).is_err() {
        return Ok(LocalReply::Unproven);
    }

    exchange_frame(&mut stream, &connect_path, &frame, deadline).await
}

async fn exchange_frame(
    stream: &mut UnixStream,
    connect_path: &Path,
    frame: &[u8],
    deadline: Instant,
) -> Result<LocalReply, LocalError> {
    let write_future = async {
        stream.write_all(frame).await?;
        stream.flush().await
    };
    let Ok(write_res) = tokio::time::timeout(deadline.saturating_duration_since(Instant::now()), write_future).await
    else {
        return Ok(LocalReply::Silent);
    };
    if let Err(err) = write_res {
        return if is_gone_error(&err) {
            Ok(LocalReply::None)
        } else {
            Err(LocalError::Io {
                path: connect_path.to_path_buf(),
                message: format!("write request failed ({err})"),
            })
        };
    }

    let Ok(read_res) = tokio::time::timeout(
        deadline.saturating_duration_since(Instant::now()),
        read_bounded_line(stream, MAX_FRAME_BYTES),
    )
    .await
    else {
        return Ok(LocalReply::Silent);
    };

    match read_res {
        Ok(None) => Ok(LocalReply::None),
        Ok(Some(line)) => Ok(LocalReply::Answered(Box::new(decode_answer(&line)?))),
        Err(LocalError::Io { message, .. })
            if message.contains("Connection reset") || message.contains("Broken pipe") =>
        {
            Ok(LocalReply::None)
        }
        Err(err) => Err(err),
    }
}

/// Probes the OS-verified peer PID holding `socket_path` (same UID only), useful when a holder is silent.
pub async fn probe_socket_peer_pid(
    socket_path: &Path,
    runtime_dir: Option<&Path>,
    max_sun_path_bytes: usize,
    timeout: Duration,
) -> Result<Option<u32>, LocalError> {
    let connect_path = resolve_connect_path(socket_path, runtime_dir, max_sun_path_bytes)?;
    let Ok(Ok(stream)) = tokio::time::timeout(
        timeout.max(Duration::from_millis(1)),
        UnixStream::connect(&connect_path),
    )
    .await
    else {
        return Ok(None);
    };
    let auth = PeerAuthPolicy::current_user();
    let Ok(peer) = auth.verify_stream(&stream) else {
        return Ok(None);
    };
    Ok(peer.pid.and_then(|p| u32::try_from(p).ok()))
}

fn is_nobody_error(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        ErrorKind::NotFound | ErrorKind::ConnectionRefused | ErrorKind::NotConnected
    ) || err.raw_os_error() == Some(rustix::io::Errno::NOTSOCK.raw_os_error())
        || is_gone_error(err)
}

fn is_gone_error(err: &std::io::Error) -> bool {
    matches!(err.kind(), ErrorKind::ConnectionReset | ErrorKind::BrokenPipe)
}

/// Atomically writes a private `0o600` file using a sibling temporary file and `rustix::fs::rename`.
fn write_private_atomic(dir: &Path, file_name: &str, contents: &[u8]) -> Result<(), LocalError> {
    let dest = dir.join(file_name);
    let seq = WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let tmp = dir.join(format!(".{file_name}.{pid}.{seq}.tmp"));

    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|err| LocalError::Io {
            path: tmp.clone(),
            message: format!("create temp file failed ({err})"),
        })?;
    let _ = chmod(&tmp, Mode::from_raw_mode(0o600));

    if let Err(err) = file.write_all(contents).and_then(|()| file.flush()) {
        drop(file);
        let _ = unlink(&tmp);
        return Err(LocalError::Io {
            path: tmp,
            message: format!("write temp file failed ({err})"),
        });
    }
    drop(file);

    if let Err(err) = rename(&tmp, &dest) {
        let _ = unlink(&tmp);
        return Err(LocalError::Io {
            path: dest,
            message: format!("atomic rename failed ({err})"),
        });
    }
    Ok(())
}

fn load_json_state<T: DeserializeOwned>(state_dir: &Path, file_name: &str) -> Result<Option<T>, LocalError> {
    let path = state_dir.join(file_name);
    let raw = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(LocalError::Io {
                path,
                message: format!("read state file failed ({err})"),
            });
        }
    };
    let parsed = serde_json::from_slice(&raw).map_err(|err| LocalError::InvalidFrame(err.to_string()))?;
    Ok(Some(parsed))
}

fn remove_state_file(state_dir: &Path, file_name: &str) -> Result<(), LocalError> {
    let path = state_dir.join(file_name);
    match unlink(&path) {
        Ok(()) | Err(rustix::io::Errno::NOENT) => Ok(()),
        Err(err) => Err(LocalError::Io {
            path,
            message: format!("remove state file failed ({err})"),
        }),
    }
}

/// Saves `ListenConfig` atomically to `<state_dir>/listen.json` (`0o600`).
pub fn save_listen_config(state_dir: &Path, cfg: &ListenConfig) -> Result<(), LocalError> {
    let mut bytes = serde_json::to_vec_pretty(cfg).map_err(|err| LocalError::InvalidFrame(err.to_string()))?;
    bytes.push(b'\n');
    write_private_atomic(state_dir, LISTEN_CONFIG_FILE, &bytes)
}

/// Loads persisted `ListenConfig` from `<state_dir>/listen.json` if present.
pub fn load_listen_config(state_dir: &Path) -> Result<Option<ListenConfig>, LocalError> {
    load_json_state(state_dir, LISTEN_CONFIG_FILE)
}

/// Clears persisted listen flag overrides (`<state_dir>/listen.json`) on `stop` while leaving monotonic epoch intact.
pub fn clear_listen_override(state_dir: &Path) -> Result<(), LocalError> {
    remove_state_file(state_dir, LISTEN_CONFIG_FILE)
}

/// Reads and monotonically increments the persisted epoch counter in `<state_dir>/epoch.txt`.
///
/// Only the winner of `InstanceLease` calls this, so epoch increments are serialized by the lease.
pub fn next_epoch(state_dir: &Path, requested_min: Option<u64>) -> Result<u64, LocalError> {
    let epoch_path = state_dir.join(EPOCH_STATE_FILE);
    let stored = match std::fs::read_to_string(&epoch_path) {
        Ok(text) => text.trim().parse::<u64>().unwrap_or(0),
        Err(err) if err.kind() == ErrorKind::NotFound => 0,
        Err(err) => {
            return Err(LocalError::Io {
                path: epoch_path,
                message: format!("read epoch failed ({err})"),
            });
        }
    };
    let listen_epoch = load_listen_config(state_dir).ok().flatten().map_or(0, |c| c.epoch);
    let base = stored.max(listen_epoch);
    let next = base.saturating_add(1).max(requested_min.unwrap_or(1)).max(1);
    let body = format!("{next}\n");
    write_private_atomic(state_dir, EPOCH_STATE_FILE, body.as_bytes())?;
    Ok(next)
}

/// Saves a value-free `StartFailure` atomically to `<state_dir>/start.json` (`0o600`).
pub fn save_start_failure(state_dir: &Path, failure: StartFailure) -> Result<KeptFailure, LocalError> {
    let kept = KeptFailure {
        v: LOCAL_PROTOCOL_VERSION,
        at_ms: epoch_now_ms(),
        failure,
    };
    let mut bytes = serde_json::to_vec_pretty(&kept).map_err(|err| LocalError::InvalidFrame(err.to_string()))?;
    bytes.push(b'\n');
    write_private_atomic(state_dir, START_FAILURE_FILE, &bytes)?;
    Ok(kept)
}

/// Loads the last persisted `StartFailure` from `<state_dir>/start.json` if present.
pub fn load_start_failure(state_dir: &Path) -> Result<Option<KeptFailure>, LocalError> {
    load_json_state(state_dir, START_FAILURE_FILE)
}

/// Removes `<state_dir>/start.json` once a server reaches `Running`.
pub fn clear_start_failure(state_dir: &Path) -> Result<(), LocalError> {
    remove_state_file(state_dir, START_FAILURE_FILE)
}
