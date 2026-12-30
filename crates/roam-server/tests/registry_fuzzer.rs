use roam_core::PluginId;
use roam_core::plugin::{BaseBuildFingerprint, CallContext, CallerIdentity, CancelToken, FacetError, PluginSnapshot};
use roam_core::ports::plugins::{
    CallId, CapabilityDescriptor, CapabilityKind, Generation, Offers, Permit, PluginDefault, PluginManifest,
    PluginOrigin,
};
use roam_plugins::builtin_server_facets;
use roam_plugins::runtime::{BuiltInServerRuntimeFacet, FnServerCallable, RegisterServerCtx, StartCtx};
use roam_server::{GenerationManager, SqliteFacetStore};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct FuzzCyclicPeer {
    id: PluginId,
    peer_id: PluginId,
    own_contract: String,
    own_member: String,
    peer_contract: String,
    peer_member: String,
    fail_on_register: bool,
    fail_on_start: bool,
    write_sentinel_key: Option<String>,
}

impl BuiltInServerRuntimeFacet for FuzzCyclicPeer {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: "1.0.2".to_owned(),
            title: self.id.as_str().to_owned(),
            description: "Fuzz cyclic peer".to_owned(),
            icon: None,
            requires: vec![self.peer_id.clone()],
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        if let Some(key) = &self.write_sentinel_key {
            ctx.tx()
                .put_row("cyclic_state", &json!(key), &json!({ "owner": self.id.as_str() }))?;
        }
        let descriptor = CapabilityDescriptor {
            plugin: self.id.clone(),
            contract: self.own_contract.clone(),
            version: 1,
            fingerprint: format!("{}.{}.v1", self.own_contract, self.own_member),
            kind: CapabilityKind::Method,
            member: self.own_member.clone(),
            grant_tick: None,
            schema: None,
        };
        ctx.register_capability(descriptor.clone())?;
        let id_str = self.id.as_str().to_owned();
        ctx.register_callable(Arc::new(FnServerCallable::new(
            self.own_contract.clone(),
            self.own_member.clone(),
            false,
            move |_call_ctx, _tx, args| Ok(json!({ "from": id_str, "args": args })),
        )))?;
        if self.fail_on_register {
            return Err(FacetError::RegistrationFailed {
                plugin: self.id.clone(),
                reason: "injected register failure".to_owned(),
            });
        }
        Ok(Offers {
            contracts: vec![descriptor],
            routes: Vec::new(),
            registries: Vec::new(),
        })
    }

    fn start(&self, ctx: &mut StartCtx<'_>) -> Result<(), FacetError> {
        let _ = ctx.resolve_offer(&self.peer_contract, &self.peer_member);
        if self.fail_on_start {
            return Err(FacetError::RegistrationFailed {
                plugin: self.id.clone(),
                reason: "injected start failure".to_owned(),
            });
        }
        Ok(())
    }
}

fn make_cyclic_pair(
    sentinel: Option<String>,
    fail_on_register: bool,
    fail_on_start: bool,
) -> Vec<Arc<dyn BuiltInServerRuntimeFacet>> {
    let chrome = Arc::new(FuzzCyclicPeer {
        id: "pi.chrome".parse().unwrap(),
        peer_id: "pi.things".parse().unwrap(),
        own_contract: "pi.chrome".to_owned(),
        own_member: "shell".to_owned(),
        peer_contract: "pi.things".to_owned(),
        peer_member: "card".to_owned(),
        fail_on_register: false,
        fail_on_start: false,
        write_sentinel_key: sentinel,
    });
    let things = Arc::new(FuzzCyclicPeer {
        id: "pi.things".parse().unwrap(),
        peer_id: "pi.chrome".parse().unwrap(),
        own_contract: "pi.things".to_owned(),
        own_member: "card".to_owned(),
        peer_contract: "pi.chrome".to_owned(),
        peer_member: "shell".to_owned(),
        fail_on_register,
        fail_on_start,
        write_sentinel_key: None,
    });
    vec![chrome, things]
}

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }
}

#[test]
fn stateful_property_fuzzer_64_seeds_260_ops_preserves_all_registry_invariants() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 260;

    let total_ops = AtomicUsize::new(0);
    let caller_id: PluginId = "pi.control".parse().unwrap();

    for seed in 1..=SEEDS {
        let mut rng = SplitMix64(seed.wrapping_mul(0x517c_c1b7_2722_0a95));
        let store = Arc::new(SqliteFacetStore::open_in_memory().unwrap());
        let build_v1 = BaseBuildFingerprint::new("build-1", "1.0.2", BTreeMap::new());
        let mgr = GenerationManager::new(Arc::clone(&store), build_v1);

        let mut issued_handles: Vec<roam_server::OfferHandle> = Vec::new();
        let mut expected_active_gen: Option<Generation> = None;
        let mut expected_cyclic_active = false;
        let mut expected_offer_count: usize = 0;

        for op_idx in 0..OPS_PER_SEED {
            total_ops.fetch_add(1, Ordering::Relaxed);
            match rng.next_usize(9) {
                0 => {
                    let pair = make_cyclic_pair(Some(format!("ok-{seed}-{op_idx}")), false, false);
                    let gen_id = mgr.activate_generation(pair).unwrap();
                    expected_active_gen = Some(gen_id);
                    expected_cyclic_active = true;
                    expected_offer_count = 2;
                    issued_handles.push(mgr.resolve("pi.chrome", "shell").unwrap());
                    issued_handles.push(mgr.resolve("pi.things", "card").unwrap());
                }
                1 => {
                    let sentinel = format!("fail-reg-{seed}-{op_idx}");
                    let pair = make_cyclic_pair(Some(sentinel.clone()), true, false);
                    assert!(mgr.activate_generation(pair).is_err());
                    assert_eq!(store.read_committed("cyclic_state", &json!(sentinel)).unwrap(), None);
                }
                2 => {
                    let sentinel = format!("fail-start-{seed}-{op_idx}");
                    let pair = make_cyclic_pair(Some(sentinel.clone()), false, true);
                    assert!(mgr.activate_generation(pair).is_err());
                    assert_eq!(store.read_committed("cyclic_state", &json!(sentinel)).unwrap(), None);
                }
                3 => {
                    if expected_cyclic_active
                        && let Some(gen_id) = expected_active_gen
                        && let Ok(h) = mgr.resolve("pi.chrome", "shell")
                    {
                        let ctx = CallContext::trusted(CallId(op_idx as u64 + 1), caller_id.clone(), gen_id);
                        let res = mgr.invoke(&h, &ctx, json!({"op": op_idx})).unwrap();
                        assert_eq!(res["from"], "pi.chrome");
                    }
                }
                4 => {
                    if let Some(gen_id) = expected_active_gen
                        && let Ok(h) = mgr.resolve("pi.things", "card")
                    {
                        let cancel = CancelToken::new();
                        cancel.cancel();
                        let ctx = CallContext::trusted(CallId(op_idx as u64 + 1), caller_id.clone(), gen_id)
                            .with_cancel(cancel);
                        assert!(matches!(
                            mgr.invoke(&h, &ctx, json!({})),
                            Err(FacetError::Cancelled { .. })
                        ));
                    }
                }
                5 => {
                    assert_eq!(mgr.dispose_active(), expected_active_gen);
                    expected_active_gen = None;
                    expected_cyclic_active = false;
                    expected_offer_count = 0;
                }
                6 => {
                    let builtins: Vec<Arc<dyn BuiltInServerRuntimeFacet>> =
                        builtin_server_facets().into_iter().map(Arc::from).collect();
                    let gen_id = mgr.activate_generation(builtins).unwrap();
                    expected_active_gen = Some(gen_id);
                    expected_cyclic_active = false;
                    expected_offer_count = 68;
                    issued_handles.push(mgr.resolve("pi.sessions", "info").unwrap());
                }
                7 => {
                    let next = BaseBuildFingerprint::new(format!("build-{op_idx}"), "1.0.2", BTreeMap::new());
                    let snap = PluginSnapshot {
                        plugin_id: "pi.things".parse().unwrap(),
                        content_hash: format!("h-{op_idx}"),
                        is_builtin_rust: true,
                    };
                    assert!(mgr.plan_apply(&next, &[snap]).restart_needed());
                }
                _ => {
                    if let Some(gen_id) = expected_active_gen
                        && let Ok(h) = mgr.resolve("pi.chrome", "shell")
                    {
                        let ctx = CallContext {
                            call_id: CallId(op_idx as u64 + 1),
                            generation: gen_id,
                            caller: CallerIdentity::External {
                                claimed_id: Some("pi.control".to_owned()),
                            },
                            permit: Some(Permit {
                                generation: gen_id,
                                caller_kind: "trusted".to_owned(),
                                caller_id: Some("pi.control".to_owned()),
                                granted_ticks: Vec::new(),
                            }),
                            cancel: CancelToken::new(),
                            granted_ticks: Vec::new(),
                        };
                        assert!(matches!(
                            mgr.invoke(&h, &ctx, json!({})),
                            Err(FacetError::ForgedCaller { .. })
                        ));
                    }
                }
            }

            assert_eq!(mgr.active_generation(), expected_active_gen);
            let listed = mgr.list_offers();
            assert_eq!(listed.len(), expected_offer_count);
            for item in &listed {
                assert_eq!(Some(Generation(item.generation)), expected_active_gen);
            }

            let has_chrome = mgr.resolve("pi.chrome", "shell").is_ok();
            if expected_cyclic_active {
                let has_things_card = mgr.resolve("pi.things", "card").is_ok();
                assert_eq!(has_chrome, has_things_card);
                assert!(has_chrome);
            } else if expected_active_gen.is_some() {
                let has_things_admin = mgr.resolve("pi.things", "admin").is_ok();
                assert_eq!(has_chrome, has_things_admin);
                assert!(has_chrome);
            } else {
                assert!(!has_chrome);
                assert!(mgr.resolve("pi.things", "card").is_err());
                assert!(mgr.resolve("pi.things", "admin").is_err());
            }

            for stale in issued_handles.iter().rev().take(6) {
                if Some(stale.generation) != expected_active_gen {
                    let probe_gen = expected_active_gen.unwrap_or(stale.generation);
                    let ctx = CallContext::trusted(CallId(99_999), caller_id.clone(), probe_gen);
                    let err = mgr.invoke(stale, &ctx, json!({})).unwrap_err();
                    assert!(matches!(err, FacetError::StaleGeneration { .. }));
                }
            }
        }
    }

    assert_eq!(total_ops.load(Ordering::Relaxed), (SEEDS as usize) * OPS_PER_SEED);
}
