//! Replays recorded TypeScript provider fixtures for Anthropic Messages, Pi Messages, and
//! Cloudflare AI Gateway (Anthropic).

use std::sync::{Arc, LazyLock, Mutex};

use ai_anthropic::anthropic::{self, AnthropicOptions};
use ai_anthropic::cloudflare::resolve_cloudflare_model;
use ai_anthropic::pi_messages::{self, PiMessagesOptions};
use ai_types::env::ProviderEnv;
use ai_types::http::{
    AbortSignal, Body, BoxFuture, HeaderMap, HttpRequest, HttpResponse, Transport,
};
use ai_types::options::{PayloadHook, SimpleStreamOptions, pi_user_agent};
use ai_types::types::{
    AssistantMessage, AssistantMessageEvent, EventSink, Model, TranscriptContext,
};
use ultron_json::{JsonDecode, JsonEncode, JsonMap, JsonValue, parse, stringify_exact};

static ANTHROPIC_FIXTURE: LazyLock<JsonValue> = LazyLock::new(|| {
    parse(include_str!("../../fixtures/anthropic-providers.json")).expect("anthropic fixture")
});
static PI_MESSAGES_FIXTURE: LazyLock<JsonValue> = LazyLock::new(|| {
    parse(include_str!("../../fixtures/pi-messages.json")).expect("pi-messages fixture")
});
static CLOUDFLARE_FIXTURE: LazyLock<JsonValue> = LazyLock::new(|| {
    parse(include_str!("../../fixtures/cloudflare-anthropic.json")).expect("cloudflare fixture")
});

const ANTHROPIC_STREAM: &[&str] = &[
    "anthropic/thinking-text-tool-history",
    "anthropic/split-bytes-crlf",
    "anthropic/redacted-length-long-cache",
    "anthropic/repair-control-chars",
];
const ANTHROPIC_REQUESTS: &[&str] = &[
    "anthropic/env-long-retention",
    "anthropic/oauth-claude-code",
    "anthropic/managed-effort-mid-convo",
    "anthropic/beta-header-configured-and-suppressed",
    "anthropic/beta-null-suppresses",
    "anthropic/copilot-and-header-auth",
    "anthropic/openrouter-session-affinity-header-auth",
    "anthropic/on-payload",
    "anthropic/fallback-model-and-transformations",
];
const ANTHROPIC_ERRORS: &[&str] = &[
    "anthropic/http-400",
    "anthropic/sse-error-event",
    "anthropic/ended-before-stop",
    "anthropic/refusal",
    "anthropic/unknown-stop-reason",
    "anthropic/sensitive-and-pause",
    "anthropic/missing-key",
    "anthropic/missing-key-simple-throws",
];
const ANTHROPIC_RETRY: &[&str] = &[
    "anthropic/retry-429-then-ok",
    "anthropic/retry-delay-too-long",
    "anthropic/no-retry-should-retry-false",
];
const ANTHROPIC_ABORT: &[&str] = &["anthropic/abort-after-first-delta"];
const ANTHROPIC_SIMPLE: &[&str] = &[
    "anthropic/simple-reasoning-budget",
    "anthropic/simple-adaptive-catalog-model",
    "anthropic/simple-no-reasoning",
];

const SCRATCH_KEYS: &[&str] = &[
    "index",
    "partialJson",
    "partialArgs",
    "customInput",
    "streamIndex",
    "redactedChunks",
];

struct Canned {
    network_error: bool,
    status: u16,
    headers: HeaderMap,
    chunks: Vec<Vec<u8>>,
}

struct FixtureBody(std::vec::IntoIter<Vec<u8>>);

impl Body for FixtureBody {
    fn next_chunk(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, String>> {
        let next = self.0.next();
        Box::pin(async move { Ok(next) })
    }
}

#[derive(Clone, Default)]
struct FixtureTransport {
    queue: Arc<Mutex<Vec<Canned>>>,
    requests: Arc<Mutex<Vec<HttpRequest>>>,
}

impl FixtureTransport {
    fn answering(responses: &JsonValue) -> Self {
        let transport = FixtureTransport::default();
        let items = responses
            .as_array()
            .expect("responses array")
            .iter()
            .map(canned)
            .collect();
        *transport.queue.lock().expect("queue lock") = items;
        transport
    }
}

impl Transport for FixtureTransport {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, String>> {
        self.requests.lock().expect("requests lock").push(request);
        let canned = {
            let mut queue = self.queue.lock().expect("queue lock");
            if queue.is_empty() {
                None
            } else {
                Some(queue.remove(0))
            }
        };
        Box::pin(async move {
            let canned = canned.ok_or("unexpected request")?;
            if canned.network_error {
                return Err("fetch failed".to_string());
            }
            Ok(HttpResponse {
                status: canned.status,
                headers: canned.headers,
                body: Box::new(FixtureBody(canned.chunks.into_iter())),
            })
        })
    }
}

fn canned(response: &JsonValue) -> Canned {
    let headers = match response.get("headers").and_then(JsonValue::as_object) {
        Some(headers) => headers
            .iter()
            .map(|(key, val)| {
                (
                    key.to_lowercase(),
                    val.as_str().expect("header str").to_string(),
                )
            })
            .collect(),
        None => {
            let mut defaults = HeaderMap::new();
            defaults.insert("content-type".to_string(), "text/event-stream".to_string());
            defaults
        }
    };
    let chunks = response
        .get("chunks")
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten()
        .map(|chunk| match chunk {
            JsonValue::String(text) => text.as_bytes().to_vec(),
            JsonValue::Array(bytes) => bytes
                .iter()
                .map(|byte| byte.as_u64().expect("byte u64") as u8)
                .collect(),
            other => panic!("bad chunk {other}"),
        })
        .collect();
    Canned {
        network_error: response.get("networkError") == Some(&JsonValue::Bool(true)),
        status: response
            .get("status")
            .and_then(JsonValue::as_u64)
            .unwrap_or(200) as u16,
        headers,
        chunks,
    }
}

fn strip_block_scratch(block: &mut JsonValue) {
    let Some(object) = block.as_object_mut() else {
        return;
    };
    for scratch in SCRATCH_KEYS {
        object.remove(scratch);
    }
}

fn strip_scratch(event: &mut JsonValue) {
    for key in ["partial", "message", "error"] {
        let Some(JsonValue::Array(content)) = event
            .get_mut(key)
            .and_then(|msg| msg.get_mut("content"))
        else {
            continue;
        };
        for block in content {
            strip_block_scratch(block);
        }
    }
}

fn pin_clock(message: &mut JsonValue, now: &JsonValue) {
    let Some(object) = message.as_object_mut() else {
        return;
    };
    object.insert("timestamp".into(), now.clone());
    let Some(JsonValue::Array(diagnostics)) = object.get_mut("diagnostics") else {
        return;
    };
    for diagnostic in diagnostics {
        if let Some(diag_obj) = diagnostic.as_object_mut() {
            diag_obj.insert("timestamp".into(), now.clone());
            if let Some(details) = diag_obj
                .get_mut("details")
                .and_then(JsonValue::as_object_mut)
                && details.contains_key("timestampMs")
            {
                details.insert("timestampMs".into(), now.clone());
            }
        }
    }
}

fn pin_event_clock(event: &mut JsonValue, now: &JsonValue) {
    for key in ["partial", "message", "error"] {
        if let Some(message) = event.get_mut(key) {
            pin_clock(message, now);
        }
    }
}

fn parse_env(options: &JsonValue) -> Option<ProviderEnv> {
    let raw = options.get("env")?;
    if raw.is_null() {
        return None;
    }
    ProviderEnv::from_json(raw).ok()
}

fn build_payload_hook(scenario: &JsonValue) -> Option<PayloadHook> {
    let patch = scenario
        .get("payloadPatch")
        .and_then(JsonValue::as_object)
        .cloned()?;
    Some(Arc::new(move |payload: &JsonValue, _: &Model| {
        let mut merged = payload.as_object().cloned().unwrap_or_default();
        for (key, value) in &patch {
            merged.insert(key.clone(), value.clone());
        }
        Some(JsonValue::Object(merged))
    }))
}

struct DispatchConfig<'a> {
    options: &'a JsonValue,
    simple: bool,
    signal: &'a AbortSignal,
    on_payload: Option<PayloadHook>,
}

async fn dispatch_stream(
    model: &Model,
    context: &TranscriptContext,
    config: DispatchConfig<'_>,
    transport: &dyn Transport,
    sink: &mut EventSink<'_>,
) -> Result<AssistantMessage, String> {
    if config.simple {
        let mut parsed = SimpleStreamOptions::from_json(config.options).expect("simple options");
        parsed.base.signal = Some(config.signal.clone());
        parsed.base.on_payload = config.on_payload;
        return match model.api.as_str() {
            "anthropic-messages" => {
                anthropic::stream_simple(model, context, &parsed, transport, sink).await
            }
            "pi-messages" => {
                Ok(pi_messages::stream_simple(model, context, &parsed, transport, sink).await)
            }
            other => panic!("unsupported api {other}"),
        };
    }

    match model.api.as_str() {
        "anthropic-messages" => {
            let mut parsed =
                AnthropicOptions::from_json(config.options).expect("anthropic options");
            parsed.base.signal = Some(config.signal.clone());
            parsed.base.on_payload = config.on_payload;
            Ok(anthropic::stream(model, context, &parsed, transport, sink).await)
        }
        "pi-messages" => {
            let mut parsed = PiMessagesOptions::from_json(config.options).expect("pi options");
            parsed.base.signal = Some(config.signal.clone());
            parsed.base.on_payload = config.on_payload;
            Ok(pi_messages::stream(model, context, &parsed, transport, sink).await)
        }
        other => panic!("unsupported api {other}"),
    }
}

struct Outcome {
    requests: Vec<JsonValue>,
    events: Vec<JsonValue>,
    result: JsonValue,
    thrown: JsonValue,
}

fn record_requests(transport: &FixtureTransport) -> Vec<JsonValue> {
    let user_agent = pi_user_agent();
    transport
        .requests
        .lock()
        .expect("requests lock")
        .iter()
        .map(|req| {
            let mut headers = JsonMap::new();
            for (key, val) in &req.headers {
                headers.insert(
                    key.clone(),
                    JsonValue::String(val.replace(&user_agent, "<pi-user-agent>")),
                );
            }
            let mut entry = JsonMap::new();
            entry.insert("url".into(), JsonValue::String(req.url.clone()));
            entry.insert("method".into(), JsonValue::String(req.method.clone()));
            entry.insert("headers".into(), JsonValue::Object(headers));
            entry.insert(
                "body".into(),
                parse(&req.body).expect("request body json"),
            );
            JsonValue::Object(entry)
        })
        .collect()
}

fn run(scenario: &JsonValue) -> Outcome {
    let simple = scenario.get("fn").and_then(JsonValue::as_str) == Some("streamSimple");
    let mut model = Model::from_json(scenario.get("model").expect("model")).expect("decode model");
    let options = scenario.get("options").expect("options");
    if scenario.get("wrapper").and_then(JsonValue::as_str) == Some("cloudflare") {
        let env = parse_env(options);
        model = resolve_cloudflare_model(&model, env.as_ref());
    }
    let context = TranscriptContext::from_json(scenario.get("context").expect("context"))
        .expect("decode context");
    let transport = FixtureTransport::answering(scenario.get("responses").expect("responses"));
    let signal = AbortSignal::new();
    let abort_on = scenario
        .get("abortOn")
        .filter(|val| !val.is_null())
        .map(|val| {
            (
                val.get("type").and_then(JsonValue::as_str).expect("type").to_string(),
                val.get("nth").and_then(JsonValue::as_u64).expect("nth"),
            )
        });
    let on_payload = build_payload_hook(scenario);

    let mut events = Vec::new();
    let mut seen = 0u64;
    let trigger = signal.clone();
    let mut sink = |event: &AssistantMessageEvent| {
        let value = event.to_json();
        if let Some((kind, nth)) = &abort_on
            && value.get("type").and_then(JsonValue::as_str) == Some(kind.as_str())
        {
            seen += 1;
            if seen == *nth {
                trigger.abort();
            }
        }
        events.push(value);
    };

    let config = DispatchConfig {
        options,
        simple,
        signal: &signal,
        on_payload,
    };
    let outcome = ultron_async::block_on(dispatch_stream(
        &model,
        &context,
        config,
        &transport,
        &mut sink,
    ));

    let requests = record_requests(&transport);
    let (result, thrown) = match outcome {
        Ok(message) => (message.to_json(), JsonValue::Null),
        Err(message) => (JsonValue::Null, JsonValue::String(message)),
    };
    Outcome {
        requests,
        events,
        result,
        thrown,
    }
}

fn pin_generated_ids(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    while cursor < bytes.len() {
        if bytes[cursor] == b'_'
            && cursor + 14 < bytes.len()
            && bytes[cursor + 1..cursor + 14]
                .iter()
                .all(u8::is_ascii_digit)
            && bytes[cursor + 14] == b'_'
        {
            out.push_str("_<now>_");
            cursor += 15;
            continue;
        }
        let ch = text[cursor..].chars().next().expect("utf8 char");
        out.push(ch);
        cursor += ch.len_utf8();
    }
    out
}

fn compact(value: &JsonValue) -> String {
    let normalized = ultron_json::normalize_numbers(value.clone());
    pin_generated_ids(&stringify_exact(&normalized))
}

fn values_equal(ordered: bool, expected: &JsonValue, actual: &JsonValue) -> bool {
    if ordered {
        compact(expected) == compact(actual)
    } else {
        let exp = parse(&compact(expected)).expect("reparse expected");
        let act = parse(&compact(actual)).expect("reparse actual");
        exp == act
    }
}

fn strip_pi_passthrough_fields(event: &mut JsonValue) {
    let Some(object) = event.as_object_mut() else {
        return;
    };
    object.remove("contentSignature");
    object.remove("redacted");
    if object.get("type").and_then(JsonValue::as_str) == Some("toolcall_start") {
        object.remove("id");
        object.remove("toolName");
    }
}

fn differences(fixture: &JsonValue, scenario: &JsonValue) -> Vec<String> {
    let name = scenario.get("name").and_then(JsonValue::as_str).expect("name");
    let now = fixture.get("now").expect("now").clone();
    let unordered_body = scenario.get("unorderedBody") == Some(&JsonValue::Bool(true));
    let rust = run(scenario);
    let mut diffs = Vec::new();

    let mut check = |what: &str, expected: &JsonValue, actual: &JsonValue| {
        let ordered = what.starts_with("request") && !(what.ends_with("body") && unordered_body);
        if !values_equal(ordered, expected, actual) {
            diffs.push(format!(
                "{name}: {what}\n  expected {}\n  actual   {}",
                compact(expected),
                compact(actual)
            ));
        }
    };

    let expected_requests = scenario
        .get("requests")
        .and_then(JsonValue::as_array)
        .expect("requests");
    check(
        "request count",
        &JsonValue::from(expected_requests.len()),
        &JsonValue::from(rust.requests.len()),
    );
    for (idx, (expected, actual)) in expected_requests.iter().zip(&rust.requests).enumerate() {
        for part in ["url", "method", "headers", "body"] {
            check(
                &format!("request {idx} {part}"),
                expected.get(part).expect("expected part"),
                actual.get(part).expect("actual part"),
            );
        }
    }

    let expected_events = scenario
        .get("events")
        .and_then(JsonValue::as_array)
        .expect("events");
    let expected_types: Vec<JsonValue> = expected_events
        .iter()
        .map(|ev| ev.get("type").cloned().unwrap_or(JsonValue::Null))
        .collect();
    let actual_types: Vec<JsonValue> = rust
        .events
        .iter()
        .map(|ev| ev.get("type").cloned().unwrap_or(JsonValue::Null))
        .collect();
    check(
        "event types",
        &JsonValue::Array(expected_types),
        &JsonValue::Array(actual_types),
    );

    for (idx, (expected, actual)) in expected_events.iter().zip(&rust.events).enumerate() {
        let mut expected = expected.clone();
        strip_scratch(&mut expected);
        if unordered_body {
            strip_pi_passthrough_fields(&mut expected);
        }
        let mut actual = actual.clone();
        pin_event_clock(&mut actual, &now);
        check(&format!("event {idx}"), &expected, &actual);
    }

    let mut result = rust.result;
    if !result.is_null() {
        pin_clock(&mut result, &now);
    }
    check("result", scenario.get("result").expect("result"), &result);
    check(
        "thrown",
        scenario.get("thrown").expect("thrown"),
        &rust.thrown,
    );
    diffs
}

fn assert_no_differences(failures: Vec<String>) {
    assert!(
        failures.is_empty(),
        "{} differences:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

fn replay_all(fixture: &JsonValue) {
    let scenarios = fixture
        .get("scenarios")
        .and_then(JsonValue::as_array)
        .expect("scenarios");
    let failures = scenarios
        .iter()
        .flat_map(|scenario| differences(fixture, scenario))
        .collect();
    assert_no_differences(failures);
}

fn replay(fixture: &JsonValue, names: &[&str]) {
    let scenarios = fixture
        .get("scenarios")
        .and_then(JsonValue::as_array)
        .expect("scenarios");
    let failures = names
        .iter()
        .flat_map(|name| {
            let scenario = scenarios
                .iter()
                .find(|entry| entry.get("name").and_then(JsonValue::as_str) == Some(*name))
                .unwrap_or_else(|| panic!("no scenario {name}"));
            differences(fixture, scenario)
        })
        .collect();
    assert_no_differences(failures);
}

#[test]
fn anthropic_streams_thinking_and_tools() {
    replay(&ANTHROPIC_FIXTURE, ANTHROPIC_STREAM);
}

#[test]
fn anthropic_builds_requests() {
    replay(&ANTHROPIC_FIXTURE, ANTHROPIC_REQUESTS);
}

#[test]
fn anthropic_errors_and_stop_reasons() {
    replay(&ANTHROPIC_FIXTURE, ANTHROPIC_ERRORS);
}

#[test]
fn anthropic_retries_like_upstream() {
    replay(&ANTHROPIC_FIXTURE, ANTHROPIC_RETRY);
}

#[test]
fn anthropic_abort_mid_stream() {
    replay(&ANTHROPIC_FIXTURE, ANTHROPIC_ABORT);
}

#[test]
fn anthropic_simple_options() {
    replay(&ANTHROPIC_FIXTURE, ANTHROPIC_SIMPLE);
}

#[test]
fn anthropic_all_scenarios_covered() {
    let groups = [
        ANTHROPIC_STREAM,
        ANTHROPIC_REQUESTS,
        ANTHROPIC_ERRORS,
        ANTHROPIC_RETRY,
        ANTHROPIC_ABORT,
        ANTHROPIC_SIMPLE,
    ];
    let covered: Vec<&str> = groups.iter().flat_map(|group| group.iter().copied()).collect();
    let scenarios = ANTHROPIC_FIXTURE
        .get("scenarios")
        .and_then(JsonValue::as_array)
        .expect("scenarios");
    let missing: Vec<&str> = scenarios
        .iter()
        .filter_map(|entry| entry.get("name").and_then(JsonValue::as_str))
        .filter(|name| !covered.contains(name))
        .collect();
    assert_eq!(missing, Vec::<&str>::new());
}

#[test]
fn pi_messages_replays_all_scenarios() {
    replay_all(&PI_MESSAGES_FIXTURE);
}

#[test]
fn cloudflare_anthropic_gateway_replays() {
    replay_all(&CLOUDFLARE_FIXTURE);
}
