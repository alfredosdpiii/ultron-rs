use roam_core::ports::session_storage::{
    DurableBackingMode, MAIN_BRANCH, SessionStoragePort, StoragePortError, StorageWriteOp, ns,
};
use roam_data::link::WsConfig;
use roam_data::reactor::{ChordReactor, ReactorConfig};
use roam_server::http::HttpRouter;
use roam_server::identity::{IdentityStore, PersonRole};
use roam_server::origin::{HostPolicy, SharedHostPolicy, SignInLinks};
use roam_server::things_admin::ShareRole;
use roam_server::turn::{
    EpochFence, FnToolHandler, HARNESS_STATE_PATH, HARNESS_TURN_PATH, HARNESS_WS_PATH, HARNESS_WS_SUBPROTOCOL,
    HarnessStreamEvent, ImageInput, ProviderChunk, QueuedInputKind, RoamSessionStorage, ScriptedProvider,
    SessionAccessContext, StartTurnInput, ThingHarness, ThingToolRegistry, ToolCallOutcome, ToolCallRequest,
    ToolDefinition, ToolDispatcher, TurnDeadline, TurnDriver, TurnPart, TurnState, TurnUsage, fit_image_metadata,
    mount_harness_routes,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use websocket::{Message, MessageDecoder};

fn wall_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[test]
fn turn_storage_port_epoch_fencing_and_zero_legacy_session_journal() {
    let dir = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let db_path = dir.path().join("harness-turns.sqlite3");
    let fence = Arc::new(EpochFence::new(1));
    let store1 = RoamSessionStorage::open_file(&db_path, "sess-storage-1", ".", 1, Arc::clone(&fence))
        .expect("open store epoch 1");

    assert_eq!(store1.durable_backing_mode(), DurableBackingMode::ExternalDurableStore);
    assert_eq!(store1.metadata().backing_path, None);

    // Pending assistant messages are rejected at the storage boundary.
    let pending_op = StorageWriteOp::message_entry(
        "e-pending",
        None,
        json!({ "role": "assistant", "stopReason": "pending", "content": "..." }),
    );
    assert_eq!(
        store1.commit(&[pending_op]),
        Err(StoragePortError::PendingAssistantMessage)
    );

    let msg_id = store1
        .append_message(MAIN_BRANCH, json!({ "role": "user", "content": "hello durable" }))
        .expect("append user msg");
    assert!(store1.entry(&msg_id).expect("read entry").is_some());

    // Large output ref spilling (content-addressed).
    let big = vec![b'x'; 8192];
    let out_ref = store1.spill_large_output(&big, "text/plain").expect("spill");
    assert!(out_ref.digest.starts_with("sha256:"));
    assert_eq!(out_ref.byte_len, 8192);
    assert_eq!(store1.read_output_ref(&out_ref.digest).expect("read ref"), Some(big));

    // Advance worker epoch -> old handle is fenced off immediately (`InvEpochFencedAppend`).
    let epoch2 = fence.advance();
    assert_eq!(epoch2, 2);
    assert!(store1.is_handed_over());
    assert_eq!(
        store1.append_message(MAIN_BRANCH, json!({ "role": "user", "content": "stale write" })),
        Err(StoragePortError::Closed)
    );
    assert_eq!(fence.stale_rejections(), 1);

    // Reopen on epoch 2 and confirm deterministic replay with ZERO legacy `session_journal` files/tables.
    let store2 = RoamSessionStorage::open_file(&db_path, "sess-storage-1", ".", epoch2, Arc::clone(&fence))
        .expect("open store epoch 2");
    assert_eq!(store2.entries().expect("entries").len(), 1);

    for entry in std::fs::read_dir(dir.path()).expect("read_dir") {
        let name = entry.expect("dir entry").file_name().to_string_lossy().into_owned();
        assert!(
            !name.contains("session_journal") && !name.ends_with(".jsonl"),
            "unexpected legacy session_journal file: {name}"
        );
    }
    let conn = rusqlite::Connection::open(&db_path).expect("inspect sqlite");
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type='table'")
        .expect("prepare");
    let tables: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .expect("query")
        .filter_map(Result::ok)
        .collect();
    assert!(
        tables.iter().all(|t| !t.contains("session_journal")),
        "legacy session_journal table must never be created: {tables:?}"
    );
}

#[tokio::test]
async fn turn_tool_dispatcher_schema_reauth_dedup_and_deadlines() {
    let fence = Arc::new(EpochFence::new(1));
    let storage = RoamSessionStorage::open_in_memory("sess-tools", ".", 1, fence).expect("storage");
    let authorizer = Arc::new(roam_server::turn::DefaultToolAuthorizer::new());
    let registry = ThingToolRegistry::new(Arc::clone(&authorizer) as Arc<dyn roam_server::turn::ToolAccessAuthorizer>)
        .with_large_output_threshold(256);

    let exec_count = Arc::new(AtomicU64::new(0));
    let exec_counter = Arc::clone(&exec_count);
    registry
        .register(
            ToolDefinition {
                name: "test__side_effect".to_owned(),
                namespace: "thingTools".to_owned(),
                description: "test external effect".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "required": ["label"],
                    "properties": {
                        "label": { "type": "string" },
                        "big": { "type": "boolean" },
                        "sleepMs": { "type": "integer" }
                    },
                    "additionalProperties": false
                }),
                required_role: ShareRole::Editor,
                has_external_side_effect: true,
                default_timeout_ms: 500,
            },
            Arc::new(FnToolHandler::new(move |req, _cancel| {
                let counter = Arc::clone(&exec_counter);
                Box::pin(async move {
                    let n = counter.fetch_add(1, Ordering::AcqRel) + 1;
                    if let Some(ms) = req.arguments.get("sleepMs").and_then(Value::as_u64) {
                        tokio::time::sleep(Duration::from_millis(ms)).await;
                    }
                    if req.arguments.get("big").and_then(Value::as_bool) == Some(true) {
                        return Ok(json!({ "blob": "A".repeat(1024), "run": n }));
                    }
                    Ok(json!({ "ok": true, "run": n }))
                })
            })),
        )
        .expect("register tool");

    let (_tx, cancel_rx) = watch::channel(false);

    // 1. JSON Schema validation failure.
    let bad = registry
        .dispatch(
            &storage,
            ToolCallRequest {
                call_id: "call-schema-bad".to_owned(),
                turn_id: "t1".to_owned(),
                session_id: "sess-tools".to_owned(),
                tool_name: "test__side_effect".to_owned(),
                arguments: json!({ "unexpected": 123 }),
                caller_access: SessionAccessContext::default(),
                deadline_ms: None,
            },
            cancel_rx.clone(),
        )
        .await;
    assert!(matches!(bad, ToolCallOutcome::ValidationFailed { .. }));
    assert_eq!(exec_count.load(Ordering::Acquire), 0);

    // 2. Live per-call reauthorization denial (Viewer cannot run Editor tool).
    let viewer_access = SessionAccessContext {
        role: ShareRole::Viewer,
        ..SessionAccessContext::default()
    };
    let denied = registry
        .dispatch(
            &storage,
            ToolCallRequest {
                call_id: "call-denied".to_owned(),
                turn_id: "t1".to_owned(),
                session_id: "sess-tools".to_owned(),
                tool_name: "test__side_effect".to_owned(),
                arguments: json!({ "label": "x" }),
                caller_access: viewer_access,
                deadline_ms: None,
            },
            cancel_rx.clone(),
        )
        .await;
    assert!(matches!(denied, ToolCallOutcome::Denied { .. }));
    assert_eq!(exec_count.load(Ordering::Acquire), 0);

    // 3. Large output ref spill + idempotent deduplication by `call_id`.
    let req_ok = ToolCallRequest {
        call_id: "call-dedup-1".to_owned(),
        turn_id: "t1".to_owned(),
        session_id: "sess-tools".to_owned(),
        tool_name: "test__side_effect".to_owned(),
        arguments: json!({ "label": "big-out", "big": true }),
        caller_access: SessionAccessContext::default(),
        deadline_ms: None,
    };
    let first = registry.dispatch(&storage, req_ok.clone(), cancel_rx.clone()).await;
    let second = registry.dispatch(&storage, req_ok, cancel_rx.clone()).await;
    assert_eq!(first, second);
    assert_eq!(exec_count.load(Ordering::Acquire), 1);
    match first {
        ToolCallOutcome::Succeeded {
            output_ref: Some(oref), ..
        } => {
            assert!(oref.digest.starts_with("sha256:"));
            assert!(storage.read_output_ref(&oref.digest).expect("read ref").is_some());
        }
        other => panic!("expected Succeeded with spilled OutputRef, got {other:?}"),
    }

    // 4. Deadline timeout on external side-effect tool -> `AmbiguousSideEffect`.
    let timed = registry
        .dispatch(
            &storage,
            ToolCallRequest {
                call_id: "call-timeout".to_owned(),
                turn_id: "t1".to_owned(),
                session_id: "sess-tools".to_owned(),
                tool_name: "test__side_effect".to_owned(),
                arguments: json!({ "label": "slow", "sleepMs": 200 }),
                caller_access: SessionAccessContext::default(),
                deadline_ms: Some(25),
            },
            cancel_rx.clone(),
        )
        .await;
    assert!(matches!(timed, ToolCallOutcome::AmbiguousSideEffect { .. }));

    // 5. Live work-lease revocation blocks subsequent calls.
    authorizer.revoke_work_lease("work-default");
    let revoked = registry
        .dispatch(
            &storage,
            ToolCallRequest {
                call_id: "call-after-revoke".to_owned(),
                turn_id: "t1".to_owned(),
                session_id: "sess-tools".to_owned(),
                tool_name: "test__side_effect".to_owned(),
                arguments: json!({ "label": "blocked" }),
                caller_access: SessionAccessContext::default(),
                deadline_ms: None,
            },
            cancel_rx,
        )
        .await;
    assert!(matches!(revoked, ToolCallOutcome::Denied { .. }));
}

#[tokio::test]
async fn turn_image_fitting_compaction_and_usage_provenance() {
    let fit = fit_image_metadata(3136, 1568, 1568);
    assert_eq!(fit.fitted_width, 1568);
    assert_eq!(fit.fitted_height, 784);
    assert!(fit.estimated_tokens > 0);

    let driver = TurnDriver::open_in_memory("sess-prov", ".").expect("driver");
    driver
        .enqueue_input(QueuedInputKind::Steering, "be concise")
        .expect("enqueue steering");
    driver
        .enqueue_input(QueuedInputKind::FollowUp, "next check tests")
        .expect("enqueue followup");

    let provider = ScriptedProvider::new(
        "fixture://prov",
        vec![
            ProviderChunk::ThinkingDelta {
                text: "planning".to_owned(),
            },
            ProviderChunk::TextDelta {
                text: "hello ".to_owned(),
            },
            ProviderChunk::ToolCall {
                call_id: "c-echo-1".to_owned(),
                tool_name: "pi__things__echo".to_owned(),
                arguments: json!({ "message": "ping" }),
            },
            ProviderChunk::TextDelta {
                text: "world".to_owned(),
            },
            ProviderChunk::Usage {
                usage: TurnUsage {
                    input_tokens: 42,
                    output_tokens: 18,
                    cache_read_tokens: 5,
                    cache_write_tokens: 0,
                },
            },
            ProviderChunk::Stop {
                reason: "end_turn".to_owned(),
            },
        ],
    );

    let prov = driver
        .run_turn(
            &provider,
            StartTurnInput {
                model: "fixture-v1".to_owned(),
                prompt: "say hello".to_owned(),
                deadline: TurnDeadline::default(),
                access: SessionAccessContext::default(),
                image: Some(ImageInput {
                    mime_type: "image/png".to_owned(),
                    width: 3136,
                    height: 1568,
                    byte_len: 120_000,
                    max_edge_px: Some(1568),
                }),
            },
        )
        .await
        .expect("run_turn");

    assert_eq!(prov.state, TurnState::Completed);
    assert_eq!(prov.worker_epoch, 1);
    assert!(prov.first_provider_byte_ms.is_some());
    assert!(prov.first_ws_part_ms.is_some());

    let marker = driver.compact("compacted turn 1").expect("compact");
    assert!(!marker.entry_id.is_empty());

    let snap = driver.snapshot();
    assert_eq!(snap.usage_total.input_tokens, 42);
    assert_eq!(snap.usage_total.output_tokens, 18);
    assert_eq!(snap.compactions.len(), 1);
    assert!(
        snap.queued_inputs
            .iter()
            .any(|q| q.kind == QueuedInputKind::Steering && q.drained)
    );
    assert!(
        snap.queued_inputs
            .iter()
            .any(|q| q.kind == QueuedInputKind::FollowUp && !q.drained)
    );
    assert!(snap.parts.iter().any(|p| matches!(p, TurnPart::ImageAttachment { .. })));
}

#[tokio::test]
async fn turn_cancel_mid_tool_ambiguous_side_effect_and_replay_without_rerun() {
    let dir = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let db_path = dir.path().join("replay.sqlite3");
    let driver = Arc::new(TurnDriver::open_file(&db_path, "sess-cancel", ".").expect("driver"));

    let external_runs = Arc::new(AtomicU64::new(0));
    let runs_clone = Arc::clone(&external_runs);
    driver
        .tools()
        .register(
            ToolDefinition {
                name: "ext__slow_write".to_owned(),
                namespace: "thingTools".to_owned(),
                description: "slow external write".to_owned(),
                input_schema: json!({ "type": "object", "required": ["k"], "properties": { "k": { "type": "string" } } }),
                required_role: ShareRole::Editor,
                has_external_side_effect: true,
                default_timeout_ms: 10_000,
            },
            Arc::new(FnToolHandler::new(move |_req, mut cancel| {
                let runs = Arc::clone(&runs_clone);
                Box::pin(async move {
                    runs.fetch_add(1, Ordering::AcqRel);
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(5)) => Ok(json!({"done": true})),
                        _ = cancel.changed() => Err("cancelled".to_owned()),
                    }
                })
            })),
        )
        .expect("register");

    let provider = ScriptedProvider::new(
        "fixture://slow",
        vec![
            ProviderChunk::TextDelta {
                text: "starting ".to_owned(),
            },
            ProviderChunk::ToolCall {
                call_id: "call-ext-1".to_owned(),
                tool_name: "ext__slow_write".to_owned(),
                arguments: json!({ "k": "v1" }),
            },
            ProviderChunk::TextDelta {
                text: "should-never-appear-after-cancel".to_owned(),
            },
        ],
    );

    let drv_task = Arc::clone(&driver);
    let handle = tokio::spawn(async move {
        drv_task
            .run_turn(
                &provider,
                StartTurnInput {
                    model: "fixture-v1".to_owned(),
                    prompt: "write external".to_owned(),
                    deadline: TurnDeadline::default(),
                    access: SessionAccessContext::default(),
                    image: None,
                },
            )
            .await
    });

    // Wait until the external tool has started executing.
    for _ in 0..100 {
        if external_runs.load(Ordering::Acquire) >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(external_runs.load(Ordering::Acquire), 1);

    let cancelled_id = driver.cancel_active_turn("operator abort mid-tool").expect("cancel");
    assert!(cancelled_id.is_some());
    let prov = handle.await.expect("join").expect("turn result");
    assert_eq!(prov.state, TurnState::Cancelled);

    // Reopen worker -> rotates epoch, replays exact transcript, never re-runs external effect.
    let old_storage = driver.storage();
    let (new_epoch, _recovered, replayed) = driver.reopen_worker().expect("reopen");
    assert_eq!(new_epoch, 2);
    assert!(old_storage.is_handed_over());

    let tool_results: Vec<&ToolCallOutcome> = replayed
        .parts
        .iter()
        .filter_map(|p| match p {
            TurnPart::ToolResult { call_id, outcome, .. } if call_id == "call-ext-1" => Some(outcome),
            _ => None,
        })
        .collect();
    assert_eq!(
        tool_results.len(),
        1,
        "must have exactly one terminal result per accepted call"
    );
    assert!(matches!(tool_results[0], ToolCallOutcome::AmbiguousSideEffect { .. }));
    assert!(
        !replayed
            .parts
            .iter()
            .any(|p| matches!(p, TurnPart::TextDelta { text, .. } if text.contains("should-never-appear"))),
        "no post-cancel writes permitted"
    );

    // Re-dispatching the same `call_id` after reopen returns the cached `AmbiguousSideEffect` without re-running!
    let (_tx, cancel_rx) = watch::channel(false);
    let cached = driver
        .tools()
        .dispatch(
            &driver.storage(),
            ToolCallRequest {
                call_id: "call-ext-1".to_owned(),
                turn_id: prov.turn_id,
                session_id: "sess-cancel".to_owned(),
                tool_name: "ext__slow_write".to_owned(),
                arguments: json!({ "k": "v1" }),
                caller_access: SessionAccessContext::default(),
                deadline_ms: None,
            },
            cancel_rx,
        )
        .await;
    assert!(matches!(cached, ToolCallOutcome::AmbiguousSideEffect { .. }));
    assert_eq!(
        external_runs.load(Ordering::Acquire),
        1,
        "external effect must never re-run on replay"
    );
    assert!(
        driver
            .storage()
            .value(ns::OP_RESULT, "call-ext-1")
            .expect("read")
            .is_some()
    );
}

async fn spawn_mock_sse_provider() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock provider");
    let addr = listener.local_addr().expect("local_addr");
    let url = format!("http://{addr}/stream");
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let _ = stream.set_nodelay(true);
                let mut reader = BufReader::new(&mut stream);
                let mut content_len = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(rest) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        content_len = rest.trim().parse().unwrap_or(0);
                    }
                }
                if content_len > 0 {
                    let mut body = vec![0u8; content_len];
                    let _ = reader.read_exact(&mut body).await;
                }
                let chunks = [
                    json!({ "type": "text_delta", "text": "hello-stream" }),
                    json!({ "type": "usage", "usage": { "inputTokens": 10, "outputTokens": 4 } }),
                    json!({ "type": "stop", "reason": "end_turn" }),
                ];
                let mut resp =
                    String::from("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n");
                for c in chunks {
                    resp.push_str("data: ");
                    resp.push_str(&c.to_string());
                    resp.push_str("\n\n");
                }
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.flush().await;
            });
        }
    });
    (url, task)
}

async fn http_json_post(addr: std::net::SocketAddr, path: &str, token: &str, body: &Value) -> Value {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let _ = stream.set_nodelay(true);
    let payload = serde_json::to_vec(body).expect("json");
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        addr.port(),
        payload.len()
    );
    stream.write_all(req.as_bytes()).await.expect("write req");
    stream.write_all(&payload).await.expect("write body");
    let mut resp = Vec::new();
    stream.read_to_end(&mut resp).await.expect("read resp");
    let text = String::from_utf8_lossy(&resp);
    let (_, body_str) = text.split_once("\r\n\r\n").expect("http split");
    serde_json::from_str(body_str).expect("parse json body")
}

#[tokio::test]
async fn harness_http_ws_live_streaming_and_100_turn_latency_p95_under_100ms() {
    let dir = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let (provider_url, provider_task) = spawn_mock_sse_provider().await;

    let identity = Arc::new(IdentityStore::open_in_memory().expect("identity"));
    let now = roam_server::identity::wall_now_ms();
    let owner = identity.ensure_owner("Bench Owner", now).expect("owner");
    let (_, owner_link_tok, _) = identity.mint_owner_link(now).expect("mint link");
    let issued = identity
        .redeem_owner_link(&owner_link_tok, "Bench Owner", now)
        .expect("redeem");
    assert_eq!(owner.role, PersonRole::Owner);

    let router = Arc::new(HttpRouter::new_with_identity(
        SharedHostPolicy::new(HostPolicy::default(), Arc::new(SignInLinks::default())),
        ChordReactor::new(ReactorConfig::standard()),
        WsConfig::chord(),
        Arc::clone(&identity),
    ));
    let harness = Arc::new(ThingHarness::new(dir.path().to_path_buf()));
    router.attach_harness(Arc::clone(&harness));
    mount_harness_routes(&router, Arc::clone(&harness), Arc::clone(&identity));

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind router");
    let addr = listener.local_addr().expect("addr");
    let router_srv = Arc::clone(&router);
    let srv_task = tokio::spawn(async move {
        loop {
            let Ok((stream, peer)) = listener.accept().await else {
                break;
            };
            let r = Arc::clone(&router_srv);
            tokio::spawn(async move {
                r.handle_connection(stream, peer, addr).await;
            });
        }
    });

    // Connect a real RFC 6455 WebSocket client to `/_ultron-roam/harness/ws?sessionId=bench-sess`.
    let mut ws_stream = TcpStream::connect(addr).await.expect("ws connect");
    let _ = ws_stream.set_nodelay(true);
    let hs_req = format!(
        "GET {HARNESS_WS_PATH}?sessionId=bench-sess HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: {HARNESS_WS_SUBPROTOCOL}\r\nAuthorization: Bearer {tok}\r\n\r\n",
        port = addr.port(),
        tok = issued.token
    );
    ws_stream.write_all(hs_req.as_bytes()).await.expect("ws hs write");
    let mut hs_buf = vec![0u8; 4096];
    let mut hs_len = 0usize;
    let leftover = loop {
        let n = ws_stream.read(&mut hs_buf[hs_len..]).await.expect("ws hs read");
        assert!(n > 0);
        hs_len += n;
        if let Some(pos) = hs_buf[..hs_len].windows(4).position(|w| w == b"\r\n\r\n") {
            let head = std::str::from_utf8(&hs_buf[..pos + 4]).expect("head utf8");
            assert!(head.contains("101 Switching Protocols"), "unexpected ws head: {head}");
            break hs_buf[pos + 4..hs_len].to_vec();
        }
    };

    let (mut ws_read, _ws_write) = ws_stream.into_split();
    let (lat_tx, mut lat_rx) = tokio::sync::mpsc::channel::<f64>(256);
    let ws_reader_task = tokio::spawn(async move {
        let mut decoder = MessageDecoder::client(256 * 1024);
        let mut seen_turns: HashMap<String, bool> = HashMap::new();
        let mut pending = leftover;
        let mut buf = [0u8; 4096];
        loop {
            let chunk = if !pending.is_empty() {
                std::mem::take(&mut pending)
            } else {
                match ws_read.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => buf[..n].to_vec(),
                }
            };
            if let Ok(msgs) = decoder.push(&chunk) {
                let recv_ms = wall_now_ms();
                for msg in msgs {
                    if let Message::Text(txt) = msg
                        && let Ok(HarnessStreamEvent::Part {
                            turn_id,
                            first_provider_byte_ms: Some(first_byte_ms),
                            ..
                        }) = serde_json::from_str::<HarnessStreamEvent>(&txt)
                        && seen_turns.insert(turn_id, true).is_none()
                    {
                        let latency_ms = (recv_ms - first_byte_ms).max(0) as f64;
                        let _ = lat_tx.send(latency_ms).await;
                    }
                }
            }
        }
    });

    // Run 100 fixture turns and measure correlated first-provider-byte -> first-WS-part latency.
    let mut latencies_ms = Vec::with_capacity(100);
    for i in 0..100 {
        let res = http_json_post(
            addr,
            HARNESS_TURN_PATH,
            &issued.token,
            &json!({
                "sessionId": "bench-sess",
                "providerUrl": provider_url,
                "model": "fixture-stream-1",
                "prompt": format!("turn-{i}"),
            }),
        )
        .await;
        assert_eq!(res["ok"], true, "turn {i} failed: {res}");
        let lat = tokio::time::timeout(Duration::from_secs(2), lat_rx.recv())
            .await
            .expect("ws latency timeout")
            .expect("ws latency value");
        latencies_ms.push(lat);
    }

    latencies_ms.sort_by(f64::total_cmp);
    let p50 = latencies_ms[50];
    let p95 = latencies_ms[94];
    let max_lat = latencies_ms[99];
    println!(
        "[bench] 100 fixture turns first-provider-byte -> first-WS-part latency: p50={p50:.2}ms p95={p95:.2}ms max={max_lat:.2}ms (cap <= 100.0ms)"
    );
    assert!(p95 <= 100.0, "p95 latency {p95:.2}ms exceeded 100.0ms cap");

    // Verify mirrored `/_ultron-roam/harness/state` route responds identically.
    let mut s = TcpStream::connect(addr).await.expect("connect");
    let get_req = format!(
        "GET {}?sessionId=bench-sess HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nConnection: close\r\n\r\n",
        HARNESS_STATE_PATH.to_owned(),
        addr.port(),
        issued.token
    );
    s.write_all(get_req.as_bytes()).await.expect("write");
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).await.expect("read");
    let text = String::from_utf8_lossy(&raw);
    assert!(
        text.starts_with("HTTP/1.1 200 OK"),
        "unexpected /_ultron-roam mirror response: {text}"
    );

    ws_reader_task.abort();
    srv_task.abort();
    provider_task.abort();
}

#[tokio::test]
async fn tool_dispatch_surfaces_stale_epoch_persistence_errors() {
    let dir = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let db_path = dir.path().join("stale-dispatch.sqlite3");
    let fence = Arc::new(EpochFence::new(1));
    let stale_store =
        RoamSessionStorage::open_file(&db_path, "sess-stale-tool", ".", 1, Arc::clone(&fence)).expect("open epoch 1");
    let authorizer = Arc::new(roam_server::turn::DefaultToolAuthorizer::new());
    let registry = ThingToolRegistry::new(authorizer);
    registry.register_default_builtin_tools().expect("register builtins");

    // Pre-mark one call as accepted in epoch 1 so crash-recovery path triggers on dispatch.
    stale_store
        .commit(&[StorageWriteOp::set_value(
            ns::OP_STATE,
            "call-accepted-stale",
            Value::String("accepted".to_owned()),
        )])
        .expect("seed accepted state");

    let next_epoch = fence.advance();
    assert_eq!(next_epoch, 2);

    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let make_req = |call_id: &str, tool_name: &str, arguments: Value| ToolCallRequest {
        call_id: call_id.to_owned(),
        turn_id: "turn-stale".to_owned(),
        session_id: "sess-stale-tool".to_owned(),
        tool_name: tool_name.to_owned(),
        arguments,
        caller_access: SessionAccessContext::default(),
        deadline_ms: Some(1_000),
    };

    // Crash-recovery path must surface persistence failure instead of swallowing it.
    let recovery = registry
        .dispatch(
            &stale_store,
            make_req("call-accepted-stale", "pi__harness__echo", json!({"message": "hi"})),
            cancel_rx.clone(),
        )
        .await;
    assert!(
        matches!(&recovery, ToolCallOutcome::Failed { error } if error.contains("failed to persist terminal tool outcome")),
        "expected Failed on stale-epoch crash recovery persistence, got {recovery:?}"
    );

    // Validation-failure path must also surface persistence failure.
    let validation = registry
        .dispatch(
            &stale_store,
            make_req("call-invalid-stale", "pi__harness__echo", json!({})),
            cancel_rx.clone(),
        )
        .await;
    assert!(
        matches!(&validation, ToolCallOutcome::Failed { error } if error.contains("failed to persist terminal tool outcome")),
        "expected Failed on stale-epoch validation persistence, got {validation:?}"
    );

    // Denied path must also surface persistence failure.
    let mut denied_req = make_req(
        "call-denied-stale",
        "pi__things__write_note",
        json!({"title": "t", "body": "b"}),
    );
    denied_req.caller_access.role = ShareRole::Viewer;
    let denied = registry.dispatch(&stale_store, denied_req, cancel_rx).await;
    assert!(
        matches!(&denied, ToolCallOutcome::Failed { error } if error.contains("failed to persist terminal tool outcome")),
        "expected Failed on stale-epoch deny persistence, got {denied:?}"
    );
}
