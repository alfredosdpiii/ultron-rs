use roam_core::PluginId;
use roam_core::plugin::{ApplyDiff, BaseBuildFingerprint, CallContext, CancelToken, ContractRequirement, FacetError};
use roam_core::ports::plugins::{
    CallId, CapabilityDescriptor, CapabilityKind, CompatibilityHistory, CompatibilityVersion, Offers, Permit,
    PluginDefault, PluginManifest, PluginOrigin,
};
use roam_data::sqlite::SqliteOpenOptions;
use roam_data::things::ThingsWorld;
use roam_plugins::runtime::{
    BuiltInServerRuntimeFacet, BuiltInWorkerRuntimeFacet, DisposeCtx, FnServerCallable, KindRegistration,
    RegisterServerCtx, RegisterWorkerCtx, StartCtx, WorkerRuntimeHost,
};
use roam_plugins::{BUILTIN_PLUGIN_SLUGS, builtin_server_facets, builtin_worker_facets};
use roam_server::{
    ASK_TIMEOUT, BootedServer, GenerationManager, ListenSpec, LocalAnswer, LocalReply, LocalRequest, PeerAuthPolicy,
    RegistryBenchConfig, ServerBootConfig, ServerPaths, SqliteFacetStore, ask_socket, run_registry_bench,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

fn manifest(name: &str, requires: &[&str]) -> PluginManifest {
    PluginManifest {
        name: name.parse().unwrap(),
        version: "1.0.2".to_owned(),
        title: name.to_owned(),
        description: format!("Fixture facet {name}"),
        icon: None,
        requires: requires.iter().map(|r| r.parse().unwrap()).collect(),
        default: PluginDefault::On,
        origin: Some(PluginOrigin::Earendil),
    }
}

fn cap(plugin: &PluginId, contract: &str, member: &str, version: u32) -> CapabilityDescriptor {
    CapabilityDescriptor {
        plugin: plugin.clone(),
        contract: contract.to_owned(),
        version,
        fingerprint: format!("{contract}.{member}.v{version}"),
        kind: CapabilityKind::Method,
        member: member.to_owned(),
        grant_tick: None,
        schema: None,
    }
}

fn test_tempdir() -> TempDir {
    for var in ["XDG_RUNTIME_DIR", "ULTRON_TMPDIR"] {
        if let Some(val) = std::env::var_os(var) {
            let base = std::path::PathBuf::from(val);
            if base.is_dir() && base.as_os_str().len() < 48 {
                return TempDir::new_in(&base).unwrap();
            }
        }
    }
    let fallback = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&fallback).unwrap();
    TempDir::new_in(&fallback).unwrap()
}

fn new_in_memory_manager() -> GenerationManager {
    let store = Arc::new(SqliteFacetStore::open_in_memory().unwrap());
    let build = BaseBuildFingerprint::new("build-v1", "1.0.2", BTreeMap::new());
    GenerationManager::new(store, build)
}

#[derive(Clone, Default)]
struct TraceLog {
    events: Arc<Mutex<Vec<String>>>,
}

impl TraceLog {
    fn push(&self, event: impl Into<String>) {
        self.events.lock().unwrap().push(event.into());
    }

    fn snapshot(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }
}

struct CyclicPeerFacet {
    id: PluginId,
    peer_id: PluginId,
    own_contract: String,
    own_member: String,
    peer_contract: String,
    peer_member: String,
    can_preregister: bool,
    trace: TraceLog,
    saw_peer_in_start: Arc<AtomicBool>,
    fail_on_register: bool,
    fail_on_start: bool,
    write_sentinel_key: Option<String>,
}

impl BuiltInServerRuntimeFacet for CyclicPeerFacet {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: self.id.clone(),
            version: "1.0.2".to_owned(),
            title: self.id.as_str().to_owned(),
            description: "Cyclic fixture peer".to_owned(),
            icon: None,
            requires: vec![self.peer_id.clone()],
            default: PluginDefault::On,
            origin: Some(PluginOrigin::Earendil),
        }
    }

    fn can_preregister(&self) -> bool {
        self.can_preregister
    }

    fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
        self.trace.push(format!("register:{}", self.id));
        if let Some(key) = &self.write_sentinel_key {
            ctx.tx()
                .put_row("cyclic_state", &json!(key), &json!({ "owner": self.id.as_str() }))?;
        }
        let descriptor = cap(&self.id, &self.own_contract, &self.own_member, 1);
        ctx.register_capability(descriptor.clone())?;
        let contract = self.own_contract.clone();
        let member = self.own_member.clone();
        let id_str = self.id.as_str().to_owned();
        ctx.register_callable(Arc::new(FnServerCallable::new(
            contract,
            member,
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
        self.trace.push(format!("start:{}", self.id));
        if ctx.resolve_offer(&self.peer_contract, &self.peer_member).is_some() {
            self.saw_peer_in_start.store(true, Ordering::SeqCst);
        }
        if self.fail_on_start {
            return Err(FacetError::RegistrationFailed {
                plugin: self.id.clone(),
                reason: "injected start failure".to_owned(),
            });
        }
        Ok(())
    }

    fn dispose(&self, ctx: &DisposeCtx) -> Result<(), FacetError> {
        self.trace.push(format!("dispose:{}:{:?}", self.id, ctx.reason));
        Ok(())
    }
}

#[test]
fn required_peers_and_missing_peer_rejection() {
    struct LeafFacet;
    impl BuiltInServerRuntimeFacet for LeafFacet {
        fn manifest(&self) -> PluginManifest {
            manifest("acme.leaf", &[])
        }
        fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
            let d = cap(ctx.plugin_id(), "acme.leaf", "ping", 1);
            ctx.register_capability(d.clone())?;
            ctx.register_callable(Arc::new(FnServerCallable::new(
                "acme.leaf",
                "ping",
                false,
                |_, _, _| Ok(json!({"leaf": true})),
            )))?;
            Ok(Offers {
                contracts: vec![d],
                routes: Vec::new(),
                registries: Vec::new(),
            })
        }
    }

    struct DepFacet;
    impl BuiltInServerRuntimeFacet for DepFacet {
        fn manifest(&self) -> PluginManifest {
            manifest("acme.dep", &["acme.leaf"])
        }
        fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
            let d = cap(ctx.plugin_id(), "acme.dep", "run", 1);
            ctx.register_capability(d.clone())?;
            ctx.register_callable(Arc::new(FnServerCallable::new("acme.dep", "run", false, |_, _, _| {
                Ok(json!({"dep": true}))
            })))?;
            Ok(Offers {
                contracts: vec![d],
                routes: Vec::new(),
                registries: Vec::new(),
            })
        }
    }

    let mgr = new_in_memory_manager();
    let missing = mgr.activate_generation(vec![Arc::new(DepFacet)]).unwrap_err();
    assert!(matches!(missing, FacetError::MissingPeer { .. }));
    assert!(mgr.list_offers().is_empty());

    let gen_id = mgr
        .activate_generation(vec![Arc::new(DepFacet), Arc::new(LeafFacet)])
        .unwrap();
    assert_eq!(mgr.active_generation(), Some(gen_id));
    assert_eq!(mgr.list_offers().len(), 2);
}

#[test]
fn co_dependent_cyclic_chrome_things_preregistration_and_unpreregisterable_rejection() {
    let trace = TraceLog::default();
    let chrome_saw = Arc::new(AtomicBool::new(false));
    let things_saw = Arc::new(AtomicBool::new(false));

    let chrome = Arc::new(CyclicPeerFacet {
        id: "pi.chrome".parse().unwrap(),
        peer_id: "pi.things".parse().unwrap(),
        own_contract: "pi.chrome".to_owned(),
        own_member: "shell".to_owned(),
        peer_contract: "pi.things".to_owned(),
        peer_member: "card".to_owned(),
        can_preregister: true,
        trace: trace.clone(),
        saw_peer_in_start: Arc::clone(&chrome_saw),
        fail_on_register: false,
        fail_on_start: false,
        write_sentinel_key: None,
    });
    let things = Arc::new(CyclicPeerFacet {
        id: "pi.things".parse().unwrap(),
        peer_id: "pi.chrome".parse().unwrap(),
        own_contract: "pi.things".to_owned(),
        own_member: "card".to_owned(),
        peer_contract: "pi.chrome".to_owned(),
        peer_member: "shell".to_owned(),
        can_preregister: true,
        trace: trace.clone(),
        saw_peer_in_start: Arc::clone(&things_saw),
        fail_on_register: false,
        fail_on_start: false,
        write_sentinel_key: None,
    });

    let mgr = new_in_memory_manager();
    let gen_id = mgr.activate_generation(vec![things, chrome]).unwrap();
    assert!(chrome_saw.load(Ordering::SeqCst));
    assert!(things_saw.load(Ordering::SeqCst));
    assert_eq!(
        trace.snapshot(),
        vec![
            "register:pi.chrome",
            "register:pi.things",
            "start:pi.chrome",
            "start:pi.things",
        ]
    );

    let caller: PluginId = "pi.control".parse().unwrap();
    let ctx = CallContext::trusted(CallId(1), caller, gen_id);
    let h_chrome = mgr.resolve("pi.chrome", "shell").unwrap();
    let h_things = mgr.resolve("pi.things", "card").unwrap();
    assert_eq!(
        mgr.invoke(&h_chrome, &ctx, json!({"x": 1})).unwrap()["from"],
        "pi.chrome"
    );
    assert_eq!(
        mgr.invoke(&h_things, &ctx, json!({"y": 2})).unwrap()["from"],
        "pi.things"
    );

    // Reject a cycle when any participant cannot preregister.
    let bad_a = Arc::new(CyclicPeerFacet {
        id: "acme.a".parse().unwrap(),
        peer_id: "acme.b".parse().unwrap(),
        own_contract: "acme.a".to_owned(),
        own_member: "m".to_owned(),
        peer_contract: "acme.b".to_owned(),
        peer_member: "m".to_owned(),
        can_preregister: true,
        trace: TraceLog::default(),
        saw_peer_in_start: Arc::new(AtomicBool::new(false)),
        fail_on_register: false,
        fail_on_start: false,
        write_sentinel_key: None,
    });
    let bad_b = Arc::new(CyclicPeerFacet {
        id: "acme.b".parse().unwrap(),
        peer_id: "acme.a".parse().unwrap(),
        own_contract: "acme.b".to_owned(),
        own_member: "m".to_owned(),
        peer_contract: "acme.a".to_owned(),
        peer_member: "m".to_owned(),
        can_preregister: false,
        trace: TraceLog::default(),
        saw_peer_in_start: Arc::new(AtomicBool::new(false)),
        fail_on_register: false,
        fail_on_start: false,
        write_sentinel_key: None,
    });
    let err = mgr.activate_generation(vec![bad_a, bad_b]).unwrap_err();
    assert!(matches!(err, FacetError::CyclicUnpreregisterable { .. }));
    assert_eq!(mgr.active_generation(), Some(gen_id));
}

#[test]
fn optional_offer_consumption_for_radius_present_and_absent() {
    struct RadiusFacet;
    impl BuiltInServerRuntimeFacet for RadiusFacet {
        fn manifest(&self) -> PluginManifest {
            manifest("radius", &[])
        }
        fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
            let d = cap(ctx.plugin_id(), "radius.quota", "check", 1);
            ctx.register_capability(d.clone())?;
            ctx.register_callable(Arc::new(FnServerCallable::new(
                "radius.quota",
                "check",
                false,
                |_, _, _| Ok(json!({ "quota_ok": true })),
            )))?;
            Ok(Offers {
                contracts: vec![d],
                routes: Vec::new(),
                registries: Vec::new(),
            })
        }
    }

    struct ConsumerFacet {
        saw_radius: Arc<AtomicBool>,
    }
    impl BuiltInServerRuntimeFacet for ConsumerFacet {
        fn manifest(&self) -> PluginManifest {
            manifest("pi.consumer", &[])
        }
        fn optional_requires(&self) -> Vec<PluginId> {
            vec!["radius".parse().unwrap()]
        }
        fn contract_requirements(&self) -> Vec<ContractRequirement> {
            vec![ContractRequirement {
                contract: "radius.quota".to_owned(),
                required_version: 1,
                optional: true,
            }]
        }
        fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
            let d = cap(ctx.plugin_id(), "pi.consumer", "status", 1);
            ctx.register_capability(d.clone())?;
            Ok(Offers {
                contracts: vec![d],
                routes: Vec::new(),
                registries: Vec::new(),
            })
        }
        fn start(&self, ctx: &mut StartCtx<'_>) -> Result<(), FacetError> {
            let peer_id: PluginId = "radius".parse().unwrap();
            let active = ctx.optional_peer(&peer_id).is_some() && ctx.resolve_offer("radius.quota", "check").is_some();
            self.saw_radius.store(active, Ordering::SeqCst);
            Ok(())
        }
    }

    let mgr = new_in_memory_manager();

    // Absent radius: activates cleanly and resolves None.
    let saw_absent = Arc::new(AtomicBool::new(true));
    let _gen1 = mgr
        .activate_generation(vec![Arc::new(ConsumerFacet {
            saw_radius: Arc::clone(&saw_absent),
        })])
        .unwrap();
    assert!(!saw_absent.load(Ordering::SeqCst));
    assert!(matches!(
        mgr.resolve("radius.quota", "check"),
        Err(FacetError::OfferNotFound { .. })
    ));

    // Present radius: resolves Some(handle) cleanly.
    let saw_present = Arc::new(AtomicBool::new(false));
    let gen2 = mgr
        .activate_generation(vec![
            Arc::new(RadiusFacet),
            Arc::new(ConsumerFacet {
                saw_radius: Arc::clone(&saw_present),
            }),
        ])
        .unwrap();
    assert!(saw_present.load(Ordering::SeqCst));
    let handle = mgr.resolve("radius.quota", "check").unwrap();
    let ctx = CallContext::trusted(CallId(1), "pi.consumer".parse().unwrap(), gen2);
    assert_eq!(mgr.invoke(&handle, &ctx, json!({})).unwrap()["quota_ok"], true);
}

#[test]
fn collisions_missing_offers_and_incompatible_schema_are_rejected() {
    struct ProviderFacet {
        id: &'static str,
        route: Option<&'static str>,
        registry: Option<&'static str>,
        kind: Option<&'static str>,
        min_v: u32,
        cur_v: u32,
    }
    impl BuiltInServerRuntimeFacet for ProviderFacet {
        fn manifest(&self) -> PluginManifest {
            manifest(self.id, &[])
        }
        fn compatibility(&self) -> Vec<CompatibilityHistory> {
            vec![CompatibilityHistory {
                contract: format!("{}.api", self.id),
                current_version: self.cur_v,
                min_supported_version: self.min_v,
                versions: (self.min_v..=self.cur_v)
                    .map(|v| CompatibilityVersion {
                        version: v,
                        fingerprint: format!("fp-{v}"),
                        changes: Vec::new(),
                        grants: Vec::new(),
                        members: vec!["op".to_owned()],
                    })
                    .collect(),
            }]
        }
        fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
            let d = cap(ctx.plugin_id(), &format!("{}.api", self.id), "op", self.cur_v);
            ctx.register_capability(d.clone())?;
            if let Some(r) = self.route {
                ctx.register_route(r)?;
            }
            if let Some(reg) = self.registry {
                ctx.register_registry(reg)?;
            }
            if let Some(k) = self.kind {
                ctx.register_kind(KindRegistration {
                    kind_name: k.to_owned(),
                    title: k.to_owned(),
                })?;
            }
            Ok(Offers {
                contracts: vec![d],
                routes: Vec::new(),
                registries: Vec::new(),
            })
        }
    }

    let mgr = new_in_memory_manager();

    let route_err = mgr
        .activate_generation(vec![
            Arc::new(ProviderFacet {
                id: "acme.p1",
                route: Some("/shared"),
                registry: None,
                kind: None,
                min_v: 1,
                cur_v: 1,
            }),
            Arc::new(ProviderFacet {
                id: "acme.p2",
                route: Some("/shared"),
                registry: None,
                kind: None,
                min_v: 1,
                cur_v: 1,
            }),
        ])
        .unwrap_err();
    assert!(matches!(route_err, FacetError::Collision { resource_kind, .. } if resource_kind == "route"));

    let reg_err = mgr
        .activate_generation(vec![
            Arc::new(ProviderFacet {
                id: "acme.p1",
                route: None,
                registry: Some("items"),
                kind: None,
                min_v: 1,
                cur_v: 1,
            }),
            Arc::new(ProviderFacet {
                id: "acme.p2",
                route: None,
                registry: Some("items"),
                kind: None,
                min_v: 1,
                cur_v: 1,
            }),
        ])
        .unwrap_err();
    assert!(matches!(reg_err, FacetError::Collision { resource_kind, .. } if resource_kind == "registry"));

    let kind_err = mgr
        .activate_generation(vec![
            Arc::new(ProviderFacet {
                id: "acme.p1",
                route: None,
                registry: None,
                kind: Some("acme.note"),
                min_v: 1,
                cur_v: 1,
            }),
            Arc::new(ProviderFacet {
                id: "acme.p2",
                route: None,
                registry: None,
                kind: Some("acme.note"),
                min_v: 1,
                cur_v: 1,
            }),
        ])
        .unwrap_err();
    assert!(matches!(kind_err, FacetError::Collision { resource_kind, .. } if resource_kind == "kind"));

    let _gen = mgr
        .activate_generation(vec![Arc::new(ProviderFacet {
            id: "acme.v",
            route: None,
            registry: None,
            kind: None,
            min_v: 2,
            cur_v: 3,
        })])
        .unwrap();
    assert!(mgr.resolve_with_schema("acme.v.api", "op", 2).is_ok());
    assert!(mgr.resolve_with_schema("acme.v.api", "op", 3).is_ok());
    assert!(matches!(
        mgr.resolve_with_schema("acme.v.api", "op", 1),
        Err(FacetError::SchemaIncompatible { .. })
    ));
    assert!(matches!(
        mgr.resolve_with_schema("acme.v.api", "op", 4),
        Err(FacetError::SchemaIncompatible { .. })
    ));
    assert!(matches!(
        mgr.resolve("acme.missing", "op"),
        Err(FacetError::OfferNotFound { .. })
    ));
}

#[test]
fn stale_handle_cancellation_and_trusted_vs_forged_caller() {
    struct SecureWriteFacet;
    impl BuiltInServerRuntimeFacet for SecureWriteFacet {
        fn manifest(&self) -> PluginManifest {
            manifest("pi.secure", &[])
        }
        fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
            let d = cap(ctx.plugin_id(), "pi.secure", "mutate", 1);
            ctx.register_capability(d.clone())?;
            ctx.register_callable(Arc::new(FnServerCallable::new(
                "pi.secure",
                "mutate",
                true,
                |call_ctx, tx, args| {
                    let key = args.get("key").cloned().unwrap_or(json!("k"));
                    tx.put_row("sec_tbl", &key, &args)?;
                    if args.get("cancel_mid_call").and_then(Value::as_bool) == Some(true) {
                        call_ctx.cancel.cancel();
                    }
                    Ok(json!({ "written": key }))
                },
            )))?;
            Ok(Offers {
                contracts: vec![d],
                routes: Vec::new(),
                registries: Vec::new(),
            })
        }
    }

    let mgr = new_in_memory_manager();
    let gen1 = mgr.activate_generation(vec![Arc::new(SecureWriteFacet)]).unwrap();
    let h1 = mgr.resolve("pi.secure", "mutate").unwrap();

    let trusted_ctx = CallContext::trusted(CallId(1), "pi.control".parse().unwrap(), gen1);
    let ok = mgr.invoke(&h1, &trusted_ctx, json!({"key": "ok1"})).unwrap();
    assert_eq!(ok["written"], "ok1");
    assert!(mgr.store().read_committed("sec_tbl", &json!("ok1")).unwrap().is_some());

    let forged_ext = CallContext::external(CallId(2), gen1, Some("pi.control".to_owned()));
    assert!(matches!(
        mgr.invoke(&h1, &forged_ext, json!({"key": "bad1"})),
        Err(FacetError::ForgedCaller { .. })
    ));

    let session_ctx = CallContext::verified_session(
        CallId(3),
        gen1,
        "person:alice".parse().unwrap(),
        "sess-1".parse().unwrap(),
    );
    assert!(matches!(
        mgr.invoke(&h1, &session_ctx, json!({"key": "bad2"})),
        Err(FacetError::ForgedCaller { .. })
    ));

    let mismatched = CallContext::trusted(CallId(4), "pi.control".parse().unwrap(), gen1).with_permit(Some(Permit {
        generation: gen1,
        caller_kind: "trusted".to_owned(),
        caller_id: Some("pi.other".to_owned()),
        granted_ticks: Vec::new(),
    }));
    assert!(matches!(
        mgr.invoke(&h1, &mismatched, json!({"key": "bad3"})),
        Err(FacetError::ForgedCaller { .. })
    ));

    let pre_cancel = CancelToken::new();
    pre_cancel.cancel();
    let cancelled_ctx = CallContext::trusted(CallId(5), "pi.control".parse().unwrap(), gen1).with_cancel(pre_cancel);
    assert!(matches!(
        mgr.invoke(&h1, &cancelled_ctx, json!({"key": "cancel_pre"})),
        Err(FacetError::Cancelled { .. })
    ));
    assert!(
        mgr.store()
            .read_committed("sec_tbl", &json!("cancel_pre"))
            .unwrap()
            .is_none()
    );

    let mid_ctx = CallContext::trusted(CallId(6), "pi.control".parse().unwrap(), gen1);
    assert!(matches!(
        mgr.invoke(&h1, &mid_ctx, json!({"key": "cancel_mid", "cancel_mid_call": true})),
        Err(FacetError::Cancelled { .. })
    ));
    assert!(
        mgr.store()
            .read_committed("sec_tbl", &json!("cancel_mid"))
            .unwrap()
            .is_none()
    );

    let gen2 = mgr.activate_generation(vec![Arc::new(SecureWriteFacet)]).unwrap();
    assert_ne!(gen1, gen2);
    let gen2_ctx = CallContext::trusted(CallId(7), "pi.control".parse().unwrap(), gen2);
    assert!(matches!(
        mgr.invoke(&h1, &gen2_ctx, json!({"key": "stale1"})),
        Err(FacetError::StaleGeneration { .. })
    ));

    let h2 = mgr.resolve("pi.secure", "mutate").unwrap();
    assert_eq!(mgr.dispose_active(), Some(gen2));
    assert!(matches!(
        mgr.invoke(&h2, &gen2_ctx, json!({"key": "stale2"})),
        Err(FacetError::StaleGeneration { .. })
    ));
}

#[test]
fn sqlite_transactional_write_read_and_rollback_on_failed_registration() {
    let dir = test_tempdir();
    let db_path = dir.path().join("registry.sqlite");
    let store = Arc::new(SqliteFacetStore::open(&db_path, SqliteOpenOptions::normal()).unwrap());
    let world = Arc::new(ThingsWorld::open_in_memory().unwrap());
    let mgr = GenerationManager::new(
        Arc::clone(&store),
        BaseBuildFingerprint::new("b1", "1.0.2", BTreeMap::new()),
    )
    .with_things_world(Arc::clone(&world));

    struct GoodTxFacet;
    impl BuiltInServerRuntimeFacet for GoodTxFacet {
        fn manifest(&self) -> PluginManifest {
            manifest("pi.tx-good", &[])
        }
        fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
            ctx.register_kind(KindRegistration {
                kind_name: "acme.good-item".to_owned(),
                title: "Good Item".to_owned(),
            })?;
            ctx.tx().put_row("items", &json!("seed"), &json!({"v": 1}))?;
            let read_back = ctx.tx().get_row("items", &json!("seed"))?;
            assert_eq!(read_back, Some(json!({"v": 1})));

            let d = cap(ctx.plugin_id(), "pi.tx-good", "write_and_read", 1);
            ctx.register_capability(d.clone())?;
            ctx.register_callable(Arc::new(FnServerCallable::new(
                "pi.tx-good",
                "write_and_read",
                false,
                |_, tx, args| {
                    let key = args.get("key").cloned().unwrap_or(json!("k"));
                    let val = args.get("val").cloned().unwrap_or(json!(42));
                    tx.put_row("items", &key, &val)?;
                    let got = tx.get_row("items", &key)?;
                    Ok(json!({ "read_back": got }))
                },
            )))?;
            Ok(Offers {
                contracts: vec![d],
                routes: vec!["/good".to_owned()],
                registries: vec!["good_reg".to_owned()],
            })
        }
    }

    let gen1 = mgr.activate_generation(vec![Arc::new(GoodTxFacet)]).unwrap();
    assert_eq!(
        store.read_committed("items", &json!("seed")).unwrap(),
        Some(json!({"v": 1}))
    );

    let handle = mgr.resolve("pi.tx-good", "write_and_read").unwrap();
    let ctx = CallContext::trusted(CallId(1), "pi.control".parse().unwrap(), gen1);
    let reply = mgr
        .invoke(&handle, &ctx, json!({"key": "doc-1", "val": {"title": "hello"}}))
        .unwrap();
    assert_eq!(reply["read_back"], json!({"title": "hello"}));

    let reopened = SqliteFacetStore::open(&db_path, SqliteOpenOptions::normal()).unwrap();
    assert_eq!(
        reopened.read_committed("items", &json!("doc-1")).unwrap(),
        Some(json!({"title": "hello"}))
    );

    // Failed registration writes rows & kinds before failing -> must roll back SQLite, ThingsWorld kinds, and staged offers!
    struct PartialWriterFacet;
    impl BuiltInServerRuntimeFacet for PartialWriterFacet {
        fn manifest(&self) -> PluginManifest {
            manifest("pi.partial", &[])
        }
        fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
            ctx.register_kind(KindRegistration {
                kind_name: "acme.leaked-kind".to_owned(),
                title: "Leaked".to_owned(),
            })?;
            ctx.tx().put_row("items", &json!("leaked-row"), &json!({"bad": true}))?;
            let d = cap(ctx.plugin_id(), "pi.partial", "leaked", 1);
            ctx.register_capability(d.clone())?;
            Ok(Offers {
                contracts: vec![d],
                routes: vec!["/leaked".to_owned()],
                registries: vec!["leaked_reg".to_owned()],
            })
        }
    }

    struct FailingPeerFacet;
    impl BuiltInServerRuntimeFacet for FailingPeerFacet {
        fn manifest(&self) -> PluginManifest {
            manifest("pi.failer", &["pi.partial"])
        }
        fn register(&self, _ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
            Err(FacetError::RegistrationFailed {
                plugin: "pi.failer".parse().unwrap(),
                reason: "boom".to_owned(),
            })
        }
    }

    let err = mgr
        .activate_generation(vec![Arc::new(PartialWriterFacet), Arc::new(FailingPeerFacet)])
        .unwrap_err();
    assert!(matches!(err, FacetError::RegistrationFailed { .. }));
    // Zero leaked SQLite rows, zero leaked offers/routes/registries/kinds, prior generation intact!
    assert_eq!(store.read_committed("items", &json!("leaked-row")).unwrap(), None);
    assert_eq!(mgr.active_generation(), Some(gen1));
    assert!(matches!(
        mgr.resolve("pi.partial", "leaked"),
        Err(FacetError::OfferNotFound { .. })
    ));
    assert!(!world.unregister_kind("acme.leaked-kind"));
    assert!(mgr.list_routes().iter().all(|(r, _)| r != "/leaked"));
    assert!(mgr.list_kinds().iter().all(|(k, _)| k != "acme.leaked-kind"));
}

#[test]
fn worker_isolation_and_zero_unsafe_builtin_discovery() {
    assert_eq!(
        BUILTIN_PLUGIN_SLUGS,
        &[
            "agent-to-agent",
            "auth",
            "backup",
            "canvas",
            "chrome",
            "coding",
            "commands",
            "context",
            "control",
            "debug",
            "docs",
            "environments",
            "files",
            "git",
            "harness",
            "home",
            "host-bridge",
            "html-widgets",
            "layout",
            "markdown-documents",
            "mcp",
            "mentions",
            "model-tools",
            "onboarding",
            "ports",
            "preferences",
            "prompt",
            "providers",
            "public-address",
            "radius",
            "runner",
            "search",
            "secrets",
            "sessions",
            "shell-env",
            "sign-in",
            "ssh",
            "subagents",
            "terminals",
            "things",
            "tools",
            "transcript",
            "translations",
            "vcs",
        ]
    );
    assert_eq!(builtin_server_facets().len(), 44);
    assert_eq!(builtin_worker_facets().len(), 9);

    struct BadWorker;
    impl BuiltInWorkerRuntimeFacet for BadWorker {
        fn manifest(&self) -> PluginManifest {
            manifest("acme.bad-w", &[])
        }
        fn register(&self, ctx: &mut RegisterWorkerCtx<'_>) -> Result<Offers, FacetError> {
            ctx.try_access_chord_tx()?;
            Ok(Offers::default())
        }
    }

    let mut worker_host = WorkerRuntimeHost::new();
    assert!(matches!(
        worker_host.activate(vec![Arc::new(BadWorker)]),
        Err(FacetError::WorkerIsolationViolation { .. })
    ));
    assert!(worker_host.list_offers().is_empty());
}

#[tokio::test]
async fn live_booted_server_local_socket_offers_and_supervisor_restart_on_build_change() {
    let dir = test_tempdir();
    let data_dir = dir.path().join("data");
    let state_dir = dir.path().join("state");
    let db_path = data_dir.join("facets.sqlite");
    let (d_init, s_init) = (data_dir.clone(), state_dir.clone());
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&d_init).unwrap();
        std::fs::create_dir_all(&s_init).unwrap();
    })
    .await
    .unwrap();

    struct LiveFixtureFacet;
    impl BuiltInServerRuntimeFacet for LiveFixtureFacet {
        fn manifest(&self) -> PluginManifest {
            manifest("pi.live-fixture", &[])
        }
        fn register(&self, ctx: &mut RegisterServerCtx<'_>) -> Result<Offers, FacetError> {
            let d_rw = cap(ctx.plugin_id(), "fixture.kv", "put_get", 1);
            let d_priv = cap(ctx.plugin_id(), "fixture.kv", "admin_only", 1);
            ctx.register_capability(d_rw.clone())?;
            ctx.register_capability(d_priv.clone())?;
            ctx.register_callable(Arc::new(FnServerCallable::new(
                "fixture.kv",
                "put_get",
                false,
                |_, tx, args| {
                    let key = args.get("key").cloned().unwrap_or(json!("k"));
                    let val = args.get("val").cloned().unwrap_or(json!("v"));
                    tx.put_row("live_kv", &key, &val)?;
                    let read_back = tx.get_row("live_kv", &key)?;
                    Ok(json!({ "stored": read_back }))
                },
            )))?;
            ctx.register_callable(Arc::new(FnServerCallable::new(
                "fixture.kv",
                "admin_only",
                true,
                |_, _, _| Ok(json!({ "secret": "ok" })),
            )))?;
            Ok(Offers {
                contracts: vec![d_rw, d_priv],
                routes: Vec::new(),
                registries: Vec::new(),
            })
        }
    }

    let store1 = Arc::new(SqliteFacetStore::open(&db_path, SqliteOpenOptions::normal()).unwrap());
    let mut base_files_v1 = BTreeMap::new();
    base_files_v1.insert("crates/roam-server/src/boot.rs".to_owned(), "sha-v1".to_owned());
    let build_v1 = BaseBuildFingerprint::from_base_files("1.0.2", base_files_v1);
    let mgr1 = Arc::new(GenerationManager::new(Arc::clone(&store1), build_v1.clone()));
    let gen1 = mgr1.activate_generation(vec![Arc::new(LiveFixtureFacet)]).unwrap();

    let boot_cfg1 = ServerBootConfig {
        paths: ServerPaths {
            data_dir: data_dir.clone(),
            state_dir: state_dir.clone(),
            runtime_dir: None,
            max_sun_path_bytes: 100,
        },
        listen: ListenSpec::default(),
        no_open: true,
        epoch: None,
        version: "1.0.2".to_owned(),
        build: Some(build_v1.build_hash.clone()),
        auth: PeerAuthPolicy::current_user(),
        supervisor_pid: Some(std::process::id()),
        config: None,
    };

    let server1 = BootedServer::boot_with_generations(boot_cfg1, Arc::clone(&mgr1))
        .await
        .unwrap();
    let epoch1 = server1.epoch();
    let sock = server1.socket_path().to_path_buf();

    let list_reply = ask_socket(
        &sock,
        None,
        100,
        &LocalRequest::Command {
            name: "offers.list".to_owned(),
            args: None,
        },
        ASK_TIMEOUT,
    )
    .await
    .unwrap();
    let LocalReply::Answered(ans) = list_reply else {
        panic!("expected Answered for offers.list, got {list_reply:?}");
    };
    let LocalAnswer::Answer { value } = *ans else {
        panic!("expected Answer variant, got {ans:?}");
    };
    assert_eq!(value["generation"], json!(gen1.0));
    assert_eq!(value["offers"].as_array().unwrap().len(), 2);

    let call_reply = ask_socket(
        &sock,
        None,
        100,
        &LocalRequest::Command {
            name: "offers.call".to_owned(),
            args: Some(json!({
                "contract": "fixture.kv",
                "member": "put_get",
                "args": { "key": "live-key", "val": { "n": 99 } }
            })),
        },
        ASK_TIMEOUT,
    )
    .await
    .unwrap();
    let LocalReply::Answered(ans) = call_reply else {
        panic!("expected Answered for offers.call");
    };
    let LocalAnswer::Answer { value } = *ans else {
        panic!("expected Answer for offers.call, got {ans:?}");
    };
    assert_eq!(value["result"]["stored"], json!({ "n": 99 }));
    assert_eq!(
        store1.read_committed("live_kv", &json!("live-key")).unwrap(),
        Some(json!({ "n": 99 }))
    );

    let forged_reply = ask_socket(
        &sock,
        None,
        100,
        &LocalRequest::Command {
            name: "offers.call".to_owned(),
            args: Some(json!({
                "contract": "fixture.kv",
                "member": "admin_only",
                "caller": { "kind": "external", "claimed_id": "pi.control" },
                "args": {}
            })),
        },
        ASK_TIMEOUT,
    )
    .await
    .unwrap();
    let LocalReply::Answered(ans) = forged_reply else {
        panic!("expected Answered for forged offers.call");
    };
    assert!(matches!(*ans, LocalAnswer::Error { ref code, .. } if code == "forged_caller"));

    let mut base_files_v2 = BTreeMap::new();
    base_files_v2.insert("crates/roam-server/src/boot.rs".to_owned(), "sha-v2".to_owned());
    let build_v2 = BaseBuildFingerprint::from_base_files("1.0.2", base_files_v2);
    let plan_reply = ask_socket(
        &sock,
        None,
        100,
        &LocalRequest::Command {
            name: "apply.plan".to_owned(),
            args: Some(json!({ "next_build": build_v2 })),
        },
        ASK_TIMEOUT,
    )
    .await
    .unwrap();
    let LocalReply::Answered(ans) = plan_reply else {
        panic!("expected Answered for apply.plan");
    };
    let LocalAnswer::Answer { value } = *ans else {
        panic!("expected Answer for apply.plan, got {ans:?}");
    };
    assert_eq!(value["restart_needed"], json!(true));
    let diff: ApplyDiff = serde_json::from_value(value["diff"].clone()).unwrap();
    assert!(diff.restart_needed());

    server1.shutdown().await;
    assert_eq!(mgr1.active_generation(), None);
    assert!(mgr1.is_generation_disposed(gen1));

    let store2 = Arc::new(SqliteFacetStore::open(&db_path, SqliteOpenOptions::normal()).unwrap());
    let mgr2 = Arc::new(GenerationManager::new(Arc::clone(&store2), build_v2.clone()));
    let _gen2 = mgr2.activate_generation(vec![Arc::new(LiveFixtureFacet)]).unwrap();

    let boot_cfg2 = ServerBootConfig {
        paths: ServerPaths {
            data_dir: data_dir.clone(),
            state_dir: state_dir.clone(),
            runtime_dir: None,
            max_sun_path_bytes: 100,
        },
        listen: ListenSpec::default(),
        no_open: true,
        epoch: None,
        version: "1.0.2".to_owned(),
        build: Some(build_v2.build_hash.clone()),
        auth: PeerAuthPolicy::current_user(),
        supervisor_pid: Some(std::process::id()),
        config: None,
    };
    let server2 = BootedServer::boot_with_generations(boot_cfg2, Arc::clone(&mgr2))
        .await
        .unwrap();
    assert_eq!(server2.epoch(), epoch1 + 1);
    // Data written in server1 survived restart on disk.
    assert_eq!(
        store2.read_committed("live_kv", &json!("live-key")).unwrap(),
        Some(json!({ "n": 99 }))
    );

    let status_reply = ask_socket(server2.socket_path(), None, 100, &LocalRequest::Status, ASK_TIMEOUT)
        .await
        .unwrap();
    let LocalReply::Answered(ans) = status_reply else {
        panic!("expected Answered for Status");
    };
    match *ans {
        LocalAnswer::Running { epoch, build, .. } => {
            assert_eq!(epoch, epoch1 + 1);
            assert_eq!(build.as_deref(), Some(build_v2.build_hash.as_str()));
        }
        other => panic!("expected Running status after supervisor restart, got {other:?}"),
    }
    server2.shutdown().await;
}

#[test]
fn debug_bench_convergence_runs_cleanly() {
    let report = run_registry_bench(RegistryBenchConfig {
        calls: 100,
        warmup: 10,
        cap_p95_ms: None,
    })
    .unwrap();
    assert_eq!(report.calls, 100);
    assert_eq!(report.iterations, 100);
    assert!(report.gate_pass);
    assert!(report.p95_ms >= 0.0);
}
