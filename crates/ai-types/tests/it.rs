//! Integration tests for `ai_types`: JSON round-trips, overflow & retry classifiers,
//! transcript normalization & token estimation, options, env keys, SSE decoding, proxy routing,
//! and real HTTP transport against loopback listeners.

use ai_types::env::{EnvSource, env_api_key_in, find_env_keys_in};
use ai_types::http::{
    AbortSignal, Body, BoxFuture, HeaderBuilder, HeaderMap, RetryOptions, Sdk, http_idle_timeout,
    join_url, parse_http_date, send_with_retry,
};
use ai_types::net::{ClientConfig, ParsedUrl, ProxyEnv, node_proxy_for_target};
use ai_types::options::{self, SimpleStreamOptions, StreamOptions, ThinkingBudgets};
use ai_types::overflow::is_context_overflow;
use ai_types::retry::{RetryPolicy, is_retryable, is_retryable_text};
use ai_types::sse::{SseDecoder, frame_boundary, read_openai_stream};
use ai_types::transcript;
use ai_types::{
    AssistantContent, AssistantMessage, AssistantMessageEvent, CacheRetention, Context, Cost,
    HttpRequest, HttpResponse, ImageContent, Message, Model, ModelCost, ModelCostTier, OrderedMap,
    ReqwestTransport, StopReason, SystemContent, SystemMessage, TextContent, ThinkingContent, Tool,
    ToolCall, ToolReference, ToolResultMessage, TranscriptContext, Transport, Usage, UserContent,
    UserMessage, UserMessageContent, calculate_cost, clamp_thinking_level,
    supported_thinking_levels,
};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;
use ultron_json::{
    JsonDecode, JsonEncode, JsonMap, JsonValue, from_json_str, json_object, parse, to_json_string,
};

fn sample_model(reasoning: bool, supports_images: bool) -> Model {
    let input = if supports_images {
        vec!["text".into(), "image".into()]
    } else {
        vec!["text".into()]
    };
    Model {
        id: "claude-test".into(),
        name: "Claude Test".into(),
        api: "anthropic-messages".into(),
        provider: "anthropic".into(),
        base_url: "https://api.example.invalid".into(),
        reasoning,
        thinking_level_map: None,
        input,
        input_limits: None,
        cost: ModelCost {
            input: 3.0,
            output: 15.0,
            cache_read: 0.3,
            cache_write: 3.75,
            tiers: Some(vec![ModelCostTier {
                input_tokens_above: 200_000.0,
                input: 6.0,
                output: 22.5,
                cache_read: 0.6,
                cache_write: 7.5,
            }]),
        },
        prompt_cache: None,
        context_window: 200_000,
        max_tokens: 16_384,
        sampling_params: None,
        headers: None,
        compat: None,
        request: None,
        extra: JsonMap::new(),
    }
}

fn ended_message(stop_reason: StopReason, provider: &str, text: Option<&str>) -> AssistantMessage {
    AssistantMessage {
        content: Vec::new(),
        api: "test-api".into(),
        provider: provider.into(),
        model: "test-model".into(),
        response_model: None,
        response_id: None,
        provider_thinking_level: None,
        diagnostics: None,
        usage: Usage::default(),
        stop_reason,
        deferred: None,
        error_message: text.map(str::to_string),
        raw_stop_reason: None,
        end_turn: None,
        provider_metadata: None,
        timestamp: 100,
    }
}

fn sample_tool(name: &str, description: &str) -> Tool {
    Tool {
        name: name.into(),
        description: description.into(),
        parameters: json_object! { "type" => "object" },
        constrained_sampling: None,
    }
}

fn user_with_image() -> Message {
    let text = UserContent::Text(TextContent {
        text: "look".into(),
        text_signature: None,
    });
    let image = UserContent::Image(ImageContent {
        data: "AAAA".into(),
        mime_type: "image/png".into(),
    });
    Message::User(UserMessage {
        content: UserMessageContent::Blocks(vec![text, image]),
        timestamp: 10,
    })
}

fn foreign_assistant_turn() -> Message {
    let thinking = AssistantContent::Thinking(ThinkingContent {
        thinking: "foreign thought".into(),
        thinking_signature: Some("foreign_sig".into()),
        redacted: None,
    });
    let call = AssistantContent::ToolCall(ToolCall {
        id: "bad:id".into(),
        name: "alpha".into(),
        arguments: json_object! {},
        thought_signature: Some("drop_me".into()),
        namespace: None,
    });
    Message::Assistant(AssistantMessage {
        content: vec![thinking, call],
        api: "openai-responses".into(),
        provider: "openai".into(),
        model: "gpt-other".into(),
        response_model: None,
        response_id: None,
        provider_thinking_level: None,
        diagnostics: None,
        usage: Usage::default(),
        stop_reason: StopReason::ToolUse,
        deferred: None,
        error_message: None,
        raw_stop_reason: None,
        end_turn: None,
        provider_metadata: None,
        timestamp: 30,
    })
}

#[test]
fn types_round_trip() {
    let mut sections = OrderedMap::new();
    sections.insert("rules".into(), Some("be concise".into()));
    sections.insert("deprecated".into(), None);

    let system = Message::System(SystemMessage {
        content: SystemContent::Text("You are helpful.".into()),
        sections: Some(sections),
        tools_added: Some(vec![sample_tool("read", "Read a file")]),
        tools_removed: Some(vec![ToolReference { name: "old".into() }]),
        timestamp: 1,
    });
    let encoded = to_json_string(&system);
    let decoded: Message = from_json_str(&encoded).expect("system decodes");
    assert_eq!(decoded, system);

    let call = ToolCall {
        id: "call_1".into(),
        name: "read".into(),
        arguments: json_object! { "path" => "README.md" },
        thought_signature: Some("sig".into()),
        namespace: None,
    };
    let assistant = AssistantMessage {
        content: vec![
            AssistantContent::Thinking(ThinkingContent {
                thinking: "let me check".into(),
                thinking_signature: Some("tsig".into()),
                redacted: None,
            }),
            AssistantContent::Text(TextContent {
                text: "Checking now.".into(),
                text_signature: None,
            }),
            AssistantContent::ToolCall(call.clone()),
        ],
        api: "anthropic-messages".into(),
        provider: "anthropic".into(),
        model: "claude-test".into(),
        response_model: Some("claude-test-2026".into()),
        response_id: Some("msg_1".into()),
        provider_thinking_level: Some("medium".into()),
        diagnostics: None,
        usage: Usage {
            input: 100,
            output: 50,
            cache_read: 20,
            cache_write: 10,
            cache_write_1h: Some(5),
            reasoning: Some(15),
            total_tokens: 180,
            cost: Cost::default(),
        },
        stop_reason: StopReason::ToolUse,
        deferred: None,
        error_message: None,
        raw_stop_reason: Some("tool_use".into()),
        end_turn: Some(false),
        provider_metadata: None,
        timestamp: 2,
    };

    let event = AssistantMessageEvent::ToolCallEnd {
        content_index: 2,
        tool_call: call,
        partial: assistant.clone(),
    };
    let event_json = event.to_json();
    assert_eq!(
        event_json.get("type").and_then(JsonValue::as_str),
        Some("toolcall_end")
    );
    assert_eq!(
        event_json
            .get("toolCall")
            .and_then(|val| val.get("type"))
            .and_then(JsonValue::as_str),
        Some("toolCall")
    );
    let round_tripped = AssistantMessageEvent::from_json(&event_json).expect("event decodes");
    assert_eq!(round_tripped, event);
    assert_eq!(round_tripped.partial(), Some(&assistant));
}

const TIERED_MODEL_JSON: &str = r#"{
  "id": "m1",
  "name": "Model 1",
  "api": "openai-responses",
  "provider": "openai",
  "baseUrl": "https://api.openai.com/v1",
  "reasoning": true,
  "thinkingLevelMap": {"minimal": null, "xhigh": "very_high"},
  "input": ["text", "image"],
  "cost": {
    "input": 3.0,
    "output": 15.0,
    "cacheRead": 0.3,
    "cacheWrite": 3.75,
    "tiers": [{
      "inputTokensAbove": 1000,
      "input": 6.0,
      "output": 30.0,
      "cacheRead": 0.6,
      "cacheWrite": 7.5
    }]
  },
  "contextWindow": 200000,
  "maxTokens": 16384,
  "lab": "openai",
  "enabled": true
}"#;

#[test]
fn model_cost_tiers() {
    let raw = parse(TIERED_MODEL_JSON).expect("model json parses");

    let model = Model::from_json(&raw).expect("model decodes");
    assert_eq!(
        model.extra.get("lab").and_then(JsonValue::as_str),
        Some("openai")
    );
    assert_eq!(
        supported_thinking_levels(&model),
        vec!["off", "low", "medium", "high", "xhigh"]
    );
    assert_eq!(clamp_thinking_level(&model, "minimal"), "low");
    assert_eq!(clamp_thinking_level(&model, "max"), "xhigh");

    let mut usage = Usage {
        input: 1500,
        output: 500,
        cache_read: 0,
        cache_write: 100,
        cache_write_1h: Some(40),
        reasoning: None,
        total_tokens: 2100,
        cost: Cost::default(),
    };
    calculate_cost(&model, &mut usage);
    let expected_write = (7.5 * 60.0 + 6.0 * 2.0 * 40.0) / 1_000_000.0;
    assert!((usage.cost.cache_write - expected_write).abs() < 1e-12);
    assert!((usage.cost.input - 0.009).abs() < 1e-12);
}

#[test]
fn overflow_errors() {
    assert!(is_context_overflow(&ended_message(
        StopReason::Error,
        "anthropic",
        Some("prompt is too long: 210000 tokens > 200000 maximum"),
    )));
    assert!(is_context_overflow(&ended_message(
        StopReason::Error,
        "openai",
        Some("This model's maximum context length is 128000 tokens"),
    )));
    assert!(is_context_overflow(&ended_message(
        StopReason::Error,
        "cerebras",
        Some("413 status code (no body)"),
    )));
    assert!(!is_context_overflow(&ended_message(
        StopReason::Error,
        "openai",
        Some("413 status code (no body)"),
    )));
    assert!(!is_context_overflow(&ended_message(
        StopReason::Error,
        "anthropic",
        Some("Throttling error: prompt is too long"),
    )));
    assert!(!is_context_overflow(&ended_message(
        StopReason::Stop,
        "anthropic",
        Some("prompt is too long"),
    )));
}

#[test]
fn retry_policy() {
    assert!(is_retryable(&ended_message(
        StopReason::Error,
        "p",
        Some("503 Service Unavailable"),
    )));
    assert!(is_retryable(&ended_message(
        StopReason::Error,
        "p",
        Some("fetch failed"),
    )));
    assert!(!is_retryable(&ended_message(
        StopReason::Error,
        "p",
        Some("429 insufficient_quota"),
    )));
    assert!(!is_retryable_text(
        "Claude Code usage limit reached (five_hour window): 429.",
    ));
    assert!(!is_retryable_text(
        "The final message is 683611 bytes, over 150000",
    ));
    assert!(!is_retryable_text("error 14290"));
    assert!(is_retryable_text("HTTP 529: service temporarily busy"));
    assert!(!is_retryable(&ended_message(
        StopReason::Stop,
        "p",
        Some("overloaded"),
    )));

    let settings = json_object! {
        "enabled" => true,
        "maxRetries" => 2u64,
        "baseDelayMs" => 1000u64,
        "maxAgentDelayMs" => 3000u64,
    };
    let policy = RetryPolicy::from_settings(&settings, true);
    assert_eq!(policy.max_attempts(), 3);
    assert_eq!(policy.delay_ms(1), 1000);
    assert_eq!(policy.delay_ms(2), 2000);
    assert_eq!(policy.delay_ms(3), 3000);

    let retryable_err = ended_message(StopReason::Error, "p", Some("503 Service Unavailable"));
    assert_eq!(policy.retry_delay(1, &retryable_err), Some(1000));
    assert_eq!(policy.retry_delay(3, &retryable_err), None);
    assert_eq!(
        policy
            .journal_value()
            .get("maxAttempts")
            .and_then(JsonValue::as_u64),
        Some(3)
    );
}

#[test]
fn transcript_transform() {
    let system_update = Message::System(SystemMessage {
        content: SystemContent::Text("Update".into()),
        sections: None,
        tools_added: Some(vec![sample_tool("beta", "Second tool")]),
        tools_removed: None,
        timestamp: 20,
    });
    let context = Context {
        system_prompt: Some("Base prompt".into()),
        tools: Some(vec![sample_tool("alpha", "First tool")]),
        messages: vec![user_with_image(), system_update, foreign_assistant_turn()],
    };

    let normalized = transcript::normalize_context(&context);
    assert_eq!(transcript::current_tools(&normalized.messages).len(), 2);
    assert!(!transcript::has_tool_redefinitions(&normalized.messages));
    assert!(!transcript::has_non_additive_tool_changes(&normalized.messages));

    let anchored = transcript::resolve_transcript_tools(&normalized.messages, true);
    assert!(anchored.anchors_additions);
    assert_eq!(anchored.request_tools.len(), 1);

    let collapsed = transcript::collapse_system_messages(&normalized);
    let system_count = collapsed
        .messages
        .iter()
        .filter(|msg| matches!(msg, Message::System(_)))
        .count();
    assert_eq!(system_count, 1);

    let target = sample_model(true, false);
    let normalize_id = |id: &str, _: &AssistantMessage| id.replace(':', "_");
    let transformed =
        transcript::transform_messages(&normalized.messages, &target, Some(&normalize_id), 99);
    let has_synthetic = transformed.iter().any(|msg| {
        matches!(
            msg,
            Message::ToolResult(ToolResultMessage {
                tool_call_id,
                is_error: true,
                ..
            }) if tool_call_id == "bad_id"
        )
    });
    assert!(has_synthetic);

    let estimate = transcript::estimate_context_tokens(&transformed);
    assert!(estimate.tokens > 0);
    assert_eq!(estimate.last_usage_index, None);
}

#[test]
fn options_and_env() {
    let model = sample_model(true, true);
    let budgets = ThinkingBudgets {
        minimal: None,
        low: Some(3000),
        medium: None,
        high: None,
    };
    assert_eq!(
        options::adjust_max_tokens_for_thinking(Some(4096), 16_384, "low", Some(&budgets)),
        (7096, 3000)
    );
    assert_eq!(
        options::adjust_max_tokens_for_thinking(Some(4096), 4096, "medium", None),
        (4096, 3072)
    );

    let simple = SimpleStreamOptions {
        base: StreamOptions {
            api_key: Some("sk-test".into()),
            cache_retention: Some(CacheRetention::Long),
            ..StreamOptions::default()
        },
        tool_choice: Some("auto".into()),
        reasoning: Some("xhigh".into()),
        thinking_budgets: None,
    };
    let built = options::build_base_options(&model, &TranscriptContext::default(), &simple);
    assert!(options::require_api_key(&model, &built).is_ok());
    assert_eq!(built.cache_retention(), CacheRetention::Long);
    assert_eq!(
        options::simple_reasoning_effort(&model, &simple).as_deref(),
        Some("high")
    );

    let env: HashMap<&str, &str> = [
        ("ANTHROPIC_AUTH_TOKEN", "bearer"),
        ("ANTHROPIC_API_KEY", "sk-ant"),
        ("GOOGLE_CLOUD_PROJECT", "proj"),
        ("GOOGLE_CLOUD_LOCATION", "us-central1"),
    ]
    .into_iter()
    .collect();
    let lookup = |name: &str| env.get(name).map(|val| (*val).to_string());
    let exists = |path: &Path| {
        path == Path::new("/home/u/.config/gcloud/application_default_credentials.json")
    };
    let source = EnvSource {
        lookup: &lookup,
        exists: &exists,
        home: Some("/home/u".into()),
    };
    assert_eq!(
        find_env_keys_in("anthropic", &source),
        Some(vec!["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY"])
    );
    assert_eq!(
        env_api_key_in("anthropic", &source).as_deref(),
        Some("sk-ant")
    );
    assert_eq!(
        env_api_key_in("google-vertex", &source).as_deref(),
        Some("<authenticated>")
    );
    assert_eq!(
        env_api_key_in("claude-code", &source).as_deref(),
        Some("<claude-code-cli>")
    );
}

struct StaticBody(std::vec::IntoIter<Vec<u8>>);

impl Body for StaticBody {
    fn next_chunk(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, String>> {
        let next = self.0.next();
        Box::pin(async move { Ok(next) })
    }
}

#[test]
fn sse_openai_stream() {
    assert_eq!(
        frame_boundary(b"hello\r\n\r\nworld", &["\r\n\r\n", "\n\n"]),
        Some((5, 4))
    );

    let mut decoder = SseDecoder::default();
    let events = decoder.push(b"data: {\"id\":1}\n\ndata: [DONE]\n\n");
    assert_eq!(events.len(), 2);

    let chunks = vec![
        b"event: thread.created\ndata: {}\n\n".to_vec(),
        b"data: {\"delta\":\"hi\"}\n\ndata: [DONE]\n\n".to_vec(),
    ];
    let mut response = HttpResponse {
        status: 200,
        headers: HeaderMap::new(),
        body: Box::new(StaticBody(chunks.into_iter())),
    };
    let mut seen = Vec::new();
    let done = ultron_async::block_on(read_openai_stream(&mut response, None, |val| {
        if let Some(delta) = val.get("delta").and_then(JsonValue::as_str) {
            seen.push(delta.to_string());
        }
        Ok(())
    }))
    .expect("stream succeeds");
    assert!(done);
    assert_eq!(seen, vec!["hi"]);
}

#[test]
fn http_proxy_routing() {
    assert!(parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT").is_some());
    assert!(parse_http_date("Sun, 06 nov 1994 08:49:37 GMT").is_some());
    assert!(parse_http_date("Sun, 06 Nov 1994 08:49:37 PST").is_none());
    assert_eq!(
        join_url("https://api.test/v1/", "/chat"),
        "https://api.test/v1/chat"
    );
    assert_eq!(http_idle_timeout(Some(&JsonValue::from(0))), None);
    assert_eq!(
        http_idle_timeout(Some(&JsonValue::from(5000))),
        Some(Duration::from_secs(5))
    );

    let mut builder = HeaderBuilder::default();
    builder
        .set("X-Test", "one")
        .set("x-test", "two")
        .set("X-Drop", "gone")
        .remove("x-drop");
    let built = builder.build();
    assert_eq!(built.get("x-test").map(String::as_str), Some("two"));
    assert!(!built.contains_key("x-drop"));

    let mut env = HashMap::new();
    env.insert("http_proxy".into(), "socks5://127.0.0.1:1080".into());
    let err = node_proxy_for_target("http://example.com/v1", Some(&env)).unwrap_err();
    assert!(err.contains("Unsupported proxy protocol"), "{err}");

    let proxy = ProxyEnv {
        http: Some("http://proxy:8080".into()),
        https: None,
        no_proxy: "localhost, .internal, [::1]:9000".into(),
    };
    let ipv6 = ParsedUrl::parse("http://[::1]:9000/x").unwrap();
    assert_eq!(proxy.proxy_for(&ipv6), None);
    let public = ParsedUrl::parse("https://api.example.com/v1").unwrap();
    assert_eq!(proxy.proxy_for(&public), Some("http://proxy:8080"));
}

struct FlakyTransport {
    attempts: Arc<Mutex<u32>>,
}

fn flaky_response(attempt: u32) -> HttpResponse {
    let mut headers = HeaderMap::new();
    if attempt == 1 {
        headers.insert("retry-after-ms".into(), "1".into());
        let payload = br#"{"error":{"message":"slow down"}}"#.to_vec();
        return HttpResponse {
            status: 429,
            headers,
            body: Box::new(StaticBody(vec![payload].into_iter())),
        };
    }
    HttpResponse {
        status: 200,
        headers,
        body: Box::new(StaticBody(vec![b"ok".to_vec()].into_iter())),
    }
}

impl Transport for FlakyTransport {
    fn send(&self, _request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, String>> {
        let mut count = self.attempts.lock().unwrap();
        *count += 1;
        let attempt = *count;
        Box::pin(async move { Ok(flaky_response(attempt)) })
    }
}

#[test]
fn retry_and_abort() {
    let transport = FlakyTransport {
        attempts: Arc::new(Mutex::new(0)),
    };
    let req = HttpRequest {
        method: "GET".into(),
        url: "http://example.invalid/test".into(),
        headers: HeaderMap::new(),
        body: String::new(),
    };

    let text = ultron_async::block_on(async {
        let mut resp = send_with_retry(
            &transport,
            &req,
            Sdk::OpenAi,
            RetryOptions {
                max_retries: Some(2),
                max_retry_delay_ms: Some(1000.0),
                timeout_ms: None,
            },
            None,
        )
        .await
        .expect("retry succeeds");
        resp.read_text().await
    });
    assert_eq!(text, "ok");
    assert_eq!(*transport.attempts.lock().unwrap(), 2);

    let signal = AbortSignal::new();
    signal.abort();
    let err = ultron_async::block_on(send_with_retry(
        &transport,
        &req,
        Sdk::OpenAi,
        RetryOptions::default(),
        Some(&signal),
    ))
    .err()
    .expect("aborted");
    assert!(err.message.contains("aborted"), "{}", err.message);
}

fn spawn_single_response_server(response_bytes: &'static [u8]) -> (u16, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().expect("local addr").port();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut first_line = String::new();
            let _ = reader.read_line(&mut first_line);
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
            }
            let _ = stream.write_all(response_bytes);
            let _ = stream.flush();
            let _ = tx.send(first_line.trim_end().to_string());
        }
    });
    (port, rx)
}

#[test]
fn transport_chunked_proxy() {
    let chunked = concat!(
        "HTTP/1.1 200 OK\r\n",
        "Transfer-Encoding: chunked\r\n",
        "Content-Type: text/plain\r\n\r\n",
        "5\r\nhello\r\n",
        "6\r\n world\r\n",
        "0\r\n\r\n",
    );
    let (port, seen) = spawn_single_response_server(chunked.as_bytes());
    let transport = ReqwestTransport::configured(
        ClientConfig {
            proxy: Some(ProxyEnv::default()),
            extra_roots: Vec::new(),
        },
        Some(Duration::from_secs(5)),
    )
    .expect("transport");

    let body = ultron_async::block_on(async {
        let mut resp = transport
            .send(HttpRequest {
                method: "GET".into(),
                url: format!("http://127.0.0.1:{port}/stream"),
                headers: HeaderMap::new(),
                body: String::new(),
            })
            .await
            .expect("chunked ok");
        assert_eq!(resp.status, 200);
        resp.read_text().await
    });
    assert_eq!(body, "hello world");
    assert_eq!(
        seen.recv_timeout(Duration::from_secs(5)).unwrap(),
        "GET /stream HTTP/1.1"
    );

    let ok_reply = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
    let (proxy_port, proxy_seen) = spawn_single_response_server(ok_reply);
    let proxy_url = format!("http://127.0.0.1:{proxy_port}");
    let proxied = ReqwestTransport::for_env(
        &move |key| (key == "HTTP_PROXY").then(|| proxy_url.clone()),
        Some(Duration::from_secs(5)),
    );
    let text = ultron_async::block_on(async {
        let mut resp = proxied
            .send(HttpRequest {
                method: "GET".into(),
                url: "http://upstream.invalid/x?y=1".into(),
                headers: HeaderMap::new(),
                body: String::new(),
            })
            .await
            .expect("proxied ok");
        resp.read_text().await
    });
    assert_eq!(text, "ok");
    assert_eq!(
        proxy_seen.recv_timeout(Duration::from_secs(5)).unwrap(),
        "GET http://upstream.invalid/x?y=1 HTTP/1.1"
    );
}

#[test]
fn transport_idle_timeout() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().expect("local addr").port();
    let (done_tx, done_rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 256];
            let _ = stream.read(&mut buf);
            let _ = done_rx.recv_timeout(Duration::from_secs(2));
        }
    });

    let transport = ReqwestTransport::configured(
        ClientConfig {
            proxy: Some(ProxyEnv::default()),
            extra_roots: Vec::new(),
        },
        None,
    )
    .expect("transport")
    .with_idle_timeout(Some(Duration::from_millis(50)));

    let err = ultron_async::block_on(transport.send(HttpRequest {
        method: "GET".into(),
        url: format!("http://127.0.0.1:{port}/slow"),
        headers: HeaderMap::new(),
        body: String::new(),
    }))
    .err()
    .expect("idle timeout triggers");
    assert_eq!(err, "Headers Timeout Error");

    let _ = done_tx.send(());
    handle.join().unwrap();
}
