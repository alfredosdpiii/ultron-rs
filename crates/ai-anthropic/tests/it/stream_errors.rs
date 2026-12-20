//! Replays Anthropic scenarios from `stream-errors.json` over a real local HTTP server using
//! `ReqwestTransport`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use ai_anthropic::anthropic::{self, AnthropicOptions};
use ai_types::http::{AbortSignal, ReqwestTransport};
use ai_types::types::{AssistantMessage, AssistantMessageEvent, Model, TranscriptContext};
use ultron_json::{JsonDecode, JsonEncode, JsonMap, JsonValue, parse};

const FIXTURE: &str = include_str!("../../fixtures/anthropic-stream-errors.json");

fn read_content_length(reader: &mut BufReader<TcpStream>) -> Option<usize> {
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return None;
    }

    let mut length = 0usize;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
            break;
        }
        let Some((key, val)) = header.split_once(':') else {
            continue;
        };
        if key.eq_ignore_ascii_case("content-length") {
            length = val.trim().parse().unwrap_or(0);
        }
    }
    Some(length)
}

fn format_response_head(canned: &JsonValue, body_len: usize) -> String {
    let status = canned
        .get("status")
        .and_then(JsonValue::as_u64)
        .expect("status");
    let mut head = format!("HTTP/1.1 {status} X\r\n");

    if let Some(headers) = canned.get("headers").and_then(JsonValue::as_object) {
        for (name, value) in headers {
            let val_str = value.as_str().expect("header value");
            head.push_str(&format!("{name}: {val_str}\r\n"));
        }
    }
    head.push_str(&format!(
        "content-length: {body_len}\r\nconnection: close\r\n\r\n"
    ));
    head
}

fn serve_connection(mut stream: TcpStream, canned: &JsonValue) {
    let cloned = stream.try_clone().expect("clone tcp");
    let mut reader = BufReader::new(cloned);
    let Some(length) = read_content_length(&mut reader) else {
        return;
    };

    let mut body = vec![0; length];
    let _ = reader.read_exact(&mut body);

    let text = canned.get("body").and_then(JsonValue::as_str).expect("body");
    let head = format_response_head(canned, text.len());
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(text.as_bytes());
}

fn serve(responses: Vec<JsonValue>) -> (String, Arc<Mutex<usize>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind local server");
    let port = listener.local_addr().expect("local addr").port();
    let base = format!("http://127.0.0.1:{port}");
    let served = Arc::new(Mutex::new(0));
    let count = served.clone();

    std::thread::spawn(move || {
        let mut iter = responses.into_iter();
        for incoming in listener.incoming() {
            let Ok(stream) = incoming else {
                return;
            };
            let Some(canned) = iter.next() else {
                return;
            };
            *count.lock().expect("count lock") += 1;
            serve_connection(stream, &canned);
        }
    });

    (base, served)
}

fn rewrite_base_url(model_val: &mut JsonValue, base: &str) {
    let Some(object) = model_val.as_object_mut() else {
        return;
    };
    let raw_url = object
        .get("baseUrl")
        .and_then(JsonValue::as_str)
        .expect("baseUrl");
    let replaced = raw_url.replace("{base}", base);
    object.insert("baseUrl".into(), JsonValue::String(replaced));
}

fn run(scenario: &JsonValue) -> (AssistantMessage, usize) {
    let responses = scenario
        .get("responses")
        .and_then(JsonValue::as_array)
        .expect("responses")
        .clone();
    let (base, served) = serve(responses);

    let mut model_val = scenario.get("model").expect("model").clone();
    rewrite_base_url(&mut model_val, &base);
    let model = Model::from_json(&model_val).expect("decode model");

    let context_val = scenario.get("context").expect("context");
    let context = TranscriptContext::from_json(context_val).expect("decode context");

    let options_val = scenario.get("options").expect("options");
    let mut options = AnthropicOptions::from_json(options_val).expect("options");
    options.base.signal = Some(AbortSignal::new());

    let transport = ReqwestTransport::for_env(&|_| None, None);
    let mut sink = |_: &AssistantMessageEvent| {};

    let message = ultron_async::block_on(anthropic::stream(
        &model,
        &context,
        &options,
        &transport,
        &mut sink,
    ));
    let count = *served.lock().expect("served lock");
    (message, count)
}

fn outcome_json(message: &AssistantMessage) -> JsonValue {
    let mut got_map = JsonMap::new();
    got_map.insert("stopReason".into(), message.stop_reason.to_json());
    let err_val = message
        .error_message
        .clone()
        .map_or(JsonValue::Null, JsonValue::String);
    got_map.insert("errorMessage".into(), err_val);
    JsonValue::Object(got_map)
}

#[test]
fn anthropic_stream_errors_over_http() {
    let fixture = parse(FIXTURE).expect("fixture json");
    let scenarios = fixture
        .get("scenarios")
        .and_then(JsonValue::as_array)
        .expect("scenarios");

    let mut mismatches = Vec::new();
    for scenario in scenarios {
        let name = scenario.get("name").and_then(JsonValue::as_str).expect("name");
        assert!(
            scenario.get("thrown").is_some_and(JsonValue::is_null),
            "{name}"
        );

        let (message, served) = run(scenario);
        let got = outcome_json(&message);

        let total = scenario
            .get("responses")
            .and_then(JsonValue::as_array)
            .expect("responses")
            .len();
        let unanswered = scenario
            .get("unanswered")
            .and_then(JsonValue::as_u64)
            .expect("unanswered") as usize;
        let expected_served = total - unanswered;
        let expected_result = scenario.get("result").expect("result");

        if &got != expected_result || served != expected_served {
            let msg = format!(
                "{name}: got {got} ({served} reqs), expected {expected_result} ({expected_served})"
            );
            mismatches.push(msg);
        }
    }

    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    assert_eq!(scenarios.len(), 6);
}
