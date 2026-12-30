//! Domain types for first-class `session` workspaces (`PR-33`).

use crate::things_admin::ShareRole;
use serde::{Deserialize, Serialize};
use std::fmt;

pub const SESSION_THING_KIND: &str = "pi.sessions.session";
pub const SESSION_WS_SUBPROTOCOL: &str = "pi.sessions.v1";
pub const DEFAULT_HISTORY_PAGE_LIMIT: usize = 50;
pub const MAX_HISTORY_PAGE_LIMIT: usize = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionStatus {
    Active,
    Archived,
    Removed,
}

impl SessionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Archived => "archived",
            Self::Removed => "removed",
        }
    }

    pub fn from_db(raw: &str) -> Self {
        match raw {
            "archived" => Self::Archived,
            "removed" => Self::Removed,
            _ => Self::Active,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionPlacement {
    pub workspace_id: String,
    pub folder_path: String,
    pub machine: String,
    pub is_private: bool,
}

impl Default for SessionPlacement {
    fn default() -> Self {
        Self {
            workspace_id: "global".to_owned(),
            folder_path: ".".to_owned(),
            machine: "this-device".to_owned(),
            is_private: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionDefaults {
    pub scope_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    pub is_private: bool,
    pub updated_at_ms: u64,
    pub updated_by: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionBranch {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_branch_id: Option<String>,
    pub fork_seq: u64,
    pub head_seq: u64,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryEntry {
    pub seq: u64,
    pub entry_id: String,
    pub session_id: String,
    pub branch_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    pub epoch: u64,
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submit_id: Option<String>,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryPage {
    pub session_id: String,
    pub branch_id: String,
    pub entries: Vec<HistoryEntry>,
    pub total_entries: u64,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_before_seq: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuedPrompt {
    pub queue_id: String,
    pub session_id: String,
    pub submit_id: String,
    pub author_id: String,
    pub prompt: String,
    pub resolved_prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_override: Option<String>,
    pub enqueued_at_ms: u64,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeldResource {
    pub hold_id: String,
    pub session_id: String,
    pub kind: String,
    pub label: String,
    pub acquired_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub released_at_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDemand {
    pub session_id: String,
    pub active_turns: u32,
    pub queued_prompts: u32,
    pub active_subscribers: u32,
    pub active_holds: u32,
    pub worker_running: bool,
    pub active_epoch: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemovalReport {
    pub session_id: String,
    pub hooks_executed: Vec<String>,
    pub worker_stopped: bool,
    pub holds_released: usize,
    pub subscribers_fenced: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRecord {
    pub id: String,
    pub kind: String,
    pub thing_id: String,
    pub name: String,
    pub status: SessionStatus,
    pub owner_id: String,
    pub placement: SessionPlacement,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    pub active_branch_id: String,
    pub active_epoch: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_at_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_flight_turn_id: Option<String>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed_at_ms: Option<u64>,
    pub access_version: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationView {
    pub session: SessionRecord,
    pub branches: Vec<SessionBranch>,
    pub recent_history: HistoryPage,
    pub queue: Vec<QueuedPrompt>,
    pub demand: AgentDemand,
    pub holds: Vec<HeldResource>,
    pub effective_role: ShareRole,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionAccessAction {
    View,
    Subscribe,
    Submit,
    Configure,
    Rename,
    Archive,
    Restore,
    MovePrivate,
    Remove,
    Apply,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionAccessDecision {
    pub allowed: bool,
    pub role: ShareRole,
    pub session_id: String,
    pub person_id: String,
    pub action: SessionAccessAction,
    pub reason: String,
    pub access_version: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmitReceipt {
    pub session_id: String,
    pub submit_id: String,
    pub turn_id: String,
    pub epoch: u64,
    pub deduplicated: bool,
    pub queued: bool,
    pub queue_position: usize,
    pub model: String,
    pub resolved_prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_text: Option<String>,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyCoordinationReport {
    pub session_id: String,
    pub old_epoch: u64,
    pub new_epoch: u64,
    pub in_flight_preserved: bool,
    pub generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum SessionWsEvent {
    #[serde(rename_all = "camelCase")]
    FirstPage {
        open_ts_ms: u64,
        first_page_ts_ms: u64,
        session: SessionRecord,
        page: HistoryPage,
        demand: AgentDemand,
    },
    #[serde(rename_all = "camelCase")]
    HistoryAppended { session_id: String, entry: HistoryEntry },
    #[serde(rename_all = "camelCase")]
    QueueUpdated {
        session_id: String,
        queue: Vec<QueuedPrompt>,
    },
    #[serde(rename_all = "camelCase")]
    SessionUpdated { session: SessionRecord },
    #[serde(rename_all = "camelCase")]
    AccessRevoked {
        session_id: String,
        reason: String,
        access_version: u64,
    },
    #[serde(rename_all = "camelCase")]
    SessionRemoved { session_id: String },
    #[serde(rename_all = "camelCase")]
    ApplyCoordinated {
        session_id: String,
        generation: u64,
        new_epoch: u64,
    },
    #[serde(rename_all = "camelCase")]
    StreamPart {
        session_id: String,
        turn_id: String,
        part_seq: u64,
        kind: String,
        text: String,
        done: bool,
    },
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSessionInput {
    pub name: String,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub folder_path: Option<String>,
    #[serde(default)]
    pub machine: Option<String>,
    #[serde(default)]
    pub is_private: Option<bool>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForkSessionInput {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub up_to_seq: Option<u64>,
    #[serde(default)]
    pub folder_path: Option<String>,
    #[serde(default)]
    pub is_private: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmitPromptInput {
    pub prompt: String,
    #[serde(default)]
    pub submit_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub provider_url: Option<String>,
    #[serde(default)]
    pub simulate_delay_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSessionSettingsInput {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub folder_path: Option<String>,
    #[serde(default)]
    pub machine: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveSessionInput {
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub folder_path: Option<String>,
    #[serde(default)]
    pub machine: Option<String>,
    #[serde(default)]
    pub is_private: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionWorkspaceError {
    NotFound(String),
    Forbidden(String),
    InvalidInput(String),
    Conflict(String),
    NoProvider(String),
    ProviderRevoked(String),
    Storage(String),
    Internal(String),
}

impl SessionWorkspaceError {
    pub fn http_status(&self) -> u16 {
        match self {
            Self::NotFound(_) => 404,
            Self::Forbidden(_) => 403,
            Self::InvalidInput(_) => 400,
            Self::Conflict(_) | Self::NoProvider(_) | Self::ProviderRevoked(_) => 409,
            Self::Storage(_) | Self::Internal(_) => 500,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::NotFound(_) => "session_not_found",
            Self::Forbidden(_) => "session_forbidden",
            Self::InvalidInput(_) => "session_invalid_input",
            Self::Conflict(_) => "session_conflict",
            Self::NoProvider(_) => "provider_no_selection",
            Self::ProviderRevoked(_) => "provider_account_revoked",
            Self::Storage(_) => "session_storage_error",
            Self::Internal(_) => "session_internal_error",
        }
    }
}

impl fmt::Display for SessionWorkspaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(m)
            | Self::Forbidden(m)
            | Self::InvalidInput(m)
            | Self::Conflict(m)
            | Self::NoProvider(m)
            | Self::ProviderRevoked(m)
            | Self::Storage(m)
            | Self::Internal(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for SessionWorkspaceError {}
