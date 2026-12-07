//! The seat over a scripted transport and chat model: fallback order, escalation and review, limits, receipts and
//! the one retry a `retry-after` allows. No network.

use crate::fakes::{FakeChat, FakeTransport, d1_choice, fake_key, jev_yes_no, key, ok, status, subq_yes_no};
use blocking_http::{HttpRequest, TransportError};
use config::keys::{JudgeSettings, judge_settings};
use judge::backend::wire_case;
use judge::chat::{default_escalate_model, family};
use judge::question::{Question, parse_questions};
use judge::seat::{Receipt, Rung, Seat, SeatDeps};
use judge::{Spend, SpendLedger};
use kernel::Signal;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn settings(judge: Value) -> JudgeSettings {
    judge_settings(json!({"judge": judge}).as_object().unwrap())
}

fn yes_no() -> Vec<Question> {
    parse_questions(&json!({"q": {"type": "yesno", "instructions": "Does the code show the bug?"}})).unwrap()
}

fn choice() -> Vec<Question> {
    parse_questions(
        &json!({"q": {"type": "choice", "instructions": "Is the memory still true?",
        "criteria": {"supported": "still true", "stale": "partly outdated", "contradicted": "false"}}}),
    )
    .unwrap()
}

/// A usage ledger: what was reserved and settled, an optional cost cap, and a refusal once `admit` calls were.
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

    fn reserve(&self, id: &str) -> Result<Value, String> {
        let mut reserved = self.reserved.lock().unwrap();
        if self.admit.is_some_and(|admit| reserved.len() >= admit) {
            return Err("the session's cost cap is reached (max_cost_usd)".into());
        }
        reserved.push(id.to_string());
        Ok(json!({"id": id}))
    }

    fn settle(&self, reservation: &Value, status: &str, spend: &Spend, _wall_ms: f64) {
        let id = reservation["id"].as_str().unwrap().to_string();
        self.settled.lock().unwrap().push((id, status.to_string(), spend.cost));
    }
}

struct Rig {
    transport: Arc<FakeTransport>,
    chat: Arc<FakeChat>,
    receipts: Arc<Mutex<Vec<Receipt>>>,
    seat: Seat,
}

fn build_rig(
    judge: Value,
    subq_key: Option<&str>,
    jev_key: Option<&str>,
    chat: Vec<Result<Value, String>>,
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
    deps.on_receipt = Some(Arc::new(move |r: &Receipt| log.lock().unwrap().push(r.clone())));
    let seat = Seat::new(settings(judge), deps);
    Rig {
        transport,
        chat,
        receipts,
        seat,
    }
}

fn rig_with(
    mut judge: Value,
    jev_key: Option<&str>,
    chat: Vec<Result<Value, String>>,
    ledger: Option<Arc<Ledger>>,
) -> Rig {
    if let Some(obj) = judge.as_object_mut()
        && !obj.contains_key("provider")
    {
        obj.insert("provider".into(), json!(["jev", "d1"]));
    }
    build_rig(judge, None, jev_key, chat, ledger)
}

fn rig(judge: Value) -> Rig {
    rig_with(judge, Some("jev"), Vec::new(), None)
}

const D1: &str = "http://d1.test:18091";

#[test]
fn judge_jev_answers_first_in_system_one_with_a_bearer_key() {
    let r = rig(json!({}));
    r.transport
        .script("/systemone", vec![ok(jev_yes_no(0.97, Some(0.0004)))]);
    let verdict = r
        .seat
        .decide("FINDING: x\nCODE: y", &yes_no(), Some("finding"), &Signal::new());
    assert_eq!(verdict.rung, Rung::First);
    assert_eq!(
        (verdict.backend.as_deref(), verdict.model.as_deref()),
        (Some("jev"), Some("jev-1.13"))
    );
    assert_eq!(verdict.answers[0].1.value, json!(true));
    assert!((verdict.answers[0].1.confidence - 0.97).abs() < 1e-9);
    let sent = r.transport.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, "http://jev.test/v1/systemone");
    assert!(
        sent[0]
            .headers
            .contains(&("authorization".into(), format!("Bearer {}", fake_key("jev"))))
    );
    assert_eq!(
        sent[0].body,
        json!({"state": "FINDING: x\nCODE: y", "model": "jev-latest",
            "questions": {"q": {"type": "noul", "instructions": "Does the code show the bug?"}}})
    );
    let json = verdict.to_json(Some("finding"));
    assert_eq!(
        (json["calls"].clone(), json["cost_usd"].clone()),
        (json!(1), json!(0.0004))
    );
    assert_eq!(json["receipts"][0]["input_tokens"], 400);
    // The receipt reached the session's usage rows, and never the key.
    assert_eq!(r.receipts.lock().unwrap().len(), 1);
    assert!(!json.to_string().contains(&fake_key("jev")));
}

#[test]
fn judge_falls_back_to_d1_without_a_jev_key_and_sends_nothing_to_jev() {
    let r = rig_with(json!({"d1": {"url": D1}}), None, Vec::new(), None);
    r.transport.script("/decide", vec![ok(d1_choice("stale", 0.93))]);
    let verdict = r.seat.decide("MEMORY: a\nEVIDENCE: b", &choice(), None, &Signal::new());
    assert_eq!((verdict.rung, verdict.backend.as_deref()), (Rung::First, Some("d1")));
    assert_eq!(verdict.answers[0].1.value, json!("stale"));
    assert_eq!(r.transport.urls(), [format!("{D1}/decide")]);
    let sent = &r.transport.sent()[0];
    assert_eq!(sent.body["text"], "MEMORY: a\nEVIDENCE: b");
    assert_eq!(sent.body["questions"]["q"]["criteria"]["stale"], "partly outdated");
    assert_eq!(verdict.receipts[0].status, "skipped");
    assert!(
        verdict.receipts[0]
            .error
            .as_deref()
            .unwrap()
            .contains("TYPESAFE_API_KEY")
    );
    // Only calls that went out are usage rows; d1 costs nothing.
    let rows = r.receipts.lock().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].spend.cost, Some(0.0));
}

#[test]
fn judge_falls_back_on_errors_timeouts_and_bad_answers() {
    for failure in [
        status(500, None),
        status(401, None),
        Err(TransportError::Timeout),
        Err(TransportError::Failed),
        ok(json!({"answers": {"q": {"noul": 1.7}}})),
        ok(json!({"answers": {}})),
    ] {
        let r = rig(json!({"d1": {"url": D1}}));
        r.transport.script("/systemone", vec![failure]);
        r.transport
            .script("/decide", vec![ok(json!({"answers": {"q": {"noul": 0.1}}}))]);
        let verdict = r.seat.decide("s", &yes_no(), None, &Signal::new());
        assert_eq!(verdict.backend.as_deref(), Some("d1"), "{:?}", verdict.receipts);
        assert_eq!(verdict.answers[0].1.value, json!(false));
        assert_eq!(verdict.receipts[0].status, "failed");
        assert_eq!(r.transport.sent().len(), 2, "no retry");
    }
}

#[test]
fn judge_retries_once_only_after_a_retry_after_and_each_try_has_a_receipt() {
    let r = rig(json!({"d1": {"url": D1}}));
    r.transport
        .script("/systemone", vec![status(503, Some("0")), ok(jev_yes_no(0.9, None))]);
    let verdict = r.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(verdict.backend.as_deref(), Some("jev"));
    let statuses: Vec<_> = verdict.receipts.iter().map(|r| r.status).collect();
    assert_eq!(statuses, ["failed", "succeeded"]);
    assert_eq!(verdict.receipts[0].error.as_deref(), Some("HTTP 503"));

    // Twice throttled: one retry, then d1.
    let r = rig(json!({"d1": {"url": D1}}));
    r.transport
        .script("/systemone", vec![status(429, Some("0")), status(429, Some("0"))]);
    r.transport
        .script("/decide", vec![ok(json!({"answers": {"q": {"noul": 0.95}}}))]);
    let verdict = r.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(verdict.backend.as_deref(), Some("d1"));
    assert_eq!(
        r.transport.urls().iter().filter(|u| u.ends_with("/systemone")).count(),
        2
    );

    // A wait over the cap, as seconds or as an HTTP date, is not retried; an HTTP date already past is no wait.
    for (after, calls) in [
        ("3600", 1),
        ("Fri, 01 Jan 2100 00:00:00 GMT", 1),
        ("Wed, 21 Oct 2026 07:28:00 GMT", 2),
    ] {
        let r = rig(json!({"d1": {"url": D1}}));
        r.transport
            .script("/systemone", vec![status(429, Some(after)), status(429, Some(after))]);
        r.transport
            .script("/decide", vec![ok(json!({"answers": {"q": {"noul": 0.95}}}))]);
        r.seat.decide("s", &yes_no(), None, &Signal::new());
        assert_eq!(
            r.transport.urls().iter().filter(|u| u.ends_with("/systemone")).count(),
            calls,
            "{after}"
        );
    }
}

#[test]
fn judge_falls_back_to_the_chat_model_then_abstains() {
    let mut r = rig_with(
        json!({"fallbackModel": "openai/gpt-5-mini", "d1": {"url": D1}}),
        Some("jev"),
        vec![Ok(json!({"q": {"value": true, "confidence": 0.8}}))],
        None,
    );
    r.transport.script("/systemone", vec![status(500, None)]);
    r.transport.script("/decide", vec![Err(TransportError::Timeout)]);
    let verdict = r.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(
        (verdict.rung, verdict.backend.as_deref(), verdict.model.as_deref()),
        (Rung::First, Some("chat"), Some("openai/gpt-5-mini"))
    );
    assert_eq!(r.chat.models(), ["openai/gpt-5-mini"]);
    // The chat rung's closed answer set is its `answer` tool's schema.
    let asked = r.chat.asked.lock().unwrap()[0].1.clone();
    let system = serde_json::to_string(&asked.messages[0]).unwrap();
    assert!(
        system.contains(r#""name":"answer""#) && system.contains(r#""type":"boolean""#),
        "{system}"
    );
    assert_eq!(verdict.to_json(None)["cost_usd"], json!(0.002));

    // Nothing configured: abstained, with the reason.
    r = rig_with(json!({"provider": []}), None, Vec::new(), None);
    let verdict = r.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(verdict.rung, Rung::Abstained);
    assert!(verdict.answers.is_empty());
    assert!(verdict.reason.unwrap().contains("no judge backend is configured"));
    // Configured but failing: abstained after trying each.
    let r = rig(json!({"d1": {"url": D1}}));
    r.transport.script("/systemone", vec![status(500, None)]);
    r.transport.script("/decide", vec![status(500, None)]);
    let verdict = r.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(
        (verdict.rung, verdict.reason.as_deref()),
        (Rung::Abstained, Some("no judge backend answered"))
    );
    assert_eq!(verdict.to_json(None)["abstained"], true);
}

#[test]
fn judge_escalates_an_unsure_answer_to_another_family_else_marks_it_for_review() {
    // Jev at 0.6 is under its 0.75 threshold: the escalation model answers.
    let r = rig_with(
        json!({"escalateModel": "anthropic/claude-haiku-5-5"}),
        Some("jev"),
        vec![Ok(json!({"q": {"value": false, "confidence": 0.9}}))],
        None,
    );
    r.transport.script("/systemone", vec![ok(jev_yes_no(0.6, None))]);
    let verdict = r.seat.decide("s", &yes_no(), Some("finding"), &Signal::new());
    assert_eq!(verdict.rung, Rung::Escalated);
    assert_eq!(verdict.answers[0].1.value, json!(false));
    assert_eq!(verdict.model.as_deref(), Some("anthropic/claude-haiku-5-5"));
    assert!(verdict.receipts[1].escalation);
    assert_eq!(verdict.reason.as_deref(), Some("confidence under 0.75 (jev)"));

    // No escalation model (no setting, no session model): review, with Jev's answer.
    let r = rig(json!({}));
    r.transport.script("/systemone", vec![ok(jev_yes_no(0.6, None))]);
    let verdict = r.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(verdict.rung, Rung::Review);
    assert_eq!(verdict.answers[0].1.value, json!(true));
    assert_eq!(verdict.to_json(None)["review"], true);
    assert!(verdict.reason.unwrap().contains("no escalation model"));

    // The escalation model failing: review.
    let r = rig_with(
        json!({"escalateModel": "anthropic/claude-haiku-5-5"}),
        Some("jev"),
        vec![Err("connection refused".into())],
        None,
    );
    r.transport.script("/systemone", vec![ok(jev_yes_no(0.4, None))]);
    let verdict = r.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(verdict.rung, Rung::Review);
    assert!(verdict.reason.unwrap().contains("gave no answer"));
}

#[test]
fn judge_never_escalates_to_the_family_that_answered() {
    // The fallback model answered unsure (a chat threshold set); the escalation model is the same family: review.
    let r = rig_with(
        json!({"provider": [], "fallbackModel": "claude-code/claude-opus-5-5",
            "escalateModel": "anthropic/claude-haiku-5-5", "thresholds": {"chat": 0.9}}),
        None,
        vec![Ok(json!({"q": {"value": true, "confidence": 0.5}}))],
        None,
    );
    let verdict = r.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(verdict.rung, Rung::Review);
    assert!(verdict.reason.unwrap().contains("same family"));
    assert_eq!(r.chat.models(), ["claude-code/claude-opus-5-5"]);
    assert_eq!(family("claude-subscription/claude-opus-5-5"), "claude");
    assert_eq!(family("openai/gpt-5.5"), "gpt");
    assert_eq!(family("jev-1.13"), "jev");
}

#[test]
fn judge_thresholds_follow_the_kind_then_the_backend() {
    let r = rig(json!({"thresholds": {"jev": 0.5, "memory": {"jev": 0.95}}}));
    assert_eq!(r.seat.threshold(Some("memory"), "jev"), Some(0.95));
    assert_eq!(r.seat.threshold(Some("finding"), "jev"), Some(0.5));
    assert_eq!(r.seat.threshold(None, "d1"), Some(0.85));
    assert_eq!(r.seat.threshold(None, "chat"), None);
    r.transport
        .script("/systemone", vec![ok(jev_yes_no(0.9, None)), ok(jev_yes_no(0.9, None))]);
    assert_eq!(
        r.seat.decide("s", &yes_no(), Some("memory"), &Signal::new()).rung,
        Rung::Review
    );
    assert_eq!(
        r.seat.decide("s", &yes_no(), Some("finding"), &Signal::new()).rung,
        Rung::First
    );
}

#[test]
fn judge_default_escalation_model_is_the_cheapest_of_the_session_family() {
    assert_eq!(
        default_escalate_model("anthropic/claude-opus-5-5").as_deref(),
        Some("anthropic/claude-haiku-5-5")
    );
    // A subscription has no prices: the family's cheapest model, when the provider serves it.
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

    // From the session model when no escalateModel is set.
    let transport = Arc::new(FakeTransport::default());
    let mut deps = SeatDeps::new(transport, key(Some("jev")), key(None));
    deps.chat = Some(FakeChat::answering(Vec::new()));
    deps.session_model = Some("anthropic/claude-opus-5-5".into());
    let seat = Seat::new(settings(json!({})), deps);
    assert_eq!(seat.escalate_model().as_deref(), Some("anthropic/claude-haiku-5-5"));
}

#[test]
fn judge_budget_passes_over_paid_backends_once_spent() {
    let r = rig(json!({"budgetUsd": 0.001, "d1": {"url": D1}}));
    r.transport
        .script("/systemone", vec![ok(jev_yes_no(0.99, Some(0.002)))]);
    r.transport
        .script("/decide", vec![ok(json!({"answers": {"q": {"noul": 0.99}}}))]);
    assert_eq!(
        r.seat.decide("s", &yes_no(), None, &Signal::new()).backend.as_deref(),
        Some("jev")
    );
    let second = r.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(second.backend.as_deref(), Some("d1"));
    assert!(second.receipts[0].error.as_deref().unwrap().contains("budget"));
    assert_eq!(
        r.transport.urls().iter().filter(|u| u.ends_with("/systemone")).count(),
        1
    );
}

#[test]
fn judge_under_a_budget_jev_without_a_cost_is_used_once_then_passed_over() {
    let r = rig(json!({"budgetUsd": 5, "d1": {"url": D1}}));
    r.transport.script(
        "/systemone",
        vec![ok(jev_yes_no(0.99, None)), ok(jev_yes_no(0.99, None))],
    );
    r.transport
        .script("/decide", vec![ok(json!({"answers": {"q": {"noul": 0.99}}}))]);
    let first = r.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(first.backend.as_deref(), Some("jev"));
    assert_eq!(first.to_json(None)["cost_usd"], Value::Null);
    let second = r.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(second.backend.as_deref(), Some("d1"));
    assert!(second.receipts[0].error.as_deref().unwrap().contains("no cost"));
    // Without a budget an unpriced Jev keeps answering.
    let r = rig(json!({}));
    r.transport.script(
        "/systemone",
        vec![ok(jev_yes_no(0.99, None)), ok(jev_yes_no(0.99, None))],
    );
    for _ in 0..2 {
        assert_eq!(
            r.seat.decide("s", &yes_no(), None, &Signal::new()).backend.as_deref(),
            Some("jev")
        );
    }
}

#[test]
fn judge_call_ceiling_stops_the_seat() {
    let r = rig(json!({"maxCalls": 1, "d1": {"url": D1}}));
    r.transport.script("/systemone", vec![ok(jev_yes_no(0.99, None))]);
    r.seat.decide("s", &yes_no(), None, &Signal::new());
    let verdict = r.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(verdict.rung, Rung::Abstained);
    assert!(verdict.reason.unwrap().contains("judge.maxCalls"));
    assert_eq!(r.transport.sent().len(), 1);
}

#[test]
fn judge_settles_every_call_in_the_usage_ledger() {
    let ledger = Arc::new(Ledger::default());
    let r = rig_with(
        json!({"d1": {"url": D1}}),
        Some("jev"),
        Vec::new(),
        Some(ledger.clone()),
    );
    r.transport.script("/systemone", vec![status(500, None)]);
    r.transport
        .script("/decide", vec![ok(json!({"answers": {"q": {"noul": 0.99}}}))]);
    let verdict = r.seat.decide("s", &yes_no(), None, &Signal::new());
    let settled = ledger.settled.lock().unwrap().clone();
    assert_eq!(settled.len(), 2, "{settled:?}");
    for ((id, _, _), receipt) in settled.iter().zip(&verdict.receipts) {
        assert_eq!(id, &receipt.id);
        assert!(receipt.id.starts_with("judge:"));
    }
    assert_eq!((settled[0].1.as_str(), settled[0].2), ("failed", None));
    // d1 is free: its answer costs zero, never an unpriced call.
    assert_eq!((settled[1].1.as_str(), settled[1].2), ("succeeded", Some(0.0)));
}

#[test]
fn judge_stops_when_the_session_ledger_refuses_and_skips_jev_under_its_cost_cap() {
    // A cost cap; the ledger refuses the third call (the chat model's spend went over the cap).
    let ledger = Arc::new(Ledger {
        cap: Some(0.001),
        admit: Some(2),
        ..Ledger::default()
    });
    let r = rig_with(
        json!({"d1": {"url": D1}, "fallbackModel": "openai/gpt-5-mini"}),
        Some("jev"),
        vec![Ok(json!({"q": {"value": true, "confidence": 0.99}}))],
        Some(ledger),
    );
    r.transport.script("/decide", vec![status(500, None)]);
    // Jev is passed over (it reports no cost); d1 fails; the chat model's $0.002 goes over the cap.
    let first = r.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(first.backend.as_deref(), Some("chat"));
    assert!(first.receipts[0].error.as_deref().unwrap().contains("max_cost_usd"));
    assert!(r.transport.urls().iter().all(|u| !u.ends_with("/systemone")));
    let second = r.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(second.rung, Rung::Abstained);
    assert!(second.reason.unwrap().contains("cost cap"));
}

#[test]
fn judge_d1_waits_for_a_cold_start_then_answers_warm() {
    let r = rig_with(json!({"provider": ["d1"], "d1": {"url": D1}}), None, Vec::new(), None);
    let answer = || ok(json!({"answers": {"q": {"noul": 0.99}}}));
    r.transport.script(
        "/decide",
        vec![answer(), answer(), Err(TransportError::Timeout), answer()],
    );
    for _ in 0..4 {
        r.seat.decide("s", &yes_no(), None, &Signal::new());
    }
    let timeouts: Vec<Duration> = r.transport.sent().iter().map(|s| s.timeout).collect();
    assert_eq!(
        timeouts,
        [15, 3, 3, 15].map(Duration::from_secs),
        "cold, warm, warm (times out), cold again"
    );
}

#[test]
fn judge_abort_ends_the_decision() {
    let r = rig(json!({"d1": {"url": D1}}));
    r.transport.script("/systemone", vec![Err(TransportError::Aborted)]);
    let verdict = r.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(
        (verdict.rung, verdict.reason.as_deref()),
        (Rung::Abstained, Some("aborted"))
    );
    assert_eq!(r.transport.sent().len(), 1, "d1 is not asked after an abort");
}

#[test]
fn judge_a_first_answer_that_disputes_the_callers_is_escalated_like_an_unsure_one() {
    let held = [("q".to_string(), json!(true))];
    // Jev is sure (0.97) the code does not show it, the caller holds yes: the other family settles it.
    let r = rig_with(
        json!({"escalateModel": "anthropic/claude-haiku-5-5"}),
        Some("jev"),
        vec![Ok(json!({"q": {"value": false, "confidence": 0.9}}))],
        None,
    );
    r.transport.script("/systemone", vec![ok(jev_yes_no(0.03, None))]);
    let verdict = r
        .seat
        .decide_expecting("s", &yes_no(), Some("review.finding"), &held, &Signal::new());
    assert_eq!(verdict.rung, Rung::Escalated);
    assert_eq!(verdict.answers[0].1.value, json!(false));
    assert_eq!(
        verdict.reason.as_deref(),
        Some("disputed: q is false, the caller holds true")
    );
    assert_eq!(r.chat.models(), ["anthropic/claude-haiku-5-5"]);

    // Agreeing with the caller, sure: settled at once, nothing escalated.
    let r = rig_with(
        json!({"escalateModel": "anthropic/claude-haiku-5-5"}),
        Some("jev"),
        Vec::new(),
        None,
    );
    r.transport.script("/systemone", vec![ok(jev_yes_no(0.97, None))]);
    let verdict = r.seat.decide_expecting("s", &yes_no(), None, &held, &Signal::new());
    assert_eq!((verdict.rung, verdict.receipts.len()), (Rung::First, 1));
    assert!(r.chat.models().is_empty());

    // A dispute with no model to escalate to: review, with Jev's answer.
    let r = rig(json!({}));
    r.transport.script("/systemone", vec![ok(jev_yes_no(0.03, None))]);
    let verdict = r.seat.decide_expecting("s", &yes_no(), None, &held, &Signal::new());
    assert_eq!(verdict.rung, Rung::Review);
    assert_eq!(verdict.answers[0].1.value, json!(false));
    assert!(verdict.reason.unwrap().starts_with("disputed: q is false"));
}

#[test]
fn judge_jev_priced_by_its_tokens_counts_toward_budgets_and_the_session_cap() {
    let ledger = Arc::new(Ledger {
        cap: Some(1.0),
        ..Ledger::default()
    });
    let r = rig_with(
        json!({"jev": {"pricePerMTok": 2.0}, "budgetUsd": 1.0}),
        Some("jev"),
        Vec::new(),
        Some(ledger),
    );
    r.transport.script(
        "/systemone",
        vec![ok(jev_yes_no(0.97, None)), ok(jev_yes_no(0.97, Some(0.5)))],
    );
    let verdict = r.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(
        verdict.backend.as_deref(),
        Some("jev"),
        "a priced Jev is asked under the cost cap"
    );
    let cost = verdict.receipts[0].spend.cost.unwrap();
    assert!((cost - 442.0 * 2.0 / 1_000_000.0).abs() < 1e-12, "{cost}");
    // A reported cost wins over the price, and Jev stays metered under the budget.
    let second = r.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(second.backend.as_deref(), Some("jev"));
    assert_eq!(second.receipts[0].spend.cost, Some(0.5));
    assert_eq!(settings(json!({"jev": {"pricePerMTok": -1}})).jev_price_per_mtok, None);
}

#[test]
fn judge_retry_after_reads_seconds_and_http_dates() {
    use judge::backend::retry_after;
    // 2026-10-21T07:28:00Z.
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
fn judge_state_is_sent_with_its_secrets_redacted() {
    let r = rig(json!({}));
    r.transport.script("/systemone", vec![ok(jev_yes_no(0.97, None))]);
    let token = ["ghp_FAKE", "0a1B2c3D", "4e5F6g7H", "8i9J0k1L", "2m3N4o5P"].concat();
    let state = format!("QUOTE (.env): GITHUB_TOKEN={token}\nCLAIM: the token is set");
    r.seat.decide(&state, &yes_no(), Some("memory"), &Signal::new());
    let sent = r.transport.sent();
    assert_eq!(
        sent[0].body["state"],
        "QUOTE (.env): GITHUB_TOKEN=[REDACTED:github_token]\nCLAIM: the token is set"
    );
    assert!(!sent[0].body.to_string().contains(&token));
}

#[test]
fn judge_subq_answers_first_by_default_and_prices_input_tokens_at_default_rate() {
    let r = build_rig(json!({}), Some("subq"), Some("jev"), Vec::new(), None);
    r.transport.script(
        "subq.test/v1/systemone",
        vec![
            ok(json!({
                "answers": {"q": {"noul": 0.92}},
                "model": "subq-snap-1.3",
                "usage": {"input_tokens": 10_000, "output_tokens": 500}
            })),
            ok(subq_yes_no(0.95, 10_000, Some(0.0025))),
        ],
    );
    let first = r.seat.decide("STATE", &yes_no(), Some("finding"), &Signal::new());
    assert_eq!(
        (first.rung, first.backend.as_deref(), first.model.as_deref()),
        (Rung::First, Some("subq"), Some("subq-snap-1.3"))
    );
    assert!(
        (first.receipts[0].spend.cost.unwrap() - 0.0004).abs() < 1e-12,
        "10k input tokens at $0.04/1M with free output tokens"
    );
    let sent = r.transport.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, "http://subq.test/v1/systemone");
    assert_eq!(sent[0].body["model"], "subq-snap-1.3");
    assert!(
        sent[0]
            .headers
            .contains(&("authorization".into(), format!("Bearer {}", fake_key("subq"))))
    );

    let second = r.seat.decide("STATE", &yes_no(), Some("finding"), &Signal::new());
    assert_eq!(second.receipts[0].spend.cost, Some(0.0025));

    let custom = build_rig(
        json!({"subq": {"model": "subq-snap-latest", "pricePerMTok": 0.08}}),
        Some("subq"),
        None,
        Vec::new(),
        None,
    );
    custom
        .transport
        .script("subq.test/v1/systemone", vec![ok(subq_yes_no(0.9, 10_000, None))]);
    let third = custom.seat.decide("STATE", &yes_no(), None, &Signal::new());
    assert_eq!(custom.transport.sent()[0].body["model"], "subq-snap-latest");
    assert!((third.receipts[0].spend.cost.unwrap() - 0.0008).abs() < 1e-12);

    let subq_by_url = HttpRequest {
        method: "POST".into(),
        url: "https://api.subq.ai/v1/systemone".into(),
        headers: Vec::new(),
        body: Some(json!({"state": "a", "model": "custom-model"}).to_string().into_bytes()),
    };
    let subq_by_model = HttpRequest {
        method: "POST".into(),
        url: "http://127.0.0.1:8080/v1/systemone".into(),
        headers: Vec::new(),
        body: Some(json!({"state": "b", "model": "subq-snap-1.3"}).to_string().into_bytes()),
    };
    let jev_req = HttpRequest {
        method: "POST".into(),
        url: "https://api.typesafe.ai/v1/systemone".into(),
        headers: Vec::new(),
        body: Some(json!({"state": "c", "model": "jev-latest"}).to_string().into_bytes()),
    };
    assert_eq!(wire_case(&subq_by_url).unwrap().0, "subq");
    assert_eq!(wire_case(&subq_by_model).unwrap().0, "subq");
    assert_eq!(wire_case(&jev_req).unwrap().0, "jev");
}

#[test]
fn judge_subq_falls_back_through_jev_d1_and_chat() {
    let r = build_rig(
        json!({"d1": {"url": D1}, "fallbackModel": "openai/gpt-5-mini"}),
        Some("subq"),
        Some("jev"),
        vec![Ok(json!({"q": {"value": true, "confidence": 0.9}}))],
        None,
    );
    r.transport.script(
        "subq.test/v1/systemone",
        vec![status(500, None), status(500, None), status(500, None)],
    );
    r.transport.script(
        "jev.test/v1/systemone",
        vec![ok(jev_yes_no(0.95, None)), status(500, None), status(500, None)],
    );
    r.transport.script(
        "/decide",
        vec![ok(json!({"answers": {"q": {"noul": 0.05}}})), status(500, None)],
    );

    let v1 = r.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!((v1.rung, v1.backend.as_deref()), (Rung::First, Some("jev")));

    let v2 = r.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!((v2.rung, v2.backend.as_deref()), (Rung::First, Some("d1")));

    let v3 = r.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!((v3.rung, v3.backend.as_deref()), (Rung::First, Some("chat")));
    let backends: Vec<&str> = v3.receipts.iter().map(|r| r.backend.as_str()).collect();
    assert_eq!(backends, ["subq", "jev", "d1", "chat"]);
}

#[test]
fn judge_subq_respects_budget_usd_and_session_cost_cap() {
    let r = build_rig(
        json!({"budgetUsd": 0.001, "d1": {"url": D1}}),
        Some("subq"),
        None,
        Vec::new(),
        None,
    );
    r.transport
        .script("subq.test/v1/systemone", vec![ok(subq_yes_no(0.95, 25_000, None))]);
    r.transport
        .script("/decide", vec![ok(json!({"answers": {"q": {"noul": 0.95}}}))]);

    let first = r.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(first.backend.as_deref(), Some("subq"));
    assert!((first.receipts[0].spend.cost.unwrap() - 0.001).abs() < 1e-12);

    let second = r.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(second.backend.as_deref(), Some("d1"));
    assert!(second.receipts[0].error.as_deref().unwrap().contains("budget"));

    let ledger = Arc::new(Ledger {
        cap: Some(0.05),
        ..Default::default()
    });
    let capped = build_rig(json!({}), Some("subq"), None, Vec::new(), Some(ledger.clone()));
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
fn judge_subq_handles_zero_indexed_score_and_529_retry_after() {
    let r = build_rig(json!({}), Some("subq"), None, Vec::new(), None);
    r.transport.script(
        "subq.test/v1/systemone",
        vec![
            status(529, Some("0")),
            ok(json!({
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
            })),
        ],
    );
    let questions = parse_questions(&json!({
        "s": {"type": "score", "instructions": "How strong?", "levels": ["none", "weak", "strong"]}
    }))
    .unwrap();
    let verdict = r.seat.decide("state", &questions, None, &Signal::new());
    assert_eq!((verdict.rung, verdict.backend.as_deref()), (Rung::First, Some("subq")));
    assert_eq!(verdict.answers[0].1.value, json!(2));
    assert_eq!(verdict.receipts.len(), 2);
    assert_eq!(verdict.receipts[0].error.as_deref(), Some("HTTP 529"));
    assert_eq!(verdict.receipts[1].status, "succeeded");
}

#[test]
fn judge_subq_refuses_same_family_escalation_and_escalates_cross_family() {
    assert_eq!(family("subq-snap-1.3"), "subq");
    assert_eq!(family("subq/subq-savant-1.4"), "subq");

    let same = build_rig(
        json!({"escalateModel": "subq/subq-savant-1.4"}),
        Some("subq"),
        None,
        vec![Ok(json!({"q": {"value": true, "confidence": 0.99}}))],
        None,
    );
    same.transport
        .script("subq.test/v1/systemone", vec![ok(subq_yes_no(0.60, 400, None))]);
    let review = same.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(review.rung, Rung::Review);
    assert!(review.reason.as_deref().unwrap().contains("same family"));
    assert!(same.chat.models().is_empty());

    let cross = build_rig(
        json!({"escalateModel": "anthropic/claude-haiku-5-5"}),
        Some("subq"),
        None,
        vec![Ok(json!({"q": {"value": false, "confidence": 0.99}}))],
        None,
    );
    cross
        .transport
        .script("subq.test/v1/systemone", vec![ok(subq_yes_no(0.60, 400, None))]);
    let escalated = cross.seat.decide("s", &yes_no(), None, &Signal::new());
    assert_eq!(escalated.rung, Rung::Escalated);
    assert_eq!(cross.chat.models(), ["anthropic/claude-haiku-5-5"]);
}
