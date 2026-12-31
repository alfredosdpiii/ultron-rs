use roam_data::import_fixtures::{
    LOCKED_SECRET_SENTINEL, LOCKED_TOKEN_SENTINEL, build_behind_pre_reset_fixture, build_corrupted_sqlite_fixture,
    build_id_collision_fixture, build_interrupted_staging_fixture, build_large_scale_fixture,
    build_latest_v1_pin_fixture, build_locked_secret_fixture, build_missing_plugin_schema_fixture,
    build_supported_older_versioned_fixture, build_supported_pre_reset_fixture, build_unknown_future_schema_fixture,
    build_user_plugin_preserved_fixture, digest_directory,
};
use roam_server::boot::{BootError, BootedServer, ListenSpec, ServerBootConfig, ServerPaths};
use roam_server::import::{
    MigrateError, MigrateOptions, OwnerGapKind, SourceVersionClass, inspect_source_readonly, migrate_data_dir,
    migrate_ultron_branding,
};
use roam_server::lease::PeerAuthPolicy;
use rusqlite::Connection;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::time::Instant;

const FIXED_NOW_MS: u64 = 1_766_331_012_000;

fn count_rows(db: &Path, table: &str) -> i64 {
    let conn = Connection::open(db).expect("open db");
    let sql = format!(r#"SELECT COUNT(*) FROM "{table}""#);
    conn.query_row(&sql, [], |r| r.get(0)).expect("count rows")
}

fn table_exists(db: &Path, table: &str) -> bool {
    let conn = Connection::open(db).expect("open db");
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [table],
        |r| r.get::<_, i64>(0),
    )
    .is_ok()
}

#[test]
fn migrate_supported_pre_reset_dry_run_then_real_and_repeat() {
    let tmp = test_tempdir();
    let data = tmp.path().join("pi-data");
    build_supported_pre_reset_fixture(&data).expect("build fixture");
    let before = digest_directory(&data).expect("digest before");

    let dry = migrate_data_dir(&data, &MigrateOptions::dry_run_now(FIXED_NOW_MS)).expect("dry run");
    assert!(dry.dry_run);
    assert!(dry.backup_dir.is_none());
    assert!(!dry.already_migrated);
    assert_eq!(dry.stores.len(), 2);
    assert!(!tmp.path().join("pi-data.migrating").exists());
    assert_eq!(digest_directory(&data).expect("digest after dry"), before);

    let real = migrate_data_dir(&data, &MigrateOptions::real_now(FIXED_NOW_MS)).expect("real migrate");
    assert!(!real.dry_run);
    let backup_path = Path::new(real.backup_dir.as_deref().expect("backup dir retained"));
    assert!(backup_path.exists());
    assert!(
        backup_path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("pi-data.pre-reset-"))
    );
    assert_eq!(digest_directory(backup_path).expect("backup digest"), before);

    let server_db = data.join("server/store.sqlite");
    assert_eq!(
        inspect_source_readonly(&data).expect("inspect"),
        SourceVersionClass::AlreadyV1
    );
    assert_eq!(count_rows(&server_db, "chord_outbox"), 0);
    assert!(!table_exists(&server_db, "pi.notes.store:pi.notes.items"));
    assert!(!table_exists(
        &server_db,
        "pi.markdown-documents.store:pi.markdown-documents.versions"
    ));
    assert!(!table_exists(&server_db, "pi.things.store:pi.things.secrets"));
    assert!(table_exists(&server_db, "pi.things.store:pi.things.records"));
    assert_eq!(count_rows(&server_db, "pi.things.store:pi.things.records"), 2);
    assert_eq!(count_rows(&server_db, "pi.sessions.store:pi.sessions.graph"), 2);
    assert_eq!(count_rows(&server_db, "pi.things.store:pi.things.roles"), 1);
    assert!(!data.join("backup/target-radius").exists());
    assert!(data.join("backup/pause.json").exists());

    let repeat = migrate_data_dir(&data, &MigrateOptions::real_now(FIXED_NOW_MS + 1000)).expect("repeat");
    assert!(repeat.already_migrated);
    assert!(repeat.backup_dir.is_none());
}

#[test]
fn migrate_older_versioned_fixture_upgrades_legacy_docs_and_providers() {
    let tmp = test_tempdir();
    let data = tmp.path().join("older");
    build_supported_older_versioned_fixture(&data).expect("build older");

    let report = migrate_data_dir(&data, &MigrateOptions::real_now(FIXED_NOW_MS)).expect("migrate older");
    assert!(report.owner_gaps.iter().any(|g| g.kind == OwnerGapKind::LegacyMigrated));

    let conn = Connection::open(data.join("server/store.sqlite")).expect("open");
    let provider_count: i64 = conn
        .query_row(
            r#"SELECT COUNT(*) FROM "pi.providers.model-providers:pi.providers.model-providers""#,
            [],
            |r| r.get(0),
        )
        .expect("providers");
    assert_eq!(provider_count, 1);

    let mcp_content: String = conn
        .query_row("SELECT content FROM chord_revisions WHERE document_id = 10", [], |r| {
            r.get(0)
        })
        .expect("mcp doc");
    assert!(mcp_content.contains(r#""life":"legacy""#));

    let sess_content: String = conn
        .query_row("SELECT content FROM chord_revisions WHERE document_id = 11", [], |r| {
            r.get(0)
        })
        .expect("sess doc");
    assert!(sess_content.contains(r#""main":"1""#));

    let harness_content: String = conn
        .query_row("SELECT content FROM chord_revisions WHERE document_id = 12", [], |r| {
            r.get(0)
        })
        .expect("harness doc");
    assert!(harness_content.contains("ask_elevation"));
    assert!(!harness_content.contains("ask_role"));
}

#[test]
fn migrate_latest_v1_pin_is_idempotent_with_zero_writes() {
    let tmp = test_tempdir();
    let data = tmp.path().join("v1");
    build_latest_v1_pin_fixture(&data).expect("build v1");
    let before = digest_directory(&data).expect("before");

    let report = migrate_data_dir(&data, &MigrateOptions::real_now(FIXED_NOW_MS)).expect("v1 noop");
    assert!(report.already_migrated);
    assert!(report.backup_dir.is_none());
    assert_eq!(digest_directory(&data).expect("after"), before);
}

#[test]
fn migrate_readonly_source_directory_never_mutated() {
    let tmp = test_tempdir();
    let src = tmp.path().join("readonly-src");
    let dst = tmp.path().join("writable-dst");
    build_supported_pre_reset_fixture(&src).expect("build src");
    let before = digest_directory(&src).expect("digest src");

    fs::set_permissions(src.join("server/store.sqlite"), fs::Permissions::from_mode(0o444)).expect("chmod db");
    fs::set_permissions(src.join("server"), fs::Permissions::from_mode(0o555)).expect("chmod server");
    fs::set_permissions(&src, fs::Permissions::from_mode(0o555)).expect("chmod root");

    let dry_opts = MigrateOptions {
        dry_run: true,
        from_dir: Some(src.clone()),
        now_ms: FIXED_NOW_MS,
        simulate_swap_failure: false,
    };
    let dry = migrate_data_dir(&dst, &dry_opts).expect("dry from readonly");
    assert!(dry.dry_run);
    assert!(!dst.exists());

    let real_opts = MigrateOptions {
        dry_run: false,
        from_dir: Some(src.clone()),
        now_ms: FIXED_NOW_MS,
        simulate_swap_failure: false,
    };
    let real = migrate_data_dir(&dst, &real_opts).expect("real from readonly");
    assert!(!real.dry_run);
    assert_eq!(
        inspect_source_readonly(&dst).expect("dst v1"),
        SourceVersionClass::AlreadyV1
    );

    fs::set_permissions(&src, fs::Permissions::from_mode(0o755)).expect("restore root");
    fs::set_permissions(src.join("server"), fs::Permissions::from_mode(0o755)).expect("restore server");
    fs::set_permissions(src.join("server/store.sqlite"), fs::Permissions::from_mode(0o644)).expect("restore db");
    assert_eq!(digest_directory(&src).expect("src unchanged"), before);
}

#[test]
fn migrate_rejects_behind_unknown_missing_plugin_and_corrupted_with_zero_writes() {
    let tmp = test_tempdir();
    type FixtureFn =
        fn(&Path) -> Result<roam_data::import_fixtures::FixtureBuildResult, roam_data::import_fixtures::FixtureError>;
    let cases: [(&str, FixtureFn); 4] = [
        ("behind", build_behind_pre_reset_fixture),
        ("unknown", build_unknown_future_schema_fixture),
        ("missing-plugin", build_missing_plugin_schema_fixture),
        ("corrupted", build_corrupted_sqlite_fixture),
    ];

    for (name, builder) in cases {
        let dir = tmp.path().join(name);
        builder(&dir).expect("build fixture");
        let before = digest_directory(&dir).expect("before");
        let err = migrate_data_dir(&dir, &MigrateOptions::real_now(FIXED_NOW_MS)).expect_err("must refuse");
        assert!(matches!(err, MigrateError::Refusal(_)), "case {name}: got {err:?}");
        assert_eq!(
            digest_directory(&dir).expect("after"),
            before,
            "case {name} mutated source"
        );
    }
}

#[test]
fn migrate_resolves_id_collisions_deterministically() {
    let tmp = test_tempdir();
    let data = tmp.path().join("collisions");
    build_id_collision_fixture(&data).expect("build collisions");

    let report = migrate_data_dir(&data, &MigrateOptions::real_now(FIXED_NOW_MS)).expect("migrate");
    assert_eq!(report.stores[0].id_collisions_resolved, 1);
    assert!(
        report
            .owner_gaps
            .iter()
            .any(|g| g.kind == OwnerGapKind::IdCollisionResolved)
    );

    let conn = Connection::open(data.join("server/store.sqlite")).expect("open");
    let mut stmt = conn
        .prepare(r#"SELECT id FROM "pi.things.store:pi.things.records" ORDER BY id ASC"#)
        .expect("prep");
    let ids: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .expect("map")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect");
    assert_eq!(ids, vec!["sec-1", "sec-1__imported_1", "sec-2"]);
}

#[test]
fn migrate_redacts_locked_secrets_in_owner_gaps() {
    let tmp = test_tempdir();
    let data = tmp.path().join("locked");
    build_locked_secret_fixture(&data).expect("build locked");

    let report = migrate_data_dir(&data, &MigrateOptions::dry_run_now(FIXED_NOW_MS)).expect("dry run locked");
    let locked_gaps: Vec<_> = report
        .owner_gaps
        .iter()
        .filter(|g| g.kind == OwnerGapKind::LockedSecret)
        .collect();
    assert_eq!(locked_gaps.len(), 1);
    assert_eq!(locked_gaps[0].owner, "owner-alice");

    let serialized = serde_json::to_string(&report).expect("json");
    assert!(!serialized.contains(LOCKED_SECRET_SENTINEL), "leaked secret sentinel");
    assert!(!serialized.contains(LOCKED_TOKEN_SENTINEL), "leaked token sentinel");
}

#[test]
fn migrate_preserves_user_plugin_tables_docs_and_files() {
    let tmp = test_tempdir();
    let data = tmp.path().join("user-plugin");
    build_user_plugin_preserved_fixture(&data).expect("build user plugin");

    let report = migrate_data_dir(&data, &MigrateOptions::real_now(FIXED_NOW_MS)).expect("migrate");
    assert!(report.stores[0].user_plugin_items_preserved >= 2);

    let conn = Connection::open(data.join("server/store.sqlite")).expect("open");
    let val: String = conn
        .query_row(
            r#"SELECT val FROM "acme.custom-plugin.store:acme.custom-plugin.records" WHERE id = 'u-1'"#,
            [],
            |r| r.get(0),
        )
        .expect("user row");
    assert_eq!(val, "keep-me-intact");

    let doc_ver: i64 = conn
        .query_row("SELECT version FROM chord_documents WHERE id = 99", [], |r| r.get(0))
        .expect("user doc");
    assert_eq!(doc_ver, 7);

    let plugin_file = fs::read_to_string(data.join("plugins/acme.custom-plugin/state.json")).expect("plugin file");
    assert!(plugin_file.contains(r#""userOwned":true"#));
}

#[test]
fn migrate_recovers_stale_and_interrupted_staging() {
    let tmp = test_tempdir();
    let data = tmp.path().join("interrupted");
    build_interrupted_staging_fixture(&data).expect("build interrupted");

    let report = migrate_data_dir(&data, &MigrateOptions::real_now(FIXED_NOW_MS)).expect("clean stale & migrate");
    assert!(!report.resumed_interrupted_swap);
    assert!(!tmp.path().join("interrupted.migrating").exists());

    let target2 = tmp.path().join("crash-resume");
    let staging2 = tmp.path().join("crash-resume.migrating");
    build_latest_v1_pin_fixture(&staging2).expect("build completed staging");
    fs::write(staging2.join(".migrated"), b"").expect("write marker");
    let backup2 = tmp.path().join("crash-resume.pre-reset-20261221-153012");
    fs::create_dir_all(&backup2).expect("backup dir");

    let resumed = migrate_data_dir(&target2, &MigrateOptions::real_now(FIXED_NOW_MS)).expect("resume swap");
    assert!(resumed.resumed_interrupted_swap);
    assert!(target2.exists());
    assert!(!target2.join(".migrated").exists());
    assert!(!staging2.exists());
}

#[test]
fn migrate_refuses_running_server_and_pending_restore_with_zero_writes() {
    let tmp = test_tempdir();
    let running_dir = tmp.path().join("running");
    build_supported_pre_reset_fixture(&running_dir).expect("build running");
    let _listener = UnixListener::bind(running_dir.join("server.sock")).expect("bind sock");
    let err = migrate_data_dir(&running_dir, &MigrateOptions::real_now(FIXED_NOW_MS)).expect_err("must refuse");
    assert!(matches!(err, MigrateError::Refusal(_)));

    let restore_dir = tmp.path().join("pending-restore");
    build_supported_pre_reset_fixture(&restore_dir).expect("build pending restore");
    let before = digest_directory(&restore_dir).expect("before");
    fs::create_dir_all(tmp.path().join("pending-restore.staged")).expect("staged dir");
    let err2 = migrate_data_dir(&restore_dir, &MigrateOptions::real_now(FIXED_NOW_MS)).expect_err("must refuse");
    assert!(matches!(err2, MigrateError::Refusal(_)));
    assert_eq!(digest_directory(&restore_dir).expect("after"), before);
}

#[tokio::test]
async fn boot_guard_refuses_pre_reset_data_with_zero_mutation() {
    let tmp = test_tempdir();
    let data = tmp.path().join("pre-reset-boot");
    let state = tmp.path().join("state");
    build_supported_pre_reset_fixture(&data).expect("build pre-reset");
    let before = digest_directory(&data).expect("before");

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

    let err = BootedServer::boot(cfg).await.err().expect("boot must refuse pre-reset");
    match err {
        BootError::PreResetData(msg) => {
            assert!(msg.contains("ultron roam migrate"), "msg: {msg}");
            assert!(msg.contains("ultron-roam migrate"), "msg: {msg}");
        }
        other => panic!("expected BootError::PreResetData, got {other:?}"),
    }
    assert_eq!(digest_directory(&data).expect("after"), before);
}

#[test]
fn migrate_rolls_back_cleanly_on_simulated_swap_failure() {
    let tmp = test_tempdir();
    let data = tmp.path().join("swap-fail");
    build_supported_pre_reset_fixture(&data).expect("build");
    let before = digest_directory(&data).expect("before");

    let opts = MigrateOptions {
        dry_run: false,
        from_dir: None,
        now_ms: FIXED_NOW_MS,
        simulate_swap_failure: true,
    };
    let err = migrate_data_dir(&data, &opts).expect_err("simulated swap fail");
    assert!(matches!(err, MigrateError::SwapFailed { rolled_back: true, .. }));
    assert_eq!(digest_directory(&data).expect("rolled back digest"), before);
    assert!(!tmp.path().join("swap-fail.migrating").exists());
}

#[test]
fn ultron_branding_migration_is_strictly_opt_in() {
    let tmp = test_tempdir();
    let data = tmp.path().join("branding");
    build_supported_pre_reset_fixture(&data).expect("build");
    fs::write(data.join("legacy-roam.json"), r#"{"name":"ultron-roam"}"#).expect("write legacy branding");

    let report = migrate_data_dir(&data, &MigrateOptions::real_now(FIXED_NOW_MS)).expect("upstream migrate");
    assert!(!report.branding_migrated);
    assert!(!data.join("ultron-roam.json").exists());

    let dry_brand = migrate_ultron_branding(&data, true).expect("dry branding");
    assert_eq!(dry_brand.migrated_files.len(), 1);
    assert!(!data.join("ultron-roam.json").exists());

    let real_brand = migrate_ultron_branding(&data, false).expect("real branding");
    assert_eq!(real_brand.migrated_files.len(), 1);
    let content = fs::read_to_string(data.join("ultron-roam.json")).expect("read ultron-roam.json");
    assert!(content.contains("ultron-roam"));
}

#[test]
fn migrate_dry_run_scales_to_10k_things_and_500_sessions_within_cap() {
    let tmp = test_tempdir();
    let data = tmp.path().join("scale");
    build_large_scale_fixture(&data, 10_000, 500).expect("build large fixture");

    let start = Instant::now();
    let report = migrate_data_dir(&data, &MigrateOptions::dry_run_now(FIXED_NOW_MS)).expect("scale dry run");
    let elapsed_ms = start.elapsed().as_millis();
    assert!(report.dry_run);
    assert!(
        elapsed_ms <= 5_000,
        "10k things + 500 sessions dry-run took {elapsed_ms} ms (cap 5000 ms)"
    );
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
