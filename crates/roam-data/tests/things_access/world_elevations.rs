use super::make_temp_dir;
use roam_core::access::{AtLeast, PartyAtLeast, Rung, RungOrPluginRole, TableTick, TickFor, reach_of};
use roam_core::id::{PluginId, PrincipalId, ThingId, WorkspaceId};
use roam_core::ports::access::{AccessDecision, AccessHandle, PluginRole, Role};
use roam_core::world::{
    Caller, GroupId, KindDefinition, KindLevel, ManagedBy, OverridePermissions, Party, RoleSource, WorldError,
};
use roam_data::sqlite::SqliteOpenOptions;
use roam_data::things::{GrantElevationArgs, PutThingArgs, PutWorkspaceArgs, SetRoleArgs, ThingsWorld};

fn make_config_kind() -> KindDefinition {
    let mod_role = PluginRole {
        plugin: PluginId::try_from("acme.cfg").expect("plugin"),
        name: "auditor".to_owned(),
        label: "Auditor".to_owned(),
    };
    let ticks = vec![
        TableTick {
            name: "read".to_owned(),
            tick_for: TickFor::Both,
            at_least: reach_of(Some(&AtLeast::Shared(PartyAtLeast::Rung(Rung::Viewer)))),
            here: false,
            gives: Vec::new(),
        },
        TableTick {
            name: "use".to_owned(),
            tick_for: TickFor::Both,
            at_least: reach_of(Some(&AtLeast::Shared(PartyAtLeast::Rung(Rung::Participant)))),
            here: false,
            gives: vec!["read".to_owned()],
        },
        TableTick {
            name: "configure".to_owned(),
            tick_for: TickFor::Both,
            at_least: reach_of(Some(&AtLeast::Shared(PartyAtLeast::Rung(Rung::Editor)))),
            here: false,
            gives: vec!["use".to_owned()],
        },
        TableTick {
            name: "audit".to_owned(),
            tick_for: TickFor::Both,
            at_least: reach_of(Some(&AtLeast::Shared(PartyAtLeast::AnyOf(vec![
                RungOrPluginRole::Plugin { role: mod_role },
            ])))),
            here: false,
            gives: Vec::new(),
        },
    ];
    let mut def = KindDefinition::build("acme.config", 1, KindLevel::Thing, &ticks).expect("kind");
    def.overrides = true;
    def.origin = Some("origin.acme".to_owned());
    def.plugin_roles.push(roam_core::access::RoleValue {
        name: "acme.cfg.auditor".to_owned(),
        label: "Auditor".to_owned(),
    });
    def
}

pub fn elevations_close_outside_open_refusal_expiry_and_agent_ceiling() {
    let td = make_temp_dir();
    let db_path = td.path().join("world.sqlite3");
    let world = ThingsWorld::open(&db_path, SqliteOpenOptions::normal()).expect("open sqlite world");
    world.register_kind(make_config_kind()).expect("register kind");

    let pi = WorkspaceId::try_from("pi").expect("pi");
    let proj = WorkspaceId::try_from("proj").expect("proj");
    let sess = WorkspaceId::try_from("sess-1").expect("sess");
    let owner = PrincipalId::try_from("person:owner").expect("owner");
    let participant = PrincipalId::try_from("person:part").expect("part");
    let cfg_above = ThingId::try_from("cfg-proj").expect("cfg-proj");
    let cfg_own = ThingId::try_from("cfg-sess").expect("cfg-sess");

    world.put_person(owner.clone(), "Owner", true).expect("put owner");
    world
        .put_person(participant.clone(), "Participant", false)
        .expect("put part");
    world
        .put_workspace(PutWorkspaceArgs {
            workspace: pi.clone(),
            parent: None,
            name: "Pi".to_owned(),
            kind: "workspace".to_owned(),
            is_session: false,
            private: false,
            shows_things: true,
            opens_with: None,
            origin: None,
        })
        .expect("put pi");
    world
        .put_workspace(PutWorkspaceArgs {
            workspace: proj.clone(),
            parent: Some(pi.clone()),
            name: "Project".to_owned(),
            kind: "workspace".to_owned(),
            is_session: false,
            private: false,
            shows_things: true,
            opens_with: None,
            origin: None,
        })
        .expect("put proj");
    world
        .put_workspace(PutWorkspaceArgs {
            workspace: sess.clone(),
            parent: Some(proj.clone()),
            name: "Session 1".to_owned(),
            kind: "session".to_owned(),
            is_session: true,
            private: false,
            shows_things: true,
            opens_with: None,
            origin: None,
        })
        .expect("put sess");

    // Owner cannot have their own Pi row manually modified.
    let owner_err = world.set_role(SetRoleArgs {
        at: pi.as_str().to_owned(),
        party: Party::Person { person: owner.clone() },
        role: Role::Viewer,
        extras: Vec::new(),
        source: RoleSource::Person { person: owner.clone() },
    });
    assert!(matches!(owner_err, Err(WorldError::OwnerRowRefusal { .. })));

    world
        .put_thing(PutThingArgs {
            thing: cfg_above.clone(),
            workspace: proj.clone(),
            kind: "acme.config".to_owned(),
            name: "Project Config".to_owned(),
            fixed: false,
            origin: None,
            seeded: false,
        })
        .expect("put cfg_above");
    world
        .put_thing(PutThingArgs {
            thing: cfg_own.clone(),
            workspace: sess.clone(),
            kind: "acme.config".to_owned(),
            name: "Session Config".to_owned(),
            fixed: false,
            origin: None,
            seeded: false,
        })
        .expect("put cfg_own");

    // 1. SessionAgent ceiling: Editor inside own session, capped at Participant on inherited config.
    let agent_caller = Caller::Agent { session: sess.clone() };
    assert_eq!(world.role_at(&agent_caller, &sess).role, Role::Editor);
    assert_eq!(world.role_on(&agent_caller, &sess, &cfg_own).role, Role::Editor);
    assert_eq!(world.role_on(&agent_caller, &sess, &cfg_above).role, Role::Participant);
    assert!(matches!(
        world.evaluate_ticks_for_caller(&agent_caller, &sess, &cfg_own, &["configure".to_owned()]),
        AccessDecision::Allow { role: Role::Editor, .. }
    ));
    assert!(matches!(
        world.evaluate_ticks_for_caller(&agent_caller, &sess, &cfg_above, &["configure".to_owned()]),
        AccessDecision::Deny { .. }
    ));
    assert!(matches!(
        world.evaluate_ticks_for_caller(&agent_caller, &sess, &cfg_above, &["use".to_owned()]),
        AccessDecision::Allow {
            role: Role::Participant,
            ..
        }
    ));

    // Give participant Editor on proj so they can see sess while sess is not Private.
    world
        .set_role(SetRoleArgs {
            at: proj.as_str().to_owned(),
            party: Party::Person {
                person: participant.clone(),
            },
            role: Role::Editor,
            extras: Vec::new(),
            source: RoleSource::Person { person: owner.clone() },
        })
        .expect("set part role");
    let part_caller = Caller::Person { person: participant };
    assert_eq!(world.role_at(&part_caller, &sess).role, Role::Editor);
    assert_eq!(world.is_private(&sess), Some(false));

    // Give agent a Participant role with plugin extra on cfg_above (outside sess -> atomic closeOutside!).
    let role_commit = world
        .set_role(SetRoleArgs {
            at: cfg_above.as_str().to_owned(),
            party: Party::Agent { session: sess.clone() },
            role: Role::Editor,
            extras: vec!["acme.cfg.auditor".to_owned()],
            source: RoleSource::Person { person: owner.clone() },
        })
        .expect("set explicit row on thing");
    assert!(
        role_commit.closed_session_private,
        "outside agent thing row closes session"
    );
    assert_eq!(world.is_private(&sess), Some(true));
    // Explicit row directly on thing is UNCAPPED for SessionAgent!
    let explicit_ans = world.role_on(&agent_caller, &sess, &cfg_above);
    assert_eq!(explicit_ans.role, Role::Editor);
    assert_eq!(explicit_ans.extras, vec!["acme.cfg.auditor".to_owned()]);
    // Participant from above is blocked by Private!
    assert_eq!(world.role_at(&part_caller, &sess).role, Role::None);

    // openRefusal refuses un-privatizing while outside role row stands!
    assert!(matches!(
        world.set_private(&sess, false),
        Err(WorldError::OpenRefusal { .. })
    ));

    // Remove outside role row, un-privatize succeeds.
    world
        .remove_role(cfg_above.as_str(), &Party::Agent { session: sess.clone() })
        .expect("remove role");
    world.set_private(&sess, false).expect("open now allowed");
    assert_eq!(world.is_private(&sess), Some(false));

    // 2. Grant outside Elevation to agent:S1 at proj (with expiry):
    //    MUST flip sess to Private in the exact same SQLite commit!
    //    Also test that elevation in the past is refused.
    assert!(matches!(
        world.grant_elevation(
            GrantElevationArgs {
                at: proj.clone(),
                party: Party::Agent { session: sess.clone() },
                reason: "expired".to_owned(),
                granted_at_ms: 1_000,
                until_ms: 999,
            },
            1_000,
        ),
        Err(WorldError::ElevationEnded)
    ));

    // First put an underlying role row with extras at sess, then elevate at proj.
    world
        .set_role(SetRoleArgs {
            at: sess.as_str().to_owned(),
            party: Party::Agent { session: sess.clone() },
            role: Role::Editor,
            extras: vec!["acme.cfg.auditor".to_owned()],
            source: RoleSource::Person { person: owner },
        })
        .expect("set agent extra at sess");

    let elev_commit = world
        .grant_elevation(
            GrantElevationArgs {
                at: proj.clone(),
                party: Party::Agent { session: sess.clone() },
                reason: "deploy config".to_owned(),
                granted_at_ms: 1_000,
                until_ms: 5_000,
            },
            1_000,
        )
        .expect("grant outside elevation");
    assert!(elev_commit.closed_session_private);
    assert_eq!(world.is_private(&sess), Some(true));
    assert_eq!(world.next_elevation_end().expect("next end"), Some(5_000));

    // Under elevation: Admin with ZERO plugin extras (even though underlying role row had extras).
    let elev_ans = world.role_on(&agent_caller, &sess, &cfg_above);
    assert_eq!(elev_ans.role, Role::Admin);
    assert!(elev_ans.extras.is_empty(), "elevation must grant zero plugin extras");
    // openRefusal blocks un-privatizing while outside elevation stands!
    assert!(matches!(
        world.set_private(&sess, false),
        Err(WorldError::OpenRefusal { .. })
    ));

    // Durability across SQLite reopen: reopen DB and verify state + Private + elevation survived.
    drop(world);
    let reopened = ThingsWorld::open(&db_path, SqliteOpenOptions::normal()).expect("reopen");
    reopened.register_kind(make_config_kind()).expect("re-register kind");
    assert_eq!(reopened.is_private(&sess), Some(true));
    assert_eq!(reopened.role_at(&agent_caller, &proj).role, Role::Admin);
    assert!(matches!(
        reopened.set_private(&sess, false),
        Err(WorldError::OpenRefusal { .. })
    ));

    let handle: &dyn AccessHandle = &reopened;
    let worker_principal = PrincipalId::try_from("worker:sess-1").expect("worker principal");
    assert_eq!(
        handle
            .role_at(&worker_principal, &sess, &cfg_above)
            .expect("handle role_at")
            .role,
        Role::Admin
    );
    assert_eq!(
        handle
            .active_elevations(&worker_principal, &proj)
            .expect("handle active_elevations")
            .len(),
        1
    );

    // 3. Timer-driven expiry write: before deadline nothing expires; at deadline elevation is deleted,
    //    underlying role row + extras at sess stay untouched, notice recorded, open now allowed!
    assert!(reopened.expire_elevations(4_999).expect("expire before").is_empty());
    let ended = reopened.expire_elevations(5_000).expect("expire at deadline");
    assert_eq!(ended.len(), 1);
    assert_eq!(reopened.next_elevation_end().expect("next end"), None);
    let after_ans = reopened.role_at(&agent_caller, &sess);
    assert_eq!(after_ans.role, Role::Editor);
    assert_eq!(after_ans.extras, vec!["acme.cfg.auditor".to_owned()]);
    assert_eq!(
        reopened.role_on(&agent_caller, &sess, &cfg_above).role,
        Role::Participant
    );
    assert!(!reopened.elevation_end_notices().expect("notices").is_empty());
    reopened.set_private(&sess, false).expect("open allowed after expiry");
    assert_eq!(reopened.is_private(&sess), Some(false));
}

pub fn cycles_archive_restore_disabled_origin_groups_and_overrides() {
    let world = ThingsWorld::open_in_memory().expect("world");
    world.register_kind(make_config_kind()).expect("register kind");

    let pi = WorkspaceId::try_from("pi").expect("pi");
    let a = WorkspaceId::try_from("ws-a").expect("a");
    let b = WorkspaceId::try_from("ws-b").expect("b");
    let c = WorkspaceId::try_from("ws-c").expect("c");
    let owner = PrincipalId::try_from("person:owner").expect("owner");
    world.put_person(owner.clone(), "Owner", true).expect("owner");

    for (ws, parent, is_session) in [
        (&pi, None, false),
        (&a, Some(&pi), false),
        (&b, Some(&a), false),
        (&c, Some(&b), true),
    ] {
        world
            .put_workspace(PutWorkspaceArgs {
                workspace: ws.clone(),
                parent: parent.cloned(),
                name: ws.as_str().to_owned(),
                kind: "workspace".to_owned(),
                is_session,
                private: false,
                shows_things: true,
                opens_with: None,
                origin: None,
            })
            .expect("put ws");
    }

    // Reparent cycle rejections (self-cycle and descendant-cycle).
    assert!(matches!(
        world.reparent_workspace(&a, &a),
        Err(WorldError::CycleDetected { .. })
    ));
    assert!(matches!(
        world.reparent_workspace(&a, &c),
        Err(WorldError::CycleDetected { .. })
    ));
    // Valid reparent succeeds.
    world.reparent_workspace(&c, &a).expect("valid reparent");
    assert_eq!(world.workspace(&c).and_then(|w| w.parent), Some(a.clone()));

    // Workspace-managed group usable only in its subtree.
    let sub_grp = GroupId::try_from("sub-grp").expect("grp");
    world
        .put_group(
            sub_grp.clone(),
            "B Group",
            ManagedBy::Workspace { workspace: b.clone() },
        )
        .expect("put grp");
    assert!(matches!(
        world.set_role(SetRoleArgs {
            at: a.as_str().to_owned(),
            party: Party::Group { group: sub_grp.clone() },
            role: Role::Viewer,
            extras: Vec::new(),
            source: RoleSource::Person { person: owner.clone() },
        }),
        Err(WorldError::GroupOutsideSubtree { .. })
    ));
    world
        .set_role(SetRoleArgs {
            at: b.as_str().to_owned(),
            party: Party::Group { group: sub_grp },
            role: Role::Viewer,
            extras: Vec::new(),
            source: RoleSource::Person { person: owner.clone() },
        })
        .expect("usable at manager");

    // Disabled origin hides things of that origin/kind; re-enabling restores them.
    let t_a = ThingId::try_from("cfg-a").expect("cfg-a");
    let t_c = ThingId::try_from("cfg-c").expect("cfg-c");
    world
        .put_thing(PutThingArgs {
            thing: t_a.clone(),
            workspace: a,
            kind: "acme.config".to_owned(),
            name: "A cfg".to_owned(),
            fixed: false,
            origin: None,
            seeded: false,
        })
        .expect("put t_a");
    world
        .put_thing(PutThingArgs {
            thing: t_c,
            workspace: c.clone(),
            kind: "acme.config".to_owned(),
            name: "C cfg".to_owned(),
            fixed: false,
            origin: None,
            seeded: false,
        })
        .expect("put t_c");

    let owner_caller = Caller::Person { person: owner };
    assert!(world.thing_answer(&owner_caller, &c, &t_a).is_some());
    world.set_origin_disabled("origin.acme", true);
    assert!(world.thing_answer(&owner_caller, &c, &t_a).is_none());
    assert!(world.effective_things(&owner_caller, &c).is_empty());
    world.set_origin_disabled("origin.acme", false);
    assert!(world.thing_answer(&owner_caller, &c, &t_a).is_some());

    // Override state & quiet kind switch + locked seed.
    let st = world.override_state(
        &owner_caller,
        &c,
        "acme.config",
        &["acme.config".to_owned()],
        OverridePermissions {
            r#move: true,
            hide: true,
        },
    );
    assert!(st.here);
    assert_eq!(st.in_effect.as_ref().map(|r| r.thing.as_str()), Some("cfg-c"));
    assert_eq!(st.after.as_ref().map(|r| r.thing.as_str()), Some("cfg-a"));
    // Hide t_a at c; unless locked seed, t_a disappears from c's effective things.
    world.set_switch(&c, &t_a, false).expect("hide t_a");
    assert!(world.thing_answer(&owner_caller, &c, &t_a).is_none());
    world.set_locked_seed("acme.config", Some(t_a.clone()));
    assert!(world.thing_answer(&owner_caller, &c, &t_a).is_some());
    world.set_locked_seed("acme.config", None);

    // Archival & restore: archiving workspace B hides its elevation, un-privatizing C succeeds while archived,
    // and restoring B brings the outside elevation back and re-closes C as Private!
    world
        .grant_elevation(
            GrantElevationArgs {
                at: b.clone(),
                party: Party::Agent { session: c.clone() },
                reason: "outside".to_owned(),
                granted_at_ms: 10,
                until_ms: 0,
            },
            10,
        )
        .expect("grant elev at b");
    assert_eq!(world.is_private(&c), Some(true));
    world.archive_workspace(&b).expect("archive b");
    assert!(world.workspace(&b).is_none());
    world.set_private(&c, false).expect("open c while b archived");
    assert_eq!(world.is_private(&c), Some(false));
    world.restore_workspace(&b).expect("restore b");
    assert!(world.workspace(&b).is_some());
    assert_eq!(
        world.is_private(&c),
        Some(true),
        "restoring archived outside elevation must re-close session Private"
    );
}
