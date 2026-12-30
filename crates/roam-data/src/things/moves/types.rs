//! Data shapes for workspace/thing moves, move options (`move-options.ts`), move-read helpers, and persons-removed hooks.

use roam_core::id::{PrincipalId, ThingId, WorkspaceId};
use roam_core::policy_engine::MessageData;
use roam_core::ports::access::Role;
use roam_core::world::{Caller, WorldError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

/// Counts of workspace-managed group uses removed when moving out of a manager's subtree (`MovedUses`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovedUses {
    pub roles: usize,
    pub invites: usize,
}

/// Concrete SQLite keys of outside workspace-managed group uses to delete atomically on move.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OutsideUses {
    pub roles: Vec<(String, String)>,
    pub elevations: Vec<(WorkspaceId, String)>,
    pub invites: Vec<String>,
}

impl OutsideUses {
    pub fn counts(&self) -> MovedUses {
        MovedUses {
            roles: self.roles.len() + self.elevations.len(),
            invites: self.invites.len(),
        }
    }
}

/// A thing lost when a workspace moves away from an ancestor (`LostThing`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LostThing {
    pub thing: ThingId,
    pub kind: String,
    pub name: String,
}

/// Stored plugin choices in the moved subtree that reference a lost thing (`ChoiceCount`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChoiceCount {
    pub thing: ThingId,
    pub what: MessageData,
    pub count: usize,
}

/// A party losing access to the moved workspace (`LostParty`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LostParty {
    pub party_key: String,
    pub name: String,
    pub role: Role,
    pub extras: Vec<String>,
}

/// Raw losses found in the World before applying the caller's hidden-names visibility filter (`MoveLosses`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MoveLosses {
    pub things: Vec<ThingId>,
    pub parties: Vec<String>,
}

/// Losses filtered by what the caller is permitted to see at `parent` (`ReportedLosses`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportedLosses {
    pub things: Vec<LostThing>,
    pub unseen_things: usize,
    pub parties: Vec<LostParty>,
    pub unseen_parties: usize,
    pub group_uses: MovedUses,
}

/// Full pre-move impact report (`MoveReport` in `moves.ts`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveReport {
    pub things: Vec<LostThing>,
    pub unseen_things: usize,
    pub parties: Vec<LostParty>,
    pub unseen_parties: usize,
    pub group_uses: MovedUses,
    pub choices: Vec<ChoiceCount>,
    pub archived_left_out: bool,
}

#[derive(Clone, Debug)]
pub struct MoveWorkspaceArgs {
    pub parent: WorkspaceId,
    pub workspace: WorkspaceId,
    pub to: WorkspaceId,
    pub caller: Caller,
}

#[derive(Clone, Debug)]
pub struct MoveThingArgs {
    pub thing: ThingId,
    pub from: WorkspaceId,
    pub to: WorkspaceId,
    pub caller: Caller,
}

/// Destination candidate row used by `may_go` (`move-read.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DestinationRow {
    pub workspace: WorkspaceId,
    pub leaf: bool,
    pub has_move: bool,
}

/// Returns true iff `workspace` right below `parent` may be picked to move into `dest` (`mayGo`).
pub fn may_go(workspace: &WorkspaceId, parent: &WorkspaceId, dest: &DestinationRow) -> bool {
    dest.has_move && !dest.leaf && dest.workspace != *parent && dest.workspace != *workspace
}

/// Returns true iff `report` loses nothing (`takesNothing`).
pub fn takes_nothing(report: &MoveReport) -> bool {
    report.things.is_empty()
        && report.unseen_things == 0
        && report.parties.is_empty()
        && report.unseen_parties == 0
        && report.group_uses.roles + report.group_uses.invites == 0
        && report.choices.is_empty()
}

/// Arguments passed to a workspace kind plugin's move option (`MoveOfferArgs`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoveOfferArgs {
    pub workspace: WorkspaceId,
    pub kind: String,
    pub to: WorkspaceId,
}

/// Post-commit checkbox offer contributed by a plugin (`MoveOffer`).
pub struct MoveOffer {
    pub label: MessageData,
    pub by_default: bool,
    pub run: Box<dyn FnOnce() -> Result<(), String> + Send>,
}

/// Callback offered by a workspace kind plugin during move setup.
pub type MoveOfferFn = Arc<dyn Fn(&MoveOfferArgs) -> Result<Option<MoveOffer>, String> + Send + Sync>;

/// Plugin move-option hook (`MoveOption`).
pub struct MoveOption {
    pub kinds: Vec<String>,
    pub offer: MoveOfferFn,
}

/// Ordered registry of plugin move options (`MoveOptions`).
#[derive(Default)]
pub struct MoveOptionsRegistry {
    options: Vec<MoveOption>,
}

impl MoveOptionsRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, option: MoveOption) {
        self.options.push(option);
    }

    pub fn offers_of(&self, args: &MoveOfferArgs) -> Result<Vec<MoveOffer>, String> {
        let mut offers = Vec::new();
        for opt in &self.options {
            if !opt.kinds.iter().any(|k| k == &args.kind) {
                continue;
            }
            if let Some(offer) = (opt.offer)(args)? {
                offers.push(offer);
            }
        }
        Ok(offers)
    }
}

/// Cleanup step executed when persons are removed (`persons-removed.ts`).
pub type PersonsRemovedHook = Arc<dyn Fn(&[PrincipalId]) -> Result<(), String> + Send + Sync>;

/// Runs contributed person-removal steps dynamically (picking up reloaded code) and retries failures.
#[derive(Default)]
pub struct PersonsRemovedRunner {
    steps: BTreeMap<String, PersonsRemovedHook>,
}

impl PersonsRemovedRunner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, name: impl Into<String>, step: PersonsRemovedHook) {
        self.steps.insert(name.into(), step);
    }

    pub fn unregister(&mut self, name: &str) -> bool {
        self.steps.remove(name).is_some()
    }

    pub fn step_names(&self) -> Vec<String> {
        self.steps.keys().cloned().collect()
    }

    /// Runs a single named step using its current registration; returns `Err` when missing or failed.
    pub fn run_step(&self, name: &str, removed: &[PrincipalId]) -> Result<(), String> {
        let Some(hook) = self.steps.get(name) else {
            return Err(format!("persons-removed step {name} not registered"));
        };
        hook(removed)
    }

    /// Runs all currently registered steps for `removed`, returning `(succeeded, failed)` names.
    pub fn run_all(&self, removed: &[PrincipalId]) -> (Vec<String>, Vec<(String, String)>) {
        let mut ok = Vec::new();
        let mut failed = Vec::new();
        for (name, hook) in &self.steps {
            match hook(removed) {
                Ok(()) => ok.push(name.clone()),
                Err(err) => failed.push((name.clone(), err)),
            }
        }
        (ok, failed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MoveError {
    Forbidden {
        code: &'static str,
        message: String,
    },
    NotWorkspaceBelow {
        workspace: WorkspaceId,
        parent: WorkspaceId,
    },
    NotLivingHere {
        thing: ThingId,
        workspace: WorkspaceId,
    },
    MoveIntoSelfOrDescendant {
        workspace: WorkspaceId,
        to: WorkspaceId,
    },
    UnregisteredWorkspaceKind {
        workspace: WorkspaceId,
        kind: String,
    },
    LeafHoldsNoWorkspaces {
        workspace: WorkspaceId,
    },
    TargetNotLive {
        workspace: WorkspaceId,
    },
    FixedThingStays {
        thing: ThingId,
    },
    KeptThingStays {
        thing: ThingId,
    },
    AlreadyThere {
        id: String,
    },
    OverrideConflict {
        workspace: WorkspaceId,
        kind: String,
    },
    GroupOutsideSubtree {
        party_key: String,
    },
    ChoiceReadFailed(String),
    World(WorldError),
}

impl fmt::Display for MoveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Forbidden { message, .. } => f.write_str(message),
            Self::NotWorkspaceBelow { workspace, parent } => {
                write!(f, "things: {workspace} is not right below {parent}")
            }
            Self::NotLivingHere { thing, workspace } => {
                write!(f, "things: {thing} does not live in {workspace}")
            }
            Self::MoveIntoSelfOrDescendant { workspace, to } => {
                write!(f, "things: {workspace} can't move into {to} (itself or below it)")
            }
            Self::UnregisteredWorkspaceKind { workspace, kind } => {
                write!(f, "things: {kind} is not registered: {workspace} can't move")
            }
            Self::LeafHoldsNoWorkspaces { workspace } => {
                write!(f, "things: {workspace} holds no workspaces")
            }
            Self::TargetNotLive { workspace } => write!(f, "things: destination {workspace} is not live"),
            Self::FixedThingStays { thing } => write!(f, "things: fixed thing {thing} cannot move"),
            Self::KeptThingStays { thing } => write!(f, "things: kept thing {thing} stays in Pi"),
            Self::AlreadyThere { id } => write!(f, "things: {id} is already there"),
            Self::OverrideConflict { workspace, kind } => {
                write!(f, "things: {workspace} already has a thing of override kind {kind}")
            }
            Self::GroupOutsideSubtree { party_key } => {
                write!(f, "things: group {party_key} is managed outside destination subtree")
            }
            Self::ChoiceReadFailed(msg) => write!(f, "things: stored choices read failed: {msg}"),
            Self::World(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for MoveError {}
