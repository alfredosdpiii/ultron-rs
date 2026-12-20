use super::validation::invalid;
use super::{Measurement, calls_of, known, merge_totals, reservations_of, totals};
use crate::json_ext::JsonExt;
use jsrt::json;
use ultron_json::{JsonMap as Map, JsonValue as Value};

pub(super) fn normalize_measurement(
    measurement: Option<&Measurement>,
    elapsed: f64,
) -> Result<Value, String> {
    let wall = measurement.and_then(|m| m.wall_ms).unwrap_or(elapsed);
    if !wall.is_finite() || wall < 0.0 {
        return Err("Usage wallMs must be a non-negative finite number".into());
    }
    let fields = measurement.cloned().unwrap_or_default();
    for (name, value) in [
        ("inputTokens", fields.input_tokens),
        ("outputTokens", fields.output_tokens),
        ("totalTokens", fields.total_tokens),
        ("cost", fields.cost),
    ] {
        if value.is_some_and(|n| !n.is_finite()) {
            return Err(invalid(name));
        }
    }
    Ok(json!({
        "inputTokens": known(fields.input_tokens), "outputTokens": known(fields.output_tokens),
        "totalTokens": known(fields.total_tokens), "cost": known(fields.cost), "wallMs": json::number(wall),
    }))
}

/// A settled call from a reservation; `budget`: whether `budgetId` is copied (reconciliation does not copy it).
pub(super) fn call_from(
    reservation: &Value,
    id: String,
    now: f64,
    status: &str,
    usage: Value,
    budget: bool,
) -> Value {
    let mut call = Map::new();
    call.insert("id".into(), Value::String(id));
    call.insert("reservationId".into(), reservation.at("id").clone());
    call.insert("rootId".into(), reservation.at("rootId").clone());
    call.insert("kind".into(), reservation.at("kind").clone());
    let mut keys = vec!["taskId", "parentTaskId", "requestKey"];
    if budget {
        keys.push("budgetId");
    }
    for key in keys {
        if let Some(value) = reservation.get(key) {
            call.insert(key.into(), value.clone());
        }
    }
    call.insert("admittedAt".into(), reservation.at("admittedAt").clone());
    call.insert("settledAt".into(), json::number(now));
    call.insert("status".into(), Value::String(status.into()));
    call.insert("usage".into(), usage);
    Value::Object(call)
}

pub(super) fn last_activity(root: &Value) -> f64 {
    let mut latest = root.at("startedAt").as_f64().unwrap_or(f64::NEG_INFINITY);
    for call in calls_of(root) {
        latest = latest
            .max(call.at("settledAt").as_f64().unwrap_or(f64::NEG_INFINITY))
            .max(call.at("admittedAt").as_f64().unwrap_or(f64::NEG_INFINITY));
    }
    for reservation in reservations_of(root) {
        latest = latest.max(
            reservation
                .at("admittedAt")
                .as_f64()
                .unwrap_or(f64::NEG_INFINITY),
        );
    }
    if let Some(at) = root.at("turns").at("lastAt").as_f64() {
        latest = latest.max(at);
    }
    latest
}

pub(super) fn fold_root(history: &mut Value, root: &Value, spend: &Value) {
    let add = |value: &Value, n: f64| json::number(value.as_f64().unwrap_or(0.0) + n);
    history.set("roots", add(history.at("roots"), 1.0));
    if !root.at("imported").is_null() {
        history.set("importedRoots", add(history.at("importedRoots"), 1.0));
    }
    let calls = calls_of(root);
    let started = root.at("startedAt").as_f64().or_else(|| {
        calls
            .iter()
            .filter_map(|c| c.at("admittedAt").as_f64())
            .reduce(f64::min)
    });
    if let Some(started) = started {
        let first = history
            .at("firstStartedAt")
            .as_f64()
            .map_or(started, |f| f.min(started));
        history.set("firstStartedAt", json::number(first));
    }
    for call in calls {
        let settled = call.at("settledAt").as_f64().unwrap_or(0.0);
        let last = history
            .at("lastSettledAt")
            .as_f64()
            .map_or(settled, |l| l.max(settled));
        history.set("lastSettledAt", json::number(last));
    }
    history.set("usage", merge_totals(history.at("usage"), &totals(calls)));
    for kind in ["task", "model"] {
        let of_kind: Vec<Value> = calls
            .iter()
            .filter(|c| c.at("kind").as_str() == Some(kind))
            .cloned()
            .collect();
        let merged = merge_totals(history.at("byKind").at(kind), &totals(&of_kind));
        if let Some(by_kind) = history.get_mut("byKind") {
            by_kind.set(kind, merged);
        }
    }
    history.set(
        "spentUsd",
        add(
            history.at("spentUsd"),
            spend.at("spentUsd").as_f64().unwrap_or(0.0),
        ),
    );
    let unknown = add(
        history.at("unknownPricedCalls"),
        spend.at("unknownPricedCalls").as_f64().unwrap_or(0.0),
    );
    history.set("unknownPricedCalls", unknown);
    for call in calls
        .iter()
        .filter(|c| c.at("kind").as_str() == Some("task"))
    {
        if let Some(status) = call.at("status").as_str() {
            let updated = add(history.at("taskAdmissions").at(status), 1.0);
            if let Some(admissions) = history.get_mut("taskAdmissions") {
                admissions.set(status, updated);
            }
        }
    }
}
