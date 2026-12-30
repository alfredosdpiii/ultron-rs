use roam_core::MachineId;
use roam_core::access::Audience;
use roam_core::machine::{
    MachineAccessError, MachineRow, MachineRule, ProtectedPaths, access_of_ticks, normalize_platform_path,
    pi_folders_on, platform_path_is_within, shell_quote_posix, shell_quote_windows,
};
use roam_core::ports::machine::{MachineAccess, MachinePlatform, MachineStatus};
use roam_server::machine::{
    MachineClient, MachineDaemon, MachineDaemonConfig, MachineError, MachineRequest, MachineResponse,
};
use rustix::process::{Pid, test_kill_process};
use sandbox::settings::Mode;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct MachineFixture {
    _tmp: TempDir,
    root_dir: PathBuf,
    home_dir: PathBuf,
    data_dir: PathBuf,
    state_dir: PathBuf,
    daemon: MachineDaemon,
}

fn short_socket_tmp_base() -> PathBuf {
    for var in ["XDG_RUNTIME_DIR", "ULTRON_TMPDIR"] {
        if let Ok(val) = std::env::var(var) {
            let candidate = PathBuf::from(val);
            if candidate.is_dir() {
                return candidate;
            }
        }
    }
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let _ = fs::create_dir_all(&path);
    path
}

impl MachineFixture {
    async fn start(sandbox_mode: Mode, force_sandbox_unavailable: bool) -> Self {
        let tmp = tempfile::Builder::new()
            .prefix("rm-")
            .tempdir_in(short_socket_tmp_base())
            .unwrap();
        let root_dir = tmp.path().join("workspace");
        let home_dir = tmp.path().join("home");
        let data_dir = root_dir.join(".pi-data");
        let state_dir = root_dir.join(".pi-state");
        fs::create_dir_all(&root_dir).unwrap();
        fs::create_dir_all(&home_dir).unwrap();
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&state_dir).unwrap();
        let socket_path = tmp.path().join("machine.sock");
        let protected = ProtectedPaths::new(data_dir.clone(), state_dir.clone());
        let mut cfg = MachineDaemonConfig::new(socket_path, root_dir.clone(), home_dir.clone(), protected);
        cfg.sandbox_mode = sandbox_mode;
        cfg.force_sandbox_unavailable = force_sandbox_unavailable;
        cfg.env_poll_interval = Duration::from_millis(50);
        let daemon = MachineDaemon::start(cfg).await.unwrap();
        Self {
            _tmp: tmp,
            root_dir,
            home_dir,
            data_dir,
            state_dir,
            daemon,
        }
    }

    async fn connect(&self) -> MachineClient {
        MachineClient::connect(self.daemon.socket_path()).await.unwrap()
    }
}

fn pid_is_alive(pid: i32) -> bool {
    Pid::from_raw(pid).is_some_and(|p| test_kill_process(p).is_ok())
}

#[test]
fn access_of_ticks_and_machine_rule_semantics() {
    assert_eq!(access_of_ticks(Audience::Agents, None), MachineAccess::None);
    assert_eq!(
        access_of_ticks(Audience::Agents, Some(&["read", "use"])),
        MachineAccess::None
    );
    assert_eq!(access_of_ticks(Audience::Agents, Some(&["work"])), MachineAccess::Use);

    assert_eq!(access_of_ticks(Audience::People, None), MachineAccess::None);
    assert_eq!(access_of_ticks(Audience::People, Some(&["work"])), MachineAccess::None);
    assert_eq!(access_of_ticks(Audience::People, Some(&["read"])), MachineAccess::Read);
    assert_eq!(
        access_of_ticks(Audience::People, Some(&["read", "use"])),
        MachineAccess::Use
    );

    assert!(matches!(
        MachineRule::authorize_exec(Audience::Agents, Some(&["read"])),
        Err(MachineAccessError::AccessDenied {
            required: MachineAccess::Use,
            actual: MachineAccess::None,
            ..
        })
    ));
    assert!(matches!(
        MachineRule::authorize_exec(Audience::People, Some(&["read"])),
        Err(MachineAccessError::AccessDenied {
            required: MachineAccess::Use,
            actual: MachineAccess::Read,
            ..
        })
    ));
    assert_eq!(
        MachineRule::authorize_exec(Audience::Agents, Some(&["work"])).unwrap(),
        MachineAccess::Use
    );
    assert_eq!(
        MachineRule::authorize_read(Audience::People, Some(&["read"])).unwrap(),
        MachineAccess::Read
    );

    let mut rows = [
        MachineRow::this_device(
            MachineId::try_from("z-device").unwrap(),
            MachinePlatform::Posix,
            MachineStatus::Online,
            MachineAccess::Use,
        ),
        MachineRow::this_device(
            MachineId::try_from("a-device").unwrap(),
            MachinePlatform::Posix,
            MachineStatus::Online,
            MachineAccess::Use,
        ),
    ];
    rows.sort();
    assert_eq!(rows[0].machine_id.as_str(), "a-device");
    assert_eq!(rows[1].machine_id.as_str(), "z-device");
}

#[test]
fn windows_and_posix_path_rules_and_shell_quoting() {
    assert_eq!(
        normalize_platform_path(MachinePlatform::Posix, "/a/b/../c/./d").unwrap(),
        "/a/c/d"
    );
    assert_eq!(
        normalize_platform_path(MachinePlatform::Posix, "/../../etc").unwrap(),
        "/etc"
    );
    assert_eq!(
        normalize_platform_path(MachinePlatform::Windows, r"c:/Users/Alex/../Bob\.\repo").unwrap(),
        r"C:\Users\Bob\repo"
    );
    assert_eq!(
        normalize_platform_path(MachinePlatform::Windows, r"\\?\C:\Pi\logs\..\data").unwrap(),
        r"C:\Pi\data"
    );
    assert_eq!(
        normalize_platform_path(MachinePlatform::Windows, r"\\?\UNC\filesrv\share\a\..\b").unwrap(),
        r"\\filesrv\share\b"
    );
    assert!(
        platform_path_is_within(
            MachinePlatform::Windows,
            r"c:\users\bob\appdata\local\pi\secret.key",
            r"C:\Users\Bob\AppData\Local\Pi"
        )
        .unwrap()
    );
    assert!(!platform_path_is_within(MachinePlatform::Posix, "/home/bob/PI/secret", "/home/bob/pi").unwrap());

    let mut env = BTreeMap::new();
    env.insert("LOCALAPPDATA".to_owned(), r"D:\LocalApp".to_owned());
    let win = pi_folders_on(MachinePlatform::Windows, false, &env, r"C:\Users\Bob");
    assert_eq!(win.data, r"D:\LocalApp\Pi");
    assert_eq!(win.state, r"D:\LocalApp\Pi\logs");
    assert_eq!(win.config, r"C:\Users\Bob\.config\pi");

    let mut xdg = BTreeMap::new();
    xdg.insert("XDG_DATA_HOME".to_owned(), "/srv/xdg/data".to_owned());
    let linux = pi_folders_on(MachinePlatform::Posix, false, &xdg, "/home/bob");
    assert_eq!(linux.data, "/srv/xdg/data/pi");
    assert_eq!(linux.state, "/home/bob/.local/state/pi");

    let mac = pi_folders_on(MachinePlatform::Posix, true, &BTreeMap::new(), "/Users/bob");
    assert_eq!(mac.data, "/Users/bob/Library/Application Support/Pi");

    assert_eq!(shell_quote_posix("plain_arg-1"), "plain_arg-1");
    assert_eq!(shell_quote_posix("hello world"), "'hello world'");
    assert_eq!(shell_quote_posix("it's"), "'it'\"'\"'s'");
    assert_eq!(shell_quote_windows("plain"), "plain");
    assert_eq!(shell_quote_windows(r#"a "b" c\"#), r#""a \"b\" c\\""#);
}

#[tokio::test]
async fn fs_primitives_cwd_symlinks_ignores_and_protected_paths() {
    let fx = MachineFixture::start(Mode::Off, false).await;
    fs::write(fx.root_dir.join(".gitignore"), "ignored_dir/\n*.log\n").unwrap();
    fs::create_dir_all(fx.root_dir.join("src")).unwrap();
    fs::create_dir_all(fx.root_dir.join("ignored_dir")).unwrap();
    fs::write(
        fx.root_dir.join("src/main.rs"),
        "fn main() { println!(\"needle_value\"); }\n",
    )
    .unwrap();
    fs::write(fx.root_dir.join("debug.log"), "needle_value_ignored\n").unwrap();
    fs::write(fx.root_dir.join("ignored_dir/secret.txt"), "needle_value_ignored\n").unwrap();
    fs::write(fx.data_dir.join("token.key"), "needle_value_protected\n").unwrap();
    fs::write(fx.state_dir.join("agent.log"), "needle_value_state\n").unwrap();

    #[cfg(unix)]
    std::os::unix::fs::symlink(fx.data_dir.join("token.key"), fx.root_dir.join("escape_link")).unwrap();

    let work_lease = fx.daemon.grant_lease("lease-work", Audience::Agents, &["work"]);
    let read_only = fx.daemon.grant_lease("lease-read", Audience::People, &["read"]);
    let mut client = fx.connect().await;

    match client
        .call(&MachineRequest::Stat {
            lease_id: read_only.clone(),
            path: "src/main.rs".to_owned(),
        })
        .await
        .unwrap()
    {
        MachineResponse::Stat { entry } => assert!(entry.is_file),
        other => panic!("expected stat, got {other:?}"),
    }

    match client
        .call(&MachineRequest::ListFiles {
            lease_id: read_only.clone(),
            path: ".".to_owned(),
            max_entries: None,
        })
        .await
        .unwrap()
    {
        MachineResponse::ListFiles { entries } => {
            let paths: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
            assert!(paths.contains(&"src/main.rs"));
            assert!(
                !paths
                    .iter()
                    .any(|p| p.contains("debug.log") || p.contains("ignored_dir"))
            );
            assert!(!paths.iter().any(|p| p.contains(".pi-data") || p.contains(".pi-state")));
            assert!(!paths.iter().any(|p| p.contains("escape_link")));
        }
        other => panic!("expected list_files, got {other:?}"),
    }

    match client
        .call(&MachineRequest::Search {
            lease_id: read_only.clone(),
            path: ".".to_owned(),
            query: "needle_value".to_owned(),
            is_regex: false,
            max_matches: None,
        })
        .await
        .unwrap()
    {
        MachineResponse::Search { matches } => {
            assert_eq!(matches.len(), 1);
            assert_eq!(matches[0].path, "src/main.rs");
        }
        other => panic!("expected search, got {other:?}"),
    }

    for bad_path in [".pi-data/token.key", "src/../.pi-state/agent.log", "escape_link"] {
        match client
            .call(&MachineRequest::ReadFile {
                lease_id: work_lease.clone(),
                path: bad_path.to_owned(),
                max_bytes: None,
            })
            .await
            .unwrap()
        {
            MachineResponse::Error {
                error: MachineError::ProtectedPath { .. },
            } => {}
            other => panic!("expected ProtectedPath for {bad_path}, got {other:?}"),
        }
    }

    match client
        .call(&MachineRequest::WriteFile {
            lease_id: read_only.clone(),
            path: "src/new.txt".to_owned(),
            content: "nope".to_owned(),
        })
        .await
        .unwrap()
    {
        MachineResponse::Error {
            error: MachineError::AccessDenied { .. },
        } => {}
        other => panic!("expected AccessDenied for write by read-only person, got {other:?}"),
    }

    match client
        .call(&MachineRequest::WriteFile {
            lease_id: work_lease.clone(),
            path: "src/written.txt".to_owned(),
            content: "hello machine".to_owned(),
        })
        .await
        .unwrap()
    {
        MachineResponse::WriteFile { bytes_written } => assert_eq!(bytes_written, 13),
        other => panic!("expected WriteFile, got {other:?}"),
    }

    fx.daemon.shutdown().await;
}

#[tokio::test]
async fn exec_subprocess_tree_kill_and_cancellation() {
    let fx = MachineFixture::start(Mode::Off, false).await;
    let lease = fx.daemon.grant_lease("lease-tree", Audience::Agents, &["work"]);
    let pid_file = fx.root_dir.join("grandchild.pid");
    let pid_file_str = pid_file.to_string_lossy().into_owned();

    let mut client = fx.connect().await;
    let lease_clone = lease.clone();
    let exec_task = tokio::spawn(async move {
        client
            .call(&MachineRequest::Exec {
                lease_id: lease_clone,
                program: "/bin/sh".to_owned(),
                args: vec!["-c".to_owned(), format!("sleep 60 & echo $! > '{pid_file_str}'; wait")],
                cwd: None,
                env: BTreeMap::new(),
                timeout_ms: Some(10_000),
            })
            .await
    });

    let mut grandchild_pid: Option<i32> = None;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Ok(text) = fs::read_to_string(&pid_file)
            && let Ok(pid) = text.trim().parse::<i32>()
        {
            grandchild_pid = Some(pid);
            break;
        }
        tokio::task::yield_now().await;
    }
    let gpid = grandchild_pid.expect("grandchild pid should be recorded");
    assert!(
        pid_is_alive(gpid),
        "grandchild process {gpid} should be alive before revoke"
    );

    let report = fx.daemon.revoke_lease(&lease);
    assert!(report.killed_processes >= 1);

    let resp = exec_task.await.unwrap().unwrap();
    match resp {
        MachineResponse::Exec { result } => assert!(result.cancelled || result.exit_code != 0),
        other => panic!("expected cancelled exec response, got {other:?}"),
    }

    let mut gone = false;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if !pid_is_alive(gpid) {
            gone = true;
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(
        gone,
        "grandchild PID {gpid} must be terminated on lease revoke (zero orphans)"
    );
    assert_eq!(fx.daemon.active_process_count(&lease), 0);

    fx.daemon.shutdown().await;
}

#[tokio::test]
async fn http_proxy_streaming_and_work_gate() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let body = "0123456789abcdefghijklmnopqrstuvwxyz";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let fx = MachineFixture::start(Mode::Off, false).await;
    let no_work = fx.daemon.grant_lease("agent-no-work", Audience::Agents, &["read"]);
    let with_work = fx.daemon.grant_lease("agent-work", Audience::Agents, &["work"]);
    let mut client = fx.connect().await;

    match client
        .call(&MachineRequest::HttpProxy {
            lease_id: no_work,
            method: "GET".to_owned(),
            url: format!("http://{addr}/ping"),
            headers: BTreeMap::new(),
            body: None,
            max_response_bytes: Some(16),
            timeout_ms: Some(2_000),
        })
        .await
        .unwrap()
    {
        MachineResponse::Error {
            error: MachineError::AccessDenied { .. },
        } => {}
        other => panic!("expected AccessDenied, got {other:?}"),
    }

    match client
        .call(&MachineRequest::HttpProxy {
            lease_id: with_work,
            method: "GET".to_owned(),
            url: format!("http://{addr}/ping"),
            headers: BTreeMap::new(),
            body: None,
            max_response_bytes: Some(10),
            timeout_ms: Some(2_000),
        })
        .await
        .unwrap()
    {
        MachineResponse::HttpProxy { response } => {
            assert_eq!(response.status, 200);
            assert_eq!(response.body, "0123456789");
            assert!(response.truncated);
        }
        other => panic!("expected HttpProxy response, got {other:?}"),
    }

    let _ = server.await;
    fx.daemon.shutdown().await;
}

#[tokio::test]
async fn retained_pty_survives_client_reconnect_and_dies_on_revoke() {
    let fx = MachineFixture::start(Mode::Off, false).await;
    let lease = fx.daemon.grant_lease("lease-pty", Audience::Agents, &["work"]);

    let mut client1 = fx.connect().await;
    let (pty_id, pid) = match client1
        .call(&MachineRequest::PtyOpen {
            lease_id: lease.clone(),
            program: "/bin/sh".to_owned(),
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
        })
        .await
        .unwrap()
    {
        MachineResponse::PtyOpened { pty_id, pid } => (pty_id, pid),
        other => panic!("expected PtyOpened, got {other:?}"),
    };
    drop(client1);

    let mut client2 = fx.connect().await;
    client2
        .call(&MachineRequest::PtyWrite {
            lease_id: lease.clone(),
            pty_id,
            data: "echo RETAINED_PTY_OK\n".to_owned(),
        })
        .await
        .unwrap();

    let mut seen = String::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if let MachineResponse::PtyOutput { output, .. } = client2
            .call(&MachineRequest::PtyRead {
                lease_id: lease.clone(),
                pty_id,
            })
            .await
            .unwrap()
        {
            seen.push_str(&output);
            if seen.contains("RETAINED_PTY_OK") {
                break;
            }
        }
        tokio::task::yield_now().await;
    }
    assert!(seen.contains("RETAINED_PTY_OK"), "retained PTY output was: {seen:?}");

    let report = fx.daemon.revoke_lease(&lease);
    assert_eq!(report.killed_ptys, 1);
    assert_eq!(fx.daemon.active_pty_count(&lease), 0);

    let mut dead = false;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if !pid_is_alive(pid as i32) {
            dead = true;
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(dead, "PTY pid {pid} should be killed on lease revoke");

    fx.daemon.shutdown().await;
}

#[tokio::test]
async fn unavailable_sandbox_fallback_and_required_refusal() {
    let fx_auto = MachineFixture::start(Mode::Auto, true).await;
    let lease_auto = fx_auto.daemon.grant_lease("auto", Audience::Agents, &["work"]);
    let mut client_auto = fx_auto.connect().await;
    match client_auto
        .call(&MachineRequest::Exec {
            lease_id: lease_auto,
            program: "/bin/sh".to_owned(),
            args: vec!["-c".to_owned(), "echo degraded_ok".to_owned()],
            cwd: None,
            env: BTreeMap::new(),
            timeout_ms: Some(5_000),
        })
        .await
        .unwrap()
    {
        MachineResponse::Exec { result } => {
            assert_eq!(result.exit_code, 0);
            assert_eq!(result.stdout.trim(), "degraded_ok");
            assert_eq!(result.sandbox_mode, "degraded:direct");
        }
        other => panic!("expected degraded exec, got {other:?}"),
    }
    fx_auto.daemon.shutdown().await;

    let fx_req = MachineFixture::start(Mode::Required, true).await;
    let lease_req = fx_req.daemon.grant_lease("req", Audience::Agents, &["work"]);
    let mut client_req = fx_req.connect().await;
    match client_req
        .call(&MachineRequest::Exec {
            lease_id: lease_req,
            program: "/bin/sh".to_owned(),
            args: vec!["-c".to_owned(), "echo nope".to_owned()],
            cwd: None,
            env: BTreeMap::new(),
            timeout_ms: Some(5_000),
        })
        .await
        .unwrap()
    {
        MachineResponse::Error {
            error: MachineError::SandboxUnavailable { .. },
        } => {}
        other => panic!("expected SandboxUnavailable, got {other:?}"),
    }
    fx_req.daemon.shutdown().await;
}

#[tokio::test]
async fn live_local_socket_dotfile_replacement_and_revoke_flow() {
    let fx = MachineFixture::start(Mode::Off, false).await;
    let profile_path = fx.home_dir.join(".profile");
    fs::write(&profile_path, "export ROAM_LIVE_TEST_VAR=initial_v1\n").unwrap();
    fx.daemon.refresh_shell_env().unwrap();

    let lease = fx.daemon.grant_lease("live-work", Audience::Agents, &["work"]);
    let mut client = fx.connect().await;

    let watch_id = match client
        .call(&MachineRequest::WatchRegister {
            lease_id: lease.clone(),
            path: ".".to_owned(),
        })
        .await
        .unwrap()
    {
        MachineResponse::WatchRegistered { watch_id } => watch_id,
        other => panic!("expected WatchRegistered, got {other:?}"),
    };
    assert_eq!(fx.daemon.active_watch_count(&lease), 1);

    match client
        .call(&MachineRequest::Exec {
            lease_id: lease.clone(),
            program: "/bin/sh".to_owned(),
            args: vec![
                "-c".to_owned(),
                "printf '%s|%s' \"$(pwd)\" \"$ROAM_LIVE_TEST_VAR\"".to_owned(),
            ],
            cwd: None,
            env: BTreeMap::new(),
            timeout_ms: Some(5_000),
        })
        .await
        .unwrap()
    {
        MachineResponse::Exec { result } => {
            assert_eq!(result.exit_code, 0);
            let canon_root = fs::canonicalize(&fx.root_dir).unwrap();
            assert_eq!(result.stdout, format!("{}|initial_v1", canon_root.display()));
        }
        other => panic!("expected exec result, got {other:?}"),
    }

    let tmp_profile = fx.home_dir.join(".profile.atomic.tmp");
    fs::write(&tmp_profile, "export ROAM_LIVE_TEST_VAR=updated_v2\n").unwrap();
    fs::rename(&tmp_profile, &profile_path).unwrap();
    let _ = fx.daemon.refresh_shell_env().unwrap();

    match client
        .call(&MachineRequest::Exec {
            lease_id: lease.clone(),
            program: "/bin/sh".to_owned(),
            args: vec![
                "-c".to_owned(),
                "printf '%s|%s' \"$(pwd)\" \"$ROAM_LIVE_TEST_VAR\"".to_owned(),
            ],
            cwd: None,
            env: BTreeMap::new(),
            timeout_ms: Some(5_000),
        })
        .await
        .unwrap()
    {
        MachineResponse::Exec { result } => {
            assert_eq!(result.exit_code, 0);
            let canon_root = fs::canonicalize(&fx.root_dir).unwrap();
            assert_eq!(result.stdout, format!("{}|updated_v2", canon_root.display()));
        }
        other => panic!("expected updated exec result, got {other:?}"),
    }

    let report = fx.daemon.revoke_lease(&lease);
    assert_eq!(report.closed_watches, 1);
    assert_eq!(fx.daemon.active_watch_count(&lease), 0);
    assert_eq!(fx.daemon.active_process_count(&lease), 0);

    match client
        .call(&MachineRequest::WatchPoll {
            lease_id: lease.clone(),
            watch_id,
        })
        .await
        .unwrap()
    {
        MachineResponse::Error {
            error: MachineError::InvalidLease { .. },
        } => {}
        other => panic!("expected InvalidLease on watch poll after revoke, got {other:?}"),
    }

    match client
        .call(&MachineRequest::Exec {
            lease_id: lease.clone(),
            program: "/bin/sh".to_owned(),
            args: vec!["-c".to_owned(), "pwd".to_owned()],
            cwd: None,
            env: BTreeMap::new(),
            timeout_ms: Some(5_000),
        })
        .await
        .unwrap()
    {
        MachineResponse::Error {
            error: MachineError::InvalidLease { .. },
        } => {}
        other => panic!("expected InvalidLease on exec after revoke, got {other:?}"),
    }

    fx.daemon.shutdown().await;
}

#[tokio::test]
async fn warm_local_daemon_stat_and_exec_latency_benchmark() {
    let fx = MachineFixture::start(Mode::Off, false).await;
    fs::write(fx.root_dir.join("bench.txt"), "benchmark payload").unwrap();
    let lease = fx.daemon.grant_lease("bench-work", Audience::Agents, &["work"]);
    let mut client = fx.connect().await;

    for _ in 0..10 {
        let _ = client
            .call(&MachineRequest::Stat {
                lease_id: lease.clone(),
                path: "bench.txt".to_owned(),
            })
            .await
            .unwrap();
        let _ = client
            .call(&MachineRequest::Exec {
                lease_id: lease.clone(),
                program: "/bin/true".to_owned(),
                args: Vec::new(),
                cwd: None,
                env: BTreeMap::new(),
                timeout_ms: Some(5_000),
            })
            .await
            .unwrap();
    }

    let mut samples_ms: Vec<f64> = Vec::with_capacity(100);
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let start = Instant::now();
        let stat_resp = client
            .call(&MachineRequest::Stat {
                lease_id: lease.clone(),
                path: "bench.txt".to_owned(),
            })
            .await
            .unwrap();
        assert!(matches!(stat_resp, MachineResponse::Stat { .. }));

        let exec_resp = client
            .call(&MachineRequest::Exec {
                lease_id: lease.clone(),
                program: "/bin/true".to_owned(),
                args: Vec::new(),
                cwd: None,
                env: BTreeMap::new(),
                timeout_ms: Some(5_000),
            })
            .await
            .unwrap();
        assert!(matches!(
            exec_resp,
            MachineResponse::Exec { ref result } if result.exit_code == 0
        ));
        samples_ms.push(start.elapsed().as_secs_f64() * 1000.0);
    }

    samples_ms.sort_by(f64::total_cmp);
    let p50 = samples_ms[49];
    let p95 = samples_ms[94];
    let p99 = samples_ms[98];
    let max = samples_ms[99];
    let mean = samples_ms.iter().sum::<f64>() / samples_ms.len() as f64;

    println!(
        "{{\"benchmark\":\"pr23_machine_stat_plus_exec\",\"requests\":100,\"p50_ms\":{p50:.3},\"p95_ms\":{p95:.3},\"p99_ms\":{p99:.3},\"max_ms\":{max:.3},\"mean_ms\":{mean:.3},\"cap_p95_ms\":100.0}}"
    );
    assert!(
        p95 <= 100.0,
        "warm local daemon stat+exec p95 {p95:.3} ms exceeded 100.0 ms cap"
    );

    fx.daemon.shutdown().await;
}
