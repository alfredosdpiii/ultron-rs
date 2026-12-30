use roam_cli::paths::PathEnv;
use roam_cli::run_cli;
use serde_json::{Value, json};
use tempfile::TempDir;

fn make_tempdir() -> TempDir {
    for var in ["TMPDIR", "XDG_RUNTIME_DIR"] {
        if let Some(val) = std::env::var_os(var) {
            let p = std::path::PathBuf::from(val);
            if p.is_dir() {
                return TempDir::new_in(p).expect("tempdir");
            }
        }
    }
    TempDir::new_in("/var/tmp").expect("tempdir")
}

fn test_env(home: &std::path::Path) -> PathEnv {
    PathEnv::from_env_lookup(home.to_path_buf(), home.to_path_buf(), &|_| None)
}

fn s(items: &[&str]) -> Vec<String> {
    items.iter().map(|v| (*v).to_owned()).collect()
}

#[test]
fn plugin_new_and_check_offline_roundtrip_and_invalid_diagnostics() {
    let home = make_tempdir();
    let external_root = make_tempdir();
    let plugin_dir = external_root.path().join("acme-tally");
    let env = test_env(home.path());

    let new_out = run_cli(
        &s(&[
            "plugin",
            "new",
            plugin_dir.to_str().expect("utf8 path"),
            "--name",
            "acme.tally",
            "--title",
            "Acme Tally",
            "--json",
        ]),
        &env,
    );
    assert_eq!(new_out.exit_code, 0, "stderr: {}", new_out.stderr);
    let report: Value = serde_json::from_str(&new_out.stdout).expect("json report");
    assert_eq!(report["ok"], json!(true));
    assert_eq!(report["name"], json!("acme.tally"));
    assert!(report["warning"].as_str().is_some_and(|w| w.contains("trusted")));

    let check_ok = run_cli(
        &s(&["plugin", "check", plugin_dir.to_str().expect("utf8 path"), "--json"]),
        &env,
    );
    assert_eq!(check_ok.exit_code, 0, "stdout: {}", check_ok.stdout);
    let findings: Vec<Value> = serde_json::from_str(&check_ok.stdout).expect("findings json");
    assert!(findings.is_empty(), "expected 0 findings, got {findings:?}");

    let bad_ns_dir = external_root.path().join("pi-bad");
    let bad_new = run_cli(
        &s(&[
            "plugin",
            "new",
            bad_ns_dir.to_str().expect("utf8 path"),
            "--name",
            "pi.secret",
            "--json",
        ]),
        &env,
    );
    assert_eq!(bad_new.exit_code, 1);

    let nested_dir = plugin_dir.join("nested-child");
    std::fs::create_dir_all(&nested_dir).expect("mkdir nested");
    for rel in [
        "plugin.json",
        "package.json",
        "plugin.mjs",
        "server.mjs",
        "worker.mjs",
        "web.mjs",
    ] {
        std::fs::copy(plugin_dir.join(rel), nested_dir.join(rel)).expect("copy file");
    }

    let check_nested = run_cli(
        &s(&["plugin", "check", nested_dir.to_str().expect("utf8 path"), "--json"]),
        &env,
    );
    assert_eq!(check_nested.exit_code, 1);
    assert!(check_nested.stdout.contains("root nesting violation"));

    let bad_deps_dir = external_root.path().join("bad-deps");
    let _ = run_cli(
        &s(&[
            "plugin",
            "new",
            bad_deps_dir.to_str().expect("utf8 path"),
            "--name",
            "acme.baddeps",
            "--json",
        ]),
        &env,
    );
    let mut pkg: Value =
        serde_json::from_str(&std::fs::read_to_string(bad_deps_dir.join("package.json")).expect("read pkg"))
            .expect("parse pkg");
    pkg["dependencies"] = json!({ "react": "19.1.0", "@earendil-works/pi-roam": "1.0.2" });
    std::fs::write(
        bad_deps_dir.join("package.json"),
        serde_json::to_string_pretty(&pkg).expect("ser pkg"),
    )
    .expect("write pkg");

    let check_bad_deps = run_cli(
        &s(&["plugin", "check", bad_deps_dir.to_str().expect("utf8 path"), "--json"]),
        &env,
    );
    assert_eq!(check_bad_deps.exit_code, 1);
    assert!(check_bad_deps.stdout.contains("host package"));

    let mut man: Value =
        serde_json::from_str(&std::fs::read_to_string(bad_deps_dir.join("plugin.json")).expect("read man"))
            .expect("parse man");
    man["name"] = json!("pi.reserved");
    std::fs::write(
        bad_deps_dir.join("plugin.json"),
        serde_json::to_string_pretty(&man).expect("ser man"),
    )
    .expect("write man");

    let check_reserved = run_cli(
        &s(&["plugin", "check", bad_deps_dir.to_str().expect("utf8 path"), "--json"]),
        &env,
    );
    assert_eq!(check_reserved.exit_code, 1);
    assert!(check_reserved.stdout.contains("reserved-namespace"));
}
