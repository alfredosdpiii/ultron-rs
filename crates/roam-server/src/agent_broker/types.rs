//! Data shapes and errors for place-derived agent networks and durable inter-agent messaging.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

pub const DEFAULT_STOP_DRAIN_MS: u64 = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentMessageKind {
    Message,
    Ask,
    Reply,
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentMessageStatus {
    Pending,
    Held,
    Delivered,
    Answered,
    Blocked,
}

impl AgentMessageStatus {
    pub fn is_open_ask(self) -> bool {
        matches!(self, Self::Pending | Self::Held | Self::Delivered)
    }

    pub fn is_undelivered(self) -> bool {
        matches!(self, Self::Pending | Self::Held)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InboxSettings {
    pub session_id: String,
    pub enabled: bool,
    pub held: bool,
    pub replies_only: bool,
    pub updated_at_ms: u64,
}

impl InboxSettings {
    pub fn default_for(session_id: impl Into<String>, now_ms: u64) -> Self {
        Self {
            session_id: session_id.into(),
            enabled: true,
            held: false,
            replies_only: false,
            updated_at_ms: now_ms,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionNetworkRecord {
    pub session_id: String,
    pub place_id: String,
    pub network_id: String,
    pub display_name: String,
    pub admin: bool,
    pub active: bool,
    pub is_child: bool,
    pub allow_network_tools: bool,
    pub allow_stop: bool,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentMessage {
    pub msg_id: String,
    pub correlation_id: String,
    pub sender_session_id: String,
    pub recipient_session_id: String,
    pub network_id: String,
    pub kind: AgentMessageKind,
    pub status: AgentMessageStatus,
    pub created_at_ms: u64,
    pub delivered_at_ms: Option<u64>,
    pub answered_at_ms: Option<u64>,
    pub payload: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_payload: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterSessionRequest {
    pub session_id: String,
    pub place_id: String,
    #[serde(default)]
    pub network_id: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub admin: bool,
    #[serde(default)]
    pub is_child: bool,
    #[serde(default)]
    pub allow_network_tools: bool,
    #[serde(default)]
    pub allow_stop: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeaveNetworkRequest {
    pub session_id: String,
    pub network_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInboxRequest {
    pub session_id: String,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub held: Option<bool>,
    #[serde(default)]
    pub replies_only: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendMessageRequest {
    pub sender_session_id: String,
    pub recipient_session_id: String,
    pub payload: String,
    #[serde(default)]
    pub correlation_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplyMessageRequest {
    pub sender_session_id: String,
    pub correlation_id: String,
    pub payload: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StopAgentRequest {
    pub sender_session_id: String,
    pub recipient_session_id: String,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerSessionView {
    pub session_id: String,
    pub display_name: String,
    pub place_id: String,
    pub network_id: String,
    pub inbox_enabled: bool,
    pub inbox_held: bool,
    pub replies_only: bool,
    pub can_stop: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListPeersResponse {
    pub caller_session_id: String,
    pub network_id: String,
    pub peers: Vec<PeerSessionView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StopAgentResponse {
    pub message: AgentMessage,
    pub stopped_worker: bool,
    pub withdrawn_messages: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconcileRedeliveryReport {
    pub redelivered: usize,
    pub blocked: usize,
    pub held: usize,
    pub unchanged: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrokerStatusView {
    pub active_sessions: usize,
    pub total_messages: usize,
    pub pending_messages: usize,
    pub held_messages: usize,
    pub delivered_messages: usize,
    pub answered_messages: usize,
    pub blocked_messages: usize,
    pub runner_wakeups: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrokerStoreSnapshot {
    pub version: u32,
    pub next_seq: u64,
    pub sessions: BTreeMap<String, SessionNetworkRecord>,
    pub inboxes: BTreeMap<String, InboxSettings>,
    pub messages: BTreeMap<String, AgentMessage>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentBrokerError {
    InvalidRequest(String),
    SessionNotFound(String),
    UnauthorizedNetwork(String),
    ChildSenderForbidden(String),
    SelfDeliveryForbidden(String),
    CycleDetected(String),
    InboxDisabled(String),
    RepliesOnlyInbox(String),
    AskNotFound(String),
    AlreadyAnswered(String),
    LateResponse(String),
    StopForbidden(String),
    RunnerWakeupFailed(String),
    StorageIo(String),
    Internal(String),
}

impl AgentBrokerError {
    pub fn http_status(&self) -> u16 {
        match self {
            Self::InvalidRequest(_) => 400,
            Self::UnauthorizedNetwork(_)
            | Self::ChildSenderForbidden(_)
            | Self::InboxDisabled(_)
            | Self::RepliesOnlyInbox(_)
            | Self::StopForbidden(_) => 403,
            Self::SessionNotFound(_) | Self::AskNotFound(_) => 404,
            Self::SelfDeliveryForbidden(_)
            | Self::CycleDetected(_)
            | Self::AlreadyAnswered(_)
            | Self::LateResponse(_) => 409,
            Self::RunnerWakeupFailed(_) => 502,
            Self::StorageIo(_) | Self::Internal(_) => 500,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidRequest(_) => "invalid_request",
            Self::SessionNotFound(_) => "session_not_found",
            Self::UnauthorizedNetwork(_) => "unauthorized_network",
            Self::ChildSenderForbidden(_) => "child_sender_forbidden",
            Self::SelfDeliveryForbidden(_) => "self_delivery_forbidden",
            Self::CycleDetected(_) => "cycle_detected",
            Self::InboxDisabled(_) => "inbox_disabled",
            Self::RepliesOnlyInbox(_) => "replies_only_inbox",
            Self::AskNotFound(_) => "ask_not_found",
            Self::AlreadyAnswered(_) => "already_answered",
            Self::LateResponse(_) => "late_response",
            Self::StopForbidden(_) => "stop_forbidden",
            Self::RunnerWakeupFailed(_) => "runner_wakeup_failed",
            Self::StorageIo(_) => "storage_io",
            Self::Internal(_) => "internal",
        }
    }
}

impl fmt::Display for AgentBrokerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(m)
            | Self::SessionNotFound(m)
            | Self::UnauthorizedNetwork(m)
            | Self::ChildSenderForbidden(m)
            | Self::SelfDeliveryForbidden(m)
            | Self::CycleDetected(m)
            | Self::InboxDisabled(m)
            | Self::RepliesOnlyInbox(m)
            | Self::AskNotFound(m)
            | Self::AlreadyAnswered(m)
            | Self::LateResponse(m)
            | Self::StopForbidden(m)
            | Self::RunnerWakeupFailed(m)
            | Self::StorageIo(m)
            | Self::Internal(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for AgentBrokerError {}
