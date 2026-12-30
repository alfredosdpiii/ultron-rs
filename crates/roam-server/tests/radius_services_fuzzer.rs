//! Deterministic stateful property fuzzer for PR-53 Radius services (>= 64 seeds, >= 16,000 ops).

use roam_server::forward::types::ForwardVisibility;
use roam_server::radius::{
    ExecutionTarget, GatewayMcpCallRequest, GatewayModelCallRequest, RadiusAuthGate, RadiusServicesManager,
    RemoteAccessPolicy, RemoteFileOp, SessionExecutionContext,
};
use serde_json::json;

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        usize::try_from(self.next_u64() % (bound as u64)).unwrap_or(0)
    }
}

fn all_perms() -> Vec<String> {
    vec![
        "machines.select".to_owned(),
        "machines.allocate".to_owned(),
        "machines.attach".to_owned(),
        "machines.suspend".to_owned(),
        "machines.delete".to_owned(),
        "models.call".to_owned(),
        "mcp.call".to_owned(),
        "files.op".to_owned(),
        "terminals.attach".to_owned(),
        "forwards.open".to_owned(),
        "forwards.withdraw".to_owned(),
        "radius.stream".to_owned(),
    ]
}

fn assert_all_invariants(mgr: &RadiusServicesManager, now_ms: u64, expected_max_leases: usize, seed: u64, step: usize) {
    let cat = mgr.catalog(now_ms).expect("catalog must succeed");

    assert!(
        cat.quota.active_leases <= expected_max_leases,
        "seed={seed} step={step}: active_leases {} > max_leases {expected_max_leases}",
        cat.quota.active_leases
    );
    assert!(
        cat.quota.requests_used <= cat.quota.requests_limit,
        "seed={seed} step={step}: requests_used {} > requests_limit {}",
        cat.quota.requests_used,
        cat.quota.requests_limit
    );
    assert!(
        cat.quota.cost_micros_used <= cat.quota.cost_cap_micros,
        "seed={seed} step={step}: cost_micros_used {} > cost_cap_micros {}",
        cat.quota.cost_micros_used,
        cat.quota.cost_cap_micros
    );

    if matches!(cat.auth_gate, RadiusAuthGate::Expired | RadiusAuthGate::Revoked) {
        assert_eq!(
            cat.active_streams, 0,
            "seed={seed} step={step}: streams open after expiry/revoke"
        );
        assert_eq!(
            cat.active_terminals, 0,
            "seed={seed} step={step}: terminals open after expiry/revoke"
        );
        assert_eq!(
            cat.active_forwards, 0,
            "seed={seed} step={step}: forwards open after expiry/revoke"
        );
        assert!(
            !cat.available,
            "seed={seed} step={step}: catalog available after expiry/revoke"
        );
    }

    if !cat.gateway_connected {
        assert_eq!(
            cat.quota.active_leases, 0,
            "seed={seed} step={step}: orphan leases on disconnect"
        );
        assert_eq!(
            cat.active_streams, 0,
            "seed={seed} step={step}: active streams on disconnect"
        );
        assert_eq!(
            cat.active_terminals, 0,
            "seed={seed} step={step}: active terminals on disconnect"
        );
        assert_eq!(
            cat.active_forwards, 0,
            "seed={seed} step={step}: active forwards on disconnect"
        );
        assert!(
            !cat.available,
            "seed={seed} step={step}: catalog available while disconnected"
        );
    }
}

#[tokio::test]
async fn radius_services_stateful_fuzzer_64_seeds_19200_ops() {
    let seeds = 64u64;
    let ops_per_seed = 300usize;
    let mut total_ops = 0usize;
    let machine_ids = ["m1", "m2", "m3"];

    for seed in 0..seeds {
        let mut rng = Rng(0x53a1_0000_0000_0000u64 ^ seed.wrapping_mul(0x9e37_79b9));
        let mgr = RadiusServicesManager::new();
        let max_leases = 2usize;
        let pol = RemoteAccessPolicy {
            max_active_leases: max_leases,
            lease_ttl_ms: 500,
            ..Default::default()
        };
        mgr.set_policy(pol).expect("policy");
        mgr.set_quota_limits(25, 10_000, 50_000).expect("quota");

        let mut now_ms = 1_000u64;
        let base_ctx = SessionExecutionContext::radius("sess-fuzz", "owner-fuzz", all_perms(), None);
        let limited_ctx = SessionExecutionContext::radius("sess-fuzz-ro", "guest-fuzz", vec![], None);
        let this_dev_ctx = SessionExecutionContext {
            session_id: "sess-fuzz".to_owned(),
            principal_id: "owner-fuzz".to_owned(),
            permissions: all_perms().into_iter().collect(),
            target: ExecutionTarget::ThisDevice,
        };

        for step in 0..ops_per_seed {
            now_ms = now_ms.saturating_add((rng.next_u64() % 120) + 1);
            let op = rng.next_usize(16);
            let mid = machine_ids[rng.next_usize(machine_ids.len())];

            match op {
                0 => {
                    let ttl = 400 + (rng.next_u64() % 1_200);
                    let _ = mgr.authorize_gateway(None, format!("tok-{seed}-{step}"), now_ms + ttl, false);
                }
                1 => {
                    let _ = mgr.allocate_machine(&base_ctx, mid, Some(mid), now_ms);
                }
                2 => {
                    let _ = mgr.select_machine(&base_ctx, mid, now_ms);
                }
                3 => {
                    let _ = mgr.attach_machine(&base_ctx, mid, now_ms);
                }
                4 => {
                    let _ = mgr.suspend_machine(&base_ctx, mid, now_ms);
                }
                5 => {
                    let _ = mgr.delete_machine(&base_ctx, mid, now_ms);
                }
                6 => {
                    let res = mgr
                        .call_model(
                            &base_ctx,
                            &GatewayModelCallRequest {
                                model_id: "radius/gpt-5.4-mini".to_owned(),
                                prompt: format!("p-{step}"),
                                max_tokens: 32,
                            },
                            now_ms,
                        )
                        .await;
                    if let Ok(ok) = res {
                        assert_eq!(ok.session_id, "sess-fuzz", "InvSessionIdentityPreserved");
                    }
                }
                7 => {
                    let res = mgr
                        .call_mcp_tool(
                            &base_ctx,
                            &GatewayMcpCallRequest {
                                server_id: "radius".to_owned(),
                                tool_name: "radius_echo".to_owned(),
                                arguments: json!({ "s": step }),
                            },
                            now_ms,
                        )
                        .await;
                    if let Ok(ok) = res {
                        assert_eq!(ok.session_id, "sess-fuzz", "InvSessionIdentityPreserved");
                    }
                }
                8 => {
                    let res = mgr
                        .remote_file_op(
                            &base_ctx,
                            None,
                            &RemoteFileOp::Write {
                                path: format!("/f/{step}.txt"),
                                content: "v".to_owned(),
                            },
                            now_ms,
                        )
                        .await;
                    if let Ok(ok) = res {
                        assert_eq!(ok.session_id, "sess-fuzz", "InvSessionIdentityPreserved");
                    }
                }
                9 => {
                    let tid = format!("t-{}", rng.next_usize(3));
                    let res = mgr
                        .reconnect_terminal(&base_ctx, Some(&tid), None, Some("sh"), Some("/"), now_ms)
                        .await;
                    if let Ok(ok) = res {
                        assert_eq!(ok.session_id, "sess-fuzz", "InvSessionIdentityPreserved");
                    }
                }
                10 => {
                    let vis = if rng.next_usize(2) == 0 {
                        ForwardVisibility::Private
                    } else {
                        ForwardVisibility::Public
                    };
                    let _ = mgr
                        .open_forward(
                            &base_ctx,
                            None,
                            "127.0.0.1",
                            8000 + (step as u16 % 500),
                            vis,
                            false,
                            None,
                            now_ms,
                        )
                        .await;
                }
                11 => {
                    let _ = mgr.open_tracked_stream("model", &base_ctx, Some(mid.to_owned()), now_ms);
                }
                12 => {
                    let rep = mgr.on_credential_expired(now_ms);
                    assert!(!rep.fallback_to_this_device);
                }
                13 => {
                    let rep = mgr.on_account_revoked(now_ms);
                    assert!(!rep.fallback_to_this_device);
                }
                14 => {
                    let rep = mgr.on_gateway_disconnected(now_ms);
                    assert!(!rep.fallback_to_this_device);
                }
                _ => {
                    let _ = mgr.reap_orphan_leases(now_ms);
                    // Also probe permission denial and ThisDevice fallback rejection.
                    assert!(mgr.allocate_machine(&limited_ctx, mid, None, now_ms).is_err());
                    assert!(
                        mgr.remote_file_op(
                            &this_dev_ctx,
                            None,
                            &RemoteFileOp::List { path: "/".to_owned() },
                            now_ms
                        )
                        .await
                        .is_err()
                    );
                }
            }

            assert_all_invariants(&mgr, now_ms, max_leases, seed, step);
            total_ops += 1;
        }
    }

    assert!(total_ops >= 16_000, "expected >= 16,000 ops, ran {total_ops}");
    println!("radius_services_stateful_fuzzer: seeds={seeds} total_ops={total_ops} invariant_violations=0");
}
