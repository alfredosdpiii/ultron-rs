//! Deterministic stateful fuzzer for PR-47 scoped port forwards covering
//! 64 seeds and 16,384 operations across carrier loss, port reuse, grant/revoke,
//! visibility toggles, owner removal, and active stream/WS interleavings.

use roam_server::forward::{
    ActiveConnGuard, ForwardError, ForwardState, ForwardVisibility, LOCAL_CARRIER_ID, LocalLoopbackCarrier,
    OpenForwardRequest, PortCarrier, PortCarrierRegistry, PortForwardManager, sanitize_upstream_request_headers,
};
use roam_server::http::parser::ParsedHttpRequest;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

struct Rng64(u64);

impl Rng64 {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_add(0x9E37_79B9_7F4A_7C15))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }
}

fn anon_req() -> ParsedHttpRequest {
    ParsedHttpRequest {
        method: "GET".to_owned(),
        raw_target: "/".to_owned(),
        path: "/".to_owned(),
        query: None,
        version: "HTTP/1.1".to_owned(),
        headers: Vec::new(),
        body: Vec::new(),
        leftover: Vec::new(),
    }
}

struct SeedState {
    mgr: Arc<PortForwardManager>,
    local: Arc<LocalLoopbackCarrier>,
    known_ids: Vec<String>,
    active_conns: Vec<(String, u64, ActiveConnGuard)>,
    removed_owners: BTreeSet<String>,
}

fn step_op(state: &mut SeedState, rng: &mut Rng64) {
    let owners = ["owner-a", "owner-b", "owner-c"];
    let subjects = ["sub-1", "sub-2", "owner-a", "owner-b"];
    let addrs = [
        "127.0.0.1:46001",
        "127.0.0.1:46002",
        "127.0.0.1:46003",
        "127.0.0.1:46004",
    ];

    match rng.next_usize(9) {
        0 | 1 => {
            let owner = owners[rng.next_usize(owners.len())];
            let addr = addrs[rng.next_usize(addrs.len())];
            let is_public = rng.next_usize(2) == 1;
            let confirmed = rng.next_usize(2) == 1;
            let res = state.mgr.open_forward(OpenForwardRequest {
                owner_id: owner.to_owned(),
                machine_id: "local".to_owned(),
                target_host: "127.0.0.1".to_owned(),
                target_port: 5000 + rng.next_usize(500) as u16,
                preferred_public_addr: Some(addr.to_owned()),
                visibility: if is_public {
                    ForwardVisibility::Public
                } else {
                    ForwardVisibility::Private
                },
                public_exposure_confirmed: confirmed,
                name: None,
                carrier_id: None,
            });
            if is_public && !confirmed {
                assert_eq!(res.unwrap_err(), ForwardError::PublicConfirmationRequired);
            } else if state.removed_owners.contains(owner) {
                assert!(matches!(res.unwrap_err(), ForwardError::OwnerRemoved { .. }));
            } else if let Ok(fwd) = res {
                state.known_ids.push(fwd.id);
            }
        }
        2 if !state.known_ids.is_empty() => {
            let fid = &state.known_ids[rng.next_usize(state.known_ids.len())];
            if let Ok(fwd) = state.mgr.get_forward(fid)
                && fwd.state == ForwardState::Active
            {
                let guard = state.mgr.connections().register(
                    &fwd.id,
                    &fwd.owner_id,
                    Some(fwd.owner_id.clone()),
                    fwd.grant_epoch,
                );
                state.active_conns.push((fwd.id, fwd.grant_epoch, guard));
            }
        }
        3 if !state.known_ids.is_empty() => {
            let fid = &state.known_ids[rng.next_usize(state.known_ids.len())];
            drop(state.mgr.grant_access(fid, subjects[rng.next_usize(subjects.len())]));
        }
        4 if !state.known_ids.is_empty() => {
            let fid = &state.known_ids[rng.next_usize(state.known_ids.len())];
            let sub = (rng.next_usize(2) == 0).then(|| subjects[rng.next_usize(subjects.len())]);
            drop(state.mgr.revoke_grant(fid, sub));
        }
        5 if !state.known_ids.is_empty() => {
            let fid = &state.known_ids[rng.next_usize(state.known_ids.len())];
            let vis = if rng.next_usize(2) == 0 {
                ForwardVisibility::Private
            } else {
                ForwardVisibility::Public
            };
            let confirmed = rng.next_usize(2) == 1;
            let res = state.mgr.set_visibility(fid, vis, confirmed);
            if vis == ForwardVisibility::Public && !confirmed {
                assert_eq!(res.unwrap_err(), ForwardError::PublicConfirmationRequired);
            }
        }
        6 if !state.known_ids.is_empty() => {
            let fid = &state.known_ids[rng.next_usize(state.known_ids.len())];
            drop(state.mgr.withdraw_forward(fid));
        }
        7 => {
            if rng.next_usize(2) == 0 {
                state.local.set_available(false);
                state.mgr.notify_carrier_lost(LOCAL_CARRIER_ID);
            } else {
                state.local.set_available(true);
            }
        }
        8 if rng.next_usize(6) == 0 => {
            let owner = owners[rng.next_usize(owners.len())];
            state.removed_owners.insert(owner.to_owned());
            state.mgr.remove_owner(owner);
        }
        _ => {}
    }
}

fn verify_invariants(seed: u64, state: &mut SeedState) {
    let active = state.mgr.list_forwards(None, false);
    let mut seen_addrs: BTreeMap<String, String> = BTreeMap::new();
    for fwd in &active {
        assert_eq!(fwd.state, ForwardState::Active);
        let prev = seen_addrs.insert(fwd.public_addr.clone(), fwd.id.clone());
        assert!(prev.is_none(), "InvNoAddressCollision violated on seed {seed}");
        if fwd.visibility == ForwardVisibility::Private {
            let anon = state.mgr.admit_proxy_request(&fwd.id, &anon_req());
            assert!(
                matches!(anon, Err(ForwardError::Unauthorized { .. })),
                "InvPrivateForwardAuthRequired violated on seed {seed}"
            );
        }
    }
    assert_eq!(state.mgr.active_addr_count(), active.len());

    let mgr = &state.mgr;
    let removed = &state.removed_owners;
    state.active_conns.retain(|(fid, epoch, guard)| {
        let fwd = mgr.get_forward(fid).expect("known forward");
        let stale = fwd.state != ForwardState::Active || fwd.grant_epoch != *epoch || removed.contains(&fwd.owner_id);
        if stale {
            assert!(
                *guard.abort_rx.borrow(),
                "InvRevokeClosesTraffic violated on seed {seed}: stale conn for {fid} not aborted"
            );
            false
        } else {
            true
        }
    });
}

#[test]
fn port_forwards_stateful_fuzzer_64_seeds_16k_ops() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 256;
    let mut total_ops = 0usize;

    for seed in 0..SEEDS {
        let mut rng = Rng64::new(seed * 7919 + 17);
        let carriers = Arc::new(PortCarrierRegistry::new());
        let local = Arc::new(LocalLoopbackCarrier::logical_only());
        carriers.register(Arc::clone(&local) as Arc<dyn PortCarrier>);
        let mut state = SeedState {
            mgr: Arc::new(PortForwardManager::new(carriers, None)),
            local,
            known_ids: Vec::new(),
            active_conns: Vec::new(),
            removed_owners: BTreeSet::new(),
        };

        let dirty = vec![
            ("Authorization".to_owned(), format!("Bearer seed-{seed}-secret")),
            ("Cookie".to_owned(), format!("roam_session=s{seed}; ok=1")),
            ("Sec-WebSocket-Protocol".to_owned(), format!("roam.token.t{seed}, app")),
        ];
        let clean = sanitize_upstream_request_headers(&dirty, "127.0.0.1", 5173, true);
        assert!(!clean.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization")));
        assert!(clean.iter().any(|(k, v)| k == "Cookie" && v == "ok=1"));
        assert!(clean.iter().any(|(k, v)| k == "Sec-WebSocket-Protocol" && v == "app"));

        for _ in 0..OPS_PER_SEED {
            total_ops += 1;
            step_op(&mut state, &mut rng);
            verify_invariants(seed, &mut state);
        }

        state.mgr.shutdown();
        for (_, _, guard) in &state.active_conns {
            assert!(*guard.abort_rx.borrow(), "shutdown must abort all live connections");
        }
    }

    assert!(total_ops >= 16_000, "expected >= 16,000 ops, got {total_ops}");
}
