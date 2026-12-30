use roam_server::js::ThirdPartyNodeHost;
use roam_server::{
    ApplyAuthority, ApplyDiff, ApplyEngine, ApplyError, ApplySnapshot, PluginFileTree, classify_apply_diff,
};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

fn write_file_sync(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("mkdir parent");
    }
    std::fs::write(path, content).expect("write test file");
}

fn write_three_facet_plugin(dir: &Path, plugin_id: &str, step: i64, web_label: &str) {
    let manifest = json!({
        "name": plugin_id,
        "version": "0.1.0",
        "title": "Three Facet Fixture",
        "description": "Live apply test fixture",
        "requires": [],
        "schemaVersion": 1
    });
    write_file_sync(
        &dir.join("plugin.json"),
        &serde_json::to_string_pretty(&manifest).expect("manifest json"),
    );
    write_file_sync(
        &dir.join("package.json"),
        &serde_json::to_string_pretty(&json!({
            "name": plugin_id.replace('.', "-"),
            "version": "0.1.0",
            "private": true,
            "type": "module",
            "exports": {
                ".": "./plugin.mjs",
                "./server": "./server.mjs",
                "./worker": "./worker.mjs",
                "./web": "./web.mjs"
            }
        }))
        .expect("package json"),
    );
    write_file_sync(
        &dir.join("plugin.mjs"),
        "import { registerServer } from \"./server.mjs\";\n\
         import { registerWorker } from \"./worker.mjs\";\n\
         export function register(api) {\n\
           registerServer(api);\n\
           registerWorker(api);\n\
         }\n",
    );
    write_file_sync(
        &dir.join("server.mjs"),
        &format!(
            "export function registerServer(api) {{\n\
               api.registerAction(\"bump\", async (payload, ctx) => {{\n\
                 const prev = Number((await ctx.read(\"count\")) ?? 0);\n\
                 const delta = typeof payload?.delta === \"number\" ? payload.delta : {step};\n\
                 const next = prev + delta;\n\
                 await ctx.call(\"set\", {{ key: \"count\", value: next }});\n\
                 return {{ count: next, step: {step} }};\n\
               }});\n\
             }}\n"
        ),
    );
    write_file_sync(
        &dir.join("worker.mjs"),
        &format!(
            "export function registerWorker(api) {{\n\
               api.registerOffer(\"summarize\", async (payload) => {{\n\
                 const count = typeof payload?.count === \"number\" ? payload.count : 0;\n\
                 return {{ label: `count=${{count}} step={step}`, count }};\n\
               }});\n\
             }}\n"
        ),
    );
    write_file_sync(&dir.join("web.mjs"), &format!("export const LABEL = {web_label:?};\n"));
}

fn make_tree(plugin_id: &str, is_builtin_rust: bool, schema_version: u32, files: &[(&str, &str)]) -> PluginFileTree {
    PluginFileTree {
        plugin_id: plugin_id.to_owned(),
        plugin_dir: PathBuf::from(plugin_id),
        schema_version,
        is_builtin_rust,
        files: files.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect(),
    }
}

#[test]
fn diff_classification_covers_noop_live_reload_mixed_and_restart_required() {
    let mut base = ApplySnapshot::new("1.0.2");
    base.base_files.insert(
        "crates/roam-plugins/src/builtin/control/plugin.rs".to_owned(),
        "h1".to_owned(),
    );
    base.plugins.insert(
        "acme.live".to_owned(),
        make_tree("acme.live", false, 1, &[("plugin.json", "m1"), ("server.mjs", "s1")]),
    );

    assert_eq!(classify_apply_diff(&base, &base), ApplyDiff::NoOp);

    let mut next_live = base.clone();
    next_live.plugins.insert(
        "acme.live".to_owned(),
        make_tree(
            "acme.live",
            false,
            1,
            &[("plugin.json", "m1"), ("server.mjs", "s2"), ("helper.mjs", "n1")],
        ),
    );
    match classify_apply_diff(&base, &next_live) {
        ApplyDiff::LiveReload {
            affected_plugins,
            changed_paths,
            ..
        } => {
            assert_eq!(affected_plugins, vec!["acme.live".to_owned()]);
            assert!(changed_paths.contains(&"acme.live/server.mjs".to_owned()));
            assert!(changed_paths.contains(&"acme.live/helper.mjs".to_owned()));
        }
        other => panic!("expected LiveReload, got {other:?}"),
    }

    let mut mixed = next_live.clone();
    mixed.base_files.insert(
        "crates/roam-plugins/src/builtin/control/plugin.rs".to_owned(),
        "h2".to_owned(),
    );
    match classify_apply_diff(&base, &mixed) {
        ApplyDiff::RestartRequired { restart_paths, .. } => {
            assert_eq!(
                restart_paths,
                vec!["crates/roam-plugins/src/builtin/control/plugin.rs".to_owned()]
            );
        }
        other => panic!("expected RestartRequired for mixed diff, got {other:?}"),
    }

    let mut schema_bump = base.clone();
    schema_bump.plugins.insert(
        "acme.live".to_owned(),
        make_tree("acme.live", false, 2, &[("plugin.json", "m2"), ("server.mjs", "s1")]),
    );
    assert!(classify_apply_diff(&base, &schema_bump).restart_needed());
}

#[tokio::test]
async fn live_reload_advances_generation_keeps_pid_and_aborts_broken_or_crashed_guest() {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let plugin_dir = tmp.path().join("acme-live");
    write_three_facet_plugin(&plugin_dir, "acme.live", 1, "v1");

    let host = Arc::new(ThirdPartyNodeHost::discover().expect("discover guest host"));
    host.load_plugin_dir(&plugin_dir).await.expect("load initial plugin");

    let engine = ApplyEngine::new(tmp.path().join("data"), "1.0.2", Some(Arc::clone(&host)), None);
    engine
        .register_plugin_dirs(std::slice::from_ref(&plugin_dir))
        .expect("register plugin");
    let owner = ApplyAuthority::Owner {
        person_id: "owner-1".to_owned(),
    };
    let initial_pid = std::process::id();

    let noop = engine.apply_from_disk(&owner).await.expect("noop apply");
    assert_eq!(noop.status, "no_op");
    assert_eq!(noop.generation_id, "gen_1");
    assert_eq!(noop.server_pid, initial_pid);

    write_three_facet_plugin(&plugin_dir, "acme.live", 5, "v2");
    write_file_sync(&plugin_dir.join("extra.mjs"), "export const EXTRA = 1;\n");
    let reloaded = engine.apply_from_disk(&owner).await.expect("live reload");
    assert_eq!(reloaded.status, "live_reload");
    assert_eq!(reloaded.generation_id, "gen_2");
    assert_eq!(reloaded.server_pid, initial_pid);
    assert_eq!(reloaded.affected_plugins, vec!["acme.live".to_owned()]);

    let second = engine.apply_from_disk(&owner).await.expect("second apply");
    assert_eq!(second.status, "no_op");
    assert_eq!(second.generation_id, "gen_2");

    let act = host
        .invoke_action("acme.live", "bump", json!({}))
        .await
        .expect("invoke bumped action");
    assert_eq!(act.result["step"], 5);

    write_file_sync(&plugin_dir.join("web.mjs"), "export const BROKEN = (((;\n");
    let err = engine
        .apply_from_disk(&owner)
        .await
        .expect_err("syntax error must fail");
    assert!(matches!(err, ApplyError::ValidationFailed(_)));
    assert_eq!(engine.diagnostics().generation_id, "gen_2");
    let still_ok = host
        .invoke_action("acme.live", "bump", json!({}))
        .await
        .expect("old gen must still serve calls");
    assert_eq!(still_ok.result["step"], 5);

    write_file_sync(&plugin_dir.join("web.mjs"), "export const LABEL = \"v3\";\n");
    write_file_sync(
        &plugin_dir.join("server.mjs"),
        "throw new Error(\"guest crash during load\");\n",
    );
    let crash_err = engine
        .apply_from_disk(&owner)
        .await
        .expect_err("crashing guest must abort staged generation");
    assert!(matches!(crash_err, ApplyError::ValidationFailed(_)));
    assert_eq!(engine.diagnostics().generation_id, "gen_2");
    let still_ok2 = host
        .invoke_action("acme.live", "bump", json!({}))
        .await
        .expect("old gen must survive crashed staged guest");
    assert_eq!(still_ok2.result["step"], 5);

    host.dispose_all().await;
}

#[tokio::test]
async fn owner_gating_work_policy_protected_plugin_and_owner_loss() {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let plugin_dir = tmp.path().join("acme-prot");
    write_three_facet_plugin(&plugin_dir, "acme.prot", 1, "v1");

    let engine = ApplyEngine::new(tmp.path().join("data"), "1.0.2", None, None);
    engine
        .register_plugin_dirs(std::slice::from_ref(&plugin_dir))
        .expect("register");
    engine.register_protected_plugin("acme.prot");

    let member = ApplyAuthority::Member {
        person_id: "m1".to_owned(),
    };
    let lost = ApplyAuthority::OwnerLost {
        person_id: "o1".to_owned(),
    };
    let agent_denied = ApplyAuthority::AgentWork {
        workspace: "ws".to_owned(),
        allow_apply: false,
        allow_new: false,
    };
    let agent_allowed = ApplyAuthority::AgentWork {
        workspace: "ws".to_owned(),
        allow_apply: true,
        allow_new: true,
    };
    let owner = ApplyAuthority::Owner {
        person_id: "o1".to_owned(),
    };

    assert!(matches!(
        engine.apply_from_disk(&member).await,
        Err(ApplyError::OwnerRequired(_))
    ));
    assert!(matches!(
        engine.apply_from_disk(&lost).await,
        Err(ApplyError::OwnerLost(_))
    ));
    assert!(matches!(
        engine.apply_from_disk(&agent_denied).await,
        Err(ApplyError::WorkPolicyDenied(_))
    ));
    assert!(matches!(
        agent_denied.check_agent_new(),
        Err(ApplyError::WorkPolicyDenied(_))
    ));
    assert!(agent_allowed.check_agent_new().is_ok());
    assert!(matches!(
        engine.request_restart(&agent_allowed, None),
        Err(ApplyError::OwnerRequired(_))
    ));
    assert!(matches!(
        engine.request_restart(&lost, None),
        Err(ApplyError::OwnerLost(_))
    ));

    write_three_facet_plugin(&plugin_dir, "acme.prot", 2, "v2");
    assert!(matches!(
        engine.apply_from_disk(&owner).await,
        Err(ApplyError::ProtectedPlugin(_))
    ));
}

#[tokio::test]
async fn quiesce_in_flight_calls_migration_race_concurrent_apply_and_supervisor_restart() {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let plugin_dir = tmp.path().join("acme-q");
    let base_dir = tmp.path().join("base-watch");
    write_file_sync(&base_dir.join("server.rs"), "fn v1() {}\n");
    write_three_facet_plugin(&plugin_dir, "acme.q", 1, "v1");

    let engine = Arc::new(
        ApplyEngine::new(tmp.path().join("data"), "1.0.2", None, None).with_quiesce_timeout(Duration::from_millis(500)),
    );
    engine
        .set_base_watch_dir(Some(base_dir.clone()))
        .expect("set base watch");
    engine
        .register_plugin_dirs(std::slice::from_ref(&plugin_dir))
        .expect("register");
    let owner = ApplyAuthority::Owner {
        person_id: "o1".to_owned(),
    };

    write_three_facet_plugin(&plugin_dir, "acme.q", 2, "v2");
    let guard = engine.track_in_flight_call();
    let releaser = tokio::spawn(async move {
        tokio::task::yield_now().await;
        drop(guard);
    });
    let outcome = engine.apply_from_disk(&owner).await.expect("quiesce and publish");
    releaser.await.expect("join releaser");
    assert_eq!(outcome.generation_id, "gen_2");
    assert_eq!(engine.diagnostics().drained_generations, 1);

    write_three_facet_plugin(&plugin_dir, "acme.q", 3, "v3");
    let guard2 = engine.track_in_flight_call();
    let eng_race = Arc::clone(&engine);
    let racer = tokio::spawn(async move {
        while eng_race.applying_status().as_ref().map(|s| s.on.as_str()) != Some("quiescing in-flight calls") {
            tokio::task::yield_now().await;
        }
        eng_race.bump_schema_epoch();
        drop(guard2);
    });
    let race_err = engine
        .apply_from_disk(&owner)
        .await
        .expect_err("migration race must abort");
    racer.await.expect("join racer");
    assert!(matches!(race_err, ApplyError::MigrationRace(_)));
    assert_eq!(engine.diagnostics().generation_id, "gen_2");

    let (r1, r2) = tokio::join!(engine.apply_from_disk(&owner), engine.apply_from_disk(&owner));
    let mut statuses = vec![r1.expect("r1").status, r2.expect("r2").status];
    statuses.sort();
    assert_eq!(statuses, vec!["live_reload".to_owned(), "no_op".to_owned()]);
    assert_eq!(engine.diagnostics().generation_id, "gen_3");

    write_file_sync(&base_dir.join("server.rs"), "fn v2() {}\n");
    let base_out = engine.apply_from_disk(&owner).await.expect("base apply");
    assert_eq!(base_out.status, "restart_required");
    assert_eq!(base_out.generation_id, "gen_3");
    assert_eq!(base_out.restart_needed, vec!["server.rs".to_owned()]);

    let mut sup_rx = engine.supervisor().subscribe();
    let rec = engine.request_restart(&owner, None).expect("owner restart");
    assert!(rec.drained);
    assert_eq!(rec.restart_paths, vec!["server.rs".to_owned()]);
    sup_rx.changed().await.expect("supervisor notified");
    assert_eq!(
        sup_rx.borrow().as_ref().map(|r| r.previous_pid),
        Some(std::process::id())
    );
}
