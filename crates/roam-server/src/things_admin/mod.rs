//! Things administration and Share subsystem: real Access evaluation, elevation checks,
//! duplicate-name validation, group membership, inherited setting overrides, private child cutoff,
//! access requests, invite links, and immediate revoke propagation.

pub(crate) mod eval;
pub mod http;
pub mod model;
pub mod share_ops;
pub mod store;

pub use http::{
    ELEVATION_GRANT_PATH, ELEVATION_REVOKE_PATH, OBJECTS_ARCHIVE_PATH, OBJECTS_DETAIL_PATH, OBJECTS_MOVE_PATH,
    OBJECTS_PATH, OBJECTS_REORDER_PATH, OBJECTS_UPDATE_PATH, OFFERS_TOGGLE_PATH, SEED_BENCH_PATH, SHARE_GRANTS_PATH,
    SHARE_GROUPS_MEMBERS_PATH, SHARE_GROUPS_PATH, SHARE_INVITES_PATH, SHARE_OVERRIDE_PATH, SHARE_PRIVATE_PATH,
    SHARE_REQUESTS_PATH, SHARE_REVOKE_PATH, SHARE_STATE_PATH, SNAPSHOT_PATH, register_things_admin_routes,
};
pub use model::{
    AccessRequestRecord, AccessRequestStatus, EffectiveSettingView, ElevationStatus, GrantTarget, GroupRecord,
    MemberRecord, ObjectDetailView, ObjectSummaryView, PluginOfferRecord, RoleGrantRecord, SettingEntry,
    ShareInviteRecord, ShareRole, ShareStateView, ThingKindDef, ThingObject, ThingsAdminError, ThingsSnapshotView,
};
pub use store::ThingsAdminStore;
