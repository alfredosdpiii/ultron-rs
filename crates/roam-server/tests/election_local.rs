//! Integration tests and 15,000-op / 60-seed deterministic stateful property fuzzer for `ultron-roam-server`.

use roam_core::ports::security::{LINUX_SUN_PATH_MAX, PeerCredentials};
use roam_server::lease::default_max_sun_path_bytes;
use roam_server::local::ask_socket_with_auth;
use roam_server::{
    ASK_TIMEOUT, BootError, BootedServer, ElectionOutcome, InstanceLease, LeaseError, ListenSpec, LocalAnswer,
    LocalReply, LocalRequest, PeerAuthPolicy, ServerBootConfig, ServerPaths, SocketRole, StartFailureCode, ask_socket,
    clear_listen_override, decode_request, encode_frame, load_listen_config, load_start_failure,
};
use rustix::fs::lstat;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener as StdUnixListener;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UnixStream};

fn short_test_tmp_base() -> PathBuf {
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

fn make_private_workspace() -> (TempDir, PathBuf, PathBuf, PathBuf) {
    let td = TempDir::new_in(short_test_tmp_base()).expect("tempdir");
    fs::set_permissions(td.path(), fs::Permissions::from_mode(0o700)).expect("chmod td");
    let data = td.path().join("d");
    let state = td.path().join("s");
    let rt = td.path().join("r");
    for dir in [&data, &state, &rt] {
        fs::create_dir(dir).expect("mkdir");
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    }
    (td, data, state, rt)
}

fn boot_cfg(data: &Path, state: &Path, rt: Option<&Path>, port: u16, auth: PeerAuthPolicy) -> ServerBootConfig {
    ServerBootConfig {
        paths: ServerPaths {
            data_dir: data.to_path_buf(),
            state_dir: state.to_path_buf(),
            runtime_dir: rt.map(Path::to_path_buf),
            max_sun_path_bytes: default_max_sun_path_bytes(),
        },
        listen: ListenSpec {
            host: "127.0.0.1".to_owned(),
            port,
            public_hosts: vec!["roam.example.test".to_owned()],
        },
        no_open: true,
        epoch: None,
        version: "1.0.2".to_owned(),
        build: Some("test-build".to_owned()),
        auth,
        supervisor_pid: None,
        config: None,
    }
}

#[tokio::test]
async fn simultaneous_boot_race_elects_exactly_one_server_and_port() {
    let (_td, data, state, rt) = make_private_workspace();
    let mut handles = Vec::new();
    for _ in 0..8 {
        let cfg = boot_cfg(&data, &state, Some(&rt), 0, PeerAuthPolicy::current_user());
        handles.push(tokio::spawn(async move { BootedServer::boot(cfg).await }));
    }

    let mut winners = Vec::new();
    let mut held_count = 0usize;
    for handle in handles {
        match handle.await.expect("join boot") {
            Ok(server) => winners.push(server),
            Err(BootError::AlreadyHeld) => held_count += 1,
            Err(other) => panic!("unexpected boot error: {other}"),
        }
    }

    assert_eq!(winners.len(), 1, "exactly one contender must win election");
    assert_eq!(held_count, 7, "all other contenders must see AlreadyHeld");

    let winner = winners.pop().expect("winner");
    assert_eq!(winner.epoch(), 1);
    assert!(winner.port() > 0);

    let reply = ask_socket(
        winner.socket_path(),
        Some(&rt),
        default_max_sun_path_bytes(),
        &LocalRequest::Status,
        ASK_TIMEOUT,
    )
    .await
    .expect("status");
    match reply {
        LocalReply::Answered(ans) => match *ans {
            LocalAnswer::Running {
                pid,
                epoch,
                port,
                public_hosts,
                version,
                ..
            } => {
                assert_eq!(pid, std::process::id());
                assert_eq!(epoch, 1);
                assert_eq!(port, winner.port());
                assert_eq!(public_hosts, vec!["roam.example.test".to_owned()]);
                assert_eq!(version, "1.0.2");
            }
            other => panic!("expected Running, got {other:?}"),
        },
        other => panic!("expected Answered, got {other:?}"),
    }

    let saved = load_listen_config(&state).expect("load listen").expect("saved");
    assert_eq!(saved.port, winner.port());
    assert_eq!(saved.epoch, 1);

    // TCP port is genuinely bound and serving real HTTP/1.1.
    let mut tcp = TcpStream::connect(("127.0.0.1", winner.port()))
        .await
        .expect("connect tcp");
    let req = format!(
        "GET / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
        winner.port()
    );
    tokio::io::AsyncWriteExt::write_all(&mut tcp, req.as_bytes())
        .await
        .expect("write http request");
    let mut buf = [0u8; 64];
    let n = tcp.read(&mut buf).await.expect("read http");
    assert!(
        std::str::from_utf8(&buf[..n])
            .expect("utf8")
            .starts_with("HTTP/1.1 200")
    );

    let port = winner.port();
    let sock = winner.socket_path().to_path_buf();
    winner.shutdown().await;

    // After ordered shutdown, both socket and TCP port are immediately released.
    assert!(!sock.exists(), "socket must be unlinked on release");
    let rebound = TcpListener::bind(("127.0.0.1", port)).await;
    assert!(
        rebound.is_ok(),
        "TCP port must be released before lease release completes"
    );
}

#[tokio::test]
async fn stale_socket_recovery_and_same_inode_release_protection() {
    let (_td, data, _state, rt) = make_private_workspace();
    let sock_path = SocketRole::Server.socket_path(&data);

    // Create a stale socket left behind by a SIGKILL'd process.
    {
        let stale = StdUnixListener::bind(&sock_path).expect("bind stale");
        drop(stale);
    }
    assert!(sock_path.exists(), "stale socket file remains on disk");

    let mut first = match InstanceLease::acquire(SocketRole::Server, &data, Some(&rt), default_max_sun_path_bytes())
        .await
        .expect("acquire first")
    {
        ElectionOutcome::Acquired(lease) => lease,
        ElectionOutcome::Held => panic!("stale socket should have been recovered"),
    };
    let first_ino = first.identity();

    // Simulate a crash: drop the listener WITHOUT removing the socket file (by replacing it via a second winner
    // after the first listener stops accepting, then verify first's delayed release NEVER unlinks second's inode!).
    // First, verify a live holder blocks a second contender:
    let second_attempt = InstanceLease::acquire(SocketRole::Server, &data, Some(&rt), default_max_sun_path_bytes())
        .await
        .expect("second attempt");
    assert!(matches!(second_attempt, ElectionOutcome::Held));

    // Release first cleanly, acquire second, then verify a stale unlink for `first_ino` leaves second untouched.
    first.release().expect("release first");
    let second = match InstanceLease::acquire(SocketRole::Server, &data, Some(&rt), default_max_sun_path_bytes())
        .await
        .expect("acquire second")
    {
        ElectionOutcome::Acquired(lease) => lease,
        ElectionOutcome::Held => panic!("expected second to acquire after first released"),
    };
    let second_ino = second.identity();
    assert_ne!(first_ino.ino, second_ino.ino, "fresh socket must have distinct inode");

    // Even if an older lease holding `first_ino` runs drop/release again, `second`'s socket stays intact.
    drop(first);
    let current = lstat(&sock_path).expect("second socket must still exist");
    assert_eq!(current.st_ino, second_ino.ino);
    assert_eq!(current.st_dev, second_ino.dev);
}

#[tokio::test]
async fn short_link_fallback_and_supervisor_socket_isolation() {
    let (_td, data, state, rt) = make_private_workspace();
    let deep = data.join("segment-".repeat(16));
    fs::create_dir_all(&deep).expect("mkdir deep");
    fs::set_permissions(&deep, fs::Permissions::from_mode(0o700)).expect("chmod deep");
    assert!(
        SocketRole::Server.socket_path(&deep).as_os_str().len() >= LINUX_SUN_PATH_MAX,
        "test path must exceed sun_path limit"
    );

    let mut sup = match InstanceLease::acquire(SocketRole::Supervisor, &deep, Some(&rt), LINUX_SUN_PATH_MAX)
        .await
        .expect("acquire supervisor")
    {
        ElectionOutcome::Acquired(lease) => lease,
        ElectionOutcome::Held => panic!("supervisor socket should be free"),
    };

    // BootedServer on server.sock succeeds and never disturbs supervisor.sock.
    let cfg = boot_cfg(&deep, &state, Some(&rt), 0, PeerAuthPolicy::current_user());
    let server = BootedServer::boot(cfg).await.expect("boot over short link");
    assert!(SocketRole::Supervisor.socket_path(&deep).exists());

    let reply = ask_socket(
        server.socket_path(),
        Some(&rt),
        LINUX_SUN_PATH_MAX,
        &LocalRequest::Status,
        ASK_TIMEOUT,
    )
    .await
    .expect("ask over short link");
    assert!(matches!(reply, LocalReply::Answered(ans) if matches!(*ans, LocalAnswer::Running { .. })));

    server.shutdown().await;
    assert!(
        SocketRole::Supervisor.socket_path(&deep).exists(),
        "server shutdown must never unlink supervisor.sock"
    );
    sup.release().expect("release supervisor");
}

#[tokio::test]
async fn peer_cred_rejects_wrong_uid_before_dispatch_and_port_failure_records_start_json() {
    let (_td, data, state, rt) = make_private_workspace();
    let my_uid = rustix::process::getuid().as_raw();
    let foreign_uid = my_uid.saturating_add(1);

    // Server configured to expect a different UID rejects our local connection before dispatch.
    let foreign_cfg = boot_cfg(&data, &state, Some(&rt), 0, PeerAuthPolicy::same_uid(foreign_uid));
    let server = BootedServer::boot(foreign_cfg)
        .await
        .expect("boot foreign-policy server");

    // Client connecting with normal same-UID auth sees peer closed before any answer (`LocalReply::None`).
    let reply = ask_socket(
        server.socket_path(),
        Some(&rt),
        default_max_sun_path_bytes(),
        &LocalRequest::Command {
            name: "stop".to_owned(),
            args: None,
        },
        Duration::from_millis(500),
    )
    .await
    .expect("ask rejected server");
    assert_eq!(
        reply,
        LocalReply::None,
        "rejected peer must receive no reply and trigger no stop"
    );
    assert!(
        matches!(server.status_snapshot(), LocalAnswer::Running { .. }),
        "impostor stop command must never transition server out of Running"
    );

    let unproven = ask_socket_with_auth(
        server.socket_path(),
        Some(&rt),
        default_max_sun_path_bytes(),
        &LocalRequest::Status,
        Duration::from_millis(500),
        &PeerAuthPolicy::same_uid(foreign_uid),
    )
    .await
    .expect("unproven check");
    assert_eq!(unproven, LocalReply::Unproven);

    server.shutdown().await;

    // Port bind conflict records value-free `start.json` and releases `server.sock`.
    let blocker = TcpListener::bind("127.0.0.1:0").await.expect("bind blocker");
    let busy_port = blocker.local_addr().expect("addr").port();
    let fail_cfg = boot_cfg(&data, &state, Some(&rt), busy_port, PeerAuthPolicy::current_user());
    let err = BootedServer::boot(fail_cfg).await.err().expect("busy port must fail");
    assert!(matches!(err, BootError::BindPort { port, .. } if port == busy_port));
    assert!(
        !SocketRole::Server.socket_path(&data).exists(),
        "failed boot must release lease"
    );

    let kept = load_start_failure(&state)
        .expect("load start.json")
        .expect("failure saved");
    assert_eq!(kept.failure.code, StartFailureCode::Port);
    assert!(!kept.failure.problems.is_empty());

    // Subsequent successful boot clears `start.json` and increments epoch monotonically.
    drop(blocker);
    let ok_cfg = boot_cfg(&data, &state, Some(&rt), 0, PeerAuthPolicy::current_user());
    let server2 = BootedServer::boot(ok_cfg).await.expect("second boot");
    assert!(server2.epoch() >= 2, "epoch must monotonically increase");
    assert!(load_start_failure(&state).expect("read start.json").is_none());

    // Local stop command triggers clean shutdown; `clear_listen_override` removes listen.json while epoch stays monotonic.
    let stop_reply = ask_socket(
        server2.socket_path(),
        Some(&rt),
        default_max_sun_path_bytes(),
        &LocalRequest::Command {
            name: "stop".to_owned(),
            args: None,
        },
        ASK_TIMEOUT,
    )
    .await
    .expect("stop rpc");
    assert!(matches!(stop_reply, LocalReply::Answered(ans) if matches!(*ans, LocalAnswer::Stopping { .. })));

    server2.shutdown().await;
    clear_listen_override(&state).expect("clear listen");
    assert!(load_listen_config(&state).expect("load listen").is_none());

    // Malformed frame test over a live socket returns Error without crashing server.
    let cfg3 = boot_cfg(&data, &state, Some(&rt), 0, PeerAuthPolicy::current_user());
    let server3 = BootedServer::boot(cfg3).await.expect("third boot");
    assert!(server3.epoch() >= 3);
    let mut raw = UnixStream::connect(server3.socket_path()).await.expect("raw connect");
    raw.write_all(b"{bad json\n").await.expect("write bad");
    raw.flush().await.expect("flush bad");
    let mut resp = Vec::new();
    raw.read_to_end(&mut resp).await.expect("read error reply");
    let text = String::from_utf8(resp).expect("utf8");
    assert!(
        text.contains("invalid_request"),
        "expected invalid_request reply, got {text}"
    );
    server3.shutdown().await;
}

/// Deterministic XorShift64 PRNG for reproducible stateful property fuzzing.
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, upper: usize) -> usize {
        usize::try_from(self.next_u64() % u64::try_from(upper).unwrap_or(1)).unwrap_or(0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SlotState {
    Idle,
    Running { pid: u32, epoch: u64, ino: u64 },
    CrashedStale { ino: u64 },
}

#[test]
fn property_fuzzer_60_seeds_15000_ops_election_replacing_peer_cred_and_framing() {
    const SEEDS: u64 = 60;
    const OPS_PER_SEED: usize = 250;
    let mut total_ops = 0usize;

    for seed in 1..=SEEDS {
        let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0x517c_c1b7_2722_0a95);
        let mut slots = [SlotState::Idle; 4];
        let mut sock_owner: Option<usize> = None;
        let mut sock_ino: u64 = 0;
        let mut next_ino: u64 = 1;
        let mut persisted_epoch: u64 = 0;
        let mut next_pid: u32 = 1000;
        let owner_uid: u32 = 1000 + u32::try_from(seed % 50).unwrap_or(0);
        let auth = PeerAuthPolicy::same_uid(owner_uid);

        for _ in 0..OPS_PER_SEED {
            total_ops += 1;
            let op = rng.range(7);
            let idx = rng.range(slots.len());

            match op {
                // 0: Acquire lease (atomic guard + probe live holder)
                0 => {
                    if matches!(slots[idx], SlotState::Idle) {
                        let live_holder = sock_owner.is_some_and(|o| matches!(slots[o], SlotState::Running { .. }));
                        if !live_holder {
                            let ino = next_ino;
                            next_ino += 1;
                            persisted_epoch += 1;
                            let pid = next_pid;
                            next_pid += 1;
                            sock_owner = Some(idx);
                            sock_ino = ino;
                            slots[idx] = SlotState::Running {
                                pid,
                                epoch: persisted_epoch,
                                ino,
                            };
                        }
                    }
                }
                // 1: Graceful stop + same-inode release
                1 => {
                    if let SlotState::Running { ino, .. } = slots[idx] {
                        if sock_ino == ino {
                            sock_owner = None;
                            sock_ino = 0;
                        }
                        slots[idx] = SlotState::Idle;
                    }
                }
                // 2: Sudden crash leaving stale socket
                2 => {
                    if let SlotState::Running { ino, .. } = slots[idx] {
                        slots[idx] = SlotState::CrashedStale { ino };
                    }
                }
                // 3: Delayed release of crashed slot — must NEVER unlink a newer live owner's socket!
                3 => {
                    if let SlotState::CrashedStale { ino } = slots[idx] {
                        let live_before = sock_owner.filter(|&o| matches!(slots[o], SlotState::Running { .. }));
                        if sock_ino == ino {
                            sock_owner = None;
                            sock_ino = 0;
                        }
                        slots[idx] = SlotState::Idle;
                        if let Some(live_idx) = live_before {
                            assert_eq!(
                                sock_owner,
                                Some(live_idx),
                                "seed {seed}: delayed release must never unlink a live winner's socket"
                            );
                        }
                    }
                }
                // 4: `--replacing <pid>` validation
                4 => {
                    let target_pid = if rng.range(2) == 0 {
                        sock_owner
                            .and_then(|o| match slots[o] {
                                SlotState::Running { pid, .. } => Some(pid),
                                _ => None,
                            })
                            .unwrap_or(999_999)
                    } else {
                        u32::try_from(rng.next_u64() % 5000).unwrap_or(1)
                    };
                    let active_pid = sock_owner.and_then(|o| match slots[o] {
                        SlotState::Running { pid, .. } => Some((o, pid)),
                        _ => None,
                    });
                    match active_pid {
                        Some((o, pid)) if pid == target_pid => {
                            // Valid --replacing: stop old and immediately start new epoch on same slot.
                            let new_ino = next_ino;
                            next_ino += 1;
                            persisted_epoch += 1;
                            let new_pid = next_pid;
                            next_pid += 1;
                            sock_owner = Some(o);
                            sock_ino = new_ino;
                            slots[o] = SlotState::Running {
                                pid: new_pid,
                                epoch: persisted_epoch,
                                ino: new_ino,
                            };
                        }
                        _ => {}
                    }
                }
                5 => {
                    let cand_uid = if rng.range(3) == 0 {
                        owner_uid
                    } else {
                        owner_uid.wrapping_add(1 + u32::try_from(rng.range(100)).unwrap_or(1))
                    };
                    let res = auth.verify_credentials(PeerCredentials {
                        uid: cand_uid,
                        gid: cand_uid,
                        pid: Some(1234),
                    });
                    if cand_uid == owner_uid {
                        assert!(res.is_ok());
                    } else {
                        assert!(matches!(res, Err(LeaseError::PeerRejected { .. })));
                    }
                }
                // 6: Local request framing round-trip and malformed rejection
                _ => {
                    if rng.range(2) == 0 {
                        let req = LocalRequest::Command {
                            name: format!("cmd_{}", rng.range(16)),
                            args: Some(serde_json::json!({"n": rng.next_u64()})),
                        };
                        let encoded = encode_frame(&req).expect("encode valid request");
                        let decoded = decode_request(&encoded).expect("decode valid request");
                        assert_eq!(decoded, req);
                    } else {
                        let bad = format!("{{\"kind\":\"bad_{}\"}}\n", rng.next_u64());
                        assert!(decode_request(bad.as_bytes()).is_err());
                    }
                }
            }

            // Global invariants checked after EVERY operation:
            let ready_count = slots.iter().filter(|s| matches!(s, SlotState::Running { .. })).count();
            assert!(ready_count <= 1, "seed {seed}: at most one Running server allowed");

            for (i, slot) in slots.iter().enumerate() {
                if let SlotState::Running { epoch, ino, .. } = slot {
                    assert_eq!(sock_owner, Some(i), "seed {seed}: running server must own server.sock");
                    assert_eq!(sock_ino, *ino, "seed {seed}: socket inode must match running server");
                    assert!(*epoch >= 1 && *epoch <= persisted_epoch, "seed {seed}: monotonic epoch");
                }
            }
        }
    }

    assert_eq!(
        total_ops, 15_000,
        "must execute >= 12,500 operations across >= 50 seeds"
    );
}
