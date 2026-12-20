//! Jev and d1 over the real transport against loopback servers: the request each sends, the
//! `retry-after` the transport reads, and a backend that does not answer in time.

use crate::fakes::{fake_key, key, parse_json, serve};
use config::keys::judge_settings;
use judge::question::parse_questions;
use judge::seat::{Rung, Seat, SeatDeps};
use kernel::Signal;
use std::sync::Arc;
use ultron_json::{JsonMap, JsonValue, json_object};

fn yes_no() -> Vec<judge::Question> {
    parse_questions(&json_object! {
        "q" => json_object! { "type" => "yesno", "instructions" => "Shown?" },
    })
    .unwrap()
}

fn global_with_judge(judge_json: &str) -> JsonMap {
    let mut map = JsonMap::new();
    map.insert("judge".into(), parse_json(judge_json));
    map
}

#[test]
fn jev_http_retries_after_retry_after() {
    let reply_body = parse_json(
        r#"{"answers": {"q": {"noul": 0.91}}, "model": "jev-1.13",
            "usage": {"input_tokens": 400, "output_tokens": 42, "cost": 0.0003}}"#,
    )
    .to_string();
    let (base, seen) = serve(vec![
        (503, vec![("retry-after", "0".into())], String::new()),
        (
            200,
            vec![("content-type", "application/json".into())],
            reply_body,
        ),
    ]);

    let transport = Arc::new(blocking_http::ReqwestTransport::new().unwrap());
    let mut deps = SeatDeps::new(transport, key(Some("jev")), key(None));
    deps.jev_url = format!("{base}/v1/systemone");

    let settings = judge_settings(&global_with_judge(r#"{"provider": ["jev", "d1"]}"#));
    let seat = Seat::new(settings, deps);
    let verdict = seat.decide("state", &yes_no(), None, &Signal::new());

    assert_eq!(
        (verdict.rung, verdict.model.as_deref()),
        (Rung::First, Some("jev-1.13"))
    );
    assert_eq!(verdict.receipts.len(), 2);
    assert_eq!(verdict.receipts[1].spend.cost, Some(0.0003));

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].0, "/v1/systemone");
    assert_eq!(seen[0].1, format!("Bearer {}", fake_key("jev")));
    assert_eq!(
        seen[1].2.get("model").and_then(JsonValue::as_str),
        Some("jev-latest")
    );
    assert_eq!(
        seen[1]
            .2
            .get("questions")
            .and_then(|obj| obj.get("q"))
            .and_then(|obj| obj.get("type"))
            .and_then(JsonValue::as_str),
        Some("noul")
    );
}

#[test]
fn d1_http_posts_to_decide() {
    let reply_body = r#"{"answers": {"q": {"noul": 0.02}}, "ms": 194.3}"#.to_string();
    let (base, seen) = serve(vec![(200, Vec::new(), reply_body)]);

    let transport = Arc::new(blocking_http::ReqwestTransport::new().unwrap());
    let deps = SeatDeps::new(transport, key(None), key(Some("d1")));
    let mut global = JsonMap::new();
    global.insert(
        "judge".into(),
        json_object! { "d1" => json_object! { "url" => format!("{base}/") } },
    );
    let settings = judge_settings(&global);
    let seat = Seat::new(settings, deps);

    let verdict = seat.decide("text", &yes_no(), None, &Signal::new());
    assert_eq!(
        (verdict.backend.as_deref(), verdict.answers[0].1.value.clone()),
        (Some("d1"), JsonValue::Bool(false))
    );

    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].0, "/decide");
    assert_eq!(seen[0].1, format!("Bearer {}", fake_key("d1")));
    assert_eq!(
        seen[0].2.get("text").and_then(JsonValue::as_str),
        Some("text")
    );
}

#[test]
fn refused_connection_falls_through() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let transport = Arc::new(blocking_http::ReqwestTransport::new().unwrap());
    let mut deps = SeatDeps::new(transport, key(Some("jev")), key(None));
    deps.jev_url = format!("http://127.0.0.1:{port}/v1/systemone");

    let settings = judge_settings(&global_with_judge(r#"{"provider": ["jev", "d1"]}"#));
    let seat = Seat::new(settings, deps);
    let verdict = seat.decide("state", &yes_no(), None, &Signal::new());

    assert_eq!(verdict.rung, Rung::Abstained);
    assert_eq!(verdict.receipts[0].status, "failed");
    assert!(
        verdict.receipts[0]
            .error
            .as_deref()
            .unwrap()
            .contains("connection failed")
    );
}

#[test]
fn subq_http_retries_529() {
    let reply_body = r#"{
        "answers": {
            "s": {
                "score": 1.86,
                "confidence": 0.91,
                "legend": {"0": "none", "1": "weak", "2": "strong"},
                "probabilities": {"0": 0.02, "1": 0.10, "2": 0.88}
            }
        },
        "model": "subq-snap-1.3",
        "usage": {"input_tokens": 1000, "output_tokens": 0}
    }"#
    .to_string();
    let (base, seen) = serve(vec![
        (529, vec![("retry-after", "0".into())], String::new()),
        (
            200,
            vec![("content-type", "application/json".into())],
            reply_body,
        ),
    ]);

    let transport = Arc::new(blocking_http::ReqwestTransport::new().unwrap());
    let mut deps = SeatDeps::new(transport, key(None), key(None));
    deps.subq_key = key(Some("subq"));
    deps.subq_url = format!("{base}/v1/systemone");

    let seat = Seat::new(judge_settings(&JsonMap::new()), deps);
    let questions = parse_questions(&parse_json(
        r#"{"s": {"type": "score", "instructions": "How strong?", "levels": ["none", "weak", "strong"]}}"#,
    ))
    .unwrap();
    let verdict = seat.decide("state", &questions, None, &Signal::new());

    assert_eq!(
        (
            verdict.rung,
            verdict.backend.as_deref(),
            verdict.model.as_deref()
        ),
        (Rung::First, Some("subq"), Some("subq-snap-1.3"))
    );
    assert_eq!(verdict.answers[0].1.value, JsonValue::from(3_u64));
    assert_eq!(verdict.receipts.len(), 2);
    assert_eq!(verdict.receipts[0].error.as_deref(), Some("HTTP 529"));
    assert!((verdict.receipts[1].spend.cost.unwrap() - 0.000_04).abs() < 1e-12);

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].0, "/v1/systemone");
    assert_eq!(seen[0].1, format!("Bearer {}", fake_key("subq")));
    assert_eq!(
        seen[1].2.get("model").and_then(JsonValue::as_str),
        Some("subq-snap-1.3")
    );
}
