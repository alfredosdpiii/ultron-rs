//! Value-free policy restriction report (`policy-report.ts`) and seeded-kind values report (`policy-values-report.ts`).

use crate::policy_engine::compile::{
    CompiledPolicy, KindEntry, KindPolicy, LayerInput, LayerReadState, MakeRule, strongest,
};
use crate::policy_engine::judge::PolicyNow;
use crate::policy_engine::locks::{LockGate, LockRequest};
use crate::policy_engine::{MessageData, PolicyLayer, PolicyProblem, RestrictingLayer, kind_pointer};
use crate::world::KindFacts;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyLayerReport {
    pub layer: PolicyLayer,
    pub label: String,
    pub read: LayerReadState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KindRestrictionReport {
    pub make: MakeRule,
    pub allow: usize,
    pub deny: usize,
    pub by: RestrictingLayer,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KindPolicyReport {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restriction: Option<KindRestrictionReport>,
    pub problems: Vec<PolicyProblem>,
}

/// Value-free summary of the installed policy across layers and registered kinds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyReport {
    pub generation: u64,
    pub layers: Vec<PolicyLayerReport>,
    pub kinds: Vec<KindPolicyReport>,
    pub problems: Vec<PolicyProblem>,
}

fn kind_report_of(name: &str, policy: KindPolicy) -> KindPolicyReport {
    let by = policy.invalid.as_ref().map(|inv| inv.by).or_else(|| strongest(&policy));
    let restriction = by.map(|owner| KindRestrictionReport {
        make: policy.make.rule,
        allow: policy.allow.iter().map(|a| a.matchers.len()).sum(),
        deny: policy.deny.len(),
        by: owner,
    });
    KindPolicyReport {
        name: name.to_owned(),
        restriction,
        problems: policy.problems,
    }
}

/// Builds the value-free `PolicyReport` from `compiled`, layer states, and registered kinds.
pub fn build_policy_report<'a>(
    compiled: &CompiledPolicy,
    layers: &[(&LayerInput, LayerReadState)],
    kinds: impl IntoIterator<Item = &'a KindFacts>,
) -> PolicyReport {
    let mut reported: Vec<KindPolicyReport> = kinds
        .into_iter()
        .filter_map(|facts| compiled.of(facts).map(|p| kind_report_of(&facts.kind, p)))
        .collect();
    reported.sort_by(|a, b| a.name.cmp(&b.name));
    let layer_reports = layers
        .iter()
        .map(|(input, state)| PolicyLayerReport {
            layer: input.layer,
            label: input.label.clone(),
            read: *state,
        })
        .collect();
    PolicyReport {
        generation: compiled.generation,
        layers: layer_reports,
        kinds: reported,
        problems: compiled.problems.clone(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FieldReportState {
    Pushed,
    Due,
    Waiting { target: String },
    Failed { why: MessageData },
    LeftOut { why: MessageData },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyValueFieldReport {
    pub field: String,
    pub known: bool,
    pub state: FieldReportState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective: Option<PolicyLayer>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LockReportState {
    InForce { fields: Vec<String> },
    Applying,
    Waiting { target: String },
    HeldClosed { why: MessageData },
    Released { why: MessageData },
    LeftOut { why: MessageData },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyValueEntryReport {
    pub layer: PolicyLayer,
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<String>,
    pub fields: Vec<PolicyValueFieldReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock: Option<LockReportState>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyValuesReport {
    pub generation: u64,
    pub entries: Vec<PolicyValueEntryReport>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigEntryStatus {
    Applied,
    Waiting,
    NotApplied,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigEntryReport {
    pub at: String,
    pub layer: PolicyLayer,
    pub status: ConfigEntryStatus,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective: Option<PolicyLayer>,
}

/// Inputs required to build a value-free `PolicyValuesReport`.
pub struct PolicyValuesInputs<'a> {
    pub now: &'a PolicyNow,
    pub layers: &'a [LayerInput],
    pub kinds: &'a BTreeMap<String, KindFacts>,
    pub requests: &'a BTreeMap<String, LockRequest>,
    pub field_states: &'a BTreeMap<(String, String), FieldReportState>,
    pub lock_failures: &'a BTreeMap<String, MessageData>,
}

impl PolicyValuesInputs<'_> {
    fn find_problem(&self, policy: Option<&KindPolicy>, layer: PolicyLayer, at: &str) -> Option<MessageData> {
        policy
            .and_then(|p| p.problems.iter().find(|pr| pr.layer == layer && pr.at == at))
            .map(|pr| pr.why.clone())
    }

    /// Builds a value-free entry report for one `(layer, key, kind_entry)` triple.
    pub fn entry_report(&self, layer: PolicyLayer, key: &str, kind_entry: &KindEntry) -> PolicyValueEntryReport {
        let Some(facts) = self.kinds.get(key) else {
            return PolicyValueEntryReport {
                layer,
                key: key.to_owned(),
                waiting: Some(key.to_owned()),
                fields: Vec::new(),
                lock: None,
            };
        };
        let policy = self.now.compiled.of(facts);
        let fields = self.field_reports(facts, policy.as_ref(), layer, key, kind_entry);
        let lock = (kind_entry.lock == Some(true)).then(|| self.lock_report(facts, policy.as_ref(), layer, key));
        PolicyValueEntryReport {
            layer,
            key: key.to_owned(),
            waiting: None,
            fields,
            lock,
        }
    }

    fn field_reports(
        &self,
        facts: &KindFacts,
        policy: Option<&KindPolicy>,
        layer: PolicyLayer,
        key: &str,
        kind_entry: &KindEntry,
    ) -> Vec<PolicyValueFieldReport> {
        let Some(ref map) = kind_entry.value else {
            return Vec::new();
        };
        map.keys()
            .map(|field| self.one_field_report(facts, policy, layer, key, field))
            .collect()
    }

    fn one_field_report(
        &self,
        facts: &KindFacts,
        policy: Option<&KindPolicy>,
        layer: PolicyLayer,
        key: &str,
        field: &str,
    ) -> PolicyValueFieldReport {
        let known = facts.values.as_ref().is_some_and(|v| v.iter().any(|f| f == field));
        let at = kind_pointer(key, &["value", field]);
        let state = match self.find_problem(policy, layer, &at) {
            Some(why) => FieldReportState::LeftOut { why },
            None => self
                .field_states
                .get(&(key.to_owned(), field.to_owned()))
                .cloned()
                .unwrap_or(FieldReportState::Due),
        };
        let effective = policy
            .and_then(|p| p.values.get(field))
            .map(|v| v.by)
            .filter(|&winner| winner != layer);
        PolicyValueFieldReport {
            field: field.to_owned(),
            known,
            state,
            effective,
        }
    }

    fn lock_report(
        &self,
        facts: &KindFacts,
        policy: Option<&KindPolicy>,
        layer: PolicyLayer,
        key: &str,
    ) -> LockReportState {
        let at = kind_pointer(key, &["lock"]);
        if let Some(why) = self.find_problem(policy, layer, &at) {
            return LockReportState::LeftOut { why };
        }
        if let Some(held) = self.now.locked.get(&facts.kind) {
            return LockReportState::InForce {
                fields: held.fields.keys().cloned().collect(),
            };
        }
        if let Some(gate) = self.now.gates.get(&facts.kind) {
            return match gate {
                LockGate::Applying { .. } => LockReportState::Applying,
                LockGate::HeldClosed { why, .. } => LockReportState::HeldClosed { why: why.clone() },
            };
        }
        if self.requests.contains_key(&facts.kind) {
            let why = self
                .lock_failures
                .get(&facts.kind)
                .cloned()
                .unwrap_or_else(|| MessageData::things("policyLockFailed"));
            return LockReportState::Released { why };
        }
        LockReportState::Waiting {
            target: facts.kind.clone(),
        }
    }
}

/// Builds the value-free `PolicyValuesReport` across all config layers.
pub fn build_policy_values_report(inputs: &PolicyValuesInputs<'_>) -> PolicyValuesReport {
    let mut entries = Vec::new();
    for input in inputs.layers {
        for (key, kind_entry) in &input.kinds {
            if kind_entry.value.is_none() && kind_entry.lock != Some(true) {
                continue;
            }
            entries.push(inputs.entry_report(input.layer, key, kind_entry));
        }
    }
    PolicyValuesReport {
        generation: inputs.now.compiled.generation,
        entries,
    }
}

/// Flattens `PolicyValuesReport` into `ConfigEntryReport` rows for owner UI/CLI inspection.
pub fn values_entries(report: &PolicyValuesReport) -> Vec<ConfigEntryReport> {
    let mut entries = Vec::new();
    for item in &report.entries {
        if let Some(ref waiting) = item.waiting {
            entries.push(ConfigEntryReport {
                at: kind_pointer(&item.key, &[]),
                layer: item.layer,
                status: ConfigEntryStatus::Waiting,
                text: format!("waiting for {waiting}"),
                effective: None,
            });
            continue;
        }
        push_field_entries(item, &mut entries);
        if let Some(ref lock) = item.lock {
            let (status, text) = lock_outcome_text(lock);
            entries.push(ConfigEntryReport {
                at: kind_pointer(&item.key, &["lock"]),
                layer: item.layer,
                status,
                text,
                effective: None,
            });
        }
    }
    entries
}

fn push_field_entries(item: &PolicyValueEntryReport, entries: &mut Vec<ConfigEntryReport>) {
    for row in &item.fields {
        let name = if row.known { row.field.as_str() } else { "this field" };
        let (status, text) = field_outcome_text(name, &row.state);
        entries.push(ConfigEntryReport {
            at: kind_pointer(&item.key, &["value", &row.field]),
            layer: item.layer,
            status,
            text,
            effective: row.effective,
        });
    }
}

fn field_outcome_text(name: &str, state: &FieldReportState) -> (ConfigEntryStatus, String) {
    match state {
        FieldReportState::Pushed => (ConfigEntryStatus::Applied, format!("{name}: pushed")),
        FieldReportState::Due => (ConfigEntryStatus::Waiting, format!("{name}: being applied")),
        FieldReportState::Waiting { target } => (ConfigEntryStatus::Waiting, format!("{name}: waiting for {target}")),
        FieldReportState::Failed { why } => (
            ConfigEntryStatus::NotApplied,
            format!("{name}: couldn't be applied ({})", why.key),
        ),
        FieldReportState::LeftOut { why } => (ConfigEntryStatus::NotApplied, format!("{name}: {}", why.key)),
    }
}

fn lock_outcome_text(lock: &LockReportState) -> (ConfigEntryStatus, String) {
    match lock {
        LockReportState::InForce { fields } => (ConfigEntryStatus::Applied, format!("locked: {}", fields.join(", "))),
        LockReportState::Applying => (ConfigEntryStatus::Waiting, "being applied".to_owned()),
        LockReportState::Waiting { target } => (ConfigEntryStatus::Waiting, format!("waiting for {target}")),
        LockReportState::HeldClosed { why } => (
            ConfigEntryStatus::NotApplied,
            format!("device policy can't be applied: {}", why.key),
        ),
        LockReportState::Released { why } => (ConfigEntryStatus::NotApplied, format!("not in force: {}", why.key)),
        LockReportState::LeftOut { why } => (ConfigEntryStatus::NotApplied, why.key.clone()),
    }
}
