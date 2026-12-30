//! Dependency-tracked reactive views producing monotone snapshots and `chord-delta` patches.

use super::cursor::{DeltaLookup, RetentionPolicy, RetentionWindow};
use crate::ChordSqliteStore;
use crate::document::{DocumentAddress, DocumentSpec};
use crate::schema::StoreTableSchema;
use chord_delta::{Op, OrderedSpec, diff_revisions, sorted_splices};
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

/// Dependency tracked by a reactive view.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DependencyKey {
    Table(String),
    Document(String),
    State(String),
}

/// How a view computes deltas between consecutive revisions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewDiffMode {
    JsonDiff,
    Ordered(OrderedSpec),
}

/// A committed revision emitted when a reactive view's materialized value changes.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewUpdate {
    pub view_id: String,
    pub revision: u64,
    pub ops: Vec<Op>,
    pub snapshot: Value,
}

/// Closure computing a view's next JSON value when one of its dependencies changes.
pub type ViewComputeFn = Arc<dyn Fn() -> Result<Value, String> + Send + Sync>;

struct ViewEntry {
    id: String,
    mode: ViewDiffMode,
    deps: BTreeSet<DependencyKey>,
    current: Value,
    revision: u64,
    retention: RetentionWindow,
    compute: Option<ViewComputeFn>,
}

impl ViewEntry {
    fn commit_next(&mut self, next: Value) -> Option<ViewUpdate> {
        let next = normalize_view_value(&self.mode, next);
        let ops = compute_view_ops(&self.mode, &self.current, &next);
        if ops.is_empty() {
            return None;
        }
        self.revision = self.revision.saturating_add(1);
        self.current = next;
        self.retention.record(self.revision, ops.clone());
        Some(ViewUpdate {
            view_id: self.id.clone(),
            revision: self.revision,
            ops,
            snapshot: self.current.clone(),
        })
    }
}

/// Registry of dependency-tracked reactive views with monotone revision cursors and bounded retention.
pub struct ViewEngine {
    default_policy: RetentionPolicy,
    views: HashMap<String, ViewEntry>,
    dependents: HashMap<DependencyKey, BTreeSet<String>>,
}

impl ViewEngine {
    pub fn new(default_policy: RetentionPolicy) -> Self {
        Self {
            default_policy,
            views: HashMap::new(),
            dependents: HashMap::new(),
        }
    }

    pub fn register_state_view(
        &mut self,
        id: impl Into<String>,
        initial: Value,
        mode: ViewDiffMode,
        deps: impl IntoIterator<Item = DependencyKey>,
    ) {
        self.register_with_policy(id, initial, mode, deps, None, self.default_policy);
    }

    pub fn register_computed_view(
        &mut self,
        id: impl Into<String>,
        mode: ViewDiffMode,
        deps: impl IntoIterator<Item = DependencyKey>,
        compute: ViewComputeFn,
    ) -> Result<Value, String> {
        let initial = compute()?;
        let normalized = normalize_view_value(&mode, initial);
        self.register_with_policy(id, normalized.clone(), mode, deps, Some(compute), self.default_policy);
        Ok(normalized)
    }

    pub fn register_with_policy(
        &mut self,
        id: impl Into<String>,
        initial: Value,
        mode: ViewDiffMode,
        deps: impl IntoIterator<Item = DependencyKey>,
        compute: Option<ViewComputeFn>,
        policy: RetentionPolicy,
    ) {
        let id = id.into();
        let deps_set: BTreeSet<DependencyKey> = deps.into_iter().collect();
        for dep in &deps_set {
            self.dependents.entry(dep.clone()).or_default().insert(id.clone());
        }
        let current = normalize_view_value(&mode, initial);
        self.views.insert(
            id.clone(),
            ViewEntry {
                id,
                mode,
                deps: deps_set,
                current,
                revision: 0,
                retention: RetentionWindow::new(policy),
                compute,
            },
        );
    }

    pub fn unregister_view(&mut self, view_id: &str) -> bool {
        let Some(removed) = self.views.remove(view_id) else {
            return false;
        };
        for dep in removed.deps {
            if let Some(set) = self.dependents.get_mut(&dep) {
                set.remove(view_id);
                if set.is_empty() {
                    self.dependents.remove(&dep);
                }
            }
        }
        true
    }

    pub fn snapshot(&self, view_id: &str) -> Option<(u64, Value)> {
        self.views.get(view_id).map(|v| (v.revision, v.current.clone()))
    }

    pub fn delta_since(&self, view_id: &str, cursor_rev: u64) -> Option<DeltaLookup> {
        self.views
            .get(view_id)
            .map(|v| v.retention.lookup_since(cursor_rev, v.revision))
    }

    pub fn set_value(&mut self, view_id: &str, next: Value) -> Option<ViewUpdate> {
        self.views.get_mut(view_id)?.commit_next(next)
    }

    pub fn mutate_value(&mut self, view_id: &str, mutate: impl FnOnce(&mut Value)) -> Option<ViewUpdate> {
        let entry = self.views.get_mut(view_id)?;
        let mut next = entry.current.clone();
        mutate(&mut next);
        entry.commit_next(next)
    }

    /// Recompute only views depending on `dep` and return every changed view's committed update.
    pub fn invalidate(&mut self, dep: &DependencyKey) -> Result<Vec<ViewUpdate>, String> {
        let Some(affected) = self.dependents.get(dep).cloned() else {
            return Ok(Vec::new());
        };
        let mut updates = Vec::new();
        for view_id in affected {
            let Some(entry) = self.views.get_mut(&view_id) else {
                continue;
            };
            let Some(compute) = entry.compute.clone() else {
                continue;
            };
            let next = compute()?;
            if let Some(update) = entry.commit_next(next) {
                updates.push(update);
            }
        }
        Ok(updates)
    }

    pub fn view_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.views.keys().cloned().collect();
        ids.sort();
        ids
    }
}

/// Project all rows of a [`ChordSqliteStore`] table into a JSON array of row objects for reactive views.
pub fn snapshot_store_table(store: &ChordSqliteStore, schema: &StoreTableSchema) -> Result<Value, String> {
    let rows = store
        .scan_rows_key_ordered(schema, None, None)
        .map_err(|err| err.to_string())?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let mut obj = Map::new();
        for (col, val) in row {
            let json_val = match val {
                crate::RowValue::Null => Value::Null,
                crate::RowValue::Bool(b) => Value::Bool(b),
                crate::RowValue::Int(n) => Value::from(n),
                crate::RowValue::Str(s) => Value::String(s),
                crate::RowValue::Json(v) => v,
            };
            obj.insert(col, json_val);
        }
        out.push(Value::Object(obj));
    }
    Ok(Value::Array(out))
}

/// Project a [`ChordSqliteStore`] document at `address` into its JSON value (or `Value::Null` when absent).
pub fn snapshot_store_document(
    store: &ChordSqliteStore,
    address: &DocumentAddress,
    spec: &DocumentSpec,
) -> Result<Value, String> {
    let loaded = store.load_document(address, spec).map_err(|err| err.to_string())?;
    Ok(loaded.map_or(Value::Null, |doc| doc.value))
}

fn normalize_view_value(mode: &ViewDiffMode, value: Value) -> Value {
    match (mode, value) {
        (ViewDiffMode::Ordered(spec), Value::Array(mut rows)) => {
            spec.sort_rows(&mut rows);
            Value::Array(rows)
        }
        (_, other) => other,
    }
}

fn compute_view_ops(mode: &ViewDiffMode, before: &Value, after: &Value) -> Vec<Op> {
    match (mode, before, after) {
        (ViewDiffMode::Ordered(spec), Value::Array(old), Value::Array(new)) => sorted_splices(old, new, spec),
        _ => diff_revisions(before, after),
    }
}
