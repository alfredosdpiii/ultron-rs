//! PR-22 unit, integration, live real-surface E2E, and performance benchmark tests for
//! external OAuth sign-in attempts (`crates/roam-server/src/oauth/`).

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use roam_core::id::{SecretId, ThingId};
use roam_server::identity::{IdentityStore, PersonRole, SIGN_OUT_PATH, wall_now_ms};
use roam_server::lease::PeerAuthPolicy;
use roam_server::oauth::{
    CallbackOutcome, OAUTH_ATTEMPT_CANCEL_PATH, OAUTH_ATTEMPT_STATUS_PATH, OAUTH_ATTEMPTS_PATH, OAUTH_CALLBACK_PATH,
    OAuthProviderConfig, OAuthReturnRegistry, RedirectAccepts, RedirectAllowlist, ReturnPageOutcome, RoamOAuthError,
    StartAttemptParams, bind_callback_listener, generate_pkce_s256, generate_state_token, parse_strict_query,
    percent_encode, return_page_html, scrub_oauth_code, sha256_bytes, verify_state_hash_ct,
};
use roam_server::origin::{HostPolicy, SharedHostPolicy, SignInLinks};
use roam_server::vault::{FileVaultBackend, SecretVault};
use roam_server::{BootedServer, ListenSpec, ServerBootConfig, ServerPaths};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

struct IssuedCode {
    redirect_uri: String,
    code_challenge: Option<String>,
    provider_id: String,
    seq: u64,
}

#[derive(Clone, Copy)]
enum FixtureMode {
    Grant,
    DenyAtAuthorize,
    DenyScopesAtToken,
}

struct LocalOAuthFixture {
    addr: SocketAddr,
    provider_id: String,
    stop_tx: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl LocalOAuthFixture {
    async fn start(provider_id: &str, mode: FixtureMode) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind fixture");
        let addr = listener.local_addr().expect("fixture addr");
        let (stop_tx, mut stop_rx) = watch::channel(false);
        let codes: Arc<Mutex<HashMap<String, IssuedCode>>> = Arc::new(Mutex::new(HashMap::new()));
        let seq = Arc::new(AtomicU64::new(0));
        let pid = provider_id.to_owned();

        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    changed = stop_rx.changed() => {
                        if changed.is_err() || *stop_rx.borrow() {
                            break;
                        }
                    }
                    accept = listener.accept() => {
                        let Ok((stream, _)) = accept else { break };
                        let codes = Arc::clone(&codes);
                        let seq = Arc::clone(&seq);
                        let pid = pid.clone();
                        tokio::spawn(async move {
                            handle_fixture_conn(stream, codes, seq, pid, mode).await;
                        });
                    }
                }
            }
        });

        Self {
            addr,
            provider_id: provider_id.to_owned(),
            stop_tx,
            task,
        }
    }

    fn provider_config(&self, pkce_required: bool) -> OAuthProviderConfig {
        OAuthProviderConfig {
            provider_id: self.provider_id.clone(),
            authorize_url: format!("http://{}/authorize", self.addr),
            token_url: format!("http://{}/token", self.addr),
            client_id: format!("client-{}", self.provider_id),
            scopes: vec!["read:user".to_owned(), "email".to_owned()],
            pkce_required,
            redirect_accepts: RedirectAccepts::Loopback { path: None },
        }
    }

    async fn shutdown(self) {
        let _ = self.stop_tx.send(true);
        let _ = tokio::time::timeout(Duration::from_millis(250), self.task).await;
    }
}

async fn handle_fixture_conn(
    mut stream: TcpStream,
    codes: Arc<Mutex<HashMap<String, IssuedCode>>>,
    seq: Arc<AtomicU64>,
    provider_id: String,
    mode: FixtureMode,
) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end;
    loop {
        let Ok(n) = stream.read(&mut chunk).await else { return };
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
    }
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let content_len = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())?
        })
        .unwrap_or(0);
    while buf.len() < header_end + content_len {
        let Ok(n) = stream.read(&mut chunk).await else { return };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let first_line = head.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    let (path, query) = target.split_once('?').map_or((target, None), |(p, q)| (p, Some(q)));

    if method == "GET" && path == "/authorize" {
        let params = parse_strict_query(query).unwrap_or_default();
        let redirect_uri = params.get("redirect_uri").cloned().unwrap_or_default();
        let state = params.get("state").cloned().unwrap_or_default();
        let location = match mode {
            FixtureMode::DenyAtAuthorize => {
                format!("{redirect_uri}?error=access_denied&state={}", percent_encode(&state))
            }
            FixtureMode::Grant | FixtureMode::DenyScopesAtToken => {
                let n = seq.fetch_add(1, Ordering::Relaxed) + 1;
                let code = format!("authcode_{provider_id}_{n}");
                if let Ok(mut guard) = codes.lock() {
                    guard.insert(
                        code.clone(),
                        IssuedCode {
                            redirect_uri: redirect_uri.clone(),
                            code_challenge: params.get("code_challenge").cloned(),
                            provider_id: provider_id.clone(),
                            seq: n,
                        },
                    );
                }
                format!(
                    "{redirect_uri}?code={}&state={}",
                    percent_encode(&code),
                    percent_encode(&state)
                )
            }
        };
        let resp =
            format!("HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        let _ = stream.write_all(resp.as_bytes()).await;
        return;
    }

    if method == "POST" && path == "/token" {
        let body_str = String::from_utf8_lossy(&buf[header_end..]).into_owned();
        let params = parse_strict_query(Some(body_str.trim())).unwrap_or_default();
        if matches!(mode, FixtureMode::DenyScopesAtToken) {
            let body = r#"{"error":"invalid_scope"}"#;
            let resp = format!(
                "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            return;
        }
        let code = params.get("code").cloned().unwrap_or_default();
        let redirect_uri = params.get("redirect_uri").cloned().unwrap_or_default();
        let verifier = params.get("code_verifier").cloned();
        let issued = codes.lock().ok().and_then(|mut g| g.remove(&code));
        let Some(issued) = issued else {
            let body = r#"{"error":"invalid_grant"}"#;
            let resp = format!(
                "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            return;
        };
        if issued.redirect_uri != redirect_uri {
            let body = r#"{"error":"redirect_uri_mismatch"}"#;
            let resp = format!(
                "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            return;
        }
        if let Some(expected_challenge) = issued.code_challenge {
            let ok = verifier
                .as_deref()
                .is_some_and(|v| URL_SAFE_NO_PAD.encode(sha256_bytes(v.as_bytes())) == expected_challenge);
            if !ok {
                let body = r#"{"error":"invalid_pkce_verifier"}"#;
                let resp = format!(
                    "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                return;
            }
        }
        let payload = json!({
            "access_token": format!("access_{}_{}", issued.provider_id, issued.seq),
            "refresh_token": format!("refresh_{}_{}", issued.provider_id, issued.seq),
            "token_type": "Bearer",
            "scope": "read:user email",
            "expires_in": 3600,
        })
        .to_string();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        );
        let _ = stream.write_all(resp.as_bytes()).await;
    }
}

struct HttpResp {
    status: u16,
    headers: HashMap<String, String>,
    body: String,
}

async fn send_http(
    addr: SocketAddr,
    method: &str,
    path_and_query: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> HttpResp {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let mut req = format!(
        "{method} {path_and_query} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n",
        addr.port()
    );
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if !body.is_empty() {
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.expect("write head");
    if !body.is_empty() {
        stream.write_all(body).await.expect("write body");
    }
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("read resp");
    let sep = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("http sep");
    let head = String::from_utf8_lossy(&raw[..sep]).into_owned();
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .expect("status");
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    let body = String::from_utf8_lossy(&raw[sep + 4..]).into_owned();
    HttpResp { status, headers, body }
}

async fn follow_authorize_redirect(authorize_url: &str) -> String {
    let rest = authorize_url.strip_prefix("http://").expect("http url");
    let (host_port, path_q) = rest.split_once('/').expect("path");
    let addr: SocketAddr = host_port.parse().expect("fixture sock addr");
    let resp = send_http(addr, "GET", &format!("/{path_q}"), &[], &[]).await;
    assert_eq!(resp.status, 302, "authorize endpoint must redirect");
    resp.headers.get("location").cloned().expect("Location header")
}

fn path_and_query_of(url: &str) -> String {
    let rest = url.strip_prefix("http://").expect("http url");
    let (_, pq) = rest.split_once('/').expect("path");
    format!("/{pq}")
}

fn temp_server_config(name: &str) -> ((TempDir, TempDir), ServerBootConfig) {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let rt_base = ["XDG_RUNTIME_DIR", "ULTRON_TMPDIR"]
        .into_iter()
        .find_map(|k| {
            std::env::var_os(k)
                .map(PathBuf::from)
                .filter(|p| p.is_dir() && p.as_os_str().len() < 48)
        })
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_TARGET_TMPDIR")));
    let rt_tmp = TempDir::new_in(rt_base).expect("runtime tempdir");
    let root = tmp.path().join(name);
    let data_dir = root.join("data");
    let state_dir = root.join("state");
    fs::create_dir_all(&data_dir).expect("data_dir");
    fs::create_dir_all(&state_dir).expect("state_dir");
    let cfg = ServerBootConfig {
        paths: ServerPaths {
            data_dir,
            state_dir,
            runtime_dir: Some(rt_tmp.path().to_path_buf()),
            max_sun_path_bytes: 104,
        },
        listen: ListenSpec::default(),
        no_open: true,
        epoch: Some(1),
        version: "1.0.2-test".to_owned(),
        build: None,
        auth: PeerAuthPolicy::current_user(),
        supervisor_pid: None,
        config: None,
    };
    ((tmp, rt_tmp), cfg)
}

fn make_in_memory_registry() -> (TempDir, Arc<OAuthReturnRegistry>, SharedHostPolicy) {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let data_dir: PathBuf = tmp.path().join("vault");
    fs::create_dir_all(&data_dir).expect("mkdir");
    let backend = Arc::new(FileVaultBackend::new(&data_dir));
    let vault = Arc::new(
        SecretVault::open_in_memory(backend, &ThingId::try_from("vlt_oauth_test").expect("vid")).expect("open vault"),
    );
    let policy = SharedHostPolicy::new(HostPolicy::new(), Arc::new(SignInLinks::new()));
    let reg = OAuthReturnRegistry::new(vault, policy.clone());
    (tmp, reg, policy)
}

#[test]
fn pkce_s256_and_constant_time_state_binding() {
    let pkce = generate_pkce_s256().expect("pkce");
    let expected = URL_SAFE_NO_PAD.encode(sha256_bytes(pkce.verifier.as_bytes()));
    assert_eq!(pkce.challenge, expected);
    assert!(pkce.verifier.len() >= 43);
    let dbg = format!("{pkce:?}");
    assert!(!dbg.contains(&pkce.verifier), "Debug must redact PKCE verifier");

    let (state, hash) = generate_state_token().expect("state");
    assert!(verify_state_hash_ct(&hash, &state));
    assert!(!verify_state_hash_ct(&hash, ""));
    assert!(!verify_state_hash_ct(&hash, &format!("{state}x")));
    assert!(!verify_state_hash_ct(&hash, &state[..state.len() - 1]));
}

#[test]
fn code_redaction_scrubs_urls_queries_and_json() {
    let url = "http://127.0.0.1:4123/_ultron-roam/oauth/callback?code=SECRET_CODE_99&state=st1&code_verifier=VERIF_77";
    let scrubbed = scrub_oauth_code(url);
    assert!(!scrubbed.contains("SECRET_CODE_99"));
    assert!(!scrubbed.contains("VERIF_77"));
    assert!(scrubbed.contains("code=[REDACTED]"));
    assert!(scrubbed.contains("code_verifier=[REDACTED]"));
    assert!(scrubbed.contains("state=st1"));

    let json_err = r#"{"access_token":"AT_XYZ","refresh_token":"RT_ABC","client_secret":"CS_123"}"#;
    let scrubbed_json = scrub_oauth_code(json_err);
    assert!(!scrubbed_json.contains("AT_XYZ"));
    assert!(!scrubbed_json.contains("RT_ABC"));
    assert!(!scrubbed_json.contains("CS_123"));

    let err = RoamOAuthError::ExchangeFailed(format!("failed for {url}"));
    assert!(!err.to_string().contains("SECRET_CODE_99"));

    for outcome in [
        ReturnPageOutcome::Received,
        ReturnPageOutcome::Denied,
        ReturnPageOutcome::Replay,
        ReturnPageOutcome::Expired,
        ReturnPageOutcome::Failed,
    ] {
        let html = return_page_html(outcome);
        assert!(!html.contains("<script"), "return page must contain zero scripts");
        assert!(!html.contains("SECRET_CODE_99"));
    }
}

#[test]
fn redirect_allowlist_and_host_policy_enforcement() {
    let policy = SharedHostPolicy::new(HostPolicy::new(), Arc::new(SignInLinks::new()));
    let allowlist = RedirectAllowlist::new();
    let accepts = RedirectAccepts::Loopback { path: None };

    assert!(
        allowlist
            .validate(
                "http://127.0.0.1:4567/_ultron-roam/oauth/callback",
                &accepts,
                "http://127.0.0.1:4567",
                &policy,
            )
            .is_ok()
    );
    assert!(
        allowlist
            .validate(
                "http://localhost:4567/_ultron-roam/oauth/callback",
                &accepts,
                "http://localhost:4567",
                &policy,
            )
            .is_ok()
    );
    assert!(matches!(
        allowlist.validate(
            "http://127.0.0.1:4567/evil/callback",
            &accepts,
            "http://127.0.0.1:4567",
            &policy,
        ),
        Err(RoamOAuthError::RedirectNotAllowed(_))
    ));
    assert!(matches!(
        allowlist.validate(
            "http://127.0.0.1:9999/_ultron-roam/oauth/callback",
            &accepts,
            "http://127.0.0.1:4567",
            &policy,
        ),
        Err(RoamOAuthError::OriginMismatch { .. })
    ));
    assert!(matches!(
        allowlist.validate(
            "http://example.com/_ultron-roam/oauth/callback",
            &RedirectAccepts::Any,
            "http://example.com",
            &policy,
        ),
        Err(RoamOAuthError::RedirectNotAllowed(_))
    ));
    assert!(matches!(
        allowlist.validate(
            "https://unlisted.example.com/_ultron-roam/oauth/callback",
            &RedirectAccepts::Any,
            "https://unlisted.example.com",
            &policy,
        ),
        Err(RoamOAuthError::RedirectNotAllowed(_))
    ));
    policy.add_public_host("roam.example.com").expect("add public host");
    assert!(
        allowlist
            .validate(
                "https://roam.example.com/_ultron-roam/oauth/callback",
                &RedirectAccepts::Any,
                "https://roam.example.com",
                &policy,
            )
            .is_ok()
    );
}

#[tokio::test]
async fn callback_port_conflict_returns_structured_error() {
    let occupied = bind_callback_listener("127.0.0.1", 0).await.expect("bind free port");
    let port = occupied.local_addr().expect("local addr").port();
    let conflict = bind_callback_listener("127.0.0.1", port).await;
    assert!(
        matches!(conflict, Err(RoamOAuthError::CallbackPortConflict { port: p, .. }) if p == port),
        "expected CallbackPortConflict on occupied port {port}"
    );
    drop(occupied);
}

#[tokio::test]
async fn wrong_origin_timeout_denied_cancel_and_revocation_store_zero_credentials() {
    let (_tmp, reg, policy) = make_in_memory_registry();
    let fixture_ok = LocalOAuthFixture::start("prov-ok", FixtureMode::Grant).await;
    let fixture_deny_scope = LocalOAuthFixture::start("prov-scope", FixtureMode::DenyScopesAtToken).await;
    let fixture_deny_auth = LocalOAuthFixture::start("prov-deny", FixtureMode::DenyAtAuthorize).await;
    reg.register_provider(fixture_ok.provider_config(true)).expect("reg ok");
    reg.register_provider(fixture_deny_scope.provider_config(true))
        .expect("reg scope");
    reg.register_provider(fixture_deny_auth.provider_config(true))
        .expect("reg deny");

    let now = 10_000;
    let origin = "http://127.0.0.1:4321";
    let redirect = format!("{origin}{OAUTH_CALLBACK_PATH}");

    let start = |person: &str, provider: &str, sign_in: &str, ttl: u64, ts: u64| {
        reg.start_attempt(StartAttemptParams {
            person_id: person.to_owned(),
            provider_id: provider.to_owned(),
            sign_in_id: sign_in.to_owned(),
            redirect_uri: redirect.clone(),
            admitted_origin: origin.to_owned(),
            ttl_ms: Some(ttl),
            now_ms: ts,
        })
    };
    let att1 = start("p1", "prov-ok", "s1", 5_000, now).expect("start att1");
    let redir_loc = follow_authorize_redirect(&att1.authorize_url).await;
    let cb_query = redir_loc.split_once('?').map(|(_, q)| q).expect("query");
    let wrong = reg
        .receive_callback("http://127.0.0.1:9999", OAUTH_CALLBACK_PATH, Some(cb_query), now + 10)
        .await;
    assert!(matches!(wrong, CallbackOutcome::Invalid(_)));
    assert_eq!(reg.pending_count(now + 10), 1);

    let cases: Vec<(&str, String, u64)> = vec![
        ("complete", cb_query.to_owned(), now + 20),
        ("replay", cb_query.to_owned(), now + 30),
    ];
    let ok = reg
        .receive_callback(origin, OAUTH_CALLBACK_PATH, Some(&cases[0].1), cases[0].2)
        .await;
    assert!(matches!(ok, CallbackOutcome::Completed(ref snap) if snap.secret_ref_id.is_some()));
    let replay = reg
        .receive_callback(origin, OAUTH_CALLBACK_PATH, Some(&cases[1].1), cases[1].2)
        .await;
    assert!(matches!(replay, CallbackOutcome::Replay { status: 409, .. }));

    let att_exp = start("p1", "prov-ok", "s1", 1_000, now).expect("start exp");
    let exp_q = format!("code=late&state={}", att_exp.state);
    let exp_out = reg
        .receive_callback(origin, OAUTH_CALLBACK_PATH, Some(&exp_q), now + 1_500)
        .await;
    assert!(matches!(exp_out, CallbackOutcome::Expired { .. }));
    assert_eq!(reg.pending_count(now + 1_500), 0);

    let att_scope = start("p2", "prov-scope", "s2", 5_000, now).expect("start scope");
    let loc_scope = follow_authorize_redirect(&att_scope.authorize_url).await;
    let q_scope = loc_scope.split_once('?').map(|(_, q)| q).expect("q");
    let denied = reg
        .receive_callback(origin, OAUTH_CALLBACK_PATH, Some(q_scope), now + 50)
        .await;
    assert!(matches!(denied, CallbackOutcome::Denied(ref snap) if snap.secret_ref_id.is_none()));

    let att_deny = start("p2", "prov-ok", "s2", 5_000, now).expect("start deny");
    let deny_q = format!("error=access_denied&state={}", att_deny.state);
    let denied_cb = reg
        .receive_callback(origin, OAUTH_CALLBACK_PATH, Some(&deny_q), now + 60)
        .await;
    assert!(matches!(denied_cb, CallbackOutcome::Denied(ref snap) if snap.secret_ref_id.is_none()));

    let att_rev = start("p2", "prov-ok", "s2", 5_000, now).expect("start rev");
    assert!(matches!(
        reg.cancel_attempt(&att_rev.attempt_id, "p1", false, now + 70),
        Err(RoamOAuthError::Forbidden(_))
    ));
    let _ = policy.revoke_sign_in("s2");
    let snap_rev = reg
        .get_attempt(&att_rev.attempt_id, "p2", false, now + 80)
        .expect("get");
    assert_eq!(snap_rev.status, "cancelled");
    assert!(snap_rev.secret_ref_id.is_none());
    let rev_q = format!("code=after_revoke&state={}", att_rev.state);
    let late_rev = reg
        .receive_callback(origin, OAUTH_CALLBACK_PATH, Some(&rev_q), now + 90)
        .await;
    assert!(matches!(late_rev, CallbackOutcome::Replay { status: 409, .. }));
    assert!(matches!(
        start("p2", "prov-ok", "s2", 5_000, now + 100),
        Err(RoamOAuthError::SignInRevoked(_))
    ));

    fixture_ok.shutdown().await;
    fixture_deny_scope.shutdown().await;
    fixture_deny_auth.shutdown().await;
}

#[tokio::test]
async fn live_real_surface_concurrent_reverse_order_replay_and_cancel() {
    let (_tmp, cfg) = temp_server_config("oauth-live-e2e");
    let server = BootedServer::boot(cfg).await.expect("boot server");
    let addr: SocketAddr = format!("127.0.0.1:{}", server.port()).parse().expect("addr");

    let fixture_a = LocalOAuthFixture::start("provider-alpha", FixtureMode::Grant).await;
    let fixture_b = LocalOAuthFixture::start("provider-beta", FixtureMode::Grant).await;
    server
        .oauth()
        .register_provider(fixture_a.provider_config(true))
        .expect("reg alpha");
    server
        .oauth()
        .register_provider(fixture_b.provider_config(true))
        .expect("reg beta");

    let now = wall_now_ms();
    let (_link_id, owner_tok, _exp) = server.identity().mint_owner_link(now).expect("owner link");
    let owner_sign_in = server
        .identity()
        .redeem_owner_link(&owner_tok, "Browser A", now)
        .expect("redeem owner");
    let member = server
        .identity()
        .create_person("Bob", PersonRole::Member, now)
        .expect("create member");
    let member_sign_in = server
        .identity()
        .issue_sign_in(&member.person_id, "Browser B", "browser", None, now)
        .expect("issue member sign-in");

    let auth_a = format!("Bearer {}", owner_sign_in.token);
    let auth_b = format!("Bearer {}", member_sign_in.token);

    let start_a_resp = send_http(
        addr,
        "POST",
        OAUTH_ATTEMPTS_PATH,
        &[("Authorization", &auth_a), ("Content-Type", "application/json")],
        br#"{"providerId":"provider-alpha"}"#,
    )
    .await;
    assert_eq!(start_a_resp.status, 200);
    let start_a: Value = serde_json::from_str(&start_a_resp.body).expect("json a");
    let attempt_a = start_a["attemptId"].as_str().expect("att a").to_owned();
    let url_a = start_a["authorizeUrl"].as_str().expect("url a").to_owned();

    let start_b_resp = send_http(
        addr,
        "POST",
        OAUTH_ATTEMPTS_PATH,
        &[("Authorization", &auth_b), ("Content-Type", "application/json")],
        format!(
            r#"{{"providerId":"provider-beta","redirectUri":"http://127.0.0.1:{}/_ultron-roam/oauth/callback"}}"#,
            server.port()
        )
        .as_bytes(),
    )
    .await;
    assert_eq!(start_b_resp.status, 200);
    let start_b: Value = serde_json::from_str(&start_b_resp.body).expect("json b");
    let attempt_b = start_b["attemptId"].as_str().expect("att b").to_owned();
    let url_b = start_b["authorizeUrl"].as_str().expect("url b").to_owned();

    let start_c_resp = send_http(
        addr,
        "POST",
        OAUTH_ATTEMPTS_PATH,
        &[("Authorization", &auth_a), ("Content-Type", "application/json")],
        br#"{"providerId":"provider-alpha"}"#,
    )
    .await;
    assert_eq!(start_c_resp.status, 200);
    let start_c: Value = serde_json::from_str(&start_c_resp.body).expect("json c");
    let attempt_c = start_c["attemptId"].as_str().expect("att c").to_owned();

    let mut watch_a = server
        .oauth()
        .subscribe_attempt(
            &attempt_a,
            &owner_sign_in.session.person_id,
            &owner_sign_in.session.sign_in_id,
        )
        .expect("sub a");
    let mut watch_b = server
        .oauth()
        .subscribe_attempt(
            &attempt_b,
            &member_sign_in.session.person_id,
            &member_sign_in.session.sign_in_id,
        )
        .expect("sub b");

    let cb_loc_a = follow_authorize_redirect(&url_a).await;
    let cb_loc_b = follow_authorize_redirect(&url_b).await;

    let head_a = send_http(addr, "HEAD", &path_and_query_of(&cb_loc_a), &[], &[]).await;
    assert_eq!(head_a.status, 400);

    let resp_b = send_http(addr, "GET", &path_and_query_of(&cb_loc_b), &[], &[]).await;
    assert_eq!(resp_b.status, 200);
    assert_eq!(
        resp_b.headers.get("cache-control").map(String::as_str),
        Some("no-store")
    );
    assert_eq!(
        resp_b.headers.get("referrer-policy").map(String::as_str),
        Some("no-referrer")
    );
    assert!(
        resp_b
            .headers
            .get("content-security-policy")
            .is_some_and(|c| c.contains("sandbox"))
    );
    assert!(!resp_b.body.contains("authcode_"));
    watch_b.changed().await.expect("watch b woke");
    assert!(watch_a.borrow().is_none(), "finishing B must not wake A");

    let resp_a = send_http(addr, "GET", &path_and_query_of(&cb_loc_a), &[], &[]).await;
    assert_eq!(resp_a.status, 200);
    assert!(!resp_a.body.contains("authcode_"));
    watch_a.changed().await.expect("watch a woke");

    let replay_a = send_http(addr, "GET", &path_and_query_of(&cb_loc_a), &[], &[]).await;
    assert_eq!(replay_a.status, 409);
    assert!(replay_a.body.contains("already used"));
    assert!(!replay_a.body.contains("authcode_"));

    let cancel_c = send_http(
        addr,
        "POST",
        OAUTH_ATTEMPT_CANCEL_PATH,
        &[("Authorization", &auth_a), ("Content-Type", "application/json")],
        format!(r#"{{"attemptId":"{attempt_c}"}}"#).as_bytes(),
    )
    .await;
    assert_eq!(cancel_c.status, 200);
    let cancel_c_json: Value = serde_json::from_str(&cancel_c.body).expect("cancel json");
    assert_eq!(cancel_c_json["status"], "cancelled");

    let status_a = send_http(
        addr,
        "GET",
        &format!("{OAUTH_ATTEMPT_STATUS_PATH}?attemptId={attempt_a}"),
        &[("Authorization", &auth_a)],
        &[],
    )
    .await;
    assert_eq!(status_a.status, 200);
    assert!(!status_a.body.contains("access_provider-alpha"));
    let snap_a: Value = serde_json::from_str(&status_a.body).expect("snap a");
    let ref_a = snap_a["secretRefId"].as_str().expect("ref a");
    let thing_a = snap_a["credentialThingId"].as_str().expect("thing a");

    let status_b = send_http(
        addr,
        "GET",
        &format!("{OAUTH_ATTEMPT_STATUS_PATH}?attemptId={attempt_b}"),
        &[("Authorization", &auth_b)],
        &[],
    )
    .await;
    assert_eq!(status_b.status, 200);
    assert!(!status_b.body.contains("access_provider-beta"));
    let snap_b: Value = serde_json::from_str(&status_b.body).expect("snap b");
    let ref_b = snap_b["secretRefId"].as_str().expect("ref b");
    let thing_b = snap_b["credentialThingId"].as_str().expect("thing b");
    assert_ne!(ref_a, ref_b);

    let lease_a = server
        .vault()
        .lease(
            &ThingId::try_from(thing_a).expect("thg a"),
            &SecretId::try_from(ref_a).expect("sec a"),
        )
        .expect("lease a");
    let cred_a: Value = serde_json::from_slice(lease_a.expose()).expect("cred a");
    assert_eq!(cred_a["provider_id"], "provider-alpha");
    assert!(
        cred_a["access_token"]
            .as_str()
            .is_some_and(|t| t.starts_with("access_provider-alpha_"))
    );

    let lease_b = server
        .vault()
        .lease(
            &ThingId::try_from(thing_b).expect("thg b"),
            &SecretId::try_from(ref_b).expect("sec b"),
        )
        .expect("lease b");
    let cred_b: Value = serde_json::from_slice(lease_b.expose()).expect("cred b");
    assert_eq!(cred_b["provider_id"], "provider-beta");
    assert!(
        cred_b["access_token"]
            .as_str()
            .is_some_and(|t| t.starts_with("access_provider-beta_"))
    );

    let start_d = send_http(
        addr,
        "POST",
        OAUTH_ATTEMPTS_PATH,
        &[("Authorization", &auth_b), ("Content-Type", "application/json")],
        br#"{"providerId":"provider-beta"}"#,
    )
    .await;
    assert_eq!(start_d.status, 200);
    let sign_out = send_http(addr, "POST", SIGN_OUT_PATH, &[("Authorization", &auth_b)], &[]).await;
    assert_eq!(sign_out.status, 204);
    assert_eq!(server.oauth().pending_count(wall_now_ms()), 0);

    fixture_a.shutdown().await;
    fixture_b.shutdown().await;
    server.shutdown().await;
}

#[tokio::test]
async fn oauth_callback_perf_benchmark_p95_under_500ms() {
    let (_tmp, cfg) = temp_server_config("oauth-perf-bench");
    let server = BootedServer::boot(cfg).await.expect("boot server");
    let addr: SocketAddr = format!("127.0.0.1:{}", server.port()).parse().expect("addr");
    let fixture = LocalOAuthFixture::start("bench-provider", FixtureMode::Grant).await;
    server
        .oauth()
        .register_provider(fixture.provider_config(true))
        .expect("reg bench");

    let now = wall_now_ms();
    let (_link_id, owner_tok, _exp) = server.identity().mint_owner_link(now).expect("owner link");
    let sign_in = server
        .identity()
        .redeem_owner_link(&owner_tok, "Bench Browser", now)
        .expect("redeem");
    let auth = format!("Bearer {}", sign_in.token);

    let samples: usize = 60;
    let mut latencies_ms = Vec::with_capacity(samples);
    for _ in 0..samples {
        let start_resp = send_http(
            addr,
            "POST",
            OAUTH_ATTEMPTS_PATH,
            &[("Authorization", &auth), ("Content-Type", "application/json")],
            br#"{"providerId":"bench-provider"}"#,
        )
        .await;
        assert_eq!(start_resp.status, 200);
        let started: Value = serde_json::from_str(&start_resp.body).expect("started");
        let authorize_url = started["authorizeUrl"].as_str().expect("auth url");
        let cb_location = follow_authorize_redirect(authorize_url).await;
        let cb_pq = path_and_query_of(&cb_location);

        let t0 = Instant::now();
        let cb_resp = send_http(addr, "GET", &cb_pq, &[], &[]).await;
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(cb_resp.status, 200);
        latencies_ms.push(elapsed_ms);
    }

    latencies_ms.sort_by(f64::total_cmp);
    let p50 = latencies_ms[samples / 2];
    let p95 = latencies_ms[(samples * 95) / 100];
    let p99 = latencies_ms[(samples * 99) / 100];
    let max_ms = latencies_ms[samples - 1];
    let report = json!({
        "benchmark": "pr22_oauth_callback_to_completion",
        "samples": samples,
        "p50_ms": (p50 * 1000.0).round() / 1000.0,
        "p95_ms": (p95 * 1000.0).round() / 1000.0,
        "p99_ms": (p99 * 1000.0).round() / 1000.0,
        "max_ms": (max_ms * 1000.0).round() / 1000.0,
        "cap_p95_ms": 500.0,
    });
    println!("OAUTH_PERF_METRICS {report}");
    assert!(
        p95 <= 500.0,
        "OAuth callback-to-completion p95 {p95:.3} ms exceeded 500.0 ms cap"
    );

    fixture.shutdown().await;
    server.shutdown().await;
}

#[test]
fn identity_store_sanity_check_smoke() {
    let store = IdentityStore::open_in_memory().expect("open identity");
    assert_eq!(store.active_sign_in_count().expect("count"), 0);
}
