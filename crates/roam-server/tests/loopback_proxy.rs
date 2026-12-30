use roam_server::boot::{BootedServer, ListenSpec, ServerBootConfig, ServerPaths};
use roam_server::http::HttpRouter;
use roam_server::lease::PeerAuthPolicy;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const PUBLIC_HOST: &str = "bryan-archlinux.tail560da2.ts.net:8445";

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

async fn boot_loopback_server(public_hosts: Vec<String>) -> (TempDir, BootedServer, SocketAddr) {
    let td = TempDir::new_in(short_test_tmp_base()).expect("tempdir");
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
            public_hosts,
        },
        no_open: true,
        epoch: None,
        version: "1.0.2".to_owned(),
        build: Some("test-loopback-proxy".to_owned()),
        auth: PeerAuthPolicy::same_uid(rustix::process::getuid().as_raw()),
        supervisor_pid: None,
        config: None,
    };
    let server = BootedServer::boot(cfg).await.expect("boot server");
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), server.port());
    (td, server, addr)
}

async fn send_raw_http(addr: SocketAddr, request: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    stream.write_all(request.as_bytes()).await.expect("write req");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("read resp");
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("http response terminator");
    let head = std::str::from_utf8(&raw[..split]).expect("utf8 head");
    let status = head
        .lines()
        .next()
        .expect("status line")
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse::<u16>()
        .expect("u16 status");
    let body = String::from_utf8_lossy(&raw[split + 4..]).into_owned();
    (status, body)
}

async fn send_via_synthetic_peer(
    router: Arc<HttpRouter>,
    peer: SocketAddr,
    local: SocketAddr,
    request: &str,
) -> (u16, String) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let srv = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        router.handle_connection(stream, peer, local).await;
    });
    let resp = send_raw_http(addr, request).await;
    srv.await.expect("srv join");
    resp
}

#[tokio::test]
async fn booted_server_admits_loopback_reverse_proxy_http_and_ws() {
    let (_td, server, addr) = boot_loopback_server(vec![PUBLIC_HOST.to_owned()]).await;

    let http_req = format!(
        "GET / HTTP/1.1\r\nHost: {PUBLIC_HOST}\r\nOrigin: https://{PUBLIC_HOST}\r\nX-Forwarded-For: 100.115.201.3\r\nX-Forwarded-Host: {PUBLIC_HOST}\r\nX-Forwarded-Proto: https\r\nConnection: close\r\n\r\n"
    );
    let (status_v4, body_v4) = send_raw_http(addr, &http_req).await;
    assert_eq!(
        status_v4, 200,
        "IPv4 loopback proxy with admitted Host and matching X-Forwarded-Host must return 200, body={body_v4}"
    );

    let v6_peer = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 54321);
    let v6_local = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), server.port());
    let (status_v6, body_v6) = send_via_synthetic_peer(Arc::clone(server.router()), v6_peer, v6_local, &http_req).await;
    assert_eq!(
        status_v6, 200,
        "IPv6 loopback proxy with admitted Host and matching X-Forwarded-Host must return 200, body={body_v6}"
    );

    let mut ws = TcpStream::connect(addr).await.expect("connect ws");
    let ws_req = format!(
        "GET /chord HTTP/1.1\r\nHost: {PUBLIC_HOST}\r\nOrigin: https://{PUBLIC_HOST}\r\nX-Forwarded-For: 100.115.201.3\r\nX-Forwarded-Host: {PUBLIC_HOST}\r\nX-Forwarded-Proto: https\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Protocol: pi.chord.v6\r\n\r\n"
    );
    ws.write_all(ws_req.as_bytes()).await.expect("write ws upgrade");
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        ws.read_exact(&mut byte).await.expect("read ws head");
        head.push(byte[0]);
    }
    let head_str = String::from_utf8_lossy(&head);
    assert!(
        head_str.starts_with("HTTP/1.1 101 Switching Protocols"),
        "loopback proxy /chord WS upgrade must succeed, got: {head_str}"
    );
    drop(ws);

    server.shutdown().await;
}

#[tokio::test]
async fn booted_server_loopback_proxy_preserves_security_invariants() {
    let (_td, server, addr) = boot_loopback_server(vec![PUBLIC_HOST.to_owned()]).await;
    let port = server.port();

    let rejected_cases = [
        (
            format!(
                "GET / HTTP/1.1\r\nHost: localhost:{port}\r\nX-Forwarded-For: 100.115.201.3\r\nConnection: close\r\n\r\n"
            ),
            "forwarded request cannot be admitted as local loopback",
            "Host: localhost with X-Forwarded-For",
        ),
        (
            format!(
                "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Forwarded-Host: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
            ),
            "forged X-Forwarded-Host header",
            "Host: 127.0.0.1 with loopback X-Forwarded-Host",
        ),
        (
            format!(
                "GET / HTTP/1.1\r\nHost: localhost:{port}\r\nX-Forwarded-Host: {PUBLIC_HOST}\r\nConnection: close\r\n\r\n"
            ),
            "forged X-Forwarded-Host header",
            "Host: localhost with public X-Forwarded-Host",
        ),
        (
            "GET / HTTP/1.1\r\nHost: evil.example:8445\r\nX-Forwarded-Host: evil.example:8445\r\nX-Forwarded-For: 100.115.201.3\r\nConnection: close\r\n\r\n"
                .to_owned(),
            "unlisted or expired Host",
            "unlisted proxied host",
        ),
        (
            format!(
                "GET / HTTP/1.1\r\nHost: {PUBLIC_HOST}\r\nX-Forwarded-Host: other.ts.net:8445\r\nConnection: close\r\n\r\n"
            ),
            "forged X-Forwarded-Host header",
            "mismatched X-Forwarded-Host",
        ),
    ];

    for (req, expected_reason, label) in rejected_cases {
        let (status, body) = send_raw_http(addr, &req).await;
        assert_eq!(status, 403, "{label} must return 403, body={body}");
        assert!(
            body.contains(expected_reason),
            "{label} expected `{expected_reason}`, got `{body}`"
        );
    }

    let remote_peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 9)), 43210);
    let local_iface = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)), port);
    let (status_remote, body_remote) = send_via_synthetic_peer(
        Arc::clone(server.router()),
        remote_peer,
        local_iface,
        &format!(
            "GET / HTTP/1.1\r\nHost: {PUBLIC_HOST}\r\nX-Forwarded-Host: {PUBLIC_HOST}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(
        status_remote, 403,
        "non-loopback peer sending X-Forwarded-Host must return 403, body={body_remote}"
    );
    assert!(
        body_remote.contains("forged X-Forwarded-Host header"),
        "non-loopback peer unexpected body: {body_remote}"
    );

    server.shutdown().await;
}
