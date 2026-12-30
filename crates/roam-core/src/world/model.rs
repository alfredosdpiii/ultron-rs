use crate::id::{PrincipalId, ThingId, WorkspaceId};
use crate::ports::access::{Role, RoleAnswer};
use crate::world::kind::KindRegistry;
use crate::world::party::{GroupId, ManagedBy, Party, RoleSource};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Live rows carry `archived_at == NOT_ARCHIVED` (0); archived rows carry a monotonic positive stamp.
pub const NOT_ARCHIVED: i64 = 0;

/// An elevation with `until_ms == NO_TIME` (0) has no scheduled expiry (active until revoked).
pub const NO_TIME: i64 = 0;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonRecord {
    pub person: PrincipalId,
    pub name: String,
    pub owner: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupRecord {
    pub group: GroupId,
    pub name: String,
    pub managed_by: ManagedBy,
    pub members: BTreeSet<PrincipalId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceRecord {
    pub workspace: WorkspaceId,
    pub parent: Option<WorkspaceId>,
    pub name: String,
    pub kind: String,
    pub is_session: bool,
    pub private: bool,
    pub shows_things: bool,
    pub opens_with: Option<String>,
    pub archived_at: i64,
    pub origin: Option<String>,
    pub disabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThingRecord {
    pub thing: ThingId,
    pub workspace: WorkspaceId,
    pub kind: String,
    pub name: String,
    pub fixed: bool,
    pub archived_at: i64,
    pub origin: Option<String>,
    pub disabled: bool,
    pub seeded: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleRowRecord {
    pub at: String,
    pub party: Party,
    pub party_key: String,
    pub role: Role,
    pub extras: Vec<String>,
    pub source: RoleSource,
    pub archived_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElevationRecord {
    pub at: WorkspaceId,
    pub party: Party,
    pub party_key: String,
    pub reason: String,
    pub granted_at_ms: i64,
    pub until_ms: i64,
    pub archived_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ElevationEndKind {
    Expired,
    TakenBack { by: Option<PrincipalId> },
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElevationEndNotice {
    pub id: String,
    pub session: WorkspaceId,
    pub at: WorkspaceId,
    pub place_name: String,
    pub end: ElevationEndKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThingHere {
    pub kind: String,
    pub at: WorkspaceId,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct WorkspaceAccess {
    pub things: BTreeMap<ThingId, ThingHere>,
    pub own: Option<WorkspaceId>,
}

#[derive(Clone, Debug)]
pub struct WorkspaceEntries<'a> {
    pub workspace: &'a WorkspaceId,
    pub shows_things: bool,
    pub things: &'a [(ThingId, String)],
    pub switches: &'a BTreeMap<ThingId, bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThingAnswer {
    pub kind: String,
    pub version: u64,
    pub ticks: Vec<String>,
    pub depth: usize,
    pub name: String,
    pub implements: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveThingEntry {
    pub thing: ThingId,
    pub home_workspace: WorkspaceId,
    pub depth: usize,
    pub kind: String,
    pub name: String,
    pub role: RoleAnswer,
    pub ticks: Vec<String>,
}

/// Projects what comes down from `above` together with `own`'s things and switches, matching `rules.ts` `accessHere`.
pub fn access_here(above: &WorkspaceAccess, own: &WorkspaceEntries<'_>, kinds: &KindRegistry) -> WorkspaceAccess {
    let quiet = quiet_kinds(above, own, kinds);
    let mut here = BTreeMap::new();
    for (thing, given) in &above.things {
        let shown_by_default = own.shows_things && !quiet.contains(&given.kind);
        let is_locked_seed = kinds.locked_seed(&given.kind).is_some_and(|seed| seed == thing);
        let switch = own.switches.get(thing).copied();
        if is_locked_seed || switch.unwrap_or(shown_by_default) {
            here.insert(thing.clone(), given.clone());
        }
    }
    for (thing, kind) in own.things {
        here.insert(
            thing.clone(),
            ThingHere {
                kind: kind.clone(),
                at: own.workspace.clone(),
            },
        );
    }
    WorkspaceAccess {
        things: here,
        own: Some(own.workspace.clone()),
    }
}

fn quiet_kinds(above: &WorkspaceAccess, own: &WorkspaceEntries<'_>, kinds: &KindRegistry) -> BTreeSet<String> {
    if !own.switches.values().any(|&shown| !shown) {
        return BTreeSet::new();
    }
    let mut quiet = BTreeSet::new();
    for (thing, given) in &above.things {
        if own.switches.get(thing) != Some(&false) || !kinds.overrides(&given.kind) {
            continue;
        }
        if kinds.locked_seed(&given.kind) != Some(thing) {
            quiet.insert(given.kind.clone());
        }
    }
    quiet
}
