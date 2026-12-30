use roam_core::access::Audience;
use roam_core::ports::machine::MachineAccess;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

pub const DEFAULT_EXEC_TIMEOUT_MS: u64 = 30_000;
pub const DEFAULT_HTTP_TIMEOUT_MS: u64 = 15_000;
pub const DEFAULT_MAX_READ_BYTES: usize = 4 * 1024 * 1024;
pub const DEFAULT_MAX_HTTP_BYTES: usize = 2 * 1024 * 1024;
pub const DEFAULT_MAX_LIST_ENTRIES: usize = 2_000;
pub const DEFAULT_MAX_SEARCH_MATCHES: usize = 500;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MachineLeaseId(pub String);

impl MachineLeaseId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for MachineLeaseId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WatchId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PtyId(pub u64);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseGrant {
    pub lease_id: MachineLeaseId,
    pub audience: Audience,
    pub ticks: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MachineError {
    AccessDenied {
        required: MachineAccess,
        actual: MachineAccess,
        message: String,
    },
    ProtectedPath {
        path: String,
    },
    InvalidLease {
        lease_id: String,
    },
    NotFound {
        message: String,
    },
    InvalidRequest {
        message: String,
    },
    SandboxUnavailable {
        message: String,
    },
    Timeout {
        message: String,
    },
    Io {
        message: String,
    },
    Protocol {
        message: String,
    },
}

impl fmt::Display for MachineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AccessDenied { message, .. } => write!(f, "access denied: {message}"),
            Self::ProtectedPath { path } => write!(f, "protected path hidden: {path}"),
            Self::InvalidLease { lease_id } => write!(f, "invalid or revoked lease: {lease_id}"),
            Self::NotFound { message } => write!(f, "not found: {message}"),
            Self::InvalidRequest { message } => write!(f, "invalid request: {message}"),
            Self::SandboxUnavailable { message } => write!(f, "sandbox unavailable: {message}"),
            Self::Timeout { message } => write!(f, "timeout: {message}"),
            Self::Io { message } => write!(f, "io error: {message}"),
            Self::Protocol { message } => write!(f, "protocol error: {message}"),
        }
    }
}

impl std::error::Error for MachineError {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatEntry {
    pub path: String,
    pub is_dir: bool,
    pub is_file: bool,
    pub is_symlink: bool,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListFilesEntry {
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineSearchMatch {
    pub path: String,
    pub line_number: usize,
    pub line: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineWatchEvent {
    pub path: String,
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecResult {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub sandbox_mode: String,
    pub cancelled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpProxyResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: String,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum MachineRequest {
    Stat {
        lease_id: MachineLeaseId,
        path: String,
    },
    ListFiles {
        lease_id: MachineLeaseId,
        path: String,
        #[serde(default)]
        max_entries: Option<usize>,
    },
    ReadFile {
        lease_id: MachineLeaseId,
        path: String,
        #[serde(default)]
        max_bytes: Option<usize>,
    },
    WriteFile {
        lease_id: MachineLeaseId,
        path: String,
        content: String,
    },
    Search {
        lease_id: MachineLeaseId,
        path: String,
        query: String,
        #[serde(default)]
        is_regex: bool,
        #[serde(default)]
        max_matches: Option<usize>,
    },
    WatchRegister {
        lease_id: MachineLeaseId,
        path: String,
    },
    WatchPoll {
        lease_id: MachineLeaseId,
        watch_id: WatchId,
    },
    WatchClose {
        lease_id: MachineLeaseId,
        watch_id: WatchId,
    },
    Exec {
        lease_id: MachineLeaseId,
        program: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        #[serde(default)]
        timeout_ms: Option<u64>,
    },
    HttpProxy {
        lease_id: MachineLeaseId,
        method: String,
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
        #[serde(default)]
        body: Option<String>,
        #[serde(default)]
        max_response_bytes: Option<usize>,
        #[serde(default)]
        timeout_ms: Option<u64>,
    },
    PtyOpen {
        lease_id: MachineLeaseId,
        program: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
    PtyWrite {
        lease_id: MachineLeaseId,
        pty_id: PtyId,
        data: String,
    },
    PtyRead {
        lease_id: MachineLeaseId,
        pty_id: PtyId,
    },
    PtyClose {
        lease_id: MachineLeaseId,
        pty_id: PtyId,
    },
    ShellEnvSnapshot {
        lease_id: MachineLeaseId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MachineResponse {
    Stat { entry: StatEntry },
    ListFiles { entries: Vec<ListFilesEntry> },
    ReadFile { content: String, truncated: bool },
    WriteFile { bytes_written: usize },
    Search { matches: Vec<MachineSearchMatch> },
    WatchRegistered { watch_id: WatchId },
    WatchEvents { events: Vec<MachineWatchEvent> },
    WatchClosed { closed: bool },
    Exec { result: ExecResult },
    HttpProxy { response: HttpProxyResponse },
    PtyOpened { pty_id: PtyId, pid: u32 },
    PtyWritten { bytes_written: usize },
    PtyOutput { output: String, alive: bool },
    PtyClosed { closed: bool },
    ShellEnv { vars: BTreeMap<String, String> },
    Error { error: MachineError },
}
