//! Synchronous runtime policy judgements (`policy.ts`): row, make, write, run, lock, and kept refusals.

use crate::id::ThingId;
use crate::policy_engine::compile::{CompiledPolicy, KindPolicy, MakeRule, strongest};
use crate::policy_engine::locks::{LockEntry, LockGate, LockedField};
use crate::policy_engine::matcher::{ThingRuns, matches, same_runs, url_parts};
use crate::policy_engine::{PolicyLayer, PolicyRefusal, RestrictingLayer, at_least};
use crate::world::{KindFacts, KindRestrict};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// State of a row's committed `runs` fact.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunsState {
    Unset,
    Changing,
    Set,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockReason {
    Checking,
    Unregistered,
    Applying,
    Unapplied,
    Locked,
    Invalid,
    NoMake,
    NotListed,
    NotAllowed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Block {
    pub reason: BlockReason,
    pub by: Option<PolicyLayer>,
}

impl Block {
    pub const fn new(reason: BlockReason, by: Option<PolicyLayer>) -> Self {
        Self { reason, by }
    }
}

/// Returns true iff `block` binds server code too (every restriction does; lock blocks do not).
pub const fn binds_server(block: &Block) -> bool {
    !matches!(
        block.reason,
        BlockReason::Applying | BlockReason::Unapplied | BlockReason::Locked
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Declaration {
    pub layer: PolicyLayer,
    pub keeper: String,
    pub file: String,
    pub runs: Option<ThingRuns>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptClaim {
    pub layer: PolicyLayer,
    pub keeper: String,
    pub file: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedKeep {
    pub kind: String,
    pub field: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Writer {
    Person,
    Keeper { keeper: String, file: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JudgedRow {
    pub thing: ThingId,
    pub runs_state: RunsState,
    pub runs: Option<ThingRuns>,
    pub kept_by: Option<String>,
    pub kept_file: Option<String>,
}

/// Full installed policy snapshot used by synchronous runtime judgements (`policy.ts`).
#[derive(Clone, Debug)]
pub struct PolicyNow {
    pub compiled: CompiledPolicy,
    pub gates: BTreeMap<String, LockGate>,
    pub locked: BTreeMap<String, LockEntry>,
    pub declared: BTreeMap<ThingId, Declaration>,
    pub keeps: BTreeMap<ThingId, LockedKeep>,
}

/// Lock block for a thing row (`lockBlock`).
pub fn lock_block(now: &PolicyNow, kind: &str, thing: &ThingId) -> Option<Block> {
    if let Some(gate) = now.gates.get(kind) {
        let Some(seed) = gate.seed() else {
            return Some(Block::new(BlockReason::Applying, Some(gate.by())));
        };
        if seed != thing {
            return Some(Block::new(BlockReason::Locked, Some(gate.by())));
        }
        let reason = match gate {
            LockGate::Applying { .. } => BlockReason::Applying,
            LockGate::HeldClosed { .. } => BlockReason::Unapplied,
        };
        return Some(Block::new(reason, Some(gate.by())));
    }
    if let Some(entry) = now.locked.get(kind)
        && entry.seed.as_ref() != Some(thing)
    {
        return Some(Block::new(BlockReason::Locked, Some(entry.by)));
    }
    None
}

/// Full row judgement (`rowBlock`).
pub fn row_block(now: &PolicyNow, facts: Option<&KindFacts>, row: &JudgedRow) -> Option<Block> {
    if row.runs_state == RunsState::Changing {
        return Some(Block::new(BlockReason::Checking, None));
    }
    let Some(facts) = facts else {
        return now
            .compiled
            .restricts
            .then_some(Block::new(BlockReason::Unregistered, None));
    };
    if let Some(lock) = lock_block(now, &facts.kind, &row.thing) {
        return Some(lock);
    }
    restriction_block(now, facts, row)
}

/// Restriction part of `row_block` (`restrictionBlock`).
pub fn restriction_block(now: &PolicyNow, facts: &KindFacts, row: &JudgedRow) -> Option<Block> {
    let policy = now.compiled.of(facts)?;
    if let Some(block) = invalid_or_no_make(&policy) {
        return Some(block);
    }
    if facts.restrict == KindRestrict::Runs && row.runs_state != RunsState::Set {
        return Some(Block::new(
            BlockReason::Checking,
            strongest(&policy).map(RestrictingLayer::as_layer),
        ));
    }
    if policy.make.rule == MakeRule::Listed
        && let Some(by) = policy.make.by
        && !matches_declaration(
            now.declared.get(&row.thing),
            facts,
            row.kept_by.as_deref(),
            row.kept_file.as_deref(),
            row.runs.as_ref(),
            by,
        )
    {
        return Some(Block::new(BlockReason::NotListed, Some(by.as_layer())));
    }
    row.runs.as_ref().and_then(|runs| runs_block(&policy, runs))
}

fn invalid_or_no_make(policy: &KindPolicy) -> Option<Block> {
    if let Some(ref inv) = policy.invalid {
        return Some(Block::new(BlockReason::Invalid, Some(inv.by.as_layer())));
    }
    if policy.make.rule == MakeRule::None {
        return Some(Block::new(
            BlockReason::NoMake,
            policy.make.by.map(RestrictingLayer::as_layer),
        ));
    }
    None
}

fn matches_declaration(
    declared: Option<&Declaration>,
    facts: &KindFacts,
    keeper: Option<&str>,
    file: Option<&str>,
    runs: Option<&ThingRuns>,
    by: RestrictingLayer,
) -> bool {
    let Some(decl) = declared else {
        return false;
    };
    if !at_least(decl.layer, by.as_layer()) || keeper != Some(decl.keeper.as_str()) || file != Some(decl.file.as_str())
    {
        return false;
    }
    if facts.restrict != KindRestrict::Runs {
        return true;
    }
    matches!((&decl.runs, runs), (Some(a), Some(b)) if same_runs(a, b))
}

fn runs_block(policy: &KindPolicy, runs: &ThingRuns) -> Option<Block> {
    if policy.deny.is_empty() && policy.allow.is_empty() {
        return None;
    }
    let parsed_url = match runs {
        ThingRuns::Url { url } => url_parts(url),
        ThingRuns::Command { .. } => None,
    };
    for deny in &policy.deny {
        if matches(&deny.matcher, runs, parsed_url.as_ref()) {
            return Some(Block::new(BlockReason::NotAllowed, Some(deny.by.as_layer())));
        }
    }
    for allow in &policy.allow {
        if !allow.matchers.iter().any(|m| matches(m, runs, parsed_url.as_ref())) {
            return Some(Block::new(BlockReason::NotAllowed, Some(allow.by.as_layer())));
        }
    }
    None
}

/// Parameters for make-time policy checking (`make_block`).
#[derive(Clone, Debug)]
pub struct MakeCheck<'a> {
    pub facts: &'a KindFacts,
    pub thing: &'a ThingId,
    pub runs: Option<&'a ThingRuns>,
    pub kept: Option<&'a KeptClaim>,
    pub is_server: bool,
}

/// Make-time refusal (`makeBlock`).
pub fn make_block(now: &PolicyNow, check: &MakeCheck<'_>) -> Option<Block> {
    if !check.is_server
        && let Some((by, _, _)) = active_lock_entry(now, &check.facts.kind)
    {
        return Some(Block::new(BlockReason::Locked, Some(by)));
    }
    let policy = now.compiled.of(check.facts)?;
    if let Some(block) = invalid_or_no_make(&policy) {
        return Some(block);
    }
    if policy.make.rule == MakeRule::Listed
        && let Some(by) = policy.make.by
    {
        let claim = check.kept.filter(|c| at_least(c.layer, by.as_layer()));
        let ok = matches_declaration(
            now.declared.get(check.thing),
            check.facts,
            claim.map(|c| c.keeper.as_str()),
            claim.map(|c| c.file.as_str()),
            check.runs,
            by,
        );
        if !ok {
            return Some(Block::new(BlockReason::NotListed, Some(by.as_layer())));
        }
    }
    check.runs.and_then(|r| runs_block(&policy, r))
}

/// Live write refusal for a thing's `runs` (`writeBlock`).
pub fn write_block(
    now: &PolicyNow,
    facts: &KindFacts,
    row: &JudgedRow,
    runs: &ThingRuns,
    writer: &Writer,
) -> Option<Block> {
    let policy = now.compiled.of(facts)?;
    if let Some(block) = invalid_or_no_make(&policy) {
        return Some(block);
    }
    if policy.make.rule == MakeRule::Listed
        && let Some(by) = policy.make.by
    {
        let keeper_pair = match writer {
            Writer::Keeper { keeper, file }
                if row.kept_by.as_deref() == Some(keeper.as_str())
                    && row.kept_file.as_deref() == Some(file.as_str()) =>
            {
                Some((keeper.as_str(), file.as_str()))
            }
            _ => None,
        };
        let ok = keeper_pair.is_some_and(|(k, f)| {
            matches_declaration(now.declared.get(&row.thing), facts, Some(k), Some(f), Some(runs), by)
        });
        if !ok {
            return Some(Block::new(BlockReason::NotListed, Some(by.as_layer())));
        }
    }
    runs_block(&policy, runs)
}

/// Runtime execution check against captured `runs` (`runBlock`).
pub fn run_block(block: Option<&Block>, current_runs: Option<&ThingRuns>, captured: &ThingRuns) -> Option<Block> {
    if let Some(existing) = block {
        return Some(existing.clone());
    }
    match current_runs {
        Some(actual) if same_runs(actual, captured) => None,
        _ => Some(Block::new(BlockReason::Checking, None)),
    }
}

/// Refuses a write to a locked field on a seeded thing (`lockRefusal`).
pub fn lock_refusal(
    now: &PolicyNow,
    kind: &str,
    thing: &ThingId,
    field: &str,
    from: &Value,
    to: &Value,
) -> Option<PolicyRefusal> {
    let (by, seed, fields) = active_lock_entry(now, kind)?;
    if seed != Some(thing) {
        return None;
    }
    let locked = fields.get(field)?;
    if from == to {
        return None;
    }
    if let LockedField::Value { value } = locked
        && to == value
    {
        return None;
    }
    Some(PolicyRefusal::Locked {
        kind: kind.to_owned(),
        field: field.to_owned(),
        by,
    })
}

/// Returns the locked switch protecting `thing` from removal, if any (`protects`).
pub fn protects<'a>(now: &'a PolicyNow, thing: &ThingId) -> Option<&'a LockedKeep> {
    let keep = now.keeps.get(thing)?;
    let (_, _, fields) = active_lock_entry(now, &keep.kind)?;
    let field = fields.get(&keep.field)?;
    match field {
        LockedField::Frozen => Some(keep),
        LockedField::Value { value } if value == &Value::Bool(true) => Some(keep),
        _ => None,
    }
}

/// Refuses removing `thing` or a workspace holding it while protected by a locked switch (`keptRefusal`).
pub fn kept_refusal(now: &PolicyNow, thing: &ThingId, inside: bool) -> Option<PolicyRefusal> {
    let keep = protects(now, thing)?;
    let (by, _, _) = active_lock_entry(now, &keep.kind)?;
    Some(PolicyRefusal::Kept {
        thing: thing.as_str().to_owned(),
        lock_kind: keep.kind.clone(),
        lock_field: keep.field.clone(),
        by,
        inside,
    })
}

fn active_lock_entry<'a>(
    now: &'a PolicyNow,
    kind: &str,
) -> Option<(PolicyLayer, Option<&'a ThingId>, &'a BTreeMap<String, LockedField>)> {
    if let Some(gate) = now.gates.get(kind) {
        return Some((gate.by(), gate.seed(), gate.fields()));
    }
    now.locked
        .get(kind)
        .map(|entry| (entry.by, entry.seed.as_ref(), &entry.fields))
}
