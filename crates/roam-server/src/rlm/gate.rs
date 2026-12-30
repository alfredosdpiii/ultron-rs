//! Live `SessionAccess` + `MachineAccess` capability gate for scoped Python RLM kernels.

use crate::things_admin::ShareRole;
use crate::turn::SessionAccessContext;
use kernel_apis::scoped_host::{CapabilityGate, ScopeIdentity, ScopedCapability};
use roam_core::ports::machine::MachineAccess;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

/// Per-session capability policy enforced on every Python host callback.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RlmCapabilityPolicy {
    pub machine_access: MachineAccess,
    pub allow_model: bool,
    pub allow_child: bool,
    pub allow_tool: bool,
    pub allow_output_handle: bool,
}

impl Default for RlmCapabilityPolicy {
    fn default() -> Self {
        Self {
            machine_access: MachineAccess::Use,
            allow_model: true,
            allow_child: true,
            allow_tool: true,
            allow_output_handle: true,
        }
    }
}

impl RlmCapabilityPolicy {
    pub fn read_only() -> Self {
        Self {
            machine_access: MachineAccess::Read,
            allow_model: true,
            allow_child: false,
            allow_tool: true,
            allow_output_handle: true,
        }
    }

    pub fn restricted() -> Self {
        Self {
            machine_access: MachineAccess::None,
            allow_model: false,
            allow_child: false,
            allow_tool: false,
            allow_output_handle: true,
        }
    }

    pub fn is_flag_enabled(&self, capability: ScopedCapability) -> bool {
        match capability {
            ScopedCapability::FileRead | ScopedCapability::FileWrite | ScopedCapability::Command => true,
            ScopedCapability::Model => self.allow_model,
            ScopedCapability::Child => self.allow_child,
            ScopedCapability::Tool => self.allow_tool,
            ScopedCapability::OutputHandle => self.allow_output_handle,
            ScopedCapability::Other => false,
        }
    }
}

/// Live authorization and epoch state for one session.
#[derive(Clone, Debug)]
pub struct SessionPolicyState {
    pub active_epoch: u64,
    pub revoked: bool,
    pub access: SessionAccessContext,
    pub policy: RlmCapabilityPolicy,
}

impl Default for SessionPolicyState {
    fn default() -> Self {
        Self {
            active_epoch: 1,
            revoked: false,
            access: SessionAccessContext::default(),
            policy: RlmCapabilityPolicy::default(),
        }
    }
}

impl SessionPolicyState {
    pub fn check_capability(
        &self,
        capability: ScopedCapability,
        kind: &str,
        payload: &Map<String, Value>,
    ) -> Result<(), String> {
        let (min_role, min_machine) = required_levels(capability);
        if role_rank(self.access.role) < role_rank(min_role) {
            return Err(format!(
                "{} requires role {min_role:?}, caller has {:?}",
                capability.as_str(),
                self.access.role
            ));
        }
        if machine_rank(self.policy.machine_access) < machine_rank(min_machine) {
            return Err(format!(
                "{} requires machine access {min_machine:?}, caller has {:?}",
                capability.as_str(),
                self.policy.machine_access
            ));
        }
        if !self.policy.is_flag_enabled(capability) {
            return Err(format!(
                "callback `{kind}` ({}) is disabled for this session",
                capability.as_str()
            ));
        }
        if capability == ScopedCapability::Tool
            && let Some(tool_name) = payload
                .get("name")
                .or_else(|| payload.get("tool"))
                .and_then(Value::as_str)
            && self.access.revoked_tools.contains(tool_name)
        {
            return Err(format!("tool `{tool_name}` is revoked for this session"));
        }
        Ok(())
    }
}

fn required_levels(capability: ScopedCapability) -> (ShareRole, MachineAccess) {
    match capability {
        ScopedCapability::FileRead => (ShareRole::Viewer, MachineAccess::Read),
        ScopedCapability::FileWrite | ScopedCapability::Command => (ShareRole::Editor, MachineAccess::Use),
        ScopedCapability::Model => (ShareRole::Viewer, MachineAccess::None),
        ScopedCapability::Child => (ShareRole::Editor, MachineAccess::None),
        ScopedCapability::Tool | ScopedCapability::OutputHandle | ScopedCapability::Other => {
            (ShareRole::None, MachineAccess::None)
        }
    }
}

fn role_rank(role: ShareRole) -> u8 {
    match role {
        ShareRole::None => 0,
        ShareRole::Viewer => 1,
        ShareRole::Editor => 2,
        ShareRole::Admin => 3,
    }
}

fn machine_rank(access: MachineAccess) -> u8 {
    match access {
        MachineAccess::None => 0,
        MachineAccess::Read => 1,
        MachineAccess::Use => 2,
    }
}

/// Thread-safe live capability gate backed by per-session `SessionAccessContext` + `MachineAccess`.
#[derive(Clone, Default)]
pub struct RoamCapabilityGate {
    sessions: Arc<RwLock<HashMap<String, SessionPolicyState>>>,
}

impl RoamCapabilityGate {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_session_policy(&self, session_id: &str, state: SessionPolicyState) {
        let mut guard = self.sessions.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(session_id.to_owned(), state);
    }

    pub fn get_session_policy(&self, session_id: &str) -> Option<SessionPolicyState> {
        let guard = self.sessions.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.get(session_id).cloned()
    }

    pub fn ensure_session_policy(
        &self,
        session_id: &str,
        epoch: u64,
        access: &SessionAccessContext,
        policy: Option<RlmCapabilityPolicy>,
    ) -> SessionPolicyState {
        let mut guard = self.sessions.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = guard
            .entry(session_id.to_owned())
            .or_insert_with(|| SessionPolicyState {
                active_epoch: epoch.max(1),
                revoked: access.work_revoked,
                access: access.clone(),
                policy: policy.clone().unwrap_or_default(),
            });
        entry.access = access.clone();
        if let Some(pol) = policy {
            entry.policy = pol;
        }
        entry.clone()
    }

    pub fn bump_epoch(&self, session_id: &str) -> u64 {
        let mut guard = self.sessions.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = guard.entry(session_id.to_owned()).or_default();
        entry.active_epoch = entry.active_epoch.saturating_add(1);
        entry.access.epoch = entry.active_epoch;
        entry.active_epoch
    }

    pub fn revoke_session(&self, session_id: &str) {
        let mut guard = self.sessions.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = guard.entry(session_id.to_owned()).or_default();
        entry.revoked = true;
        entry.access.work_revoked = true;
    }

    pub fn restore_session(&self, session_id: &str) {
        let mut guard = self.sessions.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = guard.entry(session_id.to_owned()).or_default();
        entry.revoked = false;
        entry.access.work_revoked = false;
    }

    pub fn check_session_epoch(&self, session_id: &str, presented_epoch: u64) -> Result<(), (u64, String)> {
        let Some(state) = self.get_session_policy(session_id) else {
            return Ok(());
        };
        if state.revoked || state.access.work_revoked {
            return Err((state.active_epoch, format!("session `{session_id}` access is revoked")));
        }
        if state.active_epoch != presented_epoch {
            return Err((
                state.active_epoch,
                format!(
                    "stale epoch {presented_epoch} for session `{session_id}` (active {})",
                    state.active_epoch
                ),
            ));
        }
        Ok(())
    }
}

impl CapabilityGate for RoamCapabilityGate {
    fn check_scope(&self, scope: &ScopeIdentity) -> Result<(), String> {
        let state = self
            .get_session_policy(&scope.session_id)
            .ok_or_else(|| format!("unknown session `{}`", scope.session_id))?;
        if state.revoked || state.access.work_revoked {
            return Err(format!("session `{}` work lease is revoked", scope.session_id));
        }
        if state.active_epoch != scope.epoch {
            return Err(format!(
                "session `{}` epoch {} superseded by {}",
                scope.session_id, scope.epoch, state.active_epoch
            ));
        }
        Ok(())
    }

    fn authorize(
        &self,
        scope: &ScopeIdentity,
        capability: ScopedCapability,
        kind: &str,
        payload: &Map<String, Value>,
    ) -> Result<(), String> {
        let state = self
            .get_session_policy(&scope.session_id)
            .ok_or_else(|| format!("unknown session `{}`", scope.session_id))?;
        state.check_capability(capability, kind, payload)
    }
}
