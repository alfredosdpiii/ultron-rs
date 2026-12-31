//! PR-24 integration tests: fake-clock transition table, live real-surface multi-process E2E
//! (20 concurrent opens, idle stop, crash-loop -> Exhausted -> explicit retry -> incompatible gen -> stop --wait 2 -> zero orphans),
//! authenticated HTTP routes (`/_ultron-roam/workers/*` + `/_ultron-roam/workers/*`), and cold-worker handshake perf benchmark.

use roam_core::SessionId;
use roam_core::worker::{
    FenceError, FenceStamp, SessionWorkerMachine, WorkerEffect, WorkerEvent, WorkerLifecycleState, WorkerPolicy,
};
use roam_server::boot::{BootedServer, ListenSpec, ServerBootConfig, ServerPaths};
use roam_server::identity::wall_now_ms;
use roam_server::lease::PeerAuthPolicy;
use roam_server::workers::{
    WORKERS_ENSURE_PATH, WORKERS_RETRY_PATH, WORKERS_STATUS_PATH, WORKERS_STOP_PATH, WorkerCommandSpec,
    WorkerSupervisor, WorkerSupervisorError, is_pid_alive,
};
use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn sid(raw: &str) -> SessionId {
    raw.parse().expect("valid session id")
}

fn test_tmp_base() -> PathBuf {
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

fn make_boot_config() -> (TempDir, ServerBootConfig) {
    let td = TempDir::new_in(test_tmp_base()).expect("tempdir");
    fs::set_permissions(td.path(), fs::Permissions::from_mode(0o700)).expect("chmod td");
    let data = td.path().join("d");
    let state = td.path().join("s");
    let rt = td.path().join("r");
    for dir in [&data, &state, &rt] {
        fs::create_dir(dir).expect("mkdir");
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    }
    let cfg = ServerBootConfig {
        paths: ServerPaths {
            data_dir: data,
            state_dir: state,
            runtime_dir: Some(rt),
            max_sun_path_bytes: 108,
        },
        listen: ListenSpec {
            host: "127.0.0.1".to_owned(),
            port: 0,
            public_hosts: Vec::new(),
        },
        version: "1.0.2-test".to_owned(),
        build: Some("test-pr24".to_owned()),
        epoch: Some(1),
        supervisor_pid: None,
        no_open: true,
        auth: PeerAuthPolicy::current_user(),
        config: None,
    };
    (td, cfg)
}

async fn worker_http(port: u16, method: &str, path: &str, bearer: Option<&str>, body: Option<&str>) -> (u16, Value) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    let body_bytes = body.map_or(&[][..], str::as_bytes);
    let mut raw = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body_bytes.len()
    );
    if let Some(tok) = bearer {
        raw.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    if body.is_some() {
        raw.push_str("Content-Type: application/json\r\n");
    }
    raw.push_str("\r\n");
    stream.write_all(raw.as_bytes()).await.expect("write headers");
    if !body_bytes.is_empty() {
        stream.write_all(body_bytes).await.expect("write body");
    }
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read response");
    let text = String::from_utf8_lossy(&buf);
    let status = text
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .expect("http status");
    let body_str = text.split_once("\r\n\r\n").map_or("", |(_, b)| b);
    let json_val: Value = serde_json::from_str(body_str).unwrap_or_else(|_| json!({ "raw": body_str }));
    (status, json_val)
}

#[test]
fn worker_fake_clock_transition_table_comprehensive() {
    let policy = WorkerPolicy {
        idle_timeout_ms: 500,
        startup_timeout_ms: 2_000,
        drain_timeout_ms: 300,
        max_crash_attempts: 2,
        initial_backoff_ms: 100,
        max_backoff_ms: 1_000,
        crash_window_ms: 60_000,
    };

    let mut m = SessionWorkerMachine::new(sid("tbl-sess"), policy);
    assert_eq!(
        m.step(WorkerEvent::Ensure { required_gen: 1 }, 0),
        vec![WorkerEffect::Spawn { epoch: 1, gen_id: 1 }]
    );
    assert!(m.step(WorkerEvent::Ensure { required_gen: 1 }, 1).is_empty());
    let _ = m.step(WorkerEvent::ChildSpawned { epoch: 1, pid: 1001 }, 5);
    let _ = m.step(
        WorkerEvent::HandshakeReady {
            epoch: 1,
            pid: 1001,
            gen_id: 1,
            lease_token: "t1".to_owned(),
        },
        10,
    );

    let stamp1 = FenceStamp {
        session_id: sid("tbl-sess"),
        epoch: 1,
        lease_token: "t1".to_owned(),
    };
    assert!(m.check_fence(&stamp1).is_ok());

    let _ = m.step(WorkerEvent::ToolStarted, 15);
    let _ = m.step(WorkerEvent::ReleaseDemand, 20);
    let _ = m.step(WorkerEvent::ReleaseDemand, 25);
    assert!(m.access().idle_deadline_ms.is_none(), "active tool blocks idle");

    assert_eq!(
        m.step(WorkerEvent::ToolFinished, 30),
        vec![WorkerEffect::ArmIdleTimer { deadline_ms: 530 }]
    );
    assert_eq!(
        m.step(WorkerEvent::Ensure { required_gen: 1 }, 400),
        vec![WorkerEffect::CancelIdleTimer],
        "late demand cancels idle stop"
    );
    assert!(m.step(WorkerEvent::TimerTick, 600).is_empty());

    assert_eq!(
        m.step(WorkerEvent::Ensure { required_gen: 2 }, 700),
        vec![WorkerEffect::SendDrain { epoch: 1, pid: 1001 }]
    );
    assert_eq!(m.check_fence(&stamp1), Err(FenceError::DrainingEpoch { epoch: 1 }));
    assert_eq!(
        m.step(
            WorkerEvent::ChildExited {
                epoch: 1,
                pid: 1001,
                reason: "gen_upgrade".to_owned(),
            },
            710
        ),
        vec![WorkerEffect::Spawn { epoch: 2, gen_id: 2 }]
    );
    let _ = m.step(
        WorkerEvent::HandshakeReady {
            epoch: 2,
            pid: 1002,
            gen_id: 2,
            lease_token: "t2".to_owned(),
        },
        720,
    );
    assert_eq!(
        m.check_fence(&stamp1),
        Err(FenceError::SupersededEpoch {
            presented: 1,
            current: 2
        })
    );

    let _ = m.step(
        WorkerEvent::ChildExited {
            epoch: 2,
            pid: 1002,
            reason: "crash-1".to_owned(),
        },
        800,
    );
    assert_eq!(
        m.step(WorkerEvent::TimerTick, 900),
        vec![WorkerEffect::Spawn { epoch: 3, gen_id: 2 }]
    );
    let _ = m.step(
        WorkerEvent::ChildExited {
            epoch: 3,
            pid: 1003,
            reason: "crash-2".to_owned(),
        },
        950,
    );
    assert!(matches!(
        m.access().state,
        WorkerLifecycleState::Exhausted { attempts: 2, .. }
    ));

    assert_eq!(
        m.step(WorkerEvent::ExplicitRetry { required_gen: 2 }, 1000),
        vec![WorkerEffect::Spawn { epoch: 4, gen_id: 2 }]
    );
    let _ = m.step(
        WorkerEvent::HandshakeReady {
            epoch: 4,
            pid: 1004,
            gen_id: 2,
            lease_token: "t4".to_owned(),
        },
        1010,
    );
    assert_eq!(
        m.step(WorkerEvent::ServerStop, 1100),
        vec![WorkerEffect::SendDrain { epoch: 4, pid: 1004 }]
    );
    assert_eq!(
        m.step(WorkerEvent::DrainTimeout, 1400),
        vec![WorkerEffect::ForceKill { epoch: 4, pid: 1004 }]
    );
}

#[tokio::test]
async fn worker_live_real_surface_single_flight_idle_crash_retry_stop() {
    let policy = WorkerPolicy {
        idle_timeout_ms: 250,
        startup_timeout_ms: 5_000,
        drain_timeout_ms: 500,
        max_crash_attempts: 3,
        initial_backoff_ms: 25,
        max_backoff_ms: 100,
        crash_window_ms: 60_000,
    };
    let supervisor = WorkerSupervisor::new(policy, WorkerCommandSpec::default_shell_worker());
    let sess_a = sid("live-alpha");
    let sess_b = sid("live-beta");

    let mut seen_pids: HashSet<u32> = HashSet::new();

    // Race 20 concurrent opens for each of the two sessions.
    let mut handles_a = Vec::new();
    let mut handles_b = Vec::new();
    for _ in 0..20 {
        let sup_a = Arc::clone(&supervisor);
        let sa = sess_a.clone();
        handles_a.push(tokio::spawn(async move { sup_a.ensure_worker(&sa, 1).await }));

        let sup_b = Arc::clone(&supervisor);
        let sb = sess_b.clone();
        handles_b.push(tokio::spawn(async move { sup_b.ensure_worker(&sb, 1).await }));
    }

    let mut leases_a = Vec::new();
    for h in handles_a {
        leases_a.push(h.await.expect("join a").expect("ensure a"));
    }
    let mut leases_b = Vec::new();
    for h in handles_b {
        leases_b.push(h.await.expect("join b").expect("ensure b"));
    }

    let pid_a = leases_a[0].pid;
    let pid_b1 = leases_b[0].pid;
    seen_pids.insert(pid_a);
    seen_pids.insert(pid_b1);
    assert_ne!(pid_a, pid_b1, "distinct sessions must run distinct child processes");
    assert!(leases_a.iter().all(|l| l.epoch == 1 && l.pid == pid_a));
    assert!(leases_b.iter().all(|l| l.epoch == 1 && l.pid == pid_b1));
    assert!(is_pid_alive(pid_a));
    assert!(is_pid_alive(pid_b1));

    // Verify fencing accepts live lease and rejects forged token.
    assert!(supervisor.validate_append(&leases_a[0].fence_stamp()).is_ok());
    let mut forged = leases_a[0].fence_stamp();
    forged.lease_token = "forged-token".to_owned();
    assert_eq!(supervisor.validate_append(&forged), Err(FenceError::InvalidLeaseToken));

    // Drop all 20 demands on sess_a and let its 250ms test idle clock expire.
    for _ in 0..20 {
        supervisor.release_demand(&sess_a);
    }
    tokio::time::sleep(Duration::from_millis(650)).await;
    let status_after_idle = supervisor.status();
    let alpha_row = status_after_idle
        .iter()
        .find(|w| w.session_id == "live-alpha")
        .expect("alpha status");
    assert_eq!(
        alpha_row.state, "stopped",
        "alpha should have drained after idle timeout"
    );
    assert!(!is_pid_alive(pid_a), "alpha child PID must be dead after idle drain");
    assert!(
        supervisor.validate_append(&leases_a[0].fence_stamp()).is_err(),
        "stopped alpha epoch must be fenced out"
    );

    // Crash-loop sess_b through the crash budget (3 real SIGKILL terminations).
    let mut current_lease_b = leases_b[0].clone();
    let stale_stamp_b1 = current_lease_b.fence_stamp();
    for crash_round in 1..=3 {
        let kill_pid = current_lease_b.pid;
        seen_pids.insert(kill_pid);
        let raw = i32::try_from(kill_pid).expect("pid i32");
        let rpid = Pid::from_raw(raw).expect("valid pid");
        let _ = kill_process(rpid, Signal::KILL);

        // Wait for watcher to observe exit.
        let mut observed_exit = false;
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(25)).await;
            let row = supervisor
                .status()
                .into_iter()
                .find(|w| w.session_id == "live-beta")
                .expect("beta row");
            if row.state == "crashed" || row.state == "exhausted" {
                observed_exit = true;
                break;
            }
        }
        assert!(
            observed_exit,
            "crash round {crash_round} must transition to crashed/exhausted"
        );

        if crash_round < 3 {
            tokio::time::sleep(Duration::from_millis(120)).await;
            current_lease_b = supervisor
                .ensure_worker(&sess_b, 1)
                .await
                .expect("respawn after backoff");
            seen_pids.insert(current_lease_b.pid);
        }
    }

    // Verify Exhausted state with failure reason and ensure refusal.
    let exhausted_row = supervisor
        .status()
        .into_iter()
        .find(|w| w.session_id == "live-beta")
        .expect("beta exhausted row");
    assert_eq!(exhausted_row.state, "exhausted");
    assert!(exhausted_row.reason.as_deref().is_some_and(|r| !r.is_empty()));
    assert!(matches!(
        supervisor.ensure_worker(&sess_b, 1).await,
        Err(WorkerSupervisorError::Exhausted { attempts: 3, .. })
    ));

    // Explicit retry resets crash budget and spawns a new monotonic epoch.
    let retried = supervisor
        .retry_worker(&sess_b, 1)
        .await
        .expect("explicit retry should recover");
    seen_pids.insert(retried.pid);
    assert!(retried.epoch > current_lease_b.epoch);
    assert!(is_pid_alive(retried.pid));
    assert_eq!(
        supervisor.validate_append(&stale_stamp_b1),
        Err(FenceError::SupersededEpoch {
            presented: 1,
            current: retried.epoch,
        })
    );
    assert!(supervisor.validate_append(&retried.fence_stamp()).is_ok());

    // Incompatible generation drains and respawns.
    let upgraded = supervisor
        .ensure_worker(&sess_b, 2)
        .await
        .expect("incompatible gen respawn");
    seen_pids.insert(upgraded.pid);
    assert_eq!(upgraded.gen_id, 2);
    assert!(upgraded.epoch > retried.epoch);
    assert_ne!(upgraded.pid, retried.pid);
    assert!(!is_pid_alive(retried.pid), "old gen worker must be reaped");
    assert!(supervisor.validate_append(&retried.fence_stamp()).is_err());
    assert!(supervisor.validate_append(&upgraded.fence_stamp()).is_ok());

    // Clean stop --wait 2 -> ZERO live child PIDs remain.
    let report = supervisor.stop_all(Duration::from_secs(2)).await;
    assert!(
        report.surviving_pids.is_empty(),
        "zero orphans allowed after stop: {:?}",
        report.surviving_pids
    );
    for pid in seen_pids {
        assert!(!is_pid_alive(pid), "orphan pid {pid} survived stop_all");
    }
}

#[tokio::test]
async fn worker_http_routes_auth_and_p4_mirror() {
    let (_td, cfg) = make_boot_config();
    let server = BootedServer::boot(cfg).await.expect("boot server");
    let port = server.port();

    // Unauthenticated requests are rejected with 401 on both /_ultron-roam and /_ultron-roam.
    let (s1, _) = worker_http(port, "GET", WORKERS_STATUS_PATH, None, None).await;
    assert_eq!(s1, 401);
    let (s2, _) = worker_http(port, "GET", "/_ultron-roam/workers/status", None, None).await;
    assert_eq!(s2, 401);

    let now = wall_now_ms();
    let (_, owner_link_tok, _) = server.identity().mint_owner_link(now).expect("mint owner link");
    let owner_auth = server
        .identity()
        .redeem_owner_link(&owner_link_tok, "Owner", now)
        .expect("redeem owner link");
    let token = owner_auth.token;

    let (st_ensure, body_ensure) = worker_http(
        port,
        "POST",
        WORKERS_ENSURE_PATH,
        Some(&token),
        Some(r#"{"sessionId":"http-sess-1","genId":1}"#),
    )
    .await;
    assert_eq!(st_ensure, 200, "ensure body: {body_ensure}");
    let pid = body_ensure["lease"]["pid"].as_u64().expect("pid") as u32;
    assert!(is_pid_alive(pid));

    // Mirror under /_ultron-roam/workers/status returns the live worker.
    let (st_status, body_status) = worker_http(port, "GET", "/_ultron-roam/workers/status", Some(&token), None).await;
    assert_eq!(st_status, 200);
    let workers = body_status["workers"].as_array().expect("workers array");
    assert_eq!(workers.len(), 1);
    assert_eq!(workers[0]["session_id"], "http-sess-1");
    assert_eq!(workers[0]["state"], "ready");

    let (st_retry, _) = worker_http(
        port,
        "POST",
        WORKERS_RETRY_PATH,
        Some(&token),
        Some(r#"{"sessionId":"http-sess-1","genId":1}"#),
    )
    .await;
    assert_eq!(st_retry, 200);

    let (st_stop, _) = worker_http(
        port,
        "POST",
        WORKERS_STOP_PATH,
        Some(&token),
        Some(r#"{"sessionId":"http-sess-1","waitSecs":2}"#),
    )
    .await;
    assert_eq!(st_stop, 200);
    assert!(!is_pid_alive(pid));

    server.shutdown().await;
}

#[tokio::test]
async fn worker_cold_handshake_perf_benchmark() {
    let supervisor = WorkerSupervisor::with_defaults();
    let mut pids = Vec::new();
    for idx in 0..20u32 {
        let session_id = sid(&format!("bench-sess-{idx:02}"));
        let lease = supervisor
            .ensure_worker(&session_id, 1)
            .await
            .expect("cold worker ensure");
        pids.push(lease.pid);
    }

    let traces = supervisor.handshake_traces();
    assert_eq!(traces.len(), 20);
    let mut latencies: Vec<f64> = traces.iter().map(|t| t.request_to_ready_ms).collect();
    latencies.sort_by(f64::total_cmp);

    let n = latencies.len();
    let min_ms = latencies[0];
    let max_ms = latencies[n - 1];
    let p50_ms = latencies[n / 2];
    let p95_idx = ((n as f64) * 0.95).ceil() as usize - 1;
    let p95_ms = latencies[p95_idx.min(n - 1)];
    let mean_ms = latencies.iter().sum::<f64>() / (n as f64);

    let report = json!({
        "benchmark": "pr24_cold_worker_handshake",
        "samples": n,
        "min_ms": min_ms,
        "p50_ms": p50_ms,
        "p95_ms": p95_ms,
        "max_ms": max_ms,
        "mean_ms": mean_ms,
        "cap_p95_ms": 2000.0,
    });
    println!("BENCH_JSON {report}");
    assert!(
        p95_ms <= 2000.0,
        "cold worker handshake p95 {p95_ms:.2}ms exceeded 2000.0ms cap"
    );

    let stop_report = supervisor.stop_all(Duration::from_secs(2)).await;
    assert!(stop_report.surviving_pids.is_empty());
    for pid in pids {
        assert!(!is_pid_alive(pid), "bench worker pid {pid} survived stop_all");
    }
}
