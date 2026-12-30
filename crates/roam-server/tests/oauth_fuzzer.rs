//! Offline deterministic stateful property fuzzer for PR-22 `OAuthReturnRegistry`.
//! Permutes concurrent attempts, reverse-order returns, wrong-origin callbacks, replays,
//! denials, cancellations, sign-in revocations, expirations, and shutdowns across
//! 64 seeds and 16,640 operations, asserting all 4 formal invariants on every step.

use roam_core::id::{SecretId, ThingId};
use roam_server::oauth::{
    CallbackOutcome, ExchangedCredential, OAUTH_CALLBACK_PATH, OAuthProviderConfig, OAuthReturnRegistry,
    RedirectAccepts, RoamOAuthError, StartAttemptParams, TokenExchangeRequest, TokenExchanger,
};
use roam_server::origin::{HostPolicy, SharedHostPolicy, SignInLinks};
use roam_server::vault::{FileVaultBackend, SecretVault};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use tempfile::TempDir;

const ORIGIN: &str = "http://127.0.0.1:4100";
const PERSONS: [&str; 3] = ["p1", "p2", "p3"];
const PROVIDERS: [&str; 3] = ["github", "google", "linear"];
const SIGN_INS: [&str; 3] = ["si1", "si2", "si3"];

struct DeterministicRng(u64);

impl DeterministicRng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xA076_1D64_78BD_642F)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, upper: usize) -> usize {
        usize::try_from(self.next_u64() % (upper as u64)).expect("usize")
    }
}

struct MockExchanger;

impl TokenExchanger for MockExchanger {
    fn exchange<'a>(
        &'a self,
        req: &'a TokenExchangeRequest,
    ) -> Pin<Box<dyn Future<Output = Result<ExchangedCredential, RoamOAuthError>> + Send + 'a>> {
        Box::pin(async move {
            if req.code.starts_with("deny_scope") {
                return Err(RoamOAuthError::ExchangeFailed("invalid_scope".to_owned()));
            }
            Ok(ExchangedCredential {
                access_token: format!("tok:{}:{}:{}", req.person_id, req.provider_id, req.attempt_id),
                refresh_token: None,
                token_type: "Bearer".to_owned(),
                scope: Some("read".to_owned()),
                expires_in: Some(3600),
                provider_id: req.provider_id.clone(),
            })
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ModelStatus {
    Pending,
    Completed,
    Cancelled,
    Expired,
    Denied,
}

struct ModelAttempt {
    attempt_id: String,
    state_token: String,
    person_id: String,
    provider_id: String,
    sign_in_id: String,
    expires_at_ms: u64,
    status: ModelStatus,
    terminal_transitions: u32,
    secret_ref_id: Option<String>,
}

impl ModelAttempt {
    fn mark_terminal(&mut self, status: ModelStatus) {
        assert_eq!(self.status, ModelStatus::Pending, "InvSingleTerminalState violated");
        self.status = status;
        self.terminal_transitions += 1;
        assert!(self.terminal_transitions <= 1, "InvSingleTerminalState violated");
    }
}

struct FuzzEnv {
    reg: Arc<OAuthReturnRegistry>,
    vault: Arc<SecretVault>,
    policy: SharedHostPolicy,
    model: BTreeMap<String, ModelAttempt>,
    revoked_sign_ins: BTreeSet<String>,
    clock: u64,
    redirect: String,
}

impl FuzzEnv {
    fn new(seed_dir: &Path) -> Self {
        fs::create_dir_all(seed_dir).expect("mkdir");
        let backend = Arc::new(FileVaultBackend::new(seed_dir));
        let vault = Arc::new(
            SecretVault::open_in_memory(backend, &ThingId::try_from("vlt_fuzz").expect("vid")).expect("vault"),
        );
        let policy = SharedHostPolicy::new(HostPolicy::new(), Arc::new(SignInLinks::new()));
        let reg = OAuthReturnRegistry::with_exchanger(Arc::clone(&vault), policy.clone(), Arc::new(MockExchanger));
        for prov in PROVIDERS {
            reg.register_provider(OAuthProviderConfig {
                provider_id: prov.to_owned(),
                authorize_url: format!("http://127.0.0.1:9/{prov}/auth"),
                token_url: format!("http://127.0.0.1:9/{prov}/token"),
                client_id: format!("cid-{prov}"),
                scopes: vec!["read".to_owned()],
                pkce_required: true,
                redirect_accepts: RedirectAccepts::Loopback { path: None },
            })
            .expect("register provider");
        }
        Self {
            reg,
            vault,
            policy,
            model: BTreeMap::new(),
            revoked_sign_ins: BTreeSet::new(),
            clock: 1_000,
            redirect: format!("{ORIGIN}{OAUTH_CALLBACK_PATH}"),
        }
    }

    fn expire_model(&mut self) -> usize {
        let mut purged = 0;
        for entry in self.model.values_mut() {
            if entry.status == ModelStatus::Pending && self.clock >= entry.expires_at_ms {
                entry.mark_terminal(ModelStatus::Expired);
                purged += 1;
            }
        }
        purged
    }

    fn assert_invariants(&self) {
        let expected_pending = self.model.values().filter(|e| e.status == ModelStatus::Pending).count();
        assert_eq!(self.reg.pending_count(self.clock), expected_pending);
        for entry in self.model.values() {
            assert!(entry.terminal_transitions <= 1, "InvSingleTerminalState");
            if entry.status != ModelStatus::Completed {
                assert!(entry.secret_ref_id.is_none(), "InvNoCredentialOnStaleOrDenied");
            }
            if entry.status == ModelStatus::Pending {
                assert!(self.clock < entry.expires_at_ms, "InvExpiredCleanedUp");
            }
        }
    }

    fn step_start(&mut self, rng: &mut DeterministicRng) {
        let p = PERSONS[rng.range(PERSONS.len())];
        let pr = PROVIDERS[rng.range(PROVIDERS.len())];
        let si = SIGN_INS[rng.range(SIGN_INS.len())];
        let ttl = 200 + (rng.next_u64() % 1_000);
        let res = self.reg.start_attempt(StartAttemptParams {
            person_id: p.to_owned(),
            provider_id: pr.to_owned(),
            sign_in_id: si.to_owned(),
            redirect_uri: self.redirect.clone(),
            admitted_origin: ORIGIN.to_owned(),
            ttl_ms: Some(ttl),
            now_ms: self.clock,
        });
        if self.revoked_sign_ins.contains(si) {
            assert!(matches!(res, Err(RoamOAuthError::SignInRevoked(_))));
            return;
        }
        self.expire_model();
        let started = res.expect("start attempt");
        self.model.insert(
            started.attempt_id.clone(),
            ModelAttempt {
                attempt_id: started.attempt_id,
                state_token: started.state,
                person_id: p.to_owned(),
                provider_id: pr.to_owned(),
                sign_in_id: si.to_owned(),
                expires_at_ms: started.expires_at_ms,
                status: ModelStatus::Pending,
                terminal_transitions: 0,
                secret_ref_id: None,
            },
        );
    }

    async fn step_callback(&mut self, id: &str, deny_scope: bool, op_idx: usize) {
        self.expire_model();
        let state_tok = self.model[id].state_token.clone();
        let code = if deny_scope {
            format!("deny_scope_{op_idx}")
        } else {
            format!("code_{op_idx}")
        };
        let out = self
            .reg
            .receive_callback(
                ORIGIN,
                OAUTH_CALLBACK_PATH,
                Some(&format!("code={code}&state={state_tok}")),
                self.clock,
            )
            .await;
        let entry = self.model.get_mut(id).expect("entry");
        match entry.status {
            ModelStatus::Pending if deny_scope => {
                let CallbackOutcome::Denied(snap) = out else {
                    panic!("expected Denied, got {out:?}");
                };
                assert!(snap.secret_ref_id.is_none());
                entry.mark_terminal(ModelStatus::Denied);
            }
            ModelStatus::Pending => {
                let CallbackOutcome::Completed(snap) = out else {
                    panic!("expected Completed, got {out:?}");
                };
                let sref = snap.secret_ref_id.expect("secret_ref_id");
                let tid = snap.credential_thing_id.expect("thing_id");
                let lease = self
                    .vault
                    .lease(
                        &ThingId::try_from(tid.as_str()).expect("tid"),
                        &SecretId::try_from(sref.as_str()).expect("sref"),
                    )
                    .expect("lease");
                let cred: ExchangedCredential = serde_json::from_slice(lease.expose()).expect("cred");
                assert_eq!(cred.provider_id, entry.provider_id);
                assert_eq!(
                    cred.access_token,
                    format!("tok:{}:{}:{}", entry.person_id, entry.provider_id, entry.attempt_id)
                );
                entry.secret_ref_id = Some(sref);
                entry.mark_terminal(ModelStatus::Completed);
            }
            ModelStatus::Expired => assert!(matches!(out, CallbackOutcome::Expired { .. })),
            _ => assert!(matches!(out, CallbackOutcome::Replay { status: 409, .. })),
        }
    }

    async fn step_deny_callback(&mut self, id: &str) {
        self.expire_model();
        let state_tok = self.model[id].state_token.clone();
        let out = self
            .reg
            .receive_callback(
                ORIGIN,
                OAUTH_CALLBACK_PATH,
                Some(&format!("error=access_denied&state={state_tok}")),
                self.clock,
            )
            .await;
        let entry = self.model.get_mut(id).expect("entry");
        match entry.status {
            ModelStatus::Pending => {
                let CallbackOutcome::Denied(snap) = out else {
                    panic!("expected Denied, got {out:?}");
                };
                assert!(snap.secret_ref_id.is_none());
                entry.mark_terminal(ModelStatus::Denied);
            }
            ModelStatus::Expired => assert!(matches!(out, CallbackOutcome::Expired { .. })),
            _ => assert!(matches!(out, CallbackOutcome::Replay { status: 409, .. })),
        }
    }

    fn step_revoke(&mut self, si: &str) {
        let _ = self.policy.revoke_sign_in(si);
        self.revoked_sign_ins.insert(si.to_owned());
        for entry in self.model.values_mut() {
            if entry.sign_in_id == si && entry.status == ModelStatus::Pending {
                entry.mark_terminal(ModelStatus::Cancelled);
            }
        }
    }

    fn step_shutdown(&mut self) {
        let _ = self.reg.shutdown();
        for entry in self.model.values_mut() {
            if entry.status == ModelStatus::Pending {
                entry.mark_terminal(ModelStatus::Cancelled);
            }
        }
    }

    fn step_cancel(&mut self, id: &str, caller: &str) {
        self.expire_model();
        let res = self.reg.cancel_attempt(id, caller, false, self.clock);
        let entry = self.model.get_mut(id).expect("entry");
        if caller != entry.person_id {
            assert!(matches!(res, Err(RoamOAuthError::Forbidden(_))));
        } else if entry.status == ModelStatus::Pending {
            let snap = res.expect("cancel ok");
            assert_eq!(snap.status, "cancelled");
            assert!(snap.secret_ref_id.is_none());
            entry.mark_terminal(ModelStatus::Cancelled);
        } else {
            assert!(matches!(res, Err(RoamOAuthError::AlreadyTerminal { .. })));
        }
    }
}

#[tokio::test]
async fn oauth_stateful_fuzzer_64_seeds_16640_ops() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 260;

    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let mut total_ops: usize = 0;

    for seed in 0..SEEDS {
        let mut rng = DeterministicRng::new(seed + 1);
        let mut env = FuzzEnv::new(&tmp.path().join(format!("seed_{seed}")));

        for _ in 0..OPS_PER_SEED {
            total_ops += 1;
            let op = rng.range(100);
            let ids: Vec<String> = env.model.keys().cloned().collect();

            if op < 28 || ids.is_empty() {
                env.step_start(&mut rng);
            } else if op < 50 {
                let id = ids[rng.range(ids.len())].clone();
                let deny_scope = rng.range(6) == 0;
                env.step_callback(&id, deny_scope, total_ops).await;
            } else if op < 60 {
                let id = &ids[rng.range(ids.len())];
                env.expire_model();
                let state_tok = env.model[id].state_token.clone();
                let out = env
                    .reg
                    .receive_callback(
                        "http://127.0.0.1:9999",
                        OAUTH_CALLBACK_PATH,
                        Some(&format!("code=evil&state={state_tok}")),
                        env.clock,
                    )
                    .await;
                assert!(matches!(out, CallbackOutcome::Invalid(_)));
            } else if op < 70 {
                let id = ids[rng.range(ids.len())].clone();
                env.step_deny_callback(&id).await;
            } else if op < 80 {
                let id = ids[rng.range(ids.len())].clone();
                let caller = PERSONS[rng.range(PERSONS.len())];
                env.step_cancel(&id, caller);
            } else if op < 90 {
                env.clock += 100 + (rng.next_u64() % 600);
                let purged = env.reg.purge_expired(env.clock);
                assert_eq!(purged, env.expire_model(), "InvExpiredCleanedUp mismatch");
            } else if op < 96 {
                env.step_revoke(SIGN_INS[rng.range(SIGN_INS.len())]);
            } else {
                env.step_shutdown();
            }

            env.assert_invariants();
        }
    }

    assert!(total_ops >= 16_000, "expected >= 16,000 fuzzer ops, ran {total_ops}");
    println!("OAUTH_FUZZER_OK seeds={SEEDS} ops={total_ops}");
}
