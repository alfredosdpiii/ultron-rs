//! pi-messages events and stop reasons a newer backend may send: unknown event types are
//! skipped, and an unknown `reason` preserves the outcome (`done` -> `Stop`, `error` -> `Error`).

use ai_anthropic::pi_messages;
use ai_types::http::{Body, BoxFuture, HeaderMap, HttpRequest, HttpResponse, Transport};
use ai_types::options::SimpleStreamOptions;
use ai_types::types::{
    AssistantContent, AssistantMessage, AssistantMessageEvent, Model, StopReason,
    TranscriptContext,
};
use ultron_json::{JsonDecode, parse};

struct OnceBody(Option<Vec<u8>>);

impl Body for OnceBody {
    fn next_chunk(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, String>> {
        let next = self.0.take();
        Box::pin(async move { Ok(next) })
    }
}

struct Canned(String);

impl Transport for Canned {
    fn send(&self, _request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, String>> {
        let body = self.0.clone().into_bytes();
        Box::pin(async move {
            let mut headers = HeaderMap::new();
            headers.insert("content-type".into(), "text/event-stream".into());
            Ok(HttpResponse {
                status: 200,
                headers,
                body: Box::new(OnceBody(Some(body))),
            })
        })
    }
}

const MODEL_JSON: &str = concat!(
    r#"{"id":"deep","name":"Deep","api":"pi-messages","provider":"gw","#,
    r#""baseUrl":"http://127.0.0.1:9/gw","reasoning":false,"input":["text"],"#,
    r#""cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0},"#,
    r#""contextWindow":1000,"maxTokens":100}"#
);

const CONTEXT_JSON: &str = r#"{"messages":[{"role":"user","content":"hi","timestamp":1}]}"#;

const USAGE: &str = concat!(
    r#"{"input":1,"output":1,"cacheRead":0,"cacheWrite":0,"totalTokens":2,"#,
    r#""cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0}}"#
);

fn run(events: &[String]) -> AssistantMessage {
    let model = Model::from_json(&parse(MODEL_JSON).expect("model json")).expect("model");
    let context =
        TranscriptContext::from_json(&parse(CONTEXT_JSON).expect("ctx json")).expect("context");
    let body: String = events
        .iter()
        .map(|entry| format!("data: {entry}\n\n"))
        .collect();
    let mut options = SimpleStreamOptions::default();
    options.base.api_key = Some("k".into());
    let mut sink = |_: &AssistantMessageEvent| {};
    ultron_async::block_on(pi_messages::stream_simple(
        &model,
        &context,
        &options,
        &Canned(body),
        &mut sink,
    ))
}

#[test]
fn pi_unknown_event_and_reason_finish() {
    let done = format!(
        r#"{{"type":"done","reason":"refusal","usage":{USAGE},"responseId":"r1"}}"#
    );
    let events = vec![
        r#"{"type":"start"}"#.to_string(),
        r#"{"type":"text_start","contentIndex":0}"#.to_string(),
        r#"{"type":"reasoning_summary_v9","contentIndex":0,"summary":"x"}"#.to_string(),
        r#"{"type":"text_delta","contentIndex":0,"delta":"hello"}"#.to_string(),
        r#"{"type":"text_end","contentIndex":0,"content":"hello"}"#.to_string(),
        done,
    ];
    let message = run(&events);
    assert_eq!(
        message.stop_reason,
        StopReason::Stop,
        "{:?}",
        message.error_message
    );
    assert_eq!(message.error_message, None);
    assert_eq!(message.response_id.as_deref(), Some("r1"));
    assert!(matches!(
        &message.content[..],
        [AssistantContent::Text(block)] if block.text == "hello"
    ));
}

#[test]
fn pi_error_with_unknown_reason_errors() {
    let err = format!(
        r#"{{"type":"error","reason":"quota_exhausted","usage":{USAGE},"errorMessage":"out of quota"}}"#
    );
    let events = vec![r#"{"type":"start"}"#.to_string(), err];
    let message = run(&events);
    assert_eq!(message.stop_reason, StopReason::Error);
    assert_eq!(message.error_message.as_deref(), Some("out of quota"));
}
