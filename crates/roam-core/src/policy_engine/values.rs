//! Seeded-kind values and lock resolution from layered config `kinds` entries (`policy-values.ts`).

use crate::policy_engine::compile::{KindLockSpec, KindValueField, LayerInput};
use crate::policy_engine::{MessageData, PolicyLayer, PolicyProblem, kind_pointer};
use crate::world::KindFacts;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Lightweight JSON value schema for validating seeded-kind file values.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ValueFieldSchema {
    Any,
    Bool,
    String {
        #[serde(default)]
        min_len: Option<usize>,
        #[serde(default)]
        max_len: Option<usize>,
    },
    Int {
        #[serde(default)]
        min: Option<i64>,
        #[serde(default)]
        max: Option<i64>,
    },
    Number,
    OneOf {
        values: Vec<Value>,
    },
    Array,
    Object,
}

fn check_string_bounds(value: &Value, min_len: Option<usize>, max_len: Option<usize>) -> Result<(), String> {
    let Some(text) = value.as_str() else {
        return Err("expected string".to_owned());
    };
    let len = text.chars().count();
    if min_len.is_some_and(|min| len < min) {
        return Err("string below min length".to_owned());
    }
    if max_len.is_some_and(|max| len > max) {
        return Err("string above max length".to_owned());
    }
    Ok(())
}

fn check_int_bounds(value: &Value, min: Option<i64>, max: Option<i64>) -> Result<(), String> {
    let Some(num) = value.as_i64() else {
        return Err("expected integer".to_owned());
    };
    if min.is_some_and(|lo| num < lo) {
        return Err("integer below minimum".to_owned());
    }
    if max.is_some_and(|hi| num > hi) {
        return Err("integer above maximum".to_owned());
    }
    Ok(())
}

fn require_kind(cond: bool, msg: &str) -> Result<(), String> {
    if cond { Ok(()) } else { Err(msg.to_owned()) }
}

/// Validates `value` against `schema`; returns `Ok(())` when valid or a value-free reason string.
pub fn check_value_schema(schema: &ValueFieldSchema, value: &Value) -> Result<(), String> {
    match schema {
        ValueFieldSchema::Any => Ok(()),
        ValueFieldSchema::Bool => require_kind(value.is_boolean(), "expected boolean"),
        ValueFieldSchema::String { min_len, max_len } => check_string_bounds(value, *min_len, *max_len),
        ValueFieldSchema::Int { min, max } => check_int_bounds(value, *min, *max),
        ValueFieldSchema::Number => require_kind(value.is_number(), "expected number"),
        ValueFieldSchema::OneOf { values } => require_kind(
            values.iter().any(|allowed| allowed == value),
            "value not in allowed set",
        ),
        ValueFieldSchema::Array => require_kind(value.is_array(), "expected array"),
        ValueFieldSchema::Object => require_kind(value.is_object(), "expected object"),
    }
}

/// One layer's value and lock entry for one `kinds` key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValueEntry {
    pub layer: PolicyLayer,
    pub key: String,
    pub value: Option<BTreeMap<String, Value>>,
    pub lock: bool,
}

/// A kind's merged values, lock request, and value-free problems.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KindValues {
    pub values: BTreeMap<String, KindValueField>,
    pub lock: Option<KindLockSpec>,
    pub problems: Vec<PolicyProblem>,
}

/// Extracts all value and lock entries across `layers`, ordered strongest layer first.
pub fn value_entries_of(layers: &[LayerInput]) -> BTreeMap<String, Vec<ValueEntry>> {
    let mut sorted: Vec<&LayerInput> = layers.iter().collect();
    sorted.sort_by_key(|input| input.layer.rank());

    let mut entries: BTreeMap<String, Vec<ValueEntry>> = BTreeMap::new();
    for input in sorted {
        collect_layer_values(input, &mut entries);
    }
    entries
}

fn collect_layer_values(input: &LayerInput, entries: &mut BTreeMap<String, Vec<ValueEntry>>) {
    for (key, entry) in &input.kinds {
        if entry.value.is_none() && entry.lock != Some(true) {
            continue;
        }
        entries.entry(key.clone()).or_default().push(ValueEntry {
            layer: input.layer,
            key: key.clone(),
            value: entry.value.clone(),
            lock: entry.lock == Some(true),
        });
    }
}

struct ValueAccum<'a> {
    known: BTreeSet<&'a str>,
    schemas: Option<&'a BTreeMap<String, ValueFieldSchema>>,
    values: BTreeMap<String, KindValueField>,
    set_fields: BTreeSet<String>,
    problems: Vec<PolicyProblem>,
}

impl<'a> ValueAccum<'a> {
    fn push_problem(&mut self, layer: PolicyLayer, at: String, key: &str) {
        self.problems.push(PolicyProblem {
            layer,
            at,
            why: MessageData::things(key),
        });
    }

    fn field_valid(&self, field: &str, val: &Value) -> bool {
        match self.schemas.and_then(|s| s.get(field)) {
            Some(schema) => check_value_schema(schema, val).is_ok(),
            None => true,
        }
    }

    fn ingest_field(&mut self, entry: &ValueEntry, field: &str, val: &Value) {
        if !self.known.contains(field) {
            let at = kind_pointer(&entry.key, &["value", field]);
            self.push_problem(entry.layer, at, "policyNoSuchField");
            return;
        }
        if !self.set_fields.insert(field.to_owned()) {
            return;
        }
        if self.field_valid(field, val) {
            self.values.insert(
                field.to_owned(),
                KindValueField {
                    value: val.clone(),
                    by: entry.layer,
                },
            );
        } else {
            let at = kind_pointer(&entry.key, &["value", field]);
            self.push_problem(entry.layer, at, "policyFieldInvalid");
        }
    }

    fn ingest(&mut self, entry: &ValueEntry) {
        if let Some(ref map) = entry.value {
            for (field, val) in map {
                self.ingest_field(entry, field, val);
            }
        }
    }
}

/// Resolves a kind's values and lock from its own entries and its interface's entries (strongest first).
pub fn kind_values_of(
    facts: &KindFacts,
    schemas: Option<&BTreeMap<String, ValueFieldSchema>>,
    own: &[ValueEntry],
    shared: &[ValueEntry],
) -> Option<KindValues> {
    if own.is_empty() && shared.is_empty() {
        return None;
    }
    let mut problems = Vec::new();
    for entry in shared {
        record_not_seeded(entry, &mut problems);
    }
    let Some(ref declared_fields) = facts.values else {
        for entry in own {
            record_not_seeded(entry, &mut problems);
        }
        return Some(KindValues {
            values: BTreeMap::new(),
            lock: None,
            problems,
        });
    };

    let mut acc = ValueAccum {
        known: declared_fields.iter().map(String::as_str).collect(),
        schemas,
        values: BTreeMap::new(),
        set_fields: BTreeSet::new(),
        problems,
    };
    for entry in own {
        acc.ingest(entry);
    }
    let lock = resolve_kind_lock(facts, own, &acc.set_fields, &mut acc.problems);
    Some(KindValues {
        values: acc.values,
        lock,
        problems: acc.problems,
    })
}

fn resolve_kind_lock(
    facts: &KindFacts,
    own: &[ValueEntry],
    set_fields: &BTreeSet<String>,
    problems: &mut Vec<PolicyProblem>,
) -> Option<KindLockSpec> {
    let locking = own.iter().find(|entry| entry.lock)?;
    let Some(ref withholds) = facts.withholds else {
        problems.push(PolicyProblem {
            layer: locking.layer,
            at: kind_pointer(&locking.key, &["lock"]),
            why: MessageData::things("policyNoLock"),
        });
        return None;
    };
    let all = facts.values.clone().unwrap_or_default();
    let fields = if !withholds.is_empty() || set_fields.is_empty() {
        all
    } else {
        all.into_iter().filter(|f| set_fields.contains(f)).collect()
    };
    Some(KindLockSpec {
        by: locking.layer,
        fields,
    })
}

fn record_not_seeded(entry: &ValueEntry, problems: &mut Vec<PolicyProblem>) {
    let why = MessageData::things("policyValueNotSeeded");
    if entry.value.is_some() {
        problems.push(PolicyProblem {
            layer: entry.layer,
            at: kind_pointer(&entry.key, &["value"]),
            why: why.clone(),
        });
    }
    if entry.lock {
        problems.push(PolicyProblem {
            layer: entry.layer,
            at: kind_pointer(&entry.key, &["lock"]),
            why,
        });
    }
}
