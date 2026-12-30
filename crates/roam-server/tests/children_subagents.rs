use roam_server::EpochFence;
use roam_server::identity::{PersonRole, wall_now_ms};
use roam_server::lease::PeerAuthPolicy;
use roam_server::{
    BootedServer, CANCEL_SUBAGENT_TOOL, CHILDREN_CANCEL_PARENT_PATH, CHILDREN_CANCEL_PATH, CHILDREN_COLLECT_PATH,
    CHILDREN_LIST_PATH, CHILDREN_PROGRESS_PATH, CHILDREN_START_PATH, CHILDREN_STATUS_PATH, COLLECT_SUBAGENT_TOOL,
    ChildDelegationError, ChildDelegationManager, ChildLimits, ChildState, DefaultToolAuthorizer, ListenSpec,
    RoamSessionStorage, START_SUBAGENT_TOOL, SUBAGENT_PROGRESS_TOOL, ServerBootConfig, ServerPaths,
    SessionAccessContext, ShareRole, StartChildRequest, ThingToolRegistry, ToolCallRequest, ToolDispatcher,
    register_subagent_tools,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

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

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;

fn grants(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn base_req(parent: &str, name: &str, task: &str) -> StartChildRequest {
    StartChildRequest {
        parent_session_id: parent.to_owned(),
        name: name.to_owned(),
        task: task.to_owned(),
        parent_grants: grants(&["read", "search", "edit"]),
        scope_grants: grants(&["read", "search"]),
        lease_epoch: Some(1),
        max_depth: None,
        timeout_ms: Some(10_000),
        forked_from_entry_id: Some("entry-42".to_owned()),
        root_session_id: None,
        ancestors: Vec::new(),
        parent_depth: 0,
        child_id: None,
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
        build: Some("test-pr41".to_owned()),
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
    let raw = String::from_utf8_lossy(&buf);
    let (head, body_str) = raw.split_once("\r\n\r\n").expect("split http response");
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .expect("parse status");
    let parsed: Value = serde_json::from_str(body_str).unwrap_or_else(|_| json!({ "raw": body_str }));
    (status, parsed)
}

#[test]
fn depth_and_concurrency_limits_are_enforced() {
    let tmp = test_tempdir();
    let mgr = ChildDelegationManager::open_with_limits(
        tmp.path(),
        None,
        ChildLimits {
            max_depth: 2,
            max_concurrent_per_parent: 2,
            default_timeout_ms: 5_000,
        },
    )
    .expect("open manager");

    let c1 = mgr.start_child(base_req("parent-1", "a", "work a")).expect("c1");
    let c2 = mgr.start_child(base_req("parent-1", "b", "work b")).expect("c2");
    assert_eq!(c1.depth, 1);
    assert_eq!(c2.depth, 1);

    let err = mgr
        .start_child(base_req("parent-1", "c", "work c"))
        .expect_err("3rd concurrent child must fail");
    assert!(matches!(
        err,
        ChildDelegationError::ConcurrencyLimitExceeded {
            active: 2,
            limit: 2,
            ..
        }
    ));

    let mut nested = base_req(&c1.child_session_id, "grandchild", "nested work");
    nested.parent_depth = c1.depth;
    nested.ancestors = c1.lineage.ancestors.clone();
    nested.root_session_id = Some(c1.lineage.root_session_id);
    let gc = mgr.start_child(nested).expect("depth 2 grandchild succeeds");
    assert_eq!(gc.depth, 2);

    let mut too_deep = base_req(&gc.child_session_id, "great-grandchild", "too deep");
    too_deep.parent_depth = gc.depth;
    let err = mgr.start_child(too_deep).expect_err("depth 3 must exceed max_depth 2");
    assert!(matches!(
        err,
        ChildDelegationError::DepthLimitExceeded { depth: 3, max_depth: 2 }
    ));
}

#[test]
fn strict_narrower_authority_rejects_escalation() {
    let tmp = test_tempdir();
    let mgr = ChildDelegationManager::open(tmp.path(), None).expect("open manager");

    let mut escalated = base_req("parent-auth", "escalate", "try net");
    escalated.parent_grants = grants(&["read"]);
    escalated.scope_grants = grants(&["read", "net"]);

    let err = mgr
        .start_child(escalated)
        .expect_err("must reject authority escalation");
    assert!(matches!(
        err,
        ChildDelegationError::AuthorityEscalation { ref disallowed, .. } if disallowed == &vec!["net".to_owned()]
    ));

    let mut narrowed = base_req("parent-auth", "narrow", "read only");
    narrowed.parent_grants = grants(&["read", "edit"]);
    narrowed.scope_grants = grants(&["read"]);
    let handle = mgr.start_child(narrowed).expect("narrowed subset succeeds");
    assert!(handle.scope_grants.is_subset(&handle.parent_grants));
    assert_eq!(handle.scope_grants, grants(&["read"]));
}

#[test]
fn forked_context_isolation_and_lineage_persistence() {
    let tmp = test_tempdir();
    let mgr = ChildDelegationManager::open(tmp.path(), None).expect("open manager");

    let c1 = mgr
        .start_child(base_req("root-sess", "fork-a", "analyze logs"))
        .expect("c1");
    let c2 = mgr
        .start_child(base_req("root-sess", "fork-b", "check tests"))
        .expect("c2");
    assert_ne!(c1.child_session_id, c2.child_session_id);
    assert_ne!(c1.child_session_id, "root-sess");
    assert_eq!(c1.lineage.forked_from_entry_id.as_deref(), Some("entry-42"));
    assert_eq!(c1.lineage.root_session_id, "root-sess");

    mgr.complete_child(&c1.child_id, "logs clean".to_owned(), Some("ref://logs-1".to_owned()))
        .expect("complete c1");
    mgr.complete_child(&c2.child_id, "tests green".to_owned(), Some("ref://tests-1".to_owned()))
        .expect("complete c2");

    let reopened = ChildDelegationManager::open(tmp.path(), None).expect("reopen manager");
    let list = reopened.list_children(Some("root-sess")).expect("list children");
    assert_eq!(list.len(), 2);
    let r1 = reopened.collect(&c1.child_id).expect("collect c1 after reopen");
    assert_eq!(r1.result_ref.summary, "logs clean");
    assert_eq!(r1.result_ref.output_ref.as_deref(), Some("ref://logs-1"));
}

#[test]
fn failure_timeout_and_idempotent_collect() {
    let tmp = test_tempdir();
    let mgr = ChildDelegationManager::open(tmp.path(), None).expect("open manager");

    let failing = mgr
        .start_child(base_req("p-err", "fail-worker", "bad task"))
        .expect("start");
    let still_running = mgr
        .collect(&failing.child_id)
        .expect_err("cannot collect running child");
    assert!(matches!(still_running, ChildDelegationError::ChildStillRunning(_)));

    mgr.fail_child(&failing.child_id, "boom".to_owned())
        .expect("fail child");
    let first = mgr.collect(&failing.child_id).expect("collect 1");
    let second = mgr.collect(&failing.child_id).expect("collect 2");
    assert_eq!(first.state, ChildState::Failed);
    assert_eq!(first.result_ref, second.result_ref);
    assert!(!first.idempotent_replay);
    assert!(second.idempotent_replay);
    assert_eq!(second.collect_count, 2);

    let mut timed_req = base_req("p-err", "slow-worker", "timeout task");
    timed_req.timeout_ms = Some(50);
    let timed = mgr.start_child(timed_req).expect("start timed");
    let fired = mgr
        .check_timeouts(timed.created_at_ms.saturating_add(100))
        .expect("check timeouts");
    assert_eq!(fired, vec![timed.child_id.clone()]);
    let collected = mgr.collect(&timed.child_id).expect("collect timed out");
    assert_eq!(collected.state, ChildState::TimedOut);
}

#[test]
fn parent_restart_reconciles_orphaned_children() {
    let tmp = test_tempdir();
    let mgr = ChildDelegationManager::open(tmp.path(), None).expect("open manager");

    let c1 = mgr
        .start_child(base_req("p-restart", "worker-1", "task 1"))
        .expect("c1");
    let c2 = mgr
        .start_child(base_req("p-restart", "worker-2", "task 2"))
        .expect("c2");
    assert_eq!(c1.lease_epoch, 1);
    assert_eq!(c2.lease_epoch, 1);

    let report = mgr
        .reconcile_parent_restart("p-restart", 2)
        .expect("reconcile parent restart");
    assert_eq!(report.lease_epoch, 2);
    assert_eq!(report.reconciled_ids.len(), 2);
    assert_eq!(report.remaining_running, 0);

    let stale_err = mgr
        .start_child(base_req("p-restart", "stale", "stale epoch"))
        .expect_err("stale lease epoch must be rejected");
    assert!(matches!(
        stale_err,
        ChildDelegationError::StaleLeaseEpoch {
            provided: 1,
            current: 2,
            ..
        }
    ));

    let mut fresh_req = base_req("p-restart", "worker-3", "task 3");
    fresh_req.lease_epoch = Some(2);
    let c3 = mgr.start_child(fresh_req).expect("c3 at epoch 2");
    drop(mgr);

    let reopened = ChildDelegationManager::open(tmp.path(), None).expect("reopen");
    let h3 = reopened.get_child(&c3.child_id).expect("get c3");
    assert_eq!(h3.state, ChildState::Cancelled);
    assert_eq!(reopened.status().expect("status").active_running, 0);
}

#[tokio::test]
async fn cancellation_during_active_tool_execution_leaves_zero_orphans() {
    let tmp = test_tempdir();
    let mgr = Arc::new(ChildDelegationManager::open(tmp.path(), None).expect("open manager"));

    let c1 = mgr
        .start_child(base_req("p-cancel", "tool-worker-1", "run tool"))
        .expect("c1");
    let c2 = mgr
        .start_child(base_req("p-cancel", "tool-worker-2", "run tool 2"))
        .expect("c2");
    mgr.set_active_tool(&c1.child_id, Some("read_file".to_owned()))
        .expect("set tool");
    mgr.set_active_tool(&c2.child_id, Some("bash".to_owned()))
        .expect("set tool 2");

    let (tx1, rx1) = oneshot::channel();
    let (tx2, rx2) = oneshot::channel();

    mgr.spawn_child_task(&c1.child_id, Some(Duration::from_secs(30)), move |mut rx| async move {
        let _sent = tx1.send(());
        while !*rx.borrow() {
            if rx.changed().await.is_err() {
                break;
            }
        }
        Ok(("should not complete".to_owned(), None))
    })
    .expect("spawn c1");

    mgr.spawn_child_task(&c2.child_id, Some(Duration::from_secs(30)), move |mut rx| async move {
        let _sent = tx2.send(());
        while !*rx.borrow() {
            if rx.changed().await.is_err() {
                break;
            }
        }
        Ok(("should not complete".to_owned(), None))
    })
    .expect("spawn c2");

    let _r1 = rx1.await;
    let _r2 = rx2.await;

    let report = mgr
        .cancel_parent("p-cancel", Some("user stopped parent".to_owned()))
        .expect("cancel parent");
    assert_eq!(report.cancelled_ids.len(), 2);
    assert_eq!(report.remaining_running, 0);

    tokio::task::yield_now().await;
    let status = mgr.status().expect("status");
    assert_eq!(status.active_running, 0);
    assert_eq!(status.active_tasks, 0);
    assert_eq!(status.orphan_running, 0);

    let err = mgr
        .start_child(base_req("p-cancel", "post-cancel", "blocked"))
        .expect_err("spawn after parent cancel must fail");
    assert!(matches!(err, ChildDelegationError::ParentCancelled { .. }));
}

#[tokio::test]
async fn subagent_tools_work_through_thing_tool_registry() {
    let tmp = test_tempdir();
    let mgr = Arc::new(ChildDelegationManager::open(tmp.path(), None).expect("open manager"));
    let storage = RoamSessionStorage::open_in_memory("sess-parent", ".", 1, Arc::new(EpochFence::new(1)))
        .expect("open turn storage");
    let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let registry = ThingToolRegistry::new(Arc::new(DefaultToolAuthorizer::new()));
    register_subagent_tools(&registry, Arc::clone(&mgr)).expect("register subagent tools");

    let access = SessionAccessContext {
        person_id: "owner-1".to_owned(),
        role: ShareRole::Editor,
        work_lease_id: "lease-1".to_owned(),
        epoch: 1,
        ..SessionAccessContext::default()
    };

    let start_out = registry
        .dispatch(
            &storage,
            ToolCallRequest {
                call_id: "call-start-1".to_owned(),
                turn_id: "turn-1".to_owned(),
                session_id: "sess-parent".to_owned(),
                tool_name: START_SUBAGENT_TOOL.to_owned(),
                arguments: json!({
                    "name": "researcher",
                    "task": "summarize diff",
                    "parentGrants": ["read", "edit"],
                    "scopeGrants": ["read"]
                }),
                caller_access: access.clone(),
                deadline_ms: None,
            },
            cancel_rx.clone(),
        )
        .await;
    let start_val = match start_out {
        roam_server::ToolCallOutcome::Succeeded { output: v, .. } => v,
        other => panic!("start_subagent failed: {other:?}"),
    };
    let child_id = start_val["childId"].as_str().expect("childId").to_owned();

    let prog_out = registry
        .dispatch(
            &storage,
            ToolCallRequest {
                call_id: "call-prog-1".to_owned(),
                turn_id: "turn-1".to_owned(),
                session_id: "sess-parent".to_owned(),
                tool_name: SUBAGENT_PROGRESS_TOOL.to_owned(),
                arguments: json!({ "childId": child_id }),
                caller_access: access.clone(),
                deadline_ms: None,
            },
            cancel_rx.clone(),
        )
        .await;
    let prog_val = match prog_out {
        roam_server::ToolCallOutcome::Succeeded { output: v, .. } => v,
        other => panic!("subagent_progress failed: {other:?}"),
    };
    assert_eq!(prog_val["state"], "running");

    let cancel_out = registry
        .dispatch(
            &storage,
            ToolCallRequest {
                call_id: "call-cancel-1".to_owned(),
                turn_id: "turn-1".to_owned(),
                session_id: "sess-parent".to_owned(),
                tool_name: CANCEL_SUBAGENT_TOOL.to_owned(),
                arguments: json!({ "childId": child_id, "reason": "done early" }),
                caller_access: access.clone(),
                deadline_ms: None,
            },
            cancel_rx.clone(),
        )
        .await;
    assert!(matches!(cancel_out, roam_server::ToolCallOutcome::Succeeded { .. }));

    let collect_out = registry
        .dispatch(
            &storage,
            ToolCallRequest {
                call_id: "call-collect-1".to_owned(),
                turn_id: "turn-1".to_owned(),
                session_id: "sess-parent".to_owned(),
                tool_name: COLLECT_SUBAGENT_TOOL.to_owned(),
                arguments: json!({ "childId": child_id }),
                caller_access: access,
                deadline_ms: None,
            },
            cancel_rx,
        )
        .await;
    let collect_val = match collect_out {
        roam_server::ToolCallOutcome::Succeeded { output: v, .. } => v,
        other => panic!("collect_subagent failed: {other:?}"),
    };
    assert_eq!(collect_val["state"], "cancelled");
}

#[tokio::test]
async fn booted_server_http_auth_and_mirrored_routes() {
    let tmp = test_tempdir();
    let server = boot_test_server(&tmp).await;
    let port = server.port();

    let (st_unauth_primary, _) = http_json(port, "GET", CHILDREN_LIST_PATH, None, None).await;
    assert_eq!(st_unauth_primary, 401);
    let p4_list = CHILDREN_LIST_PATH.replace("/_pi-roam/", "/_p4/");
    let (st_unauth_p4, _) = http_json(port, "GET", &p4_list, None, None).await;
    assert_eq!(st_unauth_p4, 401);

    let now = wall_now_ms();
    let owner = server
        .identity()
        .create_person("Owner", PersonRole::Owner, now)
        .expect("create owner");
    let issued = server
        .identity()
        .issue_sign_in(&owner.person_id, "Owner", "browser", None, now)
        .expect("issue sign-in");
    let tok = issued.token.as_str();

    let (st_start, body_start) = http_json(
        port,
        "POST",
        CHILDREN_START_PATH,
        Some(tok),
        Some(json!({
            "parentSessionId": "main-sess-1",
            "name": "auditor",
            "task": "check lineage",
            "parentGrants": ["read", "search"],
            "scopeGrants": ["read"]
        })),
    )
    .await;
    assert_eq!(st_start, 200, "start failed: {body_start}");
    let child_id = body_start["child"]["childId"].as_str().expect("childId").to_owned();

    let p4_progress = format!(
        "{}?childId={child_id}",
        CHILDREN_PROGRESS_PATH.replace("/_pi-roam/", "/_p4/")
    );
    let (st_prog, body_prog) = http_json(port, "GET", &p4_progress, Some(tok), None).await;
    assert_eq!(st_prog, 200, "p4 progress failed: {body_prog}");
    assert_eq!(body_prog["progress"]["state"], "running");

    let (st_cancel, _) = http_json(
        port,
        "POST",
        CHILDREN_CANCEL_PATH,
        Some(tok),
        Some(json!({ "childId": child_id, "reason": "stop" })),
    )
    .await;
    assert_eq!(st_cancel, 200);

    let p4_collect = CHILDREN_COLLECT_PATH.replace("/_pi-roam/", "/_p4/");
    let (st_col, body_col) = http_json(
        port,
        "POST",
        &p4_collect,
        Some(tok),
        Some(json!({ "childId": child_id })),
    )
    .await;
    assert_eq!(st_col, 200, "p4 collect failed: {body_col}");
    assert_eq!(body_col["collect"]["state"], "cancelled");

    let (st_cp, _) = http_json(
        port,
        "POST",
        CHILDREN_CANCEL_PARENT_PATH,
        Some(tok),
        Some(json!({ "parentSessionId": "main-sess-1" })),
    )
    .await;
    assert_eq!(st_cp, 200);

    let (st_status, body_status) = http_json(port, "GET", CHILDREN_STATUS_PATH, Some(tok), None).await;
    assert_eq!(st_status, 200);
    assert_eq!(body_status["status"]["activeRunning"], 0);
    assert_eq!(body_status["status"]["orphanRunning"], 0);

    server.shutdown().await;
}
