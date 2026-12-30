use roam_plugins::{
    BUILTIN_PLUGIN_SLUGS, BuiltinPluginDescriptor, builtin_descriptors,
    scanner::{generate_registry, scan_builtin_slugs, validate_slug},
};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("ultron-roam-plugins-{label}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_synthetic_plugin(builtin_root: &Path, slug: &str, title: &str) {
    let dir = builtin_root.join(slug);
    fs::create_dir_all(&dir).unwrap();
    let body = format!(
        "use crate::BuiltinPluginDescriptor;\n\
         pub fn descriptor() -> BuiltinPluginDescriptor {{\n\
             BuiltinPluginDescriptor {{\n\
                 slug: {slug:?},\n\
                 id: \"pi.{slug}\",\n\
                 title: {title:?},\n\
                 version: \"1.0.2\",\n\
             }}\n\
         }}\n"
    );
    fs::write(dir.join("plugin.rs"), body).unwrap();
}

#[test]
fn compiled_builtin_registry_is_sorted_and_valid() {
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
    let descriptors = builtin_descriptors();
    let slugs: Vec<&str> = descriptors.iter().map(|d| d.slug).collect();
    assert_eq!(slugs, BUILTIN_PLUGIN_SLUGS);
    for desc in &descriptors {
        let parsed = desc.plugin_id().expect("builtin plugin id must validate");
        assert_eq!(parsed.as_str(), desc.id);
    }
}

#[test]
fn synthetic_plugin_folder_auto_registers_in_sorted_order_without_editing_shared_lists() {
    let root = temp_dir("auto-register");
    let builtin_dir = root.join("src/builtin");
    let out_file = root.join("builtin_registry.rs");
    fs::create_dir_all(&builtin_dir).unwrap();

    write_synthetic_plugin(&builtin_dir, "zeta-tool", "Zeta Tool");
    write_synthetic_plugin(&builtin_dir, "beta-view", "Beta View");
    fs::create_dir_all(builtin_dir.join("ignored-no-plugin-file")).unwrap();
    fs::write(builtin_dir.join("README.md"), "not a plugin dir").unwrap();

    let directives_before = generate_registry(&builtin_dir, &out_file, "src/builtin").unwrap();
    assert_eq!(
        scan_builtin_slugs(&builtin_dir).unwrap(),
        vec!["beta-view".to_owned(), "zeta-tool".to_owned()]
    );
    assert!(directives_before.contains(&"cargo:rerun-if-changed=src/builtin".to_owned()));
    assert!(directives_before.contains(&"cargo:rerun-if-changed=src/builtin/beta-view/plugin.rs".to_owned()));

    write_synthetic_plugin(&builtin_dir, "alpha-notes", "Alpha Notes");
    let directives_after = generate_registry(&builtin_dir, &out_file, "src/builtin").unwrap();
    assert_eq!(
        scan_builtin_slugs(&builtin_dir).unwrap(),
        vec!["alpha-notes".to_owned(), "beta-view".to_owned(), "zeta-tool".to_owned()]
    );
    assert!(directives_after.contains(&"cargo:rerun-if-changed=src/builtin/alpha-notes/plugin.rs".to_owned()));

    let harness = root.join("harness.rs");
    let bin = root.join("harness-bin");
    fs::write(
        &harness,
        format!(
            "#![forbid(unsafe_code)]\n\
             #[derive(Debug, PartialEq, Eq)]\n\
             pub struct BuiltinPluginDescriptor {{\n\
                 pub slug: &'static str,\n\
                 pub id: &'static str,\n\
                 pub title: &'static str,\n\
                 pub version: &'static str,\n\
             }}\n\
             include!({:?});\n\
             fn main() {{\n\
                 assert_eq!(BUILTIN_PLUGIN_SLUGS, &[\"alpha-notes\", \"beta-view\", \"zeta-tool\"]);\n\
                 let list = builtin_descriptors();\n\
                 let slugs: Vec<&str> = list.iter().map(|d| d.slug).collect();\n\
                 assert_eq!(slugs, BUILTIN_PLUGIN_SLUGS);\n\
             }}\n",
            out_file.to_string_lossy()
        ),
    )
    .unwrap();

    let compile = Command::new("rustc")
        .arg("--edition=2024")
        .arg(&harness)
        .arg("-o")
        .arg(&bin)
        .output()
        .expect("rustc must be available");
    assert!(
        compile.status.success(),
        "synthetic registry harness failed to compile:\n{}",
        String::from_utf8_lossy(&compile.stderr)
    );

    let run = Command::new(&bin).output().expect("harness binary must execute");
    assert!(
        run.status.success(),
        "synthetic registry harness failed:\n{}",
        String::from_utf8_lossy(&run.stderr)
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn scanner_rejects_reserved_and_malformed_plugin_slugs() {
    for bad in [
        "",
        "pi",
        "__proto__",
        "constructor",
        "prototype",
        "UpperCase",
        "bad_underscore",
        "double--dash",
        "-leading",
        "trailing-",
        "1digit-first",
    ] {
        assert!(validate_slug(bad).is_err(), "expected slug {bad:?} to be rejected");
    }

    let root = temp_dir("invalid-slug");
    let builtin_dir = root.join("src/builtin");
    fs::create_dir_all(builtin_dir.join("__proto__")).unwrap();
    fs::write(builtin_dir.join("__proto__/plugin.rs"), "").unwrap();
    assert!(scan_builtin_slugs(&builtin_dir).is_err());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn descriptor_type_remains_copy_and_safe() {
    let sample = BuiltinPluginDescriptor {
        slug: "sample",
        id: "pi.sample",
        title: "Sample",
        version: "1.0.2",
    };
    let copied = sample;
    assert_eq!(sample, copied);
    assert_eq!(copied.plugin_id().unwrap().as_str(), "pi.sample");
}

#[test]
fn compiled_builtin_runtime_factories_are_zero_unsafe_and_callable() {
    use roam_core::PluginId;
    use roam_core::plugin::CallContext;
    use roam_core::ports::plugins::CallId;
    use roam_plugins::runtime::{InMemoryChordTx, ServerRuntimeHost, WorkerRuntimeHost};
    use roam_plugins::{builtin_plugin_entries, builtin_server_facets, builtin_worker_facets};
    use serde_json::json;
    use std::sync::Arc;

    let entries = builtin_plugin_entries();
    let entry_slugs: Vec<&str> = entries.iter().map(|e| e.descriptor.slug).collect();
    assert_eq!(
        entry_slugs,
        vec![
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

    let server_facets: Vec<Arc<dyn roam_plugins::runtime::BuiltInServerRuntimeFacet>> =
        builtin_server_facets().into_iter().map(Arc::from).collect();
    assert_eq!(server_facets.len(), 44);

    let mut server_host = ServerRuntimeHost::new();
    let mut tx = InMemoryChordTx::new();
    let gen_id = server_host.activate(server_facets, &mut tx).unwrap();

    let auth_offer = server_host.resolve("pi.auth", "status").unwrap();
    let secrets_offer = server_host.resolve("pi.secrets", "health").unwrap();
    let sessions_offer = server_host.resolve("pi.sessions", "info").unwrap();
    let things_offer = server_host.resolve("pi.things", "info").unwrap();
    let caller: PluginId = "pi.control".parse().unwrap();
    let ctx = CallContext::trusted(CallId(1), caller.clone(), gen_id);

    let auth_res = server_host.invoke(&auth_offer, &ctx, &mut tx, json!({})).unwrap();
    assert_eq!(auth_res["plugin"], "pi.auth");
    assert_eq!(auth_res["plaintext_exposed"], false);
    let sec_res = server_host.invoke(&secrets_offer, &ctx, &mut tx, json!({})).unwrap();
    assert_eq!(sec_res["plugin"], "pi.secrets");
    assert_eq!(sec_res["plaintext_exposed"], false);
    let s_res = server_host.invoke(&sessions_offer, &ctx, &mut tx, json!({})).unwrap();
    assert_eq!(s_res["plugin"], "pi.sessions");
    let t_res = server_host.invoke(&things_offer, &ctx, &mut tx, json!({})).unwrap();
    assert_eq!(t_res["plugin"], "pi.things");
    for plugin_id in ["pi.coding", "pi.layout"] {
        let offer = server_host.resolve(plugin_id, "info").unwrap();
        let res = server_host.invoke(&offer, &ctx, &mut tx, json!({})).unwrap();
        assert_eq!(res["plugin"], plugin_id);
    }
    for tool_name in ["read", "write", "edit", "bash"] {
        let offer = server_host.resolve("pi.tools", tool_name).unwrap();
        let res = server_host.invoke(&offer, &ctx, &mut tx, json!({})).unwrap();
        assert_eq!(res["plugin"], "pi.tools");
        assert_eq!(res["tool"], tool_name);
    }

    let worker_facets: Vec<Arc<dyn roam_plugins::runtime::BuiltInWorkerRuntimeFacet>> =
        builtin_worker_facets().into_iter().map(Arc::from).collect();
    assert_eq!(worker_facets.len(), 9);
    let mut worker_host = WorkerRuntimeHost::new();
    let w_gen = worker_host.activate(worker_facets).unwrap();
    let w_offer = worker_host.resolve("pi.sessions.worker", "ping").unwrap();
    let w_ctx = CallContext::trusted(CallId(2), caller, w_gen);
    let w_res = worker_host.invoke(&w_offer, &w_ctx, json!({})).unwrap();
    assert_eq!(w_res["ok"], true);
}

#[test]
fn worker_runtime_host_enforces_strict_isolation_and_clean_rollback() {
    use roam_core::PluginId;
    use roam_core::plugin::FacetError;
    use roam_core::ports::plugins::{
        CapabilityDescriptor, CapabilityKind, Offers, PluginDefault, PluginManifest, PluginOrigin,
    };
    use roam_plugins::runtime::{BuiltInWorkerRuntimeFacet, RegisterWorkerCtx, WorkerRuntimeHost};
    use std::sync::Arc;

    struct RouteViolatingWorker;
    impl BuiltInWorkerRuntimeFacet for RouteViolatingWorker {
        fn manifest(&self) -> PluginManifest {
            PluginManifest {
                name: "acme.bad-worker".parse().unwrap(),
                version: "1.0.0".to_owned(),
                title: "Bad Worker".to_owned(),
                description: "Attempts HTTP route registration".to_owned(),
                icon: None,
                requires: Vec::new(),
                default: PluginDefault::On,
                origin: Some(PluginOrigin::Yours),
            }
        }
        fn register(&self, ctx: &mut RegisterWorkerCtx<'_>) -> Result<Offers, FacetError> {
            ctx.try_register_route("/admin/secret")?;
            Ok(Offers::default())
        }
    }

    struct TxViolatingWorker;
    impl BuiltInWorkerRuntimeFacet for TxViolatingWorker {
        fn manifest(&self) -> PluginManifest {
            PluginManifest {
                name: "acme.tx-worker".parse().unwrap(),
                version: "1.0.0".to_owned(),
                title: "Tx Worker".to_owned(),
                description: "Attempts server ChordTxHandle access".to_owned(),
                icon: None,
                requires: Vec::new(),
                default: PluginDefault::On,
                origin: Some(PluginOrigin::Yours),
            }
        }
        fn register(&self, ctx: &mut RegisterWorkerCtx<'_>) -> Result<Offers, FacetError> {
            ctx.try_access_chord_tx()?;
            Ok(Offers::default())
        }
    }

    struct ReturnedRouteWorker;
    impl BuiltInWorkerRuntimeFacet for ReturnedRouteWorker {
        fn manifest(&self) -> PluginManifest {
            PluginManifest {
                name: "acme.returned-route".parse().unwrap(),
                version: "1.0.0".to_owned(),
                title: "Returned Route Worker".to_owned(),
                description: "Returns HTTP route in Offers".to_owned(),
                icon: None,
                requires: Vec::new(),
                default: PluginDefault::On,
                origin: Some(PluginOrigin::Yours),
            }
        }
        fn register(&self, ctx: &mut RegisterWorkerCtx<'_>) -> Result<Offers, FacetError> {
            let cap = CapabilityDescriptor {
                plugin: ctx.plugin_id().clone(),
                contract: "acme.w".to_owned(),
                version: 1,
                fingerprint: "w-v1".to_owned(),
                kind: CapabilityKind::Method,
                member: "op".to_owned(),
                grant_tick: None,
                schema: None,
            };
            ctx.register_capability(cap.clone())?;
            Ok(Offers {
                contracts: vec![cap],
                routes: vec!["/illegal".to_owned()],
                registries: Vec::new(),
            })
        }
    }

    let mut host = WorkerRuntimeHost::new();
    let err1 = host.activate(vec![Arc::new(RouteViolatingWorker)]).unwrap_err();
    assert!(matches!(err1, FacetError::WorkerIsolationViolation { .. }));
    assert!(host.list_offers().is_empty());

    let err2 = host.activate(vec![Arc::new(TxViolatingWorker)]).unwrap_err();
    assert!(matches!(err2, FacetError::WorkerIsolationViolation { .. }));
    assert!(host.list_offers().is_empty());

    let err3 = host.activate(vec![Arc::new(ReturnedRouteWorker)]).unwrap_err();
    assert!(matches!(err3, FacetError::WorkerIsolationViolation { .. }));
    assert!(host.list_offers().is_empty());
    assert_eq!(host.active_generation(), None);
    let _: PluginId = "acme.bad-worker".parse().unwrap();
}

#[test]
fn runtime_registry_generator_emits_typed_factory_symbols() {
    use roam_plugins::scanner::generate_runtime_registry;
    let root = temp_dir("runtime-factories");
    let builtin_dir = root.join("src/builtin");
    let out_file = root.join("builtin_registry.rs");
    fs::create_dir_all(&builtin_dir).unwrap();
    write_synthetic_plugin(&builtin_dir, "zeta-tool", "Zeta Tool");
    write_synthetic_plugin(&builtin_dir, "alpha-core", "Alpha Core");

    let directives = generate_runtime_registry(&builtin_dir, &out_file, "src/builtin").unwrap();
    assert!(directives.iter().any(|d| d.contains("alpha-core/plugin.rs")));
    let generated = fs::read_to_string(&out_file).unwrap();
    assert!(generated.contains("pub fn builtin_plugin_entries()"));
    assert!(generated.contains("pub fn builtin_server_facets()"));
    assert!(generated.contains("pub fn builtin_worker_facets()"));
    assert!(!generated.contains("unsafe"));
    let _ = fs::remove_dir_all(&root);
}
