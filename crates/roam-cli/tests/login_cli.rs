//! Integration tests for PR-20 CLI `ultron-roam login --link` and pure-Rust QR decode equivalence.

use roam_cli::args::{Command, parse_roam_args};
use roam_cli::login::{decode_terminal_qr, render_terminal_qr};
use roam_cli::paths::{HostPlatform, InstanceSelector, PathEnv, resolve_instance_paths};
use roam_cli::run_cli;
use roam_server::boot::{BootedServer, ListenSpec, ServerBootConfig, ServerPaths};
use roam_server::lease::PeerAuthPolicy;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn short_tmp_base() -> PathBuf {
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

#[test]
fn parse_login_args_supports_link_selector_and_json() {
    let args: Vec<String> = ["login", "--link", "--pi", "work", "--json"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let parsed = parse_roam_args(&args).expect("parse login");
    assert_eq!(
        parsed,
        Command::Login {
            selector: InstanceSelector::Named("work".parse().expect("pi name")),
            link: true,
            radius: false,
            radius_url: None,
            public_host: None,
            json: true,
        }
    );
}

#[test]
fn terminal_qr_roundtrip_decodes_exact_payload_across_versions() {
    let urls = [
        "http://127.0.0.1:4123/_ultron-roam/redeem#token=abc123",
        "https://my-machine.example.com/_ultron-roam/redeem#token=abcdefghijklmnopqrstuvwxyz0123456789_-ABCDEF",
        "https://long-subdomain.example.org:8443/_ultron-roam/redeem#token=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    ];
    for url in urls {
        let lines = render_terminal_qr(url, 120)
            .expect("render qr")
            .expect("fits in 120 cols");
        let decoded = decode_terminal_qr(&lines).expect("decode qr");
        assert_eq!(decoded, url, "decoded QR payload must match minted URL exactly");
    }
    assert!(render_terminal_qr(urls[0], 10).expect("narrow").is_none());
}

#[tokio::test]
async fn login_link_cli_mints_qr_matching_url_and_redeems_against_live_server() {
    let td = TempDir::new_in(short_tmp_base()).expect("tempdir");
    fs::set_permissions(td.path(), fs::Permissions::from_mode(0o700)).expect("chmod td");
    let portable_dir = td.path().join("inst");
    let rt = td.path().join("rt");
    for dir in [&portable_dir, &rt] {
        fs::create_dir_all(dir).expect("mkdir");
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    }

    let mut vars = BTreeMap::new();
    vars.insert("XDG_RUNTIME_DIR".to_owned(), rt.to_string_lossy().into_owned());
    let env = PathEnv {
        platform: HostPlatform::Linux,
        home: td.path().to_path_buf(),
        cwd: td.path().to_path_buf(),
        uid: 1000,
        gid: 1000,
        private_group: Some(1000),
        vars,
    };
    let resolved = resolve_instance_paths(&InstanceSelector::PortableDir(portable_dir.clone()), &env).expect("resolve");
    for dir in [&resolved.data_dir, &resolved.state_dir] {
        fs::create_dir_all(dir).expect("mkdir");
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    }

    let cfg = ServerBootConfig {
        paths: ServerPaths {
            data_dir: resolved.data_dir,
            state_dir: resolved.state_dir,
            runtime_dir: resolved.runtime_dir,
            max_sun_path_bytes: 108,
        },
        listen: ListenSpec {
            host: "127.0.0.1".to_owned(),
            port: 0,
            public_hosts: Vec::new(),
        },
        version: "1.0.2-test".to_owned(),
        build: Some("login-cli".to_owned()),
        epoch: Some(1),
        supervisor_pid: None,
        no_open: true,
        auth: PeerAuthPolicy::current_user(),
        config: None,
    };
    let server = BootedServer::boot(cfg).await.expect("boot");
    let port = server.port();
    let dir_arg = portable_dir.to_string_lossy().into_owned();
    let cli_out = tokio::task::spawn_blocking(move || {
        let args = vec![
            "login".to_owned(),
            "--link".to_owned(),
            "--dir".to_owned(),
            dir_arg,
            "--json".to_owned(),
        ];
        run_cli(&args, &env)
    })
    .await
    .expect("join cli");
    assert_eq!(cli_out.exit_code, 0, "stderr: {}", cli_out.stderr);

    let report: Value = serde_json::from_str(&cli_out.stdout).expect("login json");
    let url = report["url"].as_str().expect("url");
    let qr_lines: Vec<String> = report["qr"]
        .as_array()
        .expect("qr array")
        .iter()
        .map(|v| v.as_str().expect("qr line").to_owned())
        .collect();
    let decoded_url = decode_terminal_qr(&qr_lines).expect("decode terminal qr");
    assert_eq!(decoded_url, url, "QR code decoded payload must equal minted URL");

    let token = url.split("#token=").nth(1).expect("token fragment");
    let origin = format!("http://127.0.0.1:{port}");
    let body = json!({ "token": token }).to_string();
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    let req = format!(
        "POST /_ultron-roam/redeem HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: {origin}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).await.expect("write");
    let mut resp = Vec::new();
    stream.read_to_end(&mut resp).await.expect("read");
    let resp_str = String::from_utf8_lossy(&resp);
    assert!(resp_str.starts_with("HTTP/1.1 200 OK"), "resp: {resp_str}");
    assert!(!resp_str.to_ascii_lowercase().contains("set-cookie:"));

    server.shutdown().await;
}

#[test]
fn parse_login_args_supports_radius_local_and_logout() {
    let radius_args: Vec<String> = [
        "login",
        "--radius",
        "--radius-url",
        "http://127.0.0.1:9443",
        "--pi",
        "dev",
        "--json",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(
        parse_roam_args(&radius_args).expect("parse login --radius"),
        Command::Login {
            selector: InstanceSelector::Named("dev".parse().expect("pi name")),
            link: false,
            radius: true,
            radius_url: Some("http://127.0.0.1:9443".to_owned()),
            public_host: None,
            json: true,
        }
    );

    let local_args: Vec<String> = ["login", "--local", "--json"].into_iter().map(str::to_owned).collect();
    assert_eq!(
        parse_roam_args(&local_args).expect("parse login --local"),
        Command::Login {
            selector: InstanceSelector::Default,
            link: true,
            radius: false,
            radius_url: None,
            public_host: None,
            json: true,
        }
    );

    let conflict: Vec<String> = ["login", "--radius", "--local"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert!(
        parse_roam_args(&conflict).is_err(),
        "--radius and --local must conflict"
    );

    let logout_args: Vec<String> = ["logout", "--pi", "dev", "--json"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        parse_roam_args(&logout_args).expect("parse logout"),
        Command::Logout {
            selector: InstanceSelector::Named("dev".parse().expect("pi name")),
            json: true,
        }
    );
}

#[tokio::test]
async fn login_radius_and_logout_cli_preserve_local_owner_session() {
    let td = TempDir::new_in(short_tmp_base()).expect("tempdir");
    fs::set_permissions(td.path(), fs::Permissions::from_mode(0o700)).expect("chmod td");
    let portable_dir = td.path().join("inst-rad");
    let rt = td.path().join("rt-rad");
    for dir in [&portable_dir, &rt] {
        fs::create_dir_all(dir).expect("mkdir");
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    }

    let mut vars = BTreeMap::new();
    vars.insert("XDG_RUNTIME_DIR".to_owned(), rt.to_string_lossy().into_owned());
    let env = PathEnv {
        platform: HostPlatform::Linux,
        home: td.path().to_path_buf(),
        cwd: td.path().to_path_buf(),
        uid: 1000,
        gid: 1000,
        private_group: Some(1000),
        vars,
    };
    let resolved = resolve_instance_paths(&InstanceSelector::PortableDir(portable_dir.clone()), &env).expect("resolve");
    for dir in [&resolved.data_dir, &resolved.state_dir] {
        fs::create_dir_all(dir).expect("mkdir");
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    }

    let cfg = ServerBootConfig {
        paths: ServerPaths {
            data_dir: resolved.data_dir,
            state_dir: resolved.state_dir,
            runtime_dir: resolved.runtime_dir,
            max_sun_path_bytes: 108,
        },
        listen: ListenSpec {
            host: "127.0.0.1".to_owned(),
            port: 0,
            public_hosts: Vec::new(),
        },
        version: "1.0.2-test".to_owned(),
        build: Some("radius-cli".to_owned()),
        epoch: Some(1),
        supervisor_pid: None,
        no_open: true,
        auth: PeerAuthPolicy::current_user(),
        config: None,
    };
    let server = BootedServer::boot(cfg).await.expect("boot");

    let now_ms = roam_server::identity::wall_now_ms();
    let owner = server.identity().ensure_owner("Local Owner", now_ms).expect("owner");
    let local_session = server
        .identity()
        .issue_sign_in(&owner.person_id, "local", "local-browser", None, now_ms)
        .expect("issue local session");

    let dir_arg = portable_dir.to_string_lossy().into_owned();
    let env_login = env.clone();
    let dir_login = dir_arg.clone();
    let login_out = tokio::task::spawn_blocking(move || {
        let args = vec![
            "login".to_owned(),
            "--radius".to_owned(),
            "--radius-url".to_owned(),
            "http://127.0.0.1:19443".to_owned(),
            "--dir".to_owned(),
            dir_login,
            "--json".to_owned(),
        ];
        run_cli(&args, &env_login)
    })
    .await
    .expect("join login");
    assert_eq!(login_out.exit_code, 0, "stderr: {}", login_out.stderr);
    let login_json: Value = serde_json::from_str(&login_out.stdout).expect("radius login json");
    assert_eq!(login_json["mode"], "radius");
    let auth_url = login_json["authorizeUrl"].as_str().expect("authorizeUrl");
    assert!(auth_url.starts_with("http://127.0.0.1:19443/oauth/authorize?"));

    let logout_out = tokio::task::spawn_blocking(move || {
        let args = vec!["logout".to_owned(), "--dir".to_owned(), dir_arg, "--json".to_owned()];
        run_cli(&args, &env)
    })
    .await
    .expect("join logout");
    assert_eq!(logout_out.exit_code, 0, "stderr: {}", logout_out.stderr);
    let logout_json: Value = serde_json::from_str(&logout_out.stdout).expect("logout json");
    assert_eq!(logout_json["ok"], true);
    assert_eq!(logout_json["relayDisabled"], true);
    assert_eq!(logout_json["localSessionsRevoked"], false);

    assert!(
        server
            .identity()
            .is_sign_in_active(&local_session.session.sign_in_id, now_ms + 1_000)
            .expect("check local session"),
        "Radius logout must NEVER revoke local owner sessions"
    );

    server.shutdown().await;
}
