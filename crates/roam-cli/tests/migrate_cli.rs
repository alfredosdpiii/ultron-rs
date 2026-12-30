//! Live compiled CLI E2E tests for `ultron roam migrate` and `ultron-roam migrate`.

use roam_cli::args::{Command, parse_roam_args};
use roam_cli::paths::{InstanceSelector, PathEnv};
use roam_cli::run_cli;
use roam_server::boot::{BootedServer, ListenSpec, ServerBootConfig, ServerPaths};
use roam_server::import::fixtures::{
    build_supported_pre_reset_fixture, build_unknown_future_schema_fixture, digest_directory,
};
use roam_server::import::{RoamMigrationReport, SourceVersionClass, inspect_source_readonly, open_readonly_sqlite};
use roam_server::lease::PeerAuthPolicy;
use std::path::{Path, PathBuf};
use std::process::Command as ProcessCommand;

fn sv(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn test_env(root: &Path) -> PathEnv {
    PathEnv::from_lookup(
        roam_cli::paths::HostPlatform::Linux,
        root.join("home"),
        root.to_path_buf(),
        1000,
        1000,
        &|_| None,
    )
}

#[test]
fn parse_migrate_args_supports_pi_dir_from_dry_run_and_json() {
    let cmd = parse_roam_args(&sv(&[
        "migrate",
        "--pi",
        "alpha",
        "--from",
        "/var/legacy",
        "--dry-run",
        "--json",
    ]))
    .expect("parse migrate");
    let Command::Migrate(m) = cmd else {
        panic!("expected Command::Migrate");
    };
    assert_eq!(m.selector, InstanceSelector::Named("alpha".parse().expect("pi name")));
    assert_eq!(m.from, Some(PathBuf::from("/var/legacy")));
    assert!(m.dry_run);
    assert!(m.json);
    assert!(!m.ultron_branding);

    let cmd2 = parse_roam_args(&sv(&["migrate", "--dir", "/var/portable"])).expect("parse dir");
    let Command::Migrate(m2) = cmd2 else {
        panic!("expected Command::Migrate");
    };
    assert_eq!(
        m2.selector,
        InstanceSelector::PortableDir(PathBuf::from("/var/portable"))
    );
    assert!(!m2.dry_run);
    assert!(!m2.json);
}

#[tokio::test]
async fn live_cli_e2e_dry_run_migrate_reopen_and_boot_session_graph() {
    let tmp = test_tempdir();
    let env = test_env(tmp.path());
    let data = tmp.path().join("disposable-pi");
    let state = tmp.path().join("disposable-state");
    let fixture = build_supported_pre_reset_fixture(&data).expect("build fixture");
    let before = digest_directory(&data).expect("digest before");

    // 1. Exercise `ultron roam migrate --dry-run --json` via shared `run_cli` dispatcher.
    let dry_out = run_cli(
        &sv(&["migrate", "--dir", data.to_str().expect("utf8"), "--dry-run", "--json"]),
        &env,
    );
    assert_eq!(dry_out.exit_code, 0, "stderr: {}", dry_out.stderr);
    let dry_report: RoamMigrationReport = serde_json::from_str(&dry_out.stdout).expect("parse dry json");
    assert!(dry_report.dry_run);
    assert!(dry_report.backup_dir.is_none());
    assert_eq!(digest_directory(&data).expect("digest after dry"), before);

    // 2. Exercise compiled `ultron-roam` binary for real migration.
    let bin = env!("CARGO_BIN_EXE_ultron-roam");
    let output = ProcessCommand::new(bin)
        .args(["migrate", "--dir", data.to_str().expect("utf8"), "--json"])
        .env("HOME", tmp.path().join("home"))
        .output()
        .expect("run compiled ultron-roam migrate");
    assert!(
        output.status.success(),
        "ultron-roam migrate failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let real_report: RoamMigrationReport = serde_json::from_slice(&output.stdout).expect("parse compiled migrate json");
    assert!(!real_report.dry_run);
    let backup = PathBuf::from(real_report.backup_dir.as_deref().expect("backup dir retained"));
    assert!(backup.exists());
    assert_eq!(digest_directory(&backup).expect("backup digest"), before);
    assert_eq!(
        inspect_source_readonly(&data).expect("v1"),
        SourceVersionClass::AlreadyV1
    );

    // 3. Reopen twice (idempotent repeat via compiled binary).
    for _ in 0..2 {
        let again = ProcessCommand::new(bin)
            .args(["migrate", "--dir", data.to_str().expect("utf8"), "--json"])
            .env("HOME", tmp.path().join("home"))
            .output()
            .expect("repeat migrate");
        assert!(again.status.success());
        let rep: RoamMigrationReport = serde_json::from_slice(&again.stdout).expect("parse repeat json");
        assert!(rep.already_migrated);
    }

    // 4. Boot the migrated disposable instance and verify session graph & branch history open cleanly.
    let cfg = ServerBootConfig {
        paths: ServerPaths {
            data_dir: data.clone(),
            state_dir: state,
            runtime_dir: None,
            max_sun_path_bytes: 100,
        },
        listen: ListenSpec::default(),
        no_open: true,
        epoch: None,
        version: "1.0.2".to_owned(),
        build: None,
        auth: PeerAuthPolicy::current_user(),
        supervisor_pid: None,
        config: None,
    };
    let server = BootedServer::boot(cfg).await.expect("migrated instance boots cleanly");
    assert!(server.port() > 0);
    server.shutdown().await;

    let conn = open_readonly_sqlite(&data.join("server/store.sqlite")).expect("open migrated server db");
    let mut stmt = conn
        .prepare(r#"SELECT sessionId, branch FROM "pi.sessions.store:pi.sessions.graph" ORDER BY sessionId ASC"#)
        .expect("query session graph");
    let rows: Vec<(String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .expect("map")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect");
    assert_eq!(rows.len(), fixture.expected_sessions.len());
    assert!(rows.iter().any(|(s, b)| s == "sess-root" && b == "main"));
    assert!(rows.iter().any(|(s, b)| s == "sess-branch-1" && b == "feature/import"));

    let worker_conn =
        open_readonly_sqlite(&data.join("workers/sess-root/store.sqlite")).expect("open migrated worker db");
    let branch_turns: i64 = worker_conn
        .query_row(
            r#"SELECT COUNT(*) FROM "pi.sessions.store:pi.sessions.branch_history""#,
            [],
            |r| r.get(0),
        )
        .expect("count branch turns");
    assert_eq!(branch_turns, 2);
}

#[test]
fn live_cli_e2e_refuses_unknown_schema_with_zero_writes() {
    let tmp = test_tempdir();
    let data = tmp.path().join("unknown-pi");
    build_unknown_future_schema_fixture(&data).expect("build unknown");
    let before = digest_directory(&data).expect("digest before");

    let bin = env!("CARGO_BIN_EXE_ultron-roam");
    let output = ProcessCommand::new(bin)
        .args(["migrate", "--dir", data.to_str().expect("utf8")])
        .env("HOME", tmp.path().join("home"))
        .output()
        .expect("run compiled ultron-roam migrate");
    assert!(!output.status.success(), "unknown schema must exit non-zero");
    assert_eq!(digest_directory(&data).expect("digest unchanged"), before);
}

fn test_tempdir() -> tempfile::TempDir {
    for var in ["XDG_RUNTIME_DIR", "ULTRON_TMPDIR"] {
        if let Some(val) = std::env::var_os(var) {
            let path = std::path::PathBuf::from(val);
            if path.is_dir() && path.as_os_str().len() < 48 {
                return tempfile::TempDir::new_in(path).expect("tempdir");
            }
        }
    }
    let path = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&path).expect("mkdir target tmp");
    tempfile::TempDir::new_in(path).expect("tempdir")
}
