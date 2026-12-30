//! Core data shapes and typed errors for scoped child-agent delegation.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

pub const DEFAULT_MAX_DEPTH: u32 = 3;
pub const DEFAULT_MAX_CONCURRENT_PER_PARENT: usize = 8;
pub const DEFAULT_CHILD_TIMEOUT_MS: u64 = 120_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildState {
    Running,
    Completed,
    Failed,
    TimedOut,
    Cancelled,
}

impl ChildState {
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Running)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChildLineage {
    pub root_session_id: String,
    pub parent_session_id: String,
    pub ancestors: Vec<String>,
    pub depth: u32,
    pub max_depth: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from_entry_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChildResultRef {
    pub result_id: String,
    pub child_id: String,
    pub child_session_id: String,
    pub status: ChildState,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub finished_at_ms: u64,
    pub elapsed_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChildHandle {
    pub child_id: String,
    pub child_session_id: String,
    pub parent_session_id: String,
    pub name: String,
    pub task: String,
    pub depth: u32,
    pub max_depth: u32,
    pub scope_grants: BTreeSet<String>,
    pub parent_grants: BTreeSet<String>,
    pub lease_epoch: u64,
    pub state: ChildState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_ref: Option<ChildResultRef>,
    pub lineage: ChildLineage,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_note: Option<String>,
    pub cost_notice: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tool_call: Option<String>,
    pub collect_count: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChildLimits {
    pub max_depth: u32,
    pub max_concurrent_per_parent: usize,
    pub default_timeout_ms: u64,
}

impl Default for ChildLimits {
    fn default() -> Self {
        Self {
            max_depth: DEFAULT_MAX_DEPTH,
            max_concurrent_per_parent: DEFAULT_MAX_CONCURRENT_PER_PARENT,
            default_timeout_ms: DEFAULT_CHILD_TIMEOUT_MS,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartChildRequest {
    pub parent_session_id: String,
    pub name: String,
    pub task: String,
    #[serde(default)]
    pub parent_grants: BTreeSet<String>,
    #[serde(default)]
    pub scope_grants: BTreeSet<String>,
    #[serde(default)]
    pub lease_epoch: Option<u64>,
    #[serde(default)]
    pub max_depth: Option<u32>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub forked_from_entry_id: Option<String>,
    #[serde(default)]
    pub root_session_id: Option<String>,
    #[serde(default)]
    pub ancestors: Vec<String>,
    #[serde(default)]
    pub parent_depth: u32,
    #[serde(default)]
    pub child_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChildProgressView {
    pub child_id: String,
    pub child_session_id: String,
    pub parent_session_id: String,
    pub name: String,
    pub state: ChildState,
    pub depth: u32,
    pub max_depth: u32,
    pub lease_epoch: u64,
    pub elapsed_ms: u64,
    pub scope_grants: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tool_call: Option<String>,
    pub cost_notice: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_ref: Option<ChildResultRef>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectChildResponse {
    pub child_id: String,
    pub state: ChildState,
    pub result_ref: ChildResultRef,
    pub collect_count: u64,
    pub idempotent_replay: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelChildResponse {
    pub child_id: String,
    pub state: ChildState,
    pub cancelled_ids: Vec<String>,
    pub already_terminal: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelParentResponse {
    pub parent_session_id: String,
    pub cancelled_ids: Vec<String>,
    pub remaining_running: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconcileReport {
    pub parent_session_id: String,
    pub lease_epoch: u64,
    pub reconciled_ids: Vec<String>,
    pub remaining_running: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChildrenStatusView {
    pub total_children: usize,
    pub active_running: usize,
    pub active_tasks: usize,
    pub orphan_running: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChildrenStoreSnapshot {
    pub version: u32,
    pub handles: BTreeMap<String, ChildHandle>,
    pub parent_epochs: BTreeMap<String, u64>,
    pub cancelled_parents: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChildDelegationError {
    InvalidRequest(String),
    DepthLimitExceeded {
        depth: u32,
        max_depth: u32,
    },
    ConcurrencyLimitExceeded {
        parent_session_id: String,
        active: usize,
        limit: usize,
    },
    AuthorityEscalation {
        requested: Vec<String>,
        disallowed: Vec<String>,
    },
    ParentCancelled {
        parent_session_id: String,
    },
    StaleLeaseEpoch {
        parent_session_id: String,
        provided: u64,
        current: u64,
    },
    ChildNotFound(String),
    ChildStillRunning(String),
    StorageIo(String),
    LockPoisoned,
}

impl ChildDelegationError {
    pub fn http_status(&self) -> u16 {
        match self {
            Self::InvalidRequest(_) => 400,
            Self::AuthorityEscalation { .. } => 403,
            Self::ChildNotFound(_) => 404,
            Self::DepthLimitExceeded { .. }
            | Self::ConcurrencyLimitExceeded { .. }
            | Self::ParentCancelled { .. }
            | Self::StaleLeaseEpoch { .. }
            | Self::ChildStillRunning(_) => 409,
            Self::StorageIo(_) | Self::LockPoisoned => 500,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidRequest(_) => "invalid_request",
            Self::DepthLimitExceeded { .. } => "depth_limit_exceeded",
            Self::ConcurrencyLimitExceeded { .. } => "concurrency_limit_exceeded",
            Self::AuthorityEscalation { .. } => "authority_escalation",
            Self::ParentCancelled { .. } => "parent_cancelled",
            Self::StaleLeaseEpoch { .. } => "stale_lease_epoch",
            Self::ChildNotFound(_) => "child_not_found",
            Self::ChildStillRunning(_) => "child_still_running",
            Self::StorageIo(_) => "storage_io",
            Self::LockPoisoned => "lock_poisoned",
        }
    }
}

impl fmt::Display for ChildDelegationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(msg) => write!(f, "invalid child delegation request: {msg}"),
            Self::DepthLimitExceeded { depth, max_depth } => {
                write!(f, "child delegation depth {depth} exceeds max depth {max_depth}")
            }
            Self::ConcurrencyLimitExceeded {
                parent_session_id,
                active,
                limit,
            } => write!(
                f,
                "parent session {parent_session_id} already has {active} running children (limit {limit})"
            ),
            Self::AuthorityEscalation { disallowed, .. } => {
                write!(
                    f,
                    "child requested grants outside parent authority: {}",
                    disallowed.join(", ")
                )
            }
            Self::ParentCancelled { parent_session_id } => {
                write!(f, "parent session {parent_session_id} has been cancelled")
            }
            Self::StaleLeaseEpoch {
                parent_session_id,
                provided,
                current,
            } => write!(
                f,
                "stale lease epoch {provided} for parent {parent_session_id} (current {current})"
            ),
            Self::ChildNotFound(id) => write!(f, "child delegation {id} not found"),
            Self::ChildStillRunning(id) => write!(f, "child delegation {id} is still running"),
            Self::StorageIo(msg) => write!(f, "child delegation storage error: {msg}"),
            Self::LockPoisoned => write!(f, "child delegation state lock poisoned"),
        }
    }
}

impl std::error::Error for ChildDelegationError {}

impl StartChildRequest {
    pub fn validate(&self) -> Result<(), ChildDelegationError> {
        if self.parent_session_id.trim().is_empty() {
            return Err(ChildDelegationError::InvalidRequest(
                "parent_session_id must not be empty".to_owned(),
            ));
        }
        if self.name.trim().is_empty() {
            return Err(ChildDelegationError::InvalidRequest(
                "name must not be empty".to_owned(),
            ));
        }
        if self.task.trim().is_empty() {
            return Err(ChildDelegationError::InvalidRequest(
                "task must not be empty".to_owned(),
            ));
        }
        let disallowed: Vec<String> = self.scope_grants.difference(&self.parent_grants).cloned().collect();
        if !disallowed.is_empty() {
            return Err(ChildDelegationError::AuthorityEscalation {
                requested: self.scope_grants.iter().cloned().collect(),
                disallowed,
            });
        }
        Ok(())
    }
}

impl ChildLineage {
    pub fn from_request(req: &StartChildRequest, depth: u32, max_depth: u32) -> Self {
        let parent_id = req.parent_session_id.trim().to_owned();
        let mut ancestors = req.ancestors.clone();
        if ancestors.last().map(String::as_str) != Some(parent_id.as_str()) {
            ancestors.push(parent_id.clone());
        }
        let root_session_id = req
            .root_session_id
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| ancestors.first().cloned())
            .unwrap_or_else(|| parent_id.clone());
        Self {
            root_session_id,
            parent_session_id: parent_id,
            ancestors,
            depth,
            max_depth,
            forked_from_entry_id: req.forked_from_entry_id.clone(),
        }
    }
}

impl ChildHandle {
    pub fn new(
        req: StartChildRequest,
        child_id: String,
        lease_epoch: u64,
        lineage: ChildLineage,
        now_ms: u64,
        timeout_ms: u64,
    ) -> Self {
        let cost_notice = format_cost_notice(&req.scope_grants, &req.parent_grants, timeout_ms);
        let child_session_id = format!("sess-{child_id}");
        Self {
            child_id,
            child_session_id,
            parent_session_id: lineage.parent_session_id.clone(),
            name: req.name.trim().to_owned(),
            task: req.task.trim().to_owned(),
            depth: lineage.depth,
            max_depth: lineage.max_depth,
            scope_grants: req.scope_grants,
            parent_grants: req.parent_grants,
            lease_epoch,
            state: ChildState::Running,
            result_ref: None,
            lineage,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            deadline_ms: (timeout_ms > 0).then(|| now_ms.saturating_add(timeout_ms)),
            progress_note: Some("started".to_owned()),
            cost_notice,
            active_tool_call: None,
            collect_count: 0,
        }
    }
}

fn format_cost_notice(scope_grants: &BTreeSet<String>, parent_grants: &BTreeSet<String>, timeout_ms: u64) -> String {
    let grant_list = if scope_grants.is_empty() {
        "none (read-only isolated context)".to_owned()
    } else {
        scope_grants.iter().cloned().collect::<Vec<_>>().join(", ")
    };
    format!(
        "Scoped child runs under parent lease ({}/{} grants: {grant_list}); timeout {}s; cancelling parent stops child.",
        scope_grants.len(),
        parent_grants.len(),
        timeout_ms / 1000
    )
}
