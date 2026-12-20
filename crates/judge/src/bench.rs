//! `ultron judge bench`: labelled cases asked of each backend directly (no fallback, no
//! escalation), interleaved so the backends see the same conditions, under the seat's call ceiling
//! and budget; accuracy per kind, latency and spend. A backend stops at its first failure (nothing
//! is retried but what a `retry-after` allows).
//!
//! A cases file is `{"questions": {<kind>: <question spec>}, "cases": [{"q": <kind>, "gold":
//! <answer>, "text"}]}`; `gold` is a label, a bool (yes/no), a level or a number
//! (`crates/judge/tests/data/judgebench.json`).

use crate::question::{Question, parse_questions};
use crate::seat::Seat;
use kernel::Signal;
use std::collections::BTreeMap;
use ultron_json::{JsonValue, json_object};

pub struct Case {
    pub kind: String,
    pub gold: JsonValue,
    pub text: String,
}

pub struct Bench {
    /// One question per kind, named by its kind.
    pub questions: BTreeMap<String, Question>,
    pub cases: Vec<Case>,
}

fn parse_case(
    idx: usize,
    case: &JsonValue,
    questions: &BTreeMap<String, Question>,
) -> Result<Case, String> {
    let kind = case
        .get("q")
        .and_then(JsonValue::as_str)
        .filter(|name| questions.contains_key(*name));
    let case_text = case
        .get("text")
        .and_then(JsonValue::as_str)
        .filter(|content| !content.trim().is_empty());
    let gold = case.get("gold").filter(|val| !val.is_null());

    match (kind, case_text, gold) {
        (Some(kind), Some(case_text), Some(gold)) => Ok(Case {
            kind: kind.to_string(),
            gold: gold.clone(),
            text: case_text.to_string(),
        }),
        _ => Err(format!(
            "cases[{idx}] needs q (a question's name), gold and text"
        )),
    }
}

/// A cases file.
pub fn load(text: &str) -> Result<Bench, String> {
    let file = ultron_json::parse(text).map_err(|err| format!("not JSON: {err}"))?;
    let raw_questions = file.get("questions").unwrap_or(&JsonValue::Null);
    let questions: BTreeMap<String, Question> = parse_questions(raw_questions)?
        .into_iter()
        .map(|question| (question.name.clone(), question))
        .collect();

    let raw_cases = file
        .get("cases")
        .and_then(JsonValue::as_array)
        .filter(|items| !items.is_empty())
        .ok_or("cases must be a nonempty list")?;

    let cases = raw_cases
        .iter()
        .enumerate()
        .map(|(idx, case)| parse_case(idx, case, &questions))
        .collect::<Result<Vec<_>, String>>()?;

    Ok(Bench { questions, cases })
}

/// One backend's run.
#[derive(Default)]
pub struct Run {
    pub backend: String,
    /// The model that answered (the last one named).
    pub model: Option<String>,
    /// `(kind, correct, asked)`.
    pub kinds: BTreeMap<String, (usize, usize)>,
    pub ms: Vec<f64>,
    pub tokens: u64,
    /// `None` once any answer's cost is unknown.
    pub cost: Option<f64>,
    /// `(kind, gold, got, confidence)` of each wrong answer.
    pub wrong: Vec<(String, JsonValue, JsonValue, f64)>,
    /// Why it stopped early.
    pub stopped: Option<String>,
}

fn record_case_reply(
    run: &mut Run,
    case: &Case,
    reply: crate::backend::Reply,
    receipts: &[crate::seat::Receipt],
) {
    let answer = &reply.answers[0];
    let tally = run.kinds.entry(case.kind.clone()).or_default();
    tally.1 += 1;

    if answer.value == case.gold {
        tally.0 += 1;
    } else {
        run.wrong.push((
            case.kind.clone(),
            case.gold.clone(),
            answer.value.clone(),
            answer.confidence,
        ));
    }

    let sent_ms = receipts
        .iter()
        .filter(|receipt| receipt.sent())
        .map(|receipt| receipt.ms);
    run.ms.extend(sent_ms);
    run.tokens += reply.spend.input_tokens.unwrap_or(0) + reply.spend.output_tokens.unwrap_or(0);
    run.cost = run.cost.zip(reply.spend.cost).map(|(acc, cost)| acc + cost);
    run.model = Some(reply.model);
}

/// Ask every case of `bench` (the first `limit`) of each of `backends`.
pub fn run(
    seat: &Seat,
    bench: &Bench,
    backends: &[String],
    limit: Option<usize>,
    signal: &Signal,
) -> Vec<Run> {
    let mut runs: Vec<Run> = backends
        .iter()
        .map(|backend| Run {
            backend: backend.clone(),
            cost: Some(0.0),
            ..Run::default()
        })
        .collect();

    for case in bench.cases.iter().take(limit.unwrap_or(usize::MAX)) {
        let question = &bench.questions[&case.kind];
        for run in runs.iter_mut().filter(|item| item.stopped.is_none()) {
            let (outcome, receipts) =
                seat.ask(&run.backend, &case.text, std::slice::from_ref(question), signal);
            match outcome {
                Ok(reply) => record_case_reply(run, case, reply, &receipts),
                Err(reason) => run.stopped = Some(reason),
            }
        }
    }

    runs
}

/// The value at `quantile` (0..=1) of sorted `ms`, as the judgebench script reads it.
fn percentile(ms: &[f64], quantile: f64) -> f64 {
    let index = ((ms.len() as f64 * quantile) as usize)
        .saturating_sub(1)
        .min(ms.len() - 1);
    ms[index]
}

fn shown(value: &JsonValue) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_string)
}

/// The report's lines.
pub fn report(runs: &[Run]) -> Vec<String> {
    let mut lines = Vec::new();
    for run in runs {
        let (correct, asked) = run
            .kinds
            .values()
            .fold((0, 0), |(acc_ok, acc_total), (kind_ok, kind_total)| {
                (acc_ok + kind_ok, acc_total + kind_total)
            });

        let mut line = format!(
            "{} ({}): accuracy {correct}/{asked}",
            run.backend,
            run.model.as_deref().unwrap_or("no answer")
        );
        for (kind, (kind_ok, kind_total)) in &run.kinds {
            line.push_str(&format!(" {kind} {kind_ok}/{kind_total}"));
        }

        if !run.ms.is_empty() {
            let mut sorted_ms = run.ms.clone();
            sorted_ms.sort_by(f64::total_cmp);
            line.push_str(&format!(
                " | latency p50 {:.0} ms p95 {:.0} ms max {:.0} ms",
                percentile(&sorted_ms, 0.5),
                percentile(&sorted_ms, 0.95),
                sorted_ms[sorted_ms.len() - 1]
            ));
        }
        if run.tokens > 0 {
            line.push_str(&format!(" | tokens {}", run.tokens));
        }
        line.push_str(&match run.cost {
            Some(cost) => format!(" | cost ${cost:.4}"),
            None => " | cost unknown".into(),
        });
        lines.push(line);

        for (kind, gold, got, confidence) in &run.wrong {
            lines.push(format!(
                "   wrong {kind}: gold {} got {} conf {confidence:.2}",
                shown(gold),
                shown(got)
            ));
        }
        if let Some(reason) = &run.stopped {
            lines.push(format!("   stopped: {reason}"));
        }
    }
    lines
}

/// A one-question check that `backend` answers (the setup wizard's probe): its model and latency,
/// or why not. It is one real call.
pub fn probe(seat: &Seat, backend: &str, signal: &Signal) -> Result<String, String> {
    let questions = parse_questions(&json_object! {
        "ok" => json_object! {
            "type" => "yesno",
            "instructions" => "Does the text say the service is reachable?",
        },
    })?;
    let (outcome, receipts) = seat.ask(backend, "The service is reachable.", &questions, signal);
    let reply = outcome?;
    let ms = receipts
        .iter()
        .filter(|receipt| receipt.sent())
        .map(|receipt| receipt.ms)
        .sum::<f64>();
    Ok(format!("{} answered in {ms:.0} ms", reply.model))
}

/// The judgebench cases (`src/judgebench.json`), the frozen set the judge seat is scored on.
pub const CASES: &str = include_str!("judgebench.json");
