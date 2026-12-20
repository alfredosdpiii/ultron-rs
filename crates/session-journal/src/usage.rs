//! `harness/utils/usage.ts`: usage totals as JSON values, with JavaScript number arithmetic.

use ultron_json::{JsonMap as Map, JsonValue as Value, json_object};

use jsrt::json::number as num;

fn field(value: Option<&Value>, key: &str) -> f64 {
    value
        .and_then(|v| v.get(key))
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
}

pub fn empty_usage() -> Value {
    let cost = json_object!(
        "input" => 0,
        "output" => 0,
        "cacheRead" => 0,
        "cacheWrite" => 0,
        "total" => 0,
    );
    json_object!(
        "input" => 0,
        "output" => 0,
        "cacheRead" => 0,
        "cacheWrite" => 0,
        "totalTokens" => 0,
        "cost" => cost,
    )
}

pub fn add_usage(left: &Value, right: &Value) -> Value {
    let mut out = Map::new();
    for key in ["input", "output", "cacheRead", "cacheWrite"] {
        out.insert(key.into(), num(field(Some(left), key) + field(Some(right), key)));
    }
    for key in ["cacheWrite1h", "reasoning"] {
        if left.get(key).is_some() || right.get(key).is_some() {
            out.insert(key.into(), num(field(Some(left), key) + field(Some(right), key)));
        }
    }
    out.insert(
        "totalTokens".into(),
        num(field(Some(left), "totalTokens") + field(Some(right), "totalTokens")),
    );
    let (lc, rc) = (left.get("cost"), right.get("cost"));
    let mut cost = Map::new();
    for key in ["input", "output", "cacheRead", "cacheWrite", "total"] {
        cost.insert(key.into(), num(field(lc, key) + field(rc, key)));
    }
    out.insert("cost".into(), Value::Object(cost));
    Value::Object(out)
}
