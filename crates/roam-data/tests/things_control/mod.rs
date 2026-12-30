pub mod fixtures;
pub mod fuzzer;
pub mod loopback_integration;
pub mod policy_and_moves_and_pulses;
pub mod requests_and_elevations;

use roam_core::access::{AtLeast, PartyAtLeast, Rung, TableTick, TickFor, reach_of};
use roam_core::id::{PrincipalId, ThingId, WorkspaceId};
use roam_core::ports::access::Role;
use roam_core::world::{GroupId, KindDefinition, KindLevel, KindRestrict, Party, RoleSource, SystemRoleKind};
use roam_data::things::{PutThingArgs, PutWorkspaceArgs, SetRoleArgs, ThingsWorld};
use std::path::PathBuf;
use tempfile::TempDir;

pub fn test_temp_root() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
}

pub fn make_temp_dir() -> TempDir {
    TempDir::new_in(test_temp_root()).expect("tempdir in CARGO_TARGET_TMPDIR")
}

pub fn ws(id: &str) -> WorkspaceId {
    WorkspaceId::try_from(id).expect("valid workspace id")
}

pub fn person(id: &str) -> PrincipalId {
    PrincipalId::try_from(id).expect("valid principal id")
}

pub fn thing(id: &str) -> ThingId {
    ThingId::try_from(id).expect("valid thing id")
}

pub fn group(id: &str) -> GroupId {
    GroupId::try_from(id).expect("valid group id")
}

pub fn maker_source() -> RoleSource {
    RoleSource::System {
        as_role: SystemRoleKind::Maker,
    }
}

pub fn register_standard_kinds(world: &ThingsWorld) {
    let area = KindDefinition::build("test.area", 1, KindLevel::Workspace, &[]).expect("area kind");
    world.register_kind(area).expect("register area");

    let leaf = KindDefinition::build("test.leaf", 1, KindLevel::Workspace, &[]).expect("leaf kind");
    world.register_kind(leaf).expect("register leaf");

    let session = KindDefinition::build("test.session", 1, KindLevel::Workspace, &[]).expect("session kind");
    world.register_kind(session).expect("register session");

    let ticks = [
        TableTick {
            name: "read".to_owned(),
            tick_for: TickFor::Both,
            at_least: reach_of(Some(&AtLeast::Shared(PartyAtLeast::Rung(Rung::Viewer)))),
            here: false,
            gives: Vec::new(),
        },
        TableTick {
            name: "run".to_owned(),
            tick_for: TickFor::Both,
            at_least: reach_of(Some(&AtLeast::Shared(PartyAtLeast::Rung(Rung::Editor)))),
            here: false,
            gives: vec!["read".to_owned()],
        },
    ];

    let mut tool = KindDefinition::build("test.tool", 1, KindLevel::Thing, &ticks).expect("tool kind");
    tool.restrict = KindRestrict::Runs;
    world.register_kind(tool).expect("register tool");

    let mut override_tool = KindDefinition::build("test.default", 1, KindLevel::Thing, &ticks).expect("override kind");
    override_tool.overrides = true;
    world.register_kind(override_tool).expect("register override kind");
}

pub fn put_ws(world: &ThingsWorld, id: &WorkspaceId, parent: Option<&WorkspaceId>, name: &str) {
    world
        .put_workspace(PutWorkspaceArgs {
            workspace: id.clone(),
            parent: parent.cloned(),
            name: name.to_owned(),
            kind: "test.area".to_owned(),
            is_session: false,
            private: false,
            shows_things: true,
            opens_with: None,
            origin: None,
        })
        .expect("put workspace");
}

pub fn put_session(world: &ThingsWorld, id: &WorkspaceId, parent: &WorkspaceId, name: &str) {
    world
        .put_workspace(PutWorkspaceArgs {
            workspace: id.clone(),
            parent: Some(parent.clone()),
            name: name.to_owned(),
            kind: "test.session".to_owned(),
            is_session: true,
            private: false,
            shows_things: true,
            opens_with: None,
            origin: None,
        })
        .expect("put session");
}

pub fn put_role(world: &ThingsWorld, at: &str, party: Party, role: Role) {
    world
        .set_role(SetRoleArgs {
            at: at.to_owned(),
            party,
            role,
            extras: Vec::new(),
            source: maker_source(),
        })
        .expect("set role");
}

pub fn put_thing(world: &ThingsWorld, id: &ThingId, workspace: &WorkspaceId, kind: &str, name: &str, fixed: bool) {
    world
        .put_thing(PutThingArgs {
            thing: id.clone(),
            workspace: workspace.clone(),
            kind: kind.to_owned(),
            name: name.to_owned(),
            fixed,
            origin: None,
            seeded: false,
        })
        .expect("put thing");
}
