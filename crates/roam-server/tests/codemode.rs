use roam_codemode::{CodemodeErrorKind, CodemodeLimits};
use roam_data::link::WsConfig;
use roam_data::reactor::{ChordReactor, ReactorConfig};
use roam_server::codemode::{
    CODEMODE_CATALOG_PATH, CODEMODE_DISCOVER_PATH, CODEMODE_EXECUTE_PATH, CODEMODE_TOOL_NAME, CodemodeThingEntry,
    CodemodeWorkspaceEntry, RoamCodemodeRuntime, mount_codemode_routes, register_codemode_tools,
};
use roam_server::http::HttpRouter;
use roam_server::identity::{IdentityStore, PersonRole, wall_now_ms};
use roam_server::origin::{HostPolicy, SharedHostPolicy, SignInLinks};
use roam_server::things_admin::ShareRole;
use roam_server::turn::{
    FnToolHandler, ProviderChunk, ScriptedProvider, SessionAccessContext, StartTurnInput, ThingHarness, ToolDefinition,
    ToolDispatcher, TurnDeadline, TurnDriver, TurnState,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn http_call(addr: SocketAddr, method: &str, path: &str, token: Option<&str>, body: &[u8]) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let auth = token.map_or_default(|t| format!("Authorization: Bearer {t}\r\n"));
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        addr.port(),
        body.len()
    );
    stream.write_all(req.as_bytes()).await.expect("write head");
    stream.write_all(body).await.expect("write body");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("read resp");
    let text = String::from_utf8_lossy(&raw);
    let (head, payload) = text.split_once("\r\n\r\n").expect("http split");
    let status: u16 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .expect("status");
    let json_body: Value = serde_json::from_str(payload.trim()).unwrap_or_else(|_| json!({ "raw": payload }));
    (status, json_body)
}

#[tokio::test]
async fn codemode_dispatcher_bridge_workspace_parity_auth_and_large_output_ref() {
    let runtime = Arc::new(RoamCodemodeRuntime::new().expect("codemode runtime"));
    runtime.workspaces().upsert_workspace(CodemodeWorkspaceEntry {
        workspace: "ws-eng".to_owned(),
        name: "Engineering".to_owned(),
        role: ShareRole::Editor,
    });
    runtime.workspaces().add_thing(CodemodeThingEntry {
        thing: "thing-coding-1".to_owned(),
        kind: "pi__tools__coding".to_owned(),
        workspace: "ws-eng".to_owned(),
        in_effect: true,
        from: "ws-eng".to_owned(),
        may: vec!["read".to_owned(), "edit".to_owned()],
    });

    let driver = TurnDriver::open_in_memory("sess-cm-1", ".").expect("driver");
    register_codemode_tools(&driver, Arc::clone(&runtime)).expect("register codemode tools");

    driver
        .tools()
        .register(
            ToolDefinition {
                name: "pi__things__big_blob".to_owned(),
                namespace: "thingTools".to_owned(),
                description: "Returns a large payload to test receiver-scoped output handles".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "required": ["size"],
                    "properties": { "size": { "type": "integer" } },
                    "additionalProperties": false
                }),
                required_role: ShareRole::Viewer,
                has_external_side_effect: false,
                default_timeout_ms: 5_000,
            },
            Arc::new(FnToolHandler::new(|req, _cancel| {
                Box::pin(async move {
                    let size = req.arguments.get("size").and_then(Value::as_u64).unwrap_or(100) as usize;
                    Ok(json!({ "blob": "a".repeat(size) }))
                })
            })),
        )
        .expect("register big_blob");

    let code = r#"
        const ws = await tools.pi__things__workspace__workspaces({});
        const coding = await tools.pi__things__workspace__things({ kind: "pi__tools__coding" });
        const echoed = await api("thingTools").echo({ message: "hi-roam" });
        const big = await api("thingTools").big_blob({ size: 20000 });
        return {
            wsCount: ws.length,
            codingThing: coding[0].thing,
            echoed: echoed.echoed,
            hasOutputHandle: Boolean(big.__outputHandle && big.__outputHandle.refId.startsWith("sha256:"))
        };
    "#;

    let res = runtime
        .execute_for_driver(
            &driver,
            SessionAccessContext::default(),
            "turn-cm-1".to_owned(),
            code.to_owned(),
            BTreeMap::new(),
            CodemodeLimits::default(),
        )
        .await;

    assert!(res.ok, "codemode error: {:?}", res.error);
    assert_eq!(
        res.value,
        Some(json!({
            "wsCount": 2,
            "codingThing": "thing-coding-1",
            "echoed": "hi-roam",
            "hasOutputHandle": true
        }))
    );

    driver.authorizer().revoke_tool("pi__things__echo");
    let revoked = runtime
        .execute_for_driver(
            &driver,
            SessionAccessContext::default(),
            "turn-cm-2".to_owned(),
            "return await api('thingTools').echo({ message: 'blocked' });".to_owned(),
            BTreeMap::new(),
            CodemodeLimits::default(),
        )
        .await;
    assert!(!revoked.ok);
    assert!(
        revoked.error.as_ref().is_some_and(|e| e.message.contains("denied:")),
        "expected live revocation denial, got {:?}",
        revoked.error
    );

    driver.authorizer().restore_tool("pi__things__echo");
    let bad_null = runtime
        .execute_for_driver(
            &driver,
            SessionAccessContext::default(),
            "turn-cm-3".to_owned(),
            "return await tools.pi__things__echo(null);".to_owned(),
            BTreeMap::new(),
            CodemodeLimits::default(),
        )
        .await;
    assert!(!bad_null.ok);
    assert!(
        bad_null
            .error
            .as_ref()
            .is_some_and(|e| e.message.contains("validation failed:")),
        "explicit null must fail object schema validation, got {:?}",
        bad_null.error
    );
}

#[tokio::test]
async fn codemode_http_routes_primary_and_p4_compat_authenticated() {
    let dir = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir");
    let harness = Arc::new(ThingHarness::new(dir.path().to_path_buf()));
    let runtime = Arc::new(RoamCodemodeRuntime::new().expect("codemode runtime"));
    let identity = Arc::new(IdentityStore::open_in_memory().expect("identity store"));
    let now = wall_now_ms();
    let owner = identity.ensure_owner("Codemode Owner", now).expect("owner");
    assert_eq!(owner.role, PersonRole::Owner);
    let (_, owner_link_tok, _) = identity.mint_owner_link(now).expect("mint link");
    let issued = identity
        .redeem_owner_link(&owner_link_tok, "Codemode Owner", now)
        .expect("redeem");

    let router = Arc::new(HttpRouter::new_with_identity(
        SharedHostPolicy::new(HostPolicy::default(), Arc::new(SignInLinks::default())),
        ChordReactor::new(ReactorConfig::standard()),
        WsConfig::chord(),
        Arc::clone(&identity),
    ));
    mount_codemode_routes(
        &router,
        Arc::clone(&harness),
        Arc::clone(&runtime),
        Arc::clone(&identity),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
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

    let (unauth_status, _) = http_call(
        addr,
        "GET",
        &format!("{CODEMODE_CATALOG_PATH}?sessionId=http-s1"),
        None,
        b"",
    )
    .await;
    assert_eq!(unauth_status, 401);

    let tok = Some(issued.token.as_str());
    let (cat_status, cat_json) = http_call(
        addr,
        "GET",
        &format!("{CODEMODE_CATALOG_PATH}?sessionId=http-s1"),
        tok,
        b"",
    )
    .await;
    assert_eq!(cat_status, 200);
    assert_eq!(cat_json["ok"], json!(true));

    let disc_body = serde_json::to_vec(&json!({
        "sessionId": "http-s1",
        "query": "echo message",
        "limit": 5
    }))
    .expect("body");
    let (disc_status, disc_json) = http_call(addr, "POST", CODEMODE_DISCOVER_PATH, tok, &disc_body).await;
    assert_eq!(disc_status, 200);
    assert_eq!(disc_json["search"]["matches"][0]["name"], json!("pi__things__echo"));

    let compat_exec_path = CODEMODE_EXECUTE_PATH.replace("/_pi-roam/", "/_p4/");
    let exec_body = serde_json::to_vec(&json!({
        "sessionId": "http-s1",
        "source": "const r = await api('thingTools').echo({ message: 'via-p4' }); return r.echoed;"
    }))
    .expect("body");
    let (exec_status, exec_json) = http_call(addr, "POST", &compat_exec_path, tok, &exec_body).await;
    assert_eq!(exec_status, 200);
    assert_eq!(exec_json["ok"], json!(true));
    assert_eq!(exec_json["result"]["value"], json!("via-p4"));

    srv_task.abort();
}

#[tokio::test]
async fn codemode_live_e2e_multi_step_turn_driver_and_fuel_cap() {
    let runtime = Arc::new(RoamCodemodeRuntime::new().expect("codemode runtime"));
    let driver = TurnDriver::open_in_memory("sess-e2e-cm", ".").expect("driver");
    register_codemode_tools(&driver, Arc::clone(&runtime)).expect("register codemode tools");

    let multi_step_script = r#"
        const found = await searchTools("workspaces", 5);
        const ws = await api("pi__things__workspace").workspaces({});
        const echoed = await api("thingTools").echo({ message: "ns-two:" + ws[0].workspace });
        return {
            discovered: found.matches.map((m) => m.name),
            workspace: ws[0].workspace,
            echoed: echoed.echoed
        };
    "#;

    let provider = ScriptedProvider::new(
        "fixture-codemode",
        vec![
            ProviderChunk::ToolCall {
                call_id: "cm-call-1".to_owned(),
                tool_name: CODEMODE_TOOL_NAME.to_owned(),
                arguments: json!({ "code": multi_step_script }),
            },
            ProviderChunk::ToolCall {
                call_id: "cm-call-2-fuel".to_owned(),
                tool_name: CODEMODE_TOOL_NAME.to_owned(),
                arguments: json!({
                    "code": "let x = 0; for (let i = 0; i < 1e8; i++) x += i; return x;",
                    "maxFuel": 1_500_000
                }),
            },
            ProviderChunk::TextDelta {
                text: "Completed codemode multi-step run.".to_owned(),
            },
        ],
    );

    let snap = driver
        .run_turn(
            &provider,
            StartTurnInput {
                model: "fixture-codemode-1".to_owned(),
                prompt: "Run multi-step codemode script".to_owned(),
                access: SessionAccessContext::default(),
                deadline: TurnDeadline::default(),
                image: None,
            },
        )
        .await
        .expect("turn completed");

    assert_eq!(snap.state, TurnState::Completed);

    let fuel_direct = runtime
        .execute_for_driver(
            &driver,
            SessionAccessContext::default(),
            "turn-fuel-check".to_owned(),
            "let x = 0; for (let i = 0; i < 1e8; i++) x += i; return x;".to_owned(),
            BTreeMap::new(),
            CodemodeLimits {
                max_fuel: 1_500_000,
                ..CodemodeLimits::default()
            },
        )
        .await;
    assert!(!fuel_direct.ok);
    assert_eq!(
        fuel_direct.error.as_ref().map(|e| e.kind),
        Some(CodemodeErrorKind::FuelExhausted)
    );
}
