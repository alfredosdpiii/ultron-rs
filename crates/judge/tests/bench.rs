//! `ultron judge bench` over the judgebench cases (tests/data/judgebench.json) with fake backends
//! that answer from the cases' labels: accuracy per kind, the wrong answers, a backend stopping at
//! its first failure, the call ceiling.

use crate::fakes::{key, parse_bytes, parse_json};
use blocking_http::{HttpRequest, HttpResponse, Transport, TransportError};
use config::keys::judge_settings;
use judge::bench;
use judge::seat::{Seat, SeatDeps};
use kernel::Signal;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use ultron_json::{JsonMap, JsonValue, json_object};

const CASES: &str = include_str!("data/judgebench.json");

/// Answers each case with its gold label (Jev gets the first memory case wrong); d1 fails after
/// `d1_answers`.
struct Oracle {
    gold: HashMap<String, JsonValue>,
    d1_answers: Mutex<usize>,
}

impl Transport for Oracle {
    fn send(
        &self,
        request: HttpRequest,
        _: usize,
        _: Duration,
        _: &Signal,
    ) -> Result<HttpResponse, TransportError> {
        let body = parse_bytes(request.body.as_deref().unwrap());
        let is_jev = request.url.ends_with("/systemone");
        let text_key = if is_jev { "state" } else { "text" };
        let text = body.get(text_key).unwrap().as_str().unwrap();

        if !is_jev {
            let mut left = self.d1_answers.lock().unwrap();
            if *left == 0 {
                return Err(TransportError::Timeout);
            }
            *left -= 1;
        }

        let (name, question) = body
            .get("questions")
            .unwrap()
            .as_object()
            .unwrap()
            .iter()
            .next()
            .unwrap();
        let gold = &self.gold[text];
        let answer = match question.get("type").unwrap().as_str().unwrap() {
            "noul" => {
                let prob = if *gold == JsonValue::Bool(true) {
                    0.9
                } else {
                    0.1
                };
                json_object! { "noul" => prob }
            }
            _ => {
                let wrong = is_jev && text.starts_with("MEMORY: Tests must run");
                let choice = if wrong { "stale" } else { gold.as_str().unwrap() };
                json_object! { "choice" => choice, "confidence" => 0.8_f64 }
            }
        };

        let mut answers_map = JsonMap::new();
        answers_map.insert(name.clone(), answer);
        let mut reply = JsonMap::new();
        reply.insert("answers".into(), JsonValue::Object(answers_map));
        if is_jev {
            reply.insert("model".into(), JsonValue::from("jev-1.13"));
            reply.insert(
                "usage".into(),
                json_object! { "input_tokens" => 400_u64, "output_tokens" => 40_u64 },
            );
        }

        Ok(HttpResponse {
            status: 200,
            retry_after: None,
            body: JsonValue::Object(reply).to_string().into_bytes(),
        })
    }
}

fn build_seat(d1_answers: usize, mut judge: JsonMap) -> Seat {
    let file = parse_json(CASES);
    let gold = file
        .get("cases")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|case| {
            (
                case.get("text").unwrap().as_str().unwrap().to_string(),
                case.get("gold").unwrap().clone(),
            )
        })
        .collect();

    let oracle = Arc::new(Oracle {
        gold,
        d1_answers: Mutex::new(d1_answers),
    });
    let mut deps = SeatDeps::new(oracle, key(Some("jev")), key(Some("d1")));
    deps.jev_url = "http://jev.test/v1/systemone".into();
    judge.insert("d1".into(), json_object! { "url" => "http://d1.test" });

    let mut global = JsonMap::new();
    global.insert("judge".into(), JsonValue::Object(judge));
    Seat::new(judge_settings(&global), deps)
}

#[test]
fn bench_reports_accuracy_and_wrong() {
    let cases = bench::load(CASES).unwrap();
    assert_eq!(cases.cases.len(), 35);

    let backends = ["jev".to_string(), "d1".to_string()];
    let runs = bench::run(
        &build_seat(usize::MAX, JsonMap::new()),
        &cases,
        &backends,
        None,
        &Signal::new(),
    );
    let lines = bench::report(&runs);

    assert!(
        lines[0].starts_with(
            "jev (jev-1.13): accuracy 34/35 finding 10/10 memory 14/15 relation 10/10 | latency p50 "
        ),
        "{lines:?}"
    );
    assert!(lines[0].ends_with("| tokens 15400 | cost unknown"), "{lines:?}");
    assert_eq!(lines[1], "   wrong memory: gold supported got stale conf 0.80");
    assert!(lines[2].starts_with("d1 (d1): accuracy 35/35 "), "{lines:?}");
    assert!(lines[2].ends_with("| cost $0.0000"), "{lines:?}");
}

#[test]
fn bench_stops_on_failure_and_ceiling() {
    let cases = bench::load(CASES).unwrap();
    let runs = bench::run(
        &build_seat(3, JsonMap::new()),
        &cases,
        &["d1".to_string()],
        None,
        &Signal::new(),
    );
    let lines = bench::report(&runs);
    assert!(lines[0].starts_with("d1 (d1): accuracy 3/3 "), "{lines:?}");
    assert_eq!(lines.last().unwrap(), "   stopped: timed out after 3 s");

    let mut capped = JsonMap::new();
    capped.insert("maxCalls".into(), JsonValue::from(5_u64));
    let runs = bench::run(
        &build_seat(usize::MAX, capped),
        &cases,
        &["jev".to_string()],
        Some(10),
        &Signal::new(),
    );
    let lines = bench::report(&runs);
    assert!(lines[0].contains("accuracy 4/5"), "{lines:?}");
    assert!(lines.last().unwrap().contains("judge.maxCalls"), "{lines:?}");
}

#[test]
fn bench_files_are_checked() {
    let bad_kind = concat!(
        r#"{"questions": {"q": {"type": "yesno", "instructions": "x"}}, "#,
        r#""cases": [{"q": "other", "gold": true, "text": "t"}]}"#,
    );
    for (text, error) in [
        ("[", "not JSON"),
        (
            r#"{"questions": {"q": {"type": "yesno", "instructions": "x"}}, "cases": []}"#,
            "nonempty list",
        ),
        (bad_kind, "cases[0]"),
    ] {
        let got = bench::load(text).err().unwrap();
        assert!(got.contains(error), "{text}: {got}");
    }
}
