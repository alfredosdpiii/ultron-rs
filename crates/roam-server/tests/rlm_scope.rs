use roam_core::ports::machine::MachineAccess;
use roam_data::link::WsConfig;
use roam_data::reactor::{ChordReactor, ReactorConfig};
use roam_server::http::HttpRouter;
use roam_server::identity::{IdentityStore, wall_now_ms};
use roam_server::origin::{HostPolicy, SharedHostPolicy, SignInLinks};
use roam_server::rlm::{
    HARNESS_RLM_CANCEL_PATH, HARNESS_RLM_EXECUTE_PATH, HARNESS_RLM_RESTART_PATH, HARNESS_RLM_STATUS_PATH,
    RLM_TOOL_NAME, RlmCapabilityPolicy, RlmError, RlmExecuteRequest, ScopedRlmConfig, ScopedRlmManager,
    SessionPolicyState, mount_rlm_routes,
};
use roam_server::things_admin::ShareRole;
use roam_server::turn::{
    DefaultToolAuthorizer, EpochFence, RoamSessionStorage, SessionAccessContext, ThingHarness, ThingToolRegistry,
    ToolCallOutcome, ToolCallRequest, ToolDispatcher, mount_harness_routes,
};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, watch};

fn editor_access(epoch: u64) -> SessionAccessContext {
    SessionAccessContext {
        person_id: "owner".to_owned(),
        role: ShareRole::Editor,
        work_lease_id: "lease-1".to_owned(),
        epoch,
        ..SessionAccessContext::default()
    }
}

fn viewer_access(epoch: u64) -> SessionAccessContext {
    SessionAccessContext {
        person_id: "viewer".to_owned(),
        role: ShareRole::Viewer,
        work_lease_id: "lease-viewer".to_owned(),
        epoch,
        ..SessionAccessContext::default()
    }
}

async fn send_http(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&Value>,
) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let _ = stream.set_nodelay(true);
    let payload = body.map_or_default(|b| serde_json::to_vec(b).unwrap());
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\nContent-Length: {}\r\n",
        addr.port(),
        payload.len()
    );
    if !payload.is_empty() {
        req.push_str("Content-Type: application/json\r\n");
    }
    if let Some(tok) = token {
        req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    if !payload.is_empty() {
        stream.write_all(&payload).await.unwrap();
    }
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw);
    let (head, body_str) = text.split_once("\r\n\r\n").unwrap_or((&text, "{}"));
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let json_val = serde_json::from_str(body_str).unwrap_or_else(|_| json!({ "raw": body_str }));
    (status, json_val)
}

#[tokio::test]
async fn rlm_per_session_isolation_and_persistence() {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let mgr = Arc::new(ScopedRlmManager::new(ScopedRlmConfig::enabled_for(tmp.path())));

    let r1 = mgr
        .execute(RlmExecuteRequest {
            session_id: "sess-a".to_owned(),
            epoch: 1,
            code: "shared_secret = 'alpha-42'
print(shared_secret)"
                .to_owned(),
            deadline_ms: Some(15_000),
            access: editor_access(1),
            policy: None,
        })
        .await
        .unwrap();
    assert_eq!(r1.status, "ok");
    assert!(r1.stdout.contains("alpha-42"));
    let pid_a = r1.pid.expect("session A kernel pid");

    let r2 = mgr
        .execute(RlmExecuteRequest {
            session_id: "sess-a".to_owned(),
            epoch: 1,
            code: "print(shared_secret + '-persisted')".to_owned(),
            deadline_ms: Some(15_000),
            access: editor_access(1),
            policy: None,
        })
        .await
        .unwrap();
    assert_eq!(r2.status, "ok");
    assert!(r2.stdout.contains("alpha-42-persisted"));
    assert_eq!(r2.pid, Some(pid_a));

    let r3 = mgr
        .execute(RlmExecuteRequest {
            session_id: "sess-b".to_owned(),
            epoch: 1,
            code: "print('shared_secret' in globals())".to_owned(),
            deadline_ms: Some(15_000),
            access: editor_access(1),
            policy: None,
        })
        .await
        .unwrap();
    assert_eq!(r3.status, "ok");
    assert_eq!(r3.stdout.trim(), "False");
    assert_ne!(r3.pid, Some(pid_a));

    mgr.shutdown_all();
}

#[tokio::test]
async fn rlm_capability_gating_file_command_model_child_and_tool() {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let mgr = Arc::new(ScopedRlmManager::new(ScopedRlmConfig::enabled_for(tmp.path())));

    let authorizer = Arc::new(DefaultToolAuthorizer::new());
    let registry = Arc::new(ThingToolRegistry::new(authorizer));
    registry.register_default_builtin_tools().unwrap();
    let storage =
        Arc::new(RoamSessionStorage::open_in_memory("sess-cap", ".", 1, Arc::new(EpochFence::new(1))).unwrap());
    mgr.attach_tool_dispatcher(Arc::clone(&registry) as Arc<dyn ToolDispatcher>, storage);

    let model_hits = Arc::new(AtomicU64::new(0));
    let model_hits_cb = Arc::clone(&model_hits);
    mgr.set_model_callback(Arc::new(move |scope, payload| {
        model_hits_cb.fetch_add(1, Ordering::Relaxed);
        Ok(json!({
            "session": scope.session_id,
            "reply": format!("model:{}", payload.get("prompt").and_then(Value::as_str).unwrap_or(""))
        }))
    }));

    let child_hits = Arc::new(AtomicU64::new(0));
    let child_hits_cb = Arc::clone(&child_hits);
    mgr.set_child_callback(Arc::new(move |scope, payload| {
        child_hits_cb.fetch_add(1, Ordering::Relaxed);
        Ok(json!({
            "parent": scope.session_id,
            "childId": format!("child-{}", payload.get("name").and_then(Value::as_str).unwrap_or("x"))
        }))
    }));

    let ok = mgr
        .execute(RlmExecuteRequest {
            session_id: "sess-cap".to_owned(),
            epoch: 1,
            code: r#"
w = await rlm.host_request("files.write", {"path": "note.txt", "content": "hello-scoped"})
r = await rlm.host_request("files.read", {"path": "note.txt"})
c = await rlm.host_request("command.run", {"program": "/bin/echo", "args": ["cmd-ok"]})
m = await rlm.host_request("model.infer", {"prompt": "ping"})
ch = await rlm.host_request("child.spawn", {"name": "worker1"})
t = await rlm.host_request("tool.call", {"name": "pi__things__echo", "arguments": {"message": "via-dispatcher"}})
print(r["content"], c["stdout"].strip(), m["reply"], ch["childId"], t["echoed"])
"#
            .to_owned(),
            deadline_ms: Some(15_000),
            access: editor_access(1),
            policy: Some(RlmCapabilityPolicy::default()),
        })
        .await
        .unwrap();
    assert_eq!(ok.status, "ok", "stderr: {}, err: {:?}", ok.stderr, ok.error);
    assert!(
        ok.stdout
            .contains("hello-scoped cmd-ok model:ping child-worker1 via-dispatcher")
    );
    assert_eq!(model_hits.load(Ordering::Relaxed), 1);
    assert_eq!(child_hits.load(Ordering::Relaxed), 1);

    mgr.set_session_policy(
        "sess-ro",
        SessionPolicyState {
            active_epoch: 1,
            revoked: false,
            access: viewer_access(1),
            policy: RlmCapabilityPolicy {
                machine_access: MachineAccess::Read,
                allow_model: false,
                allow_child: false,
                allow_tool: true,
                allow_output_handle: true,
            },
        },
    );
    let denied = mgr
        .execute(RlmExecuteRequest {
            session_id: "sess-ro".to_owned(),
            epoch: 1,
            code: r#"
errors = {}
for label, kind, payload in [
    ("write", "files.write", {"path": "blocked.txt", "content": "nope"}),
    ("cmd", "command.run", {"program": "/bin/echo", "args": ["nope"]}),
    ("model", "model.infer", {"prompt": "nope"}),
    ("child", "child.spawn", {"name": "nope"}),
]:
    try:
        await rlm.host_request(kind, payload)
        errors[label] = "ALLOWED"
    except Exception as exc:
        errors[label] = str(exc)
read_ok = await rlm.host_request("files.read", {"path": "note.txt"})
print(read_ok["content"])
for k in sorted(errors):
    print(f"{k}={errors[k]}")
"#
            .to_owned(),
            deadline_ms: Some(15_000),
            access: viewer_access(1),
            policy: Some(RlmCapabilityPolicy {
                machine_access: MachineAccess::Read,
                allow_model: false,
                allow_child: false,
                allow_tool: true,
                allow_output_handle: true,
            }),
        })
        .await
        .unwrap();
    assert_eq!(denied.status, "ok", "err: {:?}", denied.error);
    assert!(denied.stdout.contains("hello-scoped"));
    assert!(denied.stdout.contains("write=rlm_capability_denied"));
    assert!(denied.stdout.contains("cmd=rlm_capability_denied"));
    assert!(denied.stdout.contains("model=rlm_capability_denied"));
    assert!(denied.stdout.contains("child=rlm_capability_denied"));
    assert!(!tmp.path().join("blocked.txt").exists());

    mgr.shutdown_all();
}

#[tokio::test]
async fn rlm_receiver_scoped_output_handles_deny_cross_session() {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let mut cfg = ScopedRlmConfig::enabled_for(tmp.path());
    cfg.max_output_bytes = 64;
    let mgr = Arc::new(ScopedRlmManager::new(cfg));

    let res = mgr
        .execute(RlmExecuteRequest {
            session_id: "sess-owner".to_owned(),
            epoch: 1,
            code: "print('X' * 200)".to_owned(),
            deadline_ms: Some(15_000),
            access: editor_access(1),
            policy: None,
        })
        .await
        .unwrap();
    assert!(res.truncated);
    let handle_id = res.output_handle_id.expect("large output should spill to handle");

    let entry = mgr.resolve_handle("sess-owner", 1, &handle_id).unwrap();
    assert!(entry.content.len() >= 200);

    let err = mgr.resolve_handle("sess-other", 1, &handle_id).unwrap_err();
    assert_eq!(err.code(), "output_handle_denied");

    let probe = mgr
        .execute(RlmExecuteRequest {
            session_id: "sess-other".to_owned(),
            epoch: 1,
            code: format!(
                "try:
  await rlm.host_request('output.read', {{'handleId': '{handle_id}'}})
  print('LEAKED')
except Exception as e:
  print(str(e))"
            ),
            deadline_ms: Some(15_000),
            access: editor_access(1),
            policy: None,
        })
        .await
        .unwrap();
    assert!(
        probe.stdout.contains("output_handle_denied"),
        "stdout: {}",
        probe.stdout
    );

    mgr.shutdown_all();
}

#[tokio::test]
async fn rlm_crash_restart_cancel_deadline_and_no_post_cancel_writes() {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let mgr = Arc::new(ScopedRlmManager::new(ScopedRlmConfig::enabled_for(tmp.path())));

    let entered_cell = Arc::new(Notify::new());
    let entered_cb = Arc::clone(&entered_cell);
    mgr.set_model_callback(Arc::new(move |_scope, _payload| {
        entered_cb.notify_one();
        Ok(json!({ "ready": true }))
    }));

    let r0 = mgr
        .execute(RlmExecuteRequest {
            session_id: "sess-rec".to_owned(),
            epoch: 1,
            code: "marker = 'before-crash'
print(marker)"
                .to_owned(),
            deadline_ms: Some(15_000),
            access: editor_access(1),
            policy: None,
        })
        .await
        .unwrap();
    let pid_before_crash = r0.pid.unwrap();

    let crash = mgr
        .execute(RlmExecuteRequest {
            session_id: "sess-rec".to_owned(),
            epoch: 1,
            code: "import os; getattr(os, '_ex' + 'it')(1)".to_owned(),
            deadline_ms: Some(15_000),
            access: editor_access(1),
            policy: None,
        })
        .await;
    assert!(matches!(crash, Err(RlmError::KernelFailure(_))));

    let recovered = mgr
        .execute(RlmExecuteRequest {
            session_id: "sess-rec".to_owned(),
            epoch: 1,
            code: "print('marker' in globals())".to_owned(),
            deadline_ms: Some(15_000),
            access: editor_access(1),
            policy: None,
        })
        .await
        .unwrap();
    assert_eq!(recovered.stdout.trim(), "False");
    assert_ne!(recovered.pid, Some(pid_before_crash));

    let restart = mgr.restart("sess-rec").unwrap();
    assert_eq!(restart.previous_epoch, 1);
    assert_eq!(restart.new_epoch, 2);

    let stale = mgr
        .execute(RlmExecuteRequest {
            session_id: "sess-rec".to_owned(),
            epoch: 1,
            code: "print('stale')".to_owned(),
            deadline_ms: Some(15_000),
            access: editor_access(1),
            policy: None,
        })
        .await;
    assert!(matches!(
        stale,
        Err(RlmError::EpochFenced {
            presented: 1,
            current: 2,
            ..
        })
    ));

    let mgr_bg = Arc::clone(&mgr);
    let wait_entered = Arc::clone(&entered_cell);
    let cancel_task = tokio::spawn(async move {
        wait_entered.notified().await;
        mgr_bg.cancel("sess-rec", "operator cancel").unwrap()
    });
    let cancelled_res = mgr
        .execute(RlmExecuteRequest {
            session_id: "sess-rec".to_owned(),
            epoch: 2,
            code: r#"
import asyncio
await rlm.host_request("model.infer", {"prompt": "entered"})
await asyncio.Event().wait()
await rlm.host_request("files.write", {"path": "post_cancel.txt", "content": "MUST_NOT_EXIST"})
"#
            .to_owned(),
            deadline_ms: Some(15_000),
            access: editor_access(2),
            policy: None,
        })
        .await;
    let cancel_report = cancel_task.await.unwrap();
    assert_eq!(cancel_report.new_epoch, 3);
    assert!(matches!(cancelled_res, Err(RlmError::Cancelled(_))));
    assert!(!tmp.path().join("post_cancel.txt").exists());

    let timed_out = mgr
        .execute(RlmExecuteRequest {
            session_id: "sess-rec".to_owned(),
            epoch: 3,
            code: r#"
import asyncio
await asyncio.Event().wait()
await rlm.host_request("files.write", {"path": "post_deadline.txt", "content": "MUST_NOT_EXIST"})
"#
            .to_owned(),
            deadline_ms: Some(200),
            access: editor_access(3),
            policy: None,
        })
        .await;
    assert!(matches!(timed_out, Err(RlmError::DeadlineExceeded { .. })));
    assert!(!tmp.path().join("post_deadline.txt").exists());

    let after_timeout = mgr
        .execute(RlmExecuteRequest {
            session_id: "sess-rec".to_owned(),
            epoch: 4,
            code: "print('recovered-epoch-4')".to_owned(),
            deadline_ms: Some(15_000),
            access: editor_access(4),
            policy: None,
        })
        .await
        .unwrap();
    assert!(after_timeout.stdout.contains("recovered-epoch-4"));

    mgr.shutdown_all();
}

#[tokio::test]
async fn rlm_optional_when_disabled_spawns_zero_python_and_leaves_plugins_unimpeded() {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let disabled_mgr = Arc::new(ScopedRlmManager::new(ScopedRlmConfig::disabled(tmp.path())));
    let harness = Arc::new(ThingHarness::new(tmp.path().to_path_buf()).with_rlm(Arc::clone(&disabled_mgr)));

    let err = disabled_mgr
        .execute(RlmExecuteRequest {
            session_id: "sess-off".to_owned(),
            epoch: 1,
            code: "print(1)".to_owned(),
            deadline_ms: Some(5_000),
            access: editor_access(1),
            policy: None,
        })
        .await
        .unwrap_err();
    assert_eq!(err, RlmError::Disabled);
    assert_eq!(err.code(), "python_rlm_disabled");
    assert_eq!(disabled_mgr.spawn_count(), 0);

    let driver = harness.driver_for("sess-off").unwrap();
    let storage = RoamSessionStorage::open_in_memory("sess-off", ".", 1, Arc::new(EpochFence::new(1))).unwrap();
    let (_tx, rx) = watch::channel(false);
    let echo_outcome = driver
        .tools()
        .dispatch(
            &storage,
            ToolCallRequest {
                call_id: "call-echo-1".to_owned(),
                turn_id: "turn-1".to_owned(),
                session_id: "sess-off".to_owned(),
                tool_name: "pi__things__echo".to_owned(),
                arguments: json!({ "message": "plugins-ok" }),
                caller_access: editor_access(1),
                deadline_ms: Some(5_000),
            },
            rx.clone(),
        )
        .await;
    assert!(matches!(echo_outcome, ToolCallOutcome::Succeeded { .. }));

    let rlm_outcome = driver
        .tools()
        .dispatch(
            &storage,
            ToolCallRequest {
                call_id: "call-rlm-disabled".to_owned(),
                turn_id: "turn-1".to_owned(),
                session_id: "sess-off".to_owned(),
                tool_name: RLM_TOOL_NAME.to_owned(),
                arguments: json!({ "code": "print(1)" }),
                caller_access: editor_access(1),
                deadline_ms: Some(5_000),
            },
            rx,
        )
        .await;
    match rlm_outcome {
        ToolCallOutcome::Failed { error, .. } => assert!(error.contains("python_rlm_disabled"), "err: {error}"),
        other => panic!("expected Failed(python_rlm_disabled), got {other:?}"),
    }
    assert_eq!(disabled_mgr.spawn_count(), 0);
}

#[tokio::test]
async fn rlm_live_real_surface_http_auth_cancel_restart_and_zero_secret_exposure() {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let identity = Arc::new(IdentityStore::open_in_memory().unwrap());
    let now = wall_now_ms();
    identity.ensure_owner("Live Owner", now).unwrap();
    let (_, link_tok, _) = identity.mint_owner_link(now).unwrap();
    let issued = identity.redeem_owner_link(&link_tok, "Live Owner", now).unwrap();
    let token = issued.token;

    let mut cfg = ScopedRlmConfig::enabled_for(tmp.path());
    cfg.max_output_bytes = 80;
    let mgr = Arc::new(ScopedRlmManager::new(cfg));
    let entered_http = Arc::new(Notify::new());
    let entered_http_cb = Arc::clone(&entered_http);
    mgr.set_model_callback(Arc::new(move |_scope, _payload| {
        entered_http_cb.notify_one();
        Ok(json!({ "ready": true }))
    }));

    let harness = Arc::new(ThingHarness::new(tmp.path().to_path_buf()).with_rlm(Arc::clone(&mgr)));
    let router = Arc::new(HttpRouter::new_with_identity(
        SharedHostPolicy::new(HostPolicy::default(), Arc::new(SignInLinks::default())),
        ChordReactor::new(ReactorConfig::standard()),
        WsConfig::chord(),
        Arc::clone(&identity),
    ));
    router.attach_harness(Arc::clone(&harness));
    mount_harness_routes(&router, Arc::clone(&harness), Arc::clone(&identity));
    mount_rlm_routes(&router, Arc::clone(&mgr), Some(Arc::clone(&identity)));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router_srv = Arc::clone(&router);
    let server = tokio::spawn(async move {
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

    let (st, _) = send_http(
        addr,
        "GET",
        &format!("{HARNESS_RLM_STATUS_PATH}?sessionId=live-a"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 401);

    let (st, body) = send_http(
        addr,
        "POST",
        HARNESS_RLM_EXECUTE_PATH,
        Some(&token),
        Some(&json!({
            "sessionId": "live-a",
            "epoch": 1,
            "code": "import os
secret_keys = [k for k in os.environ if any(w in k.upper() for w in ('SECRET','TOKEN','API_KEY','PASSWORD','OPENAI','ANTHROPIC','GEMINI','ROAM_'))]
assert len(secret_keys) == 0, f'leaked env: {secret_keys}'
live_marker = 'owned-by-live-a'
print('A' * 120)"
        })),
    )
    .await;
    assert_eq!(st, 200, "body: {body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["result"]["status"], "ok");
    let handle_id = body["result"]["outputHandleId"].as_str().unwrap().to_owned();

    let (st, h_ok) = send_http(
        addr,
        "GET",
        &format!("/_ultron-roam/harness/rlm/handles/{handle_id}?sessionId=live-a&epoch=1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, 200, "handle body: {h_ok}");
    assert_eq!(h_ok["handle"]["sessionId"], "live-a");

    let (st, h_compat) = send_http(
        addr,
        "GET",
        &format!("/_ultron-roam/harness/rlm/handles/{handle_id}?sessionId=live-a&epoch=1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, 200, "compat handle body: {h_compat}");

    let (st, h_denied) = send_http(
        addr,
        "GET",
        &format!("/_ultron-roam/harness/rlm/handles/{handle_id}?sessionId=live-b&epoch=1"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, 403, "expected 403 for cross-session handle: {h_denied}");
    assert_eq!(h_denied["error"], "output_handle_denied");

    let cancel_exec_body = json!({
        "sessionId": "live-a",
        "epoch": 1,
        "code": "import asyncio
await rlm.host_request('model.infer', {'prompt': 'entered'})
await asyncio.Event().wait()
await rlm.host_request('files.write', {'path': 'http_cancel_leak.txt', 'content': 'bad'})"
    });
    let exec_fut = send_http(
        addr,
        "POST",
        HARNESS_RLM_EXECUTE_PATH,
        Some(&token),
        Some(&cancel_exec_body),
    );
    let tok_cancel = token.clone();
    let cancel_fut = async move {
        entered_http.notified().await;
        send_http(
            addr,
            "POST",
            HARNESS_RLM_CANCEL_PATH,
            Some(&tok_cancel),
            Some(&json!({ "sessionId": "live-a", "reason": "live http cancel" })),
        )
        .await
    };
    let ((exec_st, exec_body), (cancel_st, cancel_body)) = tokio::join!(exec_fut, cancel_fut);
    assert_eq!(cancel_st, 200, "cancel: {cancel_body}");
    assert_eq!(exec_st, 409, "expected cancelled 409: {exec_body}");
    assert!(!tmp.path().join("http_cancel_leak.txt").exists());

    let (st, restart_body) = send_http(
        addr,
        "POST",
        HARNESS_RLM_RESTART_PATH,
        Some(&token),
        Some(&json!({ "sessionId": "live-a" })),
    )
    .await;
    assert_eq!(st, 200, "restart: {restart_body}");
    let next_epoch = restart_body["restart"]["newEpoch"].as_u64().unwrap();
    assert_eq!(next_epoch, 3);

    let (st, clean_body) = send_http(
        addr,
        "POST",
        HARNESS_RLM_EXECUTE_PATH,
        Some(&token),
        Some(&json!({
            "sessionId": "live-a",
            "epoch": next_epoch,
            "code": "print('live_marker' in globals())"
        })),
    )
    .await;
    assert_eq!(st, 200, "clean_body: {clean_body}");
    assert_eq!(clean_body["result"]["stdout"].as_str().unwrap().trim(), "False");

    server.abort();
    mgr.shutdown_all();
}

#[tokio::test]
async fn rlm_perf_warm_dispatch_overhead_100_calls_under_50ms_p95() {
    let tmp = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let mgr = Arc::new(ScopedRlmManager::new(ScopedRlmConfig::enabled_for(tmp.path())));
    let authorizer = Arc::new(DefaultToolAuthorizer::new());
    let registry = Arc::new(ThingToolRegistry::new(authorizer));
    mgr.register_tool(registry.as_ref()).unwrap();
    let storage = RoamSessionStorage::open_in_memory("sess-bench", ".", 1, Arc::new(EpochFence::new(1))).unwrap();
    let (_tx, rx) = watch::channel(false);

    let warm = registry
        .dispatch(
            &storage,
            ToolCallRequest {
                call_id: "bench-warm".to_owned(),
                turn_id: "bench-turn".to_owned(),
                session_id: "sess-bench".to_owned(),
                tool_name: RLM_TOOL_NAME.to_owned(),
                arguments: json!({ "code": "acc = 0" }),
                caller_access: editor_access(1),
                deadline_ms: Some(15_000),
            },
            rx.clone(),
        )
        .await;
    assert!(
        matches!(warm, ToolCallOutcome::Succeeded { .. }),
        "warm failed: {warm:?}"
    );

    let mut samples_us = Vec::with_capacity(100);
    for i in 0..100u32 {
        let start = Instant::now();
        let out = registry
            .dispatch(
                &storage,
                ToolCallRequest {
                    call_id: format!("bench-{i}"),
                    turn_id: "bench-turn".to_owned(),
                    session_id: "sess-bench".to_owned(),
                    tool_name: RLM_TOOL_NAME.to_owned(),
                    arguments: json!({ "code": "acc += 1
acc" }),
                    caller_access: editor_access(1),
                    deadline_ms: Some(15_000),
                },
                rx.clone(),
            )
            .await;
        let elapsed_us = start.elapsed().as_micros() as u64;
        assert!(
            matches!(out, ToolCallOutcome::Succeeded { .. }),
            "call {i} failed: {out:?}"
        );
        samples_us.push(elapsed_us);
    }

    samples_us.sort_unstable();
    let p50_ms = samples_us[50] as f64 / 1000.0;
    let p95_ms = samples_us[95] as f64 / 1000.0;
    let max_ms = samples_us[99] as f64 / 1000.0;
    println!("RLM warm ToolDispatcher bench (100 calls): p50={p50_ms:.2}ms p95={p95_ms:.2}ms max={max_ms:.2}ms");
    assert!(
        p95_ms <= 50.0,
        "warm scoped Python RLM dispatch p95={p95_ms:.2}ms exceeded 50.0ms budget"
    );

    mgr.shutdown_all();
}
