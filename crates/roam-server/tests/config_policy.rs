//! Integration tests, 12,500-op / 50-seed stateful property fuzzer, and 200-file latency benchmark
//! for layered configuration, symlink-ancestor trust enforcement, settling, and revision ACKs.

use roam_core::config::{ConfigDisplay, ConfigFormat, ConfigLayer, DiagnosticSeverity, OwnerAck, config_origin};
use roam_server::config::verify_private_dir_0700;
use roam_server::{
    BootedServer, ConfigCommandReport, ConfigEnv, ConfigError, ConfigFileSpec, ConfigPublisher, ConfigReader,
    DEFAULT_CHECK_TIMEOUT, ListenSpec, LocalAnswer, LocalReply, LocalRequest, PRIMARY_CONFIG_FILE, PeerAuthPolicy,
    SETTLE_WINDOW, ServerBootConfig, ServerPaths, ask_socket,
};
use rustix::fs::rename;
use serde_json::json;
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tempfile::TempDir;

const USER_SECRET_CANARY: &str = "sk-live-USER-SECRET-CANARY-987654";
const POLICY_SECRET_CANARY: &str = "sk-live-POLICY-SECRET-CANARY-123456";

fn test_temp_root() -> PathBuf {
    for var in ["XDG_RUNTIME_DIR", "ULTRON_TMPDIR"] {
        if let Some(val) = std::env::var_os(var) {
            let path = PathBuf::from(val);
            if path.is_dir() && path.as_os_str().len() < 48 {
                return path;
            }
        }
    }
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    fs::create_dir_all(&path).expect("mkdir target tmp");
    path
}

struct TestDirs {
    _guard: TempDir,
    root: PathBuf,
    config_dir: PathBuf,
    policy_dir: PathBuf,
    data_dir: PathBuf,
    state_dir: PathBuf,
    uid: u32,
    gid: u32,
}

impl TestDirs {
    fn new() -> Self {
        let guard = TempDir::new_in(test_temp_root()).expect("tempdir");
        let root = guard.path().to_path_buf();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).expect("chmod root");
        let config_dir = root.join("cfg");
        let policy_dir = root.join("pol");
        let data_dir = root.join("data");
        let state_dir = root.join("state");
        for dir in [&config_dir, &policy_dir, &data_dir, &state_dir] {
            fs::create_dir(dir).expect("mkdir");
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
        }
        Self {
            _guard: guard,
            root,
            config_dir,
            policy_dir,
            data_dir,
            state_dir,
            uid: rustix::process::getuid().as_raw(),
            gid: rustix::process::getgid().as_raw(),
        }
    }

    fn config_env(&self, settle_window: Duration) -> ConfigEnv {
        let mut env = ConfigEnv::with_device_policy(
            self.config_dir.clone(),
            self.policy_dir.clone(),
            self.uid,
            self.gid,
            None,
            vec![0, self.uid],
        );
        env.settle_window = settle_window;
        env
    }
}

fn write_private_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("mkdir parent");
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).expect("chmod parent");
    }
    fs::write(path, content).expect("write file");
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
}

fn assert_no_secret_leak(serialized: &str) {
    assert!(!serialized.contains(USER_SECRET_CANARY), "leaked user secret canary");
    assert!(
        !serialized.contains(POLICY_SECRET_CANARY),
        "leaked policy secret canary"
    );
}

#[test]
fn precedence_compat_pi_json_array_replacement_locks_redaction_and_missing_policy() {
    let dirs = TestDirs::new();
    let missing_policy = dirs.root.join("nonexistent-policy");
    let mut env = dirs.config_env(Duration::from_millis(20));
    env.device_policy_root = missing_policy;

    write_private_file(
        &dirs.config_dir.join("pi.json"),
        &format!(
            r#"{{
  // compat pi.json comment
  "listen": {{ "host": "0.0.0.0", "port": 7777, }},
  "plugins": {{ "on": ["compat-a", "compat-b"] }},
  "secrets": {{ "apiKey": "{USER_SECRET_CANARY}" }},
}}"#
        ),
    );

    let mut reader = ConfigReader::with_primary(env);
    let r1 = reader.read_file(PRIMARY_CONFIG_FILE, 1).expect("missing policy ok");
    assert!(r1.snapshot.is_healthy());
    assert_eq!(r1.effective["listen"]["port"], json!(7777));
    assert_eq!(r1.effective["plugins"]["on"], json!(["compat-a", "compat-b"]));
    assert_no_secret_leak(&serde_json::to_string(&r1.snapshot).expect("json"));

    write_private_file(
        &dirs.config_dir.join("ultron-roam.json"),
        r#"{ "listen": { "port": 8888 }, "kinds": { "alpha": { "value": { "token": "hidden" } } } }"#,
    );
    reader.env_mut().device_policy_root = dirs.policy_dir.clone();
    write_private_file(
        &dirs.policy_dir.join("ultron-roam.json"),
        &format!(
            r#"{{
  "listen": {{ "host": "127.0.0.1" }},
  "plugins": {{ "on": ["policy-base"] }},
  "kinds": {{ "alpha": {{ "lock": true }} }},
  "internal": {{ "secret": "{POLICY_SECRET_CANARY}" }}
}}"#
        ),
    );
    write_private_file(
        &dirs.policy_dir.join("policy.d/10-override.json"),
        r#"{ "plugins": { "on": ["dropin-only"] } }"#,
    );

    let r2 = reader.read_file(PRIMARY_CONFIG_FILE, 2).expect("layered merge");
    assert!(r2.snapshot.is_healthy());
    assert_eq!(r2.effective["listen"]["host"], json!("127.0.0.1"));
    assert_eq!(r2.effective["listen"]["port"], json!(8888));
    assert_eq!(r2.effective["plugins"]["on"], json!(["dropin-only"]));
    assert_eq!(
        config_origin(&r2.layers, "/listen/host").expect("host").layer,
        ConfigLayer::DevicePolicy
    );
    assert_eq!(
        config_origin(&r2.layers, "/listen/port").expect("port").layer,
        ConfigLayer::User
    );
    assert_eq!(
        config_origin(&r2.layers, "/plugins/on").expect("on").source.label,
        "policy.d/10-override.json"
    );
    assert!(config_origin(&r2.layers, "/plugins/on/1").is_none());
    assert!(
        r2.snapshot
            .policy_locks
            .iter()
            .any(|l| l.pointer == "/listen/host" && l.overridden_layer == Some(ConfigLayer::User))
    );
    assert!(
        r2.snapshot
            .policy_locks
            .iter()
            .any(|l| l.pointer == "/kinds/alpha/value/token")
    );
    assert_no_secret_leak(&serde_json::to_string(&r2.snapshot).expect("json"));
}

#[test]
fn untrusted_symlink_ancestor_and_private_dir_0700_hold_prior_policy() {
    let dirs = TestDirs::new();
    let mut env = dirs.config_env(Duration::from_millis(20));
    env.private_dirs_to_verify = vec![dirs.data_dir.clone()];

    write_private_file(
        &dirs.policy_dir.join("ultron-roam.json"),
        r#"{ "listen": { "host": "127.0.0.1" } }"#,
    );
    write_private_file(
        &dirs.config_dir.join("ultron-roam.json"),
        r#"{ "listen": { "host": "0.0.0.0" } }"#,
    );

    let mut reader = ConfigReader::with_primary(env);
    let clean = reader.read_file(PRIMARY_CONFIG_FILE, 1).expect("initial trusted");
    assert!(clean.snapshot.is_healthy());
    assert_eq!(clean.effective["listen"]["host"], json!("127.0.0.1"));

    let hostile_dir = dirs.root.join("world_writable");
    fs::create_dir(&hostile_dir).expect("mkdir hostile");
    fs::set_permissions(&hostile_dir, fs::Permissions::from_mode(0o777)).expect("chmod 777");
    let hostile_file = hostile_dir.join("evil.json");
    fs::write(&hostile_file, r#"{ "listen": { "host": "192.0.2.99" } }"#).expect("write evil");

    fs::remove_file(dirs.policy_dir.join("ultron-roam.json")).expect("rm old policy");
    symlink(&hostile_file, dirs.policy_dir.join("ultron-roam.json")).expect("symlink hostile");

    let untrusted = reader.read_file(PRIMARY_CONFIG_FILE, 2).expect("untrusted read");
    assert!(!untrusted.snapshot.trust.is_trusted());
    assert!(!untrusted.snapshot.is_healthy());
    assert_eq!(untrusted.effective["listen"]["host"], json!("127.0.0.1"));

    fs::remove_file(dirs.policy_dir.join("ultron-roam.json")).expect("rm hostile link");
    write_private_file(
        &dirs.policy_dir.join("ultron-roam.json"),
        r#"{ "listen": { "host": "127.0.0.1" } }"#,
    );

    fs::set_permissions(&dirs.data_dir, fs::Permissions::from_mode(0o755)).expect("loosen data dir");
    assert!(verify_private_dir_0700(&dirs.data_dir, dirs.uid, None).is_err());
    let bad_dir = reader.read_file(PRIMARY_CONFIG_FILE, 3).expect("bad 0700 dir");
    assert!(!bad_dir.snapshot.trust.is_trusted());

    fs::set_permissions(&dirs.data_dir, fs::Permissions::from_mode(0o700)).expect("restore 0700");
    fs::set_permissions(&hostile_dir, fs::Permissions::from_mode(0o700)).expect("restore hostile");
    let repaired = reader.read_file(PRIMARY_CONFIG_FILE, 4).expect("repaired");
    assert!(repaired.snapshot.is_healthy());
}

#[test]
fn half_write_settles_under_500ms_and_holds_prior_value_past_500ms_and_handles_deletion_and_nix_swap() {
    let dirs = TestDirs::new();
    let user_file = dirs.config_dir.join("ultron-roam.json");
    write_private_file(&user_file, r#"{ "listen": { "port": 7001 } }"#);

    let mut reader = ConfigReader::with_primary(dirs.config_env(SETTLE_WINDOW));
    let initial = reader.read_file(PRIMARY_CONFIG_FILE, 1).expect("initial");
    assert_eq!(initial.effective["listen"]["port"], json!(7001));

    fs::write(&user_file, r#"{ "listen": { "port": "#).expect("write half");
    let writer_path = user_file.clone();
    let (_hold_tx, hold_rx) = std::sync::mpsc::channel::<()>();
    let writer = std::thread::spawn(move || {
        let _ = hold_rx.recv_timeout(Duration::from_millis(120));
        fs::write(&writer_path, r#"{ "listen": { "port": 7002 } }"#).expect("finish write");
    });
    let settled = reader.read_file(PRIMARY_CONFIG_FILE, 2).expect("settled");
    writer.join().expect("join writer");
    assert!(settled.snapshot.is_healthy());
    assert_eq!(settled.effective["listen"]["port"], json!(7002));

    fs::write(
        &user_file,
        format!(r#"{{ "secret": "{USER_SECRET_CANARY}", "broken": "#),
    )
    .expect("write permanent bad");
    let started = Instant::now();
    let timed_out = reader.read_file(PRIMARY_CONFIG_FILE, 3).expect("timed out");
    assert!(started.elapsed() >= Duration::from_millis(450));
    assert!(!timed_out.snapshot.is_healthy());
    assert_eq!(timed_out.effective["listen"]["port"], json!(7002));
    assert_no_secret_leak(&serde_json::to_string(&timed_out.snapshot).expect("json"));

    let mut fast_reader = ConfigReader::with_primary(dirs.config_env(Duration::from_millis(40)));
    write_private_file(&user_file, r#"{ "listen": { "port": 7003 } }"#);
    assert_eq!(
        fast_reader.read_file(PRIMARY_CONFIG_FILE, 1).expect("read").effective["listen"]["port"],
        json!(7003)
    );
    fs::remove_file(&user_file).expect("delete user file");
    let deleted = fast_reader.read_file(PRIMARY_CONFIG_FILE, 2).expect("deleted");
    assert!(deleted.snapshot.is_healthy());
    assert_eq!(deleted.effective, json!({}));

    let store_v1 = dirs.root.join("nix-v1");
    let store_v2 = dirs.root.join("nix-v2");
    write_private_file(
        &store_v1.join("ultron-roam.json"),
        r#"{ "listen": { "host": "127.0.0.1" } }"#,
    );
    write_private_file(&store_v2.join("ultron-roam.json"), r#"{ "listen": { "host": "::1" } }"#);
    let pol_link = dirs.policy_dir.join("ultron-roam.json");
    symlink(store_v1.join("ultron-roam.json"), &pol_link).expect("link v1");
    let v1 = fast_reader.read_file(PRIMARY_CONFIG_FILE, 3).expect("nix v1");
    assert!(v1.snapshot.is_healthy());
    assert_eq!(v1.effective["listen"]["host"], json!("127.0.0.1"));

    let tmp_link = dirs.policy_dir.join(".ultron-roam.json.next");
    symlink(store_v2.join("ultron-roam.json"), &tmp_link).expect("link v2 tmp");
    rename(&tmp_link, &pol_link).expect("atomic symlink swap");
    let v2 = fast_reader.read_file(PRIMARY_CONFIG_FILE, 4).expect("nix v2");
    assert!(v2.snapshot.is_healthy());
    assert_eq!(v2.effective["listen"]["host"], json!("::1"));
}

#[tokio::test]
async fn double_ownership_unknown_plugin_partial_owner_failure_stale_ack_and_live_socket() {
    let dirs = TestDirs::new();
    let mut env = dirs.config_env(Duration::from_millis(20));
    env.known_plugins = Some(BTreeSet::from(["good-plugin".to_owned()]));

    write_private_file(
        &dirs.config_dir.join("ultron-roam.json"),
        r#"{ "plugins": { "on": ["good-plugin", "ghost-plugin"] } }"#,
    );

    let publisher = ConfigPublisher::with_primary(env.clone());
    let dup = publisher.register_file(ConfigFileSpec::plugin(
        PRIMARY_CONFIG_FILE,
        "hijacker",
        ConfigDisplay::new(),
    ));
    assert!(matches!(dup, Err(ConfigError::DoubleOwnership { .. })));

    let r_unknown = publisher.check_and_wait(DEFAULT_CHECK_TIMEOUT).await;
    assert!(!r_unknown.ok);
    assert!(r_unknown.diagnostics.iter().any(|d| {
        d.pointer.as_deref() == Some("/plugins/on")
            && d.message.contains("ghost-plugin")
            && d.severity == DiagnosticSeverity::Error
    }));

    write_private_file(
        &dirs.config_dir.join("ultron-roam.json"),
        r#"{ "plugins": { "on": ["good-plugin"] } }"#,
    );
    let mut rx = publisher.register_async_owner("plugin-owner", PRIMARY_CONFIG_FILE);
    let check_pub = publisher.clone();
    let ack_task = tokio::spawn(async move {
        if let Some(ev) = rx.recv().await {
            assert!(!check_pub.submit_ack(
                PRIMARY_CONFIG_FILE,
                OwnerAck {
                    owner: "plugin-owner".to_owned(),
                    revision: ev.revision.saturating_sub(1),
                    ok: true,
                    diagnostics: Vec::new(),
                },
            ));
            assert!(check_pub.submit_ack(
                PRIMARY_CONFIG_FILE,
                OwnerAck {
                    owner: "plugin-owner".to_owned(),
                    revision: ev.revision,
                    ok: false,
                    diagnostics: vec![roam_core::config::ConfigDiagnostic::error(
                        None,
                        Some("/plugins/on".to_owned()),
                        "owner rejected config",
                    )],
                },
            ));
            assert!(!check_pub.submit_ack(
                PRIMARY_CONFIG_FILE,
                OwnerAck {
                    owner: "plugin-owner".to_owned(),
                    revision: ev.revision,
                    ok: true,
                    diagnostics: Vec::new(),
                },
            ));
        }
    });
    let r_partial = publisher.check_and_wait(Duration::from_secs(2)).await;
    ack_task.await.expect("join ack task");
    assert!(!r_partial.ok);
    assert!(r_partial.acks.iter().any(|a| a.owner == "plugin-owner" && !a.ok));

    let server_env = dirs.config_env(Duration::from_millis(20));
    let boot = BootedServer::boot(ServerBootConfig {
        paths: ServerPaths {
            data_dir: dirs.data_dir.clone(),
            state_dir: dirs.state_dir.clone(),
            runtime_dir: None,
            max_sun_path_bytes: 108,
        },
        listen: ListenSpec::default(),
        no_open: true,
        epoch: None,
        version: "0.0.0-test".to_owned(),
        build: None,
        auth: PeerAuthPolicy::same_uid(dirs.uid),
        supervisor_pid: None,
        config: Some(server_env),
    })
    .await
    .expect("boot server");

    let sock = boot.socket_path().to_path_buf();
    let reply = ask_socket(
        &sock,
        None,
        108,
        &LocalRequest::Command {
            name: "config-check".to_owned(),
            args: None,
        },
        Duration::from_secs(3),
    )
    .await
    .expect("ask config-check");
    let LocalReply::Answered(answer) = reply else {
        panic!("expected Answered reply");
    };
    let LocalAnswer::Answer { value } = *answer else {
        panic!("expected Answer payload");
    };
    let live_report: ConfigCommandReport = serde_json::from_value(value).expect("parse report");
    assert!(live_report.ok);
    assert!(live_report.online);
    assert!(live_report.revision >= 1);
    boot.shutdown().await;
}

struct XorShift64(u64);

impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, max: u64) -> u64 {
        self.next() % max
    }
}

#[test]
fn property_fuzzer_50_seeds_12500_ops_precedence_trust_locks_acks_and_redaction() {
    let dirs = TestDirs::new();
    let hostile_dir = dirs.root.join("fuzz-hostile");
    fs::create_dir(&hostile_dir).expect("mkdir hostile");
    fs::set_permissions(&hostile_dir, fs::Permissions::from_mode(0o777)).expect("chmod 777");
    let hostile_file = hostile_dir.join("evil.json");
    fs::write(&hostile_file, r#"{ "listen": { "host": "203.0.113.9" } }"#).expect("write evil");

    let mut total_ops = 0usize;
    for seed in 1u64..=50 {
        let mut rng = XorShift64(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let seed_cfg = dirs.root.join(format!("s{seed}_c"));
        let seed_pol = dirs.root.join(format!("s{seed}_p"));
        let seed_nix = dirs.root.join(format!("s{seed}_n"));
        for d in [&seed_cfg, &seed_pol, &seed_nix] {
            fs::create_dir(d).expect("mkdir seed");
            fs::set_permissions(d, fs::Permissions::from_mode(0o700)).expect("chmod 700");
        }

        let mut env = ConfigEnv::with_device_policy(
            seed_cfg.clone(),
            seed_pol.clone(),
            dirs.uid,
            dirs.gid,
            None,
            vec![0, dirs.uid],
        );
        env.settle_window = Duration::ZERO;
        let publisher = ConfigPublisher::with_primary(env);
        let mut last_rev = publisher.current_revision();
        let mut held_trusted_host: Option<String> = None;

        for step in 0..250u64 {
            total_ops += 1;
            let op = rng.range(10);
            let pol_file = seed_pol.join("ultron-roam.json");
            let usr_file = seed_cfg.join("ultron-roam.json");

            match op {
                0..=2 => {
                    let host = format!("10.0.0.{}", (rng.range(4) + 1));
                    let _ = fs::remove_file(&usr_file);
                    write_private_file(
                        &usr_file,
                        &format!(
                            r#"{{ "listen": {{ "host": "{host}", "port": {} }}, "secret": "{USER_SECRET_CANARY}" }}"#,
                            8000 + rng.range(100)
                        ),
                    );
                }
                3..=4 => {
                    let host = format!("127.0.0.{}", (rng.range(4) + 1));
                    let _ = fs::remove_file(&pol_file);
                    write_private_file(
                        &pol_file,
                        &format!(r#"{{ "listen": {{ "host": "{host}" }}, "secret": "{POLICY_SECRET_CANARY}" }}"#),
                    );
                    held_trusted_host = Some(host);
                }
                5 => {
                    let host = format!("127.0.1.{}", (rng.range(4) + 1));
                    let store_file = seed_nix.join(format!("gen-{step}.json"));
                    write_private_file(&store_file, &format!(r#"{{ "listen": {{ "host": "{host}" }} }}"#));
                    let next_link = seed_pol.join(".next");
                    let _ = fs::remove_file(&next_link);
                    symlink(&store_file, &next_link).expect("nix link");
                    rename(&next_link, &pol_file).expect("nix swap");
                    held_trusted_host = Some(host);
                }
                6 => {
                    let _ = fs::remove_file(&pol_file);
                    symlink(&hostile_file, &pol_file).expect("hostile symlink");
                }
                7 => {
                    let _ = fs::remove_file(&usr_file);
                    write_private_file(&usr_file, &format!(r#"{{ "bad": "{USER_SECRET_CANARY}", "#));
                }
                8 => {
                    let _ = fs::remove_file(&pol_file);
                    held_trusted_host = None;
                }
                _ => {
                    let _ = fs::remove_file(&usr_file);
                }
            }

            let rev = publisher.reconcile_now();
            assert!(rev >= last_rev, "revision moved backwards: {rev} < {last_rev}");
            if rev > 1 {
                assert!(!publisher.submit_ack(
                    PRIMARY_CONFIG_FILE,
                    OwnerAck {
                        owner: "base".to_owned(),
                        revision: rev - 1,
                        ok: true,
                        diagnostics: Vec::new(),
                    },
                ));
            }
            last_rev = rev;

            let report = publisher.snapshot_report();
            let raw_json = serde_json::to_string(&report).expect("serialize report");
            assert_no_secret_leak(&raw_json);
            assert!(!raw_json.contains("203.0.113.9"), "untrusted symlink value leaked");

            let snap = &report.snapshots[0];
            if let Some(expected_host) = &held_trusted_host {
                let host_entry = snap
                    .entries
                    .iter()
                    .find(|e| e.pointer == "/listen/host")
                    .expect("policy host entry must hold");
                assert_eq!(host_entry.shown_value, Some(json!(expected_host)));
                assert!(host_entry.locked);
                assert_eq!(host_entry.origin.layer, ConfigLayer::DevicePolicy);
            }
        }

        let _ = fs::remove_dir_all(&seed_cfg);
        let _ = fs::remove_dir_all(&seed_pol);
        let _ = fs::remove_dir_all(&seed_nix);
    }

    fs::set_permissions(&hostile_dir, fs::Permissions::from_mode(0o700)).expect("restore hostile");
    assert_eq!(total_ops, 12_500);
}

#[test]
fn perf_200_files_edit_to_last_owner_ack_under_1000ms_p95() {
    let dirs = TestDirs::new();
    let mut env = dirs.config_env(Duration::from_millis(20));
    env.settle_window = Duration::ZERO;
    let publisher = ConfigPublisher::new(env);
    let last_ack_rev = Arc::new(AtomicU64::new(0));

    for i in 0..200usize {
        let name = format!("plugin-{i:03}.json");
        let owner = format!("owner-{i:03}");
        let mut display = ConfigDisplay::new();
        display.insert("/value", roam_core::config::DisplayRule::Value);
        publisher
            .register_file(ConfigFileSpec {
                name: name.clone(),
                owner: owner.clone(),
                format: ConfigFormat::Jsonc,
                display,
                allow_compat_pi: false,
                server_only_owners: Vec::new(),
            })
            .expect("register");
        write_private_file(&dirs.config_dir.join(&name), &format!(r#"{{ "value": {i} }}"#));

        let ack_counter = Arc::clone(&last_ack_rev);
        let owner_name = owner.clone();
        publisher.register_sync_owner(
            owner,
            name,
            Arc::new(move |snap, _eff| {
                ack_counter.fetch_max(snap.revision, Ordering::SeqCst);
                OwnerAck {
                    owner: owner_name.clone(),
                    revision: snap.revision,
                    ok: snap.is_healthy(),
                    diagnostics: Vec::new(),
                }
            }),
        );
    }

    let _ = publisher.reconcile_now();

    let mut samples_ms = Vec::with_capacity(20);
    for round in 0..20u64 {
        let idx = (round as usize * 17) % 200;
        let path = dirs.config_dir.join(format!("plugin-{idx:03}.json"));
        let start = Instant::now();
        write_private_file(&path, &format!(r#"{{ "value": {} }}"#, 1000 + round));
        let rev = publisher.reconcile_now();
        assert_eq!(last_ack_rev.load(Ordering::SeqCst), rev);
        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        samples_ms.push(elapsed_ms);
    }

    samples_ms.sort_by(f64::total_cmp);
    let p50 = samples_ms[samples_ms.len() / 2];
    let p95 = samples_ms[(samples_ms.len() * 95 / 100).min(samples_ms.len() - 1)];
    let p99 = samples_ms[(samples_ms.len() * 99 / 100).min(samples_ms.len() - 1)];
    eprintln!("200-file edit->ACK latency: p50={p50:.2}ms p95={p95:.2}ms p99={p99:.2}ms");
    assert!(
        p95 <= 1000.0,
        "200-file edit->ACK p95 {p95:.2}ms exceeded 1000ms budget"
    );
}
