//! Workspace/thing move options, cycle-free validation, impact preview reports, persons-removed hooks, and atomic moves.

pub mod report;
pub mod service;
pub mod types;

pub use report::{ReportFilter, has_archived_descendant};
pub use service::{ChoiceProvider, MoveService, init_moves_schema};
pub use types::{
    ChoiceCount, DestinationRow, LostParty, LostThing, MoveError, MoveLosses, MoveOffer, MoveOfferArgs, MoveOption,
    MoveOptionsRegistry, MoveReport, MoveThingArgs, MoveWorkspaceArgs, MovedUses, OutsideUses, PersonsRemovedHook,
    PersonsRemovedRunner, ReportedLosses, may_go, takes_nothing,
};
