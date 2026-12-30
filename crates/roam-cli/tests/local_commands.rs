//! End-to-end integration tests for `ultron-roam` local server commands (`start`, `server`, `status`,
//! `stop`, `restart`, `list`): concurrent startup races, `--replacing`, retained listen flags, `--wait`,
//! PID-reuse safety, silent/version-mismatch status, and foreground signal shutdown.

use roam_cli::args::{ArgsError, Command, ListenFlags, parse_roam_args};
use roam_cli::control::{capture_proc_starttime, is_same_process_alive};
use roam_cli::list::ListInventory;
use roam_cli::start::StartReport;
use roam_cli::status::{InstanceRunState, StatusReport};
use rustix::process::{Pid, Signal, kill_process};
use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener as StdUnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Output, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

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

fn make_sandbox() -> (TempDir, PathBuf, PathBuf) {
    let td = TempDir::new_in(short_test_tmp_base()).expect("tempdir");
    fs::set_permissions(td.path(), fs::Permissions::from_mode(0o700)).expect("chmod td");
    let home = td.path().join("h");
    let rt = td.path().join("r");
    for d in [&home, &rt] {
        fs::create_dir(d).expect("mkdir");
        fs::set_permissions(d, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    }
    (td, home, rt)
}

fn roam_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ultron-roam"))
}

fn run_roam(home: &Path, rt: &Path, extra_env: &[(&str, &str)], args: &[&str]) -> Output {
    let mut cmd = ProcessCommand::new(roam_bin());
    cmd.args(args)
        .current_dir(home)
        .env_clear()
        .env("HOME", home)
        .env("XDG_RUNTIME_DIR", rt)
        .env("ULTRON_HINDSIGHT_URL", "off")
        .env("ULTRON_LSP", "off")
        .env("ULTRON_MEMORANTADO_URL", "off")
        .env("PATH", "/usr/bin:/bin");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().expect("run ultron-roam")
}

fn sv(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn args_validation_wait_replacing_listen_flags() {
    // `--wait` must be >= 1s and is rejected on non-stop/restart commands.
    assert!(matches!(
        parse_roam_args(&sv(&["stop", "--wait", "0"])),
        Err(ArgsError::InvalidWait(_))
    ));
    assert!(matches!(
        parse_roam_args(&sv(&["stop", "--wait", "0.5"])),
        Err(ArgsError::InvalidWait(_))
    ));
    assert!(matches!(
        parse_roam_args(&sv(&["stop", "--wait", "-2"])),
        Err(ArgsError::InvalidWait(_))
    ));
    assert!(matches!(
        parse_roam_args(&sv(&["start", "--wait", "2"])),
        Err(ArgsError::FlagNotAllowed { flag: "--wait", .. })
    ));
    assert!(matches!(
        parse_roam_args(&sv(&["status", "--wait", "2"])),
        Err(ArgsError::FlagNotAllowed { flag: "--wait", .. })
    ));

    // `--replacing` is only valid on `restart` and requires PID > 0.
    assert!(matches!(
        parse_roam_args(&sv(&["restart", "--replacing", "0"])),
        Err(ArgsError::InvalidReplacing(_))
    ));
    assert!(matches!(
        parse_roam_args(&sv(&["stop", "--replacing", "42"])),
        Err(ArgsError::FlagNotAllowed {
            flag: "--replacing",
            ..
        })
    ));
    assert!(matches!(
        parse_roam_args(&sv(&["start", "--replacing", "42"])),
        Err(ArgsError::FlagNotAllowed {
            flag: "--replacing",
            ..
        })
    ));

    // Valid restart with repeatable `--public-host`, `--host`, `--port`, `--wait`, `--replacing`, `--no-open`, `--json`.
    let parsed = parse_roam_args(&sv(&[
        "restart",
        "--pi",
        "alpha",
        "--replacing",
        "1234",
        "--wait",
        "2.5",
        "--port",
        "8080",
        "--host",
        "0.0.0.0",
        "--public-host",
        "a.example.test",
        "--public-host=b.example.test",
        "--no-open",
        "--json",
    ]))
    .expect("valid restart");
    assert_eq!(
        parsed,
        Command::Restart {
            selector: roam_cli::paths::InstanceSelector::Named("alpha".parse().expect("pi name")),
            listen: ListenFlags {
                port: Some(8080),
                host: Some("0.0.0.0".to_owned()),
                public_hosts: vec!["a.example.test".to_owned(), "b.example.test".to_owned()],
            },
            wait_secs: 2.5,
            replacing: Some(1234),
            no_open: true,
            json: true,
        }
    );
}

#[test]
fn race_three_simultaneous_starts_restart_replacing_retained_flags_and_stop() {
    let (_td, home, rt) = make_sandbox();
    let dir = home.join("inst");
    let dir_str = dir.display().to_string();

    // Stopped status initially (exit code 1, valid JSON).
    let stopped = run_roam(&home, &rt, &[], &["status", "--dir", &dir_str, "--json"]);
    assert_eq!(stopped.status.code(), Some(1));
    let st_stopped: StatusReport = serde_json::from_slice(&stopped.stdout).expect("parse stopped status");
    assert_eq!(st_stopped.state, InstanceRunState::Stopped);

    // `--replacing` MUST refuse when instance is stopped.
    let bad_replace_stopped = run_roam(
        &home,
        &rt,
        &[],
        &[
            "restart",
            "--dir",
            &dir_str,
            "--replacing",
            "99999",
            "--no-open",
            "--json",
        ],
    );
    assert!(
        !bad_replace_stopped.status.success(),
        "--replacing on stopped must fail"
    );

    // Race 3 simultaneous background `start` commands with listen flags.
    let mut threads = Vec::new();
    for _ in 0..3 {
        let h = home.clone();
        let r = rt.clone();
        let d = dir_str.clone();
        threads.push(std::thread::spawn(move || {
            run_roam(
                &h,
                &r,
                &[],
                &[
                    "start",
                    "--dir",
                    &d,
                    "--host",
                    "127.0.0.1",
                    "--public-host",
                    "roam.example.test",
                    "--no-open",
                    "--json",
                ],
            )
        }));
    }

    let mut reports: Vec<StartReport> = Vec::new();
    for t in threads {
        let out = t.join().expect("join start thread");
        assert!(
            out.status.success(),
            "start failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rep: StartReport = serde_json::from_slice(&out.stdout).expect("parse start json");
        reports.push(rep);
    }

    // All 3 concurrent callers must converge on the EXACT same single PID, port, and epoch.
    let first_pid = reports[0].pid;
    let first_port = reports[0].port;
    let first_epoch = reports[0].epoch;
    assert!(first_port > 0);
    assert_eq!(first_epoch, 1);
    for rep in &reports {
        assert_eq!(rep.pid, first_pid, "all racers must observe one winning PID");
        assert_eq!(rep.port, first_port, "all racers must observe one winning port");
        assert_eq!(rep.epoch, first_epoch);
        assert_eq!(rep.public_hosts, vec!["roam.example.test".to_owned()]);
        assert!(rep.no_open);
    }

    // `status --json` reports Running + detects version mismatch when CLI version differs.
    let mismatch = run_roam(
        &home,
        &rt,
        &[("ULTRON_ROAM_VERSION", "9.9.9")],
        &["status", "--dir", &dir_str, "--json"],
    );
    assert!(mismatch.status.success());
    let st_mismatch: StatusReport = serde_json::from_slice(&mismatch.stdout).expect("parse mismatch status");
    assert_eq!(st_mismatch.state, InstanceRunState::Running);
    assert_eq!(st_mismatch.pid, Some(first_pid));
    assert_eq!(st_mismatch.port, Some(first_port));
    assert!(st_mismatch.version_mismatch, "expected version mismatch flag");
    assert_eq!(st_mismatch.cli_version, "9.9.9");

    // `--replacing` with wrong PID MUST refuse without stopping the running server.
    let wrong_pid = (first_pid + 1).to_string();
    let bad_replace = run_roam(
        &home,
        &rt,
        &[],
        &["restart", "--dir", &dir_str, "--replacing", &wrong_pid, "--no-open"],
    );
    assert!(!bad_replace.status.success(), "--replacing wrong PID must fail");

    // `--replacing` with exact PID succeeds, increments epoch, gets a new PID, and retains port & public_hosts!
    let match_pid = first_pid.to_string();
    let restarted = run_roam(
        &home,
        &rt,
        &[],
        &[
            "restart",
            "--dir",
            &dir_str,
            "--replacing",
            &match_pid,
            "--wait",
            "2",
            "--no-open",
            "--json",
        ],
    );
    assert!(
        restarted.status.success(),
        "restart failed: {}",
        String::from_utf8_lossy(&restarted.stderr)
    );
    let rep2: StartReport = serde_json::from_slice(&restarted.stdout).expect("parse restart json");
    assert_ne!(rep2.pid, first_pid, "restart must spawn a new server PID");
    assert_eq!(
        rep2.port, first_port,
        "restart without flags must retain prior bound port"
    );
    assert_eq!(
        rep2.public_hosts,
        vec!["roam.example.test".to_owned()],
        "restart without flags must retain prior --public-host"
    );
    assert!(rep2.epoch > first_epoch, "restart must increment epoch");

    // `stop --wait 2` cleanly shuts down the server, releases port, leaves zero live process.
    let stopped_out = run_roam(&home, &rt, &[], &["stop", "--dir", &dir_str, "--wait", "2", "--json"]);
    assert!(
        stopped_out.status.success(),
        "stop failed: {}",
        String::from_utf8_lossy(&stopped_out.stderr)
    );
    assert!(
        !is_same_process_alive(rep2.pid, None),
        "stopped server PID must no longer be alive"
    );
    let post_status = run_roam(&home, &rt, &[], &["status", "--dir", &dir_str, "--json"]);
    assert_eq!(post_status.status.code(), Some(1));
    let post_st: StatusReport = serde_json::from_slice(&post_status.stdout).expect("parse post-stop");
    assert_eq!(post_st.state, InstanceRunState::Stopped);
    assert!(
        TcpListener::bind(("127.0.0.1", first_port)).is_ok(),
        "TCP port must be completely free after stop"
    );
}

#[test]
fn list_reports_running_named_instances_and_never_creates_absent_ones() {
    let (_td, home, rt) = make_sandbox();

    // Start named instance `alpha`.
    let started = run_roam(&home, &rt, &[], &["start", "--pi", "alpha", "--no-open", "--json"]);
    assert!(
        started.status.success(),
        "start alpha failed: {}",
        String::from_utf8_lossy(&started.stderr)
    );
    let rep: StartReport = serde_json::from_slice(&started.stdout).expect("parse start alpha");

    let list_out = run_roam(&home, &rt, &[], &["list", "--json"]);
    assert!(list_out.status.success());
    let inv: ListInventory = serde_json::from_slice(&list_out.stdout).expect("parse list");
    assert_eq!(inv.instances.len(), 1);
    assert_eq!(inv.instances[0].name, "alpha");
    assert_eq!(inv.instances[0].run_state, InstanceRunState::Running);
    assert_eq!(inv.instances[0].pid, Some(rep.pid));
    assert_eq!(inv.instances[0].port, Some(rep.port));
    assert_eq!(inv.instances[0].epoch, Some(rep.epoch));

    // Stop `alpha` and verify `list` now reports `stopped`.
    let stop_out = run_roam(&home, &rt, &[], &["stop", "--pi", "alpha", "--wait", "2"]);
    assert!(stop_out.status.success());

    let list_after = run_roam(&home, &rt, &[], &["list", "--json"]);
    assert!(list_after.status.success());
    let inv2: ListInventory = serde_json::from_slice(&list_after.stdout).expect("parse list after stop");
    assert_eq!(inv2.instances.len(), 1);
    assert_eq!(inv2.instances[0].run_state, InstanceRunState::Stopped);
}

#[test]
fn status_detects_silent_server_and_foreground_server_handles_sigterm() {
    let (_td, home, rt) = make_sandbox();

    // 1. Silent (hung) listener that accepts connections and never replies.
    let silent_dir = home.join("silent");
    fs::create_dir(&silent_dir).expect("mkdir silent");
    fs::set_permissions(&silent_dir, fs::Permissions::from_mode(0o700)).expect("chmod silent");
    let sock_path = silent_dir.join("server.sock");
    let listener = StdUnixListener::bind(&sock_path).expect("bind silent listener");
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let accept_thread = std::thread::spawn(move || {
        let mut held = Vec::new();
        if let Ok((stream, _)) = listener.accept() {
            held.push(stream);
            let _ = release_rx.recv();
        }
        drop(held);
    });

    let silent_out = run_roam(
        &home,
        &rt,
        &[],
        &["status", "--dir", &silent_dir.display().to_string(), "--json"],
    );
    let _ = release_tx.send(());
    let _ = accept_thread.join();
    assert_eq!(silent_out.status.code(), Some(1));
    let silent_st: StatusReport = serde_json::from_slice(&silent_out.stdout).expect("parse silent status");
    assert_eq!(silent_st.state, InstanceRunState::Silent);

    // 2. Foreground `server` exits cleanly on SIGTERM and releases socket.
    let fg_dir = home.join("fg");
    let fg_str = fg_dir.display().to_string();
    let mut child = ProcessCommand::new(roam_bin())
        .args(["server", "--dir", &fg_str, "--no-open"])
        .current_dir(&home)
        .env_clear()
        .env("HOME", &home)
        .env("XDG_RUNTIME_DIR", &rt)
        .env("ULTRON_HINDSIGHT_URL", "off")
        .env("ULTRON_LSP", "off")
        .env("ULTRON_MEMORANTADO_URL", "off")
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn foreground server");

    let ready_deadline = Instant::now() + Duration::from_secs(5);
    let mut ready = false;
    while Instant::now() < ready_deadline {
        let out = run_roam(&home, &rt, &[], &["status", "--dir", &fg_str, "--json"]);
        if out.status.success() {
            ready = true;
            break;
        }
        std::thread::yield_now();
    }
    assert!(ready, "foreground server did not become ready");

    let rpid = Pid::from_raw(i32::try_from(child.id()).expect("pid")).expect("valid pid");
    kill_process(rpid, Signal::TERM).expect("send SIGTERM");

    let exited = child.wait().ok();
    assert!(
        exited.is_some_and(|s| s.success()),
        "foreground server must exit cleanly on SIGTERM"
    );
    assert!(
        !fg_dir.join("server.sock").exists(),
        "server.sock must be unlinked on SIGTERM"
    );
}

#[test]
fn pid_reuse_detection_refuses_mismatched_starttime() {
    let my_pid = std::process::id();
    let real_start = capture_proc_starttime(my_pid);
    assert!(is_same_process_alive(my_pid, real_start));
    if let Some(st) = real_start {
        assert!(
            !is_same_process_alive(my_pid, Some(st.wrapping_add(999_999))),
            "different kernel starttime must be detected as PID reuse"
        );
    }
}
