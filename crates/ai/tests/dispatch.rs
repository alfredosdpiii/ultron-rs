//! Focused integration tests for the `ai` facade re-exports and `ai::dispatch` routing.

use ai::claude_subscription::fallback::{Router, RouterOptions};
use ai::dispatch::{APIS, stream_simple, stream_simple_routed};
use ai::http::{Body, BoxFuture, HeaderMap, HttpRequest, HttpResponse, Transport};
use ai::{
    AbortSignal, AssistantContent, AssistantMessage, AssistantMessageEvent, Message, Model,
    SimpleStreamOptions, StopReason, StreamOptions, ThinkingBudgets, TranscriptContext,
    UserMessage, UserMessageContent,
};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use ultron_json::{JsonDecode, parse};

struct OnceBody(Option<Vec<u8>>);

impl Body for OnceBody {
    fn next_chunk(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, String>> {
        let next = self.0.take();
        Box::pin(async move { Ok(next) })
    }
}

struct RecordingTransport {
    status: u16,
    content_type: String,
    body: Vec<u8>,
    requests: Arc<Mutex<Vec<HttpRequest>>>,
}

impl RecordingTransport {
    fn new(status: u16, content_type: &str, body: &str) -> (Self, Arc<Mutex<Vec<HttpRequest>>>) {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let transport = Self {
            status,
            content_type: content_type.to_string(),
            body: body.as_bytes().to_vec(),
            requests: Arc::clone(&requests),
        };
        (transport, requests)
    }

    fn sse(body: &str) -> (Self, Arc<Mutex<Vec<HttpRequest>>>) {
        Self::new(200, "text/event-stream", body)
    }
}

impl Transport for RecordingTransport {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, String>> {
        self.requests.lock().expect("lock requests").push(request);
        let status = self.status;
        let content_type = self.content_type.clone();
        let body = self.body.clone();
        Box::pin(async move {
            let mut headers = HeaderMap::new();
            headers.insert("content-type".to_string(), content_type);
            Ok(HttpResponse {
                status,
                headers,
                body: Box::new(OnceBody(Some(body))),
            })
        })
    }
}

struct DispatchRun {
    message: AssistantMessage,
    events: Vec<AssistantMessageEvent>,
    requests: Vec<HttpRequest>,
}

fn test_model(api: &str, provider: &str, base_url: &str) -> Model {
    let raw = format!(
        concat!(
            r#"{{"id":"test-model","name":"Test Model","api":"{api}","#,
            r#""provider":"{provider}","baseUrl":"{base_url}","reasoning":false,"#,
            r#""input":["text"],"cost":{{"input":0,"output":0,"cacheRead":0,"#,
            r#""cacheWrite":0}},"contextWindow":16000,"maxTokens":1024}}"#
        ),
        api = api,
        provider = provider,
        base_url = base_url,
    );
    let value = parse(&raw).expect("parse model json");
    Model::from_json(&value).expect("decode test model")
}

fn hello_context() -> TranscriptContext {
    TranscriptContext {
        messages: vec![Message::User(UserMessage {
            content: UserMessageContent::Text("Say hello".to_string()),
            timestamp: 1_700_000_000_000,
        })],
    }
}

fn options_with_key(api_key: &str) -> SimpleStreamOptions {
    SimpleStreamOptions {
        base: StreamOptions {
            api_key: Some(api_key.to_string()),
            ..StreamOptions::default()
        },
        ..SimpleStreamOptions::default()
    }
}

fn first_text(message: &AssistantMessage) -> Option<&str> {
    message.content.iter().find_map(|block| match block {
        AssistantContent::Text(text) => Some(text.text.as_str()),
        _ => None,
    })
}

fn run_sse(model: &Model, options: &SimpleStreamOptions, sse: &str) -> DispatchRun {
    let context = hello_context();
    let (transport, requests) = RecordingTransport::sse(sse);
    let mut events = Vec::new();
    let mut sink = |event: &AssistantMessageEvent| events.push(event.clone());

    let message = ultron_async::block_on(stream_simple(
        model,
        &context,
        options,
        &transport,
        &mut sink,
    ))
    .expect("dispatch succeeded");

    let recorded = requests.lock().expect("lock").clone();
    DispatchRun {
        message,
        events,
        requests: recorded,
    }
}

fn header_value<'a>(request: &'a HttpRequest, target: &str) -> Option<&'a str> {
    request
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(target))
        .map(|(_, value)| value.as_str())
}

const ANTHROPIC_SSE: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",",
    "\"type\":\"message\",\"role\":\"assistant\",\"model\":\"test-model\",",
    "\"content\":[],\"stop_reason\":null,",
    "\"usage\":{\"input_tokens\":5,\"output_tokens\":0}}}\n\n",
    "event: content_block_start\n",
    "data: {\"type\":\"content_block_start\",\"index\":0,",
    "\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"index\":0,",
    "\"delta\":{\"type\":\"text_delta\",\"text\":\"hello from anthropic\"}}\n\n",
    "event: content_block_stop\n",
    "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    "event: message_delta\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},",
    "\"usage\":{\"output_tokens\":3}}\n\n",
    "event: message_stop\n",
    "data: {\"type\":\"message_stop\"}\n\n",
);

const OPENAI_COMPLETIONS_SSE: &str = concat!(
    "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",",
    "\"created\":1,\"model\":\"test-model\",\"choices\":[{\"index\":0,",
    "\"delta\":{\"role\":\"assistant\",\"content\":\"hello from openai\"},",
    "\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",",
    "\"created\":1,\"model\":\"test-model\",\"choices\":[{\"index\":0,",
    "\"delta\":{},\"finish_reason\":\"stop\"}],",
    "\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":3,\"total_tokens\":7}}\n\n",
    "data: [DONE]\n\n",
);

const OPENAI_RESPONSES_SSE: &str = concat!(
    "event: response.created\n",
    "data: {\"type\":\"response.created\",",
    "\"response\":{\"id\":\"resp_1\",\"status\":\"in_progress\"}}\n\n",
    "event: response.output_item.added\n",
    "data: {\"type\":\"response.output_item.added\",\"output_index\":0,",
    "\"item\":{\"type\":\"message\",\"id\":\"item_1\",",
    "\"role\":\"assistant\",\"content\":[]}}\n\n",
    "event: response.output_text.delta\n",
    "data: {\"type\":\"response.output_text.delta\",\"output_index\":0,",
    "\"content_index\":0,\"delta\":\"hello from responses\"}\n\n",
    "event: response.output_item.done\n",
    "data: {\"type\":\"response.output_item.done\",\"output_index\":0,",
    "\"item\":{\"type\":\"message\",\"id\":\"item_1\",\"role\":\"assistant\",",
    "\"content\":[{\"type\":\"output_text\",\"text\":\"hello from responses\"}]}}\n\n",
    "event: response.completed\n",
    "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",",
    "\"status\":\"completed\",\"usage\":{\"input_tokens\":4,",
    "\"output_tokens\":3,\"total_tokens\":7}}}\n\n",
);

const GOOGLE_SSE: &str = concat!(
    "data: {\"candidates\":[{\"content\":{\"role\":\"model\",",
    "\"parts\":[{\"text\":\"hello from google\"}]},\"finishReason\":\"STOP\"}],",
    "\"usageMetadata\":{\"promptTokenCount\":4,",
    "\"candidatesTokenCount\":3,\"totalTokenCount\":7}}\n\n",
);

const PI_MESSAGES_SSE: &str = concat!(
    "data: {\"type\":\"text_start\",\"contentIndex\":0}\n\n",
    "data: {\"type\":\"text_delta\",\"contentIndex\":0,\"delta\":\"hello from pi\"}\n\n",
    "data: {\"type\":\"text_end\",\"contentIndex\":0,\"content\":\"hello from pi\"}\n\n",
    "data: {\"type\":\"done\",\"reason\":\"stop\",\"message\":{",
    "\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"hello from pi\"}],",
    "\"api\":\"pi-messages\",\"provider\":\"gw\",\"model\":\"test-model\",",
    "\"usage\":{\"input\":1,\"output\":2,\"cacheRead\":0,\"cacheWrite\":0,",
    "\"totalTokens\":3,\"cost\":{\"input\":0,\"output\":0,\"cacheRead\":0,",
    "\"cacheWrite\":0,\"total\":0}},\"stopReason\":\"stop\",\"timestamp\":1}}\n\n",
);

#[test]
fn apis_list_is_complete() {
    let unique: BTreeSet<&str> = APIS.iter().copied().collect();
    assert_eq!(APIS.len(), 13);
    assert_eq!(unique.len(), 13);

    for expected in [
        "anthropic-messages",
        "openai-completions",
        "openai-responses",
        "azure-openai-responses",
        "openai-codex-responses",
        "google-generative-ai",
        "google-vertex",
        "mistral-conversations",
        "bedrock-converse-stream",
        "pi-messages",
        ai::claude_code::API,
        "claude-subscription",
        ai::models::ANTIGRAVITY_API,
    ] {
        assert!(unique.contains(expected), "missing API: {expected}");
    }
}

#[test]
fn unknown_api_returns_error() {
    let model = test_model("unknown-protocol", "custom", "http://127.0.0.1:9");
    let context = hello_context();
    let options = options_with_key("test-key");
    let (transport, requests) = RecordingTransport::sse("");
    let mut events = Vec::new();
    let mut sink = |event: &AssistantMessageEvent| events.push(event.clone());

    let result = ultron_async::block_on(stream_simple(
        &model,
        &context,
        &options,
        &transport,
        &mut sink,
    ));

    assert_eq!(
        result.unwrap_err(),
        "No API implementation for \"unknown-protocol\""
    );
    assert!(requests.lock().expect("lock").is_empty());
    assert!(events.is_empty());
}

#[test]
fn routes_anthropic_messages() {
    let model = test_model("anthropic-messages", "anthropic", "http://127.0.0.1:9");
    let run = run_sse(&model, &options_with_key("sk-ant-test"), ANTHROPIC_SSE);

    assert_eq!(run.message.stop_reason, StopReason::Stop);
    assert_eq!(first_text(&run.message), Some("hello from anthropic"));
    assert!(!run.events.is_empty());
    assert_eq!(run.requests.len(), 1);
    assert!(run.requests[0].url.contains("/v1/messages"));
}

#[test]
fn routes_openai_completions() {
    let model = test_model("openai-completions", "openai", "http://127.0.0.1:9/v1");
    let run = run_sse(
        &model,
        &options_with_key("sk-openai-test"),
        OPENAI_COMPLETIONS_SSE,
    );

    assert_eq!(run.message.stop_reason, StopReason::Stop);
    assert_eq!(first_text(&run.message), Some("hello from openai"));
    assert!(!run.events.is_empty());
    assert_eq!(run.requests.len(), 1);
    assert!(run.requests[0].url.ends_with("/chat/completions"));
}

#[test]
fn routes_openai_responses() {
    let model = test_model("openai-responses", "openai", "http://127.0.0.1:9/v1");
    let run = run_sse(
        &model,
        &options_with_key("sk-openai-resp"),
        OPENAI_RESPONSES_SSE,
    );

    assert_eq!(run.message.stop_reason, StopReason::Stop);
    assert_eq!(first_text(&run.message), Some("hello from responses"));
    assert_eq!(run.requests.len(), 1);
    assert!(run.requests[0].url.ends_with("/responses"));
}

#[test]
fn routes_google_generative_ai() {
    let model = test_model(
        "google-generative-ai",
        "google",
        "http://127.0.0.1:9/v1beta",
    );
    let run = run_sse(&model, &options_with_key("google-test-key"), GOOGLE_SSE);

    assert_eq!(run.message.stop_reason, StopReason::Stop);
    assert_eq!(first_text(&run.message), Some("hello from google"));
    assert_eq!(run.requests.len(), 1);
    assert!(run.requests[0].url.contains("streamGenerateContent"));
}

#[test]
fn routes_pi_messages() {
    let model = test_model("pi-messages", "gw", "http://127.0.0.1:9/gw");
    let run = run_sse(&model, &options_with_key("pi-test-key"), PI_MESSAGES_SSE);

    assert_eq!(run.message.stop_reason, StopReason::Stop);
    assert_eq!(first_text(&run.message), Some("hello from pi"));
    assert_eq!(run.requests.len(), 1);
}

#[test]
fn routes_azure_openai_responses() {
    let model = test_model(
        "azure-openai-responses",
        "azure-openai-responses",
        "http://127.0.0.1:9/openai/v1",
    );
    let run = run_sse(&model, &options_with_key("azure-key"), OPENAI_RESPONSES_SSE);

    assert_eq!(run.message.stop_reason, StopReason::Stop);
    assert_eq!(first_text(&run.message), Some("hello from responses"));
    assert_eq!(run.requests.len(), 1);
}

#[test]
fn routes_mistral_conversations() {
    let model = test_model("mistral-conversations", "mistral", "http://127.0.0.1:9/v1");
    let context = hello_context();
    let options = options_with_key("mistral-key");
    let (transport, requests) =
        RecordingTransport::new(500, "application/json", "{\"error\":\"boom\"}");
    let mut sink = |_: &AssistantMessageEvent| {};

    let message = ultron_async::block_on(stream_simple(
        &model,
        &context,
        &options,
        &transport,
        &mut sink,
    ))
    .expect("mistral returns error message");

    assert_eq!(message.stop_reason, StopReason::Error);
    assert_eq!(requests.lock().expect("lock").len(), 1);
}

#[test]
fn opencode_session_header_injection() {
    let model = test_model("openai-completions", "opencode", "http://127.0.0.1:9/v1");

    let mut options = options_with_key("oc-key");
    options.base.session_id = Some("sess-123".to_string());
    let injected = run_sse(&model, &options, OPENAI_COMPLETIONS_SSE);
    assert_eq!(
        header_value(&injected.requests[0], "x-opencode-session"),
        Some("sess-123")
    );

    options
        .base
        .headers
        .get_or_insert_default()
        .insert("X-OpenCode-Session".to_string(), Some("override".to_string()));
    let preserved = run_sse(&model, &options, OPENAI_COMPLETIONS_SSE);
    assert_eq!(
        header_value(&preserved.requests[0], "x-opencode-session"),
        Some("override")
    );
}

#[test]
fn cloudflare_env_placeholders() {
    let model = test_model(
        "openai-completions",
        "cloudflare-workers-ai",
        "http://127.0.0.1:9/accounts/{CLOUDFLARE_ACCOUNT_ID}/ai/v1",
    );
    let context = hello_context();
    let mut env = HashMap::new();
    env.insert("CLOUDFLARE_ACCOUNT_ID".to_string(), "acct-42".to_string());

    let mut options = options_with_key("cf-token");
    options.base.env = Some(env);

    let (transport, requests) = RecordingTransport::sse(OPENAI_COMPLETIONS_SSE);
    let mut sink = |_: &AssistantMessageEvent| {};
    let router = Router::new(RouterOptions::default());

    let message = ultron_async::block_on(stream_simple_routed(
        &router,
        &model,
        &context,
        &options,
        &transport,
        &mut sink,
    ))
    .expect("cloudflare routed dispatch");

    assert_eq!(message.stop_reason, StopReason::Stop);
    let recorded = requests.lock().expect("lock");
    assert_eq!(recorded.len(), 1);
    assert!(recorded[0].url.contains("/accounts/acct-42/ai/v1/"));
}

#[test]
fn facade_reexports_all_split_crates() {
    assert!(ai::models::builtin_providers().next().is_some());

    let _budgets = ThinkingBudgets::default();
    let _abort = AbortSignal::new();
    let _auth_type = ai::auth::AuthType::ApiKey;
    let _caps = ai::web_search::provider_capabilities();
    let _claude_api = ai::claude_code::API;
    let _ag_api = ai::models::ANTIGRAVITY_API;
}
