use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const DEFAULT_TERMINAL_COLS: u16 = 80;
pub const DEFAULT_TERMINAL_ROWS: u16 = 24;
pub const MIN_TERMINAL_COLS: u16 = 10;
pub const MAX_TERMINAL_COLS: u16 = 500;
pub const MIN_TERMINAL_ROWS: u16 = 4;
pub const MAX_TERMINAL_ROWS: u16 = 200;
pub const DEFAULT_TICKET_TTL_MS: u64 = 30_000;
pub const DEFAULT_SCROLLBACK_MAX_BYTES: usize = 512 * 1024;
pub const DEFAULT_SCROLLBACK_MAX_CHUNKS: usize = 4_096;
pub const DEFAULT_OUTPUT_WINDOW_MS: u64 = 1_000;
pub const DEFAULT_OUTPUT_MAX_BYTES_PER_WINDOW: usize = 256 * 1024;
pub const DEFAULT_MAX_WRITE_BYTES: usize = 64 * 1024;

pub const TERMINALS_LIST_PATH: &str = "/_pi-roam/terminals";
pub const TERMINALS_COMPAT_LIST_PATH: &str = "/_p4/terminals";
pub const TERMINALS_TICKET_PATH: &str = "/_pi-roam/terminals/ticket";
pub const TERMINALS_COMPAT_TICKET_PATH: &str = "/_p4/terminals/ticket";
pub const TERMINALS_READ_PATH: &str = "/_pi-roam/terminals/read";
pub const TERMINALS_COMPAT_READ_PATH: &str = "/_p4/terminals/read";
pub const TERMINALS_WRITE_PATH: &str = "/_pi-roam/terminals/write";
pub const TERMINALS_COMPAT_WRITE_PATH: &str = "/_p4/terminals/write";
pub const TERMINALS_RESIZE_PATH: &str = "/_pi-roam/terminals/resize";
pub const TERMINALS_COMPAT_RESIZE_PATH: &str = "/_p4/terminals/resize";
pub const TERMINALS_GRANT_PATH: &str = "/_pi-roam/terminals/grant";
pub const TERMINALS_COMPAT_GRANT_PATH: &str = "/_p4/terminals/grant";
pub const TERMINALS_REVOKE_PATH: &str = "/_pi-roam/terminals/revoke";
pub const TERMINALS_COMPAT_REVOKE_PATH: &str = "/_p4/terminals/revoke";
pub const TERMINALS_CLOSE_PATH: &str = "/_pi-roam/terminals/close";
pub const TERMINALS_COMPAT_CLOSE_PATH: &str = "/_p4/terminals/close";
pub const TERMINALS_WS_PATH: &str = "/_pi-roam/terminals/ws";
pub const TERMINALS_COMPAT_WS_PATH: &str = "/_p4/terminals/ws";
pub const TERMINALS_WS_SUBPROTOCOL: &str = "roam.terminals.v1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TerminalState {
    Running,
    Exited { code: i32 },
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalHandle {
    pub id: String,
    pub machine_id: String,
    pub pid: Option<u32>,
    pub seq: u64,
    pub cols: u16,
    pub rows: u16,
    pub owner_principal: String,
    pub write_grants: BTreeSet<String>,
    pub state: TerminalState,
    pub command: String,
    pub cwd: String,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScrollbackChunk {
    pub seq: u64,
    pub data: String,
    pub ts_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachTicket {
    pub ticket_id: String,
    pub terminal_id: String,
    pub principal: String,
    pub writable: bool,
    pub issued_at_ms: u64,
    pub expires_at_ms: u64,
    pub used: bool,
    pub revoked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewerSizeRequest {
    pub viewer_id: String,
    pub principal: String,
    pub writable: bool,
    pub cols: u16,
    pub rows: u16,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenTerminalRequest {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub machine_id: Option<String>,
    #[serde(default)]
    pub program: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub cols: Option<u16>,
    #[serde(default)]
    pub rows: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadReplayResponse {
    pub terminal_id: String,
    pub chunks: Vec<ScrollbackChunk>,
    pub next_seq: u64,
    pub gap: bool,
    pub truncated_before_seq: u64,
    pub state: TerminalState,
    pub cols: u16,
    pub rows: u16,
    pub pid: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TerminalServerEvent {
    Hello {
        terminal: TerminalHandle,
        viewer_id: String,
        writable: bool,
        gap: bool,
        truncated_before_seq: u64,
        chunks: Vec<ScrollbackChunk>,
    },
    Output {
        terminal_id: String,
        seq: u64,
        data: String,
        ts_ms: u64,
        throttled: bool,
    },
    Resize {
        terminal_id: String,
        cols: u16,
        rows: u16,
    },
    State {
        terminal_id: String,
        state: TerminalState,
    },
    Pong {
        client_ts_ms: u64,
        server_ts_ms: u64,
    },
    Error {
        code: String,
        message: String,
    },
    Revoked {
        terminal_id: String,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalError {
    NotFound(String),
    Forbidden(String),
    InvalidTicket(String),
    InvalidInput(String),
    Closed(String),
    RemoteDisconnected(String),
    Io(String),
}

impl TerminalError {
    pub fn status_code(&self) -> u16 {
        match self {
            Self::NotFound(_) => 404,
            Self::Forbidden(_) | Self::InvalidTicket(_) => 403,
            Self::InvalidInput(_) => 400,
            Self::Closed(_) => 409,
            Self::RemoteDisconnected(_) => 502,
            Self::Io(_) => 500,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::NotFound(_) => "terminal_not_found",
            Self::Forbidden(_) => "terminal_forbidden",
            Self::InvalidTicket(_) => "terminal_invalid_ticket",
            Self::InvalidInput(_) => "terminal_invalid_input",
            Self::Closed(_) => "terminal_closed",
            Self::RemoteDisconnected(_) => "terminal_remote_disconnected",
            Self::Io(_) => "terminal_io_error",
        }
    }
}

impl std::fmt::Display for TerminalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(m)
            | Self::Forbidden(m)
            | Self::InvalidTicket(m)
            | Self::InvalidInput(m)
            | Self::Closed(m)
            | Self::RemoteDisconnected(m)
            | Self::Io(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for TerminalError {}

pub fn clamp_dimensions(cols: u16, rows: u16) -> (u16, u16) {
    (
        cols.clamp(MIN_TERMINAL_COLS, MAX_TERMINAL_COLS),
        rows.clamp(MIN_TERMINAL_ROWS, MAX_TERMINAL_ROWS),
    )
}
