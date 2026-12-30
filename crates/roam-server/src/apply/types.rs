//! Core authority, error, diagnostics, event, and supervisor restart types for the apply engine.

use crate::apply::diff::ApplyDiff;
use crate::boot::ShutdownHandle;
use crate::local::epoch_now_ms;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::{Notify, watch};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ApplyAuthority {
    Owner {
        person_id: String,
    },
    AgentWork {
        workspace: String,
        allow_apply: bool,
        allow_new: bool,
    },
    Member {
        person_id: String,
    },
    OwnerLost {
        person_id: String,
    },
}

impl ApplyAuthority {
    pub fn check_apply(&self) -> Result<(), ApplyError> {
        match self {
            Self::Owner { .. } | Self::AgentWork { allow_apply: true, .. } => Ok(()),
            Self::AgentWork { allow_apply: false, .. } => Err(ApplyError::WorkPolicyDenied(
                "work policy denies agent apply".to_owned(),
            )),
            Self::Member { .. } => Err(ApplyError::OwnerRequired("only an owner may run apply".to_owned())),
            Self::OwnerLost { .. } => Err(ApplyError::OwnerLost(
                "owner authority was lost; apply refused".to_owned(),
            )),
        }
    }

    pub fn check_agent_new(&self) -> Result<(), ApplyError> {
        match self {
            Self::Owner { .. } | Self::AgentWork { allow_new: true, .. } => Ok(()),
            Self::AgentWork { allow_new: false, .. } => Err(ApplyError::WorkPolicyDenied(
                "work policy denies agent plugin new".to_owned(),
            )),
            Self::Member { .. } => Err(ApplyError::OwnerRequired(
                "only an owner or authorized work agent may create plugins".to_owned(),
            )),
            Self::OwnerLost { .. } => Err(ApplyError::OwnerLost(
                "owner authority was lost; plugin new refused".to_owned(),
            )),
        }
    }

    pub fn check_restart(&self) -> Result<(), ApplyError> {
        match self {
            Self::Owner { .. } => Ok(()),
            Self::OwnerLost { .. } => Err(ApplyError::OwnerLost(
                "owner authority was lost; restart refused".to_owned(),
            )),
            Self::Member { .. } | Self::AgentWork { .. } => Err(ApplyError::OwnerRequired(
                "only an owner may trigger a supervisor base restart".to_owned(),
            )),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", content = "message", rename_all = "snake_case")]
pub enum ApplyError {
    OwnerRequired(String),
    OwnerLost(String),
    WorkPolicyDenied(String),
    ProtectedPlugin(String),
    ValidationFailed(String),
    MigrationRace(String),
    QuiesceTimeout(String),
    SupervisorUnavailable(String),
    Internal(String),
}

impl ApplyError {
    pub const fn code_str(&self) -> &'static str {
        match self {
            Self::OwnerRequired(_) => "owner_required",
            Self::OwnerLost(_) => "owner_lost",
            Self::WorkPolicyDenied(_) => "work_policy_denied",
            Self::ProtectedPlugin(_) => "protected_plugin",
            Self::ValidationFailed(_) => "validation_failed",
            Self::MigrationRace(_) => "migration_race",
            Self::QuiesceTimeout(_) => "quiesce_timeout",
            Self::SupervisorUnavailable(_) => "supervisor_unavailable",
            Self::Internal(_) => "internal",
        }
    }
}

impl fmt::Display for ApplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OwnerRequired(m)
            | Self::OwnerLost(m)
            | Self::WorkPolicyDenied(m)
            | Self::ProtectedPlugin(m)
            | Self::ValidationFailed(m)
            | Self::MigrationRace(m)
            | Self::QuiesceTimeout(m)
            | Self::SupervisorUnavailable(m)
            | Self::Internal(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for ApplyError {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginDiagnostic {
    pub plugin_id: String,
    pub severity: String,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerationEvent {
    pub generation_num: u64,
    pub generation_id: String,
    pub server_pid: u32,
    pub kind: String,
    pub affected_plugins: Vec<String>,
    pub restart_needed: Vec<String>,
    pub published_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyDiagnostics {
    pub generation_num: u64,
    pub generation_id: String,
    pub server_pid: u32,
    pub restart_needed: Vec<String>,
    pub last_status: String,
    pub diagnostics: Vec<PluginDiagnostic>,
    pub drained_generations: u64,
    pub active_plugins: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyOutcome {
    pub status: String,
    pub generation_num: u64,
    pub generation_id: String,
    pub server_pid: u32,
    pub diff: ApplyDiff,
    pub affected_plugins: Vec<String>,
    pub restart_needed: Vec<String>,
    pub diagnostics: Vec<PluginDiagnostic>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SupervisorRestartRecord {
    pub requested_at_ms: u64,
    pub previous_pid: u32,
    pub reason: String,
    pub restart_paths: Vec<String>,
    pub drained: bool,
}

pub struct SupervisorControl {
    server_pid: u32,
    shutdown: Option<ShutdownHandle>,
    restart_tx: watch::Sender<Option<SupervisorRestartRecord>>,
    restart_rx: watch::Receiver<Option<SupervisorRestartRecord>>,
}

impl SupervisorControl {
    pub fn new(server_pid: u32, shutdown: Option<ShutdownHandle>) -> Self {
        let (restart_tx, restart_rx) = watch::channel(None);
        Self {
            server_pid,
            shutdown,
            restart_tx,
            restart_rx,
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<Option<SupervisorRestartRecord>> {
        self.restart_rx.clone()
    }

    pub fn last_request(&self) -> Option<SupervisorRestartRecord> {
        self.restart_rx.borrow().clone()
    }

    pub fn trigger_clean_restart(
        &self,
        authority: &ApplyAuthority,
        reason: impl Into<String>,
        restart_paths: Vec<String>,
    ) -> Result<SupervisorRestartRecord, ApplyError> {
        authority.check_restart()?;
        let record = SupervisorRestartRecord {
            requested_at_ms: epoch_now_ms(),
            previous_pid: self.server_pid,
            reason: reason.into(),
            restart_paths,
            drained: true,
        };
        self.restart_tx.send_replace(Some(record.clone()));
        if let Some(handle) = &self.shutdown {
            handle.trigger();
        }
        Ok(record)
    }
}

pub struct InFlightGuard {
    counter: Arc<AtomicU64>,
    notify: Arc<Notify>,
}

impl InFlightGuard {
    pub fn acquire(counter: Arc<AtomicU64>, notify: Arc<Notify>) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self { counter, notify }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.counter.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.notify.notify_waiters();
        }
    }
}
