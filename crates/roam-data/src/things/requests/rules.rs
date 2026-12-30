//! Resolution rules for requests evaluated over a fixed electorate (`request-rules.ts`).

use roam_core::id::PrincipalId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Serializable resolution rule stored alongside each request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RequestRule {
    First,
    Quorum { needs: usize },
    Majority { field: String },
    Everyone,
    Custom,
}

/// One addressee's latest response while the request is open.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RequestResponse {
    Answer { person: PrincipalId, answer: Value },
    Decline { person: PrincipalId, why: Option<String> },
}

/// Fixed electorate and current responses supplied to a resolution rule.
#[derive(Clone, Debug)]
pub struct RequestTally {
    pub addressees: Vec<PrincipalId>,
    pub removed: usize,
    pub responses: Vec<RequestResponse>,
    pub expired: bool,
}

/// Rule decision before the store stamps the request ID and timestamp.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuleDecision {
    Resolved { result: Value },
    Declined { by: PrincipalId, why: Option<String> },
}

/// Custom rule evaluator callback; returns `None` while the request remains open.
pub type CustomRuleFn = Arc<dyn Fn(&Value, &RequestTally) -> Option<Value> + Send + Sync>;

/// Applies a built-in resolution rule to `tally` (`resolveRequest`).
pub fn resolve_request(rule: &RequestRule, tally: &RequestTally) -> Option<RuleDecision> {
    match rule {
        RequestRule::First => resolve_first(tally),
        RequestRule::Quorum { needs } => resolve_quorum(*needs, tally),
        RequestRule::Everyone => resolve_everyone(tally),
        RequestRule::Majority { field } => resolve_majority(field, tally),
        RequestRule::Custom => None,
    }
}

fn resolve_first(tally: &RequestTally) -> Option<RuleDecision> {
    let first = tally.responses.first()?;
    match first {
        RequestResponse::Answer { answer, .. } => Some(RuleDecision::Resolved { result: answer.clone() }),
        RequestResponse::Decline { person, why } => Some(RuleDecision::Declined {
            by: person.clone(),
            why: why.clone(),
        }),
    }
}

fn resolve_quorum(needs: usize, tally: &RequestTally) -> Option<RuleDecision> {
    let answered = count_answers(&tally.responses);
    (answered >= needs).then(|| RuleDecision::Resolved {
        result: json!({ "answered": answered }),
    })
}

fn resolve_everyone(tally: &RequestTally) -> Option<RuleDecision> {
    if tally.responses.len() < tally.addressees.len() {
        return None;
    }
    let answered = count_answers(&tally.responses);
    Some(RuleDecision::Resolved {
        result: json!({ "answered": answered }),
    })
}

fn resolve_majority(field: &str, tally: &RequestTally) -> Option<RuleDecision> {
    let total = tally.addressees.len().saturating_add(tally.removed);
    let needed = (total / 2) + 1;
    let outstanding = tally.addressees.len().saturating_sub(tally.responses.len());
    let mut counts: BTreeMap<String, (Value, usize)> = BTreeMap::new();
    let mut highest = 0usize;

    for resp in &tally.responses {
        let RequestResponse::Answer { answer, .. } = resp else {
            continue;
        };
        let Some(val) = answer.as_object().and_then(|obj| obj.get(field)) else {
            continue;
        };
        if val.is_object() || val.is_array() {
            continue;
        }
        let key = scalar_key(val);
        let entry = counts.entry(key).or_insert_with(|| (val.clone(), 0));
        entry.1 += 1;
        if entry.1 >= needed {
            return Some(RuleDecision::Resolved {
                result: json!({ "value": entry.0, "count": entry.1 }),
            });
        }
        highest = highest.max(entry.1);
    }

    if highest.saturating_add(outstanding) < needed {
        Some(RuleDecision::Resolved {
            result: json!({ "value": Value::Null }),
        })
    } else {
        None
    }
}

fn count_answers(responses: &[RequestResponse]) -> usize {
    responses
        .iter()
        .filter(|r| matches!(r, RequestResponse::Answer { .. }))
        .count()
}

fn scalar_key(val: &Value) -> String {
    match val {
        Value::Null => "null".to_owned(),
        Value::Bool(b) => format!("b:{b}"),
        Value::Number(n) => format!("n:{n}"),
        Value::String(s) => format!("s:{s}"),
        _ => String::new(),
    }
}
