//! `tools.*`: extension tool calls from the REPL (`ultron/rlm/extension-tools.ts` `ExtensionToolCalls`). The kernel
//! calls a tool with `await tools.call(name, params)` / `await tools.<name>(...)` / `await mcp.call(...)` (the `mcp`
//! gateway is a tool like any other); the host runs it on its own thread through a [`ToolRunner`] with a cancel
//! signal. Every call is a record (name, label, status, elapsed time, input and result previews), journaled as the
//! module document `{version: 1, calls: [...]}`.
//!
//! A slow call detaches like a plain `bash`: after `yield_after` seconds the kernel gets a running snapshot, the call
//! keeps running in the host, and its end is reported to the [`ToolCallEnd`] observer (the session publishes it as a
//! `<runtime_event kind="tool_done">`). A cell that stops while waiting on a call it did not ask a handle for cancels
//! the call (its end then counts as awaited); an Esc abort of the root turn cancels the calls started under it
//! ([`ToolCalls::cancel_root`], `rootAborted`). A call does not outlive the worker: a journaled running call reads as
//! `interrupted` after a restart.
//!
//! Calls on a lane honor the tool's `executionMode` as the harness does for a model's tool calls: a "sequential" tool
//! waits for the lane's calls in flight and runs alone, and calls started after it wait for it (first come, first
//! served; [`LaneGate`]). A running call's progress (`onUpdate`) becomes its record's preview.
//!
//! Not ported: the records of native tool calls (the model's only tool is `rlm`).

use crate::store::read_versioned;
use crate::util::JsonExt;
use crate::util::{Clock, system_clock};
use crate::{ApiModule, Request};
use kernel::Signal;
use kernel::store::DocumentStore;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use ultron_json::{JsonMap, JsonValue};

pub const TOOL_RESULT_BYTES_ENV: &str = "ULTRON_TOOL_RESULT_BYTES";

pub const TOOL_CALL_MAX_ACTIVE: usize = 32;
pub const TOOL_CALL_MAX_RETAINED: usize = 64;
pub const TOOL_CALL_MAX_WAIT_SECONDS: f64 = 3600.0;
pub const DEFAULT_TOOL_RESULT_BYTES: usize = 256 * 1024;
pub const MAX_TOOL_RESULT_BYTES: usize = 512 * 1024;
const PREVIEW_CHARS: usize = 300;
const DETAILS_MAX_BYTES: usize = 64 * 1024;
const REPLY_TEXT_MAX_BYTES: usize = 768 * 1024;
const JOURNAL_VERSION: i64 = 1;

/// What the REPL learns about one extension tool (`ExtensionToolInfo`).
#[derive(Clone, Debug, PartialEq)]
pub struct ToolInfo {
    pub name: String,
    pub label: Option<String>,
    pub description: String,
    pub parameters: JsonValue,
    /// `"sequential"`: the tool runs alone among its lane's calls (Pi's `executionMode`).
    pub execution_mode: Option<String>,
}

/// A running call's partial result (`onUpdate(partial)`: `{content, details?}`).
pub type ToolUpdate<'a> = &'a (dyn Fn(&JsonValue) + Send + Sync);

/// The session's tools and how to run one (`ExtensionToolRunner`).
pub trait ToolRunner: Send + Sync {
    fn tools(&self) -> Vec<ToolInfo>;
    /// Runs tool `name` to its end (blocking); `cancel` aborts it. Ok is the tool result `{content, details}`.
    fn execute(
        &self,
        name: &str,
        call_id: &str,
        params: &JsonMap,
        cancel: &Signal,
    ) -> Result<JsonValue, String>;
    /// [`ToolRunner::execute`] with the tool's progress reported to `on_update` (`onUpdate`).
    fn execute_with_updates(
        &self,
        name: &str,
        call_id: &str,
        params: &JsonMap,
        cancel: &Signal,
        on_update: ToolUpdate<'_>,
    ) -> Result<JsonValue, String>;
}

/// The preview a call shows while it waits for its lane's gate.
pub const QUEUED_PREVIEW: &str = "queued: waiting for a sequential tool call on this lane";

/// A first-come-first-served readers-writer gate (`LaneGate`): parallel calls share it, an exclusive call holds it
/// alone, and a waiting exclusive call keeps later calls from overtaking it. Tickets are granted in [`LaneGate::pump`];
/// the caller holds the lock that guards the gate and waits on its condition variable.
#[derive(Default, Debug)]
pub struct LaneGate {
    queue: std::collections::VecDeque<(u64, bool)>,
    granted: std::collections::HashSet<u64>,
    shared: usize,
    exclusive: bool,
}

impl LaneGate {
    /// Queues `ticket`; true when it is granted at once.
    pub fn enqueue(&mut self, ticket: u64, exclusive: bool) -> bool {
        self.queue.push_back((ticket, exclusive));
        self.pump();
        self.granted.contains(&ticket)
    }

    pub fn is_granted(&self, ticket: u64) -> bool {
        self.granted.contains(&ticket)
    }

    /// A queued ticket gives up (its call was cancelled); later tickets may now run.
    pub fn withdraw(&mut self, ticket: u64) {
        self.queue.retain(|(t, _)| *t != ticket);
        self.pump();
    }

    /// A granted ticket's call ended.
    pub fn release(&mut self, ticket: u64, exclusive: bool) {
        if !self.granted.remove(&ticket) {
            return;
        }
        if exclusive {
            self.exclusive = false;
        } else {
            self.shared = self.shared.saturating_sub(1);
        }
        self.pump();
    }

    fn pump(&mut self) {
        while let Some(&(ticket, exclusive)) = self.queue.front() {
            if self.exclusive || (exclusive && self.shared > 0) {
                return;
            }
            self.queue.pop_front();
            if exclusive {
                self.exclusive = true;
            } else {
                self.shared += 1;
            }
            self.granted.insert(ticket);
        }
    }
}

/// A REPL call's end, as reported to the completion-event dispatcher (`ToolCallEnd`).
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCallEnd {
    /// The journaled record (`ToolCallRecord`).
    pub call: JsonValue,
    /// A cell was waiting on this call when it ended (the model already has the result).
    pub awaited: bool,
    /// Cancelled because its root turn was aborted: no event.
    pub root_aborted: bool,
}

/// The event-relevant view of a call's end: `None` when awaited, root-aborted, or not a REPL call (`toolEvent`).
pub fn tool_event(end: &ToolCallEnd) -> Option<(String, String, String, String)> {
    if end.awaited || end.root_aborted || end.call.at("source").as_str() != Some("repl") {
        return None;
    }
    let id = end.call.at("id").as_str().unwrap_or_default().to_string();
    Some((
        id.clone(),
        end.call
            .at("status")
            .as_str()
            .unwrap_or_default()
            .to_string(),
        tool_call_summary(&end.call, 240),
        format!("await tools.result(\"{id}\")"),
    ))
}

pub type ToolCallObserver = Arc<dyn Fn(ToolCallEnd) + Send + Sync>;
/// The usage root (root turn) a lane's call starts under.
pub type RootOf = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
struct Outcome {
    text: String,
    details: JsonValue,
    truncated: bool,
}

struct Live {
    cancel: Signal,
    waiters: usize,
    reason: Option<&'static str>,
}

#[derive(Default)]
struct State {
    loaded: bool,
    closed: bool,
    /// Journaled records in start order (`ToolCallRecord` objects).
    records: Vec<JsonValue>,
    live: HashMap<String, Live>,
    outcomes: HashMap<String, Outcome>,
    /// Per-lane gates that run "sequential" tools alone.
    gates: HashMap<String, LaneGate>,
    next_ticket: u64,
}

struct Inner {
    runner: Option<Arc<dyn ToolRunner>>,
    store: Arc<dyn DocumentStore>,
    output_bytes: usize,
    max_retained: usize,
    now: Clock,
    on_end: Mutex<Option<ToolCallObserver>>,
    roots: Mutex<Option<RootOf>>,
    state: Mutex<State>,
    changed: Condvar,
}

/// The `tools.*` host module and the session's REPL tool calls.
#[derive(Clone)]
pub struct ToolCalls {
    inner: Arc<Inner>,
}

/// `toolResultBudget`: ULTRON_TOOL_RESULT_BYTES within 1 KiB..512 KiB, default 256 KiB.
pub fn tool_result_budget(value: Option<&str>) -> usize {
    match value
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::parse::<i64>)
    {
        Some(Ok(bytes)) if bytes > 0 => (bytes as usize).clamp(1024, MAX_TOOL_RESULT_BYTES),
        _ => DEFAULT_TOOL_RESULT_BYTES,
    }
}

impl ToolCalls {
    /// `runner` is `None` in a session without extension tools: every call then fails with a clear message.
    pub fn new(runner: Option<Arc<dyn ToolRunner>>, store: Arc<dyn DocumentStore>) -> Self {
        Self {
            inner: Arc::new(Inner {
                runner,
                store,
                output_bytes: tool_result_budget(
                    std::env::var(TOOL_RESULT_BYTES_ENV).ok().as_deref(),
                ),
                max_retained: TOOL_CALL_MAX_RETAINED,
                now: system_clock(),
                on_end: Mutex::new(None),
                roots: Mutex::new(None),
                state: Mutex::new(State::default()),
                changed: Condvar::new(),
            }),
        }
    }

    /// Reports each REPL call's end (`onEnd`).
    pub fn on_end(&self, observer: ToolCallObserver) {
        *jsrt::sync::lock(&self.inner.on_end) = Some(observer);
    }

    /// The root a lane's calls start under (`NativeHostApi.rootOf`).
    pub fn set_roots(&self, roots: RootOf) {
        *jsrt::sync::lock(&self.inner.roots) = Some(roots);
    }

    fn runner(&self) -> Result<Arc<dyn ToolRunner>, String> {
        self.inner
            .runner
            .clone()
            .ok_or_else(|| "Extension tools are not available in this session".to_string())
    }

    fn now(&self) -> i64 {
        (self.inner.now)()
    }

    /// Loads the journal once: a call that was running when its worker stopped is `interrupted`.
    fn load(&self) -> Result<(), String> {
        let mut state = jsrt::sync::lock(&self.inner.state);
        if state.loaded {
            return Ok(());
        }
        let saved = read_versioned(
            "ultron.module/tool-calls",
            self.inner.store.read()?,
            "version",
        )?;
        let calls = saved
            .as_ref()
            .and_then(|saved| saved.get("calls"))
            .and_then(JsonValue::as_array)
            .cloned()
            .unwrap_or_default();

        let pending: Vec<String> =
            state.records.iter().map(|r| id_of(r).to_string()).collect();
        let now = self.now();
        let mut interrupted = false;

        let mut journaled = Vec::new();
        for mut call in calls {
            if pending.iter().any(|id| id == id_of(&call)) {
                continue;
            }
            if mark_interrupted(&mut call, now) {
                interrupted = true;
            }
            journaled.push(call);
        }

        journaled.append(&mut state.records);
        state.records = journaled;
        state.loaded = true;
        if interrupted {
            self.persist(&state);
        }
        Ok(())
    }

    fn persist(&self, state: &State) {
        let document = json!({"version": JOURNAL_VERSION, "calls": state.records});
        let _ = self.inner.store.write(&document);
    }

    fn tool(&self, name: Option<&JsonValue>) -> Result<ToolInfo, String> {
        let name = name
            .and_then(JsonValue::as_str)
            .filter(|n| !n.is_empty())
            .ok_or("tool name must be a non-empty string")?;
        let tools = self.runner()?.tools();
        let normalized = |value: &str| value.replace('-', "_");
        tools
            .iter()
            .find(|t| t.name == name)
            .or_else(|| tools.iter().find(|t| normalized(&t.name) == normalized(name)))
            .cloned()
            .ok_or_else(|| unknown_tool_error(name, &tools))
    }

    /// Starts a REPL call of tool `name` on `lane` under `root`; returns its id.
    pub fn start(
        &self,
        lane: &str,
        root: Option<String>,
        name: &str,
        params: JsonMap,
    ) -> Result<String, String> {
        let runner = self.runner()?;
        let id = format!("call-{}", jsrt::random::random_hex(4));
        let cancel = Signal::new();
        let exclusive = runner
            .tools()
            .iter()
            .find(|t| t.name == name)
            .is_some_and(|t| t.execution_mode.as_deref() == Some("sequential"));
        let ticket;
        {
            let mut state = jsrt::sync::lock(&self.inner.state);
            if state.closed {
                return Err("Extension tool calls are closed".into());
            }
            if state.live.len() >= TOOL_CALL_MAX_ACTIVE {
                return Err(format!(
                    "At most {TOOL_CALL_MAX_ACTIVE} extension tool calls can run at once"
                ));
            }
            let mut record = json!({
                "id": id,
                "lane": lane,
                "rootId": root,
                "source": "repl",
                "name": name,
                "label": tool_call_label(name, &params),
                "input": jsrt::json::preview(&JsonValue::Object(params.clone()), PREVIEW_CHARS),
                "status": "running",
                "startedAt": self.now(),
                "endedAt": null,
            });
            state.next_ticket += 1;
            ticket = state.next_ticket;
            if !state
                .gates
                .entry(lane.to_string())
                .or_default()
                .enqueue(ticket, exclusive)
            {
                record.set("preview", QUEUED_PREVIEW.into());
            }
            state.live.insert(
                id.clone(),
                Live {
                    cancel: cancel.clone(),
                    waiters: 0,
                    reason: None,
                },
            );
            state.records.push(record);
            self.prune(&mut state);
            self.persist(&state);
        }
        let (calls, call_id, name, lane) =
            (self.clone(), id.clone(), name.to_string(), lane.to_string());
        std::thread::spawn(move || {
            calls.run_call(runner, lane, call_id, name, params, ticket, exclusive, cancel);
        });
        Ok(id)
    }

    #[allow(clippy::too_many_arguments)]
    fn run_call(
        &self,
        runner: Arc<dyn ToolRunner>,
        lane: String,
        call_id: String,
        name: String,
        params: JsonMap,
        ticket: u64,
        exclusive: bool,
        cancel: Signal,
    ) {
        if let Err(error) = self.acquire(&lane, &call_id, ticket, &cancel) {
            self.finish(&call_id, Err(error));
            return;
        }

        let (updates, update_id) = (self.clone(), call_id.clone());
        let on_update = move |partial: &JsonValue| updates.progress(&update_id, partial);
        let result = runner.execute_with_updates(
            &name,
            &format!("repl-{call_id}"),
            &params,
            &cancel,
            &on_update,
        );
        self.release_gate(&lane, ticket, exclusive);
        self.finish(&call_id, result);
    }

    fn release_gate(&self, lane: &str, ticket: u64, exclusive: bool) {
        let mut state = jsrt::sync::lock(&self.inner.state);
        if let Some(gate) = state.gates.get_mut(lane) {
            gate.release(ticket, exclusive);
        }
        self.inner.changed.notify_all();
    }

    /// Waits for the lane's gate; a call cancelled while queued never starts.
    fn acquire(
        &self,
        lane: &str,
        id: &str,
        ticket: u64,
        cancel: &Signal,
    ) -> Result<(), String> {
        let mut state = jsrt::sync::lock(&self.inner.state);
        loop {
            let granted = state.gates.get(lane).is_some_and(|g| g.is_granted(ticket));
            if granted {
                clear_queued_preview(&mut state.records, id);
                return Ok(());
            }
            if cancel.is_aborted() {
                return Err(self.withdraw_cancelled(&mut state, lane, ticket, cancel));
            }
            state = self
                .inner
                .changed
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    fn withdraw_cancelled(
        &self,
        state: &mut State,
        lane: &str,
        ticket: u64,
        cancel: &Signal,
    ) -> String {
        if let Some(gate) = state.gates.get_mut(lane) {
            gate.withdraw(ticket);
        }
        self.inner.changed.notify_all();
        cancel
            .reason()
            .unwrap_or_else(|| "tool call cancelled".into())
    }

    /// `onUpdate(partial)`: a running call's latest progress text is its preview.
    fn progress(&self, id: &str, partial: &JsonValue) {
        let text = result_text(partial);
        if text.is_empty() {
            return;
        }
        let mut state = jsrt::sync::lock(&self.inner.state);
        if !state.live.contains_key(id) {
            return;
        }
        if let Some(record) = state.records.iter_mut().find(|r| id_of(r) == id) {
            record.set(
                "preview",
                jsrt::json::preview(&JsonValue::from(text), PREVIEW_CHARS).into(),
            );
        }
    }

    fn finish(&self, id: &str, result: Result<JsonValue, String>) {
        let end = {
            let mut state = jsrt::sync::lock(&self.inner.state);
            let Some(live) = state.live.remove(id) else {
                return;
            };
            let now = self.now();
            let outcome = match (&result, live.cancel.is_aborted()) {
                (Ok(result), false) => Some(self.outcome(result)),
                _ => None,
            };

            let Some(index) = state.records.iter().position(|r| id_of(r) == id) else {
                return;
            };
            let record = state.records[index]
                .as_object_mut()
                .expect("records are objects");
            apply_finish_record(
                record,
                now,
                live.cancel.is_aborted(),
                &result,
                outcome.as_ref(),
            );
            if let Some(outcome) = outcome {
                state.outcomes.insert(id.to_string(), outcome);
            }
            self.persist(&state);
            let call = state.records[index].clone();
            self.inner.changed.notify_all();
            (live.reason != Some("closed")).then(|| ToolCallEnd {
                call,
                awaited: live.waiters > 0,
                root_aborted: live.reason == Some("root_aborted"),
            })
        };
        if let Some(end) = end {
            let observer = jsrt::sync::lock(&self.inner.on_end).clone();
            if let Some(observer) = observer {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    observer(end)
                }));
            }
        }
    }

    /// The result text bounded to the output budget (and the kernel frame), and the details bounded to 64 KiB.
    fn outcome(&self, result: &JsonValue) -> Outcome {
        let raw = result_text(result);
        let mut budget = self.inner.output_bytes;
        let mut text = host::cell::truncate_tool_output(&raw, budget, None);
        while jsrt::json::stringify(&JsonValue::from(text.as_str())).len()
            > REPLY_TEXT_MAX_BYTES
            && budget > 1024
        {
            budget /= 2;
            text = host::cell::truncate_tool_output(&raw, budget, None);
        }
        let mut details = result.get("details").cloned().unwrap_or(JsonValue::Null);
        if !details.is_null() && jsrt::json::stringify(&details).len() > DETAILS_MAX_BYTES {
            details =
                json!({"truncated": true, "preview": jsrt::json::preview(&details, 2000)});
        }
        Outcome {
            truncated: text != raw,
            text,
            details,
        }
    }

    /// Waits for call `id` at most `seconds` (`None`: until it ends), or until `signal` (the calling cell) aborts.
    fn wait(&self, id: &str, seconds: Option<f64>, signal: &Signal) {
        let deadline = seconds.map(|s| {
            Instant::now() + Duration::from_secs_f64((s * 1000.0).max(20.0) / 1000.0)
        });
        let mut state = jsrt::sync::lock(&self.inner.state);
        match state.live.get_mut(id) {
            Some(live) => live.waiters += 1,
            None => return,
        }
        loop {
            if !state.live.contains_key(id) || signal.is_aborted() {
                break;
            }
            let Some(slice) = next_wait_slice(deadline) else {
                break;
            };
            state = self
                .inner
                .changed
                .wait_timeout(state, slice)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
        if let Some(live) = state.live.get_mut(id) {
            live.waiters -= 1;
        }
    }

    /// Stops call `id` and waits for its end (`reason`: `cancelled`, `root_aborted` or `closed`).
    pub fn cancel(&self, id: &str, reason: &'static str) {
        let mut state = jsrt::sync::lock(&self.inner.state);
        let Some(live) = state.live.get_mut(id) else {
            return;
        };
        live.reason.get_or_insert(reason);
        live.cancel.abort(if reason == "root_aborted" {
            "turn aborted"
        } else {
            "tool call cancelled"
        });
        self.inner.changed.notify_all();
        while state.live.contains_key(id) {
            state = self
                .inner
                .changed
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    /// Esc aborted a root turn: stop every REPL call started under it.
    pub fn cancel_root(&self, root: &str) {
        let ids: Vec<String> = {
            let state = jsrt::sync::lock(&self.inner.state);
            state
                .records
                .iter()
                .filter(|r| {
                    state.live.contains_key(id_of(r))
                        && r.at("rootId").as_str() == Some(root)
                })
                .map(|r| id_of(r).to_string())
                .collect()
        };
        for id in ids {
            self.cancel(&id, "root_aborted");
        }
    }

    /// Running REPL calls of `lane` whose root is not `excluded`.
    pub fn running(&self, lane: &str, excluded: &dyn Fn(Option<&str>) -> bool) -> usize {
        let state = jsrt::sync::lock(&self.inner.state);
        state
            .records
            .iter()
            .filter(|r| {
                state.live.contains_key(id_of(r))
                    && r.at("lane").as_str() == Some(lane)
                    && !excluded(r.at("rootId").as_str())
            })
            .count()
    }

    /// Running and recent calls (`agents.status`), newest first.
    pub fn list(&self) -> Vec<JsonValue> {
        jsrt::sync::lock(&self.inner.state)
            .records
            .iter()
            .rev()
            .cloned()
            .collect()
    }

    /// Stops every running call without reporting their ends.
    pub fn close(&self) {
        let ids: Vec<String> = {
            let mut state = jsrt::sync::lock(&self.inner.state);
            state.closed = true;
            state.live.keys().cloned().collect()
        };
        for id in ids {
            self.cancel(&id, "closed");
        }
    }

    /// The wire form of a call for the kernel's ToolCall / ToolResult (`ToolCallSnapshot`).
    fn snapshot(&self, state: &State, record: &JsonValue) -> JsonValue {
        let id = id_of(record);
        let outcome = state.outcomes.get(id);
        let status = record.at("status").as_str().unwrap_or_default();
        let ended = record.at("endedAt").as_i64().unwrap_or_else(|| self.now());
        let elapsed = (((ended - record.at("startedAt").as_i64().unwrap_or(ended)) as f64)
            / 100.0)
            .round()
            / 10.0;
        let error = match record.get("error") {
            Some(error) => error.clone(),
            None if status == "completed" && outcome.is_none() => {
                "the result is no longer held (the worker restarted or the call is too old)"
                    .into()
            }
            None => JsonValue::Null,
        };
        json!({
            "id": id,
            "name": record.at("name"),
            "label": record.at("label"),
            "lane": record.at("lane"),
            "status": status,
            "running": status == "running",
            "ok": status == "completed",
            "text": outcome.map_or(JsonValue::Null, |o| JsonValue::from(o.text.as_str())),
            "details": outcome.map_or(JsonValue::Null, |o| o.details.clone()),
            "truncated": outcome.is_some_and(|o| o.truncated),
            "elapsed_seconds": elapsed,
            "error": error,
        })
    }

    fn snapshot_of(&self, id: &str) -> Result<JsonValue, String> {
        let state = jsrt::sync::lock(&self.inner.state);
        let record = state
            .records
            .iter()
            .find(|r| id_of(r) == id)
            .ok_or_else(|| format!("Unknown tool call {id}"))?;
        Ok(self.snapshot(&state, record))
    }

    /// The root lane sees every REPL call; a child lane sees its own.
    fn visible(&self, id: Option<&JsonValue>, lane: &str) -> Result<String, String> {
        let id = id
            .and_then(JsonValue::as_str)
            .filter(|id| !id.is_empty())
            .ok_or("call id must be a nonempty string")?;
        let state = jsrt::sync::lock(&self.inner.state);
        match state.records.iter().find(|r| id_of(r) == id) {
            Some(record)
                if kernel::sees(lane, record.at("lane").as_str().unwrap_or_default()) =>
            {
                Ok(id.to_string())
            }
            _ => Err(format!("Unknown tool call {id}")),
        }
    }

    fn is_live(&self, id: &str) -> bool {
        jsrt::sync::lock(&self.inner.state).live.contains_key(id)
    }

    /// Bounded retention: drop the oldest finished calls beyond the cap.
    fn prune(&self, state: &mut State) {
        let excess = state.records.len().saturating_sub(self.inner.max_retained);
        if excess == 0 {
            return;
        }
        let drop: Vec<String> = state
            .records
            .iter()
            .filter(|r| r.at("status").as_str() != Some("running"))
            .take(excess)
            .map(|r| id_of(r).to_string())
            .collect();
        for id in &drop {
            state.outcomes.remove(id);
        }
        state
            .records
            .retain(|r| !drop.iter().any(|id| id == id_of(r)));
    }

    fn handle_list(&self, payload: &JsonMap) -> Result<JsonValue, String> {
        kernel::ops::fields("tools.list", payload)?;
        let tools = self.runner()?.tools();
        Ok(JsonValue::Array(
            tools.into_iter().map(tool_summary).collect(),
        ))
    }

    fn handle_describe(&self, payload: &JsonMap) -> Result<JsonValue, String> {
        kernel::ops::fields("tools.describe", payload)?;
        let tool = self.tool(payload.get("name"))?;
        let mut item = JsonMap::new();
        item.insert("name".into(), tool.name.into());
        if let Some(label) = tool.label {
            item.insert("label".into(), label.into());
        }
        item.insert("description".into(), tool.description.into());
        item.insert("parameters".into(), tool.parameters);
        Ok(JsonValue::Object(item))
    }

    fn cancel_if_aborted(&self, id: &str, request: &Request<'_>) {
        if self.is_live(id)
            && request.signal.is_aborted()
            && request.payload.get("detach") != Some(&JsonValue::Bool(true))
        {
            {
                let mut state = jsrt::sync::lock(&self.inner.state);
                if let Some(live) = state.live.get_mut(id) {
                    live.waiters += 1;
                }
            }
            self.cancel(id, "cancelled");
        }
    }

    fn handle_call(&self, request: &Request<'_>) -> Result<JsonValue, String> {
        let payload = request.payload;
        kernel::ops::fields("tools.call", payload)?;
        let tool = self.tool(payload.get("name"))?;
        let params = parse_tool_params(payload.get("params"))?;
        let yield_after = wait_seconds(payload.get("yield_after"), "yield_after")?;
        let root = jsrt::sync::lock(&self.inner.roots)
            .clone()
            .and_then(|roots| roots(request.lane));
        let id = self.start(request.lane, root, &tool.name, params)?;
        self.wait(&id, yield_after, request.signal);
        self.cancel_if_aborted(&id, request);
        self.snapshot_of(&id)
    }

    fn handle_result(&self, request: &Request<'_>) -> Result<JsonValue, String> {
        kernel::ops::fields("tools.result", request.payload)?;
        let id = self.visible(request.payload.get("id"), request.lane)?;
        if self.is_live(&id) {
            let wait = wait_seconds(request.payload.get("wait"), "wait")?;
            self.wait(&id, wait, request.signal);
        }
        self.snapshot_of(&id)
    }

    fn handle_get_or_cancel(&self, request: &Request<'_>) -> Result<JsonValue, String> {
        kernel::ops::fields(request.kind, request.payload)?;
        let id = self.visible(request.payload.get("id"), request.lane)?;
        if request.kind == "tools.cancel" {
            self.cancel(&id, "cancelled");
        }
        self.snapshot_of(&id)
    }

    fn handle_calls(&self, request: &Request<'_>) -> Result<JsonValue, String> {
        kernel::ops::fields("tools.calls", request.payload)?;
        let state = jsrt::sync::lock(&self.inner.state);

        let mut items = Vec::new();
        for record in state.records.iter().rev() {
            let lane = record.at("lane").as_str().unwrap_or_default();
            if !kernel::sees(request.lane, lane) {
                continue;
            }
            let mut snapshot = self.snapshot(&state, record);
            snapshot.set("text", JsonValue::Null);
            snapshot.set("details", JsonValue::Null);
            snapshot.set("source", record.at("source").clone());
            items.push(snapshot);
        }

        Ok(JsonValue::Array(items))
    }

    fn handle_request(&self, request: &Request<'_>) -> Result<JsonValue, String> {
        self.load()?;
        match request.kind {
            "tools.list" => self.handle_list(request.payload),
            "tools.describe" => self.handle_describe(request.payload),
            "tools.call" => self.handle_call(request),
            "tools.result" => self.handle_result(request),
            "tools.get" | "tools.cancel" => self.handle_get_or_cancel(request),
            "tools.calls" => self.handle_calls(request),
            other => Err(kernel::ops::not_wired(other)),
        }
    }
}

fn mark_interrupted(call: &mut JsonValue, now: i64) -> bool {
    if call.at("status").as_str() != Some("running") {
        return false;
    }
    call.set("status", "interrupted".into());
    if call.at("endedAt").is_null() {
        call.set("endedAt", now.into());
    }
    call.set("error", "worker restarted".into());
    true
}

fn unknown_tool_error(name: &str, tools: &[ToolInfo]) -> String {
    let names: Vec<&str> = tools.iter().take(20).map(|t| t.name.as_str()).collect();
    if names.is_empty() {
        format!("Unknown extension tool \"{name}\" (no extension tools are registered)")
    } else {
        format!(
            "Unknown extension tool \"{name}\"; available: {}",
            names.join(", ")
        )
    }
}

fn clear_queued_preview(records: &mut [JsonValue], id: &str) {
    let Some(record) = records.iter_mut().find(|r| id_of(r) == id) else {
        return;
    };
    let is_queued = record
        .at("preview")
        .as_str()
        .is_some_and(|p| p.starts_with("queued:"));
    if is_queued && let Some(map) = record.as_object_mut() {
        map.remove("preview");
    }
}

fn next_wait_slice(deadline: Option<Instant>) -> Option<Duration> {
    let slice = Duration::from_millis(50);
    let Some(deadline) = deadline else {
        return Some(slice);
    };
    let now = Instant::now();
    if now >= deadline {
        return None;
    }
    Some(slice.min(deadline - now))
}

fn tool_summary(tool: ToolInfo) -> JsonValue {
    let mut item = JsonMap::new();
    item.insert("name".into(), tool.name.into());
    if let Some(label) = tool.label {
        item.insert("label".into(), label.into());
    }
    item.insert(
        "description".into(),
        first_paragraph(&tool.description, 400).into(),
    );
    JsonValue::Object(item)
}

fn apply_finish_record(
    record: &mut JsonMap,
    now: i64,
    aborted: bool,
    result: &Result<JsonValue, String>,
    outcome: Option<&Outcome>,
) {
    record.insert("endedAt".into(), now.into());
    if aborted {
        record.insert("status".into(), "cancelled".into());
        record.remove("preview");
    } else if let Err(error) = result {
        record.insert("status".into(), "failed".into());

        let shown = if error.chars().count() > 2000 {
            format!("{}…", error.chars().take(1999).collect::<String>())
        } else {
            error.clone()
        };

        let preview = jsrt::json::preview(&JsonValue::from(error.as_str()), PREVIEW_CHARS);
        record.insert("error".into(), shown.into());
        record.insert("preview".into(), preview.into());
    } else if let Some(outcome) = outcome {
        record.insert("status".into(), "completed".into());
        record.insert(
            "preview".into(),
            jsrt::json::preview(&JsonValue::from(outcome.text.as_str()), PREVIEW_CHARS)
                .into(),
        );
    }
}

impl ApiModule for ToolCalls {
    fn prefixes(&self) -> &[&str] {
        &["tools."]
    }

    fn start(&self, _host: &dyn crate::TaskHost) -> Result<(), String> {
        self.load()
    }

    fn handle(&self, request: &Request<'_>) -> Result<JsonValue, String> {
        self.handle_request(request)
    }
}

fn parse_tool_params(value: Option<&JsonValue>) -> Result<JsonMap, String> {
    match value {
        None | Some(JsonValue::Null) => Ok(JsonMap::new()),
        Some(JsonValue::Object(params)) => Ok(params.clone()),
        Some(_) => Err("tool params must be a dict (a JSON object)".into()),
    }
}

fn id_of(record: &JsonValue) -> &str {
    record.at("id").as_str().unwrap_or_default()
}

fn wait_seconds(value: Option<&JsonValue>, name: &str) -> Result<Option<f64>, String> {
    match value {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::Number(n))
            if n.as_f64().is_some_and(|s| s.is_finite() && s >= 0.0) =>
        {
            Ok(n.as_f64().map(|s| s.min(TOOL_CALL_MAX_WAIT_SECONDS)))
        }
        Some(_) => Err(format!("{name} must be a non-negative number of seconds")),
    }
}

fn first_paragraph(text: &str, limit: usize) -> String {
    let trimmed = jsrt::string::trim(text);
    let paragraph = ultron_regex::Regex::new(r"\n\s*\n")
        .ok()
        .and_then(|re| re.find(trimmed))
        .map_or(trimmed, |found| &trimmed[..found.start()]);
    jsrt::json::preview(&JsonValue::from(paragraph), limit)
}

/// The text of a tool result: text parts joined; other parts named (`resultText`).
pub fn result_text(result: &JsonValue) -> String {
    let Some(content) = result.get("content").and_then(JsonValue::as_array) else {
        return String::new();
    };
    content
        .iter()
        .filter_map(|part| {
            let part = part.as_object()?;
            let kind = part.get("type").and_then(JsonValue::as_str);
            match (kind, part.get("text").and_then(JsonValue::as_str)) {
                (Some("text"), Some(text)) => Some(text.to_string()),
                (Some("image"), _) => {
                    Some(match part.get("mimeType").and_then(JsonValue::as_str) {
                        Some(mime) => format!("[image {mime}]"),
                        None => "[image]".into(),
                    })
                }
                (Some(kind), _) => Some(format!("[{kind}]")),
                (None, _) => None,
            }
        })
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn mcp_text<'a>(params: &'a JsonMap, key: &str) -> Option<&'a str> {
    params
        .get(key)
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
}

fn mcp_direct_label(params: &JsonMap) -> Option<String> {
    if let Some(tool) = mcp_text(params, "tool") {
        return Some(format!("mcp {tool}"));
    }
    if let Some(action) = mcp_text(params, "action") {
        return Some(match mcp_text(params, "server") {
            Some(server) => format!("mcp {action} {server}"),
            None => format!("mcp {action}"),
        });
    }
    for (key, prefix) in [
        ("connect", "mcp connect"),
        ("describe", "mcp describe"),
        ("instructions", "mcp instructions"),
    ] {
        if let Some(value) = mcp_text(params, key) {
            return Some(format!("{prefix} {value}"));
        }
    }
    None
}

fn mcp_secondary_label(params: &JsonMap) -> Option<String> {
    if let Some(search) = params.get("search") {
        return Some(format!("mcp search {}", jsrt::json::stringify(search)));
    }
    if let Some(uri) = mcp_text(params, "read") {
        return Some(format!("mcp read {uri}"));
    }
    if params.get("resources").is_some_and(|r| {
        !matches!(r, JsonValue::Null | JsonValue::Bool(false)) && r.as_str() != Some("")
    }) {
        return Some(
            match mcp_text(params, "resources").or_else(|| mcp_text(params, "server")) {
                Some(server) => format!("mcp resources {server}"),
                None => "mcp resources".into(),
            },
        );
    }
    mcp_text(params, "server").map(|server| format!("mcp list {server}"))
}

/// A short label for the graph; the `mcp` gateway is labelled by its mode (`toolCallLabel`).
pub fn tool_call_label(name: &str, params: &JsonMap) -> String {
    if name != "mcp" {
        return name.to_string();
    }
    mcp_direct_label(params)
        .or_else(|| mcp_secondary_label(params))
        .unwrap_or_else(|| "mcp status".into())
}

/// One-line completion summary for a runtime event (`toolCallSummary`).
pub fn tool_call_summary(call: &JsonValue, max_chars: usize) -> String {
    let status = call.at("status").as_str().unwrap_or_default();
    let shown = match call.get("error").and_then(JsonValue::as_str) {
        _ if status == "completed" => "ok".to_string(),
        Some(error) if !error.is_empty() => format!("{status}: {error}"),
        _ => status.to_string(),
    };
    let body = match call.get("preview").and_then(JsonValue::as_str) {
        Some(preview) if status == "completed" && !preview.is_empty() => {
            format!("; {preview}")
        }
        _ => String::new(),
    };
    let text = format!(
        "{}: {shown}{body}",
        call.at("label").as_str().unwrap_or_default()
    );
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() > max_chars {
        format!("{}…", text.chars().take(max_chars - 1).collect::<String>())
    } else {
        text
    }
}
