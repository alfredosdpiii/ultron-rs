//! Integration tests for PR-15: `HostPolicy` admission, PWA headers, `/_pi-roam/` + `/_p4/` aliasing,
//! route conflicts, `public-address` facet, revocation + `SignInLinks`, and live reverse-proxy HTTP/WS.

use roam_core::PluginId;
use roam_core::plugin::{BaseBuildFingerprint, CallContext};
use roam_core::ports::plugins::CallId;
use roam_core::ports::security::{HttpAdmissionDecision, HttpAdmissionPolicy, HttpAdmissionRequest};
use roam_core::wire::{ChordFrame, ChordMessage, HelloPayload, PROTOCOL_VERSION, decode_frame, encode_frame};
use roam_data::link::WsConfig;
use roam_data::reactor::{ChordReactor, DEFAULT_INCARNATION, ReactorConfig};
use roam_plugins::builtin_server_facets;
use roam_server::boot::{BootedServer, ListenSpec, ServerBootConfig, ServerPaths};
use roam_server::generation::{GenerationManager, SqliteFacetStore};
use roam_server::http::{
    BASE_PREFIX, HttpRouter, OLD_BASE_PREFIX, RoamHttpResponse, RouteConflictError, SIGNED_IN_PATH, base_routes,
};
use roam_server::lease::PeerAuthPolicy;
use roam_server::origin::{
    HOSTS_MAX, HostPolicy, HostPolicyError, LISTEN_HOSTS, ListenHost, NormalizedAuthority, SharedHostPolicy,
    SignInLinks, host_name_of, is_listen_host, public_host_of,
};
use roam_server::pwa::{A_DAY, INSTALLABLE_HEAD, SW_CACHE_CONTROL, SW_SCOPE_HEADER};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use websocket::{ClientHandshake, Message, MessageDecoder, encode_message};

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
    let base = short_test_tmp_base();
    let td = TempDir::new_in(&base).expect("tempdir");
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

fn boot_config(data: PathBuf, state: PathBuf, rt: PathBuf, host: &str, public_hosts: Vec<String>) -> ServerBootConfig {
    ServerBootConfig {
        paths: ServerPaths {
            data_dir: data,
            state_dir: state,
            runtime_dir: Some(rt),
            max_sun_path_bytes: 108,
        },
        listen: ListenSpec {
            host: host.to_owned(),
            port: 0,
            public_hosts,
        },
        no_open: true,
        epoch: None,
        version: "1.0.2".to_owned(),
        build: Some("test-pr15".to_owned()),
        auth: PeerAuthPolicy::same_uid(rustix::process::getuid().as_raw()),
        supervisor_pid: None,
        config: None,
    }
}

async fn send_raw_http(addr: SocketAddr, request: &str) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    stream.write_all(request.as_bytes()).await.expect("write req");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("read resp");
    parse_http_response(&raw)
}

fn parse_http_response(raw: &[u8]) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("http response terminator");
    let head = std::str::from_utf8(&raw[..split]).expect("utf8 head");
    let body = raw[split + 4..].to_vec();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().expect("status line");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse::<u16>()
        .expect("u16 status");
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    (status, headers, body)
}

fn header_val<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    let lower = name.to_ascii_lowercase();
    headers.iter().find(|(k, _)| k == &lower).map(|(_, v)| v.as_str())
}

#[test]
fn host_name_of_and_listen_hosts_match_upstream_rules() {
    assert_eq!(LISTEN_HOSTS, ["127.0.0.1", "0.0.0.0"]);
    assert_eq!(ListenHost::parse("127.0.0.1"), Some(ListenHost::Loopback));
    assert_eq!(ListenHost::parse("0.0.0.0"), Some(ListenHost::AnyIpv4));
    assert!(!is_listen_host("localhost"));
    assert!(!is_listen_host("192.168.1.1"));
    assert!(!is_listen_host("::1"));

    assert_eq!(
        host_name_of("https://P4.example.com:443/x?a=1#h").as_deref(),
        Some("p4.example.com")
    );
    assert_eq!(host_name_of("p4.example.com.:0443").as_deref(), Some("p4.example.com"));
    assert_eq!(host_name_of("  P4.Example.com  ").as_deref(), Some("p4.example.com"));
    assert_eq!(
        host_name_of("Pi.Example.com:08443").as_deref(),
        Some("pi.example.com:8443")
    );
    assert_eq!(
        host_name_of("http://example.com:80/foo").as_deref(),
        Some("example.com")
    );
    assert_eq!(host_name_of("example.com:80").as_deref(), Some("example.com:80"));

    for invalid in [
        "",
        "   ",
        "a@example.com",
        "user:pass@example.com",
        "example.com:0",
        "example.com:0000",
        "example.com:65536",
        "[::1]",
        "[::1]:8080",
        "bad host.com",
        "bad\thost.com",
        "bad\r\nhost.com",
        "-leading.example.com",
        "trailing-.example.com",
        "double..dot.example.com",
        "example.com..",
        &format!("{}.example.com", "a".repeat(260)),
    ] {
        assert_eq!(host_name_of(invalid), None, "must reject `{invalid}`");
    }

    assert_eq!(public_host_of("localhost"), None);
    assert_eq!(public_host_of("sub.localhost"), None);
    assert_eq!(public_host_of("127.0.0.1"), None);
    assert_eq!(public_host_of("127.0.0.2:8443"), None);
    assert_eq!(public_host_of("0.0.0.0"), None);
    assert_eq!(
        public_host_of("https://Roam.Example.Test:443/").as_deref(),
        Some("roam.example.test")
    );
}

#[test]
fn host_policy_enforces_loopback_public_temp_ttl_revocation_and_cswsh() {
    let mut policy = HostPolicy::new();
    policy.add_public_host("roam.example.test").expect("add public");
    policy
        .add_temp_host("boot.example.test:8443", Some(5_000))
        .expect("add temp");
    assert_eq!(
        policy.public_hosts(),
        &["roam.example.test".to_owned(), "boot.example.test:8443".to_owned()]
    );

    let base_req = |hosts: Vec<&str>| HttpAdmissionRequest {
        host_headers: hosts.into_iter().map(str::to_owned).collect(),
        origin_header: None,
        forwarded_for: None,
        local_is_loopback: true,
        verified_relay: false,
        is_chord_websocket: false,
        local_port: 4000,
    };
    assert!(matches!(
        policy.admit_request(&base_req(vec![])),
        HttpAdmissionDecision::Reject { status: 400, .. }
    ));
    assert!(matches!(
        policy.admit_request(&base_req(vec!["127.0.0.1:4000", "127.0.0.1:4000"])),
        HttpAdmissionDecision::Reject { status: 400, .. }
    ));
    assert!(matches!(
        policy.admit_request(&base_req(vec!["user@127.0.0.1:4000"])),
        HttpAdmissionDecision::Reject { status: 400, .. }
    ));

    let ok_local = policy.admit_request(&base_req(vec!["localhost:4000"]));
    assert!(matches!(
        ok_local,
        HttpAdmissionDecision::Admit(ref o) if o.host == "localhost:4000" && o.origin == "http://localhost:4000"
    ));
    let mut default_port_req = base_req(vec!["localhost"]);
    default_port_req.local_port = 80;
    assert!(matches!(
        policy.admit_request(&default_port_req),
        HttpAdmissionDecision::Admit(ref o) if o.origin == "http://localhost"
    ));
    assert!(matches!(
        policy.admit_request(&base_req(vec!["[::1]:4000"])),
        HttpAdmissionDecision::Admit(ref o) if o.origin == "http://[::1]:4000"
    ));
    assert!(matches!(
        policy.admit_request(&base_req(vec!["localhost:9999"])),
        HttpAdmissionDecision::Reject { status: 403, .. }
    ));

    let mut nonlocal_local = base_req(vec!["localhost:4000"]);
    nonlocal_local.local_is_loopback = false;
    assert!(matches!(
        policy.admit_request(&nonlocal_local),
        HttpAdmissionDecision::Reject { status: 403, .. }
    ));
    let mut forged_xff = base_req(vec!["127.0.0.1:4000"]);
    forged_xff.forwarded_for = Some("127.0.0.1".to_owned());
    assert!(matches!(
        policy.admit_request(&forged_xff),
        HttpAdmissionDecision::Reject { status: 403, .. }
    ));

    let pub_req = HttpAdmissionRequest {
        host_headers: vec!["roam.example.test:443".to_owned()],
        origin_header: Some("https://roam.example.test".to_owned()),
        forwarded_for: Some("203.0.113.10".to_owned()),
        local_is_loopback: false,
        verified_relay: false,
        is_chord_websocket: true,
        local_port: 4000,
    };
    assert!(matches!(
        policy.admit_extended(&pub_req, &[], Some("localhost"), None, false, 1_000),
        HttpAdmissionDecision::Reject { status: 403, .. }
    ));
    assert!(matches!(
        policy.admit_request_at(&pub_req, 1_000),
        HttpAdmissionDecision::Admit(ref o) if o.host == "roam.example.test" && o.origin == "https://roam.example.test"
    ));

    let dup_origins = vec![
        "https://roam.example.test".to_owned(),
        "https://roam.example.test".to_owned(),
    ];
    assert!(matches!(
        policy.admit_extended(&pub_req, &dup_origins, None, None, false, 1_000),
        HttpAdmissionDecision::Reject { status: 403, .. }
    ));
    let mut bad_origin_ws = pub_req.clone();
    bad_origin_ws.origin_header = Some("https://evil.example.test".to_owned());
    assert!(matches!(
        policy.admit_request_at(&bad_origin_ws, 1_000),
        HttpAdmissionDecision::Reject { status: 403, .. }
    ));
    let mut http_origin_ws = pub_req.clone();
    http_origin_ws.origin_header = Some("http://roam.example.test".to_owned());
    assert!(matches!(
        policy.admit_request_at(&http_origin_ws, 1_000),
        HttpAdmissionDecision::Reject { status: 403, .. }
    ));

    let temp_req = HttpAdmissionRequest {
        host_headers: vec!["boot.example.test:8443".to_owned()],
        origin_header: Some("https://boot.example.test:8443".to_owned()),
        forwarded_for: None,
        local_is_loopback: false,
        verified_relay: false,
        is_chord_websocket: true,
        local_port: 4000,
    };
    assert!(matches!(
        policy.admit_request_at(&temp_req, 4_999),
        HttpAdmissionDecision::Admit(_)
    ));
    assert!(matches!(
        policy.admit_request_at(&temp_req, 5_000),
        HttpAdmissionDecision::Reject { status: 403, .. }
    ));

    let links = SignInLinks::new();
    let closed_count = Arc::new(AtomicUsize::new(0));
    let c1 = Arc::clone(&closed_count);
    let _tok = links.record(
        "host:roam.example.test",
        Arc::new(move || {
            c1.fetch_add(1, Ordering::SeqCst);
        }),
    );
    let c2 = Arc::clone(&closed_count);
    let _tok2 = links.record(
        "sign-in-42",
        Arc::new(move || {
            c2.fetch_add(1, Ordering::SeqCst);
        }),
    );
    assert_eq!(links.size(), 2);

    assert_eq!(
        policy.revoke_host("roam.example.test", Some(&links)).as_deref(),
        Some("roam.example.test")
    );
    assert_eq!(closed_count.load(Ordering::SeqCst), 1);
    assert!(matches!(
        policy.admit_request_at(&pub_req, 1_000),
        HttpAdmissionDecision::Reject { status: 403, .. }
    ));

    assert_eq!(policy.revoke_sign_in("sign-in-42", Some(&links)), 1);
    assert_eq!(closed_count.load(Ordering::SeqCst), 2);
    assert_eq!(links.size(), 0);

    let mut cap_policy = HostPolicy::new();
    for i in 0..HOSTS_MAX {
        cap_policy
            .add_public_host(&format!("h{i}.example.test"))
            .expect("within cap");
    }
    assert_eq!(
        cap_policy.add_public_host("overflow.example.test"),
        Err(HostPolicyError::TooManyHosts { max: HOSTS_MAX })
    );
    assert_eq!(
        NormalizedAuthority::parse_http_host("127.0.0.1:4000").map(|a| a.is_loopback),
        Some(true)
    );
}

#[test]
fn base_routes_aliasing_and_route_conflict_detection() {
    let mut routes = BTreeMap::new();
    routes.insert(format!("GET {SIGNED_IN_PATH}"), "signed-in");
    routes.insert("POST /_pi-roam/sign-out".to_owned(), "sign-out");
    routes.insert("GET /v1/ping".to_owned(), "v1-ping");

    let expanded = base_routes(routes);
    assert_eq!(expanded.get(&format!("GET {BASE_PREFIX}signed-in")), Some(&"signed-in"));
    assert_eq!(
        expanded.get(&format!("GET {OLD_BASE_PREFIX}signed-in")),
        Some(&"signed-in")
    );
    assert_eq!(
        expanded.get(&format!("POST {OLD_BASE_PREFIX}sign-out")),
        Some(&"sign-out")
    );
    assert_eq!(expanded.get("GET /v1/ping"), Some(&"v1-ping"));
    assert!(!expanded.contains_key("GET /_p4/v1/ping"));

    let shared = SharedHostPolicy::new(HostPolicy::new(), Arc::new(SignInLinks::new()));
    let router = HttpRouter::new(shared, ChordReactor::new(ReactorConfig::standard()), WsConfig::chord());
    router
        .register_route(
            "plugin.a",
            "GET",
            "/custom",
            Arc::new(|_| RoamHttpResponse::new(200, vec![])),
        )
        .expect("first register");
    let conflict = router
        .register_route(
            "plugin.b",
            "GET",
            "/custom",
            Arc::new(|_| RoamHttpResponse::new(200, vec![])),
        )
        .expect_err("duplicate route must conflict");
    assert_eq!(
        conflict,
        RouteConflictError {
            method: "GET".to_owned(),
            path: "/custom".to_owned(),
            existing_owner: "plugin.a".to_owned(),
            incoming_owner: "plugin.b".to_owned(),
        }
    );
}

#[test]
fn builtin_public_address_facet_change_others_origin_and_max_limit() {
    let store = SqliteFacetStore::open_in_memory().expect("sqlite");
    let fp = BaseBuildFingerprint::new("test-pr15".to_owned(), "1.0.2".to_owned(), BTreeMap::new());
    let mgr = GenerationManager::new(Arc::new(store), fp);
    let builtins: Vec<Arc<dyn roam_plugins::runtime::BuiltInServerRuntimeFacet>> =
        builtin_server_facets().into_iter().map(Arc::from).collect();
    let gen_id = mgr.activate_generation(builtins).expect("activate builtins");

    let caller: PluginId = "pi.control".parse().expect("caller");
    let ctx = CallContext::trusted(CallId(1), caller, gen_id);
    let h_hosts = mgr.resolve("pi.public-address", "hosts").expect("hosts");
    let h_others = mgr.resolve("pi.public-address", "others").expect("others");
    let h_change = mgr.resolve("pi.public-address", "change").expect("change");

    let initial = mgr.invoke(&h_hosts, &ctx, json!({})).expect("initial hosts");
    assert_eq!(initial["hosts"], json!([]));
    assert_eq!(initial["origin"], Value::Null);

    let added = mgr
        .invoke(
            &h_change,
            &ctx,
            json!({ "add": ["alpha.example.test", "beta.example.test:8443", "alpha.example.test"] }),
        )
        .expect("add hosts");
    assert_eq!(added["hosts"], json!(["alpha.example.test", "beta.example.test:8443"]));
    assert_eq!(added["origin"], json!("https://alpha.example.test"));

    let reordered = mgr
        .invoke(
            &h_change,
            &ctx,
            json!({ "remove": ["alpha.example.test"], "add": ["alpha.example.test"] }),
        )
        .expect("remove before add");
    assert_eq!(
        reordered["hosts"],
        json!(["beta.example.test:8443", "alpha.example.test"])
    );
    assert_eq!(reordered["origin"], json!("https://beta.example.test:8443"));

    let others = mgr
        .invoke(
            &h_others,
            &ctx,
            json!({ "router_hosts": ["z.example.test", "alpha.example.test", "a.example.test"] }),
        )
        .expect("others");
    assert_eq!(others["others"], json!(["a.example.test", "z.example.test"]));

    for bad in [
        "UPPER.example.test",
        "roam.example.test:443",
        "localhost",
        "127.0.0.1",
        "user@roam.example.test",
    ] {
        assert!(
            mgr.invoke(&h_change, &ctx, json!({ "add": [bad] })).is_err(),
            "must reject non-canonical `{bad}`"
        );
    }

    let too_many: Vec<String> = (0..=HOSTS_MAX).map(|i| format!("n{i}.example.test")).collect();
    assert!(
        mgr.invoke(&h_change, &ctx, json!({ "add": too_many })).is_err(),
        "must reject > HOSTS_MAX"
    );
}

#[tokio::test]
async fn live_reverse_proxy_serves_pwa_base_routes_and_chord_ws_while_blocking_unadmitted() {
    let (_td, data, state, rt) = make_private_workspace();
    let server = BootedServer::boot(boot_config(
        data,
        state,
        rt,
        "0.0.0.0",
        vec!["proxy.roam.test".to_owned()],
    ))
    .await
    .expect("boot on 0.0.0.0");

    let backend_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), server.port());

    let proxy_listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind proxy");
    let proxy_addr = proxy_listener.local_addr().expect("proxy addr");
    let proxy_task = tokio::spawn(async move {
        while let Ok((mut client, _)) = proxy_listener.accept().await {
            tokio::spawn(async move {
                if let Ok(mut upstream) = TcpStream::connect(backend_addr).await {
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
                }
            });
        }
    });

    let (status, headers, body) = send_raw_http(
        proxy_addr,
        "GET / HTTP/1.1\r\nHost: proxy.roam.test\r\nX-Forwarded-For: 203.0.113.5\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(status, 200);
    let csp = header_val(&headers, "content-security-policy").expect("page csp");
    assert!(csp.contains("manifest-src 'self'"), "csp={csp}");
    assert!(csp.contains("worker-src 'self'"), "csp={csp}");
    let html = std::str::from_utf8(&body).expect("html utf8");
    for tag in INSTALLABLE_HEAD {
        assert!(html.contains(tag), "missing head tag: {tag}");
    }

    let (st, hdrs, _) = send_raw_http(
        proxy_addr,
        "GET /manifest.webmanifest HTTP/1.1\r\nHost: proxy.roam.test\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(header_val(&hdrs, "content-type"), Some("application/manifest+json"));
    assert_eq!(header_val(&hdrs, "cache-control"), Some(A_DAY));
    assert_eq!(header_val(&hdrs, "content-disposition"), Some("inline"));

    let (st, hdrs, sw_body) = send_raw_http(
        proxy_addr,
        "GET /sw.js HTTP/1.1\r\nHost: proxy.roam.test\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(st, 200);
    assert!(!sw_body.is_empty());
    assert_eq!(
        header_val(&hdrs, "content-type"),
        Some("text/javascript; charset=utf-8")
    );
    assert_eq!(header_val(&hdrs, "cache-control"), Some(SW_CACHE_CONTROL));
    assert_eq!(header_val(&hdrs, "service-worker-allowed"), Some(SW_SCOPE_HEADER));
    assert_eq!(header_val(&hdrs, "content-disposition"), Some("attachment"));
    assert_eq!(
        header_val(&hdrs, "content-security-policy"),
        None,
        "/sw.js must NEVER carry a sandbox CSP"
    );

    for (icon_path, expected_mime) in [
        ("/icons/favicon.svg", "image/svg+xml"),
        ("/icons/icon-192.png", "image/png"),
        ("/icons/icon-512.png", "image/png"),
        ("/icons/apple-touch-icon.png", "image/png"),
        ("/apple-touch-icon.png", "image/png"),
        ("/apple-touch-icon-precomposed.png", "image/png"),
    ] {
        let (st, hdrs, bytes) = send_raw_http(
            proxy_addr,
            &format!("GET {icon_path} HTTP/1.1\r\nHost: proxy.roam.test\r\nConnection: close\r\n\r\n"),
        )
        .await;
        assert_eq!(st, 200, "icon {icon_path}");
        assert!(!bytes.is_empty(), "icon {icon_path} empty");
        assert_eq!(header_val(&hdrs, "content-type"), Some(expected_mime));
        assert_eq!(header_val(&hdrs, "cache-control"), Some(A_DAY));
        assert_eq!(header_val(&hdrs, "content-disposition"), Some("inline"));
    }

    for path in ["/_pi-roam/signed-in", "/_p4/signed-in"] {
        let (st, _, body) = send_raw_http(
            proxy_addr,
            &format!("GET {path} HTTP/1.1\r\nHost: proxy.roam.test\r\nConnection: close\r\n\r\n"),
        )
        .await;
        assert_eq!(st, 200, "path {path}");
        assert_eq!(body, b"null");
    }

    for path in ["/", "/manifest.webmanifest", "/sw.js", "/_pi-roam/signed-in"] {
        let (st, _, _) = send_raw_http(
            proxy_addr,
            &format!("GET {path} HTTP/1.1\r\nHost: evil.example.test\r\nConnection: close\r\n\r\n"),
        )
        .await;
        assert_eq!(st, 403, "unlisted host must be rejected on {path}");
    }
    let (st, _, _) = send_raw_http(
        proxy_addr,
        &format!(
            "GET / HTTP/1.1\r\nHost: localhost:{}\r\nX-Forwarded-For: 198.51.100.7\r\nConnection: close\r\n\r\n",
            server.port()
        ),
    )
    .await;
    assert_eq!(st, 403, "forwarded localhost must never be promoted to local");

    let ext_listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("ext bind");
    let ext_addr = ext_listener.local_addr().expect("ext addr");
    let router_ref = Arc::clone(server.router());
    let ext_port = server.port();
    let ext_srv = tokio::spawn(async move {
        let (stream, _) = ext_listener.accept().await.expect("accept");
        let fake_remote = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 9)), 43210);
        let fake_local = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)), ext_port);
        router_ref.handle_connection(stream, fake_remote, fake_local).await;
    });
    let (st, _, _) = send_raw_http(
        ext_addr,
        &format!("GET / HTTP/1.1\r\nHost: localhost:{ext_port}\r\nConnection: close\r\n\r\n"),
    )
    .await;
    ext_srv.await.expect("ext srv join");
    assert_eq!(st, 403, "external peer claiming localhost must be rejected 403");

    let (st, _, _) = send_raw_http(
        proxy_addr,
        "GET / HTTP/1.1\r\nHost: proxy.roam.test\r\nHost: proxy.roam.test\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(st, 400);

    let bad_ws_hs = ClientHandshake::new(None);
    let mut unlisted_ws =
        String::from("GET /chord HTTP/1.1\r\nHost: unlisted.example.test\r\nOrigin: https://unlisted.example.test\r\n");
    for (k, v) in bad_ws_hs.request_headers() {
        unlisted_ws.push_str(&format!("{k}: {v}\r\n"));
    }
    unlisted_ws.push_str("\r\n");
    let (st, _, _) = send_raw_http(proxy_addr, &unlisted_ws).await;
    assert_eq!(st, 403);
    assert_eq!(server.chord_reactor().active_sessions(), 0);

    let mut ws = TcpStream::connect(proxy_addr).await.expect("connect ws");
    let hs = ClientHandshake::new(None);
    let mut upgrade_req = String::from(
        "GET /chord HTTP/1.1\r\nHost: proxy.roam.test\r\nOrigin: https://proxy.roam.test\r\nX-Roam-Sign-In: sid-99\r\n",
    );
    for (k, v) in hs.request_headers() {
        upgrade_req.push_str(&format!("{k}: {v}\r\n"));
    }
    upgrade_req.push_str("\r\n");
    ws.write_all(upgrade_req.as_bytes()).await.expect("write ws upgrade");

    let mut head_buf = Vec::new();
    let mut chunk = [0u8; 1024];
    let head_end = loop {
        let n = ws.read(&mut chunk).await.expect("read ws 101");
        assert!(n > 0);
        head_buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = head_buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
    };
    let (ws_status, ws_hdrs, _) = parse_http_response(&head_buf[..head_end + 4]);
    assert_eq!(ws_status, 101);
    assert!(hs.accepted(ws_status, &|name| header_val(&ws_hdrs, name).map(str::to_owned)));

    let hello = ChordFrame::new(ChordMessage::Hello(HelloPayload {
        protocol: u64::from(PROTOCOL_VERSION),
        incarnation: DEFAULT_INCARNATION.to_owned(),
        calls: Some(64),
    }));
    let hello_wire = encode_message(
        &Message::Binary(encode_frame(&hello).expect("encode hello")),
        Some([1, 2, 3, 4]),
    );
    ws.write_all(&hello_wire).await.expect("send hello");

    let mut decoder = MessageDecoder::client(1024 * 1024);
    let mut got_welcome = false;
    let leftover = head_buf[head_end + 4..].to_vec();
    if !leftover.is_empty() {
        for msg in decoder.push(&leftover).expect("decode leftover") {
            if let Message::Binary(payload) = msg
                && matches!(
                    decode_frame(&payload).expect("decode frame").message,
                    ChordMessage::Hello(_)
                )
            {
                got_welcome = true;
            }
        }
    }
    while !got_welcome {
        let n = ws.read(&mut chunk).await.expect("read welcome");
        assert!(n > 0);
        for msg in decoder.push(&chunk[..n]).expect("decode ws") {
            if let Message::Binary(payload) = msg
                && matches!(
                    decode_frame(&payload).expect("decode frame").message,
                    ChordMessage::Hello(_)
                )
            {
                got_welcome = true;
            }
        }
    }
    assert!(
        got_welcome,
        "expected Chord Welcome frame over reverse-proxied /chord WS"
    );

    assert_eq!(
        server.host_policy().revoke_host("proxy.roam.test").as_deref(),
        Some("proxy.roam.test")
    );
    let (st_after, _, _) = send_raw_http(
        proxy_addr,
        "GET / HTTP/1.1\r\nHost: proxy.roam.test\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(st_after, 403, "revoked host must be blocked immediately");

    let eof_or_close = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        let mut buf = [0u8; 256];
        loop {
            match ws.read(&mut buf).await {
                Ok(0) | Err(_) => return true,
                Ok(n) => {
                    if let Ok(msgs) = decoder.push(&buf[..n])
                        && msgs.iter().any(|m| matches!(m, Message::Close(_, _)))
                    {
                        return true;
                    }
                }
            }
        }
    })
    .await
    .expect("ws close timeout");
    assert!(eof_or_close, "revoked host must close active /chord link");

    proxy_task.abort();
    server.shutdown().await;
}

fn create_test_dist_dir(root: &std::path::Path) -> PathBuf {
    let dist_dir = root.join("dist");
    let assets_dir = dist_dir.join("assets");
    std::fs::create_dir_all(&assets_dir).expect("create assets dir");
    std::fs::write(
        dist_dir.join("index.html"),
        "<!doctype html><html><body><div id=\"root\">dist-shell</div></body></html>",
    )
    .expect("write index.html");
    std::fs::write(assets_dir.join("app-abc123.js"), "console.log('ok');").expect("write asset");
    dist_dir
}

#[tokio::test]
async fn web_dist_base_meta_assets_spa_fallback_and_chord_subprotocol() {
    let (tmp, data, state, rt) = make_private_workspace();
    let dist_dir = create_test_dist_dir(tmp.path());

    let cfg = boot_config(data, state, rt, "127.0.0.1", vec![]);
    let server = BootedServer::boot(cfg).await.expect("boot server");
    server.router().set_web_dist_dir(Some(dist_dir));
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), server.port());

    let (st_base, hdr_base, body_base) = send_raw_http(
        addr,
        &format!(
            "GET /_chord/web/base HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
            server.port()
        ),
    )
    .await;
    assert_eq!(st_base, 200);
    assert_eq!(header_val(&hdr_base, "cache-control"), Some("no-store"));
    let meta: serde_json::Value = serde_json::from_slice(&body_base).expect("json meta");
    assert_eq!(meta["generation"].as_u64(), Some(1));
    assert!(meta["baseHash"].as_str().is_some_and(|s| s.len() == 16));
    assert!(meta["fixtureFingerprint"].as_str().is_some_and(|s| s.len() == 16));

    let (st_metrics, _, body_metrics) = send_raw_http(
        addr,
        &format!(
            "GET /_chord/web/metrics HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
            server.port()
        ),
    )
    .await;
    assert_eq!(st_metrics, 200);
    let metrics: serde_json::Value = serde_json::from_slice(&body_metrics).expect("json metrics");
    assert_eq!(metrics["activeHolds"].as_u64(), Some(0));

    let (st_asset, hdr_asset, body_asset) = send_raw_http(
        addr,
        &format!(
            "GET /assets/app-abc123.js HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
            server.port()
        ),
    )
    .await;
    assert_eq!(st_asset, 200);
    assert_eq!(
        header_val(&hdr_asset, "cache-control"),
        Some("public, max-age=31536000, immutable")
    );
    assert_eq!(body_asset, b"console.log('ok');");

    let (st_trav, _, _) = send_raw_http(
        addr,
        &format!(
            "GET /assets/../index.html HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
            server.port()
        ),
    )
    .await;
    assert_eq!(st_trav, 400, "path traversal under /assets must be rejected");

    let (st_spa, hdr_spa, body_spa) = send_raw_http(
        addr,
        &format!(
            "GET /fixture/alpha HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
            server.port()
        ),
    )
    .await;
    assert_eq!(st_spa, 200);
    assert_eq!(
        header_val(&hdr_spa, "content-security-policy"),
        Some(roam_server::INSTALLABLE_PAGE_CSP)
    );
    assert!(String::from_utf8_lossy(&body_spa).contains("dist-shell"));

    let mut ws = TcpStream::connect(addr).await.expect("connect ws");
    let ws_req = format!(
        "GET /chord HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: http://127.0.0.1:{}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Protocol: pi.chord.v6, secret-token\r\n\r\n",
        server.port(),
        server.port()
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
        "head: {head_str}"
    );
    assert!(
        head_str.contains("Sec-WebSocket-Protocol: pi.chord.v6"),
        "must negotiate pi.chord.v6: {head_str}"
    );
    assert!(
        !head_str.contains("secret-token"),
        "must never echo second token subprotocol"
    );

    drop(ws);
    server.shutdown().await;
}
