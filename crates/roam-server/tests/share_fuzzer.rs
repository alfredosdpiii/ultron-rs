use roam_server::identity::AuthSession;
use roam_server::things_admin::model::AddObjectInput;
use roam_server::{GrantTarget, IdentityStore, PersonRole, ShareRole, ThingsAdminError, ThingsAdminStore};

fn next_u64(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    *state
}

fn pick_role(rng: &mut u64) -> ShareRole {
    match next_u64(rng) % 3 {
        0 => ShareRole::None,
        1 => ShareRole::Viewer,
        _ => ShareRole::Editor,
    }
}

struct FuzzOracle {
    clock: u64,
    elevated_until: u64,
    direct_parent: ShareRole,
    direct_child: ShareRole,
    group_parent: ShareRole,
    in_group: bool,
    child_private: bool,
    dialog_open_ver: Option<u64>,
}

impl FuzzOracle {
    fn expected_child_role(&self) -> ShareRole {
        if self.child_private {
            return self.direct_child;
        }
        let parent_eff = if self.in_group {
            self.direct_parent.max_role(self.group_parent)
        } else {
            self.direct_parent
        };
        self.direct_child.max_role(parent_eff)
    }

    fn verify(&self, store: &ThingsAdminStore, alice: &AuthSession, seed: u64, step: u64) {
        let expected = self.expected_child_role();
        let detail = store.object_detail(alice, "child-roadmap");
        let share = store.share_state(alice, "child-roadmap", self.clock);
        if expected == ShareRole::None {
            assert!(
                matches!(detail, Err(ThingsAdminError::Forbidden(_))),
                "seed={seed} step={step}: revoked/private child must be forbidden"
            );
            assert!(matches!(share, Err(ThingsAdminError::Forbidden(_))));
            return;
        }
        let d = detail.unwrap();
        let s = share.unwrap();
        assert_eq!(d.object.effective_role, expected);
        assert_eq!(s.effective_role, expected);
        assert_eq!(s.visible_actions, expected.visible_actions());
        assert!(!s.visible_actions.contains(&"archive".to_owned()));
        assert!(!s.visible_actions.contains(&"share".to_owned()));
    }
}

fn run_seed(seed: u64) -> usize {
    let mut rng = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0x517c_c1b7_2722_0a95;
    let identity = IdentityStore::open_in_memory().unwrap();
    let owner = identity.ensure_owner("Owner", 1000).unwrap();
    let owner_sess = identity
        .issue_sign_in(&owner.person_id, "owner", "browser", None, 1000)
        .unwrap()
        .session;
    let alice = identity.create_person("Alice", PersonRole::Member, 1000).unwrap();
    let alice_sess = identity
        .issue_sign_in(&alice.person_id, "alice", "browser", None, 1000)
        .unwrap()
        .session;
    let store = ThingsAdminStore::new();
    let grp = store.create_group(&owner_sess, "Team", 1000).unwrap();

    let mut oracle = FuzzOracle {
        clock: 1000,
        elevated_until: 0,
        direct_parent: ShareRole::None,
        direct_child: ShareRole::None,
        group_parent: ShareRole::None,
        in_group: false,
        child_private: false,
        dialog_open_ver: None,
    };

    for step in 0..260u64 {
        oracle.clock += 200;
        let op = next_u64(&mut rng) % 10;
        match op {
            0 => {
                let role = pick_role(&mut rng);
                let _ = store.grant_role(
                    &owner_sess,
                    "root-workspace",
                    GrantTarget::Person {
                        id: alice.person_id.clone(),
                    },
                    role,
                    None,
                    oracle.clock,
                );
                oracle.direct_parent = role;
            }
            1 => {
                let role = pick_role(&mut rng);
                let _ = store.grant_role(
                    &owner_sess,
                    "child-roadmap",
                    GrantTarget::Person {
                        id: alice.person_id.clone(),
                    },
                    role,
                    None,
                    oracle.clock,
                );
                oracle.direct_child = role;
            }
            2 => {
                oracle.in_group = !oracle.in_group;
                store
                    .update_group_member(&owner_sess, &grp.id, &alice.person_id, oracle.in_group)
                    .unwrap();
            }
            3 => {
                let role = pick_role(&mut rng);
                let _ = store.grant_role(
                    &owner_sess,
                    "root-workspace",
                    GrantTarget::Group { id: grp.id.clone() },
                    role,
                    None,
                    oracle.clock,
                );
                oracle.group_parent = role;
            }
            4 => {
                let next_priv = !oracle.child_private;
                let res = store.set_private(&owner_sess, "child-roadmap", next_priv, None, oracle.clock);
                if oracle.clock < oracle.elevated_until {
                    assert!(res.is_ok());
                    oracle.child_private = next_priv;
                } else {
                    assert!(matches!(res, Err(ThingsAdminError::ElevationRequired(_))));
                }
            }
            5 => {
                store.grant_elevation(&owner_sess, Some(600), oracle.clock).unwrap();
                oracle.elevated_until = oracle.clock + 600;
            }
            6 => {
                oracle.dialog_open_ver = Some(store.snapshot(&owner_sess, false, oracle.clock).unwrap().access_version);
            }
            7 => {
                if let Some(open_ver) = oracle.dialog_open_ver.take() {
                    let cur_ver = store.snapshot(&owner_sess, false, oracle.clock).unwrap().access_version;
                    let name = format!("Item-{seed}-{step}");
                    let res = store.add_object(
                        &owner_sess,
                        AddObjectInput {
                            name: &name,
                            kind: "document",
                            parent_id: Some("root-workspace"),
                            is_private: false,
                            private_note: None,
                            expected_access_version: Some(open_ver),
                            now_ms: oracle.clock,
                        },
                    );
                    assert_eq!(res.is_ok(), open_ver == cur_ver);
                }
            }
            8 => {
                let _ = store.reorder_siblings(
                    &owner_sess,
                    Some("root-workspace"),
                    &["child-roadmap".to_owned()],
                    None,
                    oracle.clock,
                );
            }
            _ => {
                let _ = store.revoke_role(
                    &owner_sess,
                    "root-workspace",
                    GrantTarget::Person {
                        id: alice.person_id.clone(),
                    },
                    None,
                );
                oracle.direct_parent = ShareRole::None;
            }
        }
        oracle.verify(&store, &alice_sess, seed, step);
    }
    260
}

#[test]
fn share_stateful_fuzzer_64_seeds_16k_ops_holds_all_invariants() {
    let total_ops: usize = (1u64..=64).map(run_seed).sum();
    assert!(total_ops >= 16_000, "expected >= 16000 ops, ran {total_ops}");
}
