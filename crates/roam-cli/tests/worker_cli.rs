use roam_cli::paths::{InstanceSelector, PathEnv, resolve_instance_paths};
use roam_cli::run_cli;
use roam_server::boot::{BootedServer, ListenSpec, ServerBootConfig, ServerPaths};
use roam_server::lease::PeerAuthPolicy;
use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use tempfile::TempDir;

fn cli_tmp_base() -> PathBuf {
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

fn portable_env(root: &std::path::Path) -> PathEnv {
    PathEnv::from_env_lookup(root.to_path_buf(), root.to_path_buf(), &|_| None)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_worker_status_retry_and_stop_against_live_server() {
    let td = TempDir::new_in(cli_tmp_base()).expect("tempdir");
    fs::set_permissions(td.path(), fs::Permissions::from_mode(0o700)).expect("chmod td");
    let portable = td.path().join("p");
    fs::create_dir(&portable).expect("mkdir portable");
    fs::set_permissions(&portable, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    let env = portable_env(td.path());
    let resolved =
        resolve_instance_paths(&InstanceSelector::PortableDir(portable.clone()), &env).expect("resolve paths");
    for dir in [&resolved.data_dir, &resolved.state_dir] {
        fs::create_dir_all(dir).expect("mkdir");
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    }
    let cfg = ServerBootConfig {
        paths: ServerPaths {
            data_dir: resolved.data_dir.clone(),
            state_dir: resolved.state_dir.clone(),
            runtime_dir: resolved.runtime_dir.clone(),
            max_sun_path_bytes: 108,
        },
        listen: ListenSpec {
            host: "127.0.0.1".to_owned(),
            port: 0,
            public_hosts: Vec::new(),
        },
        version: env!("CARGO_PKG_VERSION").to_owned(),
        build: Some("cli-worker-test".to_owned()),
        epoch: Some(1),
        supervisor_pid: None,
        no_open: true,
        auth: PeerAuthPolicy::current_user(),
        config: None,
    };
    let server = BootedServer::boot(cfg).await.expect("boot server");
    let sid: roam_core::SessionId = "cli-sess-1".parse().expect("valid session id");
    let lease = server.workers().ensure_worker(&sid, 1).await.expect("ensure worker");

    let dir_arg = portable.display().to_string();

    // `status --dir <p> --json` includes the live worker.
    let status_out = run_cli(
        &[
            "status".to_owned(),
            "--dir".to_owned(),
            dir_arg.clone(),
            "--json".to_owned(),
        ],
        &env,
    );
    assert_eq!(status_out.exit_code, 0, "stderr: {}", status_out.stderr);
    let status_json: Value = serde_json::from_str(&status_out.stdout).expect("status json");
    let workers = status_json["workers"].as_array().expect("workers in status");
    assert_eq!(workers.len(), 1);
    assert_eq!(workers[0]["session_id"], "cli-sess-1");
    assert_eq!(workers[0]["pid"], lease.pid);
    assert_eq!(workers[0]["epoch"], 1);
    assert_eq!(workers[0]["state"], "ready");

    // `worker status --dir <p>` shows session, pid, epoch, state.
    let w_status = run_cli(
        &[
            "worker".to_owned(),
            "status".to_owned(),
            "--dir".to_owned(),
            dir_arg.clone(),
        ],
        &env,
    );
    assert_eq!(w_status.exit_code, 0, "stderr: {}", w_status.stderr);
    assert!(w_status.stdout.contains("cli-sess-1"));
    assert!(w_status.stdout.contains("state=ready"));
    assert!(w_status.stdout.contains(&format!("pid={}", lease.pid)));

    // `worker retry cli-sess-1 --dir <p> --json` succeeds.
    let w_retry = run_cli(
        &[
            "worker".to_owned(),
            "retry".to_owned(),
            "cli-sess-1".to_owned(),
            "--dir".to_owned(),
            dir_arg.clone(),
            "--json".to_owned(),
        ],
        &env,
    );
    assert_eq!(w_retry.exit_code, 0, "stderr: {}", w_retry.stderr);

    // `worker stop cli-sess-1 --dir <p> --wait 2 --json` stops the worker cleanly.
    let w_stop = run_cli(
        &[
            "worker".to_owned(),
            "stop".to_owned(),
            "cli-sess-1".to_owned(),
            "--dir".to_owned(),
            dir_arg,
            "--wait".to_owned(),
            "2".to_owned(),
            "--json".to_owned(),
        ],
        &env,
    );
    assert_eq!(w_stop.exit_code, 0, "stderr: {}", w_stop.stderr);
    assert!(!roam_server::workers::is_pid_alive(lease.pid));

    server.shutdown().await;
}
