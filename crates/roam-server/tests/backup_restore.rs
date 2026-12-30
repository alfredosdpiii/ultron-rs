use roam_data::snapshot_reader::{
    BackupManifest, BackupTargetKind, MANIFEST_FILENAME, PAYLOAD_DIRNAME, SnapshotArchiveReader, SnapshotError,
};
use roam_data::sqlite::{SqliteOpenOptions, integrity_check, open_connection};
use roam_server::backup::{
    BACKUP_DEVICES_PATH, BACKUP_RUN_PATH, BACKUP_STATUS_PATH, BackupError, BackupPhase, BackupRetryPolicy,
    BackupRunOptions, BackupService, BackupTargetSpec, ConflictAction, DERIVED_INDEX_FILENAME, DerivedIndexManifest,
    HOOK_DEVICE_IDENTITY, HOOK_LOCAL_OVERRIDES, HOOK_RADIUS_LINK, RESTORED_SIGN_IN_MARKER, SignInRecoveryState,
    StagedRestoreOptions, execute_staged_restore, preview_restore_conflicts, verify_uploaded_bundle,
};
use roam_server::lease::SocketRole;
use rustix::fs::{FlockOperation, flock};
use std::fs::{self, OpenOptions};
use std::os::unix::fs::symlink;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use tempfile::TempDir;

fn seed_sessions_db(path: &Path, rows: &[(i64, &str)]) {
    let conn = open_connection(path, &SqliteOpenOptions::normal()).expect("open sqlite");
    conn.execute_batch("CREATE TABLE IF NOT EXISTS sessions (id INTEGER PRIMARY KEY, body TEXT NOT NULL);")
        .expect("create sessions");
    for (id, body) in rows {
        conn.execute(
            "INSERT OR REPLACE INTO sessions (id, body) VALUES (?1, ?2)",
            rusqlite::params![id, body],
        )
        .expect("insert session");
    }
}

fn seed_things_db(path: &Path, rows: &[(i64, &str)]) {
    let conn = open_connection(path, &SqliteOpenOptions::normal()).expect("open sqlite");
    conn.execute_batch("CREATE TABLE IF NOT EXISTS things (id INTEGER PRIMARY KEY, body TEXT NOT NULL);")
        .expect("create things");
    for (id, body) in rows {
        conn.execute(
            "INSERT OR REPLACE INTO things (id, body) VALUES (?1, ?2)",
            rusqlite::params![id, body],
        )
        .expect("insert thing");
    }
}

fn seed_full_instance(dir: &Path, tag: &str) {
    fs::create_dir_all(dir.join("blobs")).expect("create blobs dir");
    fs::write(
        dir.join("config.json"),
        format!(r#"{{"instanceTag":"{tag}","theme":"dark"}}"#),
    )
    .expect("write config");
    fs::write(dir.join("vault.enc"), format!("encrypted-vault-payload-{tag}")).expect("write vault");
    seed_sessions_db(&dir.join("sessions.sqlite"), &[(1, tag), (2, "active-session")]);
    seed_things_db(&dir.join("things.sqlite"), &[(10, tag)]);

    let mut blob = vec![0u8; 256 * 1024];
    for (i, b) in blob.iter_mut().enumerate() {
        *b = ((i.wrapping_mul(31).wrapping_add(tag.len())) & 0xff) as u8;
    }
    fs::write(dir.join("blobs/attachment.bin"), &blob).expect("write blob");
}

#[test]
fn backup_and_restore_all_pinned_targets_binary_records_and_concurrent_writers() {
    let root = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let src = root.path().join("src");
    let backups = root.path().join("backups");
    let dst = root.path().join("restored");
    seed_full_instance(&src, "dev-alpha");

    let svc = Arc::new(BackupService::new(src.clone(), backups, "dev-alpha"));
    svc.register_target(BackupTargetSpec {
        relative_path: "blobs/attachment.bin".to_owned(),
        kind: BackupTargetKind::Blob,
        optional: false,
    })
    .expect("register blob target");

    let stop = Arc::new(AtomicBool::new(false));
    let stop_w = Arc::clone(&stop);
    let svc_w = Arc::clone(&svc);
    let src_w = src.clone();
    let writer = std::thread::spawn(move || {
        let mut seq = 100i64;
        while !stop_w.load(Ordering::Relaxed) {
            if let Ok(_guard) = svc_w.acquire_writer_guard() {
                if let Ok(conn) = open_connection(&src_w.join("sessions.sqlite"), &SqliteOpenOptions::normal()) {
                    let _ = conn.execute(
                        "INSERT OR REPLACE INTO sessions (id, body) VALUES (?1, ?2)",
                        rusqlite::params![seq, format!("concurrent-{seq}")],
                    );
                }
                seq += 1;
            }
            std::thread::yield_now();
        }
    });

    let run = svc
        .run_backup(&BackupRunOptions {
            device_id: "dev-alpha".to_owned(),
            created_at_ms: 1_700_000_000_000,
            encryption_key_fingerprint: Some("fp-alpha-01".to_owned()),
            ..BackupRunOptions::default()
        })
        .expect("backup under concurrent writers");
    stop.store(true, Ordering::Relaxed);
    let _ = writer.join();

    assert_eq!(run.attempts_used, 1);
    assert!(run.upload_report.ok);
    assert_eq!(run.manifest.targets.len(), 5);
    assert_eq!(svc.progress().phase, BackupPhase::Completed);

    let report = execute_staged_restore(
        &run.archive_dir,
        &dst,
        &StagedRestoreOptions {
            expected_key_fingerprint: Some("fp-alpha-01".to_owned()),
            carry_over_hooks: Vec::new(),
            max_total_bytes: None,
            now_ms: 1_700_000_010_000,
            simulate_swap_failure: false,
        },
    )
    .expect("staged restore");

    assert_eq!(report.files_restored, 5);
    assert!(report.derived_index_rebuilt);
    assert!(report.sign_in_recovery.requires_reauth);
    assert!(report.sign_in_recovery.policy_locks_regated);
    assert!(report.sign_in_recovery.cleared_session_tokens);

    let restored_conn =
        open_connection(&dst.join("sessions.sqlite"), &SqliteOpenOptions::read_only()).expect("open restored sqlite");
    assert_eq!(
        integrity_check(&restored_conn).expect("integrity"),
        vec!["ok".to_owned()]
    );
    assert_eq!(
        fs::read(dst.join("blobs/attachment.bin")).expect("read restored blob"),
        fs::read(src.join("blobs/attachment.bin")).expect("read src blob")
    );

    let marker: SignInRecoveryState =
        serde_json::from_str(&fs::read_to_string(dst.join(RESTORED_SIGN_IN_MARKER)).expect("read sign-in marker"))
            .expect("parse sign-in marker");
    assert!(marker.requires_reauth && marker.policy_locks_regated);

    let idx: DerivedIndexManifest =
        serde_json::from_str(&fs::read_to_string(dst.join(DERIVED_INDEX_FILENAME)).expect("read derived index"))
            .expect("parse derived index");
    assert_eq!(idx.source_device_id, "dev-alpha");
    assert_eq!(idx.indexed_targets.len(), 5);
}

#[test]
fn rejects_version_mismatch_corruption_truncation_path_traversal_symlink_and_wrong_key() {
    let root = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let src = root.path().join("src");
    let backups = root.path().join("backups");
    let dst = root.path().join("live-dest");
    seed_full_instance(&src, "sec-test");
    fs::create_dir_all(&dst).expect("create live dest");
    fs::write(dst.join("untouched.txt"), "must-survive").expect("write sentinel");

    let svc = BackupService::new(src, backups, "dev-sec");
    let run = svc
        .run_backup(&BackupRunOptions {
            device_id: "dev-sec".to_owned(),
            created_at_ms: 1_700_000_000_000,
            encryption_key_fingerprint: Some("fp-correct".to_owned()),
            ..BackupRunOptions::default()
        })
        .expect("create baseline backup");

    let err = execute_staged_restore(
        &run.archive_dir,
        &dst,
        &StagedRestoreOptions {
            expected_key_fingerprint: Some("fp-wrong".to_owned()),
            ..StagedRestoreOptions::default()
        },
    )
    .expect_err("wrong key must fail");
    assert!(matches!(
        err,
        BackupError::Snapshot(SnapshotError::KeyFingerprintMismatch { .. })
    ));

    let corrupt_dir = root.path().join("corrupt");
    copy_dir_recursive(&run.archive_dir, &corrupt_dir);
    let mut cfg_bytes = fs::read(corrupt_dir.join(PAYLOAD_DIRNAME).join("config.json")).expect("read cfg");
    cfg_bytes[0] ^= 0xff;
    fs::write(corrupt_dir.join(PAYLOAD_DIRNAME).join("config.json"), cfg_bytes).expect("write corrupt cfg");
    assert!(matches!(
        SnapshotArchiveReader::open(&corrupt_dir, Some("fp-correct")),
        Err(SnapshotError::ChecksumMismatch { .. })
    ));
    assert!(matches!(
        verify_uploaded_bundle(&corrupt_dir, Some("fp-correct")),
        Err(BackupError::UploadVerificationFailed(_))
    ));

    let trunc_dir = root.path().join("truncated");
    copy_dir_recursive(&run.archive_dir, &trunc_dir);
    fs::write(trunc_dir.join(PAYLOAD_DIRNAME).join("vault.enc"), b"short").expect("truncate");
    assert!(matches!(
        SnapshotArchiveReader::open(&trunc_dir, Some("fp-correct")),
        Err(SnapshotError::SizeMismatch { .. })
    ));

    let bad_ver = root.path().join("bad-version");
    copy_dir_recursive(&run.archive_dir, &bad_ver);
    let mut m: BackupManifest =
        serde_json::from_str(&fs::read_to_string(bad_ver.join(MANIFEST_FILENAME)).expect("manifest")).expect("parse");
    m.schema_version = 999;
    fs::write(
        bad_ver.join(MANIFEST_FILENAME),
        serde_json::to_vec_pretty(&m).expect("ser"),
    )
    .expect("write");
    assert!(matches!(
        SnapshotArchiveReader::open(&bad_ver, Some("fp-correct")),
        Err(SnapshotError::UnsupportedSchemaVersion { found: 999, .. })
    ));

    let trav_dir = root.path().join("traversal");
    copy_dir_recursive(&run.archive_dir, &trav_dir);
    let mut m2: BackupManifest =
        serde_json::from_str(&fs::read_to_string(trav_dir.join(MANIFEST_FILENAME)).expect("manifest")).expect("parse");
    m2.targets[0].relative_path = "../escape.txt".to_owned();
    fs::write(
        trav_dir.join(MANIFEST_FILENAME),
        serde_json::to_vec_pretty(&m2).expect("ser"),
    )
    .expect("write");
    assert!(matches!(
        SnapshotArchiveReader::open(&trav_dir, Some("fp-correct")),
        Err(SnapshotError::UnsafePath { .. })
    ));

    let sym_dir = root.path().join("symlink");
    copy_dir_recursive(&run.archive_dir, &sym_dir);
    let outside = root.path().join("outside-secret.txt");
    fs::write(&outside, "secret").expect("write outside");
    let target_cfg = sym_dir.join(PAYLOAD_DIRNAME).join("config.json");
    fs::remove_file(&target_cfg).expect("rm cfg");
    symlink(&outside, &target_cfg).expect("create symlink");
    assert!(matches!(
        SnapshotArchiveReader::open(&sym_dir, Some("fp-correct")),
        Err(SnapshotError::SymlinkEscape { .. })
    ));

    assert_eq!(
        fs::read_to_string(dst.join("untouched.txt")).expect("sentinel"),
        "must-survive"
    );
}

#[test]
fn retry_space_failure_lock_refusal_carry_over_order_and_swap_rollback() {
    let root = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let src = root.path().join("src");
    let backups = root.path().join("backups");
    let dst = root.path().join("dest");
    seed_full_instance(&src, "retry-test");

    let svc = BackupService::new(src, backups, "dev-retry");

    let space_err = svc
        .run_backup(&BackupRunOptions {
            device_id: "dev-retry".to_owned(),
            created_at_ms: 1_700_000_000_000,
            max_total_bytes: Some(32),
            ..BackupRunOptions::default()
        })
        .expect_err("space limit must fail");
    assert!(matches!(
        space_err,
        BackupError::Snapshot(SnapshotError::SpaceLimitExceeded { .. })
    ));

    let exhaust = svc
        .run_backup(&BackupRunOptions {
            device_id: "dev-retry".to_owned(),
            created_at_ms: 1_700_000_000_000,
            retry_policy: BackupRetryPolicy { max_attempts: 2 },
            fail_first_n_attempts: 3,
            ..BackupRunOptions::default()
        })
        .expect_err("must exhaust retries");
    assert!(matches!(exhaust, BackupError::RetryExhausted { attempts: 2, .. }));

    let ok_run = svc
        .run_backup(&BackupRunOptions {
            device_id: "dev-retry".to_owned(),
            created_at_ms: 1_700_000_000_000,
            retry_policy: BackupRetryPolicy { max_attempts: 3 },
            fail_first_n_attempts: 2,
            ..BackupRunOptions::default()
        })
        .expect("succeeds on attempt 3");
    assert_eq!(ok_run.attempts_used, 3);

    fs::create_dir_all(&dst).expect("mkdir dst");
    fs::write(dst.join("device.json"), r#"{"deviceId":"local-kept"}"#).expect("device.json");
    fs::write(dst.join("radius-link.json"), r#"{"linked":true}"#).expect("radius-link.json");
    fs::write(dst.join("local-overrides.json"), r#"{"port":9999}"#).expect("local-overrides.json");
    fs::write(dst.join("stale-unrequested.txt"), "must-not-leak").expect("unrequested");

    let lock_path = SocketRole::Server.lock_path(&dst);
    let lock_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .expect("open lock");
    flock(&lock_file, FlockOperation::NonBlockingLockExclusive).expect("hold server lock");
    let locked_err = execute_staged_restore(&ok_run.archive_dir, &dst, &StagedRestoreOptions::default())
        .expect_err("active lock must refuse restore");
    assert!(matches!(locked_err, BackupError::InstanceLocked { .. }));
    drop(lock_file);

    let rollback_err = execute_staged_restore(
        &ok_run.archive_dir,
        &dst,
        &StagedRestoreOptions {
            carry_over_hooks: vec![HOOK_RADIUS_LINK.to_owned()],
            simulate_swap_failure: true,
            ..StagedRestoreOptions::default()
        },
    )
    .expect_err("simulated swap failure must fail and roll back");
    assert!(matches!(
        rollback_err,
        BackupError::ActivationRollback { rollback_ok: true, .. }
    ));
    assert_eq!(
        fs::read_to_string(dst.join("stale-unrequested.txt")).expect("original intact"),
        "must-not-leak"
    );

    let requested = vec![
        HOOK_LOCAL_OVERRIDES.to_owned(),
        HOOK_DEVICE_IDENTITY.to_owned(),
        HOOK_RADIUS_LINK.to_owned(),
    ];
    let preview = preview_restore_conflicts(&ok_run.archive_dir, &dst, &requested, None).expect("preview");
    assert_eq!(
        preview.carry_over_hooks,
        vec![HOOK_DEVICE_IDENTITY, HOOK_RADIUS_LINK, HOOK_LOCAL_OVERRIDES]
    );
    assert!(
        preview
            .entries
            .iter()
            .any(|e| e.relative_path == "stale-unrequested.txt" && e.action == ConflictAction::Remove)
    );
    assert!(
        preview
            .entries
            .iter()
            .any(|e| e.relative_path == "device.json" && e.action == ConflictAction::CarryOver)
    );

    let restored = execute_staged_restore(
        &ok_run.archive_dir,
        &dst,
        &StagedRestoreOptions {
            carry_over_hooks: vec![HOOK_RADIUS_LINK.to_owned(), HOOK_DEVICE_IDENTITY.to_owned()],
            now_ms: 1_700_000_020_000,
            ..StagedRestoreOptions::default()
        },
    )
    .expect("staged restore with carry-over");

    assert_eq!(
        restored.hook_execution_order,
        vec![HOOK_DEVICE_IDENTITY, HOOK_RADIUS_LINK]
    );
    assert_eq!(
        fs::read_to_string(dst.join("device.json")).expect("kept device"),
        r#"{"deviceId":"local-kept"}"#
    );
    assert_eq!(
        fs::read_to_string(dst.join("radius-link.json")).expect("kept radius-link"),
        r#"{"linked":true}"#
    );
    assert!(!dst.join("local-overrides.json").exists());
    assert!(!dst.join("stale-unrequested.txt").exists());
}

async fn http_json_call(
    port: u16,
    method: &str,
    path: &str,
    bearer: Option<&str>,
    body: &str,
) -> (u16, serde_json::Value) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    let auth_hdr = bearer.map_or_default(|t| format!("Authorization: Bearer {t}\r\n"));
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\n{auth_hdr}Content-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).await.expect("write");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("read");
    let sep = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("http header sep");
    let status: u16 = std::str::from_utf8(&raw[..sep])
        .expect("utf8")
        .lines()
        .next()
        .unwrap_or("")
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let val = serde_json::from_slice(&raw[sep + 4..]).unwrap_or(serde_json::Value::Null);
    (status, val)
}

#[tokio::test]
async fn booted_server_exposes_authenticated_backup_http_routes_and_local_commands() {
    use roam_server::boot::{BootedServer, ListenSpec, ServerBootConfig, ServerPaths};
    use roam_server::identity::wall_now_ms;
    use roam_server::lease::PeerAuthPolicy;
    use roam_server::local::{ASK_TIMEOUT, LocalAnswer, LocalReply, LocalRequest, ask_socket};
    use std::os::unix::fs::PermissionsExt;

    let root = TempDir::new_in(short_socket_tmp_base()).expect("tempdir");
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).expect("chmod root");
    let data_dir = root.path().join("data");
    let state_dir = root.path().join("state");
    let runtime_dir = root.path().join("rt");
    for d in [&data_dir, &state_dir, &runtime_dir] {
        fs::create_dir_all(d).expect("mkdir");
        fs::set_permissions(d, fs::Permissions::from_mode(0o700)).expect("chmod");
    }
    fs::write(data_dir.join("config.json"), r#"{"instanceTag":"booted-http"}"#).expect("write config");
    fs::write(data_dir.join("vault.enc"), "encrypted-booted-vault").expect("write vault");

    let cfg = ServerBootConfig {
        paths: ServerPaths {
            data_dir,
            state_dir,
            runtime_dir: Some(runtime_dir),
            max_sun_path_bytes: 108,
        },
        listen: ListenSpec {
            host: "127.0.0.1".to_owned(),
            port: 0,
            public_hosts: Vec::new(),
        },
        version: "1.0.2-test".to_owned(),
        build: Some("backup-it".to_owned()),
        epoch: Some(1),
        supervisor_pid: None,
        no_open: true,
        auth: PeerAuthPolicy::current_user(),
        config: None,
    };
    let server = BootedServer::boot(cfg).await.expect("boot server");

    let status_reply = ask_socket(
        server.socket_path(),
        None,
        108,
        &LocalRequest::Command {
            name: "backup.status".to_owned(),
            args: None,
        },
        ASK_TIMEOUT,
    )
    .await
    .expect("local backup.status");
    assert!(matches!(status_reply, LocalReply::Answered(ans) if matches!(*ans, LocalAnswer::Answer { .. })));

    let (unauth_status, _) = http_json_call(server.port(), "GET", BACKUP_STATUS_PATH, None, "").await;
    assert_eq!(unauth_status, 401);

    let (_link_id, link_tok, _) = server.identity().mint_owner_link(wall_now_ms()).expect("mint link");
    let session = server
        .identity()
        .redeem_owner_link(&link_tok, "backup-it", wall_now_ms())
        .expect("redeem");

    let (run_status, _) = http_json_call(
        server.port(),
        "POST",
        BACKUP_RUN_PATH,
        Some(&session.token),
        r#"{"deviceId":"booted-dev-1"}"#,
    )
    .await;
    assert_eq!(run_status, 200);

    let (dev_status, body) = http_json_call(server.port(), "GET", BACKUP_DEVICES_PATH, Some(&session.token), "").await;
    assert_eq!(dev_status, 200);
    assert_eq!(body["devices"].as_array().expect("arr").len(), 1);
    assert_eq!(body["devices"][0]["deviceId"], "booted-dev-1");

    server.shutdown().await;
}

#[test]
fn benchmark_50_mib_archive_backup_and_verified_restore_throughput() {
    let root = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let src = root.path().join("src");
    let backups = root.path().join("backups");
    let dst = root.path().join("dst");
    fs::create_dir_all(src.join("blobs")).expect("mkdir");
    fs::write(src.join("config.json"), r#"{"bench":true}"#).expect("cfg");
    seed_sessions_db(&src.join("sessions.sqlite"), &[(1, "bench-row")]);

    let payload_bytes: usize = 50 * 1024 * 1024;
    let mut chunk = vec![0u8; 1024 * 1024];
    for (i, b) in chunk.iter_mut().enumerate() {
        *b = ((i.wrapping_mul(73)) & 0xff) as u8;
    }
    let blob_path = src.join("blobs/payload-50m.bin");
    {
        use std::io::Write;
        let mut f = fs::File::create(&blob_path).expect("create 50m blob");
        for _ in 0..50 {
            f.write_all(&chunk).expect("write 1m chunk");
        }
        f.sync_all().expect("sync");
    }

    let svc = BackupService::new(src, backups, "bench-50m");
    svc.register_target(BackupTargetSpec {
        relative_path: "blobs/payload-50m.bin".to_owned(),
        kind: BackupTargetKind::Blob,
        optional: false,
    })
    .expect("reg blob");

    let t0 = Instant::now();
    let run = svc
        .run_backup(&BackupRunOptions {
            device_id: "bench-50m".to_owned(),
            created_at_ms: 1_700_000_000_000,
            ..BackupRunOptions::default()
        })
        .expect("50 MiB backup");
    let backup_elapsed = t0.elapsed();

    let t1 = Instant::now();
    let restored = execute_staged_restore(&run.archive_dir, &dst, &StagedRestoreOptions::default())
        .expect("50 MiB verified restore");
    let restore_elapsed = t1.elapsed();

    let mib = (restored.bytes_restored as f64) / (1024.0 * 1024.0);
    let backup_mib_s = mib / backup_elapsed.as_secs_f64().max(1e-6);
    let restore_mib_s = mib / restore_elapsed.as_secs_f64().max(1e-6);
    eprintln!(
        "[PR-55 PERF] payload={:.2} MiB | backup={:.1} ms ({:.1} MiB/s) | verified_restore={:.1} ms ({:.1} MiB/s)",
        mib,
        backup_elapsed.as_secs_f64() * 1000.0,
        backup_mib_s,
        restore_elapsed.as_secs_f64() * 1000.0,
        restore_mib_s
    );
    assert!(restored.bytes_restored >= payload_bytes as u64);
    assert!(backup_elapsed.as_secs_f64() < 15.0, "50 MiB backup exceeded 15s cap");
    assert!(restore_elapsed.as_secs_f64() < 15.0, "50 MiB restore exceeded 15s cap");
}

fn short_socket_tmp_base() -> std::path::PathBuf {
    for var in ["XDG_RUNTIME_DIR", "ULTRON_TMPDIR"] {
        if let Some(val) = std::env::var_os(var) {
            let path = std::path::PathBuf::from(val);
            if path.is_dir() && path.as_os_str().len() < 48 {
                return path;
            }
        }
    }
    let path = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    fs::create_dir_all(&path).expect("mkdir target tmp");
    path
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("mkdir dst");
    for entry in fs::read_dir(src).expect("readdir") {
        let entry = entry.expect("entry");
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &target);
        } else {
            fs::copy(&path, &target).expect("copy");
        }
    }
}
