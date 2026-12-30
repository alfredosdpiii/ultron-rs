use roam_cli::paths::{InstanceSelector, PathEnv, resolve_instance_paths};
use roam_cli::run_cli;
use roam_server::{BootedServer, ListenSpec, PeerAuthPolicy, ServerBootConfig, ServerPaths};
use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use tempfile::TempDir;

#[test]
fn cli_apply_json_reports_noop_and_preserves_server_pid() {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let inst_dir = tmp.path().join("inst");
    std::fs::create_dir_all(&inst_dir).expect("mkdir inst");
    std::fs::set_permissions(&inst_dir, std::fs::Permissions::from_mode(0o700)).expect("chmod inst");

    let env = PathEnv::from_process();
    let resolved =
        resolve_instance_paths(&InstanceSelector::PortableDir(inst_dir.clone()), &env).expect("resolve paths");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio rt");

    let server = rt
        .block_on(BootedServer::boot(ServerBootConfig {
            paths: ServerPaths {
                data_dir: resolved.data_dir,
                state_dir: resolved.state_dir,
                runtime_dir: resolved.runtime_dir,
                max_sun_path_bytes: env.platform.max_sun_path_bytes(),
            },
            listen: ListenSpec::default(),
            no_open: true,
            epoch: None,
            version: "1.0.2".to_owned(),
            build: Some("test-build".to_owned()),
            auth: PeerAuthPolicy::current_user(),
            supervisor_pid: None,
            config: None,
        }))
        .expect("boot server");

    let expected_pid = server.pid();
    let dir_str = inst_dir.to_string_lossy().into_owned();
    let out = run_cli(
        &["apply".to_owned(), "--dir".to_owned(), dir_str, "--json".to_owned()],
        &env,
    );
    assert_eq!(out.exit_code, 0, "stderr: {}", out.stderr);
    let parsed: Value = serde_json::from_str(&out.stdout).expect("valid apply json");
    assert_eq!(parsed["status"], "no_op");
    assert_eq!(parsed["generationId"], "gen_1");
    assert_eq!(parsed["serverPid"], expected_pid);

    rt.block_on(server.shutdown());
}
