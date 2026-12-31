use roam_core::SessionId;
use roam_server::identity::{PersonRole, wall_now_ms};
use roam_server::lease::PeerAuthPolicy;
use roam_server::{
    AGENT_ASK_TOOL, AGENT_INBOX_SET_TOOL, AGENT_MESSAGE_TOOL, AGENT_NETWORK_ASK_PATH, AGENT_NETWORK_INBOX_PATH,
    AGENT_NETWORK_LEAVE_PATH, AGENT_NETWORK_LIST_TOOL, AGENT_NETWORK_MESSAGES_PATH, AGENT_NETWORK_PEERS_PATH,
    AGENT_NETWORK_REGISTER_PATH, AGENT_NETWORK_REPLY_PATH, AGENT_NETWORK_STATUS_PATH, AGENT_NETWORK_STOP_PATH,
    AGENT_REPLY_TOOL, AGENT_STOP_TOOL, AgentBrokerError, AgentBrokerManager, AgentBrokerStore, AgentMessage,
    AgentMessageKind, AgentMessageStatus, BootedServer, DefaultToolAuthorizer, EpochFence, ListenSpec,
    RegisterSessionRequest, ReplyMessageRequest, RoamSessionStorage, SendMessageRequest, ServerBootConfig, ServerPaths,
    SessionAccessContext, ShareRole, StopAgentRequest, ThingToolRegistry, ToolCallOutcome, ToolCallRequest,
    ToolDispatcher, UpdateInboxRequest, WorkerSupervisor, register_agent_network_tools,
};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;

fn test_tempdir() -> TempDir {
    for var in ["XDG_RUNTIME_DIR", "ULTRON_TMPDIR"] {
        if let Ok(base) = std::env::var(var) {
            let p = std::path::PathBuf::from(base);
            if p.is_dir() && p.to_string_lossy().len() < 48 {
                let td = TempDir::new_in(&p).expect("tempdir in runtime dir");
                fs::set_permissions(td.path(), fs::Permissions::from_mode(0o700)).expect("chmod td");
                return td;
            }
        }
    }
    let base = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    fs::create_dir_all(&base).expect("mkdir target tmpdir");
    TempDir::new_in(&base).expect("tempdir")
}

fn reg_req(session_id: &str, place_id: &str) -> RegisterSessionRequest {
    RegisterSessionRequest {
        session_id: session_id.to_owned(),
        place_id: place_id.to_owned(),
        network_id: None,
        display_name: Some(format!("Session {session_id}")),
        admin: false,
        is_child: false,
        allow_network_tools: false,
        allow_stop: false,
    }
}

async fn boot_test_server(tmp: &TempDir) -> BootedServer {
    let data = tmp.path().join("d");
    let state = tmp.path().join("s");
    let rt = tmp.path().join("r");
    for dir in [&data, &state, &rt] {
        fs::create_dir_all(dir).expect("mkdir");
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
        build: Some("test-pr42".to_owned()),
        epoch: Some(1),
        supervisor_pid: None,
        no_open: true,
        auth: PeerAuthPolicy::current_user(),
        config: None,
    };
    BootedServer::boot(cfg).await.expect("boot roam-server")
}

async fn http_json(port: u16, method: &str, path: &str, token: Option<&str>, body: Option<Value>) -> (u16, Value) {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect test server");
    let payload = body.map_or_default(|v| serde_json::to_vec(&v).expect("encode json"));
    let auth_header = match token {
        Some(t) => format!("Authorization: Bearer {t}\r\n"),
        None => String::new(),
    };
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth_header}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    stream.write_all(req.as_bytes()).await.expect("write headers");
    if !payload.is_empty() {
        stream.write_all(&payload).await.expect("write body");
    }
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read response");
    let text = String::from_utf8_lossy(&buf);
    let (head, body_str) = text.split_once("\r\n\r\n").unwrap_or((&text, "{}"));
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let json = serde_json::from_str(body_str).unwrap_or_else(|_| json!({ "raw": body_str }));
    (status, json)
}

#[tokio::test]
async fn agent_broker_cycles_and_same_session_rejected() {
    let tmp = test_tempdir();
    let workers = WorkerSupervisor::with_defaults();
    let mgr = AgentBrokerManager::open(tmp.path(), Arc::clone(&workers)).expect("open broker");

    for s in ["sess-a", "sess-b", "sess-c"] {
        mgr.register_session(reg_req(s, "place-alpha")).expect("register");
    }

    let self_err = mgr
        .ask(SendMessageRequest {
            sender_session_id: "sess-a".to_owned(),
            recipient_session_id: "sess-a".to_owned(),
            payload: "echo".to_owned(),
            correlation_id: None,
        })
        .await
        .expect_err("self-ask must fail");
    assert!(matches!(self_err, AgentBrokerError::SelfDeliveryForbidden(_)));

    let ab = mgr
        .ask(SendMessageRequest {
            sender_session_id: "sess-a".to_owned(),
            recipient_session_id: "sess-b".to_owned(),
            payload: "q1".to_owned(),
            correlation_id: Some("corr-ab".to_owned()),
        })
        .await
        .expect("a->b ask");
    assert_eq!(ab.status, AgentMessageStatus::Delivered);

    let ba_err = mgr
        .ask(SendMessageRequest {
            sender_session_id: "sess-b".to_owned(),
            recipient_session_id: "sess-a".to_owned(),
            payload: "q-back".to_owned(),
            correlation_id: None,
        })
        .await
        .expect_err("2-node cycle must be rejected");
    assert!(matches!(ba_err, AgentBrokerError::CycleDetected(_)));

    let bc = mgr
        .ask(SendMessageRequest {
            sender_session_id: "sess-b".to_owned(),
            recipient_session_id: "sess-c".to_owned(),
            payload: "q2".to_owned(),
            correlation_id: Some("corr-bc".to_owned()),
        })
        .await
        .expect("b->c ask");
    assert_eq!(bc.status, AgentMessageStatus::Delivered);

    let ca_err = mgr
        .ask(SendMessageRequest {
            sender_session_id: "sess-c".to_owned(),
            recipient_session_id: "sess-a".to_owned(),
            payload: "q3-cycle".to_owned(),
            correlation_id: None,
        })
        .await
        .expect_err("3-node cycle must be rejected");
    assert!(matches!(ca_err, AgentBrokerError::CycleDetected(_)));

    mgr.reply(ReplyMessageRequest {
        sender_session_id: "sess-c".to_owned(),
        correlation_id: "corr-bc".to_owned(),
        payload: "ans-bc".to_owned(),
    })
    .await
    .expect("c replies to b");

    let ca_ok = mgr
        .ask(SendMessageRequest {
            sender_session_id: "sess-c".to_owned(),
            recipient_session_id: "sess-a".to_owned(),
            payload: "q3-now-acyclic".to_owned(),
            correlation_id: None,
        })
        .await
        .expect("c->a allowed once b->c is answered");
    assert_eq!(ca_ok.status, AgentMessageStatus::Delivered);

    workers.stop_all(Duration::from_millis(300)).await;
}

#[tokio::test]
async fn agent_broker_simultaneous_asks_single_answer_and_late_response() {
    let tmp = test_tempdir();
    let workers = WorkerSupervisor::with_defaults();
    let mgr = AgentBrokerManager::open(tmp.path(), Arc::clone(&workers)).expect("open broker");

    for s in ["sess-1", "sess-2", "sess-3"] {
        mgr.register_session(reg_req(s, "place-sim")).expect("register");
    }

    let ask1 = mgr
        .ask(SendMessageRequest {
            sender_session_id: "sess-1".to_owned(),
            recipient_session_id: "sess-2".to_owned(),
            payload: "from-1".to_owned(),
            correlation_id: Some("sim-1".to_owned()),
        })
        .await
        .expect("1->2");
    let ask2 = mgr
        .ask(SendMessageRequest {
            sender_session_id: "sess-3".to_owned(),
            recipient_session_id: "sess-2".to_owned(),
            payload: "from-3".to_owned(),
            correlation_id: Some("sim-2".to_owned()),
        })
        .await
        .expect("3->2 simultaneous non-cyclic ask");
    assert_eq!(ask1.status, AgentMessageStatus::Delivered);
    assert_eq!(ask2.status, AgentMessageStatus::Delivered);

    let rep = mgr
        .reply(ReplyMessageRequest {
            sender_session_id: "sess-2".to_owned(),
            correlation_id: "sim-1".to_owned(),
            payload: "first-answer".to_owned(),
        })
        .await
        .expect("first reply");
    assert_eq!(rep.status, AgentMessageStatus::Delivered);

    let dup_err = mgr
        .reply(ReplyMessageRequest {
            sender_session_id: "sess-2".to_owned(),
            correlation_id: "sim-1".to_owned(),
            payload: "second-answer".to_owned(),
        })
        .await
        .expect_err("duplicate answer must fail");
    assert!(matches!(dup_err, AgentBrokerError::AlreadyAnswered(_)));

    let stored = mgr.get_message(&ask1.msg_id).expect("get").expect("present");
    assert_eq!(stored.status, AgentMessageStatus::Answered);
    assert_eq!(stored.answer_payload.as_deref(), Some("first-answer"));

    mgr.leave_network("sess-3", "place-net:place-sim").expect("leave");
    let late_err = mgr
        .reply(ReplyMessageRequest {
            sender_session_id: "sess-2".to_owned(),
            correlation_id: "sim-2".to_owned(),
            payload: "too-late".to_owned(),
        })
        .await
        .expect_err("reply after sender left must fail");
    assert!(matches!(late_err, AgentBrokerError::UnauthorizedNetwork(_)));

    let late_again = mgr
        .reply(ReplyMessageRequest {
            sender_session_id: "sess-2".to_owned(),
            correlation_id: "sim-2".to_owned(),
            payload: "still-late".to_owned(),
        })
        .await
        .expect_err("reply to blocked ask must fail as late");
    assert!(matches!(late_again, AgentBrokerError::LateResponse(_)));

    workers.stop_all(Duration::from_millis(300)).await;
}

#[tokio::test]
async fn agent_broker_inbox_controls_hold_release_and_revocation() {
    let tmp = test_tempdir();
    let workers = WorkerSupervisor::with_defaults();
    let mgr = AgentBrokerManager::open(tmp.path(), Arc::clone(&workers)).expect("open broker");

    mgr.register_session(reg_req("sess-x", "place-ctl")).expect("reg x");
    mgr.register_session(reg_req("sess-y", "place-ctl")).expect("reg y");

    mgr.set_inbox(UpdateInboxRequest {
        session_id: "sess-y".to_owned(),
        enabled: Some(false),
        held: None,
        replies_only: None,
    })
    .await
    .expect("disable inbox");

    let dis_err = mgr
        .send_message(SendMessageRequest {
            sender_session_id: "sess-x".to_owned(),
            recipient_session_id: "sess-y".to_owned(),
            payload: "hi".to_owned(),
            correlation_id: None,
        })
        .await
        .expect_err("disabled inbox must reject");
    assert!(matches!(dis_err, AgentBrokerError::InboxDisabled(_)));

    mgr.set_inbox(UpdateInboxRequest {
        session_id: "sess-y".to_owned(),
        enabled: Some(true),
        held: Some(true),
        replies_only: None,
    })
    .await
    .expect("hold inbox");

    let before_wakeups = mgr.runner_wakeup_count();
    let held_msg = mgr
        .ask(SendMessageRequest {
            sender_session_id: "sess-x".to_owned(),
            recipient_session_id: "sess-y".to_owned(),
            payload: "queued-while-held".to_owned(),
            correlation_id: Some("held-1".to_owned()),
        })
        .await
        .expect("accept held ask");
    assert_eq!(held_msg.status, AgentMessageStatus::Held);
    assert_eq!(mgr.runner_wakeup_count(), before_wakeups);

    let (_inbox, released) = mgr
        .set_inbox(UpdateInboxRequest {
            session_id: "sess-y".to_owned(),
            enabled: Some(true),
            held: Some(false),
            replies_only: None,
        })
        .await
        .expect("release hold");
    assert_eq!(released.len(), 1);
    assert_eq!(released[0].status, AgentMessageStatus::Delivered);
    assert!(mgr.runner_wakeup_count() > before_wakeups);

    mgr.set_inbox(UpdateInboxRequest {
        session_id: "sess-y".to_owned(),
        enabled: Some(true),
        held: Some(true),
        replies_only: None,
    })
    .await
    .expect("re-hold");
    let held_before_leave = mgr
        .send_message(SendMessageRequest {
            sender_session_id: "sess-x".to_owned(),
            recipient_session_id: "sess-y".to_owned(),
            payload: "will-be-blocked".to_owned(),
            correlation_id: None,
        })
        .await
        .expect("held msg");
    assert_eq!(held_before_leave.status, AgentMessageStatus::Held);

    let blocked_count = mgr.revoke_relation("sess-y", "place-net:place-ctl").expect("revoke");
    assert_eq!(blocked_count, 1);

    let peers = mgr.list_peers("sess-x").expect("list peers");
    assert!(peers.peers.is_empty(), "revoked target must be hidden from list_peers");

    let blocked_msg = mgr
        .get_message(&held_before_leave.msg_id)
        .expect("get")
        .expect("present");
    assert_eq!(blocked_msg.status, AgentMessageStatus::Blocked);

    let stop_err = mgr
        .stop_agent(StopAgentRequest {
            sender_session_id: "sess-x".to_owned(),
            recipient_session_id: "sess-y".to_owned(),
            reason: Some("late stop".to_owned()),
        })
        .await
        .expect_err("stop after revoke must fail");
    assert!(matches!(stop_err, AgentBrokerError::UnauthorizedNetwork(_)));

    workers.stop_all(Duration::from_millis(300)).await;
}

#[tokio::test]
async fn agent_broker_child_sender_and_stop_permission() {
    let tmp = test_tempdir();
    let workers = WorkerSupervisor::with_defaults();
    let mgr = AgentBrokerManager::open(tmp.path(), Arc::clone(&workers)).expect("open broker");

    mgr.register_session(reg_req("main-a", "place-kids"))
        .expect("reg main-a");
    mgr.register_session(reg_req("main-b", "place-kids"))
        .expect("reg main-b");
    mgr.register_session(RegisterSessionRequest {
        session_id: "child-ro".to_owned(),
        place_id: "place-kids".to_owned(),
        network_id: None,
        display_name: None,
        admin: false,
        is_child: true,
        allow_network_tools: false,
        allow_stop: false,
    })
    .expect("reg child-ro");
    mgr.register_session(RegisterSessionRequest {
        session_id: "child-nostop".to_owned(),
        place_id: "place-kids".to_owned(),
        network_id: None,
        display_name: None,
        admin: false,
        is_child: true,
        allow_network_tools: true,
        allow_stop: false,
    })
    .expect("reg child-nostop");

    let list_err = mgr
        .list_peers("child-ro")
        .expect_err("child without network tools rejected");
    assert!(matches!(list_err, AgentBrokerError::ChildSenderForbidden(_)));

    let send_err = mgr
        .send_message(SendMessageRequest {
            sender_session_id: "child-ro".to_owned(),
            recipient_session_id: "main-b".to_owned(),
            payload: "sneak".to_owned(),
            correlation_id: None,
        })
        .await
        .expect_err("child send rejected");
    assert!(matches!(send_err, AgentBrokerError::ChildSenderForbidden(_)));

    let stop_err = mgr
        .stop_agent(StopAgentRequest {
            sender_session_id: "child-nostop".to_owned(),
            recipient_session_id: "main-b".to_owned(),
            reason: None,
        })
        .await
        .expect_err("child stop without allow_stop rejected");
    assert!(matches!(stop_err, AgentBrokerError::StopForbidden(_)));

    mgr.set_inbox(UpdateInboxRequest {
        session_id: "main-b".to_owned(),
        enabled: Some(true),
        held: Some(true),
        replies_only: None,
    })
    .await
    .expect("hold main-b");
    mgr.send_message(SendMessageRequest {
        sender_session_id: "main-a".to_owned(),
        recipient_session_id: "main-b".to_owned(),
        payload: "queued".to_owned(),
        correlation_id: None,
    })
    .await
    .expect("queue");

    let stopped = mgr
        .stop_agent(StopAgentRequest {
            sender_session_id: "main-a".to_owned(),
            recipient_session_id: "main-b".to_owned(),
            reason: Some("halt".to_owned()),
        })
        .await
        .expect("main agent stop succeeds");
    assert_eq!(stopped.withdrawn_messages, 1);
    assert_eq!(stopped.message.kind, AgentMessageKind::Stop);

    workers.stop_all(Duration::from_millis(300)).await;
}

#[tokio::test]
async fn agent_broker_crash_redelivery_across_booted_server_restart() {
    let tmp = test_tempdir();
    let server1 = boot_test_server(&tmp).await;
    let data_dir = tmp.path().join("d");

    server1
        .agent_broker()
        .register_session(reg_req("crash-a", "place-crash"))
        .expect("reg a");
    server1
        .agent_broker()
        .register_session(reg_req("crash-b", "place-crash"))
        .expect("reg b");
    server1
        .agent_broker()
        .register_session(reg_req("crash-c", "place-crash"))
        .expect("reg c");

    let answered_ask = server1
        .agent_broker()
        .ask(SendMessageRequest {
            sender_session_id: "crash-a".to_owned(),
            recipient_session_id: "crash-b".to_owned(),
            payload: "already-done".to_owned(),
            correlation_id: Some("done-1".to_owned()),
        })
        .await
        .expect("ask");
    server1
        .agent_broker()
        .reply(ReplyMessageRequest {
            sender_session_id: "crash-b".to_owned(),
            correlation_id: "done-1".to_owned(),
            payload: "done-answer".to_owned(),
        })
        .await
        .expect("reply");

    server1.shutdown().await;

    let store = AgentBrokerStore::open(&data_dir).expect("open store");
    let mut snap = store.load().expect("load snap");
    snap.next_seq += 2;
    snap.messages.insert(
        "msg-pending-ok".to_owned(),
        AgentMessage {
            msg_id: "msg-pending-ok".to_owned(),
            correlation_id: "corr-pending-ok".to_owned(),
            sender_session_id: "crash-a".to_owned(),
            recipient_session_id: "crash-b".to_owned(),
            network_id: "place-net:place-crash".to_owned(),
            kind: AgentMessageKind::Ask,
            status: AgentMessageStatus::Pending,
            created_at_ms: 1,
            delivered_at_ms: None,
            answered_at_ms: None,
            payload: "survives-crash".to_owned(),
            answer_payload: None,
            blocked_reason: None,
        },
    );
    if let Some(c) = snap.sessions.get_mut("crash-c") {
        c.network_id.clear();
    }
    snap.messages.insert(
        "msg-pending-revoked".to_owned(),
        AgentMessage {
            msg_id: "msg-pending-revoked".to_owned(),
            correlation_id: "corr-pending-revoked".to_owned(),
            sender_session_id: "crash-a".to_owned(),
            recipient_session_id: "crash-c".to_owned(),
            network_id: "place-net:place-crash".to_owned(),
            kind: AgentMessageKind::Ask,
            status: AgentMessageStatus::Pending,
            created_at_ms: 2,
            delivered_at_ms: None,
            answered_at_ms: None,
            payload: "must-block".to_owned(),
            answer_payload: None,
            blocked_reason: None,
        },
    );
    store.save(&snap).expect("save crash state");

    let server2 = boot_test_server(&tmp).await;
    let redelivered = server2
        .agent_broker()
        .get_message("msg-pending-ok")
        .expect("get")
        .expect("exists");
    assert_eq!(redelivered.status, AgentMessageStatus::Delivered);
    assert!(redelivered.delivered_at_ms.is_some());

    let blocked = server2
        .agent_broker()
        .get_message("msg-pending-revoked")
        .expect("get")
        .expect("exists");
    assert_eq!(blocked.status, AgentMessageStatus::Blocked);

    let still_answered = server2
        .agent_broker()
        .get_message(&answered_ask.msg_id)
        .expect("get")
        .expect("exists");
    assert_eq!(still_answered.status, AgentMessageStatus::Answered);
    assert_eq!(still_answered.answer_payload.as_deref(), Some("done-answer"));

    server2.shutdown().await;
}

#[tokio::test]
async fn agent_broker_live_http_auth_and_two_session_e2e() {
    let tmp = test_tempdir();
    let server = boot_test_server(&tmp).await;
    let port = server.port();

    let (unauth_status, _) = http_json(port, "GET", AGENT_NETWORK_STATUS_PATH, None, None).await;
    assert_eq!(unauth_status, 401);
    let (compat_unauth, _) = http_json(port, "GET", "/_ultron-roam/agent-network/status", None, None).await;
    assert_eq!(compat_unauth, 401);

    let now = wall_now_ms();
    let owner = server
        .identity()
        .create_person("Owner", PersonRole::Owner, now)
        .expect("create person");
    let issued = server
        .identity()
        .issue_sign_in(&owner.person_id, "Owner", "browser", None, now)
        .expect("issue sign-in");
    let token = issued.token;

    let (st_ok, st_body) = http_json(port, "GET", "/_ultron-roam/agent-network/status", Some(&token), None).await;
    assert_eq!(st_ok, 200);
    assert_eq!(st_body["ok"], json!(true));

    for sid in ["live-s1", "live-s2"] {
        let (code, body) = http_json(
            port,
            "POST",
            AGENT_NETWORK_REGISTER_PATH,
            Some(&token),
            Some(json!({ "sessionId": sid, "placeId": "place-live" })),
        )
        .await;
        assert_eq!(code, 200, "register {sid}: {body}");
    }

    let (code, peers) = http_json(
        port,
        "GET",
        &format!("{AGENT_NETWORK_PEERS_PATH}?sessionId=live-s1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(peers["result"]["peers"].as_array().map(Vec::len), Some(1));
    assert_eq!(peers["result"]["peers"][0]["sessionId"], json!("live-s2"));

    let (code, _) = http_json(
        port,
        "POST",
        AGENT_NETWORK_INBOX_PATH,
        Some(&token),
        Some(json!({ "sessionId": "live-s2", "held": true })),
    )
    .await;
    assert_eq!(code, 200);

    let (code, ask_body) = http_json(
        port,
        "POST",
        AGENT_NETWORK_ASK_PATH,
        Some(&token),
        Some(json!({
            "senderSessionId": "live-s1",
            "recipientSessionId": "live-s2",
            "payload": "what is 2+2?",
            "correlationId": "live-corr-1"
        })),
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(ask_body["message"]["status"], json!("held"));

    let (code, rel_body) = http_json(
        port,
        "POST",
        AGENT_NETWORK_INBOX_PATH,
        Some(&token),
        Some(json!({ "sessionId": "live-s2", "held": false })),
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(rel_body["releasedMessages"].as_array().map(Vec::len), Some(1));
    assert_eq!(rel_body["releasedMessages"][0]["status"], json!("delivered"));

    let (code, rep_body) = http_json(
        port,
        "POST",
        AGENT_NETWORK_REPLY_PATH,
        Some(&token),
        Some(json!({
            "senderSessionId": "live-s2",
            "correlationId": "live-corr-1",
            "payload": "4"
        })),
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(rep_body["message"]["status"], json!("delivered"));

    let (dup_code, _) = http_json(
        port,
        "POST",
        AGENT_NETWORK_REPLY_PATH,
        Some(&token),
        Some(json!({
            "senderSessionId": "live-s2",
            "correlationId": "live-corr-1",
            "payload": "5"
        })),
    )
    .await;
    assert_eq!(dup_code, 409);

    let (code, _) = http_json(
        port,
        "POST",
        AGENT_NETWORK_LEAVE_PATH,
        Some(&token),
        Some(json!({ "sessionId": "live-s2", "networkId": "place-net:place-live" })),
    )
    .await;
    assert_eq!(code, 200);

    let (code, peers_after) = http_json(
        port,
        "GET",
        &format!("{AGENT_NETWORK_PEERS_PATH}?sessionId=live-s1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(peers_after["result"]["peers"].as_array().map(Vec::len), Some(0));

    let (stop_code, stop_body) = http_json(
        port,
        "POST",
        AGENT_NETWORK_STOP_PATH,
        Some(&token),
        Some(json!({ "senderSessionId": "live-s1", "recipientSessionId": "live-s2" })),
    )
    .await;
    assert_eq!(stop_code, 403);
    assert_eq!(stop_body["error"], json!("unauthorized_network"));

    let (code, msgs) = http_json(
        port,
        "GET",
        &format!("{AGENT_NETWORK_MESSAGES_PATH}?sessionId=live-s1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(msgs["messages"].as_array().map(Vec::len), Some(2));

    server.shutdown().await;
}

#[tokio::test]
async fn agent_broker_tools_dispatch_through_registry() {
    let tmp = test_tempdir();
    let workers = WorkerSupervisor::with_defaults();
    let mgr = Arc::new(AgentBrokerManager::open(tmp.path(), Arc::clone(&workers)).expect("open broker"));
    mgr.register_session(reg_req("tool-s1", "place-tools")).expect("reg 1");
    mgr.register_session(reg_req("tool-s2", "place-tools")).expect("reg 2");

    let storage =
        RoamSessionStorage::open_in_memory("tool-s1", ".", 1, Arc::new(EpochFence::new(1))).expect("open turn storage");
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let registry = ThingToolRegistry::new(Arc::new(DefaultToolAuthorizer::new()));
    register_agent_network_tools(&registry, Arc::clone(&mgr)).expect("register tools");

    let access = SessionAccessContext {
        person_id: "owner-1".to_owned(),
        role: ShareRole::Editor,
        work_lease_id: "lease-1".to_owned(),
        epoch: 1,
        ..SessionAccessContext::default()
    };

    let make_req = |session_id: &str, tool_name: &str, args: Value| ToolCallRequest {
        call_id: format!("call-{tool_name}"),
        turn_id: "turn-1".to_owned(),
        session_id: session_id.to_owned(),
        tool_name: tool_name.to_owned(),
        arguments: args,
        caller_access: access.clone(),
        deadline_ms: None,
    };

    let list_val = match registry
        .dispatch(
            &storage,
            make_req("tool-s1", AGENT_NETWORK_LIST_TOOL, json!({})),
            cancel_rx.clone(),
        )
        .await
    {
        ToolCallOutcome::Succeeded { output, .. } => output,
        other => panic!("list tool failed: {other:?}"),
    };
    assert_eq!(list_val["peers"].as_array().map(Vec::len), Some(1));

    for (sid, tool, args) in [
        (
            "tool-s2",
            AGENT_INBOX_SET_TOOL,
            json!({ "held": false, "enabled": true }),
        ),
        (
            "tool-s1",
            AGENT_MESSAGE_TOOL,
            json!({ "recipientSessionId": "tool-s2", "payload": "hello" }),
        ),
        (
            "tool-s1",
            AGENT_ASK_TOOL,
            json!({ "recipientSessionId": "tool-s2", "payload": "status?", "correlationId": "tool-c1" }),
        ),
        (
            "tool-s2",
            AGENT_REPLY_TOOL,
            json!({ "correlationId": "tool-c1", "payload": "green" }),
        ),
        (
            "tool-s1",
            AGENT_STOP_TOOL,
            json!({ "recipientSessionId": "tool-s2", "reason": "done" }),
        ),
    ] {
        let out = registry
            .dispatch(&storage, make_req(sid, tool, args), cancel_rx.clone())
            .await;
        assert!(
            matches!(out, ToolCallOutcome::Succeeded { .. }),
            "{tool} failed: {out:?}"
        );
    }

    workers.stop_all(Duration::from_millis(300)).await;
}

#[tokio::test]
async fn agent_broker_50_session_warm_recipient_latency_benchmark() {
    let tmp = test_tempdir();
    let workers = WorkerSupervisor::with_defaults();
    let mgr = AgentBrokerManager::open(tmp.path(), Arc::clone(&workers)).expect("open broker");

    const SESSIONS: usize = 50;
    for i in 0..SESSIONS {
        let sid = format!("bench-s{i:02}");
        mgr.register_session(reg_req(&sid, "place-bench")).expect("reg bench");
    }
    let sender = "bench-s00";
    // Warm all 49 recipient workers through runner before measuring warm-recipient latency.
    for i in 1..SESSIONS {
        let sid = SessionId::try_from(format!("bench-s{i:02}").as_str()).expect("sid");
        workers.ensure_worker(&sid, 1).await.expect("warm worker");
    }

    let mut samples_ms = Vec::with_capacity(SESSIONS - 1);
    for i in 1..SESSIONS {
        let recipient = format!("bench-s{i:02}");
        let start = Instant::now();
        let msg = mgr
            .ask(SendMessageRequest {
                sender_session_id: sender.to_owned(),
                recipient_session_id: recipient,
                payload: format!("ping-{i}"),
                correlation_id: None,
            })
            .await
            .expect("warm ask");
        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(msg.status, AgentMessageStatus::Delivered);
        samples_ms.push(elapsed_ms);
    }

    samples_ms.sort_by(f64::total_cmp);
    let p50 = samples_ms[samples_ms.len() / 2];
    let p95_idx = ((samples_ms.len() as f64) * 0.95).ceil() as usize - 1;
    let p95 = samples_ms[p95_idx.min(samples_ms.len() - 1)];
    println!(
        "agent_broker 50-session warm-recipient latency: n={} p50={p50:.3}ms p95={p95:.3}ms (cap <= 300.0ms)",
        samples_ms.len()
    );
    assert!(
        p95 <= 300.0,
        "50-session warm-recipient broker latency p95 {p95:.3}ms exceeded 300.0ms cap"
    );

    workers.stop_all(Duration::from_millis(500)).await;
}
