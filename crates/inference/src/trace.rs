//! Frame state, traces, and `rlm.frames`: every finished frame leaves a trace document
//! and a summary in a bounded index kept in a [`TraceStore`].

use super::{
    Kind, Ledger, OUTPUT_PREVIEW_CHARS, Outcome, View, bounded, fields, json_obj,
    optional_integer,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use ultron_json::{JsonMap, JsonValue};

const TRACE_INDEX_LIMIT: usize = 200;
pub(crate) const TRACE_REQUEST_LIMIT: usize = 50;

/// Storage for frame trace documents, replaced whole per key.
pub trait TraceStore: Send + Sync {
    fn read(&self, key: &str) -> Option<JsonValue>;
    fn write(&self, key: &str, document: &JsonValue) -> Result<(), String>;
}

/// In-memory trace store for sessions without durable storage.
#[derive(Default)]
pub struct MemoryTraceStore {
    pub documents: Mutex<HashMap<String, JsonValue>>,
}

impl TraceStore for MemoryTraceStore {
    fn read(&self, key: &str) -> Option<JsonValue> {
        self.documents
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(key)
            .cloned()
    }

    fn write(&self, key: &str, document: &JsonValue) -> Result<(), String> {
        self.documents
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key.to_string(), document.clone());
        Ok(())
    }
}

/// Shared budget node for one `rlm.infer` or `rlm.map` call.
pub(crate) struct Budget {
    pub id: String,
    pub node: usize,
    pub depth: u64,
    /// Parent frame id when this budget draws on a nesting frame.
    pub parent: Option<String>,
    /// True when the token limit came from `rlm.map`'s default rather than the caller.
    pub default_tokens: bool,
}

impl Budget {
    pub fn snapshot(&self, ledger: &Ledger) -> JsonValue {
        let node = &ledger.nodes[self.node];
        let limits = json_obj([
            ("calls", nullable_u64(node.calls.limit)),
            ("tokens", nullable_u64(node.tokens.limit)),
        ]);
        let spent = json_obj([
            ("calls", JsonValue::from(node.calls.spent)),
            ("tokens", JsonValue::from(node.tokens.spent)),
        ]);

        json_obj([
            ("id", JsonValue::from(self.id.clone())),
            ("parent", nullable(&self.parent)),
            ("depth", JsonValue::from(self.depth)),
            ("limits", limits),
            ("spent", spent),
        ])
    }

    fn summary(&self, ledger: &Ledger) -> JsonValue {
        let node = &ledger.nodes[self.node];
        json_obj([
            ("id", JsonValue::from(self.id.clone())),
            ("calls", nullable_u64(node.calls.limit)),
            ("tokens", nullable_u64(node.tokens.limit)),
            ("depth", JsonValue::from(self.depth)),
        ])
    }
}

/// One frame's request metadata, spend, attempts, and provider replies.
pub(crate) struct Frame {
    pub id: String,
    pub node: usize,
    pub task: String,
    pub views: Vec<View>,
    pub model: Option<String>,
    pub outputs: Vec<String>,
    pub attempts: Vec<JsonValue>,
    pub requests: Vec<JsonValue>,
    /// Provider-reported `(input_tokens, output_tokens, cost)` summed into `rlm.map`.
    pub measured: (u64, u64, f64),
    pub started_at: u64,
    pub ended_at: Option<u64>,
    pub kind: &'static str,
    pub batch: usize,
    pub task_id: Option<String>,
    pub lane: Option<String>,
    pub caller_task: Option<String>,
    pub parent_frame: Option<String>,
    pub call_held: bool,
    pub exhausted: Option<String>,
}

impl Frame {
    pub fn new(ledger: &mut Ledger, budget: &Budget, task: &str, views: Vec<View>) -> Self {
        Self {
            id: format!("frame-{}", jsrt::random::uuid_v4()),
            node: ledger.add(Some(budget.node), None, None),
            task: task.to_string(),
            views,
            model: None,
            outputs: Vec::new(),
            attempts: Vec::new(),
            requests: Vec::new(),
            measured: (0, 0, 0.0),
            started_at: jsrt::date::now_ms() as u64,
            ended_at: None,
            kind: "infer",
            batch: 1,
            task_id: None,
            lane: None,
            caller_task: None,
            parent_frame: None,
            call_held: false,
            exhausted: None,
        }
    }

    pub fn spent(&self, ledger: &Ledger) -> JsonValue {
        let node = &ledger.nodes[self.node];
        json_obj([
            ("calls", JsonValue::from(node.calls.spent)),
            ("tokens", JsonValue::from(node.tokens.spent)),
        ])
    }

    pub fn remaining(&self, ledger: &mut Ledger, depth: u64) -> JsonValue {
        json_obj([
            ("calls", nullable_u64(ledger.available(self.node, Kind::Calls))),
            ("tokens", nullable_u64(ledger.available(self.node, Kind::Tokens))),
            ("depth", JsonValue::from(depth)),
        ])
    }
}

/// Frame options recorded alongside the frame in its trace document.
pub(crate) struct Spec<'a> {
    pub contract: Option<&'a JsonValue>,
    pub max_repairs: u64,
    pub depth: u64,
    pub model: Option<&'a str>,
}

fn status(outcome: Option<&Outcome>) -> &'static str {
    match outcome {
        None => "running",
        Some(Outcome::Complete(_)) => "complete",
        Some(Outcome::Incomplete(..)) => "incomplete",
        Some(Outcome::Error(_)) => "error",
    }
}

fn nullable(value: &Option<String>) -> JsonValue {
    value.clone().map_or(JsonValue::Null, JsonValue::from)
}

fn nullable_u64(value: Option<u64>) -> JsonValue {
    value.map_or(JsonValue::Null, JsonValue::from)
}

fn view_metadata(view: &View) -> JsonValue {
    let mut item = JsonMap::new();
    item.insert("label".into(), JsonValue::from(view.label.clone()));
    item.insert("chars".into(), JsonValue::from(view.chars));
    item.insert("byReference".into(), JsonValue::from(view.by_reference));

    if let Some(digest) = &view.digest {
        item.insert("digest".into(), JsonValue::from(digest.clone()));
    }
    if let Some(start) = &view.start {
        item.insert("start".into(), start.clone());
    }
    if let Some(end) = &view.end {
        item.insert("end".into(), end.clone());
    }

    JsonValue::Object(item)
}

/// Full trace document returned by `rlm.frames(id)` (`status: "running"` while active).
/// Includes view metadata only, never materialized text.
pub(crate) fn trace(
    ledger: &mut Ledger,
    budget: &Budget,
    frame: &Frame,
    spec: &Spec,
    outcome: Option<&Outcome>,
) -> JsonValue {
    let mut out = JsonMap::new();
    out.insert("version".into(), JsonValue::from(1u64));
    out.insert("id".into(), JsonValue::from(frame.id.clone()));
    out.insert("status".into(), JsonValue::from(status(outcome)));

    match outcome {
        Some(Outcome::Incomplete(reason, detail)) => {
            out.insert("reason".into(), JsonValue::from(*reason));
            out.insert("detail".into(), JsonValue::from(detail.clone()));
        }
        Some(Outcome::Error(error)) => {
            out.insert(
                "error".into(),
                JsonValue::from(bounded(error, OUTPUT_PREVIEW_CHARS)),
            );
        }
        Some(Outcome::Complete(value)) => {
            out.insert(
                "value".into(),
                JsonValue::from(bounded(&value.to_string(), OUTPUT_PREVIEW_CHARS)),
            );
        }
        None => {}
    }

    let views: Vec<JsonValue> = frame.views.iter().map(view_metadata).collect();
    let model = frame.model.as_deref().or(spec.model);

    out.insert(
        "task".into(),
        JsonValue::from(bounded(&frame.task, OUTPUT_PREVIEW_CHARS)),
    );
    out.insert("views".into(), JsonValue::Array(views));
    out.insert(
        "contract".into(),
        spec.contract.cloned().unwrap_or(JsonValue::Null),
    );
    out.insert("maxRepairs".into(), JsonValue::from(spec.max_repairs));
    out.insert("depth".into(), JsonValue::from(spec.depth));

    out.insert("budget".into(), budget.snapshot(ledger));
    out.insert("spent".into(), frame.spent(ledger));
    out.insert("remaining".into(), frame.remaining(ledger, spec.depth));

    out.insert("taskId".into(), nullable(&frame.task_id));
    out.insert("lane".into(), nullable(&frame.lane));
    out.insert("callerTaskId".into(), nullable(&frame.caller_task));
    out.insert("parentFrame".into(), nullable(&frame.parent_frame));
    out.insert("model".into(), model.map_or(JsonValue::Null, JsonValue::from));

    out.insert("startedAt".into(), JsonValue::from(frame.started_at));
    out.insert("endedAt".into(), nullable_u64(frame.ended_at));
    out.insert("attempts".into(), JsonValue::Array(frame.attempts.clone()));
    out.insert("requests".into(), JsonValue::Array(frame.requests.clone()));

    JsonValue::Object(out)
}

fn collapse_whitespace(text: &str) -> String {
    let mut collapsed = String::new();
    for ch in text.chars() {
        if jsrt::string::is_space(ch) {
            if !collapsed.ends_with(' ') {
                collapsed.push(' ');
            }
        } else {
            collapsed.push(ch);
        }
    }
    collapsed
}

/// Summary row returned by `rlm.frames()`.
pub(crate) fn summary(
    ledger: &Ledger,
    budget: &Budget,
    frame: &Frame,
    outcome: Option<&Outcome>,
) -> JsonValue {
    let mut out = JsonMap::new();
    out.insert("id".into(), JsonValue::from(frame.id.clone()));
    out.insert("status".into(), JsonValue::from(status(outcome)));

    if let Some(Outcome::Incomplete(reason, _)) = outcome {
        out.insert("reason".into(), JsonValue::from(*reason));
    }

    let collapsed = collapse_whitespace(&frame.task);
    out.insert("task".into(), JsonValue::from(bounded(&collapsed, 120)));
    out.insert("views".into(), JsonValue::from(frame.views.len() as u64));
    out.insert("spent".into(), frame.spent(ledger));
    out.insert("taskId".into(), nullable(&frame.task_id));
    out.insert("parentFrame".into(), nullable(&frame.parent_frame));
    out.insert("startedAt".into(), JsonValue::from(frame.started_at));
    out.insert("endedAt".into(), nullable_u64(frame.ended_at));
    out.insert("kind".into(), JsonValue::from(frame.kind));
    out.insert("batch".into(), JsonValue::from(frame.batch as u64));
    out.insert("callerTaskId".into(), nullable(&frame.caller_task));
    out.insert("lane".into(), nullable(&frame.lane));
    out.insert("budget".into(), budget.summary(ledger));

    JsonValue::Object(out)
}

/// Session frame traces and the bounded index of the newest 200 summaries.
pub(crate) struct Traces {
    store: Arc<dyn TraceStore>,
    index: Option<Vec<JsonValue>>,
}

impl Traces {
    pub fn new(store: Arc<dyn TraceStore>) -> Self {
        Self { store, index: None }
    }

    fn index(&mut self) -> &mut Vec<JsonValue> {
        let store = &self.store;
        self.index.get_or_insert_with(|| match store.read("index") {
            Some(JsonValue::Array(items)) => items,
            _ => Vec::new(),
        })
    }

    /// Writes the trace document and updates the bounded summary index.
    pub fn write(&mut self, id: &str, trace_doc: &JsonValue, summary_doc: JsonValue) {
        let _ = self.store.write(id, trace_doc);
        let index = self.index();
        match index
            .iter()
            .position(|item| item.get("id").and_then(JsonValue::as_str) == Some(id))
        {
            Some(pos) => index[pos] = summary_doc,
            None => index.push(summary_doc),
        }
        if index.len() > TRACE_INDEX_LIMIT {
            let drop_count = index.len() - TRACE_INDEX_LIMIT;
            index.drain(..drop_count);
        }
        let snapshot = JsonValue::Array(index.clone());
        let _ = self.store.write("index", &snapshot);
    }

    /// Serves `rlm.frames`: one trace by id (live or stored), or the newest `limit` summaries.
    pub fn list(
        &mut self,
        payload: &JsonMap,
        live_trace: &dyn Fn(&str) -> Option<JsonValue>,
        live_summaries: &[JsonValue],
    ) -> Result<JsonValue, String> {
        fields(payload, &["id", "limit"])?;

        if let Some(id_val) = payload.get("id") {
            let id = id_val
                .as_str()
                .filter(|val| val.starts_with("frame-"))
                .ok_or("id must be a frame id")?;
            if let Some(live_doc) = live_trace(id) {
                return Ok(live_doc);
            }
            return self
                .store
                .read(id)
                .ok_or_else(|| format!("Unknown frame {id}"));
        }

        let limit = optional_integer(
            payload.get("limit"),
            "limit",
            1,
            TRACE_INDEX_LIMIT as u64,
        )?
        .unwrap_or(20);

        let mut merged: Vec<JsonValue> = self
            .index()
            .iter()
            .map(|item| {
                live_summaries
                    .iter()
                    .find(|live| live.get("id") == item.get("id"))
                    .unwrap_or(item)
                    .clone()
            })
            .collect();

        for live in live_summaries {
            if !merged.iter().any(|item| item.get("id") == live.get("id")) {
                merged.push(live.clone());
            }
        }

        let frames: Vec<JsonValue> = merged.into_iter().rev().take(limit as usize).collect();
        Ok(json_obj([("frames", JsonValue::Array(frames))]))
    }
}

/// Character count of a view as reported in traces (UTF-16 code units).
pub(crate) fn view_chars(text: &str) -> u64 {
    jsrt::utf16::len(text) as u64
}
