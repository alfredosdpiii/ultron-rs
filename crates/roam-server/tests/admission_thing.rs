use roam_core::access::{AtLeast, PartyAtLeast, Rung, TableTick, TickFor, reach_of};
use roam_core::id::{PrincipalId, ThingId, WorkspaceId};
use roam_core::ports::access::Role;
use roam_core::wire::{PartLimits, WireAddress};
use roam_core::world::{Caller, KindDefinition, KindLevel, Party, RoleSource, WorldError};
use roam_data::link::{WsConfig, accept_ws_stream};
use roam_data::reactor::{ChordReactor, ContractDeclaration, ReactorConfig};
use roam_data::sync::{ChordSyncClient, ClientEvent, HoldRequest};
use roam_data::things::{GrantElevationArgs, PutThingArgs, PutWorkspaceArgs, SetRoleArgs, ThingsWorld};
use roam_server::admission::{ThingAdmission, principal_map_for_caller};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn http_get_json(addr: SocketAddr, path: &str) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).await.expect("connect http fixture");
    let req = format!(
        "GET {path} HTTP/1.1
Host: 127.0.0.1
Connection: close

"
    );
    stream.write_all(req.as_bytes()).await.expect("write req");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read resp");
    let text = String::from_utf8_lossy(&buf);
    let (head, body) = text
        .split_once(
            "

",
        )
        .expect("http response split");
    let status: u16 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .expect("http status code");
    let json: Value = serde_json::from_str(body).expect("json body");
    (status, json)
}

fn make_config_kind() -> KindDefinition {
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
    ];
    KindDefinition::build("acme.config", 1, KindLevel::Thing, &ticks).expect("config kind")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_http_and_chord_ws_elevation_atomic_private_open_refusal_revoke_before_publish_and_agent_ceiling() {
    let world = Arc::new(ThingsWorld::open_in_memory().expect("open world"));
    world.register_kind(make_config_kind()).expect("register kind");

    let pi = WorkspaceId::try_from("pi").expect("pi");
    let proj = WorkspaceId::try_from("proj").expect("proj");
    let other_proj = WorkspaceId::try_from("other-proj").expect("other-proj");
    let sess = WorkspaceId::try_from("sess-1").expect("sess-1");

    let owner = PrincipalId::try_from("person:owner").expect("owner");
    let participant = PrincipalId::try_from("person:part").expect("part");
    world.put_person(owner.clone(), "Owner", true).expect("put owner");
    world
        .put_person(participant.clone(), "Participant", false)
        .expect("put part");

    for (ws, parent, is_session) in [
        (&pi, None, false),
        (&proj, Some(&pi), false),
        (&other_proj, Some(&pi), false),
        (&sess, Some(&proj), true),
    ] {
        world
            .put_workspace(PutWorkspaceArgs {
                workspace: ws.clone(),
                parent: parent.cloned(),
                name: ws.as_str().to_owned(),
                kind: if is_session { "session" } else { "workspace" }.to_owned(),
                is_session,
                private: false,
                shows_things: true,
                opens_with: None,
                origin: None,
            })
            .expect("put ws");
    }

    // Participant has Editor on `proj` (so they can read `sess-1` until `sess-1` becomes Private).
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
        .expect("set participant role");

    let cfg_proj = ThingId::try_from("cfg-proj").expect("cfg-proj");
    let cfg_sess = ThingId::try_from("cfg-sess").expect("cfg-sess");
    let cfg_other = ThingId::try_from("cfg-other").expect("cfg-other");
    for (thing, ws, name) in [
        (&cfg_proj, &proj, "Project Config"),
        (&cfg_sess, &sess, "Session Config"),
        (&cfg_other, &other_proj, "Other Project Config"),
    ] {
        world
            .put_thing(PutThingArgs {
                thing: thing.clone(),
                workspace: ws.clone(),
                kind: "acme.config".to_owned(),
                name: name.to_owned(),
                fixed: false,
                origin: None,
                seeded: false,
            })
            .expect("put thing");
    }

    let reactor = Arc::new(ChordReactor::new(ReactorConfig::standard()));
    let admission = ThingAdmission::new(Arc::clone(&world), Arc::clone(&reactor));

    let contract = ContractDeclaration::remote("acme.config", 1, json!({}))
        .with_state("payload", json!({ "type": "object" }), json!({ "v": "initial" }))
        .with_tick("read", vec!["payload".to_owned()])
        .with_tick("use", vec!["payload".to_owned()])
        .with_tick("configure", vec!["payload".to_owned()])
        .with_admission(admission.admission_hook());
    let fingerprint = contract.fingerprint();
    reactor.register_contract(contract);

    let http_fixture = admission.spawn_http_fixture().await.expect("spawn http fixture");
    let http_addr = http_fixture.addr();

    let ws_cfg = WsConfig::chord();
    let ws_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws");
    let ws_addr = ws_listener.local_addr().expect("ws local addr");
    let reactor_accept = Arc::clone(&reactor);
    let ws_cfg_accept = ws_cfg.clone();
    let accept_task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = ws_listener.accept().await else {
                break;
            };
            if let Ok(link) = accept_ws_stream(stream, &ws_cfg_accept).await {
                reactor_accept.spawn_session(link);
            }
        }
    });

    let owner_caller = Caller::Person { person: owner.clone() };
    let part_caller = Caller::Person {
        person: participant.clone(),
    };
    let agent_caller = Caller::Agent { session: sess.clone() };

    // 1. Live HTTP admission checks for SessionAgent ceiling before any elevation:
    //    - Editor inside own session (`configure` allowed on `cfg-sess`)
    //    - Capped at Participant on inherited config (`configure` denied, `use` allowed on `cfg-proj`)
    let (st_own, body_own) = http_get_json(
        http_addr,
        "/admit?caller=agent:sess-1&workspace=sess-1&thing=cfg-sess&tick=configure",
    )
    .await;
    assert_eq!(st_own, 200, "agent must configure inside own session: {body_own}");
    assert_eq!(body_own["role"], "editor");

    let (st_inh_cfg, body_inh_cfg) = http_get_json(
        http_addr,
        "/admit?caller=agent:sess-1&workspace=sess-1&thing=cfg-proj&tick=configure",
    )
    .await;
    assert_eq!(
        st_inh_cfg, 403,
        "agent must NOT configure inherited config above Participant: {body_inh_cfg}"
    );

    let (st_inh_use, body_inh_use) = http_get_json(
        http_addr,
        "/admit?caller=agent:sess-1&workspace=sess-1&thing=cfg-proj&tick=use",
    )
    .await;
    assert_eq!(
        st_inh_use, 200,
        "agent may use inherited config at Participant: {body_inh_use}"
    );
    assert_eq!(body_inh_use["role"], "participant");

    // 2. Connect live `/chord` WS views as Owner and Participant holding `cfg-sess` inside `sess-1`.
    let mut owner_ws = ChordSyncClient::connect_ws(
        ws_addr,
        &ws_cfg,
        "00000000-0000-4000-8000-000000000001",
        false,
        PartLimits::default(),
    )
    .await
    .expect("owner ws");
    let mut part_ws = ChordSyncClient::connect_ws(
        ws_addr,
        &ws_cfg,
        "00000000-0000-4000-8000-000000000002",
        false,
        PartLimits::default(),
    )
    .await
    .expect("part ws");

    let hold_params = json!({ "workspace": "sess-1", "thing": "cfg-sess" });
    owner_ws
        .send_hold_request(HoldRequest {
            hold_id: 1,
            type_name: "acme.config".to_owned(),
            version: 1,
            fingerprint: fingerprint.clone(),
            params: &hold_params,
            address: WireAddress {
                kind: "local".to_owned(),
                params: json!({}),
            },
            principal: Some(principal_map_for_caller(&owner_caller)),
        })
        .await
        .expect("owner hold");
    part_ws
        .send_hold_request(HoldRequest {
            hold_id: 2,
            type_name: "acme.config".to_owned(),
            version: 1,
            fingerprint: fingerprint.clone(),
            params: &hold_params,
            address: WireAddress {
                kind: "local".to_owned(),
                params: json!({}),
            },
            principal: Some(principal_map_for_caller(&part_caller)),
        })
        .await
        .expect("part hold");

    let ev_o = tokio::time::timeout(Duration::from_secs(3), owner_ws.next_event())
        .await
        .expect("owner bound timeout")
        .expect("owner bound err");
    assert!(matches!(ev_o, Some(ClientEvent::Bound { hold: 1, .. })));

    let ev_p = tokio::time::timeout(Duration::from_secs(3), part_ws.next_event())
        .await
        .expect("part bound timeout")
        .expect("part bound err");
    assert!(matches!(ev_p, Some(ClientEvent::Bound { hold: 2, .. })));

    // 3. Grant an outside elevation to `agent:sess-1` at `other-proj` (with expiry = 5_000):
    //    - MUST atomically mark `sess-1` Private in the same SQLite commit (`closeOutside`).
    //    - Participant's WS hold MUST receive `Gone` BEFORE any subsequent payload is published!
    let (commit, revoked_count) = admission
        .grant_elevation_and_sync(
            GrantElevationArgs {
                at: other_proj.clone(),
                party: Party::Agent { session: sess.clone() },
                reason: "inspect other project".to_owned(),
                granted_at_ms: 1_000,
                until_ms: 5_000,
            },
            1_000,
        )
        .await
        .expect("grant outside elevation");
    assert!(
        commit.closed_session_private,
        "outside elevation must flip sess-1 Private in same commit"
    );
    assert_eq!(
        revoked_count, 1,
        "participant hold on sess-1 must be revoked immediately"
    );

    // Live HTTP `/role` confirms `sess-1` is Private and Participant has role `none`.
    let (st_role, body_role) = http_get_json(http_addr, "/role?caller=person:part&workspace=sess-1").await;
    assert_eq!(st_role, 200);
    assert_eq!(body_role["private"], true);
    assert_eq!(body_role["role"], "none");

    // Publish new secret payload AFTER revocation barrier.
    admission
        .publish_thing_payload("acme.config", "payload", json!({ "v": "secret-after-private" }))
        .await;

    // Participant receives `Gone` (subscription removal) and NEVER receives `"secret-after-private"`.
    let part_next = tokio::time::timeout(Duration::from_secs(3), part_ws.next_event())
        .await
        .expect("part gone timeout")
        .expect("part gone err");
    assert!(
        matches!(part_next, Some(ClientEvent::Gone { hold: 2, .. })),
        "participant must receive Gone before any payload; got {part_next:?}"
    );
    let part_extra = tokio::time::timeout(Duration::from_millis(120), part_ws.next_event()).await;
    assert!(
        part_extra.is_err(),
        "participant must NOT receive any payload after Gone; got {part_extra:?}"
    );

    // Owner (Admin) remains subscribed and receives the published payload!
    let owner_next = tokio::time::timeout(Duration::from_secs(3), owner_ws.next_event())
        .await
        .expect("owner state timeout")
        .expect("owner state err");
    assert!(
        matches!(owner_next, Some(ClientEvent::State { hold: 1, .. })),
        "owner must receive State update; got {owner_next:?}"
    );
    assert_eq!(
        owner_ws.replica_value(1, 0),
        Some(&json!({ "v": "secret-after-private" }))
    );

    // 4. Attempting to un-privatize `sess-1` while outside elevation is active MUST be refused (`openRefusal`).
    let open_err = admission.set_private_and_sync(&sess, false).await;
    assert!(matches!(open_err, Err(WorldError::OpenRefusal { .. })));

    // 5. Connect a live `/chord` WS view as `SessionAgent` worker on `cfg-other` (admitted ONLY via elevation),
    //    then expire the elevation and verify `Gone` arrives BEFORE any subsequent payload!
    let mut agent_ws = ChordSyncClient::connect_ws(
        ws_addr,
        &ws_cfg,
        "00000000-0000-4000-8000-000000000003",
        false,
        PartLimits::default(),
    )
    .await
    .expect("agent ws");
    let other_params = json!({ "workspace": "other-proj", "thing": "cfg-other" });
    agent_ws
        .send_hold_request(HoldRequest {
            hold_id: 3,
            type_name: "acme.config".to_owned(),
            version: 1,
            fingerprint: fingerprint.clone(),
            params: &other_params,
            address: WireAddress {
                kind: "local".to_owned(),
                params: json!({}),
            },
            principal: Some(principal_map_for_caller(&agent_caller)),
        })
        .await
        .expect("agent hold on cfg-other");
    let ev_a = tokio::time::timeout(Duration::from_secs(3), agent_ws.next_event())
        .await
        .expect("agent bound timeout")
        .expect("agent bound err");
    assert!(matches!(ev_a, Some(ClientEvent::Bound { hold: 3, .. })));

    let (expired, revoked_after_expiry) = admission
        .expire_elevations_and_sync(5_000)
        .await
        .expect("expire elevations");
    assert_eq!(expired.len(), 1);
    assert_eq!(revoked_after_expiry, 1);

    admission
        .publish_thing_payload("acme.config", "payload", json!({ "v": "secret-after-expiry" }))
        .await;

    let agent_next = tokio::time::timeout(Duration::from_secs(3), agent_ws.next_event())
        .await
        .expect("agent gone timeout")
        .expect("agent gone err");
    assert!(
        matches!(agent_next, Some(ClientEvent::Gone { hold: 3, .. })),
        "agent must receive Gone on expiry before any further payload; got {agent_next:?}"
    );
    let agent_extra = tokio::time::timeout(Duration::from_millis(120), agent_ws.next_event()).await;
    assert!(
        agent_extra.is_err(),
        "agent must NOT receive post-expiry payload; got {agent_extra:?}"
    );

    // Un-privatizing `sess-1` now succeeds once the elevation has expired.
    admission
        .set_private_and_sync(&sess, false)
        .await
        .expect("open allowed after expiry");

    // 6. Explicit role row directly on `cfg-proj` uncapped for SessionAgent AND closes `sess-1` Private atomically!
    let sync = admission
        .set_role_and_sync(SetRoleArgs {
            at: cfg_proj.as_str().to_owned(),
            party: Party::Agent { session: sess.clone() },
            role: Role::Editor,
            extras: Vec::new(),
            source: RoleSource::Person { person: owner.clone() },
        })
        .await
        .expect("explicit role row on thing");
    assert!(sync.closed_session_private);
    let (st_exp, body_exp) = http_get_json(
        http_addr,
        "/admit?caller=agent:sess-1&workspace=sess-1&thing=cfg-proj&tick=configure",
    )
    .await;
    assert_eq!(st_exp, 200, "explicit row on thing must uncap SessionAgent: {body_exp}");
    assert_eq!(body_exp["role"], "editor");

    reactor.shutdown_all();
    accept_task.abort();
    http_fixture.shutdown();
}
