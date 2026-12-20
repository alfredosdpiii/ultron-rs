//! The seat over a scripted transport and chat model: fallback order, escalation and review,
//! limits, receipts and the one retry a `retry-after` allows. No network.

use crate::fakes::{
    FakeChat, FakeTransport, d1_choice, fake_key, jev_yes_no, key, ok, parse_json, status,
    subq_yes_no,
};
use blocking_http::{HttpRequest, TransportError};
use config::keys::{JudgeSettings, judge_settings};
use judge::backend::wire_case;
use judge::chat::{default_escalate_model, family};
use judge::question::{Question, parse_questions};
use judge::seat::{Receipt, Rung, Seat, SeatDeps};
use judge::{Spend, SpendLedger};
use kernel::Signal;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use ultron_json::{JsonMap, JsonValue, json_object, to_json_string};

fn settings(judge: JsonValue) -> JudgeSettings {
    let mut global = JsonMap::new();
    global.insert("judge".into(), judge);
    judge_settings(&global)
}

fn yes_no() -> Vec<Question> {
    parse_questions(&json_object! {
        "q" => json_object! {
            "type" => "yesno",
            "instructions" => "Does the code show the bug?",
        },
    })
    .unwrap()
}

fn choice() -> Vec<Question> {
    parse_questions(&parse_json(
        r#"{"q": {"type": "choice", "instructions": "Is the memory still true?",
        "criteria": {"supported": "still true", "stale": "partly outdated", "contradicted": "false"}}}"#,
    ))
    .unwrap()
}

/// A usage ledger: what was reserved and settled, an optional cost cap, and a refusal once `admit`
/// calls were.
#[derive(Default)]
struct Ledger {
    cap: Option<f64>,
    admit: Option<usize>,
    reserved: Mutex<Vec<String>>,
    settled: Mutex<Vec<(String, String, Option<f64>)>>,
}

impl SpendLedger for Ledger {
    fn cost_cap(&self) -> Option<f64> {
        self.cap
    }

    fn reserve(&self, id: &str) -> Result<JsonValue, String> {
        let mut reserved = self.reserved.lock().unwrap();
        if self.admit.is_some_and(|admit| reserved.len() >= admit) {
            return Err("the session's cost cap is reached (max_cost_usd)".into());
        }
        reserved.push(id.to_string());
        Ok(json_object! { "id" => id })
    }

    fn settle(&self, reservation: &JsonValue, status: &str, spend: &Spend, _wall_ms: f64) {
        let id = reservation.get("id").unwrap().as_str().unwrap().to_string();
        self.settled
            .lock()
            .unwrap()
            .push((id, status.to_string(), spend.cost));
    }
}

struct Rig {
    transport: Arc<FakeTransport>,
    chat: Arc<FakeChat>,
    receipts: Arc<Mutex<Vec<Receipt>>>,
    seat: Seat,
}

fn build_rig(
    judge: JsonValue,
    subq_key: Option<&str>,
    jev_key: Option<&str>,
    chat: Vec<Result<JsonValue, String>>,
    ledger: Option<Arc<Ledger>>,
) -> Rig {
    let transport = Arc::new(FakeTransport::default());
    let chat = FakeChat::answering(chat);
    let receipts: Arc<Mutex<Vec<Receipt>>> = Arc::default();
    let log = receipts.clone();

    let mut deps = SeatDeps::new(transport.clone(), key(jev_key), key(Some("d1")));
    deps.subq_key = key(subq_key);
    deps.subq_url = "http://subq.test/v1/systemone".into();
    deps.jev_url = "http://jev.test/v1/systemone".into();
    deps.chat = Some(chat.clone());
    deps.ledger = ledger.map(|ledger| ledger as Arc<dyn SpendLedger>);
    deps.on_receipt = Some(Arc::new(move |receipt: &Receipt| {
        log.lock().unwrap().push(receipt.clone());
    }));

    let seat = Seat::new(settings(judge), deps);
    Rig {
        transport,
        chat,
        receipts,
        seat,
    }
}

fn rig_with(
    mut judge: JsonValue,
    jev_key: Option<&str>,
    chat: Vec<Result<JsonValue, String>>,
    ledger: Option<Arc<Ledger>>,
) -> Rig {
    if let Some(obj) = judge.as_object_mut()
        && !obj.contains_key("provider")
    {
        obj.insert("provider".into(), parse_json(r#"["jev", "d1"]"#));
    }
    build_rig(judge, None, jev_key, chat, ledger)
}

fn rig(judge: JsonValue) -> Rig {
    rig_with(judge, Some("jev"), Vec::new(), None)
}

const D1: &str = "http://d1.test:18091";

fn d1_config() -> JsonValue {
    json_object! { "d1" => json_object! { "url" => D1 } }
}

#[test]
fn jev_answers_first_with_bearer_key() {
    let env = rig(parse_json("{}"));
    env.transport
        .script("/systemone", vec![ok(jev_yes_no(0.97, Some(0.0004)))]);

    let verdict = env
        .seat
        .decide("FINDING: x\nCODE: y", &yes_no(), Some("finding"), &Signal::new());
    assert_eq!(verdict.rung, Rung::First);
    assert_eq!(
        (verdict.backend.as_deref(), verdict.model.as_deref()),
        (Some("jev"), Some("jev-1.13"))
    );
    assert_eq!(verdict.answers[0].1.value, JsonValue::Bool(true));
    assert!((verdict.answers[0].1.confidence - 0.97).abs() < 1e-9);

    let sent = env.transport.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, "http://jev.test/v1/systemone");
    assert!(
        sent[0]
            .headers
            .contains(&("authorization".into(), format!("Bearer {}", fake_key("jev"))))
    );
    assert_eq!(
        sent[0].body,
        parse_json(
            r#"{"state": "FINDING: x\nCODE: y", "model": "jev-latest",
                "questions": {"q": {"type": "noul", "instructions": "Does the code show the bug?"}}}"#
        )
    );

    let json = verdict.to_json(Some("finding"));
    assert_eq!(
        (json.get("calls").cloned(), json.get("cost_usd").cloned()),
        (Some(JsonValue::from(1_u64)), Some(JsonValue::from(0.0004_f64)))
    );
    assert_eq!(
        json.get("receipts")
            .and_then(|list| list.get_index(0))
            .and_then(|item| item.get("input_tokens")),
        Some(&JsonValue::from(400_u64))
    );
    assert_eq!(env.receipts.lock().unwrap().len(), 1);
    assert!(!json.to_string().contains(&fake_key("jev")));
}

#[test]
fn fallback_to_d1_without_jev_key() {
    let env = rig_with(d1_config(), None, Vec::new(), None);
    env.transport
        .script("/decide", vec![ok(d1_choice("stale", 0.93))]);

    let verdict = env
        .seat
        .decide("MEMORY: a\nEVIDENCE: b", &choice(), None, &Signal::new());
    assert_eq!(
        (verdict.rung, verdict.backend.as_deref()),
        (Rung::First, Some("d1"))
    );
    assert_eq!(verdict.answers[0].1.value, JsonValue::from("stale"));
    assert_eq!(env.transport.urls(), [format!("{D1}/decide")]);

    let sent = &env.transport.sent()[0];
    assert_eq!(
        sent.body.get("text").and_then(JsonValue::as_str),
        Some("MEMORY: a\nEVIDENCE: b")
    );
    assert_eq!(
        sent.body
            .get("questions")
            .and_then(|obj| obj.get("q"))
            .and_then(|obj| obj.get("criteria"))
            .and_then(|obj| obj.get("stale"))
            .and_then(JsonValue::as_str),
        Some("partly outdated")
    );
    assert_eq!(verdict.receipts[0].status, "skipped");
    assert!(
        verdict.receipts[0]
            .error
            .as_deref()
            .unwrap()
            .contains("TYPESAFE_API_KEY")
    );

    let rows = env.receipts.lock().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].spend.cost, Some(0.0));
}

#[test]
fn fallback_on_errors_and_timeouts() {
    for failure in [
        status(500, None),
        status(401, None),
        Err(TransportError::Timeout),
        Err(TransportError::Failed),
        ok(parse_json(r#"{"answers": {"q": {"noul": 1.7}}}"#)),
        ok(parse_json(r#"{"answers": {}}"#)),
    ] {
        let env = rig(d1_config());
        env.transport.script("/systemone", vec![failure]);
        env.transport
            .script("/decide", vec![ok(parse_json(r#"{"answers": {"q": {"noul": 0.1}}}"#))]);

        let verdict = env.seat.decide("s", &yes_no(), None, &Signal::new());
        assert_eq!(verdict.backend.as_deref(), Some("d1"), "{:?}", verdict.receipts);
        assert_eq!(verdict.answers[0].1.value, JsonValue::Bool(false));
        assert_eq!(verdict.receipts[0].status, "failed");
        assert_eq!(env.transport.sent().len(), 2, "no retry");
    }
}

#[test]
fn retries_once_after_retry_after() {
    let env = rig(d1_config());
    env.transport
        .script("/systemone", vec![status(503, Some("0")), ok(jev_yes_no(0.9, None))]);
    let verdict = env.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(verdict.backend.as_deref(), Some("jev"));
    let statuses: Vec<_> = verdict.receipts.iter().map(|receipt| receipt.status).collect();
    assert_eq!(statuses, ["failed", "succeeded"]);
    assert_eq!(verdict.receipts[0].error.as_deref(), Some("HTTP 503"));

    let env = rig(d1_config());
    env.transport
        .script("/systemone", vec![status(429, Some("0")), status(429, Some("0"))]);
    env.transport
        .script("/decide", vec![ok(parse_json(r#"{"answers": {"q": {"noul": 0.95}}}"#))]);
    let verdict = env.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(verdict.backend.as_deref(), Some("d1"));
    assert_eq!(
        env.transport
            .urls()
            .iter()
            .filter(|url| url.ends_with("/systemone"))
            .count(),
        2
    );

    for (after, calls) in [
        ("3600", 1),
        ("Fri, 01 Jan 2100 00:00:00 GMT", 1),
        ("Wed, 21 Oct 2026 07:28:00 GMT", 2),
    ] {
        let env = rig(d1_config());
        env.transport
            .script("/systemone", vec![status(429, Some(after)), status(429, Some(after))]);
        env.transport
            .script("/decide", vec![ok(parse_json(r#"{"answers": {"q": {"noul": 0.95}}}"#))]);
        env.seat.decide("s", &yes_no(), None, &Signal::new());
        assert_eq!(
            env.transport
                .urls()
                .iter()
                .filter(|url| url.ends_with("/systemone"))
                .count(),
            calls,
            "{after}"
        );
    }
}

#[test]
fn fallback_to_chat_then_abstains() {
    let env = rig_with(
        json_object! {
            "fallbackModel" => "openai/gpt-5-mini",
            "d1" => json_object! { "url" => D1 },
        },
        Some("jev"),
        vec![Ok(parse_json(r#"{"q": {"value": true, "confidence": 0.8}}"#))],
        None,
    );
    env.transport.script("/systemone", vec![status(500, None)]);
    env.transport.script("/decide", vec![Err(TransportError::Timeout)]);

    let verdict = env.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(
        (
            verdict.rung,
            verdict.backend.as_deref(),
            verdict.model.as_deref()
        ),
        (Rung::First, Some("chat"), Some("openai/gpt-5-mini"))
    );
    assert_eq!(env.chat.models(), ["openai/gpt-5-mini"]);

    let asked = env.chat.asked.lock().unwrap()[0].1.clone();
    let system = to_json_string(&asked.messages[0]);
    assert!(
        system.contains(r#""name":"answer""#) && system.contains(r#""type":"boolean""#),
        "{system}"
    );
    assert_eq!(
        verdict.to_json(None).get("cost_usd"),
        Some(&JsonValue::from(0.002_f64))
    );

    let empty_env = rig_with(parse_json(r#"{"provider": []}"#), None, Vec::new(), None);
    let verdict = empty_env.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(verdict.rung, Rung::Abstained);
    assert!(verdict.answers.is_empty());
    assert!(verdict.reason.unwrap().contains("no judge backend is configured"));

    let failing_env = rig(d1_config());
    failing_env.transport.script("/systemone", vec![status(500, None)]);
    failing_env.transport.script("/decide", vec![status(500, None)]);
    let verdict = failing_env.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(
        (verdict.rung, verdict.reason.as_deref()),
        (Rung::Abstained, Some("no judge backend answered"))
    );
    assert_eq!(
        verdict.to_json(None).get("abstained"),
        Some(&JsonValue::Bool(true))
    );
}

#[test]
fn escalates_unsure_or_marks_review() {
    let env = rig_with(
        parse_json(r#"{"escalateModel": "anthropic/claude-haiku-5-5"}"#),
        Some("jev"),
        vec![Ok(parse_json(r#"{"q": {"value": false, "confidence": 0.9}}"#))],
        None,
    );
    env.transport.script("/systemone", vec![ok(jev_yes_no(0.6, None))]);
    let verdict = env.seat.decide("s", &yes_no(), Some("finding"), &Signal::new());
    assert_eq!(verdict.rung, Rung::Escalated);
    assert_eq!(verdict.answers[0].1.value, JsonValue::Bool(false));
    assert_eq!(verdict.model.as_deref(), Some("anthropic/claude-haiku-5-5"));
    assert!(verdict.receipts[1].escalation);
    assert_eq!(verdict.reason.as_deref(), Some("confidence under 0.75 (jev)"));

    let no_escalate = rig(parse_json("{}"));
    no_escalate
        .transport
        .script("/systemone", vec![ok(jev_yes_no(0.6, None))]);
    let verdict = no_escalate.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(verdict.rung, Rung::Review);
    assert_eq!(verdict.answers[0].1.value, JsonValue::Bool(true));
    assert_eq!(
        verdict.to_json(None).get("review"),
        Some(&JsonValue::Bool(true))
    );
    assert!(verdict.reason.unwrap().contains("no escalation model"));

    let failed_escalate = rig_with(
        parse_json(r#"{"escalateModel": "anthropic/claude-haiku-5-5"}"#),
        Some("jev"),
        vec![Err("connection refused".into())],
        None,
    );
    failed_escalate
        .transport
        .script("/systemone", vec![ok(jev_yes_no(0.4, None))]);
    let verdict = failed_escalate.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(verdict.rung, Rung::Review);
    assert!(verdict.reason.unwrap().contains("gave no answer"));
}

#[test]
fn never_escalates_to_same_family() {
    let env = rig_with(
        parse_json(
            r#"{"provider": [], "fallbackModel": "claude-code/claude-opus-5-5",
                "escalateModel": "anthropic/claude-haiku-5-5", "thresholds": {"chat": 0.9}}"#,
        ),
        None,
        vec![Ok(parse_json(r#"{"q": {"value": true, "confidence": 0.5}}"#))],
        None,
    );
    let verdict = env.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(verdict.rung, Rung::Review);
    assert!(verdict.reason.unwrap().contains("same family"));
    assert_eq!(env.chat.models(), ["claude-code/claude-opus-5-5"]);
    assert_eq!(family("claude-subscription/claude-opus-5-5"), "claude");
    assert_eq!(family("openai/gpt-5.5"), "gpt");
    assert_eq!(family("jev-1.13"), "jev");
}

#[test]
fn thresholds_follow_kind_then_backend() {
    let env = rig(parse_json(
        r#"{"thresholds": {"jev": 0.5, "memory": {"jev": 0.95}}}"#,
    ));
    assert_eq!(env.seat.threshold(Some("memory"), "jev"), Some(0.95));
    assert_eq!(env.seat.threshold(Some("finding"), "jev"), Some(0.5));
    assert_eq!(env.seat.threshold(None, "d1"), Some(0.85));
    assert_eq!(env.seat.threshold(None, "chat"), None);

    env.transport
        .script("/systemone", vec![ok(jev_yes_no(0.9, None)), ok(jev_yes_no(0.9, None))]);
    assert_eq!(
        env.seat.decide("s", &yes_no(), Some("memory"), &Signal::new()).rung,
        Rung::Review
    );
    assert_eq!(
        env.seat.decide("s", &yes_no(), Some("finding"), &Signal::new()).rung,
        Rung::First
    );
}

#[test]
fn default_escalation_cheapest_model() {
    assert_eq!(
        default_escalate_model("anthropic/claude-opus-5-5").as_deref(),
        Some("anthropic/claude-haiku-5-5")
    );
    assert_eq!(
        default_escalate_model("claude-code/claude-opus-5-5").as_deref(),
        Some("claude-code/claude-haiku-5-5")
    );
    assert_eq!(
        default_escalate_model("claude-subscription/claude-opus-5-5").as_deref(),
        Some("claude-subscription/claude-haiku-5-5")
    );

    let openai = default_escalate_model("openai/gpt-5.5").unwrap();
    assert!(openai.starts_with("openai/gpt-"), "{openai}");
    assert_eq!(default_escalate_model("nonsense"), None);

    let transport = Arc::new(FakeTransport::default());
    let mut deps = SeatDeps::new(transport, key(Some("jev")), key(None));
    deps.chat = Some(FakeChat::answering(Vec::new()));
    deps.session_model = Some("anthropic/claude-opus-5-5".into());
    let seat = Seat::new(settings(parse_json("{}")), deps);
    assert_eq!(
        seat.escalate_model().as_deref(),
        Some("anthropic/claude-haiku-5-5")
    );
}

#[test]
fn budget_skips_paid_backends_once_spent() {
    let env = rig(json_object! {
        "budgetUsd" => 0.001_f64,
        "d1" => json_object! { "url" => D1 },
    });
    env.transport
        .script("/systemone", vec![ok(jev_yes_no(0.99, Some(0.002)))]);
    env.transport
        .script("/decide", vec![ok(parse_json(r#"{"answers": {"q": {"noul": 0.99}}}"#))]);

    assert_eq!(
        env.seat.decide("s", &yes_no(), None, &Signal::new()).backend.as_deref(),
        Some("jev")
    );
    let second = env.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(second.backend.as_deref(), Some("d1"));
    assert!(second.receipts[0].error.as_deref().unwrap().contains("budget"));
    assert_eq!(
        env.transport
            .urls()
            .iter()
            .filter(|url| url.ends_with("/systemone"))
            .count(),
        1
    );
}

#[test]
fn unpriced_jev_used_once_under_budget() {
    let env = rig(json_object! {
        "budgetUsd" => 5_u64,
        "d1" => json_object! { "url" => D1 },
    });
    env.transport.script(
        "/systemone",
        vec![ok(jev_yes_no(0.99, None)), ok(jev_yes_no(0.99, None))],
    );
    env.transport
        .script("/decide", vec![ok(parse_json(r#"{"answers": {"q": {"noul": 0.99}}}"#))]);

    let first = env.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(first.backend.as_deref(), Some("jev"));
    assert_eq!(first.to_json(None).get("cost_usd"), Some(&JsonValue::Null));

    let second = env.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(second.backend.as_deref(), Some("d1"));
    assert!(second.receipts[0].error.as_deref().unwrap().contains("no cost"));

    let unbudgeted = rig(parse_json("{}"));
    unbudgeted.transport.script(
        "/systemone",
        vec![ok(jev_yes_no(0.99, None)), ok(jev_yes_no(0.99, None))],
    );
    for _ in 0..2 {
        assert_eq!(
            unbudgeted
                .seat
                .decide("s", &yes_no(), None, &Signal::new())
                .backend
                .as_deref(),
            Some("jev")
        );
    }
}

#[test]
fn judge_call_ceiling_stops_the_seat() {
    let env = rig(json_object! {
        "maxCalls" => 1_u64,
        "d1" => json_object! { "url" => D1 },
    });
    env.transport.script("/systemone", vec![ok(jev_yes_no(0.99, None))]);
    env.seat.decide("s", &yes_no(), None, &Signal::new());

    let verdict = env.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(verdict.rung, Rung::Abstained);
    assert!(verdict.reason.unwrap().contains("judge.maxCalls"));
    assert_eq!(env.transport.sent().len(), 1);
}

#[test]
fn settles_every_call_in_ledger() {
    let ledger = Arc::new(Ledger::default());
    let env = rig_with(d1_config(), Some("jev"), Vec::new(), Some(ledger.clone()));
    env.transport.script("/systemone", vec![status(500, None)]);
    env.transport
        .script("/decide", vec![ok(parse_json(r#"{"answers": {"q": {"noul": 0.99}}}"#))]);

    let verdict = env.seat.decide("s", &yes_no(), None, &Signal::new());
    let settled = ledger.settled.lock().unwrap().clone();
    assert_eq!(settled.len(), 2, "{settled:?}");
    for ((id, _, _), receipt) in settled.iter().zip(&verdict.receipts) {
        assert_eq!(id, &receipt.id);
        assert!(receipt.id.starts_with("judge:"));
    }
    assert_eq!((settled[0].1.as_str(), settled[0].2), ("failed", None));
    assert_eq!((settled[1].1.as_str(), settled[1].2), ("succeeded", Some(0.0)));
}

#[test]
fn ledger_refusal_and_jev_cost_cap() {
    let ledger = Arc::new(Ledger {
        cap: Some(0.001),
        admit: Some(2),
        ..Ledger::default()
    });
    let env = rig_with(
        json_object! {
            "d1" => json_object! { "url" => D1 },
            "fallbackModel" => "openai/gpt-5-mini",
        },
        Some("jev"),
        vec![Ok(parse_json(r#"{"q": {"value": true, "confidence": 0.99}}"#))],
        Some(ledger),
    );
    env.transport.script("/decide", vec![status(500, None)]);

    let first = env.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(first.backend.as_deref(), Some("chat"));
    assert!(
        first.receipts[0]
            .error
            .as_deref()
            .unwrap()
            .contains("max_cost_usd")
    );
    assert!(env.transport.urls().iter().all(|url| !url.ends_with("/systemone")));

    let second = env.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(second.rung, Rung::Abstained);
    assert!(second.reason.unwrap().contains("cost cap"));
}

#[test]
fn d1_cold_start_then_warm_timeouts() {
    let env = rig_with(
        json_object! {
            "provider" => parse_json(r#"["d1"]"#),
            "d1" => json_object! { "url" => D1 },
        },
        None,
        Vec::new(),
        None,
    );
    let answer = || ok(parse_json(r#"{"answers": {"q": {"noul": 0.99}}}"#));
    env.transport.script(
        "/decide",
        vec![answer(), answer(), Err(TransportError::Timeout), answer()],
    );
    for _ in 0..4 {
        env.seat.decide("s", &yes_no(), None, &Signal::new());
    }

    let timeouts: Vec<Duration> = env.transport.sent().iter().map(|req| req.timeout).collect();
    assert_eq!(
        timeouts,
        [15, 3, 3, 15].map(Duration::from_secs),
        "cold, warm, warm (times out), cold again"
    );
}

#[test]
fn judge_abort_ends_the_decision() {
    let env = rig(d1_config());
    env.transport
        .script("/systemone", vec![Err(TransportError::Aborted)]);
    let verdict = env.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(
        (verdict.rung, verdict.reason.as_deref()),
        (Rung::Abstained, Some("aborted"))
    );
    assert_eq!(env.transport.sent().len(), 1, "d1 is not asked after an abort");
}

#[test]
fn disputed_answer_escalates() {
    let held = [("q".to_string(), JsonValue::Bool(true))];

    let env = rig_with(
        parse_json(r#"{"escalateModel": "anthropic/claude-haiku-5-5"}"#),
        Some("jev"),
        vec![Ok(parse_json(r#"{"q": {"value": false, "confidence": 0.9}}"#))],
        None,
    );
    env.transport.script("/systemone", vec![ok(jev_yes_no(0.03, None))]);
    let verdict = env
        .seat
        .decide_expecting("s", &yes_no(), Some("review.finding"), &held, &Signal::new());
    assert_eq!(verdict.rung, Rung::Escalated);
    assert_eq!(verdict.answers[0].1.value, JsonValue::Bool(false));
    assert_eq!(
        verdict.reason.as_deref(),
        Some("disputed: q is false, the caller holds true")
    );
    assert_eq!(env.chat.models(), ["anthropic/claude-haiku-5-5"]);

    let agreed = rig_with(
        parse_json(r#"{"escalateModel": "anthropic/claude-haiku-5-5"}"#),
        Some("jev"),
        Vec::new(),
        None,
    );
    agreed
        .transport
        .script("/systemone", vec![ok(jev_yes_no(0.97, None))]);
    let verdict = agreed
        .seat
        .decide_expecting("s", &yes_no(), None, &held, &Signal::new());
    assert_eq!((verdict.rung, verdict.receipts.len()), (Rung::First, 1));
    assert!(agreed.chat.models().is_empty());

    let no_escalate = rig(parse_json("{}"));
    no_escalate
        .transport
        .script("/systemone", vec![ok(jev_yes_no(0.03, None))]);
    let verdict = no_escalate
        .seat
        .decide_expecting("s", &yes_no(), None, &held, &Signal::new());
    assert_eq!(verdict.rung, Rung::Review);
    assert_eq!(verdict.answers[0].1.value, JsonValue::Bool(false));
    assert!(verdict.reason.unwrap().starts_with("disputed: q is false"));
}

#[test]
fn priced_jev_counts_toward_budget() {
    let ledger = Arc::new(Ledger {
        cap: Some(1.0),
        ..Ledger::default()
    });
    let env = rig_with(
        parse_json(r#"{"jev": {"pricePerMTok": 2.0}, "budgetUsd": 1.0}"#),
        Some("jev"),
        Vec::new(),
        Some(ledger),
    );
    env.transport.script(
        "/systemone",
        vec![ok(jev_yes_no(0.97, None)), ok(jev_yes_no(0.97, Some(0.5)))],
    );

    let verdict = env.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(
        verdict.backend.as_deref(),
        Some("jev"),
        "a priced Jev is asked under the cost cap"
    );
    let cost = verdict.receipts[0].spend.cost.unwrap();
    assert!((cost - 442.0 * 2.0 / 1_000_000.0).abs() < 1e-12, "{cost}");

    let second = env.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(second.backend.as_deref(), Some("jev"));
    assert_eq!(second.receipts[0].spend.cost, Some(0.5));
    assert_eq!(
        settings(parse_json(r#"{"jev": {"pricePerMTok": -1}}"#)).jev_price_per_mtok,
        None
    );
}

#[test]
fn retry_after_reads_seconds_and_dates() {
    use judge::backend::retry_after;
    let now = jsrt::date::parse_date("2026-10-21T07:28:00Z").unwrap();
    assert_eq!(
        retry_after(Some("Wed, 21 Oct 2026 07:28:05 GMT"), now),
        Some(Duration::from_secs(5))
    );
    assert_eq!(
        retry_after(Some("Wed, 21 Oct 2026 07:27:00 GMT"), now),
        Some(Duration::ZERO),
        "a date already past is no wait"
    );
    assert_eq!(retry_after(Some(" 7 "), now), Some(Duration::from_secs(7)));
    assert_eq!(retry_after(Some("soon"), now), None);
    assert_eq!(retry_after(None, now), None);
}

/// No backend sees a secret in the state: it is redacted before Jev (or d1, or a model) is asked.
#[test]
fn state_secrets_are_redacted() {
    let env = rig(parse_json("{}"));
    env.transport.script("/systemone", vec![ok(jev_yes_no(0.97, None))]);
    let token = ["ghp_FAKE", "0a1B2c3D", "4e5F6g7H", "8i9J0k1L", "2m3N4o5P"].concat();
    let state = format!("QUOTE (.env): GITHUB_TOKEN={token}\nCLAIM: the token is set");

    env.seat.decide(&state, &yes_no(), Some("memory"), &Signal::new());
    let sent = env.transport.sent();
    assert_eq!(
        sent[0].body.get("state").and_then(JsonValue::as_str),
        Some("QUOTE (.env): GITHUB_TOKEN=[REDACTED:github_token]\nCLAIM: the token is set")
    );
    assert!(!sent[0].body.to_string().contains(&token));
}

fn post_request(url: &str, body: &str) -> HttpRequest {
    HttpRequest {
        method: "POST".into(),
        url: url.into(),
        headers: Vec::new(),
        body: Some(body.as_bytes().to_vec()),
    }
}

#[test]
fn subq_answers_first_and_prices_tokens() {
    let env = build_rig(parse_json("{}"), Some("subq"), Some("jev"), Vec::new(), None);
    env.transport.script(
        "subq.test/v1/systemone",
        vec![
            ok(parse_json(
                r#"{
                    "answers": {"q": {"noul": 0.92}},
                    "model": "subq-snap-1.3",
                    "usage": {"input_tokens": 10000, "output_tokens": 500}
                }"#,
            )),
            ok(subq_yes_no(0.95, 10_000, Some(0.0025))),
        ],
    );

    let first = env.seat.decide("STATE", &yes_no(), Some("finding"), &Signal::new());
    assert_eq!(
        (first.rung, first.backend.as_deref(), first.model.as_deref()),
        (Rung::First, Some("subq"), Some("subq-snap-1.3"))
    );
    assert!(
        (first.receipts[0].spend.cost.unwrap() - 0.0004).abs() < 1e-12,
        "10k input tokens at $0.04/1M with free output tokens"
    );

    let sent = env.transport.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, "http://subq.test/v1/systemone");
    assert_eq!(
        sent[0].body.get("model").and_then(JsonValue::as_str),
        Some("subq-snap-1.3")
    );
    assert!(
        sent[0]
            .headers
            .contains(&("authorization".into(), format!("Bearer {}", fake_key("subq"))))
    );

    let second = env.seat.decide("STATE", &yes_no(), Some("finding"), &Signal::new());
    assert_eq!(second.receipts[0].spend.cost, Some(0.0025));

    let custom = build_rig(
        parse_json(r#"{"subq": {"model": "subq-snap-latest", "pricePerMTok": 0.08}}"#),
        Some("subq"),
        None,
        Vec::new(),
        None,
    );
    custom
        .transport
        .script("subq.test/v1/systemone", vec![ok(subq_yes_no(0.9, 10_000, None))]);
    let third = custom.seat.decide("STATE", &yes_no(), None, &Signal::new());
    assert_eq!(
        custom.transport.sent()[0]
            .body
            .get("model")
            .and_then(JsonValue::as_str),
        Some("subq-snap-latest")
    );
    assert!((third.receipts[0].spend.cost.unwrap() - 0.0008).abs() < 1e-12);

    let subq_by_url = post_request(
        "https://api.subq.ai/v1/systemone",
        r#"{"state":"a","model":"custom-model"}"#,
    );
    let subq_by_model = post_request(
        "http://127.0.0.1:8080/v1/systemone",
        r#"{"state":"b","model":"subq-snap-1.3"}"#,
    );
    let jev_req = post_request(
        "https://api.typesafe.ai/v1/systemone",
        r#"{"state":"c","model":"jev-latest"}"#,
    );
    assert_eq!(wire_case(&subq_by_url).unwrap().0, "subq");
    assert_eq!(wire_case(&subq_by_model).unwrap().0, "subq");
    assert_eq!(wire_case(&jev_req).unwrap().0, "jev");
}

#[test]
fn subq_falls_back_through_jev_d1_chat() {
    let env = build_rig(
        json_object! {
            "d1" => json_object! { "url" => D1 },
            "fallbackModel" => "openai/gpt-5-mini",
        },
        Some("subq"),
        Some("jev"),
        vec![Ok(parse_json(r#"{"q": {"value": true, "confidence": 0.9}}"#))],
        None,
    );
    env.transport.script(
        "subq.test/v1/systemone",
        vec![status(500, None), status(500, None), status(500, None)],
    );
    env.transport.script(
        "jev.test/v1/systemone",
        vec![ok(jev_yes_no(0.95, None)), status(500, None), status(500, None)],
    );
    env.transport.script(
        "/decide",
        vec![
            ok(parse_json(r#"{"answers": {"q": {"noul": 0.05}}}"#)),
            status(500, None),
        ],
    );

    let first = env.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!((first.rung, first.backend.as_deref()), (Rung::First, Some("jev")));

    let second = env.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!((second.rung, second.backend.as_deref()), (Rung::First, Some("d1")));

    let third = env.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!((third.rung, third.backend.as_deref()), (Rung::First, Some("chat")));
    let backends: Vec<&str> = third
        .receipts
        .iter()
        .map(|receipt| receipt.backend.as_str())
        .collect();
    assert_eq!(backends, ["subq", "jev", "d1", "chat"]);
}

#[test]
fn subq_respects_budget_and_cost_cap() {
    let env = build_rig(
        json_object! {
            "budgetUsd" => 0.001_f64,
            "d1" => json_object! { "url" => D1 },
        },
        Some("subq"),
        None,
        Vec::new(),
        None,
    );
    env.transport
        .script("subq.test/v1/systemone", vec![ok(subq_yes_no(0.95, 25_000, None))]);
    env.transport
        .script("/decide", vec![ok(parse_json(r#"{"answers": {"q": {"noul": 0.95}}}"#))]);

    let first = env.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(first.backend.as_deref(), Some("subq"));
    assert!((first.receipts[0].spend.cost.unwrap() - 0.001).abs() < 1e-12);

    let second = env.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(second.backend.as_deref(), Some("d1"));
    assert!(second.receipts[0].error.as_deref().unwrap().contains("budget"));

    let ledger = Arc::new(Ledger {
        cap: Some(0.05),
        ..Default::default()
    });
    let capped = build_rig(
        parse_json("{}"),
        Some("subq"),
        None,
        Vec::new(),
        Some(ledger.clone()),
    );
    capped
        .transport
        .script("subq.test/v1/systemone", vec![ok(subq_yes_no(0.95, 10_000, None))]);
    let third = capped.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(third.backend.as_deref(), Some("subq"));
    let settled = ledger.settled.lock().unwrap();
    assert_eq!(settled.len(), 1);
    assert!((settled[0].2.unwrap() - 0.0004).abs() < 1e-12);
}

#[test]
fn subq_zero_indexed_score_and_529_retry() {
    let env = build_rig(parse_json("{}"), Some("subq"), None, Vec::new(), None);
    let score_reply = parse_json(
        r#"{
            "answers": {
                "s": {
                    "score": 0.6029,
                    "confidence": 0.88,
                    "legend": {"0": "none", "1": "weak", "2": "strong"},
                    "probabilities": {"0": 0.4, "1": 0.59, "2": 0.01}
                }
            },
            "model": "subq-snap-1.3",
            "usage": {"input_tokens": 500, "output_tokens": 0}
        }"#,
    );
    env.transport.script(
        "subq.test/v1/systemone",
        vec![status(529, Some("0")), ok(score_reply)],
    );

    let questions = parse_questions(&parse_json(
        r#"{"s": {"type": "score", "instructions": "How strong?", "levels": ["none", "weak", "strong"]}}"#,
    ))
    .unwrap();
    let verdict = env.seat.decide("state", &questions, None, &Signal::new());
    assert_eq!(
        (verdict.rung, verdict.backend.as_deref()),
        (Rung::First, Some("subq"))
    );
    assert_eq!(verdict.answers[0].1.value, JsonValue::from(2_u64));
    assert_eq!(verdict.receipts.len(), 2);
    assert_eq!(verdict.receipts[0].error.as_deref(), Some("HTTP 529"));
    assert_eq!(verdict.receipts[1].status, "succeeded");
}

#[test]
fn subq_same_vs_cross_family_escalation() {
    assert_eq!(family("subq-snap-1.3"), "subq");
    assert_eq!(family("subq/subq-savant-1.4"), "subq");

    let same = build_rig(
        parse_json(r#"{"escalateModel": "subq/subq-savant-1.4"}"#),
        Some("subq"),
        None,
        vec![Ok(parse_json(r#"{"q": {"value": true, "confidence": 0.99}}"#))],
        None,
    );
    same.transport
        .script("subq.test/v1/systemone", vec![ok(subq_yes_no(0.60, 400, None))]);
    let review = same.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(review.rung, Rung::Review);
    assert!(review.reason.as_deref().unwrap().contains("same family"));
    assert!(same.chat.models().is_empty());

    let cross = build_rig(
        parse_json(r#"{"escalateModel": "anthropic/claude-haiku-5-5"}"#),
        Some("subq"),
        None,
        vec![Ok(parse_json(r#"{"q": {"value": false, "confidence": 0.99}}"#))],
        None,
    );
    cross
        .transport
        .script("subq.test/v1/systemone", vec![ok(subq_yes_no(0.60, 400, None))]);
    let escalated = cross.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(escalated.rung, Rung::Escalated);
    assert_eq!(cross.chat.models(), ["anthropic/claude-haiku-5-5"]);
}
