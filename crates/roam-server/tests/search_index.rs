//! PR-36 integration tests: disposable `server/search.sqlite`, per-conversation watermarks,
//! incremental repair, atomic rebuild, live `SessionAccess` enforcement, agent-local
//! earlier-message retrieval after compaction, live restart/index-loss E2E, and 100k-entry
//! first-20-hits latency benchmark.

use roam_data::index::{
    BranchInfo, ConversationSource, IndexableEntry, SearchIndexStore, SearchPage, SearchQuery, full_scan_search,
};
use roam_server::boot::{BootedServer, ListenSpec, ServerBootConfig, ServerPaths};
use roam_server::identity::{AuthSession, PersonRole, wall_now_ms};
use roam_server::lease::PeerAuthPolicy;
use roam_server::search_jobs::{
    CONTEXT_READ_MESSAGE_TOOL, CONTEXT_READ_PATH, CONTEXT_SEARCH_HISTORY_TOOL, CONTEXT_SEARCH_PATH,
    ContextReadResponse, ContextSearchResponse, GlobalSearchRequest, SEARCH_QUERY_PATH, SEARCH_REBUILD_PATH,
    SEARCH_REPAIR_PATH, SEARCH_STATUS_PATH, register_context_tools,
};
use roam_server::session::{
    CreateSessionInput, HistoryEntry, MoveSessionInput, SessionBranch, SessionWorkspaceManager,
};
use roam_server::things_admin::ShareRole;
use roam_server::turn::{SessionAccessContext, ToolCallOutcome, ToolCallRequest, ToolDispatcher};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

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
        build: Some("test-pr36".to_owned()),
        epoch: Some(1),
        supervisor_pid: None,
        no_open: true,
        auth: PeerAuthPolicy::current_user(),
        config: None,
    };
    BootedServer::boot(cfg).await.expect("boot roam-server")
}

fn mint_person_auth(server: &BootedServer, name: &str, role: PersonRole) -> (AuthSession, String) {
    let now = wall_now_ms();
    let person = server.identity().create_person(name, role, now).expect("create person");
    let issued = server
        .identity()
        .issue_sign_in(&person.person_id, name, "browser", None, now)
        .expect("issue sign-in");
    (issued.session, issued.token)
}

async fn http_json(port: u16, method: &str, path: &str, token: &str, body: Option<Value>) -> (u16, Value) {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect test server");
    let payload = body.map_or_default(|v| serde_json::to_vec(&v).expect("encode json"));
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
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

fn append_msg(
    sessions: &SessionWorkspaceManager,
    session_id: &str,
    branch_id: &str,
    entry_id: &str,
    role: &str,
    content: &str,
    created_at_ms: u64,
) -> HistoryEntry {
    sessions
        .storage()
        .append_history(HistoryEntry {
            seq: 0,
            entry_id: entry_id.to_owned(),
            session_id: session_id.to_owned(),
            branch_id: branch_id.to_owned(),
            turn_id: None,
            epoch: 1,
            role: role.to_owned(),
            content: content.to_owned(),
            model: None,
            submit_id: None,
            created_at_ms,
        })
        .expect("append history")
}

#[tokio::test]
async fn http_routes_parity_live_role_changes_and_zero_source_mutation() {
    let tmp = make_short_tempdir();
    let server = boot_test_server(&tmp).await;
    let port = server.port();

    let (alice, alice_tok) = mint_person_auth(&server, "Alice", PersonRole::Owner);
    let (bob, bob_tok) = mint_person_auth(&server, "Bob", PersonRole::Member);

    let s_shared = server
        .sessions()
        .create_session(
            &alice,
            CreateSessionInput {
                name: "Shared Session".to_owned(),
                is_private: Some(false),
                ..Default::default()
            },
        )
        .expect("create shared session");

    append_msg(
        server.sessions(),
        &s_shared.id,
        &s_shared.active_branch_id,
        "e1",
        "user",
        "Deploy café résumé pipeline for next/diff.ts 🚀",
        1_000,
    );
    append_msg(
        server.sessions(),
        &s_shared.id,
        &s_shared.active_branch_id,
        "e2",
        "assistant",
        "東京タワーの検索履歴を確認しました deployment_ok",
        2_000,
    );
    // Add an orphaned branch entry that must not appear in default active-lineage search
    server
        .sessions()
        .storage()
        .upsert_branch(
            &s_shared.id,
            &SessionBranch {
                id: "orphan-br".to_owned(),
                name: "Orphan".to_owned(),
                parent_branch_id: Some(s_shared.active_branch_id.clone()),
                fork_seq: 1,
                head_seq: 3,
                created_at_ms: 2_500,
            },
        )
        .expect("upsert orphan branch");
    append_msg(
        server.sessions(),
        &s_shared.id,
        "orphan-br",
        "e3",
        "user",
        "Deploy orphan secret café branch",
        3_000,
    );

    // Snapshot source history before any indexing or search
    let history_before = server
        .sessions()
        .storage()
        .list_all_history(&s_shared.id)
        .expect("snapshot history before");

    let (st_rep, rep_val) = http_json(port, "POST", SEARCH_REPAIR_PATH, &alice_tok, None).await;
    assert_eq!(st_rep, 200);
    assert_eq!(rep_val["entriesIndexed"].as_u64(), Some(3));

    // Query via /_ultron-roam/search/query (POST) and /_ultron-roam/search/query (GET)
    let (st_q1, q1_val) = http_json(
        port,
        "POST",
        SEARCH_QUERY_PATH,
        &bob_tok,
        Some(json!({ "query": "café", "limit": 10 })),
    )
    .await;
    assert_eq!(st_q1, 200);
    let page1: SearchPage = serde_json::from_value(q1_val).expect("parse SearchPage");
    assert_eq!(page1.total_hits, 1, "orphan branch must be excluded by default");
    assert_eq!(page1.hits[0].entry_id, "e1");

    let (st_p4, p4_val) = http_json(
        port,
        "GET",
        "/_ultron-roam/search/query?q=%E6%A4%9C%E7%B4%A2%E5%B1%A5%E6%AD%B4",
        &bob_tok,
        None,
    )
    .await;
    assert_eq!(st_p4, 200);
    let page_cjk: SearchPage = serde_json::from_value(p4_val).expect("parse CJK page");
    assert_eq!(page_cjk.total_hits, 1);
    assert!(page_cjk.hits[0].snippet.contains("[[検索履歴]]"));

    let sources = server.search_jobs().snapshot_sources().expect("snapshot sources");
    let mut allowed_bob = BTreeSet::new();
    allowed_bob.insert(s_shared.id.clone());
    let scan_page = full_scan_search(
        &sources,
        &SearchQuery {
            query: "café".to_owned(),
            session_filter: Some(allowed_bob),
            limit: 10,
            ..Default::default()
        },
    )
    .expect("full scan");
    assert_eq!(page1, scan_page);

    // Live role change: move session private -> Bob immediately sees zero hits, counts, or suggestions
    server
        .sessions()
        .move_session(
            &s_shared.id,
            &alice,
            MoveSessionInput {
                workspace_id: None,
                folder_path: None,
                machine: None,
                is_private: Some(true),
            },
        )
        .expect("move private");

    let (st_bob_after, bob_after_val) = http_json(
        port,
        "POST",
        SEARCH_QUERY_PATH,
        &bob_tok,
        Some(json!({ "query": "café", "limit": 10 })),
    )
    .await;
    assert_eq!(st_bob_after, 200);
    let bob_after: SearchPage = serde_json::from_value(bob_after_val).expect("parse bob after");
    assert_eq!(bob_after.total_hits, 0);
    assert!(bob_after.hits.is_empty());
    assert!(bob_after.suggestions.is_empty());

    // Status for Bob must not leak private session watermark
    let (st_status, bob_status) = http_json(port, "GET", SEARCH_STATUS_PATH, &bob_tok, None).await;
    assert_eq!(st_status, 200);
    assert_eq!(bob_status["conversationCount"].as_u64(), Some(0));

    // Explicit session_id query by Bob must be 403 Forbidden
    let (st_forb, _) = http_json(
        port,
        "POST",
        SEARCH_QUERY_PATH,
        &bob_tok,
        Some(json!({ "query": "café", "sessionId": s_shared.id })),
    )
    .await;
    assert_eq!(st_forb, 403);

    // Grant Viewer to Bob -> immediately visible again
    server
        .sessions()
        .set_session_access_grant(&s_shared.id, &alice, &bob.person_id, ShareRole::Viewer)
        .expect("grant viewer");
    let (st_bob_grant, bob_grant_val) = http_json(
        port,
        "POST",
        SEARCH_QUERY_PATH,
        &bob_tok,
        Some(json!({ "query": "café", "limit": 10 })),
    )
    .await;
    assert_eq!(st_bob_grant, 200);
    let bob_grant: SearchPage = serde_json::from_value(bob_grant_val).expect("parse bob grant");
    assert_eq!(bob_grant.total_hits, 1);

    let (st_reb, reb_val) = http_json(port, "POST", SEARCH_REBUILD_PATH, &alice_tok, None).await;
    assert_eq!(st_reb, 200);
    assert_eq!(reb_val["rebuilt"].as_bool(), Some(true));

    let history_after = server
        .sessions()
        .storage()
        .list_all_history(&s_shared.id)
        .expect("snapshot history after");
    assert_eq!(history_before, history_after);

    server.shutdown().await;
}

#[tokio::test]
async fn agent_local_context_tools_post_compaction_and_isolation() {
    let tmp = make_short_tempdir();
    let server = boot_test_server(&tmp).await;
    let port = server.port();

    let (alice, alice_tok) = mint_person_auth(&server, "Alice", PersonRole::Owner);
    let (bob, _bob_tok) = mint_person_auth(&server, "Bob", PersonRole::Member);

    let s_alice = server
        .sessions()
        .create_session(
            &alice,
            CreateSessionInput {
                name: "Alice Session".to_owned(),
                is_private: Some(true),
                ..Default::default()
            },
        )
        .expect("create alice session");
    let s_bob = server
        .sessions()
        .create_session(
            &bob,
            CreateSessionInput {
                name: "Bob Private".to_owned(),
                is_private: Some(true),
                ..Default::default()
            },
        )
        .expect("create bob session");

    let e1 = append_msg(
        server.sessions(),
        &s_alice.id,
        &s_alice.active_branch_id,
        "a-1",
        "user",
        "Original architectural decision: use atomic staging rename for search.sqlite",
        100,
    );
    append_msg(
        server.sessions(),
        &s_alice.id,
        &s_alice.active_branch_id,
        "a-2",
        "assistant",
        "Confirmed staging rename with rustix::fs::rename",
        200,
    );
    append_msg(
        server.sessions(),
        &s_alice.id,
        &s_alice.active_branch_id,
        "a-3",
        "user",
        "Post-compaction follow-up question",
        300,
    );
    let bob_e1 = append_msg(
        server.sessions(),
        &s_bob.id,
        &s_bob.active_branch_id,
        "b-1",
        "user",
        "TOP_SECRET_BOB_TOKEN_XYZ atomic staging",
        150,
    );

    server.search_jobs().sync_now().expect("sync index");

    // Simulate context compaction on Alice's TurnDriver
    let driver = server.harness().driver_for(&s_alice.id).expect("driver_for alice");
    driver
        .compact("Compacted earlier messages into summary")
        .expect("compact");
    register_context_tools(driver.tools(), Arc::clone(server.search_jobs())).expect("register context tools");

    let caller_ctx = SessionAccessContext {
        person_id: alice.person_id.clone(),
        role: ShareRole::Admin,
        work_lease_id: "wl-1".to_owned(),
        epoch: 1,
        revoked_tools: Default::default(),
        work_revoked: false,
    };

    // 1. Agent-local search finds earlier pre-compaction message in its own session
    let search_out = driver
        .tools()
        .dispatch(
            &driver.storage(),
            ToolCallRequest {
                call_id: "c-search-1".to_owned(),
                turn_id: "t-1".to_owned(),
                session_id: s_alice.id.clone(),
                tool_name: CONTEXT_SEARCH_HISTORY_TOOL.to_owned(),
                arguments: json!({ "query": "atomic staging", "limit": 5 }),
                caller_access: caller_ctx.clone(),
                deadline_ms: None,
            },
            tokio::sync::watch::channel(false).1,
        )
        .await;
    let search_json = match search_out {
        ToolCallOutcome::Succeeded { output, .. } => output,
        other => panic!("expected Succeeded, got {other:?}"),
    };
    let ctx_search: ContextSearchResponse = serde_json::from_value(search_json).expect("decode ContextSearchResponse");
    assert_eq!(ctx_search.session_id, s_alice.id);
    assert_eq!(ctx_search.hits.len(), 1);
    assert_eq!(ctx_search.hits[0].entry_id, e1.entry_id);
    let stable_ref = ctx_search.hits[0].entry_ref.clone();

    // 2. Agent-local read by stable reference returns exact original content + neighbor
    let read_out = driver
        .tools()
        .dispatch(
            &driver.storage(),
            ToolCallRequest {
                call_id: "c-read-1".to_owned(),
                turn_id: "t-1".to_owned(),
                session_id: s_alice.id.clone(),
                tool_name: CONTEXT_READ_MESSAGE_TOOL.to_owned(),
                arguments: json!({ "mode": "items", "entryRef": stable_ref, "around": 1 }),
                caller_access: caller_ctx.clone(),
                deadline_ms: None,
            },
            tokio::sync::watch::channel(false).1,
        )
        .await;
    let read_json = match read_out {
        ToolCallOutcome::Succeeded { output, .. } => output,
        other => panic!("expected Succeeded, got {other:?}"),
    };
    let ctx_read: ContextReadResponse = serde_json::from_value(read_json).expect("decode ContextReadResponse");
    assert_eq!(ctx_read.messages.len(), 2);
    assert_eq!(ctx_read.messages[0].content, e1.content);

    // 3. Cross-session isolation: attempting to search or read Bob's session is rejected
    let cross_search = driver
        .tools()
        .dispatch(
            &driver.storage(),
            ToolCallRequest {
                call_id: "c-cross-1".to_owned(),
                turn_id: "t-1".to_owned(),
                session_id: s_alice.id.clone(),
                tool_name: CONTEXT_SEARCH_HISTORY_TOOL.to_owned(),
                arguments: json!({ "query": "TOP_SECRET_BOB_TOKEN_XYZ", "sessionId": s_bob.id }),
                caller_access: caller_ctx.clone(),
                deadline_ms: None,
            },
            tokio::sync::watch::channel(false).1,
        )
        .await;
    assert!(matches!(cross_search, ToolCallOutcome::Failed { .. }));

    let cross_read = driver
        .tools()
        .dispatch(
            &driver.storage(),
            ToolCallRequest {
                call_id: "c-cross-2".to_owned(),
                turn_id: "t-1".to_owned(),
                session_id: s_alice.id.clone(),
                tool_name: CONTEXT_READ_MESSAGE_TOOL.to_owned(),
                arguments: json!({
                    "mode": "items",
                    "entryRef": format!("{}:{}", s_bob.id, bob_e1.entry_id)
                }),
                caller_access: caller_ctx.clone(),
                deadline_ms: None,
            },
            tokio::sync::watch::channel(false).1,
        )
        .await;
    assert!(matches!(cross_read, ToolCallOutcome::Failed { .. }));

    let (st_cs, cs_val) = http_json(
        port,
        "POST",
        CONTEXT_SEARCH_PATH,
        &alice_tok,
        Some(json!({ "sessionId": s_alice.id, "query": "rustix" })),
    )
    .await;
    assert_eq!(st_cs, 200);
    let cs: ContextSearchResponse = serde_json::from_value(cs_val).expect("parse http context search");
    assert_eq!(cs.hits.len(), 1);

    let (st_cr, cr_val) = http_json(
        port,
        "POST",
        "/_ultron-roam/context/read",
        &alice_tok,
        Some(json!({ "sessionId": s_alice.id, "mode": "tail", "count": 2 })),
    )
    .await;
    assert_eq!(st_cr, 200);
    let cr: ContextReadResponse = serde_json::from_value(cr_val).expect("parse http context read");
    assert_eq!(cr.messages.len(), 2);

    // Direct HTTP context read on Bob's private session by Alice (not owner/granted) -> 403
    let (st_forb, _) = http_json(
        port,
        "POST",
        CONTEXT_READ_PATH,
        &alice_tok,
        Some(json!({ "sessionId": s_bob.id, "mode": "tail", "count": 5 })),
    )
    .await;
    assert_eq!(st_forb, 403);

    server.shutdown().await;
}

#[tokio::test]
async fn live_real_surface_two_private_sessions_restart_and_index_loss() {
    let tmp = make_short_tempdir();
    let server = boot_test_server(&tmp).await;
    let port = server.port();

    let (alice, alice_tok) = mint_person_auth(&server, "Alice", PersonRole::Owner);
    let (bob, bob_tok) = mint_person_auth(&server, "Bob", PersonRole::Member);

    let s_alice = server
        .sessions()
        .create_session(
            &alice,
            CreateSessionInput {
                name: "Alice Private".to_owned(),
                is_private: Some(true),
                ..Default::default()
            },
        )
        .expect("alice session");
    let s_bob = server
        .sessions()
        .create_session(
            &bob,
            CreateSessionInput {
                name: "Bob Private".to_owned(),
                is_private: Some(true),
                ..Default::default()
            },
        )
        .expect("bob session");

    append_msg(
        server.sessions(),
        &s_alice.id,
        &s_alice.active_branch_id,
        "ap-1",
        "user",
        "SHARED_AUDIT_TOKEN_777 ALICE_PRIVATE_ALPHA_991 alicesecretword",
        10_000,
    );
    append_msg(
        server.sessions(),
        &s_bob.id,
        &s_bob.active_branch_id,
        "bp-1",
        "user",
        "SHARED_AUDIT_TOKEN_777 BOB_PRIVATE_BETA_882 bobsecretword",
        11_000,
    );
    server.search_jobs().sync_now().expect("sync before restart");

    let (st_a1, a1_val) = http_json(
        port,
        "POST",
        SEARCH_QUERY_PATH,
        &alice_tok,
        Some(json!({ "query": "SHARED_AUDIT_TOKEN_777" })),
    )
    .await;
    assert_eq!(st_a1, 200);
    let a1: SearchPage = serde_json::from_value(a1_val).expect("parse a1");
    assert_eq!(a1.total_hits, 1);
    assert_eq!(a1.hits[0].session_id, s_alice.id);

    let (st_b1, b1_val) = http_json(
        port,
        "POST",
        SEARCH_QUERY_PATH,
        &bob_tok,
        Some(json!({ "query": "SHARED_AUDIT_TOKEN_777" })),
    )
    .await;
    assert_eq!(st_b1, 200);
    let b1: SearchPage = serde_json::from_value(b1_val).expect("parse b1");
    assert_eq!(b1.total_hits, 1);
    assert_eq!(b1.hits[0].session_id, s_bob.id);

    // Zero suggestion or count leakage when Bob searches prefix of Alice's private word
    let (_, b_leak_val) = http_json(
        port,
        "POST",
        SEARCH_QUERY_PATH,
        &bob_tok,
        Some(json!({ "query": "alicesecret" })),
    )
    .await;
    let b_leak: SearchPage = serde_json::from_value(b_leak_val).expect("parse b_leak");
    assert_eq!(b_leak.total_hits, 0);
    assert!(b_leak.hits.is_empty());
    assert!(b_leak.suggestions.is_empty());

    // Stop server, move search.sqlite aside, reboot server (triggers automatic rebuild)
    let index_path = tmp.path().join("d/server/search.sqlite");
    assert!(index_path.exists(), "search.sqlite must exist before stop");
    server.shutdown().await;

    let moved_aside = tmp.path().join("d/server/search.sqlite.moved_aside");
    rustix::fs::rename(&index_path, &moved_aside).expect("move search.sqlite aside");
    let _ = fs::remove_file(tmp.path().join("d/server/search.sqlite-wal"));
    let _ = fs::remove_file(tmp.path().join("d/server/search.sqlite-shm"));
    assert!(!index_path.exists());

    let rebooted = boot_test_server(&tmp).await;
    let new_port = rebooted.port();
    assert!(index_path.exists(), "search.sqlite must be rebuilt on reboot");

    // Verify identical permitted IDs and zero leakage after restart & rebuild
    let (st_a2, a2_val) = http_json(
        new_port,
        "POST",
        SEARCH_QUERY_PATH,
        &alice_tok,
        Some(json!({ "query": "SHARED_AUDIT_TOKEN_777" })),
    )
    .await;
    assert_eq!(st_a2, 200);
    let a2: SearchPage = serde_json::from_value(a2_val).expect("parse a2");
    assert_eq!(a2.hits, a1.hits);
    assert_eq!(a2.total_hits, 1);

    let (st_b2, b2_val) = http_json(
        new_port,
        "POST",
        SEARCH_QUERY_PATH,
        &bob_tok,
        Some(json!({ "query": "SHARED_AUDIT_TOKEN_777" })),
    )
    .await;
    assert_eq!(st_b2, 200);
    let b2: SearchPage = serde_json::from_value(b2_val).expect("parse b2");
    assert_eq!(b2.hits, b1.hits);
    assert_eq!(b2.total_hits, 1);

    let (_, b_leak2_val) = http_json(
        new_port,
        "POST",
        SEARCH_QUERY_PATH,
        &bob_tok,
        Some(json!({ "query": "alicesecret" })),
    )
    .await;
    let b_leak2: SearchPage = serde_json::from_value(b_leak2_val).expect("parse b_leak2");
    assert_eq!(b_leak2.total_hits, 0);
    assert!(b_leak2.suggestions.is_empty());

    // Worker tool retrieval after rebuild also works and stays isolated
    let driver = rebooted.harness().driver_for(&s_bob.id).expect("bob driver");
    register_context_tools(driver.tools(), Arc::clone(rebooted.search_jobs())).expect("reg tools");
    let worker_out = driver
        .tools()
        .dispatch(
            &driver.storage(),
            ToolCallRequest {
                call_id: "w-1".to_owned(),
                turn_id: "wt-1".to_owned(),
                session_id: s_bob.id.clone(),
                tool_name: CONTEXT_SEARCH_HISTORY_TOOL.to_owned(),
                arguments: json!({ "query": "BOB_PRIVATE_BETA_882" }),
                caller_access: SessionAccessContext {
                    person_id: bob.person_id.clone(),
                    role: ShareRole::Admin,
                    work_lease_id: "wl-bob".to_owned(),
                    epoch: 1,
                    revoked_tools: Default::default(),
                    work_revoked: false,
                },
                deadline_ms: None,
            },
            tokio::sync::watch::channel(false).1,
        )
        .await;
    let worker_json = match worker_out {
        ToolCallOutcome::Succeeded { output, .. } => output,
        other => panic!("expected worker Succeeded, got {other:?}"),
    };
    let w_res: ContextSearchResponse = serde_json::from_value(worker_json).expect("decode worker search");
    assert_eq!(w_res.hits.len(), 1);
    assert_eq!(w_res.hits[0].entry_id, "bp-1");

    rebooted.shutdown().await;
}

#[tokio::test]
async fn concurrent_commits_schema_mismatch_and_interrupted_rebuild() {
    let tmp = make_short_tempdir();
    let server = boot_test_server(&tmp).await;
    let (alice, _tok) = mint_person_auth(&server, "Alice", PersonRole::Owner);

    let sess = server
        .sessions()
        .create_session(
            &alice,
            CreateSessionInput {
                name: "Concurrent".to_owned(),
                is_private: Some(false),
                ..Default::default()
            },
        )
        .expect("create session");

    let sessions_w = Arc::clone(server.sessions());
    let jobs_r = Arc::clone(server.search_jobs());
    let sid = sess.id.clone();
    let br = sess.active_branch_id.clone();
    let alice_clone = alice.clone();

    let writer = tokio::spawn(async move {
        for i in 1..=60u64 {
            append_msg(
                &sessions_w,
                &sid,
                &br,
                &format!("c-{i}"),
                "user",
                &format!("concurrent payload token_{i} common_needle"),
                1_000 + i,
            );
            tokio::task::yield_now().await;
        }
    });

    let reader = tokio::spawn(async move {
        for _ in 0..20 {
            let _ = jobs_r.sync_now().expect("sync during concurrent commits");
            let page = jobs_r
                .global_search(
                    &alice_clone,
                    &GlobalSearchRequest {
                        query: "common_needle".to_owned(),
                        limit: Some(20),
                        ..Default::default()
                    },
                )
                .expect("search during concurrent commits");
            assert!(page.total_hits <= 60);
            tokio::task::yield_now().await;
        }
    });

    writer.await.expect("writer join");
    reader.await.expect("reader join");

    server.search_jobs().sync_now().expect("final sync");
    let st = server.search_jobs().status(&alice).expect("status");
    assert_eq!(st.watermarks[0].last_indexed_seq, 60);

    // Interrupted staging file leaves live index serving all 60 hits
    let sources = server.search_jobs().snapshot_sources().expect("snapshot");
    let staging = server
        .search_jobs()
        .index()
        .write_interrupted_staging_file(&sources, wall_now_ms())
        .expect("staging");
    assert!(staging.exists());
    let page = server
        .search_jobs()
        .global_search(
            &alice,
            &GlobalSearchRequest {
                query: "common_needle".to_owned(),
                limit: Some(20),
                ..Default::default()
            },
        )
        .expect("search during interrupted staging");
    assert_eq!(page.total_hits, 60);
    let _ = fs::remove_file(&staging);

    // Schema mismatch triggers automatic atomic rebuild on next global_search
    {
        let conn = Connection::open(server.search_jobs().index().db_path()).expect("open raw");
        conn.execute("UPDATE search_meta SET value = '42' WHERE key = 'schema_version'", [])
            .expect("mutate schema_version");
    }
    let page_after_mismatch = server
        .search_jobs()
        .global_search(
            &alice,
            &GlobalSearchRequest {
                query: "common_needle".to_owned(),
                limit: Some(20),
                ..Default::default()
            },
        )
        .expect("auto rebuild on schema mismatch");
    assert_eq!(page_after_mismatch.total_hits, 60);

    server.shutdown().await;
}

#[test]
fn perf_benchmark_100k_entries_first_20_hits_under_200ms_p95() {
    let tmp = make_short_tempdir();
    let db_path = tmp.path().join("server/search.sqlite");
    let store = SearchIndexStore::open(&db_path).expect("open 100k store");

    let sessions_count = 10usize;
    let entries_per_session = 10_000u64;
    let mut sources = Vec::with_capacity(sessions_count);
    for s_idx in 0..sessions_count {
        let sid = format!("perf-session-{s_idx:02}");
        let mut entries = Vec::with_capacity(entries_per_session as usize);
        for seq in 1..=entries_per_session {
            let bucket = (seq + s_idx as u64) % 50;
            let content = if bucket == 0 {
                format!("deploy release target_{bucket} needle_perf_hot session_{s_idx} seq_{seq}")
            } else {
                format!("routine log entry bucket_{bucket} session_{s_idx} seq_{seq} alpha beta")
            };
            entries.push(IndexableEntry {
                session_id: sid.clone(),
                seq,
                entry_id: format!("e-{seq}"),
                branch_id: "main".to_owned(),
                role: if seq % 2 == 0 { "assistant" } else { "user" }.to_owned(),
                author_id: Some("owner".to_owned()),
                content,
                created_at_ms: 1_700_000_000_000 + seq * 10 + s_idx as u64,
            });
        }
        sources.push(ConversationSource {
            session_id: sid,
            active_branch_id: "main".to_owned(),
            branches: vec![BranchInfo {
                id: "main".to_owned(),
                parent_branch_id: None,
                fork_seq: 0,
            }],
            entries,
            deleted: false,
        });
    }

    let build_start = Instant::now();
    let rep = store.rebuild_atomic(&sources, wall_now_ms()).expect("rebuild 100k");
    assert_eq!(rep.entries_indexed, 100_000);
    let build_ms = build_start.elapsed().as_secs_f64() * 1000.0;

    let mut allowed = BTreeSet::new();
    for s_idx in 0..5 {
        allowed.insert(format!("perf-session-{s_idx:02}"));
    }

    // Warmup
    let warmup = store
        .search(&SearchQuery {
            query: "needle_perf_hot".to_owned(),
            session_filter: Some(allowed.clone()),
            limit: 20,
            ..Default::default()
        })
        .expect("warmup search");
    assert_eq!(warmup.hits.len(), 20);
    assert_eq!(warmup.total_hits, 1_000);

    // Measure 40 API-clock queries for first 20 hits among 100,000 entries
    let mut samples_ms = Vec::with_capacity(40);
    for i in 0..40usize {
        let q = if i % 2 == 0 {
            "needle_perf_hot"
        } else {
            "deploy release"
        };
        let t0 = Instant::now();
        let page = store
            .search(&SearchQuery {
                query: q.to_owned(),
                session_filter: Some(allowed.clone()),
                limit: 20,
                ..Default::default()
            })
            .expect("perf query");
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(page.hits.len(), 20);
        samples_ms.push(elapsed_ms);
    }
    samples_ms.sort_by(f64::total_cmp);
    let p50 = samples_ms[samples_ms.len() / 2];
    let p95_idx = ((samples_ms.len() as f64) * 0.95).ceil() as usize - 1;
    let p95 = samples_ms[p95_idx.min(samples_ms.len() - 1)];

    println!("[perf-100k] indexed=100000 build_ms={build_ms:.2} queries=40 p50={p50:.2}ms p95={p95:.2}ms cap=200.00ms");
    assert!(p95 <= 200.0, "100k search p95 ({p95:.2}ms) exceeded 200.0ms budget");
}
