use roam_core::access::{
    AtLeast, CallerParties, PartyAtLeast, RoleRowView, Rung, TableTick, TickFor, WalkRows, WalkStep, reach_of,
    role_at as pure_role_at,
};
use roam_core::id::{PrincipalId, ThingId, WorkspaceId};
use roam_core::ports::access::Role;
use roam_core::world::{
    Caller, GroupId, KindDefinition, KindLevel, ManagedBy, Party, RoleSource, SystemRoleKind, WorldError, party_key,
};
use roam_data::things::{GrantElevationArgs, PutThingArgs, PutWorkspaceArgs, SetRoleArgs, ThingsWorld};
use std::collections::{HashMap, HashSet};

struct Lcg(u64);

impl Lcg {
    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0
    }

    fn range(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }
}

struct ShadowWalkRows {
    rows: HashMap<(String, String), RoleRowView>,
    elevs: HashSet<(String, String)>,
}

impl WalkRows for ShadowWalkRows {
    fn row(&self, at: &str, party_key: &str) -> Option<RoleRowView> {
        self.rows.get(&(at.to_owned(), party_key.to_owned())).cloned()
    }

    fn elevated(&self, at: &str, party_key: &str) -> bool {
        self.elevs.contains(&(at.to_owned(), party_key.to_owned()))
    }
}

/// Deterministic stateful property fuzzer: 60 seeds x 250 ops = 15,000 ops verifying every access invariant.
pub fn run_things_access_property_fuzzer() {
    let roles_pool = [Role::None, Role::Viewer, Role::Participant, Role::Editor, Role::Admin];
    let mut total_ops = 0usize;

    for seed in 1u64..=60 {
        let mut rng = Lcg(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let world = ThingsWorld::open_in_memory().expect("world");

        let mut ticks = vec![
            TableTick {
                name: "read".to_owned(),
                tick_for: TickFor::Both,
                at_least: reach_of(Some(&AtLeast::Shared(PartyAtLeast::Rung(Rung::Viewer)))),
                here: false,
                gives: Vec::new(),
            },
            TableTick {
                name: "write".to_owned(),
                tick_for: TickFor::Both,
                at_least: reach_of(Some(&AtLeast::Shared(PartyAtLeast::Rung(Rung::Participant)))),
                here: false,
                gives: vec!["read".to_owned()],
            },
            TableTick {
                name: "config".to_owned(),
                tick_for: TickFor::Both,
                at_least: reach_of(Some(&AtLeast::Shared(PartyAtLeast::Rung(Rung::Editor)))),
                here: false,
                gives: vec!["write".to_owned()],
            },
        ];
        let mut mod_reach = reach_of(None);
        mod_reach.people.roles.push("fuzz.mod".to_owned());
        mod_reach.agents.roles.push("fuzz.mod".to_owned());
        ticks.push(TableTick {
            name: "moderate".to_owned(),
            tick_for: TickFor::Both,
            at_least: mod_reach,
            here: false,
            gives: Vec::new(),
        });
        let mut def = KindDefinition::build("fuzz.note", 1, KindLevel::Thing, &ticks).expect("kind");
        def.plugin_roles.push(roam_core::access::RoleValue {
            name: "fuzz.mod".to_owned(),
            label: "Mod".to_owned(),
        });
        world.register_kind(def).expect("reg kind");

        let ws_ids: Vec<WorkspaceId> = ["pi", "p1", "p2", "s1", "s2"]
            .into_iter()
            .map(|s| WorkspaceId::try_from(s).expect("ws"))
            .collect();
        let sessions = [ws_ids[3].clone(), ws_ids[4].clone()];
        let alice = PrincipalId::try_from("person:alice").expect("alice");
        let bob = PrincipalId::try_from("person:bob").expect("bob");
        let g1 = GroupId::try_from("g1").expect("g1");
        let g2 = GroupId::try_from("g2").expect("g2");

        world.put_person(alice.clone(), "Alice", false).expect("alice");
        world.put_person(bob.clone(), "Bob", false).expect("bob");
        world.put_group(g1.clone(), "G1", ManagedBy::People).expect("g1");
        world.put_group(g2.clone(), "G2", ManagedBy::People).expect("g2");
        world.add_group_member(&g1, &alice).expect("m1");
        world.add_group_member(&g2, &alice).expect("m2");

        let mut parents: HashMap<String, Option<String>> = HashMap::new();
        let initial_tree = [
            (&ws_ids[0], None, false),
            (&ws_ids[1], Some(&ws_ids[0]), false),
            (&ws_ids[2], Some(&ws_ids[0]), false),
            (&ws_ids[3], Some(&ws_ids[1]), true),
            (&ws_ids[4], Some(&ws_ids[2]), true),
        ];
        for (ws, parent, is_sess) in initial_tree {
            world
                .put_workspace(PutWorkspaceArgs {
                    workspace: ws.clone(),
                    parent: parent.cloned(),
                    name: ws.as_str().to_owned(),
                    kind: "workspace".to_owned(),
                    is_session: is_sess,
                    private: false,
                    shows_things: true,
                    opens_with: None,
                    origin: None,
                })
                .expect("put ws");
            parents.insert(ws.as_str().to_owned(), parent.map(|p| p.as_str().to_owned()));
        }

        let things: Vec<ThingId> = ["t0", "t1", "t2", "t3"]
            .into_iter()
            .map(|s| ThingId::try_from(s).expect("thing"))
            .collect();
        let mut thing_home: HashMap<String, String> = HashMap::new();
        for (idx, t) in things.iter().enumerate() {
            let home = &ws_ids[idx % 4];
            world
                .put_thing(PutThingArgs {
                    thing: t.clone(),
                    workspace: home.clone(),
                    kind: "fuzz.note".to_owned(),
                    name: t.as_str().to_owned(),
                    fixed: false,
                    origin: None,
                    seeded: false,
                })
                .expect("put thing");
            thing_home.insert(t.as_str().to_owned(), home.as_str().to_owned());
        }

        let parties_pool = [
            Party::Person { person: alice.clone() },
            Party::Person { person: bob },
            Party::Group { group: g1.clone() },
            Party::Group { group: g2.clone() },
            Party::Agent {
                session: sessions[0].clone(),
            },
            Party::Agent {
                session: sessions[1].clone(),
            },
        ];

        let mut shadow_rows: HashMap<(String, String), RoleRowView> = HashMap::new();
        let mut shadow_elevs: HashSet<(String, String)> = HashSet::new();
        for s in &sessions {
            shadow_rows.insert(
                (s.as_str().to_owned(), party_key(&Party::Agent { session: s.clone() })),
                RoleRowView {
                    role: Role::Editor,
                    extras: Vec::new(),
                },
            );
        }

        let mut now_ms = 1_000i64;
        for _step in 0..250 {
            total_ops += 1;
            now_ms += 100;
            let op = rng.range(8);
            match op {
                0 => {
                    // Grant or update role row on workspace or thing.
                    let on_thing = rng.range(3) == 0;
                    let at = if on_thing {
                        things[rng.range(things.len())].as_str().to_owned()
                    } else {
                        ws_ids[rng.range(ws_ids.len())].as_str().to_owned()
                    };
                    let party = parties_pool[rng.range(parties_pool.len())].clone();
                    let role = roles_pool[rng.range(roles_pool.len())];
                    let extras = if rng.range(4) == 0 {
                        vec!["fuzz.mod".to_owned()]
                    } else {
                        Vec::new()
                    };
                    let pkey = party_key(&party);
                    if world
                        .set_role(SetRoleArgs {
                            at: at.clone(),
                            party,
                            role,
                            extras: extras.clone(),
                            source: RoleSource::System {
                                as_role: SystemRoleKind::Maker,
                            },
                        })
                        .is_ok()
                    {
                        shadow_rows.insert((at, pkey), RoleRowView { role, extras });
                    }
                }
                1 => {
                    // Remove role row.
                    let on_thing = rng.range(3) == 0;
                    let at = if on_thing {
                        things[rng.range(things.len())].as_str().to_owned()
                    } else {
                        ws_ids[rng.range(ws_ids.len())].as_str().to_owned()
                    };
                    let party = parties_pool[rng.range(parties_pool.len())].clone();
                    let pkey = party_key(&party);
                    if world.remove_role(&at, &party).is_ok() {
                        shadow_rows.remove(&(at, pkey));
                    }
                }
                2 => {
                    // Grant elevation with optional expiry.
                    let ws = ws_ids[rng.range(ws_ids.len())].clone();
                    let party = parties_pool[rng.range(parties_pool.len())].clone();
                    let until_ms = if rng.range(2) == 0 { 0 } else { now_ms + 250 };
                    let pkey = party_key(&party);
                    if world
                        .grant_elevation(
                            GrantElevationArgs {
                                at: ws.clone(),
                                party,
                                reason: "fuzz".to_owned(),
                                granted_at_ms: now_ms,
                                until_ms,
                            },
                            now_ms,
                        )
                        .is_ok()
                    {
                        shadow_elevs.insert((ws.as_str().to_owned(), pkey));
                    }
                }
                3 => {
                    // Revoke elevation.
                    let ws = ws_ids[rng.range(ws_ids.len())].clone();
                    let party = parties_pool[rng.range(parties_pool.len())].clone();
                    let pkey = party_key(&party);
                    if world.revoke_elevation(&ws, &party, None).is_ok() {
                        shadow_elevs.remove(&(ws.as_str().to_owned(), pkey));
                    }
                }
                4 => {
                    let ended = world.expire_elevations(now_ms).expect("expire");
                    for rec in ended {
                        shadow_elevs.remove(&(rec.at.as_str().to_owned(), rec.party_key));
                    }
                }
                5 => {
                    // Toggle private (testing openRefusal).
                    let ws = ws_ids[rng.range(ws_ids.len())].clone();
                    let want = rng.range(2) == 0;
                    let res = world.set_private(&ws, want);
                    if !want {
                        let agent_key = party_key(&Party::Agent { session: ws.clone() });
                        let has_outside_elev = shadow_elevs
                            .iter()
                            .any(|(at, pk)| pk == &agent_key && at != ws.as_str());
                        let has_outside_role = shadow_rows.iter().any(|((at, pk), row)| {
                            if pk != &agent_key || row.role == Role::None || at == ws.as_str() {
                                return false;
                            }
                            thing_home.get(at).map(String::as_str) != Some(ws.as_str())
                        });
                        if has_outside_elev || has_outside_role {
                            assert!(
                                matches!(res, Err(WorldError::OpenRefusal { .. })),
                                "seed={seed}: openRefusal must reject opening {} with outside agent grant",
                                ws
                            );
                        } else {
                            assert!(
                                res.is_ok(),
                                "seed={seed}: opening {} without outside grant must succeed",
                                ws
                            );
                        }
                    }
                }
                6 => {
                    // Attempt reparent (must reject cycles and accept DAG moves).
                    let child = &ws_ids[1 + rng.range(ws_ids.len() - 1)];
                    let new_parent = &ws_ids[rng.range(ws_ids.len())];
                    let mut cur = Some(new_parent.as_str());
                    let mut creates_cycle = false;
                    while let Some(node) = cur {
                        if node == child.as_str() {
                            creates_cycle = true;
                            break;
                        }
                        cur = parents.get(node).and_then(Option::as_deref);
                    }
                    let res = world.reparent_workspace(child, new_parent);
                    if creates_cycle {
                        assert!(matches!(res, Err(WorldError::CycleDetected { .. })));
                    } else {
                        assert!(res.is_ok());
                        parents.insert(child.as_str().to_owned(), Some(new_parent.as_str().to_owned()));
                    }
                }
                _ => {
                    // Move a thing to another workspace (may trigger closeOutside!).
                    let t = &things[rng.range(things.len())];
                    let dst = &ws_ids[rng.range(ws_ids.len())];
                    world.move_thing(t, dst).expect("move thing");
                    thing_home.insert(t.as_str().to_owned(), dst.as_str().to_owned());
                }
            }

            // INVARIANT 1: closeOutside atomicity — any session with outside agent elevation or role is Private.
            for sess in &sessions {
                let agent_key = party_key(&Party::Agent { session: sess.clone() });
                let outside_elev = shadow_elevs
                    .iter()
                    .any(|(at, pk)| pk == &agent_key && at != sess.as_str());
                let outside_role = shadow_rows.iter().any(|((at, pk), row)| {
                    if pk != &agent_key || row.role == Role::None || at == sess.as_str() {
                        return false;
                    }
                    thing_home.get(at).map(String::as_str) != Some(sess.as_str())
                });
                if outside_elev || outside_role {
                    assert_eq!(
                        world.is_private(sess),
                        Some(true),
                        "seed={seed}: session {} MUST be Private while outside agent elevation/role exists",
                        sess
                    );
                }
            }

            // INVARIANT 2: Shadow differential check for role_at (Alice + Agent S1) AND elevation extras isolation.
            let shadow = ShadowWalkRows {
                rows: shadow_rows.clone(),
                elevs: shadow_elevs.clone(),
            };
            for ws in &ws_ids {
                let mut walk = Vec::new();
                let mut cur = Some(ws.as_str());
                let mut hops = 0usize;
                while let Some(at) = cur {
                    assert!(hops <= ws_ids.len(), "cycle detected in workspace graph!");
                    hops += 1;
                    let priv_flag = world
                        .is_private(&WorkspaceId::try_from(at).expect("ws"))
                        .unwrap_or(false);
                    walk.push(WalkStep {
                        at: at.to_owned(),
                        private: priv_flag,
                    });
                    cur = parents.get(at).and_then(Option::as_deref);
                }

                let alice_parties = CallerParties {
                    own: party_key(&Party::Person { person: alice.clone() }),
                    groups: vec![
                        party_key(&Party::Group { group: g1.clone() }),
                        party_key(&Party::Group { group: g2.clone() }),
                    ],
                };
                let got_alice = world.role_at(&Caller::Person { person: alice.clone() }, ws);
                let exp_alice = pure_role_at(&alice_parties, &walk, &shadow);
                assert_eq!(got_alice, exp_alice, "seed={seed}: Alice role_at drift at {ws}");
                if got_alice.role == Role::Admin {
                    assert!(got_alice.extras.is_empty(), "Admin/Elevation must grant zero extras");
                }

                let s1_agent_parties = CallerParties {
                    own: party_key(&Party::Agent {
                        session: sessions[0].clone(),
                    }),
                    groups: Vec::new(),
                };
                let got_agent = world.role_at(
                    &Caller::Agent {
                        session: sessions[0].clone(),
                    },
                    ws,
                );
                let exp_agent = pure_role_at(&s1_agent_parties, &walk, &shadow);
                assert_eq!(got_agent, exp_agent, "seed={seed}: Agent role_at drift at {ws}");
                if got_agent.role == Role::Admin {
                    assert!(
                        got_agent.extras.is_empty(),
                        "Agent Admin/Elevation must grant zero extras"
                    );
                }
            }

            // INVARIANT 3: SessionAgent ceiling on inherited things from above S1 when no outside grant exists.
            let s1 = &sessions[0];
            let s1_agent = Caller::Agent { session: s1.clone() };
            let s1_key = party_key(&Party::Agent { session: s1.clone() });
            let has_s1_outside_grant = shadow_elevs.iter().any(|(at, pk)| pk == &s1_key && at != s1.as_str())
                || shadow_rows.iter().any(|((at, pk), r)| {
                    pk == &s1_key
                        && r.role != Role::None
                        && at != s1.as_str()
                        && thing_home.get(at).map(String::as_str) != Some(s1.as_str())
                });
            if !has_s1_outside_grant {
                for t in &things {
                    if thing_home.get(t.as_str()).map(String::as_str) != Some(s1.as_str()) {
                        let ans = world.role_on(&s1_agent, s1, t);
                        assert!(
                            ans.role <= Role::Participant,
                            "seed={seed}: SessionAgent exceeded Participant ceiling ({:?}) on inherited thing {t}",
                            ans.role
                        );
                    }
                }
            }
        }
    }
    assert!(total_ops >= 15_000, "expected >= 15,000 fuzzer ops, ran {total_ops}");
}
