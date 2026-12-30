use crate::access::RungTableError;
use crate::id::{ThingId, WorkspaceId};
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorldError {
    CycleDetected {
        workspace: WorkspaceId,
        new_parent: WorkspaceId,
    },
    OpenRefusal {
        workspace: WorkspaceId,
    },
    GroupOutsideSubtree {
        party_key: String,
    },
    OwnerRowRefusal {
        party_key: String,
    },
    RoleUnknown {
        extra: String,
    },
    NoRoleThere {
        party_key: String,
        at: String,
    },
    ElevationEnded,
    SessionNotLive {
        session: WorkspaceId,
    },
    NotFound {
        entity: &'static str,
        id: String,
    },
    DuplicateKind {
        kind: String,
    },
    InvalidKind {
        reason: String,
    },
    DisabledOrigin {
        origin: String,
    },
    AlreadyArchived {
        id: String,
    },
    ThingNotAvailable {
        workspace: WorkspaceId,
        thing: ThingId,
    },
    RungTable(RungTableError),
    Storage(String),
}

impl From<RungTableError> for WorldError {
    fn from(value: RungTableError) -> Self {
        Self::RungTable(value)
    }
}

impl fmt::Display for WorldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CycleDetected { workspace, new_parent } => {
                write!(f, "reparenting {workspace} under {new_parent} would create a cycle")
            }
            Self::OpenRefusal { workspace } => write!(
                f,
                "{workspace}'s agents hold a role or elevation outside it: workspace stays Private"
            ),
            Self::GroupOutsideSubtree { party_key } => {
                write!(f, "{party_key} is managed by another workspace and is not usable here")
            }
            Self::OwnerRowRefusal { party_key } => {
                write!(f, "{party_key}'s role at Pi is controlled by the owner flag")
            }
            Self::RoleUnknown { extra } => {
                write!(f, "plugin role {extra} is not offered here or was named twice")
            }
            Self::NoRoleThere { party_key, at } => {
                write!(f, "{party_key} has no role at {at}: grant a role first")
            }
            Self::ElevationEnded => f.write_str("elevation expiry must lie in the future"),
            Self::SessionNotLive { session } => write!(f, "session {session} is not live"),
            Self::NotFound { entity, id } => write!(f, "{entity} {id} not found"),
            Self::DuplicateKind { kind } => write!(f, "kind {kind} is already registered"),
            Self::InvalidKind { reason } => write!(f, "invalid kind declaration: {reason}"),
            Self::DisabledOrigin { origin } => write!(f, "origin {origin} is disabled"),
            Self::AlreadyArchived { id } => write!(f, "{id} is already archived"),
            Self::ThingNotAvailable { workspace, thing } => {
                write!(f, "thing {thing} is not available in workspace {workspace}")
            }
            Self::RungTable(err) => err.fmt(f),
            Self::Storage(msg) => write!(f, "world storage error: {msg}"),
        }
    }
}

impl std::error::Error for WorldError {}
