//! Focused replay tests for OpenAI Chat Completions, OpenAI Responses, Azure OpenAI Responses,
//! and OpenAI Codex Responses (SSE) over an in-memory chunked HTTP transport.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use ai_openai::azure_openai_responses::{self, AzureOpenAIResponsesOptions};
use ai_openai::openai_codex_responses::{self, OpenAICodexResponsesOptions};
use ai_openai::openai_completions::{self, OpenAICompletionsOptions};
use ai_openai::openai_responses::{self, OpenAIResponsesOptions};
use ai_types::http::{
    AbortSignal, Body, BoxFuture, HeaderMap, HttpRequest, HttpResponse, Transport,
};
use ai_types::options::{SimpleStreamOptions, StreamOptions};
use ai_types::types::{
    AssistantContent, AssistantMessageEvent, CacheRetention, Message, Model, ModelCost,
    StopReason, SystemContent, SystemMessage, Tool, TranscriptContext, UserMessage,
    UserMessageContent,
};
use ultron_async::block_on;
use ultron_encoding::encode_url;
use ultron_json::{JsonMap, JsonValue, from_json_str, json_object, stringify_exact};

struct ChunkBody {
    chunks: VecDeque<Vec<u8>>,
}

impl Body for ChunkBody {
    fn next_chunk(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, String>> {
        let next = self.chunks.pop_front();
        Box::pin(async move { Ok(next) })
    }
}

struct ScriptedResponse {
    status: u16,
    headers: HeaderMap,
    chunks: Vec<Vec<u8>>,
}

struct MockTransport {
    requests: Arc<Mutex<Vec<HttpRequest>>>,
    responses: Mutex<VecDeque<ScriptedResponse>>,
}

impl MockTransport {
    fn with_sse(payload: String) -> Self {
        let mut headers = HeaderMap::new();
        headers.insert("content-type".into(), "text/event-stream".into());
        Self::with_responses(vec![ScriptedResponse {
            status: 200,
            headers,
            chunks: vec![payload.into_bytes()],
        }])
    }

    fn with_responses(responses: Vec<ScriptedResponse>) -> Self {
        Self {
            requests: Arc::new(Mutex::new(Vec::new())),
            responses: Mutex::new(responses.into()),
        }
    }

    fn recorded(&self) -> Vec<HttpRequest> {
        self.requests.lock().expect("requests lock").clone()
    }
}

impl Transport for MockTransport {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, String>> {
        self.requests.lock().expect("requests lock").push(request);
        let next = self.responses.lock().expect("responses lock").pop_front();
        Box::pin(async move {
            let scripted = next.ok_or_else(|| "no scripted response".to_string())?;
            Ok(HttpResponse {
                status: scripted.status,
                headers: scripted.headers,
                body: Box::new(ChunkBody {
                    chunks: scripted.chunks.into(),
                }),
            })
        })
    }
}

fn sse_stream(events: &[JsonValue], trailing_done: bool) -> String {
    let mut out = String::new();
    for event in events {
        out.push_str("data: ");
        out.push_str(&stringify_exact(event));
        out.push_str("\n\n");
    }
    if trailing_done {
        out.push_str("data: [DONE]\n\n");
    }
    out
}

fn base_model(id: &str, api: &str, provider: &str, base_url: &str, reasoning: bool) -> Model {
    Model {
        id: id.into(),
        name: id.into(),
        api: api.into(),
        provider: provider.into(),
        base_url: base_url.into(),
        reasoning,
        thinking_level_map: None,
        input: vec!["text".into(), "image".into()],
        input_limits: None,
        cost: ModelCost {
            input: 2.0,
            output: 10.0,
            cache_read: 0.5,
            cache_write: 1.0,
            tiers: None,
        },
        prompt_cache: None,
        context_window: 128_000,
        max_tokens: 4096,
        sampling_params: None,
        headers: None,
        compat: None,
        request: None,
        extra: JsonMap::new(),
    }
}

fn simple_context(system: &str, prompt: &str) -> TranscriptContext {
    TranscriptContext {
        messages: vec![
            Message::System(SystemMessage {
                content: SystemContent::Text(system.into()),
                sections: None,
                tools_added: None,
                tools_removed: None,
                timestamp: 1,
            }),
            Message::User(UserMessage {
                content: UserMessageContent::Text(prompt.into()),
                timestamp: 2,
            }),
        ],
    }
}

fn echo_tool() -> Tool {
    let text_prop = json_object! { "type" => "string" };
    let props = json_object! { "text" => text_prop };
    let params = json_object! {
        "type" => "object",
        "properties" => props,
        "required" => JsonValue::Array(vec![JsonValue::from("text")]),
    };
    Tool {
        name: "echo".into(),
        description: "Echo text".into(),
        parameters: params,
        constrained_sampling: None,
    }
}

fn fake_jwt(account_id: &str) -> String {
    let header = encode_url(b"{\"alg\":\"none\"}");
    let claim = json_object! {
        "https://api.openai.com/auth" => json_object! {
            "chatgpt_account_id" => account_id,
        },
    };
    let payload = encode_url(stringify_exact(&claim).as_bytes());
    format!("{header}.{payload}.sig")
}

fn completions_fixture_sse() -> String {
    let tc_start = json_object! {
        "index" => 0,
        "id" => "call_1",
        "type" => "function",
        "function" => json_object! { "name" => "bash", "arguments" => "{\"cmd\":" },
    };

    let tc_rest = json_object! {
        "index" => 0,
        "function" => json_object! { "arguments" => "\"ls\"}" },
    };

    let usage = json_object! {
        "prompt_tokens" => 100,
        "completion_tokens" => 20,
        "prompt_tokens_details" => json_object! { "cached_tokens" => 40 },
    };
    let events = vec![
        json_object! {
            "id" => "chatcmpl-1",
            "choices" => JsonValue::Array(vec![json_object! {
                "delta" => json_object! { "reasoning_content" => "plan" },
            }]),
        },
        json_object! {
            "id" => "chatcmpl-1",
            "choices" => JsonValue::Array(vec![json_object! {
                "delta" => json_object! { "content" => "Hi" },
            }]),
        },
        json_object! {
            "id" => "chatcmpl-1",
            "choices" => JsonValue::Array(vec![json_object! {
                "delta" => json_object! { "tool_calls" => JsonValue::Array(vec![tc_start]) },
            }]),
        },
        json_object! {
            "id" => "chatcmpl-1",
            "choices" => JsonValue::Array(vec![json_object! {
                "delta" => json_object! { "tool_calls" => JsonValue::Array(vec![tc_rest]) },
                "finish_reason" => "tool_calls",
            }]),
        },
        json_object! {
            "id" => "chatcmpl-1",
            "choices" => JsonValue::Array(Vec::new()),
            "usage" => usage,
        },
    ];
    sse_stream(&events, true)
}

#[test]
fn completions_stream_text_and_tools() {
    let model = base_model(
        "gpt-4o",
        "openai-completions",
        "openai",
        "https://api.openai.com/v1",
        false,
    );
    let context = simple_context("Be concise.", "Run ls.");
    let transport = MockTransport::with_sse(completions_fixture_sse());
    let options = OpenAICompletionsOptions {
        base: StreamOptions {
            api_key: Some("sk-test".into()),
            session_id: Some("sess-1".into()),
            cache_retention: Some(CacheRetention::Short),
            ..Default::default()
        },
        ..Default::default()
    };

    let mut events = Vec::new();
    let msg = block_on(async {
        let mut sink = |ev: &AssistantMessageEvent| events.push(ev.clone());
        openai_completions::stream(&model, &context, &options, &transport, &mut sink).await
    });

    assert_eq!(msg.stop_reason, StopReason::ToolUse);
    assert_eq!(msg.response_id.as_deref(), Some("chatcmpl-1"));
    assert_eq!(msg.usage.input, 60);
    assert_eq!(msg.usage.cache_read, 40);
    assert_eq!(msg.usage.output, 20);
    assert_eq!(msg.content.len(), 3);
    assert!(matches!(&msg.content[0], AssistantContent::Thinking(t) if t.thinking == "plan"));
    assert!(matches!(&msg.content[1], AssistantContent::Text(t) if t.text == "Hi"));
    assert!(matches!(
        &msg.content[2],
        AssistantContent::ToolCall(c) if c.id == "call_1" && c.name == "bash"
    ));

    let reqs = transport.recorded();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].url, "https://api.openai.com/v1/chat/completions");
    let body: JsonValue = from_json_str(&reqs[0].body).expect("valid json");
    assert_eq!(body.get("model").and_then(JsonValue::as_str), Some("gpt-4o"));
    assert_eq!(
        body.get("prompt_cache_key").and_then(JsonValue::as_str),
        Some("sess-1")
    );
}

#[test]
fn completions_retry_and_error() {
    let model = base_model(
        "gpt-4o",
        "openai-completions",
        "openai",
        "https://api.openai.com/v1",
        false,
    );
    let context = simple_context("sys", "hi");
    let mut err_headers = HeaderMap::new();
    err_headers.insert("retry-after-ms".into(), "1".into());
    let mut ok_headers = HeaderMap::new();
    ok_headers.insert("content-type".into(), "text/event-stream".into());
    let ok_chunk = sse_stream(
        &[json_object! {
            "id" => "c2",
            "choices" => JsonValue::Array(vec![json_object! {
                "delta" => json_object! { "content" => "ok" },
                "finish_reason" => "stop",
            }]),
        }],
        true,
    );
    let transport = MockTransport::with_responses(vec![
        ScriptedResponse {
            status: 500,
            headers: err_headers,
            chunks: vec![b"{\"error\":{\"message\":\"transient\"}}".to_vec()],
        },
        ScriptedResponse {
            status: 200,
            headers: ok_headers,
            chunks: vec![ok_chunk.into_bytes()],
        },
    ]);
    let options = OpenAICompletionsOptions {
        base: StreamOptions {
            api_key: Some("sk-test".into()),
            max_retries: Some(1),
            ..Default::default()
        },
        ..Default::default()
    };

    let msg = block_on(async {
        let mut sink = |_: &AssistantMessageEvent| {};
        openai_completions::stream(&model, &context, &options, &transport, &mut sink).await
    });

    assert_eq!(msg.stop_reason, StopReason::Stop);
    assert_eq!(transport.recorded().len(), 2);
}

#[test]
fn completions_simple_requires_key() {
    let model = base_model(
        "gpt-4o",
        "openai-completions",
        "openai",
        "https://api.openai.com/v1",
        false,
    );
    let context = simple_context("sys", "hi");
    let transport = MockTransport::with_responses(Vec::new());
    let options = SimpleStreamOptions::default();

    let result = block_on(async {
        let mut sink = |_: &AssistantMessageEvent| {};
        openai_completions::stream_simple(&model, &context, &options, &transport, &mut sink).await
    });
    assert!(result.is_err());
}

fn responses_message_sse(id: &str, text: &str, terminal_type: &str, end_turn: Option<bool>) -> String {
    let msg_start = json_object! {
        "type" => "message",
        "id" => "m1",
        "role" => "assistant",
        "content" => JsonValue::Array(Vec::new()),
    };

    let text_part = json_object! { "type" => "output_text", "text" => text };
    let msg_done = json_object! {
        "type" => "message",
        "id" => "m1",
        "role" => "assistant",
        "content" => JsonValue::Array(vec![text_part]),
    };

    let mut response = JsonMap::new();
    response.insert("id".into(), JsonValue::from(id));
    response.insert("status".into(), JsonValue::from("completed"));
    response.insert("output".into(), JsonValue::Array(Vec::new()));
    if let Some(flag) = end_turn {
        response.insert("end_turn".into(), JsonValue::from(flag));
    }

    let events = vec![
        json_object! { "type" => "response.output_item.added", "output_index" => 0, "item" => msg_start },
        json_object! { "type" => "response.output_text.delta", "output_index" => 0, "delta" => text },
        json_object! { "type" => "response.output_item.done", "output_index" => 0, "item" => msg_done },
        json_object! { "type" => terminal_type, "response" => JsonValue::Object(response) },
    ];
    sse_stream(&events, false)
}

fn responses_reasoning_sse() -> String {
    let rs_item = json_object! { "type" => "reasoning", "id" => "rs_1" };
    let rs_done = json_object! {
        "type" => "reasoning",
        "id" => "rs_1",
        "summary" => JsonValue::Array(vec![json_object! { "text" => "thinking" }]),
    };

    let msg_start = json_object! {
        "type" => "message",
        "id" => "msg_1",
        "role" => "assistant",
        "content" => JsonValue::Array(Vec::new()),
    };

    let text_part = json_object! { "type" => "output_text", "text" => "hello" };
    let msg_done = json_object! {
        "type" => "message",
        "id" => "msg_1",
        "role" => "assistant",
        "phase" => "final_answer",
        "content" => JsonValue::Array(vec![text_part]),
    };

    let enc_item = json_object! {
        "type" => "reasoning",
        "id" => "rs_1",
        "encrypted_content" => "enc_blob",
    };
    let usage = json_object! {
        "input_tokens" => 1000,
        "output_tokens" => 200,
        "total_tokens" => 1200,
    };
    let completed = json_object! {
        "id" => "resp_1",
        "status" => "completed",
        "service_tier" => "priority",
        "output" => JsonValue::Array(vec![enc_item]),
        "usage" => usage,
    };

    let rs_delta = json_object! {
        "type" => "response.reasoning_summary_text.delta",
        "output_index" => 0,
        "delta" => "thinking",
    };
    let events = vec![
        json_object! { "type" => "response.created", "response" => json_object! { "id" => "resp_1" } },
        json_object! { "type" => "response.output_item.added", "output_index" => 0, "item" => rs_item },
        rs_delta,
        json_object! { "type" => "response.output_item.done", "output_index" => 0, "item" => rs_done },
        json_object! { "type" => "response.output_item.added", "output_index" => 1, "item" => msg_start },
        json_object! { "type" => "response.output_text.delta", "output_index" => 1, "delta" => "hello" },
        json_object! { "type" => "response.output_item.done", "output_index" => 1, "item" => msg_done },
        json_object! { "type" => "response.completed", "response" => completed },
    ];
    sse_stream(&events, false)
}

#[test]
fn responses_stream_and_tier_pricing() {
    let model = base_model(
        "gpt-5.5",
        "openai-responses",
        "openai",
        "https://api.openai.com/v1",
        true,
    );
    let context = simple_context("You are helpful.", "Hello");
    let transport = MockTransport::with_sse(responses_reasoning_sse());
    let options = OpenAIResponsesOptions {
        base: StreamOptions {
            api_key: Some("sk-test".into()),
            ..Default::default()
        },
        reasoning_effort: Some("high".into()),
        service_tier: Some("priority".into()),
        ..Default::default()
    };

    let msg = block_on(async {
        let mut sink = |_: &AssistantMessageEvent| {};
        openai_responses::stream(&model, &context, &options, &transport, &mut sink).await
    });

    assert_eq!(msg.stop_reason, StopReason::Stop);
    assert_eq!(msg.response_id.as_deref(), Some("resp_1"));
    assert_eq!(msg.content.len(), 2);
    let AssistantContent::Thinking(thought) = &msg.content[0] else {
        panic!("expected thinking block");
    };
    assert_eq!(thought.thinking, "thinking");
    assert!(
        thought
            .thinking_signature
            .as_deref()
            .unwrap_or_default()
            .contains("enc_blob")
    );
    assert!(matches!(&msg.content[1], AssistantContent::Text(t) if t.text == "hello"));
    assert!(msg.usage.cost.total > 0.0);
}

#[test]
fn responses_abort_stops_stream() {
    let model = base_model(
        "gpt-5.5",
        "openai-responses",
        "openai",
        "https://api.openai.com/v1",
        true,
    );
    let context = simple_context("sys", "hi");
    let signal = AbortSignal::new();
    signal.abort();
    let transport = MockTransport::with_responses(Vec::new());
    let options = OpenAIResponsesOptions {
        base: StreamOptions {
            api_key: Some("sk-test".into()),
            signal: Some(signal),
            ..Default::default()
        },
        ..Default::default()
    };

    let msg = block_on(async {
        let mut sink = |_: &AssistantMessageEvent| {};
        openai_responses::stream(&model, &context, &options, &transport, &mut sink).await
    });

    assert_eq!(msg.stop_reason, StopReason::Aborted);
    assert!(transport.recorded().is_empty());
}

#[test]
fn azure_config_and_stream() {
    let normalized =
        azure_openai_responses::normalize_azure_base_url("https://demo.openai.azure.com/")
            .unwrap();
    assert_eq!(normalized, "https://demo.openai.azure.com/openai/v1");
    let stripped = azure_openai_responses::normalize_azure_base_url(
        "https://demo.openai.azure.com/openai/v1/responses",
    )
    .unwrap();
    assert_eq!(stripped, "https://demo.openai.azure.com/openai/v1");

    let model = base_model(
        "gpt-5",
        "azure-openai-responses",
        "azure-openai-responses",
        "",
        true,
    );
    let mut env = HashMap::new();
    env.insert(
        "AZURE_OPENAI_DEPLOYMENT_NAME_MAP".into(),
        "gpt-5=my-deploy".into(),
    );
    env.insert("AZURE_OPENAI_RESOURCE_NAME".into(), "acme".into());
    let options = AzureOpenAIResponsesOptions {
        base: StreamOptions {
            api_key: Some("az-key".into()),
            env: Some(env),
            ..Default::default()
        },
        ..Default::default()
    };

    assert_eq!(
        azure_openai_responses::resolve_deployment_name(&model, &options),
        "my-deploy"
    );
    let (base_url, api_ver) =
        azure_openai_responses::resolve_azure_config(&model, &options).unwrap();
    assert_eq!(base_url, "https://acme.openai.azure.com/openai/v1");
    assert_eq!(api_ver, "v1");

    let sse = responses_message_sse("az_1", "azure", "response.completed", None);
    let transport = MockTransport::with_sse(sse);
    let context = simple_context("sys", "hello");
    let msg = block_on(async {
        let mut sink = |_: &AssistantMessageEvent| {};
        azure_openai_responses::stream(&model, &context, &options, &transport, &mut sink).await
    });

    assert_eq!(msg.stop_reason, StopReason::Stop);
    assert_eq!(msg.api, "azure-openai-responses");
    let reqs = transport.recorded();
    assert_eq!(
        reqs[0].url,
        "https://acme.openai.azure.com/openai/v1/responses?api-version=v1"
    );
    assert_eq!(
        reqs[0].headers.get("api-key").map(String::as_str),
        Some("az-key")
    );
    let body: JsonValue = from_json_str(&reqs[0].body).expect("json");
    assert_eq!(
        body.get("model").and_then(JsonValue::as_str),
        Some("my-deploy")
    );
}

#[test]
fn codex_helpers_and_sse_stream() {
    let jwt = fake_jwt("acct_123");
    assert_eq!(
        openai_codex_responses::extract_account_id(&jwt).unwrap(),
        "acct_123"
    );
    assert!(openai_codex_responses::extract_account_id("not-a-jwt").is_err());

    assert_eq!(
        openai_codex_responses::resolve_codex_url(""),
        "https://chatgpt.com/backend-api/codex/responses"
    );
    assert_eq!(
        openai_codex_responses::resolve_codex_url("https://example.test/codex"),
        "https://example.test/codex/responses"
    );

    let err_body = json_object! {
        "error" => json_object! {
            "code" => "usage_limit_reached",
            "plan_type" => "Plus",
            "resets_at" => 1_700_003_600,
        },
    };
    let raw_err = stringify_exact(&err_body);
    let (msg_text, friendly) =
        openai_codex_responses::parse_error_response(429, &raw_err, 1_700_000_000_000);
    assert!(friendly.is_some());
    assert!(msg_text.contains("plus plan"));
    assert!(msg_text.contains("60 min"));

    let model = base_model(
        "gpt-5.3-codex",
        "openai-codex-responses",
        "openai-codex",
        "https://chatgpt.com/backend-api",
        true,
    );
    let sse = responses_message_sse("cx_1", "codex", "response.done", Some(true));
    let transport = MockTransport::with_sse(sse);
    let options = OpenAICodexResponsesOptions {
        base: StreamOptions {
            api_key: Some(jwt),
            transport: Some("sse".into()),
            ..Default::default()
        },
        reasoning_effort: Some("medium".into()),
        ..Default::default()
    };
    let context = TranscriptContext {
        messages: vec![
            Message::System(SystemMessage {
                content: SystemContent::Text("Be precise.".into()),
                sections: None,
                tools_added: Some(vec![echo_tool()]),
                tools_removed: None,
                timestamp: 1,
            }),
            Message::User(UserMessage {
                content: UserMessageContent::Text("say hi".into()),
                timestamp: 2,
            }),
        ],
    };

    let msg = block_on(async {
        let mut sink = |_: &AssistantMessageEvent| {};
        openai_codex_responses::stream(&model, &context, &options, &transport, &mut sink).await
    });

    assert_eq!(msg.stop_reason, StopReason::Stop);
    assert_eq!(msg.end_turn, Some(true));
    assert!(matches!(&msg.content[0], AssistantContent::Text(t) if t.text == "codex"));
    let reqs = transport.recorded();
    assert_eq!(
        reqs[0].headers.get("chatgpt-account-id").map(String::as_str),
        Some("acct_123")
    );
}
