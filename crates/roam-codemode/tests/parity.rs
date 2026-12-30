use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use roam_codemode::{
    BoxFuture, CodemodeCallStatus, CodemodeErrorKind, CodemodeExecutionRequest, CodemodeHostBridge, CodemodeLimits,
    CodemodeOutputHandle, CodemodeOutputItem, CodemodeToolCallInput, CodemodeToolCallReply, CodemodeToolSpec,
    InMemoryHostBridge, QUICKJS_WASM_SHA256, QUICKJS_WASM_VERSION, QuickJsWasmEngine, SearchDocument, comparable_name,
    find_tool_named, parse_codemode_source, pending_namespace_of, rank_documents, to_codemode_identifier,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{Notify, watch};

fn make_sample_bridge() -> Arc<InMemoryHostBridge> {
    let mut bridge = InMemoryHostBridge::new()
        .with_namespace_description("math", "Arithmetic helpers")
        .with_namespace_description("notes", "Workspace note operations");

    bridge.register(
        CodemodeToolSpec {
            name: "math__add".to_owned(),
            namespace: "math".to_owned(),
            description: "Adds two integers a and b".to_owned(),
            input_schema: Some(json!({
                "type": "object",
                "required": ["a", "b"],
                "properties": {
                    "a": { "type": "integer" },
                    "b": { "type": "integer" }
                }
            })),
            output_schema: Some(json!({ "type": "object", "properties": { "sum": { "type": "integer" } } })),
        },
        |input| {
            let a = input
                .argument
                .as_ref()
                .and_then(|v| v.get("a"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let b = input
                .argument
                .as_ref()
                .and_then(|v| v.get("b"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            CodemodeToolCallReply::ok(json!({ "sum": a + b }))
        },
    );

    bridge.register(
        CodemodeToolSpec {
            name: "notes__create_note".to_owned(),
            namespace: "notes".to_owned(),
            description: "Creates a note document in the workspace".to_owned(),
            input_schema: Some(json!({
                "type": "object",
                "required": ["title"],
                "properties": {
                    "title": { "type": "string", "description": "Note heading" }
                }
            })),
            output_schema: None,
        },
        |input| {
            let title = input
                .argument
                .as_ref()
                .and_then(|v| v.get("title"))
                .and_then(Value::as_str)
                .unwrap_or("untitled");
            CodemodeToolCallReply {
                status: CodemodeCallStatus::Ok,
                value: Some(json!({ "id": "note-1", "title": title })),
                error_message: None,
                nested_status: Some("created".to_owned()),
                output_handle: Some(CodemodeOutputHandle {
                    ref_id: "sha256:abc123".to_owned(),
                    receiver_session_id: input.session_id,
                    byte_len: 128,
                    preview: format!("note:{title}"),
                    status: "spilled".to_owned(),
                }),
            }
        },
    );

    Arc::new(bridge)
}

#[test]
fn names_ranking_and_source_directive_parity() {
    assert_eq!(QUICKJS_WASM_VERSION, "3.6.2");
    assert_eq!(QUICKJS_WASM_SHA256.len(), 64);

    assert_eq!(to_codemode_identifier("mcp__docs__search"), "mcp__docs__search");
    assert_eq!(to_codemode_identifier("my-tool"), "my_tool");
    assert_eq!(to_codemode_identifier("1abc"), "_abc");
    assert_eq!(to_codemode_identifier(""), "_");

    assert_eq!(comparable_name("Delete-File"), comparable_name("delete_file"));
    assert_eq!(comparable_name("deleteFile"), comparable_name("delete_file"));

    let items = vec!["alpha__read_file".to_owned(), "alpha__write_file".to_owned()];
    assert_eq!(
        find_tool_named(&items, "alpha__readFile", |s| s.as_str()).map(String::as_str),
        Some("alpha__read_file")
    );

    let ns = vec!["pi".to_owned(), "pi__things".to_owned()];
    assert_eq!(pending_namespace_of("pi__things__echo", &ns), Some("pi__things"));

    let parsed = parse_codemode_source("// @options: {\"max_output_tokens\": 512, \"timeout_ms\": 4000}\nreturn 1;")
        .expect("valid options");
    assert_eq!(parsed.options.max_output_tokens, Some(512));
    assert_eq!(parsed.options.timeout_ms, Some(4000));
    assert!(parsed.code.starts_with('\n'));

    assert!(parse_codemode_source("").is_err());
    assert!(parse_codemode_source("const x = 1;\n// @options: {}").is_err());
    assert!(parse_codemode_source("// @options: {\"unknown\": 1}\nreturn 1;").is_err());
    assert!(parse_codemode_source("// @options: {\"timeout_ms\": 0}\nreturn 1;").is_err());

    let docs = vec![
        SearchDocument {
            name: "window".to_owned(),
            text: "focus a window".to_owned(),
            namespace_text: None,
        },
        SearchDocument {
            name: "capture_display".to_owned(),
            text: "take a screenshot of a window".to_owned(),
            namespace_text: None,
        },
    ];
    let ranked = rank_documents("screenshot window", &docs, 5);
    assert_eq!(ranked.first().map(String::as_str), Some("capture_display"));
}

#[tokio::test]
async fn api_namespace_discovery_ranking_and_nested_handles() {
    let engine = QuickJsWasmEngine::new().expect("engine init");
    let bridge = make_sample_bridge();
    let (_tx, rx) = watch::channel(false);

    let code = r#"
        const mathNs = api("math");
        const decl = mathNs.declarations;
        const added = await mathNs.add({ a: 19, b: 23 });
        const found = await searchTools("note document", 5);
        const created = await api("notes").create_note({ title: "Design" });
        return {
            declHasAdd: decl.includes("math__add"),
            sum: added.sum,
            topMatch: found.matches[0].name,
            noteId: created.id,
            handleRef: created.__outputHandle ? created.__outputHandle.refId : null
        };
    "#;

    let res = engine
        .execute(
            CodemodeExecutionRequest {
                session_id: "sess-api".to_owned(),
                turn_id: "turn-1".to_owned(),
                source: code.to_owned(),
                store_snapshot: BTreeMap::new(),
                limits: CodemodeLimits::default(),
            },
            bridge,
            rx,
        )
        .await;

    assert!(res.ok, "unexpected error: {:?}", res.error);
    assert_eq!(
        res.value,
        Some(json!({
            "declHasAdd": true,
            "sum": 42,
            "topMatch": "notes__create_note",
            "noteId": "note-1",
            "handleRef": "sha256:abc123"
        }))
    );
    assert_eq!(res.calls.len(), 2);
    assert_eq!(res.calls[1].nested_status.as_deref(), Some("created"));
    assert_eq!(
        res.calls[1]
            .output_handle
            .as_ref()
            .map(|h| h.receiver_session_id.as_str()),
        Some("sess-api")
    );
}

#[tokio::test]
async fn strict_omitted_vs_null_arguments_preserved() {
    let seen: Arc<Mutex<Vec<Option<Value>>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen);
    let mut bridge = InMemoryHostBridge::new();
    bridge.register(
        CodemodeToolSpec {
            name: "probe".to_owned(),
            namespace: "diag".to_owned(),
            description: "Records whether argument was omitted or null".to_owned(),
            input_schema: None,
            output_schema: None,
        },
        move |input| {
            let tag = match &input.argument {
                None => "omitted",
                Some(Value::Null) => "null",
                Some(_) => "value",
            };
            seen_clone.lock().expect("lock").push(input.argument);
            CodemodeToolCallReply::ok(json!({ "tag": tag }))
        },
    );

    let engine = QuickJsWasmEngine::new().expect("engine");
    let (_tx, rx) = watch::channel(false);
    let res = engine
        .execute(
            CodemodeExecutionRequest {
                session_id: "sess-args".to_owned(),
                turn_id: "t1".to_owned(),
                source: r"
                    const a = await tools.probe();
                    const b = await tools.probe(undefined);
                    const c = await tools.probe(null);
                    const d = await tools.probe({ k: 1 });
                    return [a.tag, b.tag, c.tag, d.tag];
                "
                .to_owned(),
                store_snapshot: BTreeMap::new(),
                limits: CodemodeLimits::default(),
            },
            Arc::new(bridge),
            rx,
        )
        .await;

    assert!(res.ok, "error: {:?}", res.error);
    assert_eq!(res.value, Some(json!(["omitted", "omitted", "null", "value"])));
    let recorded = seen.lock().expect("lock");
    assert_eq!(
        recorded.as_slice(),
        &[None, None, Some(Value::Null), Some(json!({ "k": 1 }))]
    );
}

#[tokio::test]
async fn output_helpers_image_fitting_store_and_early_stop() {
    let mut png = vec![
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R',
    ];
    png.extend_from_slice(&3136u32.to_be_bytes());
    png.extend_from_slice(&1568u32.to_be_bytes());
    let b64 = STANDARD.encode(&png);

    let engine = QuickJsWasmEngine::new().expect("engine");
    let (_tx, rx) = watch::channel(false);
    let mut snap = BTreeMap::new();
    snap.insert("prev".to_owned(), json!("hello"));

    let stop_fn = "exit";
    let source = format!(
        "console.log('step', 1); text('plain'); image('data:image/png;base64,{b64}'); const prev = load('prev'); store('next', prev + '-world'); store('prev', undefined); globalThis['{stop_fn}'](); return 'unreachable';"
    );

    let res = engine
        .execute(
            CodemodeExecutionRequest {
                session_id: "sess-io".to_owned(),
                turn_id: "t1".to_owned(),
                source,
                store_snapshot: snap,
                limits: CodemodeLimits::default(),
            },
            Arc::new(InMemoryHostBridge::new()),
            rx,
        )
        .await;

    assert!(res.ok, "error: {:?}", res.error);
    assert_eq!(res.value, None);
    assert_eq!(res.store_writes.set.get("next"), Some(&json!("hello-world")));
    assert_eq!(res.store_writes.delete, vec!["prev".to_owned()]);
    assert_eq!(res.output.len(), 3);
    match &res.output[0] {
        CodemodeOutputItem::Text { text, console } => {
            assert_eq!(text, "step 1");
            assert!(*console);
        }
        other => panic!("expected console text, got {other:?}"),
    }
    match &res.output[2] {
        CodemodeOutputItem::Image { mime_type, fit, .. } => {
            assert_eq!(mime_type, "image/png");
            let fit = fit.as_ref().expect("png dimensions fitted");
            assert!(fit.scaled);
            assert_eq!((fit.fitted_width, fit.fitted_height), (1568, 784));
        }
        other => panic!("expected image, got {other:?}"),
    }
}

#[tokio::test]
async fn limits_oom_fuel_timeout_malformed_and_host_escape_denial() {
    let engine = QuickJsWasmEngine::new().expect("engine");
    let bridge = Arc::new(InMemoryHostBridge::new());
    let (_tx, rx) = watch::channel(false);

    let malformed = engine
        .execute(
            CodemodeExecutionRequest {
                session_id: "s".to_owned(),
                turn_id: "malformed".to_owned(),
                source: "function ( {".to_owned(),
                store_snapshot: BTreeMap::new(),
                limits: CodemodeLimits::default(),
            },
            Arc::clone(&bridge) as Arc<dyn CodemodeHostBridge>,
            rx.clone(),
        )
        .await;
    assert!(!malformed.ok);
    assert_eq!(
        malformed.error.as_ref().map(|e| e.kind),
        Some(CodemodeErrorKind::Script)
    );

    let fuel_res = engine
        .execute(
            CodemodeExecutionRequest {
                session_id: "s".to_owned(),
                turn_id: "fuel".to_owned(),
                source: "let x = 0; for (let i = 0; i < 10000000; i++) x += i; return x;".to_owned(),
                store_snapshot: BTreeMap::new(),
                limits: CodemodeLimits {
                    max_fuel: 2_000_000,
                    ..CodemodeLimits::default()
                },
            },
            Arc::clone(&bridge) as Arc<dyn CodemodeHostBridge>,
            rx.clone(),
        )
        .await;
    assert!(!fuel_res.ok);
    assert_eq!(
        fuel_res.error.as_ref().map(|e| e.kind),
        Some(CodemodeErrorKind::FuelExhausted)
    );

    let timeout_res = engine
        .execute(
            CodemodeExecutionRequest {
                session_id: "s".to_owned(),
                turn_id: "timeout".to_owned(),
                source: "while (true) {}".to_owned(),
                store_snapshot: BTreeMap::new(),
                limits: CodemodeLimits {
                    max_fuel: 10_000_000_000,
                    wall_clock_ms: 80,
                    ..CodemodeLimits::default()
                },
            },
            Arc::clone(&bridge) as Arc<dyn CodemodeHostBridge>,
            rx.clone(),
        )
        .await;
    assert!(!timeout_res.ok);
    assert_eq!(
        timeout_res.error.as_ref().map(|e| e.kind),
        Some(CodemodeErrorKind::Timeout)
    );

    let oom_res = engine
        .execute(
            CodemodeExecutionRequest {
                session_id: "s".to_owned(),
                turn_id: "oom".to_owned(),
                source: "const a = []; while (true) { a.push('x'.repeat(256 * 1024)); }".to_owned(),
                store_snapshot: BTreeMap::new(),
                limits: CodemodeLimits {
                    max_heap_bytes: 2 * 1024 * 1024,
                    max_memory_bytes: 8 * 1024 * 1024,
                    max_fuel: 500_000_000,
                    wall_clock_ms: 5_000,
                    ..CodemodeLimits::default()
                },
            },
            Arc::clone(&bridge) as Arc<dyn CodemodeHostBridge>,
            rx.clone(),
        )
        .await;
    assert!(!oom_res.ok);
    assert_eq!(
        oom_res.error.as_ref().map(|e| e.kind),
        Some(CodemodeErrorKind::MemoryLimitExceeded)
    );

    let escape_res = engine
        .execute(
            CodemodeExecutionRequest {
                session_id: "sess-a".to_owned(),
                turn_id: "escape".to_owned(),
                source: r#"
                    globalThis.leakedSecret = "session-a-secret";
                    let protoErr = null;
                    try { Object.prototype.polluted = true; } catch (e) { protoErr = e.name; }
                    return {
                        hasProcess: typeof process !== "undefined",
                        hasRequire: typeof require !== "undefined",
                        hasFs: typeof fs !== "undefined",
                        hasFetch: typeof fetch !== "undefined",
                        hasHostCall: typeof globalThis.__roam_host_call !== "undefined",
                        protoFrozen: protoErr === "TypeError" && Object.prototype.polluted === undefined
                    };
                "#
                .to_owned(),
                store_snapshot: BTreeMap::new(),
                limits: CodemodeLimits::default(),
            },
            Arc::clone(&bridge) as Arc<dyn CodemodeHostBridge>,
            rx.clone(),
        )
        .await;
    assert!(escape_res.ok, "escape test error: {:?}", escape_res.error);
    assert_eq!(
        escape_res.value,
        Some(json!({
            "hasProcess": false,
            "hasRequire": false,
            "hasFs": false,
            "hasFetch": false,
            "hasHostCall": false,
            "protoFrozen": true
        }))
    );

    let iso_res = engine
        .execute(
            CodemodeExecutionRequest {
                session_id: "sess-b".to_owned(),
                turn_id: "iso".to_owned(),
                source: "return typeof globalThis.leakedSecret === 'undefined';".to_owned(),
                store_snapshot: BTreeMap::new(),
                limits: CodemodeLimits::default(),
            },
            bridge,
            rx,
        )
        .await;
    assert!(iso_res.ok);
    assert_eq!(iso_res.value, Some(json!(true)));
}

struct BlockingCancelBridge {
    calls: Arc<AtomicUsize>,
    entered: Arc<Notify>,
}

impl CodemodeHostBridge for BlockingCancelBridge {
    fn tools(&self) -> Vec<CodemodeToolSpec> {
        vec![CodemodeToolSpec {
            name: "slow_op".to_owned(),
            namespace: "ops".to_owned(),
            description: "Slow async op".to_owned(),
            input_schema: None,
            output_schema: None,
        }]
    }

    fn invoke<'a>(
        &'a self,
        _input: CodemodeToolCallInput,
        mut cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, CodemodeToolCallReply> {
        let calls = Arc::clone(&self.calls);
        let entered = Arc::clone(&self.entered);
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            entered.notify_one();
            let _ = cancel.changed().await;
            CodemodeToolCallReply::cancelled("cancelled mid-call")
        })
    }
}

#[tokio::test]
async fn cancellation_mid_call_stops_execution_cleanly() {
    let engine = Arc::new(QuickJsWasmEngine::new().expect("engine"));
    let call_count = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(Notify::new());
    let bridge = Arc::new(BlockingCancelBridge {
        calls: Arc::clone(&call_count),
        entered: Arc::clone(&entered),
    });
    let (tx, rx) = watch::channel(false);

    let eng_clone = Arc::clone(&engine);
    let handle = tokio::spawn(async move {
        eng_clone
            .execute(
                CodemodeExecutionRequest {
                    session_id: "sess-cancel".to_owned(),
                    turn_id: "t-cancel".to_owned(),
                    source: "await tools.slow_op(); await tools.slow_op(); return 'done';".to_owned(),
                    store_snapshot: BTreeMap::new(),
                    limits: CodemodeLimits::default(),
                },
                bridge,
                rx,
            )
            .await
    });

    entered.notified().await;
    let _ = tx.send(true);
    let res = handle.await.expect("join");
    assert!(!res.ok);
    assert_eq!(res.error.as_ref().map(|e| e.kind), Some(CodemodeErrorKind::Aborted));
    assert_eq!(
        call_count.load(Ordering::SeqCst),
        1,
        "must not dispatch a second call after cancel"
    );
}
