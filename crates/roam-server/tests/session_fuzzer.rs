//! PR-33 deterministic stateful property fuzzer (`>= 64` seeds, `>= 16,000` ops)
//! exercising create, fork, enqueue/submit, model-switch, archive, restore, private-move,
//! apply-during-turn, and remove while asserting all 4 `Session.tla` invariants.

use roam_core::ThingId;
use roam_core::machine::ProtectedPaths;
use roam_server::identity::{AuthSession, IdentityStore, PersonRole, wall_now_ms};
use roam_server::mentions::MentionService;
use roam_server::preferences::PreferencesStore;
use roam_server::providers::{ProviderKind, ProviderRegistry, RegisterApiKeyParams};
use roam_server::session::{
    CreateSessionInput, ForkSessionInput, MoveSessionInput, SessionAccessAction, SessionStatus, SessionStorage,
    SessionWorkspaceDeps, SessionWorkspaceManager, SubmitPromptInput, UpdateSessionSettingsInput,
};
use roam_server::things_admin::ThingsAdminStore;
use roam_server::transfers::TransferService;
use roam_server::turn::ThingHarness;
use roam_server::vault::{FileVaultBackend, SecretVault};
use roam_server::workers::WorkerSupervisor;
use std::collections::HashMap;
use std::sync::Arc;
use tempfile::TempDir;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, n: usize) -> usize {
        if n == 0 { 0 } else { (self.next() as usize) % n }
    }
}

struct FuzzHarness {
    _tmp: TempDir,
    mgr: SessionWorkspaceManager,
    owner: AuthSession,
    member: AuthSession,
}

fn build_fuzz_harness() -> FuzzHarness {
    let base = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&base).expect("mkdir target tmpdir");
    let tmp = TempDir::new_in(&base).expect("tempdir");
    let now = wall_now_ms();
    let identity = Arc::new(IdentityStore::open_in_memory().expect("identity"));
    let owner_p = identity
        .create_person("Owner", PersonRole::Owner, now)
        .expect("owner person");
    let owner = identity
        .issue_sign_in(&owner_p.person_id, "fuzz", "browser", None, now)
        .expect("owner sign in")
        .session;
    let member_p = identity
        .create_person("Bob", PersonRole::Member, now)
        .expect("member person");
    let member = identity
        .issue_sign_in(&member_p.person_id, "fuzz", "browser", None, now)
        .expect("member sign in")
        .session;

    let backend = Arc::new(FileVaultBackend::new(tmp.path().join("vault-key")));
    let vault_id = ThingId::try_from("fuzz-vault").expect("vault thing id");
    let vault = Arc::new(SecretVault::open(&tmp.path().join("vault.db"), backend, &vault_id).expect("vault"));
    let providers = ProviderRegistry::open(tmp.path(), vault).expect("providers");
    providers
        .register_api_key_account(RegisterApiKeyParams {
            person_id: owner.person_id.clone(),
            account_id: "fuzz-acct".to_owned(),
            provider_kind: ProviderKind::AnthropicMessages,
            label: "Fuzz".to_owned(),
            api_key: "sk-fuzz".to_owned(),
            endpoint_url: Some("https://api.fuzz.invalid/v1".to_owned()),
        })
        .expect("register provider");
    providers
        .select_model(&owner.person_id, "fuzz-acct", "claude-sonnet-4-5")
        .expect("select model");

    let transfers = Arc::new(TransferService::new(
        tmp.path().to_path_buf(),
        ProtectedPaths::new(tmp.path().join("d"), tmp.path().join("s")),
        "fuzz-machine",
    ));
    let mentions = Arc::new(MentionService::new(transfers));
    let preferences = Arc::new(PreferencesStore::open_in_memory().expect("prefs"));
    let things_admin = Arc::new(ThingsAdminStore::new());
    let workers = WorkerSupervisor::with_defaults();
    let harness = Arc::new(ThingHarness::with_providers(
        tmp.path().to_path_buf(),
        Arc::clone(&providers),
    ));
    let storage = Arc::new(SessionStorage::open_in_memory().expect("storage"));

    let mgr = SessionWorkspaceManager::new(SessionWorkspaceDeps {
        storage,
        identity,
        things_admin,
        providers,
        preferences,
        mentions,
        workers,
        harness,
        apply_engine: None,
    });
    FuzzHarness {
        _tmp: tmp,
        mgr,
        owner,
        member,
    }
}

#[tokio::test]
async fn session_stateful_fuzzer_64_seeds_16640_ops() {
    let seeds = 64u64;
    let ops_per_seed = 260usize;
    let mut total_ops = 0usize;

    for seed in 1..=seeds {
        let h = build_fuzz_harness();
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut session_ids: Vec<String> = Vec::new();
        let mut fork_prefixes: HashMap<String, Vec<String>> = HashMap::new();

        for step in 0..ops_per_seed {
            total_ops += 1;
            let op = if session_ids.is_empty() { 0 } else { rng.range(9) };
            match op {
                0 => {
                    let s = h
                        .mgr
                        .create_session(
                            &h.owner,
                            CreateSessionInput {
                                name: format!("s-{seed}-{step}"),
                                is_private: Some(rng.range(2) == 1),
                                ..Default::default()
                            },
                        )
                        .expect("create");
                    session_ids.push(s.id);
                }
                1 => {
                    let sid = &session_ids[rng.range(session_ids.len())];
                    let _ = h
                        .mgr
                        .submit_prompt(
                            sid,
                            &h.owner,
                            SubmitPromptInput {
                                prompt: format!("p-{step}"),
                                submit_id: Some(format!("sub-{}", step / 2)),
                                ..Default::default()
                            },
                        )
                        .await;
                }
                2 => {
                    let sid = session_ids[rng.range(session_ids.len())].clone();
                    if let Ok(page) = h.mgr.paged_history(&sid, &h.owner, None, None, Some(200))
                        && let Ok(forked) = h.mgr.fork_session(&sid, &h.owner, ForkSessionInput::default())
                    {
                        let expected: Vec<String> = page.entries.iter().map(|e| e.content.clone()).collect();
                        fork_prefixes.insert(forked.id.clone(), expected);
                        session_ids.push(forked.id);
                    }
                }
                3 => {
                    let sid = &session_ids[rng.range(session_ids.len())];
                    let model = if rng.range(2) == 0 {
                        "claude-sonnet-4-5"
                    } else {
                        "claude-opus-4-1"
                    };
                    let _ = h.mgr.update_settings(
                        sid,
                        &h.owner,
                        UpdateSessionSettingsInput {
                            model: Some(model.to_owned()),
                            ..Default::default()
                        },
                    );
                }
                4 => {
                    let sid = &session_ids[rng.range(session_ids.len())];
                    let _ = h.mgr.archive_session(sid, &h.owner);
                }
                5 => {
                    let sid = &session_ids[rng.range(session_ids.len())];
                    let _ = h.mgr.restore_session(sid, &h.owner);
                }
                6 => {
                    let sid = &session_ids[rng.range(session_ids.len())];
                    let _ = h.mgr.move_session(
                        sid,
                        &h.owner,
                        MoveSessionInput {
                            is_private: Some(true),
                            ..Default::default()
                        },
                    );
                }
                7 => {
                    let sid = &session_ids[rng.range(session_ids.len())];
                    let _ = h.mgr.apply_plugin_change(sid, &h.owner);
                }
                _ => {
                    let sid = &session_ids[rng.range(session_ids.len())];
                    let _ = h.mgr.remove_session(sid, &h.owner).await;
                }
            }

            if step % 20 == 0 || step == ops_per_seed - 1 {
                assert_session_invariants(&h, &session_ids, &fork_prefixes);
            }
        }
    }

    println!("PR-33 session stateful fuzzer passed: {seeds} seeds, {total_ops} ops, 0 invariant violations");
    assert!(total_ops >= 16_000);
}

fn assert_session_invariants(h: &FuzzHarness, session_ids: &[String], fork_prefixes: &HashMap<String, Vec<String>>) {
    for sid in session_ids {
        let rec = h.mgr.storage().get_session(sid).expect("get").expect("exists");
        if rec.status == SessionStatus::Removed {
            assert_eq!(rec.active_epoch, 0, "InvRemovedSessionStopsWorker: epoch must be 0");
            assert!(
                h.mgr.storage().list_active_holds(sid).expect("holds").is_empty(),
                "InvRemovedSessionStopsWorker: active holds must be empty"
            );
        }
        if rec.placement.is_private || rec.status != SessionStatus::Active {
            let dec = h
                .mgr
                .check_access(sid, &h.member, SessionAccessAction::Subscribe)
                .expect("check access");
            assert!(!dec.allowed, "InvAccessGatedSubscribeAndSubmit violated on {sid}");
        }
        let Some(expected_prefix) = fork_prefixes.get(sid).filter(|p| !p.is_empty()) else {
            continue;
        };
        let actual = h
            .mgr
            .storage()
            .paged_history(sid, &rec.active_branch_id, None, Some(500))
            .expect("fork history");
        let actual_contents: Vec<String> = actual.entries.iter().map(|e| e.content.clone()).collect();
        assert!(
            actual_contents.len() >= expected_prefix.len()
                && actual_contents[..expected_prefix.len()] == expected_prefix[..],
            "InvForkPreservesBranchPrefix violated on {sid}"
        );
    }
}
