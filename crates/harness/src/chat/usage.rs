//! The `ultron.usage` ledger (spec §8.6): every writer of an assistant entry or a result with usage adds it in the same
//! commit. Port of upstream `harness/usage.ts`.

use chord_delta::Seg;
use durable::{ConversationId, Tx};
use ultron_json::{JsonMap as Map, JsonNumber as Number, JsonValue as Value};

use super::docs::USAGE;
use super::util::{d, owner};
use crate::scheduler::Result;

/// Ledger bucket: assistant spend by `provider/model`, or tool spend by tool name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bucket {
    Models,
    Tools,
}

impl Bucket {
    fn key(self) -> &'static str {
        match self {
            Bucket::Models => "models",
            Bucket::Tools => "tools",
        }
    }
}

const COUNTERS: [&str; 5] = ["input", "output", "cacheRead", "cacheWrite", "totalTokens"];
const OPTIONAL: [&str; 2] = ["cacheWrite1h", "reasoning"];
const COSTS: [&str; 5] = ["input", "output", "cacheRead", "cacheWrite", "total"];

/// `a + b` keeping integers integral.
fn sum(a: Option<&Value>, b: Option<&Value>) -> Value {
    let (a, b) = (
        a.cloned().unwrap_or(json!(0)),
        b.cloned().unwrap_or(json!(0)),
    );
    match (a.as_u64(), b.as_u64()) {
        (Some(a), Some(b)) => json!(a + b),
        _ => Number::from_f64(a.as_f64().unwrap_or(0.0) + b.as_f64().unwrap_or(0.0))
            .map(Value::Number)
            .unwrap_or(json!(0)),
    }
}

/// Add `usage` to one bucket of the conversation's `ultron.usage`, in the commit that records the response. A first entry
/// is set whole; later ones add counter by counter, so each commit writes only numeric sets.
pub fn record_usage(
    tx: &mut Tx<'_>,
    conversation_id: ConversationId,
    bucket: Bucket,
    key: &str,
    usage: &Value,
) -> Result<()> {
    let ledger = tx.doc(&USAGE, owner(conversation_id))?;
    let path = |leaf: &[&str]| -> Vec<Seg> {
        let mut path = vec![Seg::from(bucket.key()), Seg::from(key)];
        path.extend(leaf.iter().map(|segment| Seg::from(*segment)));
        path
    };
    let Some(total) = d(ledger.get(&path(&[])))? else {
        return d(ledger.set(&path(&[]), super::util::strict(usage.clone())));
    };
    for counter in COUNTERS {
        d(ledger.set(
            &path(&[counter]),
            sum(total.get(counter), usage.get(counter)),
        ))?;
    }
    for counter in OPTIONAL {
        if usage.get(counter).is_some_and(|value| !value.is_null()) {
            d(ledger.set(
                &path(&[counter]),
                sum(total.get(counter), usage.get(counter)),
            ))?;
        }
    }
    for cost in COSTS {
        d(ledger.set(
            &path(&["cost", cost]),
            sum(
                total.get("cost").and_then(|c| c.get(cost)),
                usage.get("cost").and_then(|c| c.get(cost)),
            ),
        ))?;
    }
    Ok(())
}

/// Add every counter of `usage` into `total` (plain values).
pub fn add_usage(total: &mut Value, usage: &Value) {
    let Some(total_map) = total.as_object_mut() else {
        return;
    };
    for counter in COUNTERS {
        let summed = sum(total_map.get(counter), usage.get(counter));
        total_map.insert(counter.to_owned(), summed);
    }
    for counter in OPTIONAL {
        if usage.get(counter).is_some_and(|value| !value.is_null()) {
            let summed = sum(total_map.get(counter), usage.get(counter));
            total_map.insert(counter.to_owned(), summed);
        }
    }
    if !total_map.get("cost").is_some_and(Value::is_object) {
        total_map.insert("cost".to_owned(), json!({}));
    }
    if let Some(cost_map) = total_map.get_mut("cost").and_then(Value::as_object_mut) {
        let usage_cost = usage.get("cost");
        for cost in COSTS {
            let summed = sum(cost_map.get(cost), usage_cost.and_then(|c| c.get(cost)));
            cost_map.insert(cost.to_owned(), summed);
        }
    }
}

pub(crate) fn add_usage_state(total: &mut Value, state: &Value) {
    let Some(total_map) = total.as_object_mut() else {
        return;
    };
    for bucket in ["models", "tools"] {
        if !total_map.get(bucket).is_some_and(Value::is_object) {
            total_map.insert(bucket.to_owned(), Value::Object(Map::new()));
        }
        let Some(entries) = state.get(bucket).and_then(Value::as_object) else {
            continue;
        };
        let Some(target) = total_map.get_mut(bucket).and_then(Value::as_object_mut) else {
            continue;
        };
        for (key, usage) in entries {
            match target.get_mut(key) {
                Some(existing) => add_usage(existing, usage),
                None => {
                    target.insert(key.clone(), usage.clone());
                }
            }
        }
    }
}
