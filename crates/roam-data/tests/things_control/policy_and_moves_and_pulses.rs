use super::fixtures::{layer_input, setup_move_world};
use super::{put_thing, put_ws, register_standard_kinds, thing, ws};
use roam_core::policy_engine::{
    CompileOptions, Declaration, JudgedRow, KindEntry, LayerInput, LayerReadState, LockOutcome, LockedKeep, MakeCheck,
    MakeRule, MessageData, NOT_HELD_KEY, PolicyLayer, PolicyMatcher, RestrictingLayer, RunsState, ThingRuns,
    ValueFieldSchema, Writer, binds_server, compile_matcher, compile_policy, kept_refusal, lock_refusal, make_block,
    matches, row_block, run_block, same_kind_policy, url_parts, write_block,
};
use roam_core::ports::access::Role;
use roam_core::world::{Caller, KindDefinition, KindLevel, KindRestrict};
use roam_data::things::ThingsWorld;
use roam_data::things::moves::{
    ChoiceCount, DestinationRow, MoveError, MoveOffer, MoveOfferArgs, MoveOption, MoveOptionsRegistry, MoveService,
    MoveThingArgs, MoveWorkspaceArgs, PersonsRemovedRunner, may_go, takes_nothing,
};
use roam_data::things::policy::{LayerTaken, PolicyError, PolicyStore, PushWorkspaceLockArgs, WorkspacePolicyLocks};
use roam_data::things::pulses::{
    MovePulseSource, PulseChanges, PulseEvent, PulseHub, PulseObserver, PulseStore, PulsedOutcome, PulsedReader,
    WorkspaceLineChange,
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

struct VecObserver(Arc<Mutex<Vec<PulseEvent>>>);

impl PulseObserver for VecObserver {
    fn on_event(&mut self, event: PulseEvent) {
        self.0.lock().expect("observer lock").push(event);
    }
}

pub fn policy_compile_matchers_locks_and_workspace_dominance() {
    let url_m = compile_matcher(
        &PolicyMatcher::Url {
            url: "https://api.example.com/v1/".to_owned(),
        },
        "/home/bryan",
    )
    .expect("compile url matcher");
    let ok_url = "https://API.EXAMPLE.COM:443/v1/items";
    assert!(
        matches(
            &url_m,
            &ThingRuns::Url { url: ok_url.to_owned() },
            url_parts(ok_url).as_ref(),
        ),
        "URL matcher normalizes origin/default port and matches path segment prefix"
    );
    let bad_url = "https://api.example.com/v10/items";
    assert!(
        !matches(
            &url_m,
            &ThingRuns::Url {
                url: bad_url.to_owned()
            },
            url_parts(bad_url).as_ref(),
        ),
        "URL matcher enforces segment boundary"
    );

    let cmd_m = compile_matcher(
        &PolicyMatcher::Command {
            command: "git".to_owned(),
            args: Some(vec!["push".to_owned(), "origin".to_owned()]),
            folder: Some("/home/bryan/repo".to_owned()),
        },
        "/home/bryan",
    )
    .expect("compile command matcher");
    assert!(
        matches(
            &cmd_m,
            &ThingRuns::Command {
                command: "git".to_owned(),
                args: vec!["push".to_owned(), "origin".to_owned()],
                folder: Some("/home/bryan/repo/sub".to_owned()),
            },
            None,
        ),
        "command matcher matches exact args and folder subtree"
    );
    assert!(
        !matches(
            &cmd_m,
            &ThingRuns::Command {
                command: "git".to_owned(),
                args: vec!["pull".to_owned()],
                folder: Some("/home/bryan/repo".to_owned()),
            },
            None,
        ),
        "command matcher rejects mismatched arg prefix"
    );

    let folder_m = compile_matcher(
        &PolicyMatcher::Folder {
            folder: "/srv/secrets".to_owned(),
        },
        "/home/bryan",
    )
    .expect("compile folder matcher");
    assert!(
        !matches(
            &folder_m,
            &ThingRuns::Command {
                command: "cat".to_owned(),
                args: vec![],
                folder: Some("/srv/secrets2".to_owned()),
            },
            None,
        ),
        "folder matcher enforces strict path segment boundary"
    );

    let mut tool_kind = KindDefinition::build("acme.tool", 1, KindLevel::Thing, &[]).expect("tool");
    tool_kind.restrict = KindRestrict::Runs;
    tool_kind.implements = Some("acme.iface".to_owned());

    let mut bad_seeded = KindDefinition::build("acme.bad_seeded", 1, KindLevel::Thing, &[]).expect("bad seeded");
    bad_seeded.seeded = true;
    bad_seeded.restrict = KindRestrict::Runs;
    assert!(
        bad_seeded.facts().is_err(),
        "seeded kind declaring restrict is rejected"
    );

    let mut seeded_kind = KindDefinition::build("acme.seeded", 1, KindLevel::Thing, &[]).expect("seeded");
    seeded_kind.seeded = true;
    seeded_kind.values = Some(vec!["enabled".to_owned()]);
    seeded_kind.withholds = Some(Vec::new());
    let tool_facts = tool_kind.facts().expect("tool facts");
    let seeded_facts = seeded_kind.facts().expect("seeded facts");

    let mut pi_kinds = BTreeMap::new();
    pi_kinds.insert(
        "acme.tool".to_owned(),
        KindEntry {
            make: Some(MakeRule::None),
            deny: Some(vec![PolicyMatcher::Url {
                url: "https://example.com".to_owned(),
            }]),
            ..KindEntry::default()
        },
    );
    let mut org_kinds = BTreeMap::new();
    org_kinds.insert(
        "acme.iface".to_owned(),
        KindEntry {
            make: Some(MakeRule::Listed),
            ..KindEntry::default()
        },
    );
    org_kinds.insert(
        "acme.tool".to_owned(),
        KindEntry {
            make: Some(MakeRule::Kind),
            deny: Some(vec![PolicyMatcher::Url {
                url: "https://blocked.example.com".to_owned(),
            }]),
            ..KindEntry::default()
        },
    );
    let mut admin_kinds = BTreeMap::new();
    admin_kinds.insert(
        "acme.iface".to_owned(),
        KindEntry {
            make: Some(MakeRule::Listed),
            allow: Some(vec![PolicyMatcher::Url {
                url: "https://allowed.example.com".to_owned(),
            }]),
            ..KindEntry::default()
        },
    );
    admin_kinds.insert(
        "acme.seeded".to_owned(),
        KindEntry {
            make: Some(MakeRule::None),
            value: Some(BTreeMap::from([("enabled".to_owned(), json!(true))])),
            lock: Some(true),
            ..KindEntry::default()
        },
    );

    let opts = CompileOptions {
        generation: 1,
        home: "/home/bryan".to_owned(),
        unrestrictable: BTreeSet::new(),
        value_schemas: BTreeMap::from([(
            "acme.seeded".to_owned(),
            BTreeMap::from([("enabled".to_owned(), ValueFieldSchema::Bool)]),
        )]),
    };
    let compiled = compile_policy(
        &[
            layer_input(PolicyLayer::Pi, "pi.json", pi_kinds),
            layer_input(PolicyLayer::Organization, "org.json", org_kinds),
            layer_input(PolicyLayer::Admin, "admin.json", admin_kinds),
        ],
        opts.clone(),
    );

    let tool_pol = compiled.of(&tool_facts).expect("tool policy");
    assert_eq!(
        (tool_pol.make.rule, tool_pol.make.by),
        (MakeRule::Listed, Some(RestrictingLayer::Admin)),
        "Pi restrictions are ignored; Admin interface MakeRule::Listed beats Org MakeRule::Kind"
    );
    let seeded_pol = compiled.of(&seeded_facts).expect("seeded policy carries values/lock");
    assert_eq!(
        (seeded_pol.make.rule, seeded_pol.make.by),
        (MakeRule::Kind, None),
        "seeded kinds are never restricted even when admin lists make=none"
    );
    assert!(
        seeded_pol.allow.is_empty() && seeded_pol.deny.is_empty() && seeded_pol.invalid.is_none(),
        "seeded kinds take no allow/deny/invalid restrictions"
    );
    assert!(
        seeded_pol.lock.is_some() && seeded_pol.values.contains_key("enabled"),
        "seeded kinds still preserve configured values and lock"
    );

    let compiled_same = compile_policy(
        &[
            LayerInput {
                layer: PolicyLayer::Admin,
                label: "admin.json".to_owned(),
                kinds: BTreeMap::from([(
                    "acme.iface".to_owned(),
                    KindEntry {
                        make: Some(MakeRule::Listed),
                        allow: Some(vec![PolicyMatcher::Url {
                            url: "https://allowed.example.com".to_owned(),
                        }]),
                        ..KindEntry::default()
                    },
                )]),
                unreadable: None,
            },
            LayerInput {
                layer: PolicyLayer::Organization,
                label: "org.json".to_owned(),
                kinds: BTreeMap::from([(
                    "acme.tool".to_owned(),
                    KindEntry {
                        make: Some(MakeRule::Kind),
                        deny: Some(vec![PolicyMatcher::Url {
                            url: "https://blocked.example.com".to_owned(),
                        }]),
                        ..KindEntry::default()
                    },
                )]),
                unreadable: None,
            },
        ],
        CompileOptions {
            generation: 2,
            ..opts.clone()
        },
    );
    assert!(
        same_kind_policy(
            compiled.of(&tool_facts).as_ref(),
            compiled_same.of(&tool_facts).as_ref(),
        ),
        "same_kind_policy stays true when only shadowed or Pi entries change"
    );

    let unreadable = compile_policy(
        &[LayerInput {
            layer: PolicyLayer::Admin,
            label: "admin.json".to_owned(),
            kinds: BTreeMap::new(),
            unreadable: Some("permission denied".to_owned()),
        }],
        opts,
    );
    assert!(
        unreadable.of(&tool_facts).is_some_and(|p| p.invalid.is_some()),
        "unreadable restricting layer blocks every restrictable kind"
    );

    let world = ThingsWorld::open_in_memory().expect("open world");
    register_standard_kinds(&world);
    world.register_kind(tool_kind).expect("reg tool");
    world.register_kind(seeded_kind).expect("reg seeded");

    let mut pstore = PolicyStore::new(&world, "/home/bryan");
    pstore.set_value_schemas(
        "acme.seeded",
        BTreeMap::from([("enabled".to_owned(), ValueFieldSchema::Bool)]),
    );
    let seed_thing = thing("thing-seeded-1");
    let root = ws("ws-pol-root");
    let team = ws("ws-pol-team");
    let leaf_ws = ws("ws-pol-leaf");
    put_ws(&world, &root, None, "Root");
    put_ws(&world, &team, Some(&root), "Team");
    put_ws(&world, &leaf_ws, Some(&team), "Leaf");
    put_thing(&world, &seed_thing, &root, "acme.seeded", "Switch", false);

    let admin_layer = LayerTaken {
        input: LayerInput {
            layer: PolicyLayer::Admin,
            label: "admin.json".to_owned(),
            kinds: BTreeMap::from([
                (
                    "acme.seeded".to_owned(),
                    KindEntry {
                        value: Some(BTreeMap::from([("enabled".to_owned(), json!(true))])),
                        lock: Some(true),
                        ..KindEntry::default()
                    },
                ),
                (
                    "acme.tool".to_owned(),
                    KindEntry {
                        make: Some(MakeRule::Listed),
                        allow: Some(vec![PolicyMatcher::Url {
                            url: "https://allowed.example.com".to_owned(),
                        }]),
                        ..KindEntry::default()
                    },
                ),
            ]),
            unreadable: None,
        },
        state: LayerReadState::Read,
    };
    pstore
        .install_layers(vec![admin_layer.clone()], 1, 1_000)
        .expect("install gen 1")
        .expect("gen 1 installed");
    assert!(
        pstore.snapshot().expect("installed").gates.contains_key("acme.seeded"),
        "installing locked seeded kind creates a lock gate"
    );

    assert!(
        pstore
            .install_layers(vec![admin_layer], 1, 1_100)
            .expect("stale gen")
            .is_none(),
        "monotonic generation fence ignores generation <= installed"
    );

    let serial = pstore
        .lock_requests()
        .requests()
        .get("acme.seeded")
        .expect("seeded lock request")
        .serial;
    let bound_vals = BTreeMap::from([("enabled".to_owned(), json!(true))]);
    assert!(
        pstore
            .bind_lock("acme.seeded", serial, seed_thing.clone(), &bound_vals, 1_200)
            .is_some(),
        "bind_lock transitions gate into Applying"
    );
    let (stale_change, _) = pstore.settle_lock("acme.seeded", serial + 99, LockOutcome::Read(bound_vals.clone()));
    assert!(
        stale_change.is_none() && !pstore.snapshot().expect("installed").locked.contains_key("acme.seeded"),
        "serial fence ignores mismatched lock serial without locking"
    );

    let (mismatch_change, mismatch_taken) = pstore.settle_lock(
        "acme.seeded",
        serial,
        LockOutcome::Read(BTreeMap::from([("enabled".to_owned(), json!(false))])),
    );
    assert!(
        mismatch_taken && mismatch_change.is_some(),
        "mismatched read settles gate as failed/held closed"
    );
    let now_after_mismatch = pstore.snapshot().expect("installed");
    assert!(
        now_after_mismatch.gates.contains_key("acme.seeded") && !now_after_mismatch.locked.contains_key("acme.seeded"),
        "admin policy failed lock holds gate closed rather than releasing"
    );

    assert!(
        pstore
            .bind_lock("acme.seeded", serial, seed_thing.clone(), &bound_vals, 1_300)
            .is_some()
    );
    let (ok_change, ok_taken) = pstore.settle_lock("acme.seeded", serial, LockOutcome::Read(bound_vals));
    assert!(
        ok_taken && ok_change.is_some(),
        "verified read matching bound values locks kind"
    );

    let allowed_runs = ThingRuns::Url {
        url: "https://allowed.example.com/ok".to_owned(),
    };
    let evil_runs = ThingRuns::Url {
        url: "https://evil.example.com/x".to_owned(),
    };
    pstore.put_declaration(
        thing("thing-listed-1"),
        Declaration {
            layer: PolicyLayer::Admin,
            keeper: "keeper.test".to_owned(),
            file: "admin.json".to_owned(),
            runs: Some(allowed_runs.clone()),
        },
    );
    pstore.put_locked_keep(
        seed_thing.clone(),
        LockedKeep {
            kind: "acme.seeded".to_owned(),
            field: "enabled".to_owned(),
        },
    );
    pstore.resolve_again(1_400);
    let now = pstore.snapshot().expect("now");
    assert!(
        lock_refusal(now, "acme.seeded", &seed_thing, "enabled", &json!(true), &json!(false)).is_some(),
        "locked field write is refused"
    );
    assert!(
        kept_refusal(now, &seed_thing, false).is_some(),
        "locked true switch protects thing from removal"
    );
    let bad_thing = thing("thing-bad");
    assert!(
        make_block(
            now,
            &MakeCheck {
                facts: &tool_facts,
                thing: &bad_thing,
                runs: Some(&evil_runs),
                kept: None,
                is_server: false,
            },
        )
        .is_some(),
        "make_block refuses unlisted & disallowed URL under MakeRule::Listed + allow"
    );
    let bad_row = JudgedRow {
        thing: bad_thing,
        runs_state: RunsState::Set,
        runs: Some(evil_runs.clone()),
        kept_by: None,
        kept_file: None,
    };
    let blk = row_block(now, Some(&tool_facts), &bad_row).expect("row blocked");
    assert!(binds_server(&blk), "restriction blocks bind server code");
    assert!(write_block(now, &tool_facts, &bad_row, &evil_runs, &Writer::Person).is_some());
    assert!(run_block(None, Some(&allowed_runs), &allowed_runs).is_none());
    let vrep = pstore.values_report().expect("values report");
    assert!(!vrep.entries.is_empty(), "values report includes locked seeded field");
    assert_eq!(MessageData::things(NOT_HELD_KEY).key, NOT_HELD_KEY);

    let ws_locks = WorkspacePolicyLocks::new(&world);
    ws_locks
        .push_lock(&PushWorkspaceLockArgs {
            workspace: leaf_ws.clone(),
            key: "max_tokens".to_owned(),
            layer: PolicyLayer::Pi,
            value: json!(4096),
            locked: false,
            now_ms: 1_000,
            generation: 1,
        })
        .expect("leaf unlocked value");
    let cleared = ws_locks
        .push_lock(&PushWorkspaceLockArgs {
            workspace: root.clone(),
            key: "max_tokens".to_owned(),
            layer: PolicyLayer::Admin,
            value: json!(1024),
            locked: true,
            now_ms: 1_100,
            generation: 2,
        })
        .expect("root locked push propagates downward");
    assert_eq!(cleared, 1, "parent lock push clears dominated descendant override");

    assert!(
        matches!(
            ws_locks.push_lock(&PushWorkspaceLockArgs {
                workspace: team,
                key: "max_tokens".to_owned(),
                layer: PolicyLayer::Admin,
                value: json!(2048),
                locked: true,
                now_ms: 1_200,
                generation: 3,
            }),
            Err(PolicyError::ParentLockDominates { .. })
        ),
        "strict ancestor lock blocks descendant push"
    );
    let eff = ws_locks.effective_policy(&leaf_ws).expect("effective policy");
    assert_eq!(eff["max_tokens"].value, json!(1024));
    assert_eq!(eff["max_tokens"].decided_at, root);
    assert!(eff["max_tokens"].locked);
    assert!(
        matches!(
            ws_locks.release_lock(&root, "max_tokens", PolicyLayer::Organization),
            Err(PolicyError::WeakerLayer { .. })
        ),
        "weaker layer cannot release Admin lock"
    );
}

pub fn moves_preview_persons_removed_and_pulses_parity() {
    let super::fixtures::MoveFixture {
        world,
        owner,
        alice,
        bob,
        grouped,
        src,
        dst,
        moved,
        child,
        leaf,
        t_lost,
        t_fixed,
    } = setup_move_world();

    let mut svc = MoveService::new(&world);
    svc.mark_leaf_kind("test.leaf");
    svc.add_choice_provider(Arc::new(move |_ws, lost| {
        Ok(lost
            .iter()
            .map(|id| ChoiceCount {
                thing: id.clone(),
                what: MessageData::things("choice"),
                count: 2,
            })
            .collect())
    }));

    assert!(
        may_go(
            &moved,
            &src,
            &DestinationRow {
                workspace: dst.clone(),
                leaf: false,
                has_move: true,
            },
        ),
        "may_go allows non-leaf destination with Move other than parent and self"
    );
    assert!(
        !may_go(
            &moved,
            &src,
            &DestinationRow {
                workspace: leaf.clone(),
                leaf: true,
                has_move: true,
            },
        ),
        "may_go rejects leaf destination"
    );

    assert!(
        matches!(
            svc.move_workspace(&MoveWorkspaceArgs {
                parent: src.clone(),
                workspace: moved.clone(),
                to: child,
                caller: Caller::Server,
            }),
            Err(MoveError::MoveIntoSelfOrDescendant { .. })
        ),
        "cycle move into descendant must fail"
    );
    assert!(
        matches!(
            svc.move_workspace(&MoveWorkspaceArgs {
                parent: src.clone(),
                workspace: moved.clone(),
                to: leaf,
                caller: Caller::Server,
            }),
            Err(MoveError::LeafHoldsNoWorkspaces { .. })
        ),
        "move into leaf workspace must fail"
    );

    let preview = svc
        .preview_move_workspace(&MoveWorkspaceArgs {
            parent: src.clone(),
            workspace: moved.clone(),
            to: dst.clone(),
            caller: Caller::Person { person: alice.clone() },
        })
        .expect("preview move");
    assert!(!takes_nothing(&preview));
    assert_eq!(
        preview.things.iter().map(|t| t.thing.clone()).collect::<Vec<_>>(),
        vec![t_lost],
        "preview lists lost tool and omits override kind replaced at dst"
    );
    assert_eq!(
        preview
            .parties
            .iter()
            .map(|p| (p.party_key.as_str(), p.name.as_str()))
            .collect::<Vec<_>>(),
        vec![("person:bob", "Bob")],
        "preview names Bob with real display name, excludes owner and group-retained person"
    );
    assert_eq!(
        preview.group_uses.roles, 1,
        "outside workspace-managed group role counted"
    );
    assert_eq!(preview.choices.len(), 1, "stored choice provider counted lost thing");

    let mut opt_reg = MoveOptionsRegistry::new();
    let ran = Arc::new(Mutex::new(false));
    let ran_flag = Arc::clone(&ran);
    opt_reg.register(MoveOption {
        kinds: vec!["test.area".to_owned()],
        offer: Arc::new(move |_args| {
            let f = Arc::clone(&ran_flag);
            Ok(Some(MoveOffer {
                label: MessageData::things("update-links"),
                by_default: true,
                run: Box::new(move || {
                    *f.lock().expect("flag") = true;
                    Ok(())
                }),
            }))
        }),
    });
    let offers = opt_reg
        .offers_of(&MoveOfferArgs {
            workspace: moved.clone(),
            kind: "test.area".to_owned(),
            to: dst.clone(),
        })
        .expect("collect move offers");
    assert_eq!(offers.len(), 1);
    (offers.into_iter().next().expect("offer").run)().expect("run offer");
    assert!(*ran.lock().expect("flag"));

    let moved_uses = svc
        .move_workspace(&MoveWorkspaceArgs {
            parent: src,
            workspace: moved.clone(),
            to: dst.clone(),
            caller: Caller::Person { person: alice.clone() },
        })
        .expect("apply move");
    assert_eq!(
        moved_uses.roles, 1,
        "apply removes exact outside group uses predicted by preview"
    );
    assert_eq!(
        world.role_at(&Caller::Person { person: bob.clone() }, &moved).role,
        Role::None,
        "post-move Bob has Role::None matching preview"
    );
    assert_eq!(
        world.role_at(&Caller::Person { person: grouped }, &moved).role,
        Role::Viewer,
        "post-move grouped person keeps Viewer via dst group"
    );
    assert_eq!(
        world.role_at(&Caller::Person { person: owner }, &moved).role,
        Role::Admin,
        "owner remains Admin after move"
    );

    assert!(
        matches!(
            svc.move_thing(&MoveThingArgs {
                thing: t_fixed,
                from: moved.clone(),
                to: dst.clone(),
                caller: Caller::Server,
            }),
            Err(MoveError::FixedThingStays { .. })
        ),
        "fixed thing cannot move out of its workspace"
    );

    let mut runner = PersonsRemovedRunner::new();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let s1 = Arc::clone(&seen);
    runner.register(
        "step-a",
        Arc::new(move |people| {
            s1.lock().expect("seen").push(format!("v1:{}", people.len()));
            Err("transient".to_owned())
        }),
    );
    assert!(runner.run_step("step-a", std::slice::from_ref(&bob)).is_err());
    let s2 = Arc::clone(&seen);
    runner.register(
        "step-a",
        Arc::new(move |people| {
            s2.lock().expect("seen").push(format!("v2:{}", people.len()));
            Ok(())
        }),
    );
    runner
        .run_step("step-a", std::slice::from_ref(&bob))
        .expect("reloaded persons-removed step succeeds on retry");
    assert_eq!(*seen.lock().expect("seen"), vec!["v1:1", "v2:1"]);

    let pstore = PulseStore::new(&world);
    let p1 = pstore
        .record_pulse(&moved, "moved", alice.as_str(), &json!({ "to": dst.as_str() }), 1_000)
        .expect("pulse 1");
    let p2 = pstore
        .record_pulse(&moved, "note", alice.as_str(), &json!({ "n": 2 }), 1_100)
        .expect("pulse 2");
    assert!(p2.seq > p1.seq, "pulse sequence numbers are strictly monotonic");
    assert_eq!(pstore.unread_count(&bob, &moved).expect("unread"), 2);

    let wm1 = pstore.mark_read(&bob, &moved, p2.seq, 1_200).expect("mark p2");
    assert_eq!(wm1.last_read_seq, p2.seq);
    assert_eq!(pstore.unread_count(&bob, &moved).expect("unread 0"), 0);
    let wm2 = pstore.mark_read(&bob, &moved, p1.seq, 1_300).expect("mark lower p1");
    assert_eq!(wm2.last_read_seq, p2.seq, "read watermark never regresses on lower seq");

    let mut hub = PulseHub::new();
    let move_ev = Arc::new(Mutex::new(Vec::new()));
    let kind_ev = Arc::new(Mutex::new(Vec::new()));
    let mut direct_probe = VecObserver(Arc::new(Mutex::new(Vec::new())));
    direct_probe.on_event(PulseEvent::Closed("probe".to_owned()));
    assert_eq!(
        *direct_probe.0.lock().expect("probe"),
        vec![PulseEvent::Closed("probe".to_owned())]
    );
    let mid = hub.attach_move(
        MovePulseSource {
            workspace: moved,
            to: dst.clone(),
        },
        Box::new(VecObserver(Arc::clone(&move_ev))),
    );
    let kid = hub.attach_kind("test.area", Box::new(VecObserver(Arc::clone(&kind_ev))));
    hub.apply(
        &PulseChanges {
            lines: vec![WorkspaceLineChange {
                before_kind: None,
                after_kind: Some("test.area".to_owned()),
            }],
            workspaces: BTreeSet::from([dst]),
            ..PulseChanges::default()
        },
        |w| vec![w.clone()],
    );
    assert_eq!(*move_ev.lock().expect("mv"), vec![PulseEvent::Advance(1)]);
    assert_eq!(*kind_ev.lock().expect("kd"), vec![PulseEvent::Advance(1)]);
    assert!(hub.detach(mid) && hub.detach(kid) && hub.is_empty());

    let mut reader = PulsedReader::new();
    reader.on_pulse();
    assert_eq!(
        reader.finish_first(Ok(json!({ "v": 1 }))),
        Ok(None),
        "overtaken first read triggers reread instead of emitting stale value"
    );
    assert_eq!(
        reader.finish_first(Ok(json!({ "v": 2 }))),
        Ok(Some(json!({ "v": 2 }))),
        "unovertaken first read emits value"
    );
    assert!(reader.on_pulse() && reader.take_pending_read());
    assert_eq!(
        reader.finish_refresh(Ok(json!({ "v": 2 }))),
        (None, false),
        "identical refresh value is suppressed"
    );
    assert!(reader.on_pulse() && reader.take_pending_read());
    assert_eq!(
        reader.finish_refresh(Err("boom".to_owned())),
        (Some(PulsedOutcome::Failed("boom".to_owned())), false),
        "unovertaken failure emits error"
    );
    assert!(reader.on_pulse() && reader.take_pending_read());
    assert_eq!(
        reader.finish_refresh(Ok(json!({ "v": 2 }))),
        (Some(PulsedOutcome::Value(json!({ "v": 2 }))), false),
        "first value after failure emits even when equal to pre-failure value"
    );
    reader.detach();
    assert!(
        !reader.on_pulse() && !reader.take_pending_read(),
        "detached reader starts no new reads"
    );
}
