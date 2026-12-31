//! Unit, integration, live HTTP+WS carrier E2E, booted-server auth, and 64 KiB
//! proxy overhead benchmark tests for PR-47 scoped port forwards.

use roam_core::id::MachineId;
use roam_core::machine::ProtectedPaths;
use roam_server::EpochFence;
use roam_server::boot::{BootedServer, ListenSpec, ServerBootConfig, ServerPaths};
use roam_server::forward::{
    FORWARD_GRANT_HEADER, ForwardError, ForwardOriginContext, ForwardState, ForwardVisibility, LOCAL_CARRIER_ID,
    LocalLoopbackCarrier, OpenForwardRequest, PORTS_CARRIERS_PATH, PORTS_LIST_PATH, PORTS_LIST_TOOL, PORTS_OPEN_PATH,
    PORTS_OPEN_TOOL, PORTS_WITHDRAW_PATH, PORTS_WITHDRAW_TOOL, PortCarrierRegistry, PortForwardManager, SSH_CARRIER_ID,
    SshTunnelCarrier, register_port_tools, sanitize_downstream_response_headers, sanitize_upstream_request_headers,
    sanitize_upstream_target,
};
use roam_server::http::parser::ParsedHttpRequest;
use roam_server::identity::{IdentityStore, wall_now_ms};
use roam_server::lease::PeerAuthPolicy;
use roam_server::machine::ssh::{DisposableSshTransport, SshHost, SshMachineManager};
use roam_server::things_admin::ShareRole;
use roam_server::turn::{
    DefaultToolAuthorizer, RoamSessionStorage, SessionAccessContext, ThingToolRegistry, ToolCallOutcome,
    ToolCallRequest, ToolDispatcher,
};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, watch};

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

fn test_manager() -> (Arc<PortForwardManager>, Arc<LocalLoopbackCarrier>) {
    let carriers = Arc::new(PortCarrierRegistry::new());
    let local = Arc::new(LocalLoopbackCarrier::new());
    carriers.register(Arc::clone(&local) as Arc<dyn roam_server::forward::PortCarrier>);
    let mgr = Arc::new(PortForwardManager::new(carriers, None));
    (mgr, local)
}

async fn send_raw_http(addr: &str, raw_request: &str) -> (u16, String, Vec<u8>) {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    stream.set_nodelay(true).expect("nodelay");
    stream.write_all(raw_request.as_bytes()).await.expect("write");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read");
    let head_end = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("http response header end");
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .expect("http status");
    let body = buf[head_end + 4..].to_vec();
    (status, head, body)
}

#[test]
fn target_validation_and_public_confirmation() {
    let (mgr, _) = test_manager();

    for (host, port) in [
        ("127.0.0.1", 0),
        ("", 8080),
        ("http://127.0.0.1", 8080),
        ("127.0.0.1/path", 8080),
        ("bad host", 8080),
        ("-bad.example.com", 8080),
        ("host:9000", 8080),
    ] {
        let err = mgr
            .open_forward(OpenForwardRequest {
                owner_id: "owner-1".to_owned(),
                machine_id: "local".to_owned(),
                target_host: host.to_owned(),
                target_port: port,
                preferred_public_addr: None,
                visibility: ForwardVisibility::Private,
                public_exposure_confirmed: false,
                name: None,
                carrier_id: None,
            })
            .unwrap_err();
        assert!(
            matches!(err, ForwardError::InvalidTarget { .. }),
            "expected InvalidTarget for {host}:{port}, got {err:?}"
        );
    }

    let err = mgr
        .open_forward(OpenForwardRequest {
            owner_id: "owner-1".to_owned(),
            machine_id: "local".to_owned(),
            target_host: "127.0.0.1".to_owned(),
            target_port: 8080,
            preferred_public_addr: None,
            visibility: ForwardVisibility::Private,
            public_exposure_confirmed: false,
            name: Some("x".repeat(41)),
            carrier_id: None,
        })
        .unwrap_err();
    assert!(matches!(err, ForwardError::InvalidTarget { .. }));

    let err = mgr
        .open_forward(OpenForwardRequest {
            owner_id: "owner-1".to_owned(),
            machine_id: "local".to_owned(),
            target_host: "127.0.0.1".to_owned(),
            target_port: 8080,
            preferred_public_addr: None,
            visibility: ForwardVisibility::Public,
            public_exposure_confirmed: false,
            name: None,
            carrier_id: None,
        })
        .unwrap_err();
    assert_eq!(err, ForwardError::PublicConfirmationRequired);
}

#[tokio::test]
async fn address_collision_and_reuse_after_withdraw() {
    let carriers = Arc::new(PortCarrierRegistry::new());
    carriers.register(Arc::new(LocalLoopbackCarrier::logical_only()));
    let mgr = Arc::new(PortForwardManager::new(carriers, None));

    let fwd1 = mgr
        .open_forward(OpenForwardRequest {
            owner_id: "owner-1".to_owned(),
            machine_id: "local".to_owned(),
            target_host: "127.0.0.1".to_owned(),
            target_port: 5173,
            preferred_public_addr: Some("127.0.0.1:45173".to_owned()),
            visibility: ForwardVisibility::Private,
            public_exposure_confirmed: false,
            name: Some("Preview".to_owned()),
            carrier_id: None,
        })
        .expect("open fwd1");
    assert_eq!(fwd1.public_url(), None);

    let collision = mgr
        .open_forward(OpenForwardRequest {
            owner_id: "owner-1".to_owned(),
            machine_id: "local".to_owned(),
            target_host: "127.0.0.1".to_owned(),
            target_port: 5174,
            preferred_public_addr: Some("127.0.0.1:45173".to_owned()),
            visibility: ForwardVisibility::Private,
            public_exposure_confirmed: false,
            name: None,
            carrier_id: None,
        })
        .unwrap_err();
    assert!(matches!(collision, ForwardError::AddressCollision { .. }));

    let withdrawn = mgr.withdraw_forward(&fwd1.id).expect("withdraw");
    assert_eq!(withdrawn.state, ForwardState::Withdrawn);

    let fwd2 = mgr
        .open_forward(OpenForwardRequest {
            owner_id: "owner-1".to_owned(),
            machine_id: "local".to_owned(),
            target_host: "127.0.0.1".to_owned(),
            target_port: 5174,
            preferred_public_addr: Some("127.0.0.1:45173".to_owned()),
            visibility: ForwardVisibility::Public,
            public_exposure_confirmed: true,
            name: Some("Public preview".to_owned()),
            carrier_id: None,
        })
        .expect("reuse addr after withdraw");
    assert_eq!(fwd2.public_url().as_deref(), Some("http://127.0.0.1:45173"));
}

#[tokio::test]
async fn unavailable_carrier_and_ssh_carrier_lifecycle() {
    let ssh_mgr = Arc::new(SshMachineManager::new());
    let carriers = Arc::new(PortCarrierRegistry::new());
    let local = Arc::new(LocalLoopbackCarrier::new());
    let ssh_carrier = Arc::new(SshTunnelCarrier::new(Arc::clone(&ssh_mgr)));
    carriers.register(Arc::clone(&local) as Arc<dyn roam_server::forward::PortCarrier>);
    carriers.register(Arc::clone(&ssh_carrier) as Arc<dyn roam_server::forward::PortCarrier>);
    let mgr = Arc::new(PortForwardManager::new(carriers, None));

    local.set_available(false);
    let err = mgr
        .open_forward(OpenForwardRequest {
            owner_id: "owner-1".to_owned(),
            machine_id: "local".to_owned(),
            target_host: "127.0.0.1".to_owned(),
            target_port: 3000,
            preferred_public_addr: None,
            visibility: ForwardVisibility::Private,
            public_exposure_confirmed: false,
            name: None,
            carrier_id: Some(LOCAL_CARRIER_ID.to_owned()),
        })
        .unwrap_err();
    assert!(matches!(err, ForwardError::CarrierUnavailable { .. }));

    let tmp = TempDir::new_in(short_tmp_base()).expect("ssh temp");
    let remote_root = tmp.path().join("root");
    let remote_home = tmp.path().join("home");
    let prot_data = tmp.path().join("pdata");
    let prot_state = tmp.path().join("pstate");
    for d in [&remote_root, &remote_home, &prot_data, &prot_state] {
        fs::create_dir_all(d).expect("mkdir");
    }
    let ssh_id = MachineId::try_from("ssh-devbox").expect("machine id");
    let host = SshHost::new(ssh_id.clone(), "dev", "10.0.0.5", 22);
    let transport = Arc::new(DisposableSshTransport::new(
        remote_root,
        remote_home,
        ProtectedPaths::new(prot_data, prot_state),
        "SHA256:test-key-1",
    ));
    ssh_mgr.register_host(host, transport).expect("register ssh host");

    let err = mgr
        .open_forward(OpenForwardRequest {
            owner_id: "owner-1".to_owned(),
            machine_id: ssh_id.as_str().to_owned(),
            target_host: "127.0.0.1".to_owned(),
            target_port: 8000,
            preferred_public_addr: None,
            visibility: ForwardVisibility::Private,
            public_exposure_confirmed: false,
            name: None,
            carrier_id: Some(SSH_CARRIER_ID.to_owned()),
        })
        .unwrap_err();
    assert!(matches!(err, ForwardError::CarrierUnavailable { .. }));

    ssh_mgr.probe_host(&ssh_id).expect("probe");
    ssh_mgr
        .approve_host_key(&ssh_id, "SHA256:test-key-1", "owner-1", wall_now_ms())
        .expect("approve");
    ssh_mgr.connect(&ssh_id).await.expect("connect");

    let ssh_fwd = mgr
        .open_forward(OpenForwardRequest {
            owner_id: "owner-1".to_owned(),
            machine_id: ssh_id.as_str().to_owned(),
            target_host: "127.0.0.1".to_owned(),
            target_port: 8000,
            preferred_public_addr: None,
            visibility: ForwardVisibility::Private,
            public_exposure_confirmed: false,
            name: Some("SSH app".to_owned()),
            carrier_id: None,
        })
        .expect("open ssh forward");
    assert_eq!(ssh_fwd.carrier_id, SSH_CARRIER_ID);
    mgr.shutdown();
}

#[test]
fn headers_strip_roam_credentials_hop_by_hop_and_rewrite_redirects() {
    let incoming = vec![
        ("Host".to_owned(), "roam.example.com".to_owned()),
        ("Authorization".to_owned(), "Bearer roam-secret-token".to_owned()),
        ("Proxy-Authorization".to_owned(), "Basic secret".to_owned()),
        ("X-Roam-Sign-In".to_owned(), "si-123".to_owned()),
        ("X-Roam-Forward-Grant".to_owned(), "grant-secret".to_owned()),
        ("X-Roam-Custom".to_owned(), "custom-secret".to_owned()),
        ("X-Ultron-Roam-Device".to_owned(), "device-token".to_owned()),
        (
            "Cookie".to_owned(),
            "roam_session=secret1; ultron_roam_sid=secret2; app_theme=dark".to_owned(),
        ),
        ("Connection".to_owned(), "keep-alive, x-custom-hop".to_owned()),
        ("Keep-Alive".to_owned(), "timeout=5".to_owned()),
        ("X-Custom-Hop".to_owned(), "drop-me".to_owned()),
        ("TE".to_owned(), "trailers".to_owned()),
        ("X-App-Header".to_owned(), "preserve-me".to_owned()),
        (
            "Sec-WebSocket-Protocol".to_owned(),
            "app.proto, PI.TOKEN.secret111, roam.token.secret999".to_owned(),
        ),
    ];

    let sanitized_http = sanitize_upstream_request_headers(&incoming, "127.0.0.1", 5173, false);
    assert!(sanitized_http.iter().any(|(k, v)| k == "Host" && v == "127.0.0.1:5173"));
    assert!(
        sanitized_http
            .iter()
            .any(|(k, v)| k == "Cookie" && v == "app_theme=dark")
    );
    assert!(
        sanitized_http
            .iter()
            .any(|(k, v)| k == "X-App-Header" && v == "preserve-me")
    );
    assert!(
        sanitized_http
            .iter()
            .any(|(k, v)| k == "Sec-WebSocket-Protocol" && v == "app.proto")
    );
    for forbidden in [
        "authorization",
        "proxy-authorization",
        "x-roam-sign-in",
        "x-roam-forward-grant",
        "x-roam-custom",
        "x-ultron-roam-device",
        "keep-alive",
        "x-custom-hop",
        "te",
    ] {
        assert!(
            !sanitized_http.iter().any(|(k, _)| k.eq_ignore_ascii_case(forbidden)),
            "header {forbidden} should have been stripped"
        );
    }

    let sanitized_ws = sanitize_upstream_request_headers(&incoming, "127.0.0.1", 5173, true);
    assert!(sanitized_ws.iter().any(|(k, v)| k == "Upgrade" && v == "websocket"));
    assert!(sanitized_ws.iter().any(|(k, v)| k == "Connection" && v == "Upgrade"));

    assert_eq!(
        sanitize_upstream_target("/app", Some("ultron-roam-token=secret&tab=2")),
        "/app?tab=2"
    );

    let upstream_resp = vec![
        (
            "Location".to_owned(),
            "http://127.0.0.1:5173/login?ultron-roam-token=leak&next=home".to_owned(),
        ),
        ("Keep-Alive".to_owned(), "timeout=5".to_owned()),
        ("Transfer-Encoding".to_owned(), "chunked".to_owned()),
        ("Content-Type".to_owned(), "text/html".to_owned()),
    ];
    let ctx = ForwardOriginContext {
        upstream_host: "127.0.0.1",
        upstream_port: 5173,
        forward_public_origin: "http://127.0.0.1:41234",
        proxy_prefix: None,
    };
    let downstream = sanitize_downstream_response_headers(&upstream_resp, ctx, false);
    assert!(
        downstream
            .iter()
            .any(|(k, v)| k == "Location" && v == "http://127.0.0.1:41234/login?next=home")
    );
    assert!(
        downstream
            .iter()
            .any(|(k, v)| k == "Cross-Origin-Opener-Policy" && v == "same-origin")
    );
    assert!(
        downstream
            .iter()
            .any(|(k, v)| k == "Cross-Origin-Resource-Policy" && v == "same-origin")
    );
    assert!(!downstream.iter().any(|(k, _)| k.eq_ignore_ascii_case("keep-alive")));
    assert!(
        !downstream
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("transfer-encoding"))
    );
}

#[tokio::test]
async fn owner_removal_stale_links_shutdown_and_agent_tools() {
    let (mgr, _) = test_manager();
    let registry = ThingToolRegistry::new(Arc::new(DefaultToolAuthorizer::new()));
    register_port_tools(&registry, Arc::clone(&mgr)).expect("register port tools");
    let storage = RoamSessionStorage::open_in_memory("s-1", ".", 1, Arc::new(EpochFence::new(1))).expect("storage");
    let (_tx, cancel) = watch::channel(false);

    let access = SessionAccessContext {
        person_id: "owner-tool".to_owned(),
        role: ShareRole::Editor,
        work_lease_id: "lease-1".to_owned(),
        epoch: 1,
        revoked_tools: HashSet::new(),
        work_revoked: false,
    };

    let ToolCallOutcome::Succeeded { output: open_out, .. } = registry
        .dispatch(
            &storage,
            ToolCallRequest {
                call_id: "c-open".to_owned(),
                turn_id: "t-1".to_owned(),
                session_id: "s-1".to_owned(),
                tool_name: PORTS_OPEN_TOOL.to_owned(),
                arguments: json!({ "targetPort": 9090, "name": "Dev UI" }),
                caller_access: access.clone(),
                deadline_ms: None,
            },
            cancel.clone(),
        )
        .await
    else {
        panic!("open tool should succeed");
    };
    let fid = open_out["id"].as_str().expect("forward id").to_owned();

    let ToolCallOutcome::Succeeded { output: list_out, .. } = registry
        .dispatch(
            &storage,
            ToolCallRequest {
                call_id: "c-list".to_owned(),
                turn_id: "t-1".to_owned(),
                session_id: "s-1".to_owned(),
                tool_name: PORTS_LIST_TOOL.to_owned(),
                arguments: json!({}),
                caller_access: access.clone(),
                deadline_ms: None,
            },
            cancel.clone(),
        )
        .await
    else {
        panic!("list tool should succeed");
    };
    assert_eq!(list_out["forwards"].as_array().map(Vec::len), Some(1));

    let ToolCallOutcome::Succeeded {
        output: withdraw_out, ..
    } = registry
        .dispatch(
            &storage,
            ToolCallRequest {
                call_id: "c-withdraw".to_owned(),
                turn_id: "t-1".to_owned(),
                session_id: "s-1".to_owned(),
                tool_name: PORTS_WITHDRAW_TOOL.to_owned(),
                arguments: json!({ "forwardId": fid }),
                caller_access: access,
                deadline_ms: None,
            },
            cancel,
        )
        .await
    else {
        panic!("withdraw tool should succeed");
    };
    assert_eq!(withdraw_out["state"], "withdrawn");

    let dummy_req = ParsedHttpRequest {
        method: "GET".to_owned(),
        raw_target: "/".to_owned(),
        path: "/".to_owned(),
        query: None,
        version: "HTTP/1.1".to_owned(),
        headers: vec![(FORWARD_GRANT_HEADER.to_owned(), "owner-tool".to_owned())],
        body: Vec::new(),
        leftover: Vec::new(),
    };
    assert!(matches!(
        mgr.admit_proxy_request(&fid, &dummy_req),
        Err(ForwardError::ForwardWithdrawn { .. })
    ));

    let f2 = mgr
        .open_forward(OpenForwardRequest {
            owner_id: "owner-gone".to_owned(),
            machine_id: "local".to_owned(),
            target_host: "127.0.0.1".to_owned(),
            target_port: 9091,
            preferred_public_addr: None,
            visibility: ForwardVisibility::Private,
            public_exposure_confirmed: false,
            name: None,
            carrier_id: None,
        })
        .expect("open f2");
    assert_eq!(mgr.remove_owner("owner-gone"), 1);
    assert_eq!(mgr.get_forward(&f2.id).expect("get f2").state, ForwardState::Withdrawn);
    assert!(matches!(
        mgr.open_forward(OpenForwardRequest {
            owner_id: "owner-gone".to_owned(),
            machine_id: "local".to_owned(),
            target_host: "127.0.0.1".to_owned(),
            target_port: 9092,
            preferred_public_addr: None,
            visibility: ForwardVisibility::Private,
            public_exposure_confirmed: false,
            name: None,
            carrier_id: None,
        }),
        Err(ForwardError::OwnerRemoved { .. })
    ));

    mgr.shutdown();
    assert!(matches!(
        mgr.open_forward(OpenForwardRequest {
            owner_id: "owner-other".to_owned(),
            machine_id: "local".to_owned(),
            target_host: "127.0.0.1".to_owned(),
            target_port: 9093,
            preferred_public_addr: None,
            visibility: ForwardVisibility::Private,
            public_exposure_confirmed: false,
            name: None,
            carrier_id: None,
        }),
        Err(ForwardError::ShuttingDown)
    ));
}

async fn handle_echo_conn(mut stream: TcpStream, cap: Arc<Mutex<Vec<String>>>, hold_stream: Arc<Notify>) {
    let mut buf = vec![0u8; 8192];
    let Ok(n) = stream.read(&mut buf).await else { return };
    if n == 0 {
        return;
    }
    let raw = String::from_utf8_lossy(&buf[..n]).into_owned();
    if let Ok(mut g) = cap.lock() {
        g.push(raw.clone());
    }
    let target = raw
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("/");

    if target.starts_with("/ws") {
        let resp = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n";
        if stream.write_all(resp.as_bytes()).await.is_err() {
            return;
        }
        let mut frame = [0u8; 1024];
        while let Ok(m) = stream.read(&mut frame).await {
            if m == 0 || stream.write_all(&frame[..m]).await.is_err() {
                break;
            }
        }
        return;
    }
    if target.starts_with("/stream") {
        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\r\nchunk-0\n";
        if stream.write_all(head.as_bytes()).await.is_err() {
            return;
        }
        hold_stream.notified().await;
        drop(stream.write_all(b"chunk-end\n").await);
        return;
    }
    if target.starts_with("/64k") {
        let payload = vec![b'A'; 65_536];
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\n\r\n",
            payload.len()
        );
        drop(stream.write_all(head.as_bytes()).await);
        drop(stream.write_all(&payload).await);
        return;
    }
    let body = format!("ok:{target}");
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    );
    drop(stream.write_all(resp.as_bytes()).await);
}

async fn spawn_echo_upstream() -> (SocketAddr, Arc<Mutex<Vec<String>>>, Arc<Notify>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind echo upstream");
    let addr = listener.local_addr().expect("local_addr");
    let captured = Arc::new(Mutex::new(Vec::<String>::new()));
    let hold_stream = Arc::new(Notify::new());
    let cap_clone = Arc::clone(&captured);
    let hold_clone = Arc::clone(&hold_stream);

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(handle_echo_conn(
                stream,
                Arc::clone(&cap_clone),
                Arc::clone(&hold_clone),
            ));
        }
    });

    (addr, captured, hold_stream)
}

#[tokio::test]
async fn live_private_forward_http_stream_ws_echo_and_immediate_revoke() {
    let (upstream_addr, captured_headers, _hold_stream) = spawn_echo_upstream().await;
    let identity = Arc::new(IdentityStore::open_in_memory().expect("id store"));
    let (_, link_tok, _) = identity.mint_owner_link(wall_now_ms()).expect("mint");
    let owner_sign_in = identity
        .redeem_owner_link(&link_tok, "test-owner", wall_now_ms())
        .expect("redeem owner");
    let owner_id = owner_sign_in.session.person_id.clone();
    let owner_token = owner_sign_in.token.clone();

    let carriers = Arc::new(PortCarrierRegistry::new());
    carriers.register(Arc::new(LocalLoopbackCarrier::new()));
    let mgr = Arc::new(PortForwardManager::new(carriers, Some(Arc::clone(&identity))));

    let fwd = mgr
        .open_forward(OpenForwardRequest {
            owner_id: owner_id.clone(),
            machine_id: "local".to_owned(),
            target_host: upstream_addr.ip().to_string(),
            target_port: upstream_addr.port(),
            preferred_public_addr: None,
            visibility: ForwardVisibility::Private,
            public_exposure_confirmed: false,
            name: Some("Live Echo".to_owned()),
            carrier_id: None,
        })
        .expect("open live private forward");

    let (status, _, _) = send_raw_http(
        &fwd.public_addr,
        &format!("GET /hello HTTP/1.1\r\nHost: {}\r\n\r\n", fwd.public_addr),
    )
    .await;
    assert_eq!(status, 401, "anonymous request to private forward must be denied");

    let (status, head, body) = send_raw_http(
        &fwd.public_addr,
        &format!(
            "GET /hello?ultron-roam-token={owner_token}&ok=1 HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {owner_token}\r\nCookie: roam_session=supersecret; app_cookie=keep\r\n\r\n",
            fwd.public_addr
        ),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(String::from_utf8_lossy(&body), "ok:/hello?ok=1");
    assert!(head.contains("Cross-Origin-Opener-Policy: same-origin"));

    let mut ws = TcpStream::connect(&fwd.public_addr).await.expect("connect ws");
    let ws_req = format!(
        "GET /ws HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: roam.token.{owner_token}, echo\r\nAuthorization: Bearer {owner_token}\r\nCookie: ultron_roam_session=secret\r\n\r\n",
        fwd.public_addr
    );
    ws.write_all(ws_req.as_bytes()).await.expect("write ws handshake");
    let mut ws_buf = [0u8; 512];
    let n = ws.read(&mut ws_buf).await.expect("read 101");
    assert!(String::from_utf8_lossy(&ws_buf[..n]).starts_with("HTTP/1.1 101"));

    ws.write_all(b"ping-echo").await.expect("write echo");
    let m = ws.read(&mut ws_buf).await.expect("read echo");
    assert_eq!(&ws_buf[..m], b"ping-echo");

    let mut stream_client = TcpStream::connect(&fwd.public_addr).await.expect("connect stream");
    let stream_req = format!(
        "GET /stream HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {owner_token}\r\n\r\n",
        fwd.public_addr
    );
    stream_client
        .write_all(stream_req.as_bytes())
        .await
        .expect("write stream req");
    let mut s_buf = [0u8; 256];
    let sn = stream_client.read(&mut s_buf).await.expect("read first stream chunk");
    assert!(String::from_utf8_lossy(&s_buf[..sn]).contains("HTTP/1.1 200"));

    {
        let logs = captured_headers.lock().expect("lock captured");
        assert!(logs.len() >= 3, "expected >= 3 upstream requests");
        for raw in logs.iter() {
            let lower = raw.to_ascii_lowercase();
            assert!(!lower.contains("authorization:"), "Authorization leaked: {raw}");
            assert!(
                !lower.contains(&owner_token.to_ascii_lowercase()),
                "Roam token leaked: {raw}"
            );
            assert!(!lower.contains("roam_session"), "roam_session cookie leaked: {raw}");
            assert!(
                !lower.contains("ultron_roam_session"),
                "ultron_roam_session cookie leaked: {raw}"
            );
            assert!(!lower.contains("roam.token."), "roam.token subprotocol leaked: {raw}");
        }
    }

    let revoke_start = Instant::now();
    mgr.revoke_grant(&fwd.id, Some(&owner_id)).expect("revoke grant");

    let ws_closed = tokio::time::timeout(Duration::from_millis(500), async {
        let mut tmp_b = [0u8; 64];
        loop {
            match ws.read(&mut tmp_b).await {
                Ok(0) | Err(_) => break true,
                Ok(_) => continue,
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(ws_closed, "live WebSocket must close immediately on revoke");

    let stream_closed = tokio::time::timeout(Duration::from_millis(500), async {
        let mut tmp_b = [0u8; 256];
        loop {
            match stream_client.read(&mut tmp_b).await {
                Ok(0) | Err(_) => break true,
                Ok(_) => continue,
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(stream_closed, "live HTTP stream must close immediately on revoke");
    assert!(revoke_start.elapsed() < Duration::from_millis(500));

    let (status_after, _, _) = send_raw_http(
        &fwd.public_addr,
        &format!(
            "GET /hello HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {owner_token}\r\n\r\n",
            fwd.public_addr
        ),
    )
    .await;
    assert_eq!(status_after, 403, "revoked subject must be denied");
    mgr.shutdown();
}

#[tokio::test]
async fn live_proxy_strips_forward_grant_roam_headers_and_pi_token_subprotocols() {
    let (upstream_addr, captured_headers, _hold_stream) = spawn_echo_upstream().await;
    let identity = Arc::new(IdentityStore::open_in_memory().expect("id store"));
    let (_, link_tok, _) = identity.mint_owner_link(wall_now_ms()).expect("mint");
    let owner_sign_in = identity
        .redeem_owner_link(&link_tok, "test-owner", wall_now_ms())
        .expect("redeem owner");
    let owner_id = owner_sign_in.session.person_id.clone();
    let owner_token = owner_sign_in.token.clone();

    let carriers = Arc::new(PortCarrierRegistry::new());
    carriers.register(Arc::new(LocalLoopbackCarrier::new()));
    let mgr = Arc::new(PortForwardManager::new(carriers, Some(Arc::clone(&identity))));

    let fwd = mgr
        .open_forward(OpenForwardRequest {
            owner_id,
            machine_id: "local".to_owned(),
            target_host: upstream_addr.ip().to_string(),
            target_port: upstream_addr.port(),
            preferred_public_addr: None,
            visibility: ForwardVisibility::Private,
            public_exposure_confirmed: false,
            name: Some("cred-strip-e2e".to_owned()),
            carrier_id: None,
        })
        .expect("open private forward");

    let (status, _head, body) = send_raw_http(
        &fwd.public_addr,
        &format!(
            "GET /check?ultron-roam-token={owner_token}&keep=yes HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {owner_token}\r\nX-Roam-Forward-Grant: grant-leak-val\r\nX-Roam-Custom: custom-leak-val\r\nX-Ultron-Roam-Extra: ultron-roam-leak-val\r\nCookie: roam_session=sess-leak-val; app_cookie=keep\r\n\r\n",
            fwd.public_addr
        ),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(String::from_utf8_lossy(&body), "ok:/check?keep=yes");

    let mut ws = TcpStream::connect(&fwd.public_addr).await.expect("connect ws");
    let ws_req = format!(
        "GET /ws HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: app.proto, pi.token.{owner_token}, roam.token.legacy-secret\r\nX-Roam-Forward-Grant: ws-grant-leak\r\n\r\n",
        fwd.public_addr
    );
    ws.write_all(ws_req.as_bytes()).await.expect("write ws handshake");
    let mut ws_buf = [0u8; 512];
    let n = ws.read(&mut ws_buf).await.expect("read 101");
    assert!(String::from_utf8_lossy(&ws_buf[..n]).starts_with("HTTP/1.1 101"));
    drop(ws);

    let logs = captured_headers.lock().expect("lock captured");
    assert_eq!(logs.len(), 2, "expected 1 HTTP and 1 WS upstream request");

    let http_lower = logs[0].to_ascii_lowercase();
    for leaked in [
        "authorization:",
        "x-roam-forward-grant:",
        "x-roam-custom:",
        "x-ultron-roam-extra:",
        "roam_session",
        "grant-leak-val",
        "custom-leak-val",
        "ultron-roam-leak-val",
        "sess-leak-val",
        "ultron-roam-token",
    ] {
        assert!(
            !http_lower.contains(leaked),
            "HTTP upstream leaked {leaked}: {}",
            logs[0]
        );
    }
    assert!(
        !http_lower.contains(&owner_token.to_ascii_lowercase()),
        "HTTP upstream leaked owner token: {}",
        logs[0]
    );
    assert!(
        http_lower.contains("cookie: app_cookie=keep"),
        "app cookie must survive: {}",
        logs[0]
    );

    let ws_lower = logs[1].to_ascii_lowercase();
    assert!(
        ws_lower.contains("sec-websocket-protocol: app.proto\r\n"),
        "WS upstream must receive only app.proto, got: {}",
        logs[1]
    );
    for leaked in [
        "pi.token.",
        "roam.token.",
        "legacy-secret",
        "x-roam-forward-grant:",
        "ws-grant-leak",
    ] {
        assert!(!ws_lower.contains(leaked), "WS upstream leaked {leaked}: {}", logs[1]);
    }
    assert!(
        !ws_lower.contains(&owner_token.to_ascii_lowercase()),
        "WS upstream leaked owner token: {}",
        logs[1]
    );
    drop(logs);

    mgr.shutdown();
}

#[tokio::test]
async fn booted_server_port_routes_enforce_auth_on_both_prefixes() {
    let tmp = TempDir::new_in(short_tmp_base()).expect("tempdir");
    let data_dir = tmp.path().join("data");
    let state_dir = tmp.path().join("state");
    let runtime_dir = tmp.path().join("run");
    for d in [&data_dir, &state_dir, &runtime_dir] {
        fs::create_dir_all(d).expect("mkdir");
        fs::set_permissions(d, fs::Permissions::from_mode(0o700)).expect("chmod 0700");
    }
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
        build: Some("test-pr47".to_owned()),
        epoch: Some(1),
        supervisor_pid: None,
        no_open: true,
        auth: PeerAuthPolicy::current_user(),
        config: None,
    };
    let server = BootedServer::boot(cfg).await.expect("boot server");
    let addr = format!("127.0.0.1:{}", server.port());

    let (_, link_tok, _) = server.identity().mint_owner_link(wall_now_ms()).expect("mint");
    let bearer = server
        .identity()
        .redeem_owner_link(&link_tok, "boot-owner", wall_now_ms())
        .expect("redeem")
        .token;

    for prefix in ["/_ultron-roam", "/_ultron-roam"] {
        let list_path = format!("{prefix}/ports/list");
        let (unauth_status, _, _) =
            send_raw_http(&addr, &format!("GET {list_path} HTTP/1.1\r\nHost: {addr}\r\n\r\n")).await;
        assert_eq!(unauth_status, 401, "expected 401 unauth on {list_path}");

        let (auth_status, _, body) = send_raw_http(
            &addr,
            &format!("GET {list_path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {bearer}\r\n\r\n"),
        )
        .await;
        assert_eq!(auth_status, 200, "expected 200 auth on {list_path}");
        let parsed: Value = serde_json::from_slice(&body).expect("json");
        assert!(parsed["forwards"].is_array());
    }

    let open_body = r#"{"targetPort":8088,"name":"Booted"}"#;
    let (status, _, body) = send_raw_http(
        &addr,
        &format!(
            "POST {PORTS_OPEN_PATH} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {bearer}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{open_body}",
            open_body.len()
        ),
    )
    .await;
    assert_eq!(status, 200);
    let fid = serde_json::from_slice::<Value>(&body).expect("open json")["forward"]["id"]
        .as_str()
        .expect("fid")
        .to_owned();

    let (c_status, _, _) = send_raw_http(
        &addr,
        &format!("GET {PORTS_CARRIERS_PATH} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {bearer}\r\n\r\n"),
    )
    .await;
    assert_eq!(c_status, 200);

    let (l_status, _, l_body) = send_raw_http(
        &addr,
        &format!("GET {PORTS_LIST_PATH} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {bearer}\r\n\r\n"),
    )
    .await;
    assert_eq!(l_status, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&l_body).expect("list")["forwards"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );

    let w_body = format!(r#"{{"forwardId":"{fid}"}}"#);
    let (w_status, _, _) = send_raw_http(
        &addr,
        &format!(
            "POST {PORTS_WITHDRAW_PATH} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {bearer}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{w_body}",
            w_body.len()
        ),
    )
    .await;
    assert_eq!(w_status, 200);

    server.shutdown().await;
}

fn percentile_ms(samples: &[f64], pct: f64) -> f64 {
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let idx = ((sorted.len() as f64 - 1.0) * pct).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

#[tokio::test]
async fn perf_64kib_proxy_overhead_within_30ms_p95() {
    let (upstream_addr, _, _) = spawn_echo_upstream().await;
    let (mgr, _) = test_manager();
    let fwd = mgr
        .open_forward(OpenForwardRequest {
            owner_id: "perf-owner".to_owned(),
            machine_id: "local".to_owned(),
            target_host: upstream_addr.ip().to_string(),
            target_port: upstream_addr.port(),
            preferred_public_addr: None,
            visibility: ForwardVisibility::Public,
            public_exposure_confirmed: true,
            name: Some("Perf 64KiB".to_owned()),
            carrier_id: None,
        })
        .expect("open perf forward");

    let direct_addr = upstream_addr.to_string();
    let proxy_addr = fwd.public_addr.clone();
    let direct_req = format!("GET /64k HTTP/1.1\r\nHost: {direct_addr}\r\nConnection: close\r\n\r\n");
    let proxy_req = format!("GET /64k HTTP/1.1\r\nHost: {proxy_addr}\r\nConnection: close\r\n\r\n");

    for _ in 0..5 {
        let (s1, _, b1) = send_raw_http(&direct_addr, &direct_req).await;
        let (s2, _, b2) = send_raw_http(&proxy_addr, &proxy_req).await;
        assert_eq!((s1, b1.len()), (200, 65_536));
        assert_eq!((s2, b2.len()), (200, 65_536));
    }

    let mut direct_ms = Vec::with_capacity(60);
    let mut proxied_ms = Vec::with_capacity(60);
    let mut overhead_ms = Vec::with_capacity(60);

    for _ in 0..60 {
        let t0 = Instant::now();
        let (s1, _, b1) = send_raw_http(&direct_addr, &direct_req).await;
        let d_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!((s1, b1.len()), (200, 65_536));

        let t1 = Instant::now();
        let (s2, _, b2) = send_raw_http(&proxy_addr, &proxy_req).await;
        let p_ms = t1.elapsed().as_secs_f64() * 1000.0;
        assert_eq!((s2, b2.len()), (200, 65_536));

        direct_ms.push(d_ms);
        proxied_ms.push(p_ms);
        overhead_ms.push((p_ms - d_ms).max(0.0));
    }

    let direct_p50 = percentile_ms(&direct_ms, 0.50);
    let direct_p95 = percentile_ms(&direct_ms, 0.95);
    let proxied_p50 = percentile_ms(&proxied_ms, 0.50);
    let proxied_p95 = percentile_ms(&proxied_ms, 0.95);
    let overhead_p50 = percentile_ms(&overhead_ms, 0.50);
    let overhead_p95 = percentile_ms(&overhead_ms, 0.95);

    println!(
        "PR-47 64KiB proxy perf (n=60 paired): direct p50={direct_p50:.3}ms p95={direct_p95:.3}ms | proxied p50={proxied_p50:.3}ms p95={proxied_p95:.3}ms | overhead p50={overhead_p50:.3}ms p95={overhead_p95:.3}ms"
    );
    assert!(
        overhead_p95 <= 30.0,
        "64 KiB proxy overhead p95 {overhead_p95:.3}ms exceeded 30.0ms cap"
    );
    mgr.shutdown();
}
