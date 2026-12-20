//! Focused integration tests for Google Gemini, Vertex AI, Mistral, AWS SigV4,
//! AWS EventStream binary framing, AWS credentials, and AWS Bedrock Converse streaming.

use std::sync::{Arc, Mutex};

use ai_google_bedrock::aws::{
    AwsCredentials, EventStreamDecoder, SignableRequest, sign_request,
};
use ai_google_bedrock::bedrock::{self, BedrockOptions};
use ai_google_bedrock::google::{self, GoogleOptions};
use ai_google_bedrock::google_vertex::{self, GoogleVertexOptions};
use ai_google_bedrock::mistral::{self, MistralOptions};
use ai_google_bedrock::provider::json_object;
use ai_types::http::{Body, BoxFuture, HeaderMap, HttpRequest, HttpResponse, Transport};
use ai_types::options::StreamOptions;
use ai_types::types::{
    AssistantContent, AssistantMessageEvent, Message, Model, ModelCost, StopReason, SystemContent,
    SystemMessage, Tool, TranscriptContext, UserMessage, UserMessageContent,
};
use ultron_async::block_on;
use ultron_hash::crc32;
use ultron_json::{JsonMap, JsonValue, parse};

struct ChunkBody {
    chunks: Vec<Vec<u8>>,
    index: usize,
}

impl Body for ChunkBody {
    fn next_chunk(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, String>> {
        let next = if self.index < self.chunks.len() {
            let chunk = self.chunks[self.index].clone();
            self.index += 1;
            Some(chunk)
        } else {
            None
        };
        Box::pin(async move { Ok(next) })
    }
}

struct MockTransport {
    requests: Arc<Mutex<Vec<HttpRequest>>>,
    status: u16,
    headers: HeaderMap,
    chunks: Vec<Vec<u8>>,
}

impl MockTransport {
    fn sse(body: &str) -> Self {
        let mut headers = HeaderMap::new();
        headers.insert("content-type".into(), "text/event-stream".into());
        Self {
            requests: Arc::new(Mutex::new(Vec::new())),
            status: 200,
            headers,
            chunks: vec![body.as_bytes().to_vec()],
        }
    }

    fn binary(chunks: Vec<Vec<u8>>) -> Self {
        let mut headers = HeaderMap::new();
        headers.insert(
            "content-type".into(),
            "application/vnd.amazon.eventstream".into(),
        );
        Self {
            requests: Arc::new(Mutex::new(Vec::new())),
            status: 200,
            headers,
            chunks,
        }
    }

    fn recorded(&self) -> Vec<HttpRequest> {
        self.requests.lock().expect("requests lock").clone()
    }
}

impl Transport for MockTransport {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, String>> {
        self.requests.lock().expect("requests lock").push(request);
        let response = HttpResponse {
            status: self.status,
            headers: self.headers.clone(),
            body: Box::new(ChunkBody {
                chunks: self.chunks.clone(),
                index: 0,
            }),
        };
        Box::pin(async move { Ok(response) })
    }
}

fn sample_model(id: &str, api: &str, provider: &str, base_url: &str) -> Model {
    Model {
        id: id.into(),
        name: id.into(),
        api: api.into(),
        provider: provider.into(),
        base_url: base_url.into(),
        reasoning: true,
        thinking_level_map: None,
        input: vec!["text".into()],
        input_limits: None,
        cost: ModelCost {
            input: 1.0,
            output: 2.0,
            cache_read: 0.1,
            cache_write: 0.2,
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

fn user_context(prompt: &str) -> TranscriptContext {
    let key_prop = json_object([("type", JsonValue::String("string".into()))]);
    let props = json_object([("key", key_prop)]);
    let params = json_object([
        ("type", JsonValue::String("object".into())),
        ("properties", props),
    ]);
    let tool = Tool {
        name: "lookup".into(),
        description: "Look up a value".into(),
        parameters: params,
        constrained_sampling: None,
    };
    TranscriptContext {
        messages: vec![
            Message::System(SystemMessage {
                content: SystemContent::Text("You are helpful.".into()),
                sections: None,
                tools_added: Some(vec![tool]),
                tools_removed: None,
                timestamp: 1_700_000_000_000,
            }),
            Message::User(UserMessage {
                content: UserMessageContent::Text(prompt.into()),
                timestamp: 1_700_000_000_001,
            }),
        ],
    }
}

fn encode_event_frame(headers: &[(&str, &str)], payload: &[u8]) -> Vec<u8> {
    let mut header_bytes = Vec::new();
    for (name, value) in headers {
        header_bytes.push(name.len() as u8);
        header_bytes.extend_from_slice(name.as_bytes());
        header_bytes.push(7);
        header_bytes.extend_from_slice(&(value.len() as u16).to_be_bytes());
        header_bytes.extend_from_slice(value.as_bytes());
    }
    let total_len = (12 + header_bytes.len() + payload.len() + 4) as u32;
    let header_len = header_bytes.len() as u32;
    let mut frame = Vec::with_capacity(total_len as usize);
    frame.extend_from_slice(&total_len.to_be_bytes());
    frame.extend_from_slice(&header_len.to_be_bytes());
    let prelude_crc = crc32(&frame[..8]);
    frame.extend_from_slice(&prelude_crc.to_be_bytes());
    frame.extend_from_slice(&header_bytes);
    frame.extend_from_slice(payload);
    let message_crc = crc32(&frame);
    frame.extend_from_slice(&message_crc.to_be_bytes());
    frame
}

#[test]
fn google_streams_blocks_and_tool_call() {
    let sse = concat!(
        "data: {\"candidates\":[{\"content\":{\"parts\":[",
        "{\"text\":\"plan\",\"thought\":true,\"thoughtSignature\":\"sig1\"},",
        "{\"text\":\"hello\"},",
        "{\"functionCall\":{\"name\":\"lookup\",\"args\":{\"key\":\"a\"}}}",
        "]},\"finishReason\":\"STOP\"}],",
        "\"usageMetadata\":{\"promptTokenCount\":10,\"candidatesTokenCount\":5,",
        "\"thoughtsTokenCount\":2,\"totalTokenCount\":17}}\n\n"
    );
    let transport = MockTransport::sse(sse);
    let model = sample_model(
        "gemini-2.5-pro",
        "google-generative-ai",
        "google",
        "https://generativelanguage.googleapis.com/v1beta",
    );
    let options = GoogleOptions {
        base: StreamOptions {
            api_key: Some("test-google-key".into()),
            ..Default::default()
        },
        ..Default::default()
    };

    let mut events = Vec::new();
    let msg = block_on(google::stream(
        &model,
        &user_context("hi"),
        &options,
        &transport,
        &mut |ev| events.push(ev.clone()),
    ));

    assert_eq!(msg.stop_reason, StopReason::ToolUse);
    assert_eq!(msg.usage.input, 10);
    assert_eq!(msg.usage.output, 7);
    assert!(matches!(&msg.content[0], AssistantContent::Thinking(t) if t.thinking == "plan"));
    assert!(matches!(&msg.content[1], AssistantContent::Text(t) if t.text == "hello"));
    assert!(matches!(&msg.content[2], AssistantContent::ToolCall(c) if c.name == "lookup"));
    assert!(events.iter().any(|ev| matches!(ev, AssistantMessageEvent::Done { .. })));

    let recorded = transport.recorded();
    assert_eq!(recorded.len(), 1);
    assert_eq!(
        recorded[0].headers.get("x-goog-api-key").map(String::as_str),
        Some("test-google-key")
    );
    assert!(recorded[0].url.contains("models/gemini-2.5-pro:streamGenerateContent"));
}

#[test]
fn vertex_routes_api_key_endpoint() {
    let sse = concat!(
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"vertex ok\"}]},",
        "\"finishReason\":\"STOP\"}],",
        "\"usageMetadata\":{\"promptTokenCount\":4,\"candidatesTokenCount\":2}}\n\n"
    );
    let transport = MockTransport::sse(sse);
    let model = sample_model("gemini-2.5-flash", "google-vertex", "google-vertex", "");
    let options = GoogleVertexOptions {
        base: StreamOptions {
            api_key: Some("vertex-key".into()),
            ..Default::default()
        },
        ..Default::default()
    };

    let msg = block_on(google_vertex::stream(
        &model,
        &user_context("ping"),
        &options,
        &transport,
        &mut |_| {},
    ));

    assert_eq!(msg.stop_reason, StopReason::Stop);
    assert!(matches!(&msg.content[0], AssistantContent::Text(t) if t.text == "vertex ok"));
    let recorded = transport.recorded();
    assert_eq!(
        recorded[0].url,
        concat!(
            "https://aiplatform.googleapis.com/v1/publishers/google/",
            "models/gemini-2.5-flash:streamGenerateContent?alt=sse"
        )
    );
}

#[test]
fn mistral_streams_text_and_tool_call() {
    let sse = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi there\"},",
        "\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[",
        "{\"id\":\"abc123456\",\"function\":{\"name\":\"lookup\",",
        "\"arguments\":\"{\\\"key\\\":\\\"x\\\"}\"}}",
        "]},\"finish_reason\":\"tool_calls\"}],",
        "\"usage\":{\"prompt_tokens\":8,\"completion_tokens\":3,\"total_tokens\":11}}\n\n",
        "data: [DONE]\n\n"
    );
    let transport = MockTransport::sse(sse);
    let model = sample_model(
        "mistral-large-latest",
        "mistral-conversations",
        "mistral",
        "https://api.mistral.ai/v1",
    );
    let options = MistralOptions {
        base: StreamOptions {
            api_key: Some("mistral-key".into()),
            ..Default::default()
        },
        ..Default::default()
    };

    let msg = block_on(mistral::stream(
        &model,
        &user_context("hello"),
        &options,
        &transport,
        &mut |_| {},
    ));

    assert_eq!(msg.stop_reason, StopReason::ToolUse);
    assert_eq!(msg.usage.input, 8);
    assert_eq!(msg.usage.output, 3);
    assert!(matches!(&msg.content[0], AssistantContent::Text(t) if t.text == "hi there"));
    assert!(matches!(&msg.content[1], AssistantContent::ToolCall(c) if c.id == "abc123456"));

    let recorded = transport.recorded();
    assert_eq!(recorded.len(), 1);
    let body = parse(&recorded[0].body).expect("mistral request json");
    assert_eq!(
        body.get("model").and_then(JsonValue::as_str),
        Some("mistral-large-latest")
    );
}

#[test]
fn sigv4_signs_request_deterministically() {
    let mut request = SignableRequest {
        method: "POST".into(),
        path: "/model/anthropic.claude-3-5-sonnet/converse-stream".into(),
        query: Vec::new(),
        headers: vec![
            ("host".into(), "bedrock-runtime.us-east-1.amazonaws.com".into()),
            ("content-type".into(), "application/json".into()),
        ],
        body: b"{}".to_vec(),
    };
    let creds = AwsCredentials {
        access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
        secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
        session_token: Some("session-tok".into()),
    };

    sign_request(&mut request, &creds, "us-east-1", "bedrock", 1_700_000_000_000);

    let auth = request
        .headers
        .iter()
        .find(|(k, _)| k == "authorization")
        .map(|(_, v)| v.as_str())
        .expect("authorization header");
    assert!(auth.starts_with(
        "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20231114/us-east-1/bedrock/aws4_request,"
    ));
    assert!(auth.contains("SignedHeaders="));
    assert!(auth.contains("Signature="));

    let token = request
        .headers
        .iter()
        .find(|(k, _)| k == "x-amz-security-token")
        .map(|(_, v)| v.as_str());
    assert_eq!(token, Some("session-tok"));

    let hash = request
        .headers
        .iter()
        .find(|(k, _)| k == "x-amz-content-sha256")
        .map(|(_, v)| v.as_str());
    assert_eq!(
        hash,
        Some("44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a")
    );
}

#[test]
fn event_stream_checks_crc32_and_eof() {
    let valid = encode_event_frame(
        &[(":message-type", "event"), (":event-type", "contentBlockDelta")],
        b"{\"delta\":{\"text\":\"ok\"}}",
    );
    let mut decoder = EventStreamDecoder::default();
    let messages = decoder.push(&valid).expect("valid frame");
    assert_eq!(messages.len(), 1);
    assert_eq!(
        messages[0].headers.get(":event-type").map(String::as_str),
        Some("contentBlockDelta")
    );
    assert_eq!(messages[0].body, b"{\"delta\":{\"text\":\"ok\"}}");
    decoder.finish().expect("no trailing bytes");

    let mut bad_prelude = valid.clone();
    bad_prelude[8] ^= 0xff;
    let err = EventStreamDecoder::default().push(&bad_prelude).unwrap_err();
    assert!(err.contains("prelude checksum"), "{err}");

    let mut bad_msg = valid.clone();
    let last = bad_msg.len() - 1;
    bad_msg[last] ^= 0xff;
    let err = EventStreamDecoder::default().push(&bad_msg).unwrap_err();
    assert!(err.contains("message checksum"), "{err}");

    let mut trunc = EventStreamDecoder::default();
    assert!(trunc.push(&valid[..6]).unwrap().is_empty());
    assert!(trunc.finish().is_err());
}

#[test]
fn bedrock_streams_text_and_usage() {
    let frames = vec![
        encode_event_frame(
            &[(":message-type", "event"), (":event-type", "contentBlockDelta")],
            br#"{"contentBlockIndex":0,"delta":{"text":"hello bedrock"}}"#,
        ),
        encode_event_frame(
            &[(":message-type", "event"), (":event-type", "contentBlockStop")],
            br#"{"contentBlockIndex":0}"#,
        ),
        encode_event_frame(
            &[(":message-type", "event"), (":event-type", "messageStop")],
            br#"{"stopReason":"end_turn"}"#,
        ),
        encode_event_frame(
            &[(":message-type", "event"), (":event-type", "metadata")],
            br#"{"usage":{"inputTokens":12,"outputTokens":4,"totalTokens":16}}"#,
        ),
    ];
    let transport = MockTransport::binary(frames);
    let model = sample_model(
        "anthropic.claude-3-5-sonnet-20241022-v2:0",
        "bedrock-converse-stream",
        "amazon-bedrock",
        "https://bedrock-runtime.us-east-1.amazonaws.com",
    );
    let env = [
        ("AWS_ACCESS_KEY_ID".to_string(), "AKIAEXAMPLE".to_string()),
        ("AWS_SECRET_ACCESS_KEY".to_string(), "secret".to_string()),
        ("AWS_REGION".to_string(), "us-east-1".to_string()),
    ]
    .into_iter()
    .collect();
    let options = BedrockOptions {
        base: StreamOptions {
            env: Some(env),
            ..Default::default()
        },
        region: Some("us-east-1".into()),
        ..Default::default()
    };

    let msg = block_on(bedrock::stream(
        &model,
        &user_context("say hi"),
        &options,
        &transport,
        &mut |_| {},
    ));

    assert_eq!(msg.stop_reason, StopReason::Stop, "{:?}", msg.error_message);
    assert_eq!(msg.usage.input, 12);
    assert_eq!(msg.usage.output, 4);
    assert!(matches!(&msg.content[0], AssistantContent::Text(t) if t.text == "hello bedrock"));

    let recorded = transport.recorded();
    assert_eq!(recorded.len(), 1);
    assert!(recorded[0].headers.contains_key("authorization"));
    assert!(recorded[0].url.contains("/converse-stream"));
}
