//! Focused integration tests covering `claude_code`, `claude_code_cli`,
//! `claude_subscription`, and `web_search`.

use ai_claude_sub::claude_code;
use ai_claude_sub::claude_code_cli::{
    self, ClaudeCodeOptions, Env, RateLimitInfo, child_env, rate_limit_info,
    render_claude_code_prompt, reset_text, usage_from_result,
};
use ai_claude_sub::claude_subscription::{
    self, ClaudeError,
    admission::{Admission, CONSUMED, Capture, check_upstream, upstream_proxy},
    catalog,
    claude_code_lane::{Route, refuse, route},
    fallback::{api_model, api_notice, usage_limit_of},
    history::{
        BodyParams, CARRIER_KEY, Reasoning, carrier, clamp_effort, conversation_session_id,
        normalize_input_schema, prepare_history, projection, request_body,
    },
    inert_mcp,
    limit::{Signals, classify, usage_limit},
    process::{
        apply_traffic_policy,
        conflicts,
        native_error_status,
        reap_orphaned_refresh_lock,
        refuse_overrides,
        telemetry_enabled,
        workdir,
    },
    rewrite::{
        drop_message_breakpoints,
        pin_message_breakpoint,
        restore_queried_turn,
        stream_tool_input,
    },
    usage::{CLAUDE_USAGE_DIAGNOSTIC, rate_limits_from_event, usage_diagnostic},
};
use ai_claude_sub::web_search::{
    self, FetchResponse, SearchMode, SearchOptions, SearchResponse, SearchTarget, capability_for,
    provider_capabilities,
};
use ai_types::env::EnvSource;
use ai_types::options::StreamOptions;
use ai_types::types::{
    AssistantContent,
    AssistantMessage,
    AssistantMessageDiagnostic,
    AssistantMessageEvent,
    ImageContent,
    Message,
    StopReason,
    SystemContent,
    SystemMessage,
    TextContent,
    Tool,
    ToolCall,
    ToolResultMessage,
    TranscriptContext,
    UserContent,
    UserMessage,
    UserMessageContent,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use ultron_json::{JsonDecode, JsonEncode, JsonMap, JsonValue, stringify_exact};

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(1);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ultron-ai-claude-sub-{prefix}-{}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        TempDir(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn json_obj<const N: usize>(entries: [(&str, JsonValue); N]) -> JsonValue {
    let mut map = JsonMap::with_capacity(N);
    for (key, value) in entries {
        map.insert(key.to_string(), value);
    }
    JsonValue::Object(map)
}

fn sample_rlm_tool() -> Tool {
    let string_branch = json_obj([("type", JsonValue::from("string"))]);
    let null_branch = json_obj([("type", JsonValue::from("null"))]);
    let code_schema = json_obj([("anyOf", JsonValue::Array(vec![string_branch, null_branch]))]);
    let props = json_obj([("code", code_schema)]);
    Tool {
        name: "rlm".into(),
        description: "Run sandboxed code".into(),
        parameters: json_obj([
            ("type", JsonValue::from("object")),
            ("properties", props),
        ]),
        constrained_sampling: None,
    }
}

fn user_message(text: &str) -> Message {
    Message::User(UserMessage {
        content: UserMessageContent::Text(text.into()),
        timestamp: 1_700_000_000_000,
    })
}

fn system_with_tools(prompt: &str, tools: Vec<Tool>) -> Message {
    Message::System(SystemMessage {
        content: SystemContent::Text(prompt.into()),
        sections: None,
        tools_added: Some(tools),
        tools_removed: None,
        timestamp: 1_700_000_000_000,
    })
}

#[test]
fn claude_code_cli_discovery_and_models() {
    assert!(claude_code::MODELS.contains_key("sonnet"));
    assert!(claude_code::MODELS.contains_key("opus"));
    assert!(claude_code::MODELS.contains_key("haiku"));

    let lookup = |key: &str| match key {
        "ULTRON_CLAUDE_CODE_BIN" => Some("~/bin/claude".into()),
        _ => None,
    };
    let exists = |path: &Path| path == Path::new("/home/tester/bin/claude");
    let source = EnvSource {
        lookup: &lookup,
        exists: &exists,
        home: Some(PathBuf::from("/home/tester")),
    };
    assert_eq!(
        claude_code::find_cli(&source).as_deref(),
        Some("~/bin/claude")
    );
    assert!(claude_code::configured(&source));
}

#[test]
fn cli_prompt_rendering_and_usage() {
    let single = render_claude_code_prompt(&[user_message("hello")], true);
    assert_eq!(single.len(), 1);
    assert_eq!(single[0].get("text").and_then(JsonValue::as_str), Some("hello"));

    let img_turn = Message::User(UserMessage {
        content: UserMessageContent::Blocks(vec![UserContent::Image(ImageContent {
            data: "AA==".into(),
            mime_type: "image/png".into(),
        })]),
        timestamp: 0,
    });
    let omitted = render_claude_code_prompt(&[img_turn], false);
    assert_eq!(
        omitted[0].get("text").and_then(JsonValue::as_str),
        Some("[image omitted: this model takes text only]")
    );

    let multi = render_claude_code_prompt(
        &[
            user_message("first"),
            Message::ToolResult(ToolResultMessage {
                tool_call_id: "call_1".into(),
                tool_name: "rlm".into(),
                content: vec![UserContent::Text(TextContent {
                    text: "ok".into(),
                    text_signature: None,
                })],
                details: None,
                is_error: false,
                usage: None,
                timestamp: 0,
            }),
        ],
        true,
    );
    let rendered = multi[0]
        .get("text")
        .and_then(JsonValue::as_str)
        .expect("text");
    assert!(rendered.contains("<conversation>"));
    assert!(rendered.contains("<tool_result name=\"rlm\" id=\"call_1\">"));

    let result = json_obj([
        (
            "usage",
            json_obj([
                ("input_tokens", JsonValue::from(100u64)),
                ("output_tokens", JsonValue::from(25u64)),
                ("cache_read_input_tokens", JsonValue::from(50u64)),
                ("cache_creation_input_tokens", JsonValue::from(10u64)),
                (
                    "cache_creation",
                    json_obj([("ephemeral_1h_input_tokens", JsonValue::from(5u64))]),
                ),
                (
                    "output_tokens_details",
                    json_obj([("thinking_tokens", JsonValue::from(12u64))]),
                ),
            ]),
        ),
        ("total_cost_usd", JsonValue::from(0.05)),
    ]);
    let usage = usage_from_result(&result);
    assert_eq!(usage.input, 100);
    assert_eq!(usage.output, 25);
    assert_eq!(usage.cache_write_1h, Some(5));
    assert_eq!(usage.reasoning, Some(12));
    assert_eq!(usage.total_tokens, 185);
    assert!((usage.cost.total - 0.05).abs() < 1e-9);

    let rl_evt = json_obj([(
        "rate_limit_info",
        json_obj([
            ("status", JsonValue::from("allowed_warning")),
            ("rateLimitType", JsonValue::from("five_hour")),
            ("resetsAt", JsonValue::from(1_700_000_000u64)),
        ]),
    )]);
    let info = rate_limit_info(&rl_evt).expect("rate limit info");
    assert_eq!(
        info,
        RateLimitInfo {
            status: Some("allowed_warning".into()),
            rate_limit_type: Some("five_hour".into()),
            resets_at: Some(1_700_000_000.0),
        }
    );
    assert!(reset_text(Some(&info)).starts_with("; resets at 2023-11-14"));

    let mut env_overlay = HashMap::new();
    env_overlay.insert("CLAUDECODE".into(), "1".into());
    env_overlay.insert("CUSTOM_VAR".into(), "kept".into());
    let opts = StreamOptions {
        env: Some(env_overlay),
        ..StreamOptions::default()
    };
    let derived = child_env(&opts);
    assert!(!derived.contains_key("CLAUDECODE"));
    assert_eq!(derived.get("CUSTOM_VAR").map(String::as_str), Some("kept"));
}

#[test]
fn cli_rejects_requests_with_tools() {
    let model = claude_code::MODELS.get("sonnet").expect("sonnet model");
    let context = TranscriptContext {
        messages: vec![
            system_with_tools("system", vec![sample_rlm_tool()]),
            user_message("run"),
        ],
    };
    let mut events = Vec::new();
    let msg = ultron_async::block_on(async {
        let mut sink = |event: &AssistantMessageEvent| events.push(event.clone());
        claude_code_cli::stream_simple(model, &context, &ClaudeCodeOptions::default(), &mut sink)
            .await
    });
    assert_eq!(msg.stop_reason, StopReason::Error);
    assert!(
        msg.error_message
            .as_deref()
            .unwrap_or_default()
            .contains(claude_code_cli::TOOLS_UNSUPPORTED)
    );
}

#[test]
fn subscription_catalog_and_lane() {
    assert_eq!(catalog::canonical("sonnet"), "claude-sonnet-5-5");
    assert_eq!(catalog::canonical("opus-4.8"), "claude-opus-4-8");
    assert_eq!(
        catalog::native_model("sonnet").expect("native"),
        "claude-sonnet-5-5[1m]"
    );
    assert!(catalog::native_model("claude-haiku-4-5-20251001[1m]").is_err());
    assert!(!catalog::accepts_thinking_disable("claude-sonnet-5-5"));
    assert!(!catalog::supports_adaptive_thinking("claude-haiku-4-5"));
    assert_eq!(catalog::catalog_label("claude-opus-4-8"), "Opus 4.8");
    assert!(catalog::valid_id("claude-sonnet-5-5[1m]"));
    assert!(!catalog::valid_id("UPPERCASE"));
    assert!(catalog::version_hint("sonnet").is_some());
    assert!(!catalog::pinned_routes().is_empty());

    let cc_model = claude_code::MODELS.get("sonnet").expect("sonnet");
    let no_tools = TranscriptContext {
        messages: vec![user_message("hi")],
    };
    assert!(route(cc_model, &no_tools, Env::new).is_none());

    let with_tools = TranscriptContext {
        messages: vec![
            system_with_tools("sys", vec![sample_rlm_tool()]),
            user_message("hi"),
        ],
    };
    match route(cc_model, &with_tools, Env::new) {
        Some(Route::Subscription(sub)) => assert_eq!(sub.provider, catalog::PROVIDER),
        other => panic!("expected subscription route, got {other:?}"),
    }

    let bedrock_env = || {
        let mut env = Env::new();
        env.insert("CLAUDE_CODE_USE_BEDROCK".into(), "1".into());
        env
    };
    match route(cc_model, &with_tools, bedrock_env) {
        Some(Route::Refused(msg)) => assert!(msg.contains("CLAUDE_CODE_USE_BEDROCK")),
        other => panic!("expected refused route, got {other:?}"),
    }

    let mut refused_events = Vec::new();
    let mut sink = |event: &AssistantMessageEvent| refused_events.push(event.clone());
    let refused = refuse(cc_model, "blocked".into(), &mut sink);
    assert_eq!(refused.stop_reason, StopReason::Error);
    assert_eq!(refused_events.len(), 2);
}

#[test]
fn inert_mcp_limit_and_usage_diagnostics() {
    let manifest = JsonValue::Array(vec![json_obj([("name", JsonValue::from("rlm"))])]);
    let init = inert_mcp::reply(&manifest, r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#)
        .expect("init reply");
    assert_eq!(
        init.get("result")
            .and_then(|res| res.get("serverInfo"))
            .and_then(|info| info.get("name"))
            .and_then(JsonValue::as_str),
        Some(inert_mcp::SERVER_NAME)
    );

    let call = inert_mcp::reply(&manifest, r#"{"jsonrpc":"2.0","id":2,"method":"tools/call"}"#)
        .expect("call reply");
    assert_eq!(
        call.get("result")
            .and_then(|res| res.get("isError"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );
    assert!(inert_mcp::reply(&manifest, r#"{"jsonrpc":"2.0","method":"initialized"}"#).is_none());

    let mut out = Vec::new();
    let input = b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/list\"}\n";
    inert_mcp::serve(&manifest, &input[..], &mut out).expect("serve");
    assert!(String::from_utf8(out).expect("utf8").contains("\"rlm\""));

    let err = ClaudeError::Api {
        message: "Claude AI usage limit reached|1790700600".into(),
        status: Some(429),
    };
    let detected = usage_limit(&err, &Signals::default());
    assert_eq!(detected, Some(Some(1_790_700_600_000)));
    assert!(matches!(
        classify(err, &Signals::default()),
        ClaudeError::UsageLimit {
            resets_at: Some(1_790_700_600_000),
            ..
        }
    ));

    let transient = ClaudeError::Api {
        message: "Too many requests per minute".into(),
        status: Some(429),
    };
    assert_eq!(usage_limit(&transient, &Signals::default()), None);

    let event = json_obj([(
        "rate_limit_info",
        json_obj([
            ("status", JsonValue::from("allowed")),
            ("rateLimitType", JsonValue::from("five_hour")),
            ("utilization", JsonValue::from(0.42)),
            ("resetsAt", JsonValue::from(1_800_000_000u64)),
        ]),
    )]);
    let limits = rate_limits_from_event(&event).expect("limits");
    let diag = usage_diagnostic(&limits, 1234);
    assert_eq!(diag.kind, CLAUDE_USAGE_DIAGNOSTIC);
    assert!(diag.details.as_ref().and_then(|d| d.get("windows")).is_some());
}

#[test]
fn history_body_carrier_and_session_id() {
    assert_eq!(clamp_effort(Some("minimal")).expect("clamp"), Some("low".into()));
    assert_eq!(clamp_effort(Some("ultra")).expect("clamp"), Some("max".into()));
    assert!(clamp_effort(Some("bogus")).is_err());

    let tool = sample_rlm_tool();
    let normalized = normalize_input_schema(&tool.parameters);
    let code_type = normalized
        .get("properties")
        .and_then(|p| p.get("code"))
        .and_then(|c| c.get("type"))
        .and_then(JsonValue::as_str);
    assert_eq!(code_type, Some("string"));

    let body = request_body(&BodyParams {
        model: "claude-sonnet-5-5",
        tools: &[tool],
        max_tokens: Some(4096),
        reasoning: Some(Reasoning {
            enabled: Some(false),
            effort: None,
        }),
        json_schema: None,
        stop_sequences: None,
    })
    .expect("body");
    assert_eq!(body.manifest.len(), 1);
    assert!(body.names.contains("rlm"));
    assert_eq!(
        body.value()
            .get("output_config")
            .and_then(|c| c.get("effort"))
            .and_then(JsonValue::as_str),
        Some("low")
    );

    let bad_tool = Tool {
        name: "bash".into(),
        description: "forbidden".into(),
        parameters: json_obj([("type", JsonValue::from("object"))]),
        constrained_sampling: None,
    };
    assert!(
        request_body(&BodyParams {
            model: "sonnet",
            tools: &[bad_tool],
            ..BodyParams::default()
        })
        .is_err()
    );

    let model = catalog::model("sonnet").expect("model");
    let mut assistant = AssistantMessage::pending(&model, 1);
    assistant.content.push(AssistantContent::Text(TextContent {
        text: "thinking done".into(),
        text_signature: None,
    }));
    let native_msg = json_obj([
        ("role", JsonValue::from("assistant")),
        (
            "content",
            JsonValue::Array(vec![json_obj([
                ("type", JsonValue::from("text")),
                ("text", JsonValue::from("thinking done")),
            ])]),
        ),
        ("usage", json_obj([("input_tokens", JsonValue::from(10u64))])),
    ]);
    let mut meta = JsonMap::new();
    meta.insert(
        CARRIER_KEY.into(),
        carrier(vec![native_msg], projection(&assistant)),
    );
    assistant.provider_metadata = Some(meta);

    let frames = prepare_history(
        &[
            user_message("q1"),
            Message::Assistant(assistant),
            user_message("q2"),
        ],
        &BTreeSet::from(["rlm".to_string()]),
    )
    .expect("frames");
    assert_eq!(frames.len(), 3);
    assert!(frames[1].get("message").and_then(|m| m.get("usage")).is_none());

    let sid1 = conversation_session_id("sys", &frames);
    let sid2 = conversation_session_id("sys", &frames);
    assert_eq!(sid1, sid2);
    assert_eq!(sid1.len(), 36);
    assert_eq!(&sid1[14..15], "4");
}

#[test]
fn rewrite_restore_and_breakpoints() {
    let queried = vec![json_obj([
        ("type", JsonValue::from("tool_result")),
        ("tool_use_id", JsonValue::from("t1")),
        ("content", JsonValue::from("output")),
    ])];
    let native_result = json_obj([
        ("type", JsonValue::from("tool_result")),
        ("tool_use_id", JsonValue::from("t1")),
        ("content", JsonValue::from("output\n<reminder>ignore</reminder>")),
    ]);
    let trailing_note = json_obj([
        ("type", JsonValue::from("text")),
        ("text", JsonValue::from("extra trailing note")),
    ]);

    let user_turn = json_obj([
        ("role", JsonValue::from("user")),
        ("content", JsonValue::Array(vec![native_result, trailing_note])),
    ]);
    let payload = json_obj([("messages", JsonValue::Array(vec![user_turn]))]);
    let raw = stringify_exact(&payload).into_bytes();

    let restored = restore_queried_turn(&raw, Some(&queried)).expect("restored");
    let parsed = ultron_json::parse(std::str::from_utf8(&restored).expect("utf8")).expect("json");
    let blocks = parsed
        .get("messages")
        .and_then(|m| m.get_index(0))
        .and_then(|m| m.get("content"))
        .and_then(JsonValue::as_array)
        .expect("blocks");
    assert_eq!(blocks.len(), 1);
    assert_eq!(
        blocks[0].get("content").and_then(JsonValue::as_str),
        Some("output")
    );

    let cache_mark = json_obj([("type", JsonValue::from("ephemeral"))]);
    let marked_block = json_obj([
        ("type", JsonValue::from("text")),
        ("text", JsonValue::from("hi")),
        ("cache_control", cache_mark),
    ]);
    let marked_msg = json_obj([
        ("role", JsonValue::from("user")),
        ("content", JsonValue::Array(vec![marked_block])),
    ]);
    let tool_entry = json_obj([("name", JsonValue::from("rlm"))]);
    let marked_payload = json_obj([
        ("messages", JsonValue::Array(vec![marked_msg])),
        ("tools", JsonValue::Array(vec![tool_entry])),
    ]);
    let marked_raw = stringify_exact(&marked_payload).into_bytes();
    let pinned = pin_message_breakpoint(&marked_raw, Some(&queried));
    assert!(!pinned.is_empty());

    let dropped = drop_message_breakpoints(&marked_raw);
    assert!(!std::str::from_utf8(&dropped).expect("utf8").contains("cache_control"));

    let streamed = stream_tool_input(&marked_raw);
    assert!(
        std::str::from_utf8(&streamed)
            .expect("utf8")
            .contains("\"eager_input_streaming\":true")
    );
}

fn read_http_content_len(reader: &mut BufReader<TcpStream>) -> usize {
    let mut content_len = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" || line == "\n" {
            return content_len;
        }
        let Some((name, val)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("content-length") {
            content_len = val.trim().parse().unwrap_or(0);
        }
    }
}

fn serve_once_sse(listener: TcpListener, sse_body: String) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let Ok((mut conn, _)) = listener.accept() else {
            return;
        };
        let mut reader = BufReader::new(conn.try_clone().expect("clone"));
        let content_len = read_http_content_len(&mut reader);
        let mut body = vec![0u8; content_len];
        let _ = reader.read_exact(&mut body);
        let len = sse_body.len();
        let resp = format!(
            concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Type: text/event-stream\r\n",
                "request-id: req_123\r\n",
                "Content-Length: {}\r\n",
                "Connection: close\r\n\r\n",
                "{}",
            ),
            len, sse_body,
        );
        let _ = conn.write_all(resp.as_bytes());
    })
}

fn post_to_relay(port: u16, prefix: &str) -> String {
    let mut client = TcpStream::connect(("127.0.0.1", port)).expect("connect relay");
    let body = r#"{"messages":[]}"#;
    let len = body.len();
    let req = format!(
        concat!(
            "POST {}/v1/messages HTTP/1.1\r\n",
            "Host: 127.0.0.1\r\n",
            "Content-Length: {}\r\n",
            "Connection: close\r\n\r\n",
            "{}",
        ),
        prefix, len, body,
    );
    client.write_all(req.as_bytes()).expect("write");
    let mut resp = String::new();
    client.read_to_string(&mut resp).expect("read");
    resp
}

#[test]
fn admission_capture_and_relay() {
    assert!(check_upstream("https://api.anthropic.com").is_ok());
    assert!(check_upstream("http://127.0.0.1:8080").is_ok());
    assert!(check_upstream("http://example.com").is_err());
    assert!(check_upstream("https://user:pass@api.anthropic.com").is_err());
    assert!(check_upstream("https://api.anthropic.com?q=1").is_err());

    let upstream = check_upstream("https://api.anthropic.com").expect("url");
    let mut env = BTreeMap::new();
    env.insert("HTTPS_PROXY".into(), "http://proxy.local:8080".into());
    let mut warnings = Vec::new();
    let proxy = upstream_proxy(&upstream, &env, &mut warnings).expect("proxy");
    assert_eq!(proxy.host, "proxy.local");
    assert_eq!(proxy.port, 8080);

    env.insert("HTTPS_PROXY".into(), "socks5://proxy.local:1080".into());
    assert!(upstream_proxy(&upstream, &env, &mut warnings).is_none());
    assert_eq!(warnings.len(), 1);

    let mut capture = Capture::default();
    let sse = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",",
        "\"role\":\"assistant\",\"content\":[],\"usage\":{\"input_tokens\":5}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,",
        "\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,",
        "\"delta\":{\"type\":\"text_delta\",\"text\":\"hello\"}}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},",
        "\"usage\":{\"output_tokens\":2}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );
    capture.feed(sse.as_bytes()).expect("feed");
    assert!(capture.complete);
    let msg = capture.message.expect("captured message");
    assert_eq!(
        msg.get("content")
            .and_then(|c| c.get_index(0))
            .and_then(|b| b.get("text"))
            .and_then(JsonValue::as_str),
        Some("hello")
    );

    let fake_upstream = TcpListener::bind("127.0.0.1:0").expect("bind upstream");
    let upstream_port = fake_upstream.local_addr().expect("addr").port();
    let server = serve_once_sse(fake_upstream, sse.to_string());

    let mut admission = Admission::new(
        &format!("http://127.0.0.1:{upstream_port}"),
        Duration::from_secs(5),
        None,
        Duration::from_secs(5),
        &BTreeMap::new(),
    )
    .expect("admission");

    let first = post_to_relay(admission.port, &admission.prefix);
    assert!(first.starts_with("HTTP/1.1 200 OK"), "{first}");
    let second = post_to_relay(admission.port, &admission.prefix);
    assert!(second.starts_with("HTTP/1.1 400 Bad Request"), "{second}");
    assert!(second.contains(CONSUMED));

    admission.close();
    let _ = server.join();
    let outcome = admission.outcome();
    assert!(outcome.used);
    assert_eq!(outcome.denied, 1);
    assert_eq!(outcome.request_id.as_deref(), Some("req_123"));
    assert!(outcome.capture.complete);
}

#[test]
fn process_workdir_and_fallback() {
    assert_eq!(native_error_status("rate_limit"), Some(429));
    assert_eq!(native_error_status("unknown"), None);

    let mut env = Env::new();
    env.insert("ANTHROPIC_BASE_URL".into(), "https://proxy.test".into());
    assert_eq!(conflicts(&env), vec!["ANTHROPIC_BASE_URL"]);
    assert!(refuse_overrides(&env).is_err());

    let mut clean_env = Env::new();
    assert!(!telemetry_enabled(&claude_subscription::Config::default(), &clean_env));
    apply_traffic_policy(&mut clean_env, false);
    assert_eq!(clean_env.get("DISABLE_TELEMETRY").map(String::as_str), Some("1"));

    let temp = TempDir::new("workdir");
    let dir = workdir(temp.path()).expect("workdir");
    assert!(dir.is_dir());

    let cfg_dir = temp.path().join("claude_cfg");
    let lock = cfg_dir.join(".oauth_refresh.lock");
    std::fs::create_dir_all(&lock).expect("lock dir");
    clean_env.insert(
        "CLAUDE_CONFIG_DIR".into(),
        cfg_dir.to_string_lossy().into_owned(),
    );
    reap_orphaned_refresh_lock(&clean_env);
    assert!(lock.exists(), "fresh lock should not be reaped");

    let sub_model = catalog::model("sonnet").expect("sub model");
    let mapped = api_model(&sub_model);
    assert_eq!(mapped.provider, "anthropic");
    assert_eq!(mapped.id, "claude-sonnet-5-5");
    assert!(api_notice(1_700_000_000_000).contains("API credits until 2023-11-14"));

    let mut msg = AssistantMessage::pending(&sub_model, 1);
    let mut details = JsonMap::new();
    details.insert("usage_limit".into(), JsonValue::Bool(true));
    details.insert("resets_at".into(), JsonValue::from(1_800_000_000_000i64));
    msg.diagnostics = Some(vec![AssistantMessageDiagnostic {
        kind: claude_subscription::ERROR_DIAGNOSTIC.into(),
        timestamp: 1,
        error: None,
        details: Some(details),
    }]);
    assert_eq!(usage_limit_of(&msg), Some(Some(1_800_000_000_000)));
}

#[test]
fn web_search_modes_and_validation() {
    assert!(!provider_capabilities().is_empty());
    let cap = capability_for("claude-subscription").expect("claude-subscription");
    assert!(cap.native_search && cap.native_fetch);
    assert_eq!(
        cap.to_json().get("backendLabel").and_then(JsonValue::as_str),
        Some("claude-code")
    );

    assert_eq!(SearchMode::from_json(&SearchMode::Auto.to_json()).ok(), Some(SearchMode::Auto));
    assert_eq!(SearchMode::parse("fallback"), Some(SearchMode::Ddg));

    let resp = SearchResponse {
        text: "results".into(),
        backend: "ddg".into(),
        native_error: None,
    };
    assert!(resp.to_json().get("nativeError").is_none());

    let fetch_resp = FetchResponse {
        text: "body".into(),
        backend: "http".into(),
        truncated: true,
        native_error: Some("failed".into()),
    };
    assert_eq!(
        fetch_resp
            .to_json()
            .get("truncated")
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    let target = SearchTarget {
        provider: "unknown-provider".into(),
        model: String::new(),
        api_key: None,
        base_url: None,
        cwd: PathBuf::from("."),
        env: BTreeMap::new(),
    };
    let empty_err = ultron_async::block_on(web_search::search(
        "   ",
        &target,
        &SearchOptions::default(),
    ))
    .expect_err("empty query must fail");
    assert!(empty_err.contains("non-empty"));

    let native_err = ultron_async::block_on(web_search::search(
        "rust",
        &target,
        &SearchOptions {
            max_results: 5,
            mode: SearchMode::Native,
        },
    ))
    .expect_err("unsupported native provider must fail");
    assert!(native_err.contains("no native web search"));

    let bad_url = ultron_async::block_on(web_search::fetch(
        "ftp://example.com",
        &target,
        SearchMode::Auto,
    ))
    .expect_err("non-http url must fail");
    assert!(bad_url.contains("http://"));

    let _unused_call = ToolCall {
        id: "c1".into(),
        name: "rlm".into(),
        arguments: JsonValue::Object(JsonMap::new()),
        thought_signature: None,
        namespace: None,
    };
}
