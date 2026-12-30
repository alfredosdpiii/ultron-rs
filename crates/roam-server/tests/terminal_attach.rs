fn short_tmp_base() -> std::path::PathBuf {
    for var in ["XDG_RUNTIME_DIR", "ULTRON_TMPDIR"] {
        if let Some(val) = std::env::var_os(var) {
            let path = std::path::PathBuf::from(val);
            if path.is_dir() && path.as_os_str().len() < 48 {
                return path;
            }
        }
    }
    std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
}

use roam_core::id::MachineId;
use roam_core::machine::ProtectedPaths;
use roam_server::boot::{BootedServer, ListenSpec, ServerBootConfig, ServerPaths};
use roam_server::identity::wall_now_ms;
use roam_server::lease::PeerAuthPolicy;
use roam_server::machine::ssh::{DisposableSshTransport, SshHost, SshMachineManager};
use roam_server::terminal_attach::{
    OpenTerminalRequest, OutputRateLimiter, ScrollbackRing, TERMINALS_COMPAT_LIST_PATH, TERMINALS_LIST_PATH,
    TERMINALS_WS_PATH, TERMINALS_WS_SUBPROTOCOL, TerminalError, TerminalManager, TerminalState, Utf8ChunkDecoder,
    dispatch_terminal_tool, register_terminal_tools, sanitize_terminal_output,
};
use roam_server::things_admin::ShareRole;
use roam_server::turn::{
    DefaultToolAuthorizer, SessionAccessContext, ThingToolRegistry, ToolCallRequest, ToolDispatcher,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use websocket::{Message, MessageDecoder, encode_message};

async fn raw_http_request(
    port: u16,
    method: &str,
    path: &str,
    bearer: Option<&str>,
    body: Option<&str>,
) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.expect("connect loopback");
    let body_bytes = body.unwrap_or("");
    let auth_header = bearer.map_or_default(|t| format!("Authorization: Bearer {t}\r\n"));
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\n{auth_header}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_bytes}",
        body_bytes.len()
    );
    stream.write_all(req.as_bytes()).await.expect("write http request");
    let mut resp = Vec::new();
    stream.read_to_end(&mut resp).await.expect("read http response");
    let text = String::from_utf8_lossy(&resp).into_owned();
    let status = text
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let body_part = text.split("\r\n\r\n").nth(1).unwrap_or("").to_owned();
    (status, body_part)
}

async fn wait_until<F>(timeout: Duration, mut pred: F) -> bool
where
    F: FnMut() -> bool,
{
    let deadline = tokio::time::Instant::now() + timeout;
    let mut ticker = tokio::time::interval(Duration::from_millis(15));
    loop {
        if pred() {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        ticker.tick().await;
    }
}

fn make_boot_config(root: &std::path::Path) -> ServerBootConfig {
    let data_dir = root.join("data");
    let state_dir = root.join("state");
    let runtime_dir = root.join("run");
    std::fs::create_dir_all(&data_dir).expect("mkdir data");
    std::fs::create_dir_all(&state_dir).expect("mkdir state");
    std::fs::create_dir_all(&runtime_dir).expect("mkdir run");
    ServerBootConfig {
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
        build: Some("test-pr46".to_owned()),
        epoch: Some(1),
        supervisor_pid: None,
        no_open: true,
        auth: PeerAuthPolicy::current_user(),
        config: None,
    }
}

async fn boot_test_server(root: &std::path::Path) -> BootedServer {
    BootedServer::boot(make_boot_config(root))
        .await
        .expect("boot test server")
}

fn mint_owner_bearer(server: &BootedServer) -> (String, String) {
    let now = wall_now_ms();
    let (_, raw_link, _) = server.identity().mint_owner_link(now).expect("mint owner link");
    let redeemed = server
        .identity()
        .redeem_owner_link(&raw_link, "terminal-test-device", now)
        .expect("redeem owner link");
    (redeemed.session.person_id, redeemed.token)
}

#[test]
fn split_utf8_boundary_preservation_and_hostile_escape_neutralization() {
    let mut decoder = Utf8ChunkDecoder::default();
    let sample = "hello 🦀 漢字 ok";
    let mut assembled = String::new();
    for byte in sample.as_bytes() {
        assembled.push_str(&decoder.push(&[*byte]));
    }
    assembled.push_str(&decoder.flush());
    assert_eq!(assembled, sample, "byte-by-byte UTF-8 chunks must not corrupt glyphs");

    let hostile = concat!(
        "\x1b[32mgreen\x1b[0m",
        "\x1b]52;c;c2VjcmV0\x07",
        "\x1b]8;;https://evil.example\x1b\\click\x1b]8;;\x1b\\",
        "\x1b]2;pwned-title\x07",
        "\x1bP$qm\x1b\\",
        "\x1b[8;50;120t",
        "\x1b[6n",
        "\x1b[>c",
        "safe"
    );
    let cleaned = sanitize_terminal_output(hostile);
    assert!(
        cleaned.contains("\x1b[32mgreen\x1b[0m"),
        "safe SGR colors must be preserved"
    );
    assert!(cleaned.contains("safe"), "normal text must be preserved");
    assert!(!cleaned.contains("52;"), "OSC 52 clipboard sequence must be stripped");
    assert!(!cleaned.contains("evil.example"), "OSC 8 hyperlink must be stripped");
    assert!(!cleaned.contains("pwned-title"), "OSC title must be stripped");
    assert!(!cleaned.contains("$qm"), "DCS/DECRQSS must be stripped");
    assert!(!cleaned.contains("120t"), "CSI window ops must be stripped");
    assert!(!cleaned.contains("[6n"), "CSI DSR query must be stripped");
    assert!(!cleaned.contains("[>c"), "CSI DA2 query must be stripped");
}

#[test]
fn scrollback_monotonic_sequence_and_gap_notification_and_rate_limiter() {
    let mut ring = ScrollbackRing::new(1024, 8);
    let mut last_seq = 0u64;
    for i in 0..20u64 {
        let payload = format!("chunk-{i:02}-{}", "x".repeat(160));
        let chunk = ring.push(payload, 1000 + i);
        assert!(chunk.seq > last_seq, "scrollback sequence must be strictly monotonic");
        last_seq = chunk.seq;
    }
    let (chunks, gap, truncated_before, head) = ring.read_after(0, 0);
    assert!(gap, "reading from seq 0 after eviction must report gap=true");
    assert!(truncated_before > 0, "truncated_before_seq must advance on eviction");
    assert_eq!(head, 20);
    assert!(!chunks.is_empty());
    assert!(chunks[0].seq > truncated_before);

    let mut limiter = OutputRateLimiter::new(1000, 8192);
    let (admitted1, throttled1) = limiter.admit(4096, 100);
    assert_eq!(admitted1, 4096);
    assert!(!throttled1);
    let (admitted2, throttled2) = limiter.admit(1_048_576, 200);
    assert_eq!(admitted2, 4096, "1 MiB burst must be capped to remaining window budget");
    assert!(throttled2);
    assert!(limiter.dropped_bytes() > 1_000_000);
    let (admitted3, throttled3) = limiter.admit(1024, 1300);
    assert_eq!(admitted3, 1024, "new window must admit output cleanly");
    assert!(!throttled3);
}

#[test]
fn ticket_lifecycle_write_grants_and_multi_reader_resize() {
    let mgr = TerminalManager::new_in_memory();
    let handle = mgr
        .open_synthetic(Some("term-sec".to_owned()), "local", "owner", (80, 24), 4096, 1000)
        .expect("open synthetic");

    // Ticket expiry, wrong terminal, replay, and revocation.
    let expired = mgr
        .issue_ticket(&handle.id, "viewer", false, 1000, Some(500))
        .expect("ticket");
    assert!(matches!(
        mgr.consume_ticket(&expired.ticket_id, &handle.id, 1501),
        Err(TerminalError::InvalidTicket(_))
    ));

    let valid = mgr
        .issue_ticket(&handle.id, "viewer", true, 2000, Some(5000))
        .expect("ticket");
    assert!(!valid.writable, "ungranted viewer ticket must downgrade to read-only");
    assert!(matches!(
        mgr.consume_ticket(&valid.ticket_id, "other-term", 2100),
        Err(TerminalError::InvalidTicket(_))
    ));
    let consumed = mgr
        .consume_ticket(&valid.ticket_id, &handle.id, 2100)
        .expect("consume valid");
    assert_eq!(consumed.principal, "viewer");
    assert!(
        matches!(
            mgr.consume_ticket(&valid.ticket_id, &handle.id, 2101),
            Err(TerminalError::InvalidTicket(_))
        ),
        "replayed ticket must be rejected"
    );

    // Write permission enforcement.
    assert!(matches!(
        mgr.write_input(&handle.id, "viewer", "ls\n", 2200),
        Err(TerminalError::Forbidden(_))
    ));
    mgr.grant_write(&handle.id, "owner", "viewer", 2250)
        .expect("grant write");
    assert_eq!(
        mgr.write_input(&handle.id, "viewer", "ls\n", 2260)
            .expect("granted write"),
        3
    );

    // Multi-reader resize conflict resolution: writer wins over read-only viewers.
    let (viewer_att, _) = mgr
        .attach_viewer(&handle.id, "readonly-a", false, (120, 40), 0, 2300)
        .expect("attach readonly-a");
    let (readonly_b, _) = mgr
        .attach_viewer(&handle.id, "readonly-b", false, (60, 20), 0, 2305)
        .expect("attach readonly-b");
    assert_eq!(
        mgr.get(&handle.id).expect("get").cols,
        60,
        "min across read-only viewers"
    );
    let (writer_att, _) = mgr
        .attach_viewer(&handle.id, "owner", true, (100, 30), 0, 2310)
        .expect("attach owner");
    assert_eq!(
        mgr.get(&handle.id).expect("get").cols,
        100,
        "active writer overrides read-only size"
    );
    let (eff_cols, eff_rows) = mgr
        .resize(&handle.id, Some(&writer_att.viewer_id), "owner", 110, 32, 2320)
        .expect("resize writer");
    assert_eq!((eff_cols, eff_rows), (110, 32));

    // Revoking viewer drops live socket signal immediately.
    mgr.revoke_viewer(&handle.id, "owner", "readonly-a", 2400)
        .expect("revoke");
    assert!(
        viewer_att.revoke_rx.borrow().is_some(),
        "revoked viewer must be notified"
    );
    mgr.detach_viewer(&handle.id, &readonly_b.viewer_id, 2405);
    mgr.detach_viewer(&handle.id, &writer_att.viewer_id, 2410);
}

#[test]
fn remote_ssh_terminal_refuses_disconnected_host_and_handles_remote_loss() {
    let ssh = Arc::new(SshMachineManager::new());
    let mgr = TerminalManager::new_in_memory().with_ssh_machines(Arc::clone(&ssh));

    let err = mgr.open_terminal(
        OpenTerminalRequest {
            id: None,
            machine_id: Some("ssh-remote-1".to_owned()),
            program: Some("/bin/sh".to_owned()),
            args: vec![],
            cwd: None,
            env: BTreeMap::new(),
            cols: Some(80),
            rows: Some(24),
        },
        "owner",
        1000,
    );
    assert!(matches!(err, Err(TerminalError::RemoteDisconnected(_))));

    let host_id = MachineId::try_from("ssh-remote-1").expect("machine id");
    let host = SshHost::new(host_id, "dev", "127.0.0.1", 22);
    let tmp = tempfile::tempdir_in(short_tmp_base()).expect("ssh tempdir");
    let transport = Arc::new(DisposableSshTransport::new(
        tmp.path().join("r"),
        tmp.path().join("w"),
        ProtectedPaths::new(tmp.path().join("d"), tmp.path().join("s")),
        "SHA256:test-fp",
    ));
    ssh.register_host(host, transport).expect("register host");
    // Host is Unapproved (not Connected), so open must still refuse without local fallback.
    let err2 = mgr.open_terminal(
        OpenTerminalRequest {
            id: None,
            machine_id: Some("ssh-remote-1".to_owned()),
            program: None,
            args: vec![],
            cwd: None,
            env: BTreeMap::new(),
            cols: None,
            rows: None,
        },
        "owner",
        1010,
    );
    assert!(matches!(err2, Err(TerminalError::RemoteDisconnected(_))));

    // Simulate remote loss on a running remote terminal handle.
    let remote_term = mgr
        .open_synthetic(Some("rem-1".to_owned()), "ssh-remote-1", "owner", (80, 24), 4096, 1020)
        .expect("open synthetic remote");
    let lost = mgr.notify_remote_loss("ssh-remote-1", 1030);
    assert_eq!(lost, 1);
    assert_eq!(
        mgr.get(&remote_term.id).expect("get").state,
        TerminalState::Exited { code: 255 }
    );
}

#[tokio::test]
async fn real_portable_pty_survives_booted_server_restart_and_closes_cleanly() {
    let tmp = tempfile::tempdir_in(short_tmp_base()).expect("tempdir");
    let server1 = boot_test_server(tmp.path()).await;
    let (_owner_id, bearer) = mint_owner_bearer(&server1);
    let port1 = server1.port();

    // Unauthenticated requests return 401 on both /_pi-roam and /_p4.
    let (s_unauth1, _) = raw_http_request(port1, "GET", TERMINALS_LIST_PATH, None, None).await;
    let (s_unauth2, _) = raw_http_request(port1, "GET", TERMINALS_COMPAT_LIST_PATH, None, None).await;
    assert_eq!(s_unauth1, 401);
    assert_eq!(s_unauth2, 401);

    // Authenticated list returns 200 on both /_pi-roam and /_p4.
    let (s_auth1, _) = raw_http_request(port1, "GET", TERMINALS_LIST_PATH, Some(&bearer), None).await;
    let (s_auth2, _) = raw_http_request(port1, "GET", TERMINALS_COMPAT_LIST_PATH, Some(&bearer), None).await;
    assert_eq!(s_auth1, 200);
    assert_eq!(s_auth2, 200);

    // Open a real OS PTY running a live counter via HTTP POST /_pi-roam/terminals.
    let open_body = json!({
        "program": "/bin/sh",
        "args": ["-c", "i=1; while [ $i -le 200 ]; do echo COUNTER:$i; i=$((i+1)); sleep 0.04; done"],
        "cols": 90,
        "rows": 28
    })
    .to_string();
    let (s_open, open_json_str) =
        raw_http_request(port1, "POST", TERMINALS_LIST_PATH, Some(&bearer), Some(&open_body)).await;
    assert_eq!(s_open, 200, "open failed: {open_json_str}");
    let open_val: Value = serde_json::from_str(&open_json_str).expect("parse open json");
    let term_id = open_val["terminal"]["id"].as_str().expect("term id").to_owned();
    let pid1 = open_val["terminal"]["pid"].as_u64().expect("real pty pid");
    assert!(pid1 > 0);

    // Wait for initial counter output.
    assert!(
        wait_until(Duration::from_secs(3), || {
            server1
                .terminals()
                .read_scrollback(&term_id, 0, 0)
                .is_ok_and(|r| r.next_seq > 0)
        })
        .await,
        "counter must emit initial chunks"
    );
    let seq1 = server1
        .terminals()
        .read_scrollback(&term_id, 0, 0)
        .expect("read1")
        .next_seq;

    // Shut down BootedServer #1 cleanly — env-owned PTY must keep running!
    server1.shutdown().await;

    // Boot BootedServer #2 against the exact same root/state_dir.
    let server2 = boot_test_server(tmp.path()).await;
    let (_owner2, bearer2) = mint_owner_bearer(&server2);
    let port2 = server2.port();

    assert!(
        wait_until(Duration::from_secs(3), || {
            server2.terminals().get(&term_id).is_ok_and(|h| h.seq > seq1)
        })
        .await,
        "counter sequence must keep advancing across server restart"
    );
    let handle2 = server2.terminals().get(&term_id).expect("terminal survives restart");
    assert_eq!(handle2.pid, Some(u32::try_from(pid1).expect("pid u32")));
    assert!(
        server2.terminals().is_pty_alive(&term_id),
        "PTY must remain alive across restart"
    );

    // Issue attach ticket and connect via real WebSocket on BootedServer #2.
    let ticket_body = json!({ "id": term_id, "writable": true }).to_string();
    let (s_tkt, tkt_str) = raw_http_request(
        port2,
        "POST",
        "/_pi-roam/terminals/ticket",
        Some(&bearer2),
        Some(&ticket_body),
    )
    .await;
    assert_eq!(s_tkt, 200);
    let tkt_val: Value = serde_json::from_str(&tkt_str).expect("parse ticket");
    let ticket_id = tkt_val["ticket"]["ticketId"].as_str().expect("ticket id");

    let mut ws = TcpStream::connect(("127.0.0.1", port2)).await.expect("ws tcp");
    let ws_req = format!(
        "GET {TERMINALS_WS_PATH}?id={term_id}&ticket={ticket_id}&afterSeq={seq1} HTTP/1.1\r\nHost: 127.0.0.1:{port2}\r\nOrigin: http://127.0.0.1:{port2}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: {TERMINALS_WS_SUBPROTOCOL}, pi.token.{bearer2}\r\n\r\n"
    );
    ws.write_all(ws_req.as_bytes()).await.expect("ws upgrade");
    let mut buf = vec![0u8; 4096];
    let n = ws.read(&mut buf).await.expect("read ws handshake");
    let head = String::from_utf8_lossy(&buf[..n]);
    assert!(head.contains("101 Switching Protocols"), "expected 101, got: {head}");

    // Send a ping JSON frame over WS and verify pong/hello arrives.
    let mut decoder = MessageDecoder::client(128 * 1024);
    let mut saw_hello = false;
    if let Some(split_pos) = head.find("\r\n\r\n") {
        let rest = &buf[split_pos + 4..n];
        if let Ok(msgs) = decoder.push(rest) {
            for m in msgs {
                if let Message::Text(t) = m
                    && t.contains("\"type\":\"hello\"")
                {
                    saw_hello = true;
                }
            }
        }
    }
    if !saw_hello {
        let n2 = ws.read(&mut buf).await.expect("read ws hello");
        if let Ok(msgs) = decoder.push(&buf[..n2]) {
            for m in msgs {
                if let Message::Text(t) = m
                    && t.contains("\"type\":\"hello\"")
                {
                    saw_hello = true;
                }
            }
        }
    }
    assert!(saw_hello, "WS attach must emit hello replay frame");
    let close_ws = encode_message(&Message::Close(Some(1000), "done".to_owned()), Some([1, 2, 3, 4]));
    let _ = ws.write_all(&close_ws).await;
    drop(ws);

    // Explicit close terminates the real OS PTY process cleanly.
    let close_body = json!({ "id": term_id }).to_string();
    let (s_close, _) = raw_http_request(
        port2,
        "POST",
        "/_pi-roam/terminals/close",
        Some(&bearer2),
        Some(&close_body),
    )
    .await;
    assert_eq!(s_close, 200);
    assert!(
        wait_until(Duration::from_secs(2), || !server2.terminals().is_pty_alive(&term_id)).await,
        "explicit close must terminate PTY"
    );
    assert_eq!(
        server2.terminals().get(&term_id).expect("closed get").state,
        TerminalState::Closed
    );

    server2.shutdown().await;
}

#[test]
fn agent_terminal_tools_register_and_execute() {
    let mgr = Arc::new(TerminalManager::new_in_memory());
    let registry = ThingToolRegistry::new(Arc::new(DefaultToolAuthorizer::default()));
    register_terminal_tools(&registry, Arc::clone(&mgr)).expect("register terminal tools");
    let defs = registry.definitions();
    assert_eq!(defs.len(), 6);

    let access = SessionAccessContext {
        person_id: "owner-agent".to_owned(),
        role: ShareRole::Admin,
        work_lease_id: "lease-1".to_owned(),
        epoch: 1,
        revoked_tools: HashSet::new(),
        work_revoked: false,
    };

    let open_out = dispatch_terminal_tool(
        &mgr,
        &ToolCallRequest {
            call_id: "c1".to_owned(),
            turn_id: "t1".to_owned(),
            session_id: "s1".to_owned(),
            tool_name: "terminal_open".to_owned(),
            arguments: json!({ "program": "/bin/sh", "args": ["-c", "echo TOOL_OK; sleep 2"], "cols": 80, "rows": 24 }),
            caller_access: access.clone(),
            deadline_ms: None,
        },
    )
    .expect("terminal_open tool");
    let term_id = open_out["id"].as_str().expect("id").to_owned();

    let list_out = dispatch_terminal_tool(
        &mgr,
        &ToolCallRequest {
            call_id: "c2".to_owned(),
            turn_id: "t1".to_owned(),
            session_id: "s1".to_owned(),
            tool_name: "terminal_list".to_owned(),
            arguments: json!({}),
            caller_access: access.clone(),
            deadline_ms: None,
        },
    )
    .expect("terminal_list tool");
    assert_eq!(list_out["terminals"].as_array().map(Vec::len), Some(1));

    let resize_out = dispatch_terminal_tool(
        &mgr,
        &ToolCallRequest {
            call_id: "c3".to_owned(),
            turn_id: "t1".to_owned(),
            session_id: "s1".to_owned(),
            tool_name: "terminal_resize".to_owned(),
            arguments: json!({ "id": term_id, "cols": 100, "rows": 30 }),
            caller_access: access.clone(),
            deadline_ms: None,
        },
    )
    .expect("terminal_resize tool");
    assert_eq!(resize_out["cols"], 100);

    let close_out = dispatch_terminal_tool(
        &mgr,
        &ToolCallRequest {
            call_id: "c4".to_owned(),
            turn_id: "t1".to_owned(),
            session_id: "s1".to_owned(),
            tool_name: "terminal_close".to_owned(),
            arguments: json!({ "id": term_id }),
            caller_access: access,
            deadline_ms: None,
        },
    )
    .expect("terminal_close tool");
    assert_eq!(close_out["state"]["kind"], "closed");
}
