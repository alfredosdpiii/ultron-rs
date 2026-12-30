use super::{make_temp_dir, person, put_role, put_session, put_thing, put_ws, register_standard_kinds, thing, ws};
use roam_core::policy_engine::PolicyLayer;
use roam_core::ports::access::Role;
use roam_core::world::{Caller, Party, WorldError};
use roam_data::sqlite::SqliteOpenOptions;
use roam_data::things::ThingsWorld;
use roam_data::things::moves::{MoveService, MoveWorkspaceArgs, PersonsRemovedRunner};
use roam_data::things::policy::{PolicyError, PushWorkspaceLockArgs, WorkspacePolicyLocks};
use roam_data::things::pulses::PulseStore;
use roam_data::things::requests::{
    ASK_ELEVATION_TYPE, RaiseSessionArgs, RequestError, RequestOrigin, RequestOutcome, RequestStatus, RequestStore,
};
use serde_json::json;
use std::sync::{Arc, Mutex};

pub fn two_user_control_plane_loopback_integration() {
    let dir = make_temp_dir();
    let db_path = dir.path().join("loopback_control.sqlite");

    let alice = person("person:alice");
    let bob = person("person:bob");
    let carol = person("person:carol");
    let root = ws("ws-root");
    let parent = ws("ws-parent");
    let dest = ws("ws-dest");
    let child = ws("ws-child");
    let session = ws("ws-session");
    let tool_parent = thing("thing-parent-tool");

    let (elev_req_id, pulse_seq_2) = {
        let world = ThingsWorld::open(&db_path, SqliteOpenOptions::normal()).expect("open loopback sqlite");
        register_standard_kinds(&world);

        world.put_person(alice.clone(), "Alice", true).expect("put alice");
        world.put_person(bob.clone(), "Bob", false).expect("put bob");
        world.put_person(carol.clone(), "Carol", false).expect("put carol");

        put_ws(&world, &root, None, "Root");
        put_ws(&world, &parent, Some(&root), "Parent");
        put_ws(&world, &dest, Some(&root), "Dest");
        put_ws(&world, &child, Some(&parent), "Child");
        put_session(&world, &session, &parent, "Session");
        put_thing(&world, &tool_parent, &parent, "test.tool", "ParentTool", false);

        put_role(
            &world,
            parent.as_str(),
            Party::Person { person: bob.clone() },
            Role::Editor,
        );
        put_role(
            &world,
            parent.as_str(),
            Party::Person { person: carol.clone() },
            Role::Viewer,
        );
        assert_eq!(
            world.role_at(&Caller::Person { person: carol.clone() }, &session).role,
            Role::Viewer,
            "outside viewer Carol sees open session prior to elevation approval"
        );

        let req_store = RequestStore::new(&world);
        let receipt = req_store
            .raise_session(RaiseSessionArgs {
                session: session.clone(),
                workspace: Some(parent.clone()),
                request_type: ASK_ELEVATION_TYPE.to_owned(),
                input: json!({}),
                why: "Apply release cut".to_owned(),
                invocation: "loopback-elev-1".to_owned(),
                origin: RequestOrigin {
                    conversation: "conv-loopback".to_owned(),
                    tool_call: Some("call-1".to_owned()),
                    task: None,
                },
                to: None,
                lifetime_ms: Some(60_000),
                now_ms: 10_000,
            })
            .expect("submit session elevation request");
        assert_eq!(receipt.status, RequestStatus::Open);

        assert!(
            matches!(
                req_store.answer(
                    &receipt.request,
                    &bob,
                    json!({ "workspace": parent.as_str(), "until": 90_000 }),
                    10_500,
                ),
                Err(RequestError::NotGiven | RequestError::Forbidden(_))
            ),
            "Editor Bob cannot approve Admin elevation request"
        );

        let approved = req_store
            .answer(
                &receipt.request,
                &alice,
                json!({ "workspace": parent.as_str(), "until": 90_000 }),
                11_000,
            )
            .expect("Owner Alice approves elevation")
            .expect("elevation settled");
        assert!(matches!(approved, RequestOutcome::Resolved { .. }));
        assert_eq!(
            world.role_at(&Caller::Person { person: carol.clone() }, &session).role,
            Role::None,
            "atomic close_outside flips session Private and closes Carol immediately"
        );
        assert_eq!(
            world
                .role_at(
                    &Caller::Agent {
                        session: session.clone()
                    },
                    &parent
                )
                .role,
            Role::Admin,
            "session agents hold live Admin elevation at parent"
        );
        assert!(
            matches!(world.set_private(&session, false), Err(WorldError::OpenRefusal { .. })),
            "open_refusal prevents re-opening session while outside elevation is live"
        );

        let locks = WorkspacePolicyLocks::new(&world);
        locks
            .push_lock(&PushWorkspaceLockArgs {
                workspace: root.clone(),
                key: "allow_external_net".to_owned(),
                layer: PolicyLayer::Admin,
                value: json!(false),
                locked: true,
                now_ms: 12_000,
                generation: 1,
            })
            .expect("push root policy lock");
        assert!(
            matches!(
                locks.push_lock(&PushWorkspaceLockArgs {
                    workspace: child.clone(),
                    key: "allow_external_net".to_owned(),
                    layer: PolicyLayer::Organization,
                    value: json!(true),
                    locked: true,
                    now_ms: 12_100,
                    generation: 2,
                }),
                Err(PolicyError::ParentLockDominates { .. })
            ),
            "root policy lock dominates descendant override attempt"
        );

        let moves = MoveService::new(&world);
        let move_args = MoveWorkspaceArgs {
            parent,
            workspace: child.clone(),
            to: dest.clone(),
            caller: Caller::Person { person: alice.clone() },
        };
        let preview = moves.preview_move_workspace(&move_args).expect("preview child move");
        assert_eq!(
            preview.things.iter().map(|t| t.thing.clone()).collect::<Vec<_>>(),
            vec![tool_parent.clone()],
            "preview reports exact inherited tool lost by move"
        );
        let lost_names: Vec<(&str, &str)> = preview
            .parties
            .iter()
            .map(|p| (p.party_key.as_str(), p.name.as_str()))
            .collect();
        assert_eq!(
            lost_names,
            vec![
                ("agent:ws-session", "Session"),
                ("person:bob", "Bob"),
                ("person:carol", "Carol"),
            ],
            "preview reports exact lost parties (elevated session + persons) with display names"
        );

        moves.move_workspace(&move_args).expect("execute atomic child move");
        assert_eq!(
            world.role_at(&Caller::Person { person: bob.clone() }, &child).role,
            Role::None,
            "post-move Bob loses access to child"
        );
        assert_eq!(
            world.role_at(&Caller::Person { person: carol.clone() }, &child).role,
            Role::None,
            "post-move Carol loses access to child"
        );
        assert_eq!(
            world.role_at(&Caller::Person { person: alice.clone() }, &child).role,
            Role::Admin,
            "post-move Owner Alice retains Admin on child"
        );
        assert!(
            world
                .thing_answer(&Caller::Person { person: alice.clone() }, &child, &tool_parent)
                .is_none(),
            "post-move child no longer inherits parent tool"
        );

        let mut cleanup = PersonsRemovedRunner::new();
        let cleaned = Arc::new(Mutex::new(Vec::new()));
        let cleaned_ref = Arc::clone(&cleaned);
        cleanup.register(
            "revoke-sessions",
            Arc::new(move |removed| {
                cleaned_ref.lock().expect("cleaned").extend_from_slice(removed);
                Ok(())
            }),
        );
        cleanup
            .run_step("revoke-sessions", &[bob.clone(), carol.clone()])
            .expect("run persons-removed cleanup");
        assert_eq!(cleaned.lock().expect("cleaned").len(), 2);

        let pulses = PulseStore::new(&world);
        let p1 = pulses
            .record_pulse(
                &child,
                "workspace.moved",
                alice.as_str(),
                &json!({ "to": dest.as_str() }),
                13_000,
            )
            .expect("pulse 1");
        let p2 = pulses
            .record_pulse(
                &child,
                "policy.locked",
                alice.as_str(),
                &json!({ "key": "allow_external_net" }),
                13_100,
            )
            .expect("pulse 2");
        assert_eq!(pulses.unread_count(&alice, &child).expect("alice unread"), 2);
        assert_eq!(pulses.unread_count(&bob, &child).expect("bob unread"), 2);
        let wm_a = pulses.mark_read(&alice, &child, p2.seq, 13_200).expect("alice read p2");
        assert_eq!(wm_a.last_read_seq, p2.seq);
        let wm_a_stale = pulses
            .mark_read(&alice, &child, p1.seq, 13_300)
            .expect("alice stale read");
        assert_eq!(
            wm_a_stale.last_read_seq, p2.seq,
            "watermark stays monotonic on out-of-order read"
        );
        pulses.mark_read(&bob, &child, p1.seq, 13_400).expect("bob read p1");
        assert_eq!(pulses.unread_count(&alice, &child).expect("alice 0"), 0);
        assert_eq!(pulses.unread_count(&bob, &child).expect("bob 1"), 1);

        (receipt.request, p2.seq)
    };

    let reopened = ThingsWorld::open(&db_path, SqliteOpenOptions::normal()).expect("reopen loopback sqlite");
    register_standard_kinds(&reopened);
    let req_reopened = RequestStore::new(&reopened);
    let view = req_reopened
        .read_request(&elev_req_id)
        .expect("read reopened request")
        .expect("persisted request exists");
    assert!(
        matches!(view.outcome, Some(RequestOutcome::Resolved { .. })),
        "elevation settlement persists across reopen"
    );
    assert_eq!(
        reopened.role_at(&Caller::Person { person: carol }, &session).role,
        Role::None,
        "Private close_outside state persists across reopen"
    );
    let locks_reopened = WorkspacePolicyLocks::new(&reopened);
    let eff = locks_reopened
        .effective_policy(&child)
        .expect("effective policy after reopen");
    assert_eq!(eff["allow_external_net"].value, json!(false));
    assert_eq!(eff["allow_external_net"].decided_at, root);

    let pulses_reopened = PulseStore::new(&reopened);
    assert_eq!(
        pulses_reopened.watermark(&alice, &child).expect("alice wm"),
        pulse_seq_2
    );
    assert_eq!(pulses_reopened.unread_count(&alice, &child).expect("alice unread 0"), 0);
    assert_eq!(pulses_reopened.unread_count(&bob, &child).expect("bob unread 1"), 1);
}
