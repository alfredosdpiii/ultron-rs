//! Integration tests, live local Radius contract-twin E2E, and 40 ms RTT reconnect benchmark for PR-52.

use roam_server::boot::{BootedServer, ListenSpec, ServerBootConfig, ServerPaths};
use roam_server::identity::wall_now_ms;
use roam_server::lease::PeerAuthPolicy;
use roam_server::radius::ws_client::compute_ws_accept;
use roam_server::radius::{
    CallbackCompletion, HostControlV6, RADIUS_HOST_SUBPROTOCOL, RadiusError, RadiusInstallation, RadiusService,
    RadiusState, RefreshFailure, RemotePrincipal, RetrySchedule, ShareMode, encode_host_control_v6,
    parse_host_control_v6,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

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

async fn boot_test_server() -> (TempDir, BootedServer) {
    let td = TempDir::new_in(short_tmp_base()).expect("tempdir");
    fs::set_permissions(td.path(), fs::Permissions::from_mode(0o700)).expect("chmod td");
    let data_dir = td.path().join("data");
    let state_dir = td.path().join("state");
    let runtime_dir = td.path().join("rt");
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
        build: Some("radius-it".to_owned()),
        epoch: Some(1),
        supervisor_pid: None,
        no_open: true,
        auth: PeerAuthPolicy::current_user(),
        config: None,
    };
    let server = BootedServer::boot(cfg).await.expect("boot server");
    (td, server)
}

async fn http_json(port: u16, method: &str, path: &str, bearer: Option<&str>, body: Option<&Value>) -> (u16, Value) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.expect("connect http");
    let payload = body.map_or_default(ToString::to_string);
    let auth_hdr = bearer.map_or_default(|t| format!("Authorization: Bearer {t}\r\n"));
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\n{auth_hdr}Content-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{payload}",
        payload.len()
    );
    stream.write_all(req.as_bytes()).await.expect("write http");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("read http");
    let text = String::from_utf8_lossy(&raw);
    let (head, body_str) = text.split_once("\r\n\r\n").expect("http split");
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .expect("http status");
    let json_val = serde_json::from_str(body_str).unwrap_or(Value::Null);
    (status, json_val)
}

fn two_installations() -> Vec<RadiusInstallation> {
    vec![
        RadiusInstallation {
            id: "inst-alpha".to_owned(),
            name: "Alpha Pi".to_owned(),
            origin: "https://alpha.radius.test".to_owned(),
            allowed_addresses: vec!["https://alpha-alt.radius.test".to_owned()],
        },
        RadiusInstallation {
            id: "inst-beta".to_owned(),
            name: "Beta Pi".to_owned(),
            origin: "https://beta.radius.test".to_owned(),
            allowed_addresses: Vec::new(),
        },
    ]
}

#[tokio::test]
async fn radius_callback_binding_wrong_instance_allowed_addresses_and_logout_isolation() {
    let (_td, server) = boot_test_server().await;
    let port = server.port();
    let now_ms = wall_now_ms();
    let owner = server.identity().ensure_owner("Owner", now_ms).expect("owner");
    let issued = server
        .identity()
        .issue_sign_in(&owner.person_id, "local", "local-browser", None, now_ms)
        .expect("issue local");
    let token = issued.token.as_str();

    let (unauth_status, _) = http_json(port, "GET", "/_ultron-roam/radius/status", None, None).await;
    assert_eq!(unauth_status, 401);

    let (s1, v1) = http_json(port, "GET", "/_ultron-roam/radius/status", Some(token), None).await;
    let (s2, v2) = http_json(port, "GET", "/_ultron-roam/radius/status", Some(token), None).await;
    assert_eq!(s1, 200);
    assert_eq!(s2, 200);
    assert_eq!(v1["state"]["state"], "signedOut");
    assert_eq!(v2["state"]["state"], "signedOut");
    assert_eq!(v1["optionalOffers"]["activation"], "ok");
    assert_eq!(v1["optionalOffers"]["degraded"], true);
    assert_eq!(v1["optionalOffers"]["absent"].as_array().expect("absent").len(), 4);

    let svc = server.radius();
    let start = svc
        .start_login(Some("https://radius.example.test"), "dev-1", now_ms)
        .expect("start");
    let bad_nonce = CallbackCompletion {
        nonce: "wrong-nonce".to_owned(),
        device_id: "dev-1".to_owned(),
        code_verifier: None,
        account_id: "acct-1".to_owned(),
        access_token: "tok-1".to_owned(),
        refresh_token: Some("ref-1".to_owned()),
        installations: two_installations(),
        selected_installation_id: Some("inst-alpha".to_owned()),
        origin: Some("https://alpha.radius.test".to_owned()),
        join_url: Some("https://radius.example.test/join/alpha".to_owned()),
    };
    assert_eq!(
        svc.complete_callback(bad_nonce.clone(), now_ms),
        Err(RadiusError::InvalidNonce)
    );

    let mut bad_dev = bad_nonce.clone();
    bad_dev.nonce = start.nonce.clone();
    bad_dev.device_id = "dev-other".to_owned();
    assert_eq!(svc.complete_callback(bad_dev, now_ms), Err(RadiusError::DeviceMismatch));

    let mut bad_pkce = bad_nonce.clone();
    bad_pkce.nonce = start.nonce.clone();
    bad_pkce.code_verifier = Some("wrong-verifier".to_owned());
    assert_eq!(svc.complete_callback(bad_pkce, now_ms), Err(RadiusError::PkceMismatch));

    let mut valid = bad_nonce;
    valid.nonce = start.nonce.clone();
    let connected = svc.complete_callback(valid, now_ms).expect("complete callback");
    assert!(matches!(
        connected,
        RadiusState::Connected {
            ref account_id,
            ref installation_id,
            relay_epoch: 1
        } if account_id == "acct-1" && installation_id == "inst-alpha"
    ));

    let remote_owner = RemotePrincipal::Owner {
        id: "owner-1".to_owned(),
    };
    assert!(
        svc.authorize_remote_request("inst-alpha", "https://alpha.radius.test", &remote_owner)
            .is_ok()
    );
    assert_eq!(
        svc.authorize_remote_request("inst-beta", "https://beta.radius.test", &remote_owner),
        Err(RadiusError::WrongInstallation {
            expected: "inst-alpha".to_owned(),
            actual: "inst-beta".to_owned(),
        })
    );
    assert_eq!(
        svc.authorize_remote_request("inst-alpha", "https://evil.example.test", &remote_owner),
        Err(RadiusError::AddressNotAllowed {
            address: "https://evil.example.test".to_owned(),
        })
    );

    assert_eq!(
        svc.register_invite(
            "inv-bad".to_owned(),
            "tok-bad".to_owned(),
            "inst-alpha".to_owned(),
            ShareMode::Unsupported("public-wildcard".to_owned()),
            now_ms + 60_000,
        ),
        Err(RadiusError::UnsupportedSharing("public-wildcard".to_owned()))
    );

    svc.register_invite(
        "inv-1".to_owned(),
        "tok-invite-1".to_owned(),
        "inst-alpha".to_owned(),
        ShareMode::DirectInvite,
        now_ms + 60_000,
    )
    .expect("register invite");
    svc.register_invite(
        "inv-2".to_owned(),
        "tok-invite-2".to_owned(),
        "inst-alpha".to_owned(),
        ShareMode::DirectInvite,
        now_ms + 60_000,
    )
    .expect("register invite 2");

    let guest = RemotePrincipal::Guest {
        id: "guest-1".to_owned(),
    };
    svc.admit_invite("tok-invite-1", "inst-alpha", &guest, now_ms)
        .expect("admit guest");
    assert!(matches!(
        svc.admit_invite("tok-invite-2", "inst-alpha", &guest, now_ms),
        Err(RadiusError::DuplicateIdentity { .. })
    ));

    assert!(svc.revoke_invite("tok-invite-1"));
    svc.mark_relay_disconnected();
    assert!(matches!(svc.state(), RadiusState::Reconnecting { attempts: 1 }));
    let _ = svc.mark_relay_reconnected_epoch();
    assert_eq!(
        svc.admit_invite(
            "tok-invite-1",
            "inst-alpha",
            &RemotePrincipal::Guest {
                id: "guest-2".to_owned()
            },
            now_ms
        ),
        Err(RadiusError::RevokedInvite)
    );

    assert!(matches!(
        svc.apply_token_refresh(Err(RefreshFailure::Transient)),
        Ok(RadiusState::Reconnecting { .. })
    ));
    let _ = svc.mark_relay_reconnected_epoch();
    assert!(matches!(
        svc.apply_token_refresh(Err(RefreshFailure::Permanent)),
        Err(RadiusError::RefreshFailed(_))
    ));
    assert_eq!(svc.state(), RadiusState::SignedOut);
    assert!(!svc.relay_active());

    let (logout_status, logout_val) = http_json(port, "POST", "/_ultron-roam/radius/logout", Some(token), None).await;
    assert_eq!(logout_status, 200);
    assert_eq!(logout_val["relayDisabled"], true);
    assert_eq!(logout_val["localSessionsRevoked"], false);
    assert!(
        server
            .identity()
            .is_sign_in_active(&issued.session.sign_in_id, now_ms + 500)
            .expect("local active")
    );

    svc.set_present_optional_offers(
        ["pi.mcp", "pi.model-tools", "pi.terminals", "pi.ports"]
            .into_iter()
            .map(str::to_owned),
    );
    assert_eq!(svc.optional_offers_status()["degraded"], false);

    server.shutdown().await;
}

// --- Local Radius Contract Twin (RFC 6455 WS server speaking `pi-server.host.v6`) ---

struct TwinServer {
    addr: std::net::SocketAddr,
    drop_tx: mpsc::UnboundedSender<()>,
    probe_tx: mpsc::UnboundedSender<HostControlV6>,
    replies_rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<HostControlV6>>,
    connect_count: Arc<AtomicUsize>,
    shutdown_tx: tokio::sync::watch::Sender<bool>,
}

async fn write_server_ws_frame(stream: &mut TcpStream, opcode: u8, payload: &[u8]) -> std::io::Result<()> {
    let mut frame = Vec::with_capacity(10 + payload.len());
    frame.push(0x80 | (opcode & 0x0f));
    let len = payload.len();
    if len <= 125 {
        frame.push(len as u8);
    } else if len <= 65535 {
        frame.push(126);
        frame.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame.push(127);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }
    frame.extend_from_slice(payload);
    stream.write_all(&frame).await
}

async fn read_client_ws_frame(stream: &mut TcpStream, buf: &mut Vec<u8>) -> std::io::Result<Option<(u8, Vec<u8>)>> {
    let mut tmp = [0u8; 1024];
    while buf.len() < 2 {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let opcode = buf[0] & 0x0f;
    let masked = (buf[1] & 0x80) != 0;
    let len_code = buf[1] & 0x7f;
    let mut offset = 2;
    let payload_len = match len_code {
        0..=125 => usize::from(len_code),
        126 => {
            while buf.len() < 4 {
                let n = stream.read(&mut tmp).await?;
                if n == 0 {
                    return Ok(None);
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            offset = 4;
            usize::from(u16::from_be_bytes([buf[2], buf[3]]))
        }
        _ => return Ok(None),
    };
    let mask_len = if masked { 4 } else { 0 };
    let total = offset + mask_len + payload_len;
    while buf.len() < total {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let frame: Vec<u8> = buf.drain(..total).collect();
    let mut payload = frame[offset + mask_len..].to_vec();
    if masked {
        let mask = &frame[offset..offset + 4];
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask[i % 4];
        }
    }
    Ok(Some((opcode, payload)))
}

async fn start_contract_twin(rtt_ms: u64) -> TwinServer {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind twin");
    let addr = listener.local_addr().expect("twin addr");
    let (drop_tx, mut drop_rx) = mpsc::unbounded_channel::<()>();
    let (probe_tx, mut probe_rx) = mpsc::unbounded_channel::<HostControlV6>();
    let (replies_tx, replies_rx) = mpsc::unbounded_channel::<HostControlV6>();
    let connect_count = Arc::new(AtomicUsize::new(0));
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);

    let cc = Arc::clone(&connect_count);
    tokio::spawn(async move {
        let half_rtt = Duration::from_millis(rtt_ms / 2);
        loop {
            let accept = tokio::select! {
                _ = shutdown_rx.changed() => break,
                res = listener.accept() => res,
            };
            let Ok((mut stream, _)) = accept else { break };
            if !half_rtt.is_zero() {
                tokio::time::sleep_until(tokio::time::Instant::now() + half_rtt).await;
            }
            let mut buf = Vec::with_capacity(1024);
            let mut tmp = [0u8; 1024];
            let header_end = loop {
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos;
                }
                match stream.read(&mut tmp).await {
                    Ok(0) | Err(_) => break usize::MAX,
                    Ok(n) => buf.extend_from_slice(&tmp[..n]),
                }
            };
            if header_end == usize::MAX {
                continue;
            }
            let req_text = String::from_utf8_lossy(&buf[..header_end]);
            let mut headers = BTreeMap::new();
            for line in req_text.lines().skip(1) {
                if let Some((k, v)) = line.split_once(':') {
                    headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
                }
            }
            let sec_key = headers.get("sec-websocket-key").cloned().unwrap_or_default();
            let accept_val = compute_ws_accept(&sec_key);
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept_val}\r\nSec-WebSocket-Protocol: {RADIUS_HOST_SUBPROTOCOL}\r\nx-radius-origin: https://alpha.radius.test\r\nx-radius-join-url: https://radius.twin.test/join/alpha\r\n\r\n"
            );
            if !half_rtt.is_zero() {
                tokio::time::sleep_until(tokio::time::Instant::now() + half_rtt).await;
            }
            if stream.write_all(resp.as_bytes()).await.is_err() {
                continue;
            }
            buf.drain(..header_end + 4);
            cc.fetch_add(1, Ordering::Release);

            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => break,
                    _ = drop_rx.recv() => {
                        drop(stream);
                        break;
                    }
                    Some(probe) = probe_rx.recv() => {
                        if !half_rtt.is_zero() {
                            tokio::time::sleep_until(tokio::time::Instant::now() + half_rtt).await;
                        }
                        let encoded = encode_host_control_v6(&probe);
                        if write_server_ws_frame(&mut stream, 0x1, encoded.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                    frame = read_client_ws_frame(&mut stream, &mut buf) => {
                        match frame {
                            Ok(Some((0x1, payload))) => {
                                let text = String::from_utf8_lossy(&payload);
                                if let Ok(msg) = parse_host_control_v6(&text) {
                                    if matches!(msg, HostControlV6::Snapshot { authorized: true, .. }) {
                                        if !half_rtt.is_zero() {
                                            tokio::time::sleep_until(tokio::time::Instant::now() + half_rtt).await;
                                        }
                                        let ack = encode_host_control_v6(&msg);
                                        let _ = write_server_ws_frame(&mut stream, 0x1, ack.as_bytes()).await;
                                    }
                                    let _ = replies_tx.send(msg);
                                }
                            }
                            Ok(Some((0x8, _))) | Ok(None) | Err(_) => break,
                            Ok(Some(_)) => {}
                        }
                    }
                }
            }
        }
    });

    TwinServer {
        addr,
        drop_tx,
        probe_tx,
        replies_rx: tokio::sync::Mutex::new(replies_rx),
        connect_count,
        shutdown_tx,
    }
}

#[tokio::test]
async fn radius_live_contract_twin_e2e() {
    let twin = start_contract_twin(0).await;
    let (_td, server) = boot_test_server().await;
    let port = server.port();
    let now_ms = wall_now_ms();
    let owner = server.identity().ensure_owner("Local Owner", now_ms).expect("owner");
    let local_session = server
        .identity()
        .issue_sign_in(&owner.person_id, "local", "local-browser", None, now_ms)
        .expect("local session");
    let bearer = local_session.token.as_str();

    server.radius().set_retry_schedule(RetrySchedule {
        base_delay_ms: 15,
        max_delay_ms: 60,
    });

    let gateway_url = format!("http://{}", twin.addr);
    let (st, start_val) = http_json(
        port,
        "POST",
        "/_ultron-roam/radius/login/start",
        Some(bearer),
        Some(&json!({ "gatewayUrl": gateway_url, "deviceId": "e2e-dev-1" })),
    )
    .await;
    assert_eq!(st, 200);
    let nonce = start_val["nonce"].as_str().expect("nonce").to_owned();

    let (cb_st, _) = http_json(
        port,
        "POST",
        "/_ultron-roam/radius/login/callback",
        Some(bearer),
        Some(&json!({
            "nonce": nonce,
            "deviceId": "e2e-dev-1",
            "accountId": "acct-e2e",
            "accessToken": "tok-e2e",
            "installations": two_installations(),
            "selectedInstallationId": "inst-alpha"
        })),
    )
    .await;
    assert_eq!(cb_st, 200);

    let relay_handle = server.radius().connect_relay().expect("connect relay");
    let snap1 = relay_handle
        .wait_for_snapshot_after(0, Duration::from_secs(3))
        .await
        .expect("first snapshot");
    assert!(snap1 >= 1);

    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        twin.replies_rx.lock().await.recv().await
    })
    .await;

    let _ = twin.probe_tx.send(HostControlV6::ConnectionOpen {
        connection_id: "00000000-0000-4000-8000-000000000001".to_owned(),
        kind: "http".to_owned(),
        installation_id: Some("inst-alpha".to_owned()),
        public_origin: Some("https://alpha.radius.test".to_owned()),
        principal: Some(RemotePrincipal::Owner {
            id: "owner-remote".to_owned(),
        }),
    });
    let reply_ok = tokio::time::timeout(Duration::from_secs(2), async {
        twin.replies_rx.lock().await.recv().await
    })
    .await
    .expect("timeout alpha")
    .expect("reply alpha");
    assert!(matches!(
        reply_ok,
        HostControlV6::Snapshot {
            ref installation_id,
            authorized: true,
            ..
        } if installation_id == "inst-alpha"
    ));

    let _ = twin.probe_tx.send(HostControlV6::ConnectionOpen {
        connection_id: "00000000-0000-4000-8000-000000000002".to_owned(),
        kind: "http".to_owned(),
        installation_id: Some("inst-beta".to_owned()),
        public_origin: Some("https://beta.radius.test".to_owned()),
        principal: Some(RemotePrincipal::Owner {
            id: "owner-remote".to_owned(),
        }),
    });
    let reply_bad = tokio::time::timeout(Duration::from_secs(2), async {
        twin.replies_rx.lock().await.recv().await
    })
    .await
    .expect("timeout beta")
    .expect("reply beta");
    assert_eq!(
        reply_bad,
        HostControlV6::ConnectionClose {
            connection_id: "00000000-0000-4000-8000-000000000002".to_owned(),
            code: Some(4003),
        }
    );

    server
        .radius()
        .register_invite(
            "inv-e2e".to_owned(),
            "tok-e2e-inv".to_owned(),
            "inst-alpha".to_owned(),
            ShareMode::DirectInvite,
            now_ms + 60_000,
        )
        .expect("register invite");
    let (adm_st, _) = http_json(
        port,
        "POST",
        "/_ultron-roam/radius/invites/admit",
        Some(bearer),
        Some(&json!({
            "token": "tok-e2e-inv",
            "installationId": "inst-alpha",
            "principal": { "kind": "guest", "id": "guest-e2e" }
        })),
    )
    .await;
    assert_eq!(adm_st, 200);

    let prev_snaps = relay_handle.snapshot_count();
    let _ = twin.drop_tx.send(());
    let next_snaps = relay_handle
        .wait_for_snapshot_after(prev_snaps, Duration::from_secs(3))
        .await
        .expect("reconnect snapshot");
    assert!(next_snaps > prev_snaps);
    assert!(twin.connect_count.load(Ordering::Acquire) >= 2);

    let (lo_st, lo_val) = http_json(port, "POST", "/_ultron-roam/radius/logout", Some(bearer), None).await;
    assert_eq!(lo_st, 200);
    assert_eq!(lo_val["relayDisabled"], true);
    assert_eq!(lo_val["localSessionsRevoked"], false);
    assert_eq!(server.radius().state(), RadiusState::SignedOut);
    assert!(!server.radius().relay_active());

    let (si_st, si_val) = http_json(port, "GET", "/_ultron-roam/signed-in", Some(bearer), None).await;
    assert_eq!(si_st, 200);
    assert_eq!(si_val["signInId"], local_session.session.sign_in_id);

    let _ = twin.shutdown_tx.send(true);
    server.shutdown().await;
}

#[tokio::test]
async fn radius_reconnect_perf_40ms_rtt_twin() {
    let twin = start_contract_twin(40).await;
    let svc = Arc::new(RadiusService::new(
        None,
        RetrySchedule {
            base_delay_ms: 5,
            max_delay_ms: 20,
        },
    ));
    let now_ms = wall_now_ms();
    let start = svc
        .start_login(Some(&format!("http://{}", twin.addr)), "perf-dev", now_ms)
        .expect("start");
    svc.complete_callback(
        CallbackCompletion {
            nonce: start.nonce,
            device_id: "perf-dev".to_owned(),
            code_verifier: None,
            account_id: "acct-perf".to_owned(),
            access_token: "tok-perf".to_owned(),
            refresh_token: None,
            installations: two_installations(),
            selected_installation_id: Some("inst-alpha".to_owned()),
            origin: Some("https://alpha.radius.test".to_owned()),
            join_url: None,
        },
        now_ms,
    )
    .expect("callback");

    let handle = svc.connect_relay().expect("connect relay");
    let mut prev = handle
        .wait_for_snapshot_after(0, Duration::from_secs(3))
        .await
        .expect("initial snapshot");

    let mut samples_ms = Vec::with_capacity(24);
    for _ in 0..24 {
        let t0 = Instant::now();
        let _ = twin.drop_tx.send(());
        prev = handle
            .wait_for_snapshot_after(prev, Duration::from_secs(5))
            .await
            .expect("reconnect snapshot");
        samples_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    samples_ms.sort_by(f64::total_cmp);
    let p50 = samples_ms[samples_ms.len() / 2];
    let p95_idx = ((samples_ms.len() as f64) * 0.95).ceil() as usize - 1;
    let p95 = samples_ms[p95_idx.min(samples_ms.len() - 1)];
    let max = *samples_ms.last().expect("max");
    println!(
        "radius_reconnect_perf_40ms_rtt_twin: n={} p50={:.2}ms p95={:.2}ms max={:.2}ms (cap <= 3000.0ms)",
        samples_ms.len(),
        p50,
        p95,
        max
    );
    assert!(p95 <= 3000.0, "reconnect p95 {p95:.2}ms exceeded 3000.0ms cap");

    svc.logout();
    let _ = twin.shutdown_tx.send(true);
}
