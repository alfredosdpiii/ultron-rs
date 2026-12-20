//! Replays `fixtures/map.json` against `Frames` + `Kernel` (`runtime.py`), plus concurrency,
//! env model routing, frame thinking defaults, and deadline enforcement tests.

use crate::common;

use common::{Scripted, TempDir, json_arr, json_obj, model, runtime_path};
use inference::{Frames, INFERENCE_PROMPT, Inference, ModelSettings};
use kernel::{EchoHandler, HostHandler, Kernel, KernelOptions, Signal};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use ultron_json::{JsonEncode, JsonValue};

fn fixture() -> JsonValue {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/map.json");
    ultron_json::parse(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn text_of(content: &JsonValue) -> JsonValue {
    match content {
        JsonValue::Array(parts) => JsonValue::String(
            parts
                .iter()
                .filter_map(|part| part.get("text").and_then(JsonValue::as_str))
                .collect(),
        ),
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
    let system = messages[0].get("content").map_or(JsonValue::Null, text_of);
    let max_tokens = body
        .get("max_completion_tokens")
        .cloned()
        .unwrap_or(JsonValue::Null);
    json_obj([
        ("system", system),
        ("messages", JsonValue::Array(rest)),
        ("max_tokens", max_tokens),
    ])
}

fn normalize(text: &str) -> String {
    normalize_ids(&normalize_ids(text, "frame-"), "budget-")
}

fn normalize_ids(text: &str, prefix: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(pos) = rest.find(prefix) {
        out.push_str(&rest[..pos + prefix.len()]);
        rest = &rest[pos + prefix.len()..];
        let id_len = rest
            .bytes()
            .take(36)
            .filter(|byte| byte.is_ascii_hexdigit() || *byte == b'-')
            .count();
        if id_len == 36 {
            out.push_str("ID");
            rest = &rest[36..];
        }
    }
    out + rest
}

fn settings_of(cell: &JsonValue) -> ModelSettings {
    let text = |val: Option<&JsonValue>| val.and_then(JsonValue::as_str).map(str::to_string);
    let settings = cell.get("settings");
    let rlm = settings.and_then(|val| val.get("rlm"));
    ModelSettings {
        frame_model: text(rlm.and_then(|val| val.get("frameModel"))),
        frame_thinking: text(rlm.and_then(|val| val.get("frameThinking"))),
        child_model: text(rlm.and_then(|val| val.get("childModel"))),
        review_model: text(settings.and_then(|val| val.get("reviewModel"))),
        map_tokens: Some(500_000),
    }
}

fn run_cell(cell: &JsonValue, recorded_model: &JsonValue) -> (JsonValue, Vec<JsonValue>) {
    let dir = TempDir::new("fixture-map");
    let cwd = dir.path().canonicalize().unwrap();
    let transport = Arc::new(Scripted::default());
    *transport.replies.lock().unwrap() = cell
        .get("replies")
        .and_then(JsonValue::as_array)
        .unwrap()
        .iter()
        .filter(|reply| reply.get("fail").is_none())
        .cloned()
        .collect();

    let key = cell.get("noKey").is_none().then(|| "test-key".to_string());
    let inference = Inference::new(
        Arc::new(EchoHandler),
        model(recorded_model),
        key,
        transport.clone(),
        cwd.join("context"),
    );

    let env: HashMap<String, String> = cell
        .get("env")
        .and_then(JsonValue::as_object)
        .map_or_default(|map| {
            map.iter()
                .map(|(key, val)| (key.clone(), val.as_str().unwrap().to_string()))
                .collect()
        });
    let settings = settings_of(cell);
    let handler = Frames::new(inference, env, move || settings.clone());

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

fn is_prefix_cell(cell: &JsonValue) -> bool {
    let code = cell.get("code").and_then(JsonValue::as_str).unwrap();
    code.contains("prefix") || code.contains("\"Size\"")
}

#[test]
fn map_cells_match_typescript() {
    check_cells(|cell| !is_prefix_cell(cell));
}

#[test]
fn shared_prefix_matches_typescript() {
    let data = fixture();
    let prefix_count = data
        .get("cells")
        .and_then(JsonValue::as_array)
        .unwrap()
        .iter()
        .filter(|cell| is_prefix_cell(cell))
        .count();
    assert!(prefix_count >= 6);
    check_cells(is_prefix_cell);
}

fn check_cells(select: impl Fn(&JsonValue) -> bool) {
    let data = fixture();
    let recorded_model = data.get("model").unwrap();
    for cell in data
        .get("cells")
        .and_then(JsonValue::as_array)
        .unwrap()
        .iter()
        .filter(|cell| select(cell))
    {
        let code = cell.get("code").and_then(JsonValue::as_str).unwrap();
        let (ok, mut calls) = run_cell(cell, recorded_model);
        assert_eq!(&ok, cell.get("ok").unwrap(), "cell result: {code}");
        let has_gather = cell
            .get("replies")
            .and_then(JsonValue::as_array)
            .and_then(|arr| arr.first())
            .and_then(|first| first.get("gather"))
            .is_some();
        if has_gather {
            calls.sort_by_key(|call| {
                std::cmp::Reverse(call.get("max_tokens").and_then(JsonValue::as_u64))
            });
        }
        assert_eq!(
            &JsonValue::Array(calls),
            cell.get("calls").unwrap(),
            "provider requests: {code}"
        );
    }
}

#[test]
fn inference_prompt_matches_typescript() {
    let data = fixture();
    assert_eq!(
        INFERENCE_PROMPT,
        data.get("inferencePrompt")
            .and_then(JsonValue::as_str)
            .unwrap()
    );
}

fn build_frames(
    env: &[(&str, &str)],
    settings: ModelSettings,
    reasoning: bool,
) -> (Frames, Arc<Scripted>, TempDir) {
    let dir = TempDir::new("map-unit");
    let transport = Arc::new(Scripted::default());
    let mut frame_model = model(fixture().get("model").unwrap());
    frame_model.reasoning = reasoning;
    let inference = Inference::new(
        Arc::new(EchoHandler),
        frame_model,
        Some("k".into()),
        transport.clone(),
        dir.path().join("context"),
    );
    let env_map = env
        .iter()
        .map(|(key, val)| (key.to_string(), val.to_string()))
        .collect();
    (
        Frames::new(inference, env_map, move || settings.clone()),
        transport,
        dir,
    )
}

fn call(handler: &Frames, kind: &str, payload: JsonValue) -> JsonValue {
    handler
        .handle(kind, payload.as_object().unwrap().clone(), &Signal::new())
        .unwrap()
}

fn simple_reply(text: &str, input: u64, output: u64) -> JsonValue {
    json_obj([
        ("text", JsonValue::from(text)),
        (
            "usage",
            json_obj([
                ("input", JsonValue::from(input)),
                ("output", JsonValue::from(output)),
                ("cacheRead", JsonValue::from(0u64)),
            ]),
        ),
    ])
}

#[test]
fn frame_model_env_sets_default() {
    let frame = json_obj([(
        "frames",
        json_arr([json_obj([
            ("task", JsonValue::from("cat in French")),
            ("context", json_arr([])),
        ])]),
    )]);
    let (handler, _, _dir) = build_frames(
        &[(config::env::RLM_FRAME_MODEL_ENV, " claude-code/haiku ")],
        ModelSettings::default(),
        false,
    );
    let reply = call(&handler, "rlm.map", frame.clone());
    assert_eq!(
        reply.get("results").and_then(JsonValue::as_array).unwrap()[0]
            .get("error")
            .and_then(JsonValue::as_str),
        Some("Admission refused: model claude-code/haiku is not available to this host")
    );

    let reply = call(
        &handler,
        "rlm.infer",
        json_obj([("task", JsonValue::from("cat in French"))]),
    );
    assert_eq!(
        reply.get("error").and_then(JsonValue::as_str),
        Some("Admission refused: model claude-code/haiku is not available to this host")
    );

    let (handler, transport, _dir) = build_frames(
        &[(config::env::RLM_FRAME_MODEL_ENV, "haiku")],
        ModelSettings::default(),
        false,
    );
    transport
        .replies
        .lock()
        .unwrap()
        .push(simple_reply("chat", 5, 1));
    let map_reply = call(&handler, "rlm.map", frame);
    assert_eq!(
        map_reply.get("results").and_then(JsonValue::as_array).unwrap()[0]
            .get("value")
            .and_then(JsonValue::as_str),
        Some("chat")
    );
}

#[test]
fn frame_thinking_setting_is_default() {
    let settings = ModelSettings {
        frame_thinking: Some("high".into()),
        ..ModelSettings::default()
    };
    let (handler, transport, _dir) = build_frames(&[], settings, true);
    for _ in 0..3 {
        transport
            .replies
            .lock()
            .unwrap()
            .push(simple_reply("ok", 5, 1));
    }

    call(&handler, "rlm.infer", json_obj([("task", JsonValue::from("t"))]));
    call(
        &handler,
        "rlm.infer",
        json_obj([
            ("task", JsonValue::from("t")),
            ("thinking", JsonValue::from("low")),
        ]),
    );
    call(
        &handler,
        "rlm.map",
        json_obj([(
            "frames",
            json_arr([json_obj([("task", JsonValue::from("t"))])]),
        )]),
    );

    let efforts: Vec<JsonValue> = transport
        .bodies
        .lock()
        .unwrap()
        .iter()
        .map(|body| body.get("reasoning_effort").cloned().unwrap_or(JsonValue::Null))
        .collect();
    assert_eq!(
        efforts,
        [
            JsonValue::from("high"),
            JsonValue::from("low"),
            JsonValue::from("high"),
        ]
    );
}

#[test]
fn concurrent_map_respects_token_pool() {
    let (handler, transport, _dir) = build_frames(&[], ModelSettings::default(), false);
    for _ in 0..3 {
        transport.replies.lock().unwrap().push(json_obj([
            ("text", JsonValue::from("S")),
            (
                "usage",
                json_obj([
                    ("input", JsonValue::from(100u64)),
                    ("output", JsonValue::from(5u64)),
                    ("cacheRead", JsonValue::from(0u64)),
                ]),
            ),
            ("gather", JsonValue::from(3u64)),
        ]));
    }

    let item = json_obj([
        ("task", JsonValue::from("Same")),
        (
            "context",
            json_arr([json_obj([
                ("kind", JsonValue::from("text")),
                ("label", JsonValue::from("literal")),
                ("text", JsonValue::from("a")),
            ])]),
        ),
    ]);
    let reply = call(
        &handler,
        "rlm.map",
        json_obj([
            ("frames", json_arr([item.clone(), item.clone(), item])),
            ("budget", json_obj([("tokens", JsonValue::from(3_000u64))])),
        ]),
    );

    let mut tranches: Vec<u64> = transport
        .bodies
        .lock()
        .unwrap()
        .iter()
        .map(|body| {
            body.get("max_completion_tokens")
                .and_then(JsonValue::as_u64)
                .unwrap()
        })
        .collect();
    tranches.sort_unstable_by(|left, right| right.cmp(left));
    assert_eq!(tranches, [750, 502, 316]);
    assert_eq!(
        reply.get("budget").and_then(|val| val.get("spent")),
        Some(&json_obj([
            ("calls", JsonValue::from(3u64)),
            ("tokens", JsonValue::from(315u64)),
        ]))
    );
}

#[test]
fn deadline_stops_further_requests() {
    for _attempt in 0..50 {
        let (handler, transport, _dir) = build_frames(&[], ModelSettings::default(), false);
        transport.replies.lock().unwrap().push(json_obj([
            ("text", JsonValue::from("many")),
            (
                "usage",
                json_obj([
                    ("input", JsonValue::from(40u64)),
                    ("output", JsonValue::from(2u64)),
                    ("cacheRead", JsonValue::from(0u64)),
                ]),
            ),
            ("block_ms", JsonValue::from(80u64)),
        ]));

        let reply = call(
            &handler,
            "rlm.infer",
            json_obj([
                ("task", JsonValue::from("Count")),
                ("contract", json_obj([("type", JsonValue::from("integer"))])),
                ("timeout_ms", JsonValue::from(50u64)),
            ]),
        );
        assert_eq!(reply.get("error").and_then(JsonValue::as_str), Some("cancelled"));
        if transport.bodies.lock().unwrap().is_empty() {
            continue;
        }
        assert_eq!(transport.bodies.lock().unwrap().len(), 1);
        assert_eq!(
            reply.get("spent"),
            Some(&json_obj([
                ("calls", JsonValue::from(1u64)),
                ("tokens", JsonValue::from(42u64)),
            ]))
        );
        assert_eq!(
            reply.get("last_outputs"),
            Some(&json_arr([JsonValue::from("many")]))
        );
        return;
    }
    panic!("the first request never went out inside the 50 ms deadline in 50 attempts");
}
