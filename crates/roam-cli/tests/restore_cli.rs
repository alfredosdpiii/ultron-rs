use roam_cli::args::{Command, parse_roam_args};
use roam_cli::paths::{InstanceSelector, PathEnv};
use roam_cli::restore::run_restore_with_io;
use roam_server::backup::routes::serialize_archive_bundle_json;
use roam_server::backup::{
    BACKUP_DEVICES_DOWNLOAD_PATH, BACKUP_DEVICES_PATH, BackupRunOptions, BackupService, HOOK_DEVICE_IDENTITY,
    HOOK_RADIUS_LINK, RESTORED_SIGN_IN_MARKER, list_device_backups_in_dir,
};
use std::fs;
use std::io::{Cursor, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcCommand, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tempfile::TempDir;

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

fn sv(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn seed_device_backup(root: &Path, backups_root: &Path, device_id: &str, theme: &str) {
    let src = root.join(format!("src-{device_id}"));
    fs::create_dir_all(&src).expect("mkdir src");
    fs::write(
        src.join("config.json"),
        format!(r#"{{"deviceTag":"{device_id}","theme":"{theme}"}}"#),
    )
    .expect("write cfg");
    fs::write(src.join("vault.enc"), format!("vault-secret-{device_id}")).expect("write vault");
    let svc = BackupService::new(src, backups_root.to_path_buf(), device_id);
    svc.run_backup(&BackupRunOptions {
        device_id: device_id.to_owned(),
        created_at_ms: 1_700_000_000_000,
        ..BackupRunOptions::default()
    })
    .expect("run device backup");
}

fn spawn_radius_twin_server(backups_root: PathBuf) -> (String, Arc<AtomicBool>, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind twin");
    let addr = listener.local_addr().expect("local addr");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);

    let handle = std::thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            if stop_bg.load(Ordering::Relaxed) {
                break;
            }
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let target = req
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");
            let (status, body) = handle_twin_request(&backups_root, target);
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    (format!("http://{addr}"), stop, handle)
}

fn handle_twin_request(backups_root: &Path, target: &str) -> (&'static str, String) {
    if target == BACKUP_DEVICES_PATH {
        let devices = list_device_backups_in_dir(backups_root).unwrap_or_default();
        return (
            "200 OK",
            serde_json::json!({ "ok": true, "devices": devices }).to_string(),
        );
    }
    if let Some(q) = target.strip_prefix(&format!("{BACKUP_DEVICES_DOWNLOAD_PATH}?device=")) {
        let archive = backups_root.join(q);
        if let Ok(val) = serialize_archive_bundle_json(&archive, q) {
            return ("200 OK", val.to_string());
        }
    }
    ("404 Not Found", r#"{"ok":false,"error":"not found"}"#.to_owned())
}

#[test]
fn parse_restore_flags_supports_local_and_radius_modes() {
    let cmd = parse_roam_args(&sv(&[
        "restore",
        "--dir",
        "/var/tmp/roam-new",
        "--from",
        "/var/tmp/backups",
        "--device",
        "dev-alpha",
        "--carry-over",
        "device-identity,radius-link",
        "--preview",
        "--yes",
        "--json",
    ]))
    .expect("parse restore");

    let Command::Restore(r) = cmd else {
        panic!("expected Command::Restore");
    };
    assert_eq!(
        r.selector,
        InstanceSelector::PortableDir(PathBuf::from("/var/tmp/roam-new"))
    );
    assert_eq!(r.from, Some(PathBuf::from("/var/tmp/backups")));
    assert_eq!(r.device.as_deref(), Some("dev-alpha"));
    assert_eq!(r.carry_over, vec![HOOK_DEVICE_IDENTITY, HOOK_RADIUS_LINK]);
    assert!(r.preview && r.yes && r.json);
}

#[test]
fn cli_binary_restores_local_fixture_and_radius_twin_interactively_and_boots_disposable_instance() {
    let root = TempDir::new_in(short_socket_tmp_base()).expect("tempdir");
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).expect("chmod root");
    let backups_root = root.path().join("backups");
    seed_device_backup(root.path(), &backups_root, "dev-laptop", "solarized");
    seed_device_backup(root.path(), &backups_root, "dev-studio", "midnight");

    let bin = env!("CARGO_BIN_EXE_ultron-roam");
    let local_dst = root.path().join("restored-local");
    let out = ProcCommand::new(bin)
        .args([
            "restore",
            "--dir",
            local_dst.to_str().expect("utf8"),
            "--from",
            backups_root.to_str().expect("utf8"),
            "--device",
            "dev-laptop",
            "--json",
        ])
        .output()
        .expect("run ultron-roam restore --from");
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json report");
    assert_eq!(report["deviceId"], "dev-laptop");
    assert!(
        fs::read_to_string(local_dst.join("config.json"))
            .expect("cfg")
            .contains("solarized")
    );
    assert!(local_dst.join(RESTORED_SIGN_IN_MARKER).is_file());

    let (twin_url, stop, handle) = spawn_radius_twin_server(backups_root);
    let radius_dst = root.path().join("restored-radius");
    fs::create_dir_all(&radius_dst).expect("mkdir radius_dst");
    fs::write(radius_dst.join("device.json"), r#"{"deviceId":"kept-local-id"}"#).expect("device.json");
    fs::write(radius_dst.join("radius-link.json"), r#"{"link":"kept-link"}"#).expect("radius-link.json");
    fs::write(radius_dst.join("unrequested-old.txt"), "must-not-survive").expect("unreq");

    let mut child = ProcCommand::new(bin)
        .args([
            "restore",
            "--dir",
            radius_dst.to_str().expect("utf8"),
            "--radius-url",
            &twin_url,
            "--carry-over",
            "device-identity,radius-link",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn interactive restore");

    {
        let stdin = child.stdin.as_mut().expect("stdin");
        stdin
            .write_all(b"2\ny\n")
            .expect("send interactive choice 2 + confirm y");
    }
    let output = child.wait_with_output().expect("wait interactive restore");
    assert!(
        output.status.success(),
        "interactive restore failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout_str = String::from_utf8_lossy(&output.stdout);
    assert!(stdout_str.contains("dev-laptop"));
    assert!(stdout_str.contains("dev-studio"));
    assert!(stdout_str.contains("Restored device dev-studio"));

    assert!(
        fs::read_to_string(radius_dst.join("config.json"))
            .expect("cfg")
            .contains("midnight")
    );
    assert_eq!(
        fs::read_to_string(radius_dst.join("device.json")).expect("device kept"),
        r#"{"deviceId":"kept-local-id"}"#
    );
    assert_eq!(
        fs::read_to_string(radius_dst.join("radius-link.json")).expect("radius-link kept"),
        r#"{"link":"kept-link"}"#
    );
    assert!(!radius_dst.join("unrequested-old.txt").exists());

    // Interrupt a second restore before activation ('n' at confirmation prompt): first restored copy stays usable.
    let Command::Restore(abort_cmd) = parse_roam_args(&sv(&[
        "restore",
        "--dir",
        radius_dst.to_str().expect("utf8"),
        "--radius-url",
        &twin_url,
        "--device",
        "dev-laptop",
    ]))
    .expect("parse abort cmd") else {
        panic!("expected restore");
    };
    let mut abort_in = Cursor::new(b"n\n".to_vec());
    let mut abort_out = Vec::new();
    let abort_res = run_restore_with_io(&abort_cmd, &PathEnv::from_process(), &mut abort_in, &mut abort_out);
    assert_eq!(abort_res.exit_code, 1);
    assert!(abort_res.stderr.contains("aborted by operator"));
    assert!(
        fs::read_to_string(radius_dst.join("config.json"))
            .expect("still midnight")
            .contains("midnight")
    );

    stop.store(true, Ordering::Relaxed);
    let _ = std::net::TcpStream::connect(twin_url.trim_start_matches("http://"));
    let _ = handle.join();

    // Boot a disposable BootedServer on the restored directory to confirm live usability.
    let rt = tokio::runtime::Runtime::new().expect("tokio rt");
    rt.block_on(async {
        use roam_server::boot::{BootedServer, ListenSpec, ServerBootConfig, ServerPaths};
        use roam_server::lease::PeerAuthPolicy;

        let state_dir = root.path().join("disposable-state");
        let runtime_dir = root.path().join("disposable-rt");
        for d in [&radius_dst, &state_dir, &runtime_dir] {
            fs::create_dir_all(d).expect("mkdir");
            fs::set_permissions(d, fs::Permissions::from_mode(0o700)).expect("chmod");
        }
        let server = BootedServer::boot(ServerBootConfig {
            paths: ServerPaths {
                data_dir: radius_dst.clone(),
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
            build: Some("restore-disposable".to_owned()),
            epoch: Some(1),
            supervisor_pid: None,
            no_open: true,
            auth: PeerAuthPolicy::current_user(),
            config: None,
        })
        .await
        .expect("boot disposable instance on restored directory");
        assert!(server.port() > 0);
        server.shutdown().await;
    });
}
