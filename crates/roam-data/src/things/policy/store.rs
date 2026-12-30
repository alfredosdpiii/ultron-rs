//! SQLite-backed policy store (`policy-store.ts`), snapshot serving (`policy-serve.ts`), and push driver (`policy-push.ts`).

use crate::things::ThingsWorld;
use crate::things::policy::records::PolicyRecords;
use crate::things::policy::schema::{PolicyError, policy_sql_err, with_policy_tx};
use crate::things::policy::workspace_locks::{EffectiveWorkspacePolicy, PushWorkspaceLockArgs, WorkspacePolicyLocks};
use roam_core::id::{ThingId, WorkspaceId};
use roam_core::policy_engine::{
    BindLockArgs, CompileOptions, CompiledPolicy, Declaration, FieldReportState, LayerInput, LayerReadState,
    LockOutcome, LockRequests, LockSettled, LockedKeep, Locks, MessageData, PolicyLayer, PolicyNow, PolicyReport,
    PolicyValuesInputs, PolicyValuesReport, ValueFieldSchema, at_least, build_policy_report,
    build_policy_values_report, compile_policy, same_kind_policy,
};
use roam_core::world::KindFacts;
use rusqlite::params;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// One config layer as taken by `PolicyStore::install_layers`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerTaken {
    pub input: LayerInput,
    pub state: LayerReadState,
}

/// Summary of what changed across a policy install or lock transition (`PolicyChange`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PolicyChange {
    pub kinds: BTreeSet<String>,
    pub things: BTreeSet<ThingId>,
    pub catalog: bool,
    pub access: BTreeSet<String>,
}

/// Result of pushing a seeded kind's file values and settling its lock (`policy-push.ts`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushOutcome {
    pub pushed_fields: Vec<String>,
    pub skipped_fields: Vec<String>,
    pub lock_in_force: bool,
    pub lock_taken: bool,
}

/// Stateful policy store coordinating layered compilation, lock state, pushed-value persistence,
/// and hierarchical workspace policy locks over `ThingsWorld`.
pub struct PolicyStore<'a> {
    world: &'a ThingsWorld,
    home: String,
    layers: Vec<LayerTaken>,
    unrestrictable: BTreeSet<String>,
    value_schemas: BTreeMap<String, BTreeMap<String, ValueFieldSchema>>,
    registration_epochs: BTreeMap<String, u64>,
    declarations: BTreeMap<ThingId, Declaration>,
    keeps: BTreeMap<ThingId, LockedKeep>,
    locks: LockRequests,
    now: Option<PolicyNow>,
    report: Option<PolicyReport>,
    field_states: BTreeMap<(String, String), FieldReportState>,
    lock_failures: BTreeMap<String, MessageData>,
}

impl<'a> PolicyStore<'a> {
    pub fn new(world: &'a ThingsWorld, home: impl Into<String>) -> Self {
        Self {
            world,
            home: home.into(),
            layers: Vec::new(),
            unrestrictable: BTreeSet::new(),
            value_schemas: BTreeMap::new(),
            registration_epochs: BTreeMap::new(),
            declarations: BTreeMap::new(),
            keeps: BTreeMap::new(),
            locks: LockRequests::new(),
            now: None,
            report: None,
            field_states: BTreeMap::new(),
            lock_failures: BTreeMap::new(),
        }
    }

    /// Current installed snapshot, if installed.
    pub fn snapshot(&self) -> Option<&PolicyNow> {
        self.now.as_ref()
    }

    /// Current value-free restriction report.
    pub fn report(&self) -> Option<&PolicyReport> {
        self.report.as_ref()
    }

    /// Current lock requests map.
    pub fn lock_requests(&self) -> &LockRequests {
        &self.locks
    }

    /// Returns true iff effects may act on `kind`'s stored values now (`effectsOpen`).
    pub fn effects_open(&self, kind: &str) -> bool {
        let Some(ref now) = self.now else {
            return false;
        };
        let registered = self.world.lock().kinds.facts_of(kind).is_some();
        registered && !now.gates.contains_key(kind)
    }

    /// Configures per-kind value field schemas used during `compile_policy`.
    pub fn set_value_schemas(&mut self, kind: impl Into<String>, schemas: BTreeMap<String, ValueFieldSchema>) {
        self.value_schemas.insert(kind.into(), schemas);
    }

    /// Marks an interface as restrictable or unrestrictable and recompiles if already installed (`interfacesChanged`).
    pub fn set_interface_restrictable(
        &mut self,
        interface_name: impl Into<String>,
        restrictable: bool,
        now_ms: i64,
    ) -> Option<PolicyChange> {
        let name = interface_name.into();
        if restrictable {
            self.unrestrictable.remove(&name);
        } else {
            self.unrestrictable.insert(name);
        }
        let generation = self.now.as_ref()?.compiled.generation;
        let compiled = self.compile_current(generation);
        Some(self.install_compiled(compiled, false, now_ms))
    }

    /// Registers or replaces a keeper declaration; strongest layer wins per `ThingId`.
    pub fn put_declaration(&mut self, thing: ThingId, decl: Declaration) {
        if let Some(existing) = self.declarations.get(&thing)
            && at_least(existing.layer, decl.layer)
            && existing.layer != decl.layer
        {
            return;
        }
        self.declarations.insert(thing, decl);
    }

    /// Removes a keeper declaration by `ThingId`.
    pub fn remove_declaration(&mut self, thing: &ThingId) -> bool {
        self.declarations.remove(thing).is_some()
    }

    /// Registers a locked-keep mapping protecting `thing` while `keep.kind`/`keep.field` is locked true/frozen.
    pub fn put_locked_keep(&mut self, thing: ThingId, keep: LockedKeep) {
        self.keeps.insert(thing, keep);
    }

    /// Bumps the registration epoch for `kind` (causing any existing lock request on it to re-gate on next install).
    pub fn bump_registration(&mut self, kind: impl Into<String>) {
        let entry = self.registration_epochs.entry(kind.into()).or_insert(0);
        *entry += 1;
    }

    /// Installs a new config generation (strictly monotonic: ignores generations `<=` installed).
    pub fn install_layers(
        &mut self,
        layers: Vec<LayerTaken>,
        generation: u64,
        now_ms: i64,
    ) -> Result<Option<PolicyChange>, PolicyError> {
        if self.now.as_ref().is_some_and(|n| generation <= n.compiled.generation) {
            return Ok(None);
        }
        self.persist_layers(&layers, generation)?;
        self.layers = layers;
        let compiled = self.compile_current(generation);
        let change = self.install_compiled(compiled, false, now_ms);
        self.prune_unnamed_records()?;
        Ok(Some(change))
    }

    /// Re-resolves declarations/kinds/keeps at the current generation (`resolveAgain`).
    pub fn resolve_again(&mut self, now_ms: i64) -> Option<PolicyChange> {
        let compiled = self.now.as_ref()?.compiled.clone();
        Some(self.install_compiled(compiled, false, now_ms))
    }

    /// Re-gates every requested lock after a store restore (`restored`).
    pub fn restored(&mut self, now_ms: i64) -> Option<PolicyChange> {
        let compiled = self.now.as_ref()?.compiled.clone();
        Some(self.install_compiled(compiled, true, now_ms))
    }

    /// Binds a newly created seeded thing into an unbound lock gate (`seedMade`).
    pub fn seed_made(&mut self, kind: &str, seed: ThingId) -> Option<PolicyChange> {
        let before = self.now.as_ref()?;
        let cur = Locks {
            gates: before.gates.clone(),
            locked: before.locked.clone(),
        };
        let next = self.locks.seed_made(&cur, kind, seed)?;
        Some(self.apply_locks(next))
    }

    /// Binds request `serial` to `seed` and converted values (`bindLock`).
    pub fn bind_lock(
        &mut self,
        kind: &str,
        serial: u64,
        seed: ThingId,
        values: &BTreeMap<String, Value>,
        now_ms: i64,
    ) -> Option<PolicyChange> {
        let before = self.now.as_ref()?;
        let cur = Locks {
            gates: before.gates.clone(),
            locked: before.locked.clone(),
        };
        let next = self.locks.bind(
            &cur,
            BindLockArgs {
                kind,
                serial,
                seed,
                values,
                now_ms,
            },
        )?;
        Some(self.apply_locks(next))
    }

    /// Settles lock request `serial` from a verified read or failure (`settleLock`).
    pub fn settle_lock(&mut self, kind: &str, serial: u64, outcome: LockOutcome) -> (Option<PolicyChange>, bool) {
        let Some(before) = self.now.as_ref() else {
            return (None, true);
        };
        if let LockOutcome::Failed(ref why) = outcome {
            self.lock_failures.insert(kind.to_owned(), why.clone());
        }
        let cur = Locks {
            gates: before.gates.clone(),
            locked: before.locked.clone(),
        };
        let LockSettled { locks, taken } = self.locks.settle(&cur, kind, serial, outcome);
        let change = locks.map(|next| self.apply_locks(next));
        (change, taken)
    }

    /// Expires attempt `since_ms` of lock request `serial` (`expireLock`).
    pub fn expire_lock(&mut self, kind: &str, serial: u64, since_ms: i64, why: MessageData) -> Option<PolicyChange> {
        let before = self.now.as_ref()?;
        self.lock_failures.insert(kind.to_owned(), why.clone());
        let cur = Locks {
            gates: before.gates.clone(),
            locked: before.locked.clone(),
        };
        let next = self.locks.expire(&cur, kind, serial, since_ms, why)?;
        Some(self.apply_locks(next))
    }

    /// Builds the current value-free `PolicyValuesReport` (`PolicyValuesView`).
    pub fn values_report(&self) -> Result<PolicyValuesReport, PolicyError> {
        let Some(ref now) = self.now else {
            return Err(PolicyError::NotInstalled);
        };
        let kinds = self.world.lock().kinds.facts_map().clone();
        let layer_inputs: Vec<LayerInput> = self.layers.iter().map(|l| l.input.clone()).collect();
        let inputs = PolicyValuesInputs {
            now,
            layers: &layer_inputs,
            kinds: &kinds,
            requests: self.locks.requests(),
            field_states: &self.field_states,
            lock_failures: &self.lock_failures,
        };
        Ok(build_policy_values_report(&inputs))
    }

    /// Pushes changed file values for seeded `kind` using clear-before-push records, then binds, verifies,
    /// and settles any active lock request (`policy-push.ts`).
    pub fn push_kind_values<W, R>(
        &mut self,
        kind: &str,
        seed: ThingId,
        now_ms: i64,
        mut write_field: W,
        mut read_all: R,
    ) -> Result<PushOutcome, PolicyError>
    where
        W: FnMut(&str, &Value) -> Result<(), String>,
        R: FnMut() -> Result<BTreeMap<String, Value>, String>,
    {
        let (policy, generation) = self.kind_policy_for_push(kind)?;
        let (pushed_fields, skipped_fields) =
            self.write_changed_fields(kind, &policy.values, generation, &mut write_field)?;
        let bound_values: BTreeMap<String, Value> =
            policy.values.into_iter().map(|(k, spec)| (k, spec.value)).collect();
        let (lock_in_force, lock_taken) = self.settle_kind_lock(kind, seed, &bound_values, now_ms, &mut read_all);
        Ok(PushOutcome {
            pushed_fields,
            skipped_fields,
            lock_in_force,
            lock_taken,
        })
    }

    fn write_changed_fields<W>(
        &mut self,
        kind: &str,
        values: &BTreeMap<String, roam_core::policy_engine::KindValueField>,
        generation: u64,
        write_field: &mut W,
    ) -> Result<(Vec<String>, Vec<String>), PolicyError>
    where
        W: FnMut(&str, &Value) -> Result<(), String>,
    {
        let records = PolicyRecords::new(self.world);
        let existing = records.of_kind(kind)?;
        let mut pushed = Vec::new();
        let mut skipped = Vec::new();
        for (field, spec) in values {
            if existing.get(field).is_some_and(|rec| rec.value == spec.value) {
                skipped.push(field.clone());
                self.field_states
                    .insert((kind.to_owned(), field.clone()), FieldReportState::Pushed);
                continue;
            }
            records.clear_field(kind, field)?;
            match write_field(field, &spec.value) {
                Ok(()) => {
                    records.record_pushed(kind, field, &spec.value, generation)?;
                    pushed.push(field.clone());
                    self.field_states
                        .insert((kind.to_owned(), field.clone()), FieldReportState::Pushed);
                }
                Err(reason) => {
                    self.field_states.insert(
                        (kind.to_owned(), field.clone()),
                        FieldReportState::Failed {
                            why: MessageData::things(reason),
                        },
                    );
                }
            }
        }
        Ok((pushed, skipped))
    }

    fn settle_kind_lock<R>(
        &mut self,
        kind: &str,
        seed: ThingId,
        bound_values: &BTreeMap<String, Value>,
        now_ms: i64,
        read_all: &mut R,
    ) -> (bool, bool)
    where
        R: FnMut() -> Result<BTreeMap<String, Value>, String>,
    {
        let Some(serial) = self.locks.request_for(kind).map(|r| r.serial) else {
            return (false, true);
        };
        let _ = self.bind_lock(kind, serial, seed, bound_values, now_ms);
        let outcome = match read_all() {
            Ok(map) => LockOutcome::Read(map),
            Err(err) => LockOutcome::Failed(MessageData::things(err)),
        };
        let (_, taken) = self.settle_lock(kind, serial, outcome);
        let in_force = self.now.as_ref().is_some_and(|n| n.locked.contains_key(kind));
        (in_force, taken)
    }

    fn kind_policy_for_push(&self, kind: &str) -> Result<(roam_core::policy_engine::KindPolicy, u64), PolicyError> {
        let Some(ref now) = self.now else {
            return Err(PolicyError::NotInstalled);
        };
        let facts = self
            .world
            .lock()
            .kinds
            .facts_of(kind)
            .cloned()
            .ok_or_else(|| PolicyError::PushFailed(format!("kind {kind} is not registered")))?;
        let policy = now
            .compiled
            .of(&facts)
            .unwrap_or_else(roam_core::policy_engine::KindPolicy::unrestricted);
        Ok((policy, now.compiled.generation))
    }

    /// Pushes a parent-dominant workspace policy lock with downward propagation.
    pub fn push_workspace_lock(&self, args: &PushWorkspaceLockArgs) -> Result<usize, PolicyError> {
        WorkspacePolicyLocks::new(self.world).push_lock(args)
    }

    /// Releases a workspace policy lock if `caller_layer` is strong enough.
    pub fn release_workspace_lock(
        &self,
        workspace: &WorkspaceId,
        key: &str,
        caller_layer: PolicyLayer,
    ) -> Result<bool, PolicyError> {
        WorkspacePolicyLocks::new(self.world).release_lock(workspace, key, caller_layer)
    }

    /// Resolves effective workspace policy map honoring top-down parent lock dominance.
    pub fn effective_workspace_policy(
        &self,
        workspace: &WorkspaceId,
    ) -> Result<BTreeMap<String, EffectiveWorkspacePolicy>, PolicyError> {
        WorkspacePolicyLocks::new(self.world).effective_policy(workspace)
    }

    fn compile_current(&self, generation: u64) -> CompiledPolicy {
        let inputs: Vec<LayerInput> = self.layers.iter().map(|l| l.input.clone()).collect();
        compile_policy(
            &inputs,
            CompileOptions {
                generation,
                home: self.home.clone(),
                unrestrictable: self.unrestrictable.clone(),
                value_schemas: self.value_schemas.clone(),
            },
        )
    }

    fn install_compiled(&mut self, compiled: CompiledPolicy, anew: bool, now_ms: i64) -> PolicyChange {
        let (facts_list, seeds) = self.snapshot_registered_kinds();
        let next_locks = self.reconcile_locks(&compiled, &facts_list, &seeds, anew, now_ms);
        let next_now = PolicyNow {
            compiled,
            gates: next_locks.gates,
            locked: next_locks.locked,
            declared: self.declarations.clone(),
            keeps: self.keeps.clone(),
        };
        let change = self.now.as_ref().map_or_else(PolicyChange::default, |prev| {
            diff_policy_now(prev, &next_now, &facts_list)
        });
        self.rebuild_report(&next_now.compiled, &facts_list);
        self.now = Some(next_now);
        change
    }

    fn reconcile_locks(
        &mut self,
        compiled: &CompiledPolicy,
        facts_list: &[KindFacts],
        seeds: &BTreeMap<String, ThingId>,
        anew: bool,
        now_ms: i64,
    ) -> Locks {
        let before = self.now.as_ref().map(|n| Locks {
            gates: n.gates.clone(),
            locked: n.locked.clone(),
        });
        let pairs: Vec<(&KindFacts, u64)> = facts_list
            .iter()
            .map(|f| (f, self.registration_epochs.get(&f.kind).copied().unwrap_or(0)))
            .collect();
        self.locks.install(before.as_ref(), compiled, pairs, anew, now_ms, |k| {
            seeds.get(k).cloned()
        })
    }

    fn rebuild_report(&mut self, compiled: &CompiledPolicy, facts_list: &[KindFacts]) {
        let layer_refs: Vec<(&LayerInput, LayerReadState)> = self.layers.iter().map(|l| (&l.input, l.state)).collect();
        self.report = Some(build_policy_report(compiled, &layer_refs, facts_list.iter()));
    }

    fn snapshot_registered_kinds(&self) -> (Vec<KindFacts>, BTreeMap<String, ThingId>) {
        let guard = self.world.lock();
        let facts: Vec<KindFacts> = guard.kinds.facts_map().values().cloned().collect();
        let mut seeds = BTreeMap::new();
        for f in &facts {
            if let Some(seed) = guard.kinds.locked_seed(&f.kind) {
                seeds.insert(f.kind.clone(), seed.clone());
            } else if let Some(thing) = guard.cache.things.values().find(|t| t.seeded && t.kind == f.kind) {
                seeds.insert(f.kind.clone(), thing.thing.clone());
            }
        }
        (facts, seeds)
    }

    fn apply_locks(&mut self, next: Locks) -> PolicyChange {
        let mut change = PolicyChange::default();
        if let Some(ref mut now) = self.now {
            collect_lock_diff(&now.gates, &now.locked, &next.gates, &next.locked, &mut change);
            now.gates = next.gates;
            now.locked = next.locked;
        }
        change.catalog = !change.access.is_empty();
        change
    }

    fn persist_layers(&self, layers: &[LayerTaken], generation: u64) -> Result<(), PolicyError> {
        let gen_i64 = i64::try_from(generation).unwrap_or(i64::MAX);
        let mut guard = self.world.lock();
        with_policy_tx(&mut guard.conn, |tx| {
            tx.execute("DELETE FROM things_policy_layers", [])
                .map_err(policy_sql_err)?;
            for taken in layers {
                let kinds_json =
                    serde_json::to_string(&taken.input.kinds).map_err(|e| PolicyError::Serialization(e.to_string()))?;
                let state_str = format!("{:?}", taken.state).to_ascii_lowercase();
                tx.execute(
                    "INSERT INTO things_policy_layers (layer, label, read_state, kinds_json, unreadable, generation)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        taken.input.layer.as_str(),
                        &taken.input.label,
                        &state_str,
                        &kinds_json,
                        taken.input.unreadable.as_deref(),
                        gen_i64,
                    ],
                )
                .map_err(policy_sql_err)?;
            }
            Ok(())
        })
    }

    fn prune_unnamed_records(&self) -> Result<(), PolicyError> {
        if self.layers.iter().any(|l| l.input.unreadable.is_some()) {
            return Ok(());
        }
        let mut named: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for taken in &self.layers {
            for (kind, entry) in &taken.input.kinds {
                if let Some(ref map) = entry.value {
                    named.entry(kind.clone()).or_default().extend(map.keys().cloned());
                }
            }
        }
        let _ = PolicyRecords::new(self.world).remove_unnamed(&named)?;
        Ok(())
    }
}

fn diff_policy_now(before: &PolicyNow, after: &PolicyNow, facts: &[KindFacts]) -> PolicyChange {
    let mut change = PolicyChange::default();
    for f in facts {
        let prev_pol = before.compiled.of(f);
        let next_pol = after.compiled.of(f);
        if !same_kind_policy(prev_pol.as_ref(), next_pol.as_ref()) {
            change.kinds.insert(f.kind.clone());
            change.catalog = true;
        }
    }
    for (thing, decl) in &after.declared {
        if before.declared.get(thing) != Some(decl) {
            change.things.insert(thing.clone());
        }
    }
    for thing in before.declared.keys() {
        if !after.declared.contains_key(thing) {
            change.things.insert(thing.clone());
        }
    }
    collect_lock_diff(&before.gates, &before.locked, &after.gates, &after.locked, &mut change);
    change
}

fn collect_lock_diff(
    before_gates: &BTreeMap<String, roam_core::policy_engine::LockGate>,
    before_locked: &BTreeMap<String, roam_core::policy_engine::LockEntry>,
    after_gates: &BTreeMap<String, roam_core::policy_engine::LockGate>,
    after_locked: &BTreeMap<String, roam_core::policy_engine::LockEntry>,
    change: &mut PolicyChange,
) {
    let mut all_kinds: BTreeSet<&str> = BTreeSet::new();
    all_kinds.extend(before_gates.keys().map(String::as_str));
    all_kinds.extend(before_locked.keys().map(String::as_str));
    all_kinds.extend(after_gates.keys().map(String::as_str));
    all_kinds.extend(after_locked.keys().map(String::as_str));
    for kind in all_kinds {
        if before_gates.get(kind) != after_gates.get(kind) || before_locked.get(kind) != after_locked.get(kind) {
            change.kinds.insert(kind.to_owned());
            change.access.insert(kind.to_owned());
        }
    }
}
