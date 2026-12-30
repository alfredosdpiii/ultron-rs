//! Pure access-control rules: rungs, plugin roles, rung tables, two-pass `role_at`, and `thing_rung`.

pub mod role_at;
pub mod rung_table;
pub mod rungs;
pub mod thing_rung;

pub use role_at::{CallerParties, RoleRowView, WalkRows, WalkStep, no_role, role_at};
pub use rung_table::{RungTable, RungTableError, TableTick, rung_table_of, ticks_at};
pub use rungs::{
    ADMIN_REACH, AtLeast, Audience, PartyAtLeast, PartyReach, PartyRungs, Reach, RoleValue, Rung, RungAtLeast,
    RungOrPluginRole, TickFor, covers, higher_role, lower_role, merged_roles, party_rungs_of, reach_of, reaches,
    roles_of, same_party_reach, same_reach,
};
pub use thing_rung::{OpenedThrough, ThingSide, home_walk_of, thing_role, thing_side_of, ticks_of_role, ticks_through};
