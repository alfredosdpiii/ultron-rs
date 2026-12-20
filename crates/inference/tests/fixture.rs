//! Replays `fixtures/infer.json` against `Inference` + `Kernel` (`runtime.py`) and
//! `jsonschema` contract validation tables.

use crate::common;

use common::{Scripted, TempDir, json_obj, model, runtime_path};
use inference::{Inference, contract_errors};
use kernel::{EchoHandler, Kernel, KernelOptions};
use std::path::Path;
use std::sync::Arc;
use ultron_json::{JsonEncode, JsonValue};

fn fixture() -> JsonValue {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/infer.json");
    ultron_json::parse(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn text_of(content: &JsonValue) -> JsonValue {
    match content {
        JsonValue::Array(parts) => JsonValue::String(
            parts
                .iter()
                .filter_map(|part| part.get("text").and_then(JsonValue::as_str))
                .collect::<Vec<_>>()
                .join(""),
        ),
        JsonValue::Null => JsonValue::String(String::new()),
        other => other.clone(),
    }
}

fn call_of(body: &JsonValue) -> JsonValue {
    let messages = body.get("messages").and_then(JsonValue::as_array).unwrap();
    let rest: Vec<JsonValue> = messages[1..]
        .iter()
        .map(|msg| {
            let role = msg.get("role").cloned().unwrap_or(JsonValue::Null);
            let content = msg.get("content").map_or(JsonValue::Null, text_of);
            json_obj([("role", role), ("content", content)])
        })
        .collect();

    let max_tokens = body
        .get("max_completion_tokens")
        .or_else(|| body.get("max_tokens"))
        .cloned()
        .unwrap_or(JsonValue::Null);
    let system = messages[0].get("content").map_or(JsonValue::Null, text_of);

    json_obj([
        ("system", system),
        ("messages", JsonValue::Array(rest)),
        ("max_tokens", max_tokens),
    ])
}

fn normalize(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(pos) = rest.find("frame-") {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos + 6..];
        let id_len = tail
            .bytes()
            .take(36)
            .filter(|byte| byte.is_ascii_hexdigit() || *byte == b'-')
            .count();
        if id_len == 36 {
            out.push_str("frame-ID");
            rest = &tail[36..];
        } else {
            out.push_str("frame-");
            rest = tail;
        }
    }
    out + rest
}

fn run_cell(cell: &JsonValue, recorded_model: &JsonValue) -> (JsonValue, Vec<JsonValue>) {
    let dir = TempDir::new("fixture-infer");
    let cwd = dir.path().canonicalize().unwrap();
    let transport = Arc::new(Scripted::default());
    *transport.replies.lock().unwrap() = cell
        .get("replies")
        .and_then(JsonValue::as_array)
        .unwrap()
        .clone();

    let handler = Inference::new(
        Arc::new(EchoHandler),
        model(recorded_model),
        Some("test-key".into()),
        transport.clone(),
        cwd.join("context"),
    );

    let mut options = KernelOptions::new(&cwd, runtime_path());
    options
        .env
        .push((kernel::env::RLM_SPILL_DIR_ENV.into(), String::new()));
    options
        .env
        .push(("ULTRON_TMPDIR".into(), cwd.to_string_lossy().into_owned()));

    let kernel = Kernel::new(options, Arc::new(handler)).unwrap();
    let code = cell.get("code").and_then(JsonValue::as_str).unwrap();
    let result = kernel.execute(code, None, None).unwrap();
    kernel.shutdown();

    let error = result
        .error
        .map(|err| JsonValue::from(format!("{}: {}", err.ename, err.evalue)))
        .unwrap_or(JsonValue::Null);
    let ok = json_obj([
        ("status", result.status.to_json()),
        ("stdout", JsonValue::from(result.stdout)),
        ("result", JsonValue::from(result.result.unwrap_or_default())),
        ("error", error),
    ]);
    let ok = ultron_json::parse(&normalize(&ok.to_string())).unwrap();

    assert!(
        transport.replies.lock().unwrap().is_empty(),
        "replies left over: {code}"
    );
    let calls = transport.bodies.lock().unwrap().iter().map(call_of).collect();
    (ok, calls)
}

fn on_the_wire(call: &JsonValue) -> JsonValue {
    let mut call = call.clone();
    if let Some(messages) = call.get_mut("messages").and_then(JsonValue::as_array_mut) {
        messages.retain(|msg| {
            !(msg.get("role").and_then(JsonValue::as_str) == Some("assistant")
                && msg.get("content").and_then(JsonValue::as_str) == Some(""))
        });
    }
    call
}

#[test]
fn infer_cells_match_typescript() {
    let data = fixture();
    let recorded_model = data.get("model").unwrap();
    for cell in data.get("cells").and_then(JsonValue::as_array).unwrap() {
        let code = cell.get("code").and_then(JsonValue::as_str).unwrap();
        let (ok, calls) = run_cell(cell, recorded_model);
        assert_eq!(&ok, cell.get("ok").unwrap(), "cell result: {code}");
        let expected: Vec<JsonValue> = cell
            .get("calls")
            .and_then(JsonValue::as_array)
            .unwrap()
            .iter()
            .map(on_the_wire)
            .collect();
        assert_eq!(calls, expected, "provider requests: {code}");
    }
}

#[test]
fn contract_errors_match_typebox() {
    let data = fixture();
    for case in data.get("checks").and_then(JsonValue::as_array).unwrap() {
        let errors = contract_errors(case.get("schema").unwrap(), case.get("value").unwrap());
        let expected_ok = case.get("ok").and_then(JsonValue::as_bool).unwrap();
        assert_eq!(errors.is_empty(), expected_ok, "{case}");
        let actual = JsonValue::Array(errors.into_iter().map(JsonValue::from).collect());
        assert_eq!(&actual, case.get("errors").unwrap(), "{case}");
    }
}

#[test]
fn contract_schema_validation_matches_ts() {
    let data = fixture();
    for case in data.get("schemas").and_then(JsonValue::as_array).unwrap() {
        let result = jsonschema::validate_json_schema(case.get("schema").unwrap(), "$.contract");
        match case.get("error").and_then(JsonValue::as_str) {
            Some(error) => assert_eq!(result, Err(error.to_string()), "{case}"),
            None => assert_eq!(result, Ok(()), "{case}"),
        }
    }
}
