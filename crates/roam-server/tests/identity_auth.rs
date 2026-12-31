//! Integration tests for PR-20: token-only `AuthSession`, owner link + invite redemption races,
//! 400-day idle expiry, 60s/1h/24h URL tokens, live person rename/role downgrade, non-owner mint
//! denial, zero-cookie invariant, WS `pi.token.<token>` non-echo & sign-in-scoped closure,
//! cross-origin refusal, and referrer/history/log scrubbing.

use roam_server::boot::{BootedServer, ListenSpec, ServerBootConfig, ServerPaths};
use roam_server::identity::{
    IdentityError, IdentityStore, InviteScope, OWNER_LINK_TTL_MS, PersonRole, SIGN_IN_IDLE_MS, URL_TOKEN_DAY_MS,
    URL_TOKEN_HOUR_MS, URL_TOKEN_ONCE_MS, UrlTokenLasts, scrub_secret_tokens, scrub_url_for_history,
};
use roam_server::lease::PeerAuthPolicy;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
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

fn make_boot_config() -> (TempDir, ServerBootConfig) {
    let td = TempDir::new_in(short_tmp_base()).expect("tempdir");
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
            public_hosts: Vec::new(),
        },
        version: "1.0.2-test".to_owned(),
        build: Some("test-pr20".to_owned()),
        epoch: Some(1),
        supervisor_pid: None,
        no_open: true,
        auth: PeerAuthPolicy::current_user(),
        config: None,
    };
    (td, cfg)
}

async fn send_http(
    port: u16,
    method: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
    body: Option<&str>,
) -> (u16, Vec<(String, String)>, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    let body_bytes = body.map_or(&[][..], str::as_bytes);
    let mut raw = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body_bytes.len()
    );
    for (k, v) in extra_headers {
        raw.push_str(&format!("{k}: {v}\r\n"));
    }
    raw.push_str("\r\n");
    stream.write_all(raw.as_bytes()).await.expect("write headers");
    if !body_bytes.is_empty() {
        stream.write_all(body_bytes).await.expect("write body");
    }
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read response");
    let text = String::from_utf8_lossy(&buf).into_owned();
    let (head, resp_body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let mut lines = head.lines();
    let status_line = lines.next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let headers = lines
        .filter_map(|line| {
            line.split_once(':')
                .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        })
        .collect();
    (status, headers, resp_body.to_owned())
}

async fn connect_ws_raw(port: u16, origin: &str, protocols: &str) -> (u16, Vec<(String, String)>, TcpStream) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.expect("connect ws");
    let req = format!(
        "GET /chord HTTP/1.1\r\n\
         Host: 127.0.0.1:{port}\r\n\
         Origin: {origin}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Protocol: {protocols}\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await.expect("write ws upgrade");
    let mut buf = vec![0u8; 4096];
    let n = stream.read(&mut buf).await.expect("read ws response");
    let head = String::from_utf8_lossy(&buf[..n]).into_owned();
    let head_only = head.split("\r\n\r\n").next().unwrap_or(&head);
    let mut lines = head_only.lines();
    let status = lines
        .next()
        .unwrap_or("")
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let headers = lines
        .filter_map(|line| {
            line.split_once(':')
                .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        })
        .collect();
    (status, headers, stream)
}

#[test]
fn idle_and_url_token_lifetimes_match_upstream_spec() {
    let store = IdentityStore::open_in_memory().expect("store");
    let owner = store.owner().expect("owner");
    let t0 = 1_700_000_000_000u64;

    let issued = store
        .issue_sign_in(&owner.person_id, "browser", "browser", None, t0)
        .expect("issue");

    let rec = store
        .get_sign_in_record(&issued.session.sign_in_id)
        .expect("get")
        .expect("present");
    assert_ne!(rec.token_sha256, issued.token);
    assert_eq!(rec.token_sha256.len(), 64);

    assert!(
        store
            .authenticate_bearer(&issued.token, None, t0 + SIGN_IN_IDLE_MS - 1)
            .is_ok()
    );
    let fresh = store
        .issue_sign_in(&owner.person_id, "idle-check", "browser", None, t0)
        .expect("fresh");
    assert_eq!(
        store.authenticate_bearer(&fresh.token, None, t0 + SIGN_IN_IDLE_MS),
        Err(IdentityError::Expired)
    );

    let (once_tok, _) = store
        .issue_url_token(&issued.session.sign_in_id, UrlTokenLasts::Once, t0)
        .expect("once");
    assert!(
        store
            .authenticate_url_token(&once_tok, t0 + URL_TOKEN_ONCE_MS - 1)
            .is_ok()
    );
    assert_eq!(
        store.authenticate_url_token(&once_tok, t0 + URL_TOKEN_ONCE_MS - 1),
        Err(IdentityError::InviteAlreadySpent)
    );

    let (expired_once, _) = store
        .issue_url_token(&issued.session.sign_in_id, UrlTokenLasts::Once, t0)
        .expect("once2");
    assert_eq!(
        store.authenticate_url_token(&expired_once, t0 + URL_TOKEN_ONCE_MS),
        Err(IdentityError::Expired)
    );

    let (hour_tok, _) = store
        .issue_url_token(&issued.session.sign_in_id, UrlTokenLasts::Hour, t0)
        .expect("hour");
    assert!(store.authenticate_url_token(&hour_tok, t0 + 1_000).is_ok());
    assert!(
        store
            .authenticate_url_token(&hour_tok, t0 + URL_TOKEN_HOUR_MS - 1)
            .is_ok()
    );
    assert_eq!(
        store.authenticate_url_token(&hour_tok, t0 + URL_TOKEN_HOUR_MS),
        Err(IdentityError::Expired)
    );

    let (day_tok, _) = store
        .issue_url_token(&issued.session.sign_in_id, UrlTokenLasts::Day, t0)
        .expect("day");
    assert!(
        store
            .authenticate_url_token(&day_tok, t0 + URL_TOKEN_DAY_MS - 1)
            .is_ok()
    );
    assert_eq!(
        store.authenticate_url_token(&day_tok, t0 + URL_TOKEN_DAY_MS),
        Err(IdentityError::Expired)
    );

    let (_, owner_link_tok, _) = store.mint_owner_link(t0).expect("owner link");
    assert_eq!(
        store.redeem_owner_link(&owner_link_tok, "late", t0 + OWNER_LINK_TTL_MS),
        Err(IdentityError::Expired)
    );
}

#[test]
fn live_person_binding_rename_role_downgrade_and_non_owner_mint_denial() {
    let store = IdentityStore::open_in_memory().expect("store");
    let t0 = 1_700_000_000_000u64;
    let owner = store.owner().expect("owner");
    let owner_sign_in = store
        .issue_sign_in(&owner.person_id, "owner-dev", "browser", None, t0)
        .expect("owner sign in");

    let invite = store
        .mint_invite(&owner_sign_in.session, InviteScope::Owner, 1, None, t0)
        .expect("mint owner-scoped invite");
    let joined = store
        .redeem_invite(&invite.token, Some("Alice"), "alice-browser", t0 + 10, None)
        .expect("redeem");
    assert_eq!(joined.session.person_name, "Alice");
    assert_eq!(joined.session.role, PersonRole::Owner);

    store
        .rename_person(&joined.session.person_id, "Alice Renamed", t0 + 20)
        .expect("rename");
    store
        .set_person_role(&joined.session.person_id, PersonRole::Viewer, t0 + 25)
        .expect("downgrade");

    let live = store
        .authenticate_bearer(&joined.token, None, t0 + 30)
        .expect("live auth");
    assert_eq!(live.person_name, "Alice Renamed");
    assert_eq!(live.role, PersonRole::Viewer);

    assert!(matches!(
        store.mint_invite(&joined.session, InviteScope::Member, 1, None, t0 + 40),
        Err(IdentityError::AccessDenied(_))
    ));
}

#[test]
fn referrer_history_and_log_scrubbing_strip_all_token_forms() {
    let secret = "superSecretTokenValue_1234567890abcdef";
    let hist = scrub_url_for_history(&format!(
        "http://127.0.0.1:4123/_ultron-roam/redeem?foo=1&token={secret}#token={secret}"
    ));
    assert!(!hist.contains(secret));
    assert!(hist.contains("foo=1"));

    let hist_q = scrub_url_for_history(&format!(
        "http://127.0.0.1:4123/file?ultron-roam-token={secret}&range=1"
    ));
    assert!(!hist_q.contains(secret));
    assert!(hist_q.contains("range=1"));

    let log_line = format!(
        "GET /_ultron-roam/redeem#token={secret} Authorization: Bearer {secret} Sec-WebSocket-Protocol: pi.chord.v6, pi.token.{secret}"
    );
    let scrubbed = scrub_secret_tokens(&log_line);
    assert!(!scrubbed.contains(secret));
    assert!(scrubbed.contains("[REDACTED]"));
}

#[tokio::test]
async fn concurrent_one_use_invite_redemption_race_admits_strictly_one() {
    let (_td, cfg) = make_boot_config();
    let server = BootedServer::boot(cfg).await.expect("boot");
    let port = server.port();
    let origin = format!("http://127.0.0.1:{port}");

    let (_, owner_link_tok, _) = server
        .identity()
        .mint_owner_link(roam_server::identity::wall_now_ms())
        .expect("owner link");
    let (st, hdrs, body) = send_http(
        port,
        "POST",
        "/_ultron-roam/redeem",
        &[("Origin", &origin), ("Content-Type", "application/json")],
        Some(&json!({ "token": owner_link_tok }).to_string()),
    )
    .await;
    assert_eq!(st, 200);
    assert!(hdrs.iter().all(|(k, _)| k != "set-cookie"), "zero Set-Cookie allowed");
    let owner_auth: Value = serde_json::from_str(&body).expect("json");
    let owner_bearer = owner_auth["token"].as_str().expect("bearer").to_owned();

    let (st_inv, hdrs_inv, body_inv) = send_http(
        port,
        "POST",
        "/_ultron-roam/invites",
        &[
            ("Origin", &origin),
            ("Authorization", &format!("Bearer {owner_bearer}")),
            ("Content-Type", "application/json"),
        ],
        Some(&json!({ "grantedScope": "member", "maxUses": 1 }).to_string()),
    )
    .await;
    assert_eq!(st_inv, 200);
    assert!(hdrs_inv.iter().all(|(k, _)| k != "set-cookie"));
    let inv_json: Value = serde_json::from_str(&body_inv).expect("inv json");
    let inv_token = Arc::new(inv_json["token"].as_str().expect("inv token").to_owned());

    let mut handles = Vec::new();
    for i in 0..12 {
        let tok = Arc::clone(&inv_token);
        let orig = origin.clone();
        handles.push(tokio::spawn(async move {
            send_http(
                port,
                "POST",
                "/_ultron-roam/redeem",
                &[("Origin", &orig), ("Content-Type", "application/json")],
                Some(&json!({ "token": *tok, "name": format!("Racer-{i}") }).to_string()),
            )
            .await
        }));
    }
    let mut wins = 0usize;
    let mut conflicts = 0usize;
    for h in handles {
        let (code, hdrs, _) = h.await.expect("join");
        assert!(hdrs.iter().all(|(k, _)| k != "set-cookie"));
        match code {
            200 => wins += 1,
            409 | 410 => conflicts += 1,
            other => panic!("unexpected race status {other}"),
        }
    }
    assert_eq!(wins, 1, "strictly ONE concurrent redemption must win");
    assert_eq!(conflicts, 11, "all other 11 racers must be refused with 409/410");

    server.shutdown().await;
}

#[tokio::test]
async fn ws_subprotocol_never_echoes_token_cross_origin_refused_and_revoke_is_device_scoped() {
    let (_td, cfg) = make_boot_config();
    let server = BootedServer::boot(cfg).await.expect("boot");
    let port = server.port();
    let origin = format!("http://127.0.0.1:{port}");
    let evil_origin = "http://evil.example.com";

    let (_, owner_link_tok, _) = server
        .identity()
        .mint_owner_link(roam_server::identity::wall_now_ms())
        .expect("owner link");
    let (st1, _, body1) = send_http(
        port,
        "POST",
        "/_ultron-roam/redeem",
        &[("Origin", &origin), ("Content-Type", "application/json")],
        Some(&json!({ "token": owner_link_tok }).to_string()),
    )
    .await;
    assert_eq!(st1, 200);
    let d1: Value = serde_json::from_str(&body1).expect("d1");
    let d1_token = d1["token"].as_str().expect("d1 token").to_owned();

    let (st_inv, _, body_inv) = send_http(
        port,
        "POST",
        "/_ultron-roam/invites",
        &[
            ("Origin", &origin),
            ("Authorization", &format!("Bearer {d1_token}")),
            ("Content-Type", "application/json"),
        ],
        Some(&json!({ "grantedScope": "member", "maxUses": 1 }).to_string()),
    )
    .await;
    assert_eq!(st_inv, 200);
    let inv_tok = serde_json::from_str::<Value>(&body_inv).expect("inv")["token"]
        .as_str()
        .expect("tok")
        .to_owned();

    let (st2, _, body2) = send_http(
        port,
        "POST",
        "/_ultron-roam/redeem",
        &[("Origin", &origin), ("Content-Type", "application/json")],
        Some(&json!({ "token": inv_tok, "name": "Device2" }).to_string()),
    )
    .await;
    assert_eq!(st2, 200);
    let d2: Value = serde_json::from_str(&body2).expect("d2");
    let d2_token = d2["token"].as_str().expect("d2 token").to_owned();
    let d2_sign_in_id = d2["signInId"].as_str().expect("d2 sid").to_owned();

    let (st_evil, _, _) = send_http(
        port,
        "POST",
        "/_ultron-roam/invites",
        &[
            ("Origin", evil_origin),
            ("Authorization", &format!("Bearer {d1_token}")),
            ("Content-Type", "application/json"),
        ],
        Some("{}"),
    )
    .await;
    assert_eq!(st_evil, 403, "cross-origin POST must be rejected");

    let (ws_evil, _, _) = connect_ws_raw(port, evil_origin, &format!("pi.chord.v6, pi.token.{d1_token}")).await;
    assert_eq!(ws_evil, 403, "cross-origin WS upgrade must be rejected");

    let (st_non_owner, _, _) = send_http(
        port,
        "POST",
        "/_ultron-roam/invites",
        &[
            ("Origin", &origin),
            ("Authorization", &format!("Bearer {d2_token}")),
            ("Content-Type", "application/json"),
        ],
        Some("{}"),
    )
    .await;
    assert_eq!(st_non_owner, 403);

    let (ws1_status, ws1_hdrs, mut ws1_stream) =
        connect_ws_raw(port, &origin, &format!("pi.chord.v6, pi.token.{d1_token}")).await;
    assert_eq!(ws1_status, 101);
    let proto1 = ws1_hdrs
        .iter()
        .find(|(k, _)| k == "sec-websocket-protocol")
        .map_or("", |(_, v)| v.as_str());
    assert_eq!(proto1, "pi.chord.v6", "server must answer ONLY pi.chord.v6");
    assert!(
        !proto1.contains(&d1_token),
        "token must NEVER be echoed in WS subprotocol"
    );

    let (ws2_status, ws2_hdrs, mut ws2_stream) =
        connect_ws_raw(port, &origin, &format!("pi.chord.v6, pi.token.{d2_token}")).await;
    assert_eq!(ws2_status, 101);
    assert!(ws2_hdrs.iter().all(|(k, _)| k != "set-cookie"));

    let (st_rev, rev_hdrs, _) = send_http(
        port,
        "POST",
        "/_ultron-roam/sign-out",
        &[
            ("Origin", &origin),
            ("Authorization", &format!("Bearer {d1_token}")),
            ("Content-Type", "application/json"),
        ],
        Some(&json!({ "signInId": d2_sign_in_id }).to_string()),
    )
    .await;
    assert_eq!(st_rev, 204);
    assert!(rev_hdrs.iter().all(|(k, _)| k != "set-cookie"));

    let mut tmp = [0u8; 64];
    let d2_closed = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            match ws2_stream.read(&mut tmp).await {
                Ok(0) | Err(_) => break true,
                Ok(_) => continue,
            }
        }
    })
    .await
    .unwrap_or(false);
    assert!(d2_closed, "revoked device WS link must close immediately");

    let (ws2_retry, _, _) = connect_ws_raw(port, &origin, &format!("pi.chord.v6, pi.token.{d2_token}")).await;
    assert_eq!(ws2_retry, 401, "revoked token must be rejected on WS reconnect");

    let (st_d2_chk, _, body_d2_chk) = send_http(
        port,
        "GET",
        "/_ultron-roam/signed-in",
        &[("Authorization", &format!("Bearer {d2_token}"))],
        None,
    )
    .await;
    assert_eq!(st_d2_chk, 200);
    assert_eq!(body_d2_chk.trim(), "null");

    let d1_still_open = tokio::time::timeout(std::time::Duration::from_millis(120), ws1_stream.read(&mut tmp))
        .await
        .is_err();
    assert!(d1_still_open, "Device 1 WS must remain open when Device 2 is revoked");

    let (st_d1_chk, _, body_d1_chk) = send_http(
        port,
        "GET",
        "/_ultron-roam/signed-in",
        &[("Authorization", &format!("Bearer {d1_token}"))],
        None,
    )
    .await;
    assert_eq!(st_d1_chk, 200);
    let d1_live: Value = serde_json::from_str(&body_d1_chk).expect("d1 live");
    assert_eq!(d1_live["role"], "owner");

    drop(ws1_stream);
    server.shutdown().await;
}
