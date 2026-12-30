//! Pure layered policy compiler (`policy-compile.ts`).

use crate::policy_engine::matcher::{CompiledMatcher, PolicyMatcher, compile_matcher};
use crate::policy_engine::values::{KindValues, ValueEntry, ValueFieldSchema, kind_values_of, value_entries_of};
use crate::policy_engine::{
    MessageData, PolicyLayer, PolicyProblem, RESTRICTING_LAYERS, RestrictingLayer, kind_pointer,
};
use crate::world::{KindFacts, KindLevel, KindRestrict};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// A kind's `make` rule: as the kind's own `make` says, only things a strong-enough file lists, or none.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MakeRule {
    Kind,
    Listed,
    None,
}

impl MakeRule {
    pub const fn strictness(self) -> u8 {
        match self {
            Self::Kind => 0,
            Self::Listed => 1,
            Self::None => 2,
        }
    }
}

/// How a restricting layer governs `make` for a kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MakePolicy {
    pub rule: MakeRule,
    pub by: Option<RestrictingLayer>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayerReadState {
    Read,
    Absent,
    Held,
    Unreadable,
}

/// One `kinds` entry in a config layer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KindEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<BTreeMap<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub make: Option<MakeRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow: Option<Vec<PolicyMatcher>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny: Option<Vec<PolicyMatcher>>,
}

/// One layer input passed to `compile_policy`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerInput {
    pub layer: PolicyLayer,
    pub label: String,
    #[serde(default)]
    pub kinds: BTreeMap<String, KindEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unreadable: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerAllow {
    pub by: RestrictingLayer,
    pub matchers: Vec<CompiledMatcher>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerDeny {
    pub by: RestrictingLayer,
    pub matcher: CompiledMatcher,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvalidRestriction {
    pub by: RestrictingLayer,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KindValueField {
    pub value: Value,
    pub by: PolicyLayer,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KindLockSpec {
    pub by: PolicyLayer,
    pub fields: Vec<String>,
}

/// A kind's merged policy across all layers (`compile_policy` output).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KindPolicy {
    pub make: MakePolicy,
    pub allow: Vec<LayerAllow>,
    pub deny: Vec<LayerDeny>,
    pub invalid: Option<InvalidRestriction>,
    pub values: BTreeMap<String, KindValueField>,
    pub lock: Option<KindLockSpec>,
    pub problems: Vec<PolicyProblem>,
}

impl KindPolicy {
    pub fn unrestricted() -> Self {
        Self {
            make: MakePolicy {
                rule: MakeRule::Kind,
                by: None,
            },
            allow: Vec::new(),
            deny: Vec::new(),
            invalid: None,
            values: BTreeMap::new(),
            lock: None,
            problems: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.make.by.is_none()
            && self.allow.is_empty()
            && self.deny.is_empty()
            && self.invalid.is_none()
            && self.values.is_empty()
            && self.lock.is_none()
            && self.problems.is_empty()
    }

    pub(crate) fn fail_closed(&mut self, by: RestrictingLayer, reason: &str) {
        if self.invalid.is_none() {
            self.invalid = Some(InvalidRestriction {
                by,
                reason: reason.to_owned(),
            });
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum CompiledList {
    Matchers(Vec<CompiledMatcher>),
    Bad(String),
}

#[derive(Clone, Debug)]
pub(crate) struct LayerEntry {
    pub layer: RestrictingLayer,
    pub key: String,
    pub make: Option<MakeRule>,
    pub allow: Option<CompiledList>,
    pub deny: Option<CompiledList>,
}

#[derive(Clone, Debug)]
pub(crate) struct UnreadableLayer {
    pub by: RestrictingLayer,
    pub reason: String,
}

/// Compile options matching upstream `compilePolicy(layers, at, previous)`.
#[derive(Clone, Debug, Default)]
pub struct CompileOptions {
    pub generation: u64,
    pub home: String,
    pub unrestrictable: BTreeSet<String>,
    pub value_schemas: BTreeMap<String, BTreeMap<String, ValueFieldSchema>>,
}

/// Pure, immutable compiled policy snapshot.
#[derive(Clone, Debug)]
pub struct CompiledPolicy {
    pub generation: u64,
    pub restricts: bool,
    pub problems: Vec<PolicyProblem>,
    entries: BTreeMap<String, Vec<LayerEntry>>,
    value_entries: BTreeMap<String, Vec<ValueEntry>>,
    unreadable: Vec<UnreadableLayer>,
    unrestrictable: BTreeSet<String>,
    value_schemas: BTreeMap<String, BTreeMap<String, ValueFieldSchema>>,
}

impl CompiledPolicy {
    /// Computes the merged `KindPolicy` for `facts`, or `None` when nothing applies.
    pub fn of(&self, facts: &KindFacts) -> Option<KindPolicy> {
        let own = lookup_slice(&self.entries, &facts.kind);
        let shared = lookup_slice(&self.entries, &facts.implements);
        let via_iface = !facts.implements.is_empty() && !self.unrestrictable.contains(&facts.implements);
        let restricts = merge_kind_restrictions(facts, own, shared, via_iface, &self.unreadable);
        let values = kind_values_of(
            facts,
            self.value_schemas.get(&facts.kind),
            lookup_slice(&self.value_entries, &facts.kind),
            lookup_slice(&self.value_entries, &facts.implements),
        );
        merge_with_values(restricts, values)
    }

    /// Returns whether `facts` has the exact same merged policy as in `previous`.
    pub fn unchanged_from(&self, previous: &CompiledPolicy, facts: &KindFacts) -> bool {
        same_kind_policy(previous.of(facts).as_ref(), self.of(facts).as_ref())
    }
}

fn lookup_slice<'a, T>(map: &'a BTreeMap<String, Vec<T>>, key: &str) -> &'a [T] {
    if key.is_empty() {
        return &[];
    }
    map.get(key).map_or(&[], Vec::as_slice)
}

struct CompileAccum {
    problems: Vec<PolicyProblem>,
    entries: BTreeMap<String, Vec<LayerEntry>>,
    unreadable: Vec<UnreadableLayer>,
    restricts: bool,
}

impl CompileAccum {
    fn ingest_layer(&mut self, input: &LayerInput, home: &str) {
        let Some(layer) = input.layer.as_restricting() else {
            return;
        };
        if let Some(ref reason) = input.unreadable {
            self.unreadable.push(UnreadableLayer {
                by: layer,
                reason: reason.clone(),
            });
            self.problems.push(PolicyProblem {
                layer: layer.as_layer(),
                at: String::new(),
                why: MessageData::things_with("policyLayerUnreadable", [layer.as_str()]),
            });
            self.restricts = true;
            return;
        }
        for (key, entry) in &input.kinds {
            self.ingest_kind(layer, key, entry, home);
        }
    }

    fn ingest_kind(&mut self, layer: RestrictingLayer, key: &str, entry: &KindEntry, home: &str) {
        if entry.make.is_none() && entry.allow.is_none() && entry.deny.is_none() {
            return;
        }
        self.restricts = true;
        let compiled = LayerEntry {
            layer,
            key: key.to_owned(),
            make: entry.make,
            allow: compile_matcher_list(layer, key, "allow", entry.allow.as_deref(), home, &mut self.problems),
            deny: compile_matcher_list(layer, key, "deny", entry.deny.as_deref(), home, &mut self.problems),
        };
        self.entries.entry(key.to_owned()).or_default().push(compiled);
    }
}

/// Compiles `layers` (in any order) into a deterministic `CompiledPolicy`.
pub fn compile_policy(layers: &[LayerInput], opts: CompileOptions) -> CompiledPolicy {
    let mut sorted: Vec<&LayerInput> = layers.iter().collect();
    sorted.sort_by_key(|input| input.layer.rank());

    let mut acc = CompileAccum {
        problems: Vec::new(),
        entries: BTreeMap::new(),
        unreadable: Vec::new(),
        restricts: false,
    };
    for input in sorted {
        acc.ingest_layer(input, &opts.home);
    }

    CompiledPolicy {
        generation: opts.generation,
        restricts: acc.restricts,
        problems: acc.problems,
        entries: acc.entries,
        value_entries: value_entries_of(layers),
        unreadable: acc.unreadable,
        unrestrictable: opts.unrestrictable,
        value_schemas: opts.value_schemas,
    }
}

fn compile_matcher_list(
    layer: RestrictingLayer,
    key: &str,
    field: &str,
    matchers: Option<&[PolicyMatcher]>,
    home: &str,
    problems: &mut Vec<PolicyProblem>,
) -> Option<CompiledList> {
    let list = matchers?;
    let mut out = Vec::with_capacity(list.len());
    for (index, matcher) in list.iter().enumerate() {
        let Some(compiled) = compile_matcher(matcher, home) else {
            let idx = index.to_string();
            problems.push(PolicyProblem {
                layer: layer.as_layer(),
                at: kind_pointer(key, &[field, &idx]),
                why: MessageData::things("policyBadMatcher"),
            });
            return Some(CompiledList::Bad(format!("{field} {index}: not a URL with an origin")));
        };
        out.push(compiled);
    }
    Some(CompiledList::Matchers(out))
}

fn merge_with_values(restricts: Option<KindPolicy>, values: Option<KindValues>) -> Option<KindPolicy> {
    let Some(vals) = values else {
        return restricts;
    };
    let mut base = restricts.unwrap_or_else(KindPolicy::unrestricted);
    base.values = vals.values;
    base.lock = vals.lock;
    base.problems.extend(vals.problems);
    Some(base)
}

/// Merges restriction entries for one kind from its own entries, interface entries, and unreadable layers.
pub(crate) fn merge_kind_restrictions(
    facts: &KindFacts,
    own: &[LayerEntry],
    shared: &[LayerEntry],
    via_interface: bool,
    unreadable: &[UnreadableLayer],
) -> Option<KindPolicy> {
    if facts.level == KindLevel::Workspace || facts.seeded {
        let key = if facts.level == KindLevel::Workspace {
            "policyWorkspaceKind"
        } else {
            "policyNotRestrictable"
        };
        let mut policy = KindPolicy::unrestricted();
        push_entry_problems(&mut policy.problems, own, key);
        return (!policy.is_empty()).then_some(policy);
    }

    let own_applies = facts.restrict != KindRestrict::None;
    let mut policy = KindPolicy::unrestricted();
    if !own_applies {
        push_entry_problems(&mut policy.problems, own, "policyNotRestrictable");
    }
    if !via_interface {
        push_entry_problems(&mut policy.problems, shared, "policyNotRestrictable");
    }
    if own_applies || via_interface {
        for item in unreadable {
            policy.fail_closed(item.by, &item.reason);
        }
    }
    merge_all_layers(
        &mut policy,
        facts.restrict,
        if own_applies { own } else { &[] },
        if via_interface { shared } else { &[] },
    );
    (!policy.is_empty()).then_some(policy)
}

pub(crate) fn merge_all_layers(
    policy: &mut KindPolicy,
    restrict: KindRestrict,
    own: &[LayerEntry],
    shared: &[LayerEntry],
) {
    for layer in RESTRICTING_LAYERS {
        let mine = own.iter().find(|e| e.layer == layer);
        let theirs = shared.iter().find(|e| e.layer == layer);
        if mine.is_none() && theirs.is_none() {
            continue;
        }
        apply_make_rule(policy, layer, mine, theirs);
        apply_list_field(policy, restrict, layer, true, mine, theirs);
        apply_list_field(policy, restrict, layer, false, mine, theirs);
    }
}

fn apply_make_rule(
    policy: &mut KindPolicy,
    layer: RestrictingLayer,
    mine: Option<&LayerEntry>,
    theirs: Option<&LayerEntry>,
) {
    if let Some(rule) = mine.and_then(|e| e.make).or_else(|| theirs.and_then(|e| e.make))
        && rule != MakeRule::Kind
        && rule.strictness() > policy.make.rule.strictness()
    {
        policy.make = MakePolicy { rule, by: Some(layer) };
    }
}

fn apply_list_field(
    policy: &mut KindPolicy,
    restrict: KindRestrict,
    layer: RestrictingLayer,
    is_allow: bool,
    mine: Option<&LayerEntry>,
    theirs: Option<&LayerEntry>,
) {
    let field = if is_allow { "allow" } else { "deny" };
    let picked = mine
        .and_then(|e| {
            (if is_allow { &e.allow } else { &e.deny })
                .as_ref()
                .map(|l| (e.key.as_str(), l))
        })
        .or_else(|| {
            theirs.and_then(|e| {
                (if is_allow { &e.allow } else { &e.deny })
                    .as_ref()
                    .map(|l| (e.key.as_str(), l))
            })
        });
    let Some((key, list)) = picked else {
        return;
    };
    if restrict != KindRestrict::Runs {
        policy.problems.push(PolicyProblem {
            layer: layer.as_layer(),
            at: kind_pointer(key, &[field]),
            why: MessageData::things_with("policyNeedsRuns", [field]),
        });
        policy.fail_closed(layer, &format!("{field} needs what the kind's things run"));
        return;
    }
    match list {
        CompiledList::Bad(reason) => policy.fail_closed(layer, reason),
        CompiledList::Matchers(matchers) if is_allow => policy.allow.push(LayerAllow {
            by: layer,
            matchers: matchers.clone(),
        }),
        CompiledList::Matchers(matchers) => {
            for matcher in matchers {
                policy.deny.push(LayerDeny {
                    by: layer,
                    matcher: matcher.clone(),
                });
            }
        }
    }
}

fn push_entry_problems(out: &mut Vec<PolicyProblem>, entries: &[LayerEntry], msg_key: &str) {
    for entry in entries {
        out.push(PolicyProblem {
            layer: entry.layer.as_layer(),
            at: kind_pointer(&entry.key, &[]),
            why: MessageData::things(msg_key),
        });
    }
}

/// Returns the strongest layer restricting `policy` (`None` if unrestricted).
pub fn strongest(policy: &KindPolicy) -> Option<RestrictingLayer> {
    RESTRICTING_LAYERS.into_iter().find(|&layer| {
        policy.make.by == Some(layer)
            || policy.allow.iter().any(|a| a.by == layer)
            || policy.deny.iter().any(|d| d.by == layer)
    })
}

/// Field-by-field structural equality for two optional `KindPolicy` values.
pub fn same_kind_policy(a: Option<&KindPolicy>, b: Option<&KindPolicy>) -> bool {
    a == b
}
