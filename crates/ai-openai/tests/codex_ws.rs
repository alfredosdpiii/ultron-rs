//! Codex WebSocket session cache, continuation delta, fallback, and live loopback RFC 6455
//! handshake tests.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use ::websocket::{Message as WireMessage, MessageDecoder, accept_key, encode_message};
use ai_openai::openai_codex_responses::{self as codex, OpenAICodexResponsesOptions};
use ai_openai::websocket::{self, WebSocketConnection, WsEvent};
use ai_types::http::{Body, BoxFuture, HeaderMap, HttpRequest, HttpResponse, Transport};
use ai_types::options::StreamOptions;
use ai_types::types::{
    AssistantMessage, AssistantMessageEvent, Message, Model, ModelCost, StopReason,
    TranscriptContext, UserMessage, UserMessageContent,
};
use ultron_async::block_on;
use ultron_encoding::encode_url;
use ultron_http::codec;
use ultron_json::{JsonMap, JsonValue, from_json_str, json_object, stringify_exact};

fn build_ws_events(id: &str, text: &str) -> Vec<JsonValue> {
    let msg_start = json_object! {
        "type" => "message",
        "id" => "m",
        "role" => "assistant",
        "content" => JsonValue::Array(Vec::new()),
    };

    let part = json_object! {
        "type" => "output_text",
        "text" => text,
        "annotations" => JsonValue::Array(Vec::new()),
    };
    let msg_done = json_object! {
        "type" => "message",
        "id" => "m",
        "role" => "assistant",
        "status" => "completed",
        "content" => JsonValue::Array(vec![part]),
    };

    let response = json_object! {
        "id" => id,
        "status" => "completed",
        "output" => JsonValue::Array(Vec::new()),
    };

    vec![
        json_object! { "type" => "response.output_item.added", "output_index" => 0, "item" => msg_start },
        json_object! { "type" => "response.output_text.delta", "output_index" => 0, "delta" => text },
        json_object! { "type" => "response.output_item.done", "output_index" => 0, "item" => msg_done },
        json_object! { "type" => "response.completed", "response" => response },
    ]
}

struct MemorySocket {
    sent: Arc<Mutex<Vec<JsonValue>>>,
    queued: VecDeque<WsEvent>,
    open: bool,
    responses: u32,
}

impl WebSocketConnection for MemorySocket {
    fn send_text<'a>(&'a mut self, text: &'a str) -> BoxFuture<'a, ()> {
        let parsed: JsonValue = from_json_str(text).expect("valid request json");
        self.sent.lock().expect("sent lock").push(parsed);
        self.responses += 1;
        let id = format!("resp_{}", self.responses);
        for event in build_ws_events(&id, "ok") {
            self.queued.push_back(WsEvent::Text(stringify_exact(&event)));
        }
        Box::pin(async {})
    }

    fn next_event(&mut self) -> BoxFuture<'_, WsEvent> {
        let event = self.queued.pop_front().unwrap_or(WsEvent::Closed {
            code: 1006,
            reason: String::new(),
            was_clean: false,
        });
        Box::pin(async move { event })
    }

    fn close<'a>(&'a mut self, _code: u16, _reason: &'a str) -> BoxFuture<'a, ()> {
        self.open = false;
        Box::pin(async {})
    }

    fn is_open(&mut self) -> BoxFuture<'_, bool> {
        let open = self.open;
        Box::pin(async move { open })
    }
}

struct WsMockTransport {
    sockets: Mutex<Vec<Arc<Mutex<Vec<JsonValue>>>>>,
    fail_ws: bool,
    sse_fallback_body: Option<String>,
}

struct OnceBody(Option<Vec<u8>>);

impl Body for OnceBody {
    fn next_chunk(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, String>> {
        let bytes = self.0.take();
        Box::pin(async move { Ok(bytes) })
    }
}

impl Transport for WsMockTransport {
    fn send(&self, _request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, String>> {
        let body = self.sse_fallback_body.clone();
        Box::pin(async move {
            let text = body.ok_or_else(|| "unexpected SSE".to_string())?;
            Ok(HttpResponse {
                status: 200,
                headers: HeaderMap::new(),
                body: Box::new(OnceBody(Some(text.into_bytes()))),
            })
        })
    }

    fn websocket_available(&self) -> bool {
        true
    }

    fn websocket(
        &self,
        _url: String,
        _headers: HeaderMap,
    ) -> BoxFuture<'_, Result<Box<dyn WebSocketConnection>, String>> {
        if self.fail_ws {
            return Box::pin(async { Err("WebSocket error".to_string()) });
        }
        let sent = Arc::new(Mutex::new(Vec::new()));
        self.sockets
            .lock()
            .expect("sockets lock")
            .push(Arc::clone(&sent));
        Box::pin(async move {
            let socket: Box<dyn WebSocketConnection> = Box::new(MemorySocket {
                sent,
                queued: VecDeque::new(),
                open: true,
                responses: 0,
            });
            Ok(socket)
        })
    }
}

fn codex_model() -> Model {
    Model {
        id: "gpt-5.5".into(),
        name: "gpt-5.5".into(),
        api: "openai-codex-responses".into(),
        provider: "openai-codex".into(),
        base_url: "http://127.0.0.1:9/backend-api".into(),
        reasoning: false,
        thinking_level_map: None,
        input: vec!["text".into()],
        input_limits: None,
        cost: ModelCost::default(),
        prompt_cache: None,
        context_window: 1000,
        max_tokens: 100,
        sampling_params: None,
        headers: None,
        compat: None,
        request: None,
        extra: JsonMap::new(),
    }
}

fn codex_jwt(account: &str) -> String {
    let header = encode_url(b"{\"alg\":\"none\"}");
    let body = format!(
        "{{\"https://api.openai.com/auth\":{{\"chatgpt_account_id\":\"{account}\"}}}}"
    );
    format!("{header}.{}.sig", encode_url(body.as_bytes()))
}

fn user_message(text: &str, timestamp: i64) -> Message {
    Message::User(UserMessage {
        content: UserMessageContent::Text(text.into()),
        timestamp,
    })
}

fn run_turn(
    model: &Model,
    messages: Vec<Message>,
    options: &OpenAICodexResponsesOptions,
    transport: &dyn Transport,
) -> AssistantMessage {
    let ctx = TranscriptContext { messages };
    block_on(async {
        let mut sink = |_: &AssistantMessageEvent| {};
        codex::stream(model, &ctx, options, transport, &mut sink).await
    })
}

fn clear_session(session: &str) {
    codex::reset_ws_debug_stats(Some(session));
    codex::close_ws_sessions(Some(session));
}

#[test]
fn codex_ws_reuses_and_sends_delta() {
    let session = "ws-reuse-session";
    clear_session(session);

    let model = codex_model();
    let transport = WsMockTransport {
        sockets: Mutex::new(Vec::new()),
        fail_ws: false,
        sse_fallback_body: None,
    };
    let options = OpenAICodexResponsesOptions {
        base: StreamOptions {
            api_key: Some(codex_jwt("acct_ws")),
            session_id: Some(session.into()),
            transport: Some("websocket-cached".into()),
            ..Default::default()
        },
        ..Default::default()
    };

    let first = run_turn(&model, vec![user_message("turn 1", 1)], &options, &transport);
    assert_eq!(first.stop_reason, StopReason::Stop);

    let second = run_turn(
        &model,
        vec![
            user_message("turn 1", 1),
            Message::Assistant(first),
            user_message("turn 2", 3),
        ],
        &options,
        &transport,
    );
    assert_eq!(second.stop_reason, StopReason::Stop);

    let stats = codex::ws_debug_stats(session).expect("stats");
    assert_eq!(stats.connections_created, 1);
    assert_eq!(stats.connections_reused, 1);
    assert_eq!(stats.delta_requests, 1);
    assert_eq!(stats.last_previous_response_id.as_deref(), Some("resp_1"));

    codex::advance_ws_clock(60 * 60 * 1000);
    let third = run_turn(&model, vec![user_message("turn 1", 1)], &options, &transport);
    assert_eq!(third.stop_reason, StopReason::Stop);
    let expired = codex::ws_debug_stats(session).expect("stats");
    assert_eq!(expired.connections_created, 2);

    codex::close_ws_sessions(Some(session));
}

#[test]
fn codex_ws_falls_back_to_sse() {
    let session = "ws-fallback-session";
    clear_session(session);

    let mut sse = String::new();
    for event in build_ws_events("sse_1", "fallback") {
        sse.push_str("data: ");
        sse.push_str(&stringify_exact(&event));
        sse.push_str("\n\n");
    }
    let transport = WsMockTransport {
        sockets: Mutex::new(Vec::new()),
        fail_ws: true,
        sse_fallback_body: Some(sse),
    };
    let options = OpenAICodexResponsesOptions {
        base: StreamOptions {
            api_key: Some(codex_jwt("acct_fb")),
            session_id: Some(session.into()),
            transport: Some("auto".into()),
            ..Default::default()
        },
        ..Default::default()
    };

    let msg = run_turn(
        &codex_model(),
        vec![user_message("hello", 1)],
        &options,
        &transport,
    );

    assert_eq!(msg.stop_reason, StopReason::Stop);
    assert!(msg.diagnostics.as_ref().is_some_and(|list| !list.is_empty()));
    let stats = codex::ws_debug_stats(session).expect("stats");
    assert_eq!(stats.websocket_failures, 1);
    assert_eq!(stats.sse_fallbacks, 1);
    assert_eq!(stats.websocket_fallback_active, Some(true));
}

fn run_loopback_ws_server(listener: TcpListener) {
    let (mut stream, _) = listener.accept().expect("accept");
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head = loop {
        if let Some((head, _)) = codec::take_header_block(&buf) {
            break head.to_vec();
        }
        let read = stream.read(&mut chunk).expect("read handshake");
        buf.extend_from_slice(&chunk[..read]);
    };
    let head_text = String::from_utf8_lossy(&head);
    let key = head_text
        .lines()
        .find_map(|line| {
            let (name, val) = line.split_once(':')?;
            name.eq_ignore_ascii_case("sec-websocket-key")
                .then(|| val.trim().to_string())
        })
        .expect("sec-websocket-key header");
    let accept = accept_key(&key);
    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
         Connection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    stream.write_all(response.as_bytes()).expect("write 101");
    stream.flush().expect("flush 101");

    let mut decoder = MessageDecoder::server(1024 * 1024);
    let mut received_text = None;
    while received_text.is_none() {
        let read = stream.read(&mut chunk).expect("read frame");
        for message in decoder.push(&chunk[..read]).expect("decode frame") {
            if let WireMessage::Text(text) = message {
                received_text = Some(text);
            }
        }
    }
    let echo = format!("echo:{}", received_text.unwrap_or_default());
    let frame = encode_message(&WireMessage::Text(echo), None);
    stream.write_all(&frame).expect("write echo");
    let close = encode_message(&WireMessage::Close(Some(1000), "bye".into()), None);
    stream.write_all(&close).expect("write close");
    stream.flush().expect("flush");
}

#[test]
fn ws_client_loopback_handshake() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let server = std::thread::spawn(move || run_loopback_ws_server(listener));

    let url = format!("ws://{addr}/v1/responses");
    let mut headers = HeaderMap::new();
    headers.insert("authorization".into(), "Bearer test".into());

    let (msg, closed) = block_on(async {
        let mut conn = websocket::connect(&url, &headers)
            .await
            .expect("connect loopback");
        assert!(conn.is_open().await);
        conn.send_text("ping-hello").await;
        let first = conn.next_event().await;
        let second = conn.next_event().await;
        (first, second)
    });

    server.join().expect("server thread");
    assert_eq!(msg, WsEvent::Text("echo:ping-hello".into()));
    assert_eq!(
        closed,
        WsEvent::Closed {
            code: 1000,
            reason: "bye".into(),
            was_clean: true,
        }
    );
}
