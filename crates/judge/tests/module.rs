//! `judge.decide` as the REPL sends it: payload checks, the verdict's keys, and a seat rebuilt for
//! changed settings keeping the session's call count. Also the settings reader and the services'
//! keys.

use crate::fakes::{FakeTransport, jev_yes_no, key, ok, parse_json};
use config::keys::{JudgeSettings, judge_settings};
use judge::JudgeModule;
use judge::seat::{Seat, SeatDeps};
use kernel::Signal;
use kernel_apis::{ApiModule, Request, RootOnly};
use std::sync::{Arc, Mutex};
use ultron_json::{JsonMap, JsonValue, json_object};

fn call_decide(module: &JudgeModule, payload: JsonValue) -> Result<JsonValue, String> {
    let host = RootOnly {
        now: kernel_apis::util::system_clock(),
    };
    let payload_map = payload.as_object().unwrap().clone();
    module.handle(&Request {
        kind: "judge.decide",
        payload: &payload_map,
        lane: "main",
        caller_task: None,
        host: &host,
        signal: &Signal::new(),
    })
}

fn build_module(settings: Arc<Mutex<JsonValue>>, transport: Arc<FakeTransport>) -> JudgeModule {
    JudgeModule::new(
        Arc::new(move || {
            let mut global = JsonMap::new();
            global.insert("judge".into(), settings.lock().unwrap().clone());
            judge_settings(&global)
        }),
        Arc::new(move |settings: JudgeSettings| {
            let mut deps = SeatDeps::new(transport.clone(), key(Some("jev")), key(None));
            deps.jev_url = "http://jev.test/v1/systemone".into();
            Ok(Seat::new(settings, deps))
        }),
    )
}

const QUESTIONS: &str = r#"{"q": {"type": "yesno", "instructions": "Shown?"}}"#;

#[test]
fn judge_decide_checks_its_payload() {
    let module = build_module(Arc::new(Mutex::new(parse_json("{}"))), Arc::default());
    let questions = parse_json(QUESTIONS);

    let cases = [
        (
            json_object! { "state" => "s", "questions" => questions.clone(), "extra" => 1_u64 },
            "Unknown payload field: extra",
        ),
        (
            json_object! { "questions" => questions.clone() },
            "state must be a string or JSON value",
        ),
        (
            json_object! { "state" => "  ", "questions" => questions.clone() },
            "must not be empty",
        ),
        (
            json_object! { "state" => "s", "questions" => parse_json("{}") },
            "1 to 16",
        ),
        (
            json_object! { "state" => "s", "questions" => questions.clone(), "kind" => "Memory!" },
            "kind must be a short lowercase name",
        ),
        (
            json_object! { "state" => "x".repeat(100_001), "questions" => questions.clone() },
            "over 100000 characters",
        ),
        (
            json_object! {
                "state" => "s",
                "questions" => questions.clone(),
                "expect" => json_object! { "other" => true },
            },
            "expect names no question: other",
        ),
        (
            json_object! {
                "state" => "s",
                "questions" => questions,
                "expect" => JsonValue::Array(vec![JsonValue::Bool(true)]),
            },
            "expect must be {question: answer}",
        ),
    ];

    for (payload, error) in cases {
        let got = call_decide(&module, payload).unwrap_err();
        assert!(got.contains(error), "{got}");
    }
}

#[test]
fn decide_keeps_count_on_change() {
    let settings = Arc::new(Mutex::new(parse_json(r#"{"maxCalls": 1}"#)));
    let transport = Arc::new(FakeTransport::default());
    transport.script("/systemone", vec![ok(jev_yes_no(0.95, None))]);

    let module = build_module(settings.clone(), transport.clone());
    let questions = parse_json(QUESTIONS);
    let verdict = call_decide(
        &module,
        json_object! {
            "state" => json_object! { "claim" => "a", "evidence" => "b" },
            "questions" => questions.clone(),
            "kind" => "finding",
        },
    )
    .unwrap();

    let keys: Vec<&str> = verdict
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "answers",
            "backend",
            "model",
            "rung",
            "abstained",
            "review",
            "settled",
            "receipt",
            "reason",
            "kind",
            "calls",
            "cost_usd",
            "receipts"
        ]
    );
    assert_eq!(
        verdict
            .get("answers")
            .and_then(|obj| obj.get("q"))
            .and_then(|obj| obj.get("value")),
        Some(&JsonValue::Bool(true))
    );
    assert_eq!(
        (
            verdict.get("rung").and_then(JsonValue::as_str),
            verdict.get("kind").and_then(JsonValue::as_str),
        ),
        (Some("first"), Some("finding"))
    );
    assert_eq!(
        transport.sent()[0].body.get("state").and_then(JsonValue::as_str),
        Some(r#"{"claim":"a","evidence":"b"}"#)
    );

    settings
        .lock()
        .unwrap()
        .as_object_mut()
        .unwrap()
        .insert("model".into(), JsonValue::from("jev-1.13"));
    let verdict = call_decide(
        &module,
        json_object! { "state" => "s", "questions" => questions },
    )
    .unwrap();
    assert_eq!(verdict.get("abstained"), Some(&JsonValue::Bool(true)));
    assert!(
        verdict
            .get("reason")
            .and_then(JsonValue::as_str)
            .unwrap()
            .contains("judge.maxCalls")
    );
    assert_eq!(transport.sent().len(), 1);
}

#[test]
fn settings_read_global_judge_object() {
    let defaults = judge_settings(&JsonMap::new());
    assert_eq!(defaults.providers, ["subq", "jev", "d1"]);
    assert_eq!(
        (defaults.model.as_str(), defaults.d1_url.clone()),
        ("jev-latest", None)
    );
    assert_eq!(defaults.subq_model, "subq-snap-1.3");
    assert!((defaults.subq_price_per_mtok - 0.04).abs() < 1e-12);
    assert_eq!((defaults.budget_usd, defaults.max_calls), (None, 1000));

    let raw = parse_json(
        r#"{"judge": {
            "provider": ["d1", "nope", "d1", "subq", "jev"],
            "d1": {"url": " http://mini:18091/ "},
            "model": "jev-1.13",
            "subq": {"model": " subq-snap-latest ", "pricePerMTok": 0.08},
            "escalateModel": "anthropic/claude-haiku-5-5",
            "fallbackModel": "not a model",
            "thresholds": {
                "subq": 0.7,
                "jev": 0.8,
                "d1": 2,
                "memory": {"jev": 0.9, "d1": "high"},
                "bad": {"jev": -1}
            },
            "budgetUsd": 0.5,
            "maxCalls": 20
        }}"#,
    );
    let read = judge_settings(raw.as_object().unwrap());

    assert_eq!(read.providers, ["d1", "subq", "jev"]);
    assert_eq!(read.d1_url.as_deref(), Some("http://mini:18091"));
    assert_eq!(read.model, "jev-1.13");
    assert_eq!(read.subq_model, "subq-snap-latest");
    assert!((read.subq_price_per_mtok - 0.08).abs() < 1e-12);
    assert_eq!(
        read.escalate_model.as_deref(),
        Some("anthropic/claude-haiku-5-5")
    );
    assert_eq!(read.fallback_model, None);
    assert_eq!(
        JsonValue::Object(read.thresholds),
        parse_json(r#"{"subq": 0.7, "jev": 0.8, "memory": {"jev": 0.9}}"#)
    );
    assert_eq!((read.budget_usd, read.max_calls), (Some(0.5), 20));

    let zero_price = judge_settings(
        parse_json(r#"{"judge": {"subq": {"pricePerMTok": 0}}}"#)
            .as_object()
            .unwrap(),
    );
    assert!((zero_price.subq_price_per_mtok - 0.0).abs() < 1e-12);

    let neg_price = judge_settings(
        parse_json(r#"{"judge": {"subq": {"pricePerMTok": -1}}}"#)
            .as_object()
            .unwrap(),
    );
    assert!((neg_price.subq_price_per_mtok - 0.04).abs() < 1e-12);
}
