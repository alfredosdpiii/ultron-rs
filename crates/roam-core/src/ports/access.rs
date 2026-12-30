use crate::id::{PluginId, PrincipalId, ThingId, WorkspaceId};
use crate::wire::codec_error::ChordError;
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    None,
    Viewer,
    Participant,
    Editor,
    Admin,
}

impl Role {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Viewer => "viewer",
            Self::Participant => "participant",
            Self::Editor => "editor",
            Self::Admin => "admin",
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginRole {
    pub plugin: PluginId,
    pub name: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecidingRow {
    pub at: String,
    pub party_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleAnswer {
    pub role: Role,
    pub extras: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided: Option<DecidingRow>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum AccessDecision {
    Allow {
        role: Role,
        ticks: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decided: Option<DecidingRow>,
    },
    Deny {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Elevation {
    pub principal: PrincipalId,
    pub workspace: WorkspaceId,
    pub at: ThingId,
    pub reason: String,
    pub expires_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredElevation {
    pub elevation: Elevation,
    pub granted_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentElevation {
    pub agent: PrincipalId,
    pub at: ThingId,
    pub granted_by: PrincipalId,
    pub granted_at_ms: i64,
    pub expires_at_ms: i64,
}

/// Object-safe access evaluation and elevation query handle.
pub trait AccessHandle: Send + Sync {
    fn role_at(
        &self,
        principal: &PrincipalId,
        workspace: &WorkspaceId,
        target: &ThingId,
    ) -> Result<RoleAnswer, ChordError>;

    fn evaluate_ticks(
        &self,
        principal: &PrincipalId,
        workspace: &WorkspaceId,
        target: &ThingId,
        required_ticks: &[String],
    ) -> Result<AccessDecision, ChordError>;

    fn active_elevations(
        &self,
        principal: &PrincipalId,
        workspace: &WorkspaceId,
    ) -> Result<Vec<StoredElevation>, ChordError>;
}
