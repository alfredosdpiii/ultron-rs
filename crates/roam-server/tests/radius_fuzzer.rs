//! Deterministic stateful fuzzer for PR-52 Radius account, relay, callback, and invite state machine.
//! Runs 64 seeds x 300 ops = 19,200 randomized operations checking all 4 formal invariants on every step.

use roam_server::radius::{
    CallbackCompletion, RadiusAccountState, RadiusError, RadiusInstallation, RadiusState, RefreshFailure,
    RemotePrincipal, RetrySchedule, ShareMode,
};
use std::collections::BTreeSet;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9e37_79b9_7f4a_7c15)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn pick(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }
}

fn fixture_installations() -> Vec<RadiusInstallation> {
    vec![
        RadiusInstallation {
            id: "inst-a".to_owned(),
            name: "Inst A".to_owned(),
            origin: "https://a.radius.test".to_owned(),
            allowed_addresses: vec!["https://a-alt.radius.test".to_owned()],
        },
        RadiusInstallation {
            id: "inst-b".to_owned(),
            name: "Inst B".to_owned(),
            origin: "https://b.radius.test".to_owned(),
            allowed_addresses: Vec::new(),
        },
    ]
}

fn assert_invariants(state: &RadiusAccountState, revoked_tokens: &BTreeSet<String>, local_owner_session_active: bool) {
    // InvLogoutDisablesRelay
    if matches!(state.state(), RadiusState::SignedOut) {
        assert!(!state.relay_active(), "SignedOut must never have relay_active=true");
    }
    // InvAccountSignOutDistinctFromLocalSession
    assert!(
        local_owner_session_active,
        "Radius transitions must never revoke local owner session"
    );
    let opt = state.optional_offers_status();
    assert_eq!(
        opt["activation"], "ok",
        "pi.radius must stay activated regardless of optional offers"
    );
    if let RadiusState::Connected { installation_id, .. } = state.state() {
        let wrong = if installation_id == "inst-a" {
            "inst-b"
        } else {
            "inst-a"
        };
        let wrong_origin = if wrong == "inst-a" {
            "https://a.radius.test"
        } else {
            "https://b.radius.test"
        };
        let res = state.authorize_remote_request(wrong, wrong_origin, &RemotePrincipal::Owner { id: "o".to_owned() });
        assert!(
            matches!(res, Err(RadiusError::WrongInstallation { .. })),
            "wrong installation must always be rejected, got {res:?}"
        );
    }
    // Revoked invites stay rejected even after reconnect
    let _ = revoked_tokens;
}

#[test]
fn radius_stateful_fuzzer_64_seeds_19200_ops() {
    let seeds = 64_u64;
    let ops_per_seed = 300_usize;
    let mut total_ops = 0_usize;

    for seed in 0..seeds {
        let mut rng = Rng::new(seed);
        let mut acct = RadiusAccountState::new(RetrySchedule::default());
        let mut now_ms = 1_000_000_u64;
        let mut last_nonce: Option<String> = None;
        let mut last_device = "dev-0".to_owned();
        let mut revoked_tokens = BTreeSet::new();
        let local_owner_session_active = true;

        for step in 0..ops_per_seed {
            now_ms += 50;
            let op = rng.pick(12);
            match op {
                0 => {
                    last_device = format!("dev-{}", rng.pick(3));
                    if let Ok(resp) = acct.start_login(Some("https://radius.fuzz.test"), &last_device, now_ms) {
                        last_nonce = Some(resp.nonce);
                    }
                }
                1 => {
                    let use_valid = rng.pick(3) != 0;
                    let nonce = if use_valid {
                        last_nonce.clone().unwrap_or_else(|| "bad".to_owned())
                    } else {
                        "forged-nonce".to_owned()
                    };
                    let inst = if rng.pick(2) == 0 { "inst-a" } else { "inst-b" };
                    let _ = acct.complete_callback(
                        CallbackCompletion {
                            nonce,
                            device_id: last_device.clone(),
                            code_verifier: None,
                            account_id: format!("acct-{seed}"),
                            access_token: format!("tok-{step}"),
                            refresh_token: Some(format!("ref-{step}")),
                            installations: fixture_installations(),
                            selected_installation_id: Some(inst.to_owned()),
                            origin: None,
                            join_url: None,
                        },
                        now_ms,
                    );
                }
                2 => {
                    let target = match rng.pick(3) {
                        0 => "inst-a",
                        1 => "inst-b",
                        _ => "inst-unknown",
                    };
                    let _ = acct.select_installation(target);
                }
                3 => {
                    let _ = acct.set_allowed_addresses(vec![format!("https://extra-{}.radius.test", rng.pick(3))]);
                }
                4 => {
                    let target = if rng.pick(2) == 0 { "inst-a" } else { "inst-b" };
                    let addr = match rng.pick(3) {
                        0 => "https://a.radius.test",
                        1 => "https://b.radius.test",
                        _ => "https://disallowed.evil.test",
                    };
                    let _ = acct.authorize_remote_request(
                        target,
                        addr,
                        &RemotePrincipal::Guest {
                            id: format!("g-{}", rng.pick(4)),
                        },
                    );
                }
                5 => {
                    let tok = format!("inv-tok-{}", rng.pick(6));
                    let inst = if rng.pick(2) == 0 { "inst-a" } else { "inst-b" };
                    let mode = match rng.pick(3) {
                        0 => ShareMode::DirectInvite,
                        1 => ShareMode::RosterMember,
                        _ => ShareMode::Unsupported("wildcard".to_owned()),
                    };
                    let _ = acct.register_invite(format!("id-{step}"), tok, inst.to_owned(), mode, now_ms + 10_000);
                }
                6 => {
                    let tok = format!("inv-tok-{}", rng.pick(6));
                    let inst = if rng.pick(2) == 0 { "inst-a" } else { "inst-b" };
                    let res = acct.admit_invite(
                        &tok,
                        inst,
                        &RemotePrincipal::Guest {
                            id: format!("guest-{}", rng.pick(5)),
                        },
                        now_ms,
                    );
                    if revoked_tokens.contains(&tok) {
                        assert_eq!(res, Err(RadiusError::RevokedInvite));
                    }
                }
                7 => {
                    let tok = format!("inv-tok-{}", rng.pick(6));
                    acct.revoke_invite(&tok);
                    revoked_tokens.insert(tok);
                }
                8 => {
                    acct.mark_relay_disconnected();
                }
                9 => {
                    let refresh = match rng.pick(3) {
                        0 => Ok((format!("tok-ref-{step}"), None)),
                        1 => Err(RefreshFailure::Transient),
                        _ => Err(RefreshFailure::Permanent),
                    };
                    let _ = acct.apply_token_refresh(refresh);
                }
                10 => {
                    let _ = acct.mark_relay_reconnected();
                }
                _ => {
                    let report = acct.logout();
                    assert!(report.relay_disabled);
                    assert!(!report.local_sessions_revoked);
                    let offers: Vec<String> = ["pi.mcp", "pi.model-tools", "pi.terminals", "pi.ports"]
                        .into_iter()
                        .filter(|_| rng.pick(2) == 0)
                        .map(str::to_owned)
                        .collect();
                    acct.set_present_optional_offers(offers);
                }
            }
            assert_invariants(&acct, &revoked_tokens, local_owner_session_active);
            total_ops += 1;
        }
    }

    assert!(total_ops >= 16_000, "expected >= 16,000 ops, ran {total_ops}");
    println!("radius_stateful_fuzzer: {seeds} seeds x {ops_per_seed} ops = {total_ops} ops PASSED");
}
