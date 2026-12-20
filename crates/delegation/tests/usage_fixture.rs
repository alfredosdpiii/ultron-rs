//! Replays fixtures/usage.json (recorded by fixtures/generate-usage.mjs from usage.ts): every scripted ledger
//! session must return the same results and errors and leave the same stored document after every step, as JSON
//! text (key order included); invalid stored documents fail with the same messages; the env limits and the budget
//! line match.

use crate::common::JsonExt;
use delegation::usage::{
    Measurement, Remaining, Reservation, ReserveRequest, UsageLedger, UsageLimits, UsageOptions,
    budget_line, limits_from_env,
};
use kernel::store::DocumentStore;
use std::path::Path;
use std::sync::{Arc, Mutex};
use ultron_json::{JsonMap as Map, JsonValue as Value};

fn fixture() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/usage.json");
    ultron_json::from_json_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

struct Shared(Arc<Mutex<Option<Value>>>);

impl DocumentStore for Shared {
    fn read(&self) -> Result<Option<Value>, String> {
        Ok(self.0.lock().unwrap().clone())
    }
    fn write(&self, document: &Value) -> Result<(), String> {
        *self.0.lock().unwrap() = Some(document.clone());
        Ok(())
    }
}

fn float(value: &Value) -> Option<f64> {
    match value {
        Value::String(text) if text == "NaN" => Some(f64::NAN),
        other => other.as_f64(),
    }
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(String::from)
}

fn limits(options: &Value) -> UsageLimits {
    let limits = options.at("limits");
    let integer = |key: &str| limits.at(key).as_u64();
    UsageLimits {
        max_admitted_tasks: integer("maxAdmittedTasks"),
        max_wall_ms: integer("maxWallMs"),
        max_cost_usd: limits.at("maxCostUsd").as_f64(),
        max_total_tokens: integer("maxTotalTokens"),
        max_total_turns: integer("maxTotalTurns"),
        default_max_total_tokens: integer("defaultMaxTotalTokens"),
        ..UsageLimits::default()
    }
}

fn request(value: &Value) -> ReserveRequest {
    ReserveRequest {
        kind: value.at("kind").as_str().unwrap_or_default().into(),
        root_id: text(value.at("rootId")),
        task_id: text(value.at("taskId")),
        parent_task_id: text(value.at("parentTaskId")),
        request_key: text(value.at("requestKey")),
        budget_id: text(value.at("budgetId")),
        timeout_ms: float(value.at("timeoutMs")),
        deadline_at: float(value.at("deadlineAt")),
        model_backed: value.at("modelBacked").as_bool(),
        ..ReserveRequest::default()
    }
}

fn measurement(value: &Value) -> Option<Measurement> {
    value.is_object().then(|| Measurement {
        input_tokens: float(value.at("inputTokens")),
        output_tokens: float(value.at("outputTokens")),
        total_tokens: float(value.at("totalTokens")),
        cost: float(value.at("cost")),
        wall_ms: float(value.at("wallMs")),
    })
}

fn remaining(value: &Remaining) -> Value {
    json!({ "turnsLeft": value.turns_left, "tokensLeft": value.tokens_left, "tokenCap": value.token_cap })
}

fn outcome(result: Result<Value, String>) -> Value {
    match result {
        Ok(value) => json!({ "ok": value }),
        Err(error) => json!({ "error": error }),
    }
}

#[test]
fn delegation_usage_sessions_match_the_typescript_ledger() {
    for session in fixture().at("sessions").as_array().unwrap() {
        let name = session.at("name").as_str().unwrap();
        let options = &session.at("options");
        let now = Arc::new(Mutex::new(1_000.0));
        let clock = now.clone();
        let counter = Arc::new(Mutex::new(0));
        let refused = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = refused.clone();
        let document = Arc::new(Mutex::new(
            Some(session.at("initial").clone()).filter(|v| !v.is_null()),
        ));
        let ledger = UsageLedger::new(
            Box::new(Shared(document.clone())),
            UsageOptions {
                limits: limits(options),
                detailed_roots: options
                    .at("detailedRoots")
                    .as_u64()
                    .map_or(50, |n| n as usize),
                now: Arc::new(move || *clock.lock().unwrap()),
                on_refused: Some(Arc::new(move |reason: &str| {
                    sink.lock().unwrap().push(reason.into())
                })),
                ids: Box::new(move || {
                    let mut n = counter.lock().unwrap();
                    *n += 1;
                    format!("id-{n}")
                }),
                ..UsageOptions::default()
            },
        )
        .unwrap();
        let mut reservations: Vec<Reservation> = Vec::new();
        for op in session.at("ops").as_array().unwrap() {
            let step = op.at("step").as_array().unwrap();
            let args = &step[1..];
            let root = |i: usize| args.get(i).and_then(Value::as_str);
            let got = match step[0].as_str().unwrap() {
                "advance" => {
                    let mut now = now.lock().unwrap();
                    *now += args[0].as_f64().unwrap();
                    Ok(json!(*now as i64))
                }
                "reserve" => ledger.reserve(&request(&args[0])).map(|r| {
                    reservations.push(r.clone());
                    r.0
                }),
                "settle" => {
                    let reservation = &reservations[args[0].as_u64().unwrap() as usize];
                    let status = args[1].at("status").as_str();
                    ledger
                        .settle(
                            reservation,
                            status,
                            measurement(args[1].at("usage")).as_ref(),
                        )
                        .map(|()| Value::Null)
                }
                "status" => ledger.status(root(0)),
                "recordTurn" => ledger
                    .record_turn(
                        root(0),
                        float(args[1].at("totalTokens")),
                        float(args[1].at("cost")),
                    )
                    .map(|()| Value::Null),
                "exhaustion" => ledger.budget_exhaustion(root(0)).map(|e| {
                    e.map_or(
                        Value::Null,
                        |e| json!({ "kind": e.kind, "reason": e.reason }),
                    )
                }),
                "remaining" => ledger.remaining(root(0)).map(|r| remaining(&r)),
                "reconcile" => {
                    let active: Vec<String> = args[0]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter_map(text)
                        .collect();
                    ledger.reconcile(&active).map(|()| Value::Null)
                }
                "import" => {
                    let calls: Vec<(f64, Measurement, Option<String>)> = args[2]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|c| {
                            (
                                c.at("at").as_f64().unwrap(),
                                measurement(c.at("usage")).unwrap(),
                                text(c.at("status")),
                            )
                        })
                        .collect();
                    ledger
                        .import_history(root(0).unwrap(), root(1).unwrap(), &calls)
                        .map(|()| Value::Null)
                }
                "ready" => ledger.ready().map(|()| Value::Null),
                other => panic!("unknown op {other}"),
            };
            let mut want: Map = op.as_object().unwrap().clone();
            want.remove("step");
            let stored = want.remove("document").unwrap();
            assert_eq!(
                outcome(got).to_string(),
                Value::Object(want).to_string(),
                "{name}: {}",
                op.at("step")
            );
            let ours = document.lock().unwrap().clone().unwrap_or(Value::Null);
            assert_eq!(
                ours.to_string(),
                stored.to_string(),
                "{name}: document after {}",
                op.at("step")
            );
        }
        assert_eq!(
            &json!(*refused.lock().unwrap()),
            session.at("refused"),
            "{name}: refusals"
        );
    }
}

#[test]
fn delegation_usage_invalid_documents_fail_like_typescript() {
    for case in fixture().at("invalid").as_array().unwrap() {
        let document = Arc::new(Mutex::new(Some(case.at("document").clone())));
        let ledger = UsageLedger::new(Box::new(Shared(document)), UsageOptions::default()).unwrap();
        let got = outcome(ledger.ready().map(|()| Value::Null));
        let mut want = case.clone();
        want.as_object_mut().unwrap().remove("document");
        assert_eq!(got, want, "{}", case.at("document"));
    }
}

#[test]
fn delegation_usage_limits_from_env_and_budget_line_match() {
    let fixture = fixture();
    for case in fixture.at("env").as_array().unwrap() {
        let vars = case.at("vars").clone();
        let got = limits_from_env(
            &|key| vars.at(key).as_str().map(String::from),
            case.at("settings"),
        );
        let mut want = Map::new();
        let mut put = |key: &str, value: Option<Value>| {
            if let Some(value) = value {
                want.insert(key.into(), value);
            }
        };
        put("maxAdmittedTasks", got.max_admitted_tasks.map(Value::from));
        put("maxWallMs", got.max_wall_ms.map(Value::from));
        put("maxCostUsd", got.max_cost_usd.map(|c| json!(c)));
        put("maxTotalTokens", got.max_total_tokens.map(Value::from));
        put(
            "defaultMaxTotalTokens",
            got.default_max_total_tokens.map(Value::from),
        );
        put("maxTotalTurns", got.max_total_turns.map(Value::from));
        let expected: Map = case.at("limits").as_object().unwrap().clone();
        assert_eq!(
            Value::Object(want),
            Value::Object(expected),
            "{}",
            case.at("vars")
        );
    }
    for case in fixture.at("lines").as_array().unwrap() {
        let r = &case.at("remaining");
        let remaining = Remaining {
            turns_left: r.at("turnsLeft").as_u64(),
            tokens_left: r.at("tokensLeft").as_u64(),
            token_cap: r.at("tokenCap").as_u64(),
        };
        let line = budget_line(&remaining, case.at("explicit").as_bool().unwrap());
        assert_eq!(&json!(line), case.at("line"), "{r}");
    }
}
