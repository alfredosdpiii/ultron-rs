//! World graph domain model: parties, kinds, records, override state, view ordering, and access projection.

pub mod error;
pub mod kind;
pub mod model;
pub mod override_order;
pub mod party;

pub use error::WorldError;
pub use kind::{KindDefinition, KindFacts, KindLevel, KindRegistry, KindRestrict};
pub use model::{
    EffectiveThingEntry, ElevationEndKind, ElevationEndNotice, ElevationRecord, GroupRecord, NO_TIME, NOT_ARCHIVED,
    PersonRecord, RoleRowRecord, ThingAnswer, ThingHere, ThingRecord, WorkspaceAccess, WorkspaceEntries,
    WorkspaceRecord, access_here,
};
pub use override_order::{
    OrderedView, OverriddenStart, OverridePermissions, OverrideState, PartyViewFacts, RegisteredWorkspaceViews,
    ThingListRow, ThingViewFacts, ViewEntry, ViewWhere, WorkspaceViewFacts, in_effect_of, order_party, order_thing,
    order_workspace, override_state_of, own_views, resolve_overridden_start, thing_choices, workspace_choices,
};
pub use party::{
    AGENT_KEY_PREFIX, Caller, GroupId, ManagedBy, Party, RoleSource, SystemRoleKind, parse_party_key, party_key,
};
