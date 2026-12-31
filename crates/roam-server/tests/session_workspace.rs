//! PR-33 integration tests: first-class `session` workspace lifecycle, persistence,
//! deduplication, FIFO queue, mid-turn model switch, provider refusal, cancellation,
//! private move + real `SessionAccess`, ordered removal hooks + holds + sibling isolation,
//! apply-during-turn, crash retry, and 10,000-entry WS open-to-first-page perf benchmark.

use roam_server::boot::{BootedServer, ListenSpec, ServerBootConfig, ServerPaths};
use roam_server::identity::{AuthSession, PersonRole, wall_now_ms};
use roam_server::lease::PeerAuthPolicy;
use roam_server::providers::{ProviderKind, RegisterApiKeyParams};
use roam_server::session::{
    CreateSessionInput, ForkSessionInput, HistoryEntry, MoveSessionInput, SESSION_THING_KIND, SESSION_WS_SUBPROTOCOL,
    SessionAccessAction, SessionDefaults, SessionStatus, SessionWorkspaceError, SessionWsEvent, SubmitPromptInput,
    UpdateSessionSettingsInput,
};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use websocket::{Message, MessageDecoder};

fn make_short_tempdir() -> TempDir {
    for var in ["XDG_RUNTIME_DIR", "ULTRON_TMPDIR"] {
        if let Some(val) = std::env::var_os(var) {
            let path = PathBuf::from(val);
            if path.is_dir() && path.as_os_str().len() < 48 {
                let td = TempDir::new_in(path).expect("tempdir in runtime");
                fs::set_permissions(td.path(), fs::Permissions::from_mode(0o700)).expect("chmod td");
                return td;
            }
        }
    }
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    fs::create_dir_all(&base).expect("mkdir target tmpdir");
    let td = TempDir::new_in(&base).expect("tempdir");
    fs::set_permissions(td.path(), fs::Permissions::from_mode(0o700)).expect("chmod td");
    td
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
        build: Some("test-pr33".to_owned()),
        epoch: Some(1),
        supervisor_pid: None,
        no_open: true,
        auth: PeerAuthPolicy::current_user(),
        config: None,
    };
    BootedServer::boot(cfg).await.expect("boot roam-server")
}

fn mint_owner_auth(server: &BootedServer) -> (AuthSession, String) {
    let now = wall_now_ms();
    let person = server
        .identity()
        .create_person("Owner", PersonRole::Owner, now)
        .expect("create owner");
    let issued = server
        .identity()
        .issue_sign_in(&person.person_id, "test-owner", "browser", None, now)
        .expect("issue owner sign-in");
    (issued.session, issued.token)
}

fn mint_member_auth(server: &BootedServer, _owner: &AuthSession, name: &str) -> (AuthSession, String) {
    let now = wall_now_ms();
    let person = server
        .identity()
        .create_person(name, PersonRole::Member, now)
        .expect("create member");
    let issued = server
        .identity()
        .issue_sign_in(&person.person_id, "test-member", "browser", None, now)
        .expect("issue member sign-in");
    assert_eq!(issued.session.role, PersonRole::Member);
    (issued.session, issued.token)
}

fn register_test_provider(server: &BootedServer, person_id: &str) -> String {
    let account_id = format!("acct-{person_id}");
    server
        .providers()
        .register_api_key_account(RegisterApiKeyParams {
            person_id: person_id.to_owned(),
            account_id: account_id.clone(),
            provider_kind: ProviderKind::AnthropicMessages,
            label: "Test Anthropic".to_owned(),
            api_key: "sk-ant-test-key".to_owned(),
            endpoint_url: Some("https://api.anthropic.example/v1".to_owned()),
        })
        .expect("register provider account");
    server
        .providers()
        .select_model(person_id, &account_id, "claude-sonnet-4-5")
        .expect("select default model");
    account_id
}

#[tokio::test]
async fn session_lifecycle_restart_persistence_and_fork() {
    let tmp = make_short_tempdir();
    let session_id: String;
    let owner_token: String;
    let forked_id: String;

    {
        let server = boot_test_server(&tmp).await;
        let (owner, tok) = mint_owner_auth(&server);
        owner_token = tok;
        register_test_provider(&server, &owner.person_id);

        server
            .sessions()
            .set_defaults(
                &owner,
                SessionDefaults {
                    scope_id: "proj-alpha".to_owned(),
                    model: Some("claude-sonnet-4-5".to_owned()),
                    account_id: None,
                    folder_path: Some("/repo/alpha".to_owned()),
                    machine: Some("devbox".to_owned()),
                    is_private: false,
                    updated_at_ms: 0,
                    updated_by: String::new(),
                },
            )
            .expect("set defaults");

        let created = server
            .sessions()
            .create_session(
                &owner,
                CreateSessionInput {
                    name: "Alpha Session".to_owned(),
                    workspace_id: Some("proj-alpha".to_owned()),
                    ..Default::default()
                },
            )
            .expect("create session");
        assert_eq!(created.kind, SESSION_THING_KIND);
        assert_eq!(created.placement.folder_path, "/repo/alpha");
        assert_eq!(created.model.as_deref(), Some("claude-sonnet-4-5"));
        session_id = created.id.clone();

        let r1 = server
            .sessions()
            .submit_prompt(
                &session_id,
                &owner,
                SubmitPromptInput {
                    prompt: "first prompt".to_owned(),
                    submit_id: Some("sub-1".to_owned()),
                    ..Default::default()
                },
            )
            .await
            .expect("submit 1");
        assert!(!r1.deduplicated);
        assert_eq!(r1.status, "completed");

        let r2 = server
            .sessions()
            .submit_prompt(
                &session_id,
                &owner,
                SubmitPromptInput {
                    prompt: "second prompt".to_owned(),
                    submit_id: Some("sub-2".to_owned()),
                    ..Default::default()
                },
            )
            .await
            .expect("submit 2");
        assert_eq!(r2.status, "completed");

        let forked = server
            .sessions()
            .fork_session(
                &session_id,
                &owner,
                ForkSessionInput {
                    name: Some("Alpha Fork".to_owned()),
                    up_to_seq: Some(2),
                    ..Default::default()
                },
            )
            .expect("fork session");
        assert_eq!(forked.forked_from_session_id.as_deref(), Some(session_id.as_str()));
        assert_eq!(forked.forked_at_seq, Some(2));
        assert_eq!(forked.active_epoch, 1);
        forked_id = forked.id;

        server.shutdown().await;
    }

    // Restart server on the same data_dir and verify exact branch, history, and settings survive.
    let server2 = boot_test_server(&tmp).await;
    let owner2 = server2
        .identity()
        .authenticate_bearer(&owner_token, None, wall_now_ms())
        .expect("re-auth after restart");

    let resumed = server2
        .sessions()
        .resume_session(&session_id, &owner2)
        .expect("resume after restart");
    assert_eq!(resumed.session.name, "Alpha Session");
    assert_eq!(resumed.session.active_branch_id, "main");
    assert_eq!(resumed.session.placement.folder_path, "/repo/alpha");
    assert_eq!(resumed.session.model.as_deref(), Some("claude-sonnet-4-5"));
    assert_eq!(resumed.recent_history.total_entries, 4);

    let fork_view = server2
        .sessions()
        .get_conversation_view(&forked_id, &owner2, None)
        .expect("fork view after restart");
    assert_eq!(fork_view.recent_history.total_entries, 2);
    assert_eq!(
        fork_view.recent_history.entries[0].content,
        resumed.recent_history.entries[0].content
    );
    assert_eq!(
        fork_view.recent_history.entries[1].content,
        resumed.recent_history.entries[1].content
    );

    server2.shutdown().await;
}

#[tokio::test]
async fn session_dedup_fifo_queue_mid_turn_model_switch_and_provider_refusal() {
    let tmp = make_short_tempdir();
    let server = boot_test_server(&tmp).await;
    let (owner, _) = mint_owner_auth(&server);

    let sess = server
        .sessions()
        .create_session(
            &owner,
            CreateSessionInput {
                name: "Queue & Provider".to_owned(),
                ..Default::default()
            },
        )
        .expect("create");

    // 1. Refuse cleanly when no provider/account is configured.
    let no_prov = server
        .sessions()
        .submit_prompt(
            &sess.id,
            &owner,
            SubmitPromptInput {
                prompt: "should fail".to_owned(),
                ..Default::default()
            },
        )
        .await;
    assert!(matches!(no_prov, Err(SessionWorkspaceError::NoProvider(_))));

    // 2. Register provider and verify duplicate submit deduplication.
    let acct_id = register_test_provider(&server, &owner.person_id);
    let r1 = server
        .sessions()
        .submit_prompt(
            &sess.id,
            &owner,
            SubmitPromptInput {
                prompt: "idempotent".to_owned(),
                submit_id: Some("dup-key-1".to_owned()),
                ..Default::default()
            },
        )
        .await
        .expect("first submit");
    let r1_dup = server
        .sessions()
        .submit_prompt(
            &sess.id,
            &owner,
            SubmitPromptInput {
                prompt: "idempotent".to_owned(),
                submit_id: Some("dup-key-1".to_owned()),
                ..Default::default()
            },
        )
        .await
        .expect("dup submit");
    assert!(r1_dup.deduplicated);
    assert_eq!(r1_dup.turn_id, r1.turn_id);

    // 3. Concurrent submit while turn runs enqueues FIFO, plus mid-turn model switch applies to queued turn.
    let (_sync_sub, mut sync_rx, _) = server
        .sessions()
        .register_subscriber(&sess.id, &owner)
        .expect("sub for sync");
    let mgr_bg = Arc::clone(server.sessions());
    let sid_bg = sess.id.clone();
    let owner_bg = owner.clone();
    let slow_task = tokio::spawn(async move {
        mgr_bg
            .submit_prompt(
                &sid_bg,
                &owner_bg,
                SubmitPromptInput {
                    prompt: "slow turn".to_owned(),
                    submit_id: Some("slow-1".to_owned()),
                    simulate_delay_ms: Some(150),
                    ..Default::default()
                },
            )
            .await
    });
    while let Ok(ev) = sync_rx.recv().await {
        if matches!(ev, SessionWsEvent::HistoryAppended { ref entry, .. } if entry.role == "user") {
            break;
        }
    }

    // Mid-turn model switch while slow_task is active.
    server
        .sessions()
        .update_settings(
            &sess.id,
            &owner,
            UpdateSessionSettingsInput {
                model: Some("claude-opus-4-1".to_owned()),
                ..Default::default()
            },
        )
        .expect("mid-turn model switch");

    let queued_receipt = server
        .sessions()
        .submit_prompt(
            &sess.id,
            &owner,
            SubmitPromptInput {
                prompt: "queued follow-up".to_owned(),
                submit_id: Some("queued-1".to_owned()),
                ..Default::default()
            },
        )
        .await
        .expect("queued submit");
    assert!(queued_receipt.queued);

    let slow_res = slow_task.await.expect("join slow").expect("slow ok");
    assert_eq!(slow_res.status, "completed");

    let view = server
        .sessions()
        .get_conversation_view(&sess.id, &owner, Some(20))
        .expect("view after drain");
    assert!(view.queue.is_empty());
    let last_asst = view
        .recent_history
        .entries
        .iter()
        .rev()
        .find(|e| e.role == "assistant")
        .expect("last assistant entry");
    assert_eq!(last_asst.model.as_deref(), Some("claude-opus-4-1"));

    // 4. Revoked account refuses submit cleanly.
    server
        .providers()
        .revoke_account(&owner.person_id, &acct_id)
        .expect("revoke account");
    let revoked_res = server
        .sessions()
        .submit_prompt(
            &sess.id,
            &owner,
            SubmitPromptInput {
                prompt: "after revoke".to_owned(),
                ..Default::default()
            },
        )
        .await;
    assert!(matches!(
        revoked_res,
        Err(SessionWorkspaceError::ProviderRevoked(_) | SessionWorkspaceError::NoProvider(_))
    ));

    server.shutdown().await;
}

#[tokio::test]
async fn session_private_move_access_cancel_apply_crash_and_ordered_removal() {
    let tmp = make_short_tempdir();
    let server = boot_test_server(&tmp).await;
    let (owner, _) = mint_owner_auth(&server);
    let (member, _) = mint_member_auth(&server, &owner, "Bob");
    register_test_provider(&server, &owner.person_id);

    let s1 = server
        .sessions()
        .create_session(
            &owner,
            CreateSessionInput {
                name: "Primary".to_owned(),
                ..Default::default()
            },
        )
        .expect("create s1");
    let s2 = server
        .sessions()
        .create_session(
            &owner,
            CreateSessionInput {
                name: "Sibling".to_owned(),
                ..Default::default()
            },
        )
        .expect("create s2");

    // Member can view/subscribe to shared s1, but cannot apply or remove.
    assert!(
        server
            .sessions()
            .check_access(&s1.id, &member, SessionAccessAction::Subscribe)
            .expect("access")
            .allowed
    );
    assert!(
        !server
            .sessions()
            .check_access(&s1.id, &member, SessionAccessAction::Apply)
            .expect("access")
            .allowed
    );

    let (_sub_id, mut member_rx, _) = server
        .sessions()
        .register_subscriber(&s1.id, &member)
        .expect("member subscribe");

    // Private move tightens SessionAccess immediately and fences member subscriber.
    let moved = server
        .sessions()
        .move_session(
            &s1.id,
            &owner,
            MoveSessionInput {
                is_private: Some(true),
                ..Default::default()
            },
        )
        .expect("private move");
    assert!(moved.placement.is_private);
    assert!(
        !server
            .sessions()
            .check_access(&s1.id, &member, SessionAccessAction::View)
            .expect("access after private")
            .allowed
    );
    let ev = member_rx.try_recv().expect("access revoked event");
    assert!(matches!(ev, SessionWsEvent::AccessRevoked { .. }));

    // Apply during an active turn rotates epoch cleanly without corrupting in-flight turn.
    let (_apply_sub, mut apply_rx, _) = server
        .sessions()
        .register_subscriber(&s1.id, &owner)
        .expect("sub for apply sync");
    let mgr_bg = Arc::clone(server.sessions());
    let sid_bg = s1.id.clone();
    let owner_bg = owner.clone();
    let turn_task = tokio::spawn(async move {
        mgr_bg
            .submit_prompt(
                &sid_bg,
                &owner_bg,
                SubmitPromptInput {
                    prompt: "during apply".to_owned(),
                    simulate_delay_ms: Some(120),
                    ..Default::default()
                },
            )
            .await
    });
    while let Ok(ev) = apply_rx.recv().await {
        if matches!(ev, SessionWsEvent::HistoryAppended { ref entry, .. } if entry.role == "user") {
            break;
        }
    }
    let apply_rep = server
        .sessions()
        .apply_plugin_change(&s1.id, &owner)
        .expect("apply during turn");
    assert!(apply_rep.in_flight_preserved);
    assert_eq!(apply_rep.new_epoch, apply_rep.old_epoch + 1);
    let turn_res = turn_task.await.expect("join").expect("turn ok");
    assert_eq!(turn_res.status, "completed");

    // Cancellation during active turn.
    let mgr_c = Arc::clone(server.sessions());
    let sid_c = s1.id.clone();
    let owner_c = owner.clone();
    let cancel_task = tokio::spawn(async move {
        mgr_c
            .submit_prompt(
                &sid_c,
                &owner_c,
                SubmitPromptInput {
                    prompt: "will cancel".to_owned(),
                    simulate_delay_ms: Some(180),
                    ..Default::default()
                },
            )
            .await
    });
    while let Ok(ev) = apply_rx.recv().await {
        if matches!(ev, SessionWsEvent::HistoryAppended { ref entry, .. } if entry.content == "will cancel") {
            break;
        }
    }
    let cancelled_id = server
        .sessions()
        .cancel_turn(&s1.id, &owner, "operator_stop")
        .expect("cancel turn");
    assert!(cancelled_id.is_some());
    let cancel_res = cancel_task.await.expect("join cancel").expect("cancel ok");
    assert_eq!(cancel_res.status, "cancelled");

    // Crash retry on resume.
    server
        .sessions()
        .simulate_crash_in_flight(&s1.id, "crashed-turn-99")
        .expect("simulate crash");
    let recovered = server.sessions().resume_session(&s1.id, &owner).expect("resume crash");
    assert!(recovered.session.in_flight_turn_id.is_none());
    assert!(
        recovered
            .recent_history
            .entries
            .iter()
            .any(|e| e.content.contains("crashed-turn-99"))
    );

    // Ordered removal hooks + held resources + sibling isolation.
    let hook_log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    for (order, name) in [(30, "hook-c"), (10, "hook-a"), (20, "hook-b")] {
        let log = Arc::clone(&hook_log);
        let label = name.to_owned();
        server.sessions().register_removal_hook(
            order,
            name,
            Arc::new(move |_| {
                if let Ok(mut g) = log.lock() {
                    g.push(label.clone());
                }
            }),
        );
    }
    let _h1 = server
        .sessions()
        .acquire_hold(&s1.id, &owner, "agent", "lease-1")
        .expect("hold s1");
    let _h2 = server
        .sessions()
        .acquire_hold(&s2.id, &owner, "agent", "lease-sibling")
        .expect("hold s2");

    let rem = server
        .sessions()
        .remove_session(&s1.id, &owner)
        .await
        .expect("remove s1");
    assert_eq!(rem.hooks_executed, vec!["hook-a", "hook-b", "hook-c"]);
    assert!(rem.worker_stopped);
    assert_eq!(rem.holds_released, 1);
    assert!(
        server
            .sessions()
            .storage()
            .list_active_holds(&s1.id)
            .expect("holds s1")
            .is_empty()
    );
    let removed_rec = server
        .sessions()
        .storage()
        .get_session(&s1.id)
        .expect("get s1")
        .expect("s1 row");
    assert_eq!(removed_rec.status, SessionStatus::Removed);
    assert_eq!(removed_rec.active_epoch, 0);

    // Sibling s2 is completely untouched.
    let s2_view = server
        .sessions()
        .get_conversation_view(&s2.id, &owner, None)
        .expect("sibling view");
    assert_eq!(s2_view.session.status, SessionStatus::Active);
    assert_eq!(s2_view.session.active_epoch, 1);
    assert_eq!(s2_view.holds.len(), 1);

    server.shutdown().await;
}

#[tokio::test]
async fn session_ten_thousand_entry_ws_open_to_first_page_perf() {
    let tmp = make_short_tempdir();
    let server = boot_test_server(&tmp).await;
    let (owner, token) = mint_owner_auth(&server);

    let sess = server
        .sessions()
        .create_session(
            &owner,
            CreateSessionInput {
                name: "Bench 10k".to_owned(),
                ..Default::default()
            },
        )
        .expect("create bench session");

    let mut batch = Vec::with_capacity(10_000);
    let base_ts = wall_now_ms();
    for i in 0..10_000u64 {
        batch.push(HistoryEntry {
            seq: 0,
            entry_id: format!("bench-e-{i}"),
            session_id: sess.id.clone(),
            branch_id: "main".to_owned(),
            turn_id: Some(format!("t-{}", i / 2)),
            epoch: 1,
            role: if i % 2 == 0 { "user" } else { "assistant" }.to_owned(),
            content: format!("entry payload #{i} for 10k paged WS benchmark"),
            model: Some("claude-sonnet-4-5".to_owned()),
            submit_id: None,
            created_at_ms: base_ts + i,
        });
    }
    let seeded = server
        .sessions()
        .storage()
        .seed_history_entries(&sess.id, &batch)
        .expect("seed 10k entries");
    assert_eq!(seeded, 10_000);

    let addr = format!("127.0.0.1:{}", server.port());
    let mut samples_ms = Vec::with_capacity(25);
    for _ in 0..25 {
        let t0 = Instant::now();
        let mut stream = TcpStream::connect(&addr).await.expect("connect ws");
        let req = format!(
            "GET /_ultron-roam/sessions/{}/ws?limit=50 HTTP/1.1\r\n\
             Host: {addr}\r\n\
             Origin: http://{addr}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Protocol: {SESSION_WS_SUBPROTOCOL}, pi.token.{token}\r\n\r\n",
            sess.id
        );
        stream.write_all(req.as_bytes()).await.expect("send upgrade");

        let mut buf = Vec::with_capacity(8192);
        let mut tmp_buf = [0u8; 4096];
        let header_end = loop {
            let n = stream.read(&mut tmp_buf).await.expect("read upgrade");
            assert!(n > 0, "unexpected EOF before 101");
            buf.extend_from_slice(&tmp_buf[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let header_str = String::from_utf8_lossy(&buf[..header_end]);
        assert!(header_str.starts_with("HTTP/1.1 101"), "expected 101, got {header_str}");

        let mut decoder = MessageDecoder::client(256 * 1024);
        let mut first_msg = None;
        if header_end < buf.len() {
            for m in decoder.push(&buf[header_end..]).expect("decode tail") {
                if let Message::Text(t) = m {
                    first_msg = Some(t);
                    break;
                }
            }
        }
        while first_msg.is_none() {
            let n = stream.read(&mut tmp_buf).await.expect("read first page");
            assert!(n > 0, "unexpected EOF before first-page");
            for m in decoder.push(&tmp_buf[..n]).expect("decode frame") {
                if let Message::Text(t) = m {
                    first_msg = Some(t);
                    break;
                }
            }
        }
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let ev: SessionWsEvent = serde_json::from_str(&first_msg.expect("first msg")).expect("parse ws event");
        match ev {
            SessionWsEvent::FirstPage { page, .. } => {
                assert_eq!(page.total_entries, 10_000);
                assert_eq!(page.entries.len(), 50);
                assert!(page.has_more);
                assert_eq!(page.entries.last().map(|e| e.seq), Some(10_000));
            }
            other => panic!("expected FirstPage, got {other:?}"),
        }
        samples_ms.push(elapsed_ms);
    }

    samples_ms.sort_by(f64::total_cmp);
    let p50 = samples_ms[samples_ms.len() / 2];
    let p95 = samples_ms[(samples_ms.len() * 95) / 100];
    println!(
        "PR-33 10,000-entry WS open-to-first-page perf (n={}): p50={p50:.2} ms, p95={p95:.2} ms (cap <= 750.0 ms)",
        samples_ms.len()
    );
    assert!(p95 <= 750.0, "p95 {p95:.2} ms exceeded 750.0 ms cap");

    server.shutdown().await;
}
