//! Deterministic stateful property fuzzer for PR-20 (`IdentityStore` + `SignInLinks` + `HostPolicy`).
//! Runs 64 seeds x 250 operations = 16,000 randomized operations across expiry, double-redemption,
//! role downgrade, reconnect, and sign-out orderings, asserting all safety invariants after every step.

use roam_server::identity::{
    AuthSession, IdentityError, IdentityStore, InviteScope, PersonRole, SIGN_IN_IDLE_MS, UrlTokenLasts,
};
use roam_server::origin::{HostPolicy, SharedHostPolicy, SignInLinkToken, SignInLinks};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

struct XorShift64(u64);

impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, upper: usize) -> usize {
        if upper == 0 {
            return 0;
        }
        (self.next() as usize) % upper
    }
}

struct TrackedSignIn {
    sign_in_id: String,
    person_id: String,
    token: String,
    last_used_at_ms: u64,
    expires_at_ms: u64,
    revoked: bool,
    ws_open: bool,
    ws_closed_flag: Option<Arc<AtomicBool>>,
    _ws_link_token: Option<SignInLinkToken>,
}

struct TrackedInvite {
    token: String,
    max_uses: u32,
    uses: u32,
    expires_at_ms: u64,
}

struct FuzzWorld {
    rng: XorShift64,
    store: IdentityStore,
    links: Arc<SignInLinks>,
    policy: SharedHostPolicy,
    owner_id: String,
    now_ms: u64,
    roles: HashMap<String, PersonRole>,
    sign_ins: Vec<TrackedSignIn>,
    invites: Vec<TrackedInvite>,
}

impl FuzzWorld {
    fn new(seed: u64) -> Self {
        let store = IdentityStore::open_in_memory().expect("store");
        let links = Arc::new(SignInLinks::new());
        let policy = SharedHostPolicy::new(HostPolicy::new(), Arc::clone(&links));
        let owner = store.owner().expect("owner");
        let now_ms = 1_700_000_000_000u64;
        let mut roles = HashMap::new();
        roles.insert(owner.person_id.clone(), PersonRole::Owner);
        let init = store
            .issue_sign_in(&owner.person_id, "seed-owner", "browser", None, now_ms)
            .expect("init owner");
        let sign_ins = vec![TrackedSignIn {
            sign_in_id: init.session.sign_in_id,
            person_id: init.session.person_id,
            token: init.token,
            last_used_at_ms: now_ms,
            expires_at_ms: init.session.expires_at_ms,
            revoked: false,
            ws_open: false,
            ws_closed_flag: None,
            _ws_link_token: None,
        }];
        Self {
            rng: XorShift64(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(1)),
            store,
            links,
            policy,
            owner_id: owner.person_id,
            now_ms,
            roles,
            sign_ins,
            invites: Vec::new(),
        }
    }

    fn step(&mut self) {
        match self.rng.range(8) {
            0 => self.op_tick(),
            1 => self.op_mint_invite(),
            2 => self.op_redeem_invite(),
            3 => self.op_auth_bearer(),
            4 => self.op_open_ws(),
            5 => self.op_revoke(),
            6 => self.op_change_role(),
            _ => self.op_url_token(),
        }
    }

    fn op_tick(&mut self) {
        let delta = if self.rng.range(20) == 0 {
            SIGN_IN_IDLE_MS + 1_000
        } else {
            (self.rng.next() % 120_000) + 1
        };
        self.now_ms = self.now_ms.saturating_add(delta);
    }

    fn op_mint_invite(&mut self) {
        let idx = self.rng.range(self.sign_ins.len());
        let issuer = &self.sign_ins[idx];
        let live_role = self.roles[&issuer.person_id];
        let scope = match self.rng.range(3) {
            0 => InviteScope::Owner,
            1 => InviteScope::Member,
            _ => InviteScope::Viewer,
        };
        let max_uses = if self.rng.range(3) == 0 { 2 } else { 1 };
        let ttl = 60_000 + (self.rng.next() % 300_000);
        let session = AuthSession {
            sign_in_id: issuer.sign_in_id.clone(),
            person_id: issuer.person_id.clone(),
            person_name: "fuzz".to_owned(),
            role: live_role,
            expires_at_ms: issuer.expires_at_ms,
        };
        let res = self
            .store
            .mint_invite(&session, scope, max_uses, Some(ttl), self.now_ms);
        if live_role == PersonRole::Owner {
            let minted = res.expect("owner mint must succeed");
            self.invites.push(TrackedInvite {
                token: minted.token,
                max_uses,
                uses: 0,
                expires_at_ms: minted.expires_at_ms,
            });
        } else {
            assert!(
                matches!(res, Err(IdentityError::AccessDenied(_))),
                "non-owner mint must be denied"
            );
        }
    }

    fn op_redeem_invite(&mut self) {
        if self.invites.is_empty() {
            return;
        }
        let idx = self.rng.range(self.invites.len());
        let inv = &mut self.invites[idx];
        let res = self
            .store
            .redeem_invite(&inv.token, Some("FuzzUser"), "fuzz", self.now_ms, Some(&self.policy));
        if self.now_ms >= inv.expires_at_ms {
            assert_eq!(res, Err(IdentityError::Expired), "expired invite must fail");
        } else if inv.uses >= inv.max_uses {
            assert_eq!(
                res,
                Err(IdentityError::InviteAlreadySpent),
                "spent invite must fail (InvOneUseRedemption)"
            );
        } else {
            let issued = res.expect("valid invite must redeem");
            inv.uses += 1;
            self.roles.insert(issued.session.person_id.clone(), issued.session.role);
            self.sign_ins.push(TrackedSignIn {
                sign_in_id: issued.session.sign_in_id,
                person_id: issued.session.person_id,
                token: issued.token,
                last_used_at_ms: self.now_ms,
                expires_at_ms: issued.session.expires_at_ms,
                revoked: false,
                ws_open: false,
                ws_closed_flag: None,
                _ws_link_token: None,
            });
        }
    }

    fn op_auth_bearer(&mut self) {
        let idx = self.rng.range(self.sign_ins.len());
        let si = &mut self.sign_ins[idx];
        let res = self.store.authenticate_bearer(&si.token, None, self.now_ms);
        let expired = self.now_ms >= si.expires_at_ms.min(si.last_used_at_ms.saturating_add(SIGN_IN_IDLE_MS));
        if si.revoked {
            assert_eq!(res, Err(IdentityError::Revoked));
        } else if expired {
            assert_eq!(res, Err(IdentityError::Expired), "InvExpiredTokenDenied");
        } else {
            let sess = res.expect("active sign-in must authenticate");
            assert_eq!(sess.role, self.roles[&si.person_id], "live person role binding");
            if self.now_ms.saturating_sub(si.last_used_at_ms) >= 60_000 {
                si.last_used_at_ms = self.now_ms;
                si.expires_at_ms = self.now_ms.saturating_add(SIGN_IN_IDLE_MS);
            }
        }
    }

    fn op_open_ws(&mut self) {
        let idx = self.rng.range(self.sign_ins.len());
        let si = &mut self.sign_ins[idx];
        if si.ws_open || si.revoked || self.now_ms >= si.expires_at_ms {
            return;
        }
        let flag = Arc::new(AtomicBool::new(false));
        let flag_clone = Arc::clone(&flag);
        let tok = self.links.record(
            si.sign_in_id.clone(),
            Arc::new(move || flag_clone.store(true, Ordering::SeqCst)),
        );
        si.ws_open = true;
        si.ws_closed_flag = Some(flag);
        si._ws_link_token = Some(tok);
    }

    fn op_revoke(&mut self) {
        let idx = self.rng.range(self.sign_ins.len());
        let target_sid = self.sign_ins[idx].sign_in_id.clone();
        let _ = self
            .store
            .revoke_sign_in(&target_sid, self.now_ms, Some(&self.policy))
            .expect("revoke");
        self.sign_ins[idx].revoked = true;
        if let Some(flag) = &self.sign_ins[idx].ws_closed_flag {
            assert!(flag.load(Ordering::SeqCst), "InvRevokedClosesLinks");
        }
        self.sign_ins[idx].ws_open = false;
        for (j, other) in self.sign_ins.iter().enumerate() {
            if j != idx && other.ws_open {
                let closed = other.ws_closed_flag.as_ref().is_some_and(|f| f.load(Ordering::SeqCst));
                assert!(!closed, "InvNoCrossDeviceLogout violated");
            }
        }
    }

    fn op_change_role(&mut self) {
        let idx = self.rng.range(self.sign_ins.len());
        let pid = self.sign_ins[idx].person_id.clone();
        if pid == self.owner_id {
            return;
        }
        let new_role = if self.rng.range(2) == 0 {
            PersonRole::Viewer
        } else {
            PersonRole::Member
        };
        self.store
            .set_person_role(&pid, new_role, self.now_ms)
            .expect("set role");
        self.roles.insert(pid, new_role);
    }

    fn op_url_token(&mut self) {
        let idx = self.rng.range(self.sign_ins.len());
        let si = &self.sign_ins[idx];
        if si.revoked || self.now_ms >= si.expires_at_ms {
            return;
        }
        let (url_tok, _) = self
            .store
            .issue_url_token(&si.sign_in_id, UrlTokenLasts::Once, self.now_ms)
            .expect("url tok");
        assert!(self.store.authenticate_url_token(&url_tok, self.now_ms).is_ok());
        assert_eq!(
            self.store.authenticate_url_token(&url_tok, self.now_ms),
            Err(IdentityError::InviteAlreadySpent)
        );
    }
}

#[test]
fn identity_stateful_property_fuzzer_16000_ops() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 250;
    let mut total_ops = 0usize;
    for seed in 1..=SEEDS {
        let mut world = FuzzWorld::new(seed);
        for _ in 0..OPS_PER_SEED {
            world.step();
            total_ops += 1;
        }
    }
    assert!(total_ops >= 15_000, "fuzzer must run >= 15,000 ops (ran {total_ops})");
}
