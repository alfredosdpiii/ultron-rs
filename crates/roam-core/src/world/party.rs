use crate::id::{IdError, PluginId, PrincipalId, WorkspaceId};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

pub const AGENT_KEY_PREFIX: &str = "agent:";
pub const PERSON_KEY_PREFIX: &str = "person:";
pub const GROUP_KEY_PREFIX: &str = "group:";

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GroupId(String);

impl GroupId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for GroupId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<&str> for GroupId {
    type Error = IdError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        let checked = WorkspaceId::try_from(value)?;
        Ok(Self(checked.into_inner()))
    }
}

impl TryFrom<String> for GroupId {
    type Error = IdError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let checked = WorkspaceId::try_from(value)?;
        Ok(Self(checked.into_inner()))
    }
}

impl FromStr for GroupId {
    type Err = IdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::try_from(s)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Party {
    Person { person: PrincipalId },
    Group { group: GroupId },
    Agent { session: WorkspaceId },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Caller {
    Person { person: PrincipalId },
    Agent { session: WorkspaceId },
    Server,
}

impl Caller {
    pub fn caller_key(&self) -> String {
        match self {
            Self::Person { person } => format!("caller:{}", person.as_str()),
            Self::Agent { session } => format!("caller:{AGENT_KEY_PREFIX}{session}"),
            Self::Server => "caller:server".to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ManagedBy {
    People,
    Workspace { workspace: WorkspaceId },
    Plugin { plugin: PluginId },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemRoleKind {
    Owner,
    Maker,
    OwnAgents,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RoleSource {
    System { as_role: SystemRoleKind },
    Person { person: PrincipalId },
    Plugin { plugin: PluginId },
    Origin { origin: String },
}

/// Canonical party key stored in SQLite role/elevation tables.
///
/// `PrincipalId` already carries `person:<id>` or `worker:<session>`, so person keys preserve
/// that exact prefix without doubling `person:`.
pub fn party_key(party: &Party) -> String {
    match party {
        Party::Person { person } => person.as_str().to_owned(),
        Party::Group { group } => format!("{GROUP_KEY_PREFIX}{group}"),
        Party::Agent { session } => format!("{AGENT_KEY_PREFIX}{session}"),
    }
}

pub fn parse_party_key(key: &str) -> Option<Party> {
    if let Some(rest) = key.strip_prefix(AGENT_KEY_PREFIX) {
        return WorkspaceId::try_from(rest).ok().map(|session| Party::Agent { session });
    }
    if let Some(rest) = key.strip_prefix(GROUP_KEY_PREFIX) {
        return GroupId::try_from(rest).ok().map(|group| Party::Group { group });
    }
    PrincipalId::try_from(key).ok().map(|person| Party::Person { person })
}
