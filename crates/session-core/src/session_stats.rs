//! The session's runtime counters (`ultron/session-stats.ts`): what the runtime sees while a session runs and no
//! other session value keeps, for the session report (`/usage`, `ultron usage`). They are the session value
//! `ultron.module/stats`, written as the TypeScript recorder writes it, so either implementation reads the other's.
//!
//! Cells are counted where they run (every lane's `rlm` tool), host requests where the kernels make them, guard
//! outcomes as the file hooks record them, steers as they are queued for the root, refused work as the usage ledger
//! refuses it, merges and subagent models as the delegation host settles them. Nothing here holds code, output,
//! paths or prompts: only counts, API names, task ids and times.
//!
//! Recording never fails and never blocks on the store: changes are counted in memory and saved
//! `flush_ms` (500 ms) after the first unsaved one, and on [`SessionStats::flush`]. A store that cannot be written
//! keeps the counters in memory and the next change tries again; a stored document in a format this build does not
//! know is left as it is.

use crate::json_ext::JsonExt;
mod external_root;

use crate::durable_store::{SharedSession, lock as lock_session};
use jsrt::sync;
use ultron_json::{JsonValue as Value};
use session_journal::Write;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;
use usage::stats::{SESSION_STATS_MODULE, STATS_VERSION, cell_apis, classify_nudge, stats_lane};

/// Distinct host request types kept (later ones are not added), and task ids kept per map (the newest).
const MAX_KEYS: usize = 200;
/// How long after the first unsaved change the counters are saved.
pub const DEFAULT_FLUSH: Duration = Duration::from_millis(500);

fn count(value: Option<&Value>) -> f64 {
    match value.and_then(Value::as_f64) {
        Some(n) if n.is_finite() && n >= 0.0 => n,
        _ => 0.0,
    }
}

fn empty_cells() -> Value {
    json!({"count": 0, "failed": 0, "apis": {}})
}

fn empty_guard() -> Value {
    json!({"checks": 0, "blocked": 0, "unchecked": 0, "afterChecks": 0, "afterFindings": 0, "ms": 0})
}

/// `emptySessionStats(root, now)`.
pub fn empty_session_stats(root: &str, now: u64) -> Value {
    json!({
        "version": STATS_VERSION,
        "root": root,
        "since": now,
        "updatedAt": now,
        "cells": {"root": empty_cells(), "subagents": empty_cells(), "other": empty_cells()},
        "hostCalls": {},
        "secretsMasked": 0,
        "guards": {},
        "nudges": {"toolRounds": 0, "wait": 0, "skill": 0},
        "usageLimitBlocks": 0,
        "merges": {},
        "childModels": {},
        "externalTurns": {"count": 0, "wallMs": 0},
    })
}

/// `parseSessionStats`: a stored document with every field present, or None when `saved` is not one (not an object,
/// or another version). Unknown fields are dropped and malformed counters read as zero.
pub fn parse_session_stats(saved: &Value) -> Option<Value> {
    usage::stats::parse_session_stats(Some(saved)).map(|stats| stats.to_json())
}

/// What the store holds, read as `readVersioned` reads it.
pub enum Stored {
    /// Nothing usable (no value, or not a stats document): count from zero.
    Fresh,
    /// A stats document (an unversioned one reads as version 1).
    Document(Value),
    /// A document in a format version this build does not know: counted in memory, never overwritten.
    Foreign,
}

/// `parseSessionStats(readVersioned("ultron.module/stats", saved))`.
pub fn read_stored(saved: Option<&Value>) -> Stored {
    let Some(Value::Object(document)) = saved else {
        return Stored::Fresh;
    };
    let mut document = document.clone();
    match document.get("version") {
        None => {
            document.insert("version".into(), json!(STATS_VERSION));
        }
        Some(version) if version.as_f64() == Some(STATS_VERSION as f64) && version.is_number() => {}
        Some(_) => return Stored::Foreign,
    }
    parse_session_stats(&Value::Object(document)).map_or(Stored::Fresh, Stored::Document)
}

/// Where the counters are kept (`HostModuleStore`).
pub trait StatsStore: Send + Sync {
    fn read(&self) -> Result<Option<Value>, String>;
    fn write(&self, document: &Value) -> Result<(), String>;
}

/// The session value `ultron.module/stats` of a session journal (`createSessionModuleStore(session, "stats")`).
pub struct SessionStore(pub SharedSession);

impl StatsStore for SessionStore {
    fn read(&self) -> Result<Option<Value>, String> {
        Ok(lock_session(&self.0)
            .value(session_journal::ns::MODULE, SESSION_STATS_MODULE)
            .cloned())
    }

    fn write(&self, document: &Value) -> Result<(), String> {
        lock_session(&self.0)
            .commit(&[Write::set(
                session_journal::ns::MODULE,
                SESSION_STATS_MODULE,
                document.clone(),
            )])
            .map(|_| ())
    }
}

/// Milliseconds since the epoch (tests: a fake clock).
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

/// One guard outcome (`GuardRecord`, the fields counted here).
pub struct GuardOutcome<'a> {
    pub guard: &'a str,
    /// `before_write`, `before_shell` or `after_cell`.
    pub phase: &'a str,
    /// `allowed`, `blocked`, `unchecked`, `clean`, `advisory` or `findings`.
    pub outcome: &'a str,
    pub ms: f64,
}

type Change = Box<dyn Fn(&mut Value) + Send>;

struct State {
    document: Value,
    store: Option<Arc<dyn StatsStore>>,
    /// Changes made before the stored document was read; applied on top of it once it is.
    early: Option<Vec<Change>>,
    dirty: bool,
    /// A save is scheduled (`#timer`).
    timer: bool,
    closed: bool,
    foreign: bool,
    open_turns: HashMap<String, u64>,
}

struct Shared {
    state: Mutex<State>,
    /// Wakes the scheduled save early (a flush or close took its place).
    wake: Condvar,
    /// Saves run one at a time, in order.
    writes: Mutex<()>,
    now: Clock,
    flush_after: Duration,
}

/// `SessionStatsRecorder`: counts in memory and saves the document shortly after a change.
pub struct SessionStats {
    shared: Arc<Shared>,
}

impl Drop for SessionStats {
    fn drop(&mut self) {
        sync::lock(&self.shared.state).timer = false;
        self.shared.wake.notify_all();
    }
}

fn add(value: &mut Value, n: f64) {
    *value = jsrt::json::number(count(Some(value)) + n);
}

/// `keep(map, key, value)`: `key` as the newest entry of a bounded map (the oldest past [`MAX_KEYS`] are dropped).
fn keep(map: &mut Value, key: &str, value: &str) {
    let Some(map) = map.as_object_mut() else {
        return;
    };
    map.remove(key);
    map.insert(key.to_string(), json!(value));
    let excess = map.len().saturating_sub(MAX_KEYS);
    let old: Vec<String> = map.keys().take(excess).cloned().collect();
    for key in old {
        map.remove(&key);
    }
}

impl SessionStats {
    /// A recorder for a session whose root is `root` (`lane`, or `external` for Claude Code over MCP), counting
    /// from `now()`; it saves to nothing until [`SessionStats::attach`] gives it its store.
    pub fn new(root: &str, now: Clock, flush_after: Duration) -> SessionStats {
        let document = empty_session_stats(root, now());
        SessionStats {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    document,
                    store: None,
                    early: Some(Vec::new()),
                    dirty: false,
                    timer: false,
                    closed: false,
                    foreign: false,
                    open_turns: HashMap::new(),
                }),
                wake: Condvar::new(),
                writes: Mutex::new(()),
                now,
                flush_after,
            }),
        }
    }

    /// A recorder on the system clock that saves 500 ms after a change.
    pub fn system(root: &str) -> SessionStats {
        SessionStats::new(root, Arc::new(|| jsrt::date::now_ms() as u64), DEFAULT_FLUSH)
    }

    /// Read the stored counters from `store` and keep counting on top of them (`#load`); changes made before are
    /// applied to what was stored. The session keeps the kind of root it has now.
    pub fn attach(&self, store: Arc<dyn StatsStore>) {
        let read = store.read();
        let mut state = sync::lock(&self.shared.state);
        if state.store.is_some() || state.early.is_none() {
            return;
        }
        match read.map(|saved| read_stored(saved.as_ref())) {
            Ok(Stored::Document(mut stored)) => {
                stored.set("root", state.document.at("root").clone());
                state.document = stored;
            }
            Ok(Stored::Foreign) | Err(_) => state.foreign = true,
            Ok(Stored::Fresh) => {}
        }
        state.store = Some(store);
        let early = state.early.take().unwrap_or_default();
        let changed = !early.is_empty();
        for change in &early {
            change(&mut state.document);
        }
        if changed {
            self.schedule(&mut state);
        }
    }

    fn change(&self, change: impl Fn(&mut Value) + Send + 'static) {
        let mut state = sync::lock(&self.shared.state);
        if state.closed {
            return;
        }
        if let Some(early) = &mut state.early {
            early.push(Box::new(change));
            return;
        }
        change(&mut state.document);
        self.schedule(&mut state);
    }

    fn schedule(&self, state: &mut State) {
        state.dirty = true;
        state.document.set("updatedAt", json!((self.shared.now)()));
        if state.timer || state.closed {
            return;
        }
        state.timer = true;
        let shared = self.shared.clone();
        std::thread::spawn(move || {
            let state = sync::lock(&shared.state);
            let (mut state, _) = shared
                .wake
                .wait_timeout_while(state, shared.flush_after, |s| s.timer)
                .unwrap_or_else(PoisonError::into_inner);
            if !state.timer {
                return;
            }
            state.timer = false;
            drop(state);
            save(&shared);
        });
    }

    /// Something ran in the session: its counters are saved even while they are all zero.
    pub fn touch(&self) {
        self.change(|_| {});
    }

    /// One cell ran on `lane`: whether it failed, and how many secrets were masked in its output.
    pub fn cell(&self, lane: &str, code: &str, failed: bool, masked: usize) {
        let (apis, cells) = (cell_apis(code), stats_lane(lane));
        self.change(move |document| {
            let Some(cells) = document
                .get_mut("cells")
                .and_then(|c| c.get_mut(cells))
            else {
                return;
            };
            if let Some(count) = cells.get_mut("count") {
                add(count, 1.0);
            }
            if failed
                && let Some(f) = cells.get_mut("failed")
            {
                add(f, 1.0);
            }
            if let Some(api_map) = cells.get_mut("apis").and_then(Value::as_object_mut) {
                for api in &apis {
                    if !api_map.contains_key(api) {
                        api_map.insert((*api).to_string(), json!(0));
                    }
                    if let Some(entry) = api_map.get_mut(api) {
                        add(entry, 1.0);
                    }
                }
            }
            if let Some(secrets) = document.get_mut("secretsMasked") {
                add(secrets, masked as f64);
            }
        });
    }

    /// A kernel made a host request of this type.
    pub fn host_call(&self, kind: &str) {
        let kind = kind.to_string();
        self.change(move |document| {
            let Some(calls) = document.get_mut("hostCalls").and_then(Value::as_object_mut) else {
                return;
            };
            if !calls.contains_key(&kind) && calls.len() >= MAX_KEYS {
                return;
            }
            if !calls.contains_key(&kind) {
                calls.insert(kind.clone(), json!(0));
            }
            if let Some(entry) = calls.get_mut(&kind) {
                add(entry, 1.0);
            }
        });
    }

    /// One guard outcome (Loki, extensions).
    pub fn guard(&self, record: &GuardOutcome<'_>) {
        let (name, ms) = (record.guard.to_string(), record.ms);
        let before = matches!(record.phase, "before_write" | "before_shell");
        let (blocked, unchecked) = (record.outcome == "blocked", record.outcome == "unchecked");
        let findings = matches!(record.outcome, "findings" | "unchecked");
        self.change(move |document| {
            let Some(guards) = document.get_mut("guards").and_then(Value::as_object_mut) else {
                return;
            };
            if !guards.contains_key(&name) {
                guards.insert(name.clone(), empty_guard());
            }
            let Some(guard) = guards.get_mut(&name) else {
                return;
            };
            if let Some(v) = guard.get_mut("ms") {
                add(v, count(Some(&json!(ms))));
            }
            if before {
                if let Some(v) = guard.get_mut("checks") {
                    add(v, 1.0);
                }
                if blocked
                    && let Some(v) = guard.get_mut("blocked")
                {
                    add(v, 1.0);
                }
                if unchecked
                    && let Some(v) = guard.get_mut("unchecked")
                {
                    add(v, 1.0);
                }
            } else {
                if let Some(v) = guard.get_mut("afterChecks") {
                    add(v, 1.0);
                }
                if findings
                    && let Some(v) = guard.get_mut("afterFindings")
                {
                    add(v, 1.0);
                }
            }
        });
    }

    /// A steer sent to the root; text that is not one of the known steers is not counted.
    pub fn nudge(&self, message: &str) {
        let Some(kind) = classify_nudge(message) else {
            return;
        };
        self.change(move |document| {
            if let Some(v) = document.get_mut("nudges").and_then(|n| n.get_mut(kind)) {
                add(v, 1.0);
            }
        });
    }

    /// A tool call, model request or admission refused because a root's limit was hit.
    pub fn usage_limit_block(&self) {
        self.change(|document| {
            if let Some(v) = document.get_mut("usageLimitBlocks") {
                add(v, 1.0);
            }
        });
    }

    /// How `rlm.merge` ended for a worktree child.
    pub fn merge(&self, task_id: &str, status: &str) {
        let (task_id, status) = (task_id.to_string(), status.to_string());
        self.change(move |document| {
            if let Some(v) = document.get_mut("merges") {
                keep(v, &task_id, &status);
            }
        });
    }

    /// The model an `rlm.spawn` subagent ran on.
    pub fn child_model(&self, task_id: &str, model: &str) {
        let (task_id, model) = (task_id.to_string(), model.to_string());
        self.change(move |document| {
            if let Some(v) = document.get_mut("childModels") {
                keep(v, &task_id, &model);
            }
        });
    }

    /// A turn of an external root began (Claude Code's UserPromptSubmit, or its first cell).
    pub fn external_turn_started(&self, turn: &str) {
        {
            let mut state = sync::lock(&self.shared.state);
            if state.open_turns.contains_key(turn) {
                return;
            }
            let now = (self.shared.now)();
            state.open_turns.insert(turn.to_string(), now);
        }
        self.change(|document| {
            if let Some(v) = document.get_mut("externalTurns").and_then(|t| t.get_mut("count")) {
                add(v, 1.0);
            }
        });
    }

    pub fn external_turn_ended(&self, turn: &str) {
        let elapsed = {
            let mut state = sync::lock(&self.shared.state);
            let Some(started) = state.open_turns.remove(turn) else {
                return;
            };
            (self.shared.now)().saturating_sub(started)
        };
        self.change(move |document| {
            if let Some(v) = document.get_mut("externalTurns").and_then(|t| t.get_mut("wallMs")) {
                add(v, elapsed as f64);
            }
        });
    }

    /// The counters as they are now, saved or not.
    pub fn snapshot(&self) -> Value {
        let state = sync::lock(&self.shared.state);
        let mut document = state.document.clone();
        for change in state.early.iter().flatten() {
            change(&mut document);
        }
        document
    }

    /// Save unsaved changes now. Never fails: a store that refuses the write leaves them for the next change.
    pub fn flush(&self) {
        {
            let mut state = sync::lock(&self.shared.state);
            state.timer = false;
        }
        self.shared.wake.notify_all();
        save(&self.shared);
    }

    /// Save and stop recording (open external turns end now).
    pub fn close(&self) {
        let open: Vec<String> = sync::lock(&self.shared.state).open_turns.keys().cloned().collect();
        for turn in open {
            self.external_turn_ended(&turn);
        }
        self.flush();
        let mut state = sync::lock(&self.shared.state);
        state.closed = true;
        state.timer = false;
        drop(state);
        self.shared.wake.notify_all();
    }
}

fn save(shared: &Shared) {
    let _one_at_a_time = sync::lock(&shared.writes);
    let (store, document) = {
        let mut state = sync::lock(&shared.state);
        let Some(store) = state.store.clone() else {
            return;
        };
        if !state.dirty || state.foreign {
            return;
        }
        state.dirty = false;
        (store, state.document.clone())
    };
    if store.write(&document).is_err() {
        sync::lock(&shared.state).dirty = true;
    }
}
