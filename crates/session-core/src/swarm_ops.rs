//! The session's shared world for the REPL (`swarm_api.py`): `swarm.*` (who holds what, durable peer messages),
//! `board.*` (the task board), `notes.*` (shared notes), and persistent children (`rlm.spawn(..., keep=True)`,
//! `rlm.ask`). They are served by `harness::chat::host_ops` over the session's durable runtime, as the calling lane's
//! conversation: `main` is the root conversation, a subagent lane its child conversation, another root conversation
//! its own. Ordinary subagents stay with the delegation host; `rlm.collect`, `rlm.results`, `rlm.cancel` and
//! `rlm.delete_subagent` come here only when every child they name is a persistent one.

use crate::compose::Stack;
use crate::kept_contracts::KeptContracts;
use crate::subagents::{CONVERSATION_LANE_PREFIX, DurableChildren};
use durable::{ConversationId, ROOT_CONVERSATION_ID, TaskId, TaskQuery, TaskRecord, TaskStatus};
use harness::chat::CellCall;
use harness::chat::children::{CHILD_KIND, child_report};
use harness::chat::host_ops::HostOps;
use kernel::{HostHandler, Signal};
use serde_json::{Map, Value, json};
use std::sync::{Arc, Weak};

/// Single-child requests that come here when every child they name is persistent.
const CHILD_REQUESTS: [&str; 2] = ["rlm.cancel", "rlm.delete_subagent"];
/// Listing/collection requests whose answers combine ordinary and persistent children.
const MERGED_REQUESTS: [&str; 4] = ["rlm.results", "rlm.progress", "rlm.list_subagents", "rlm.collect"];

pub struct SwarmOps {
    children: Arc<DurableChildren>,
    /// Contracts of persistent children (crate::kept_contracts), once the session's stack is known.
    contracts: Option<KeptContracts>,
}

impl SwarmOps {
    pub fn new(children: Arc<DurableChildren>) -> SwarmOps {
        SwarmOps {
            children,
            contracts: None,
        }
    }

    /// Persistent children may be spawned with `role=` / `contract=` / `hop=`: each of their answers is checked.
    pub fn with_contracts(mut self, stack: Weak<Stack>) -> SwarmOps {
        self.contracts = Some(KeptContracts::new(self.children.clone(), stack));
        self
    }

    fn conversation(&self, lane: &str) -> Option<ConversationId> {
        if lane == session_journal::run::MAIN_LANE {
            return Some(ROOT_CONVERSATION_ID);
        }
        if let Some(id) = lane.strip_prefix(CONVERSATION_LANE_PREFIX) {
            return id.parse().ok().map(ConversationId);
        }
        self.children.conversation_of_lane(lane)
    }

    /// Whether `selector` names a persistent child of the durable runtime.
    fn persistent(&self, selector: &Value) -> bool {
        let id = match selector {
            Value::String(text) => text.parse::<u64>().ok(),
            Value::Number(number) => number.as_u64(),
            _ => None,
        };
        let Some(chat) = self.children.chat() else { return false };
        id.and_then(|id| chat.get_task(TaskId(id)).ok().flatten())
            .is_some_and(|task| task.kind == CHILD_KIND && task.input["keep"] == true)
    }

    fn serves(&self, kind: &str, payload: &Map<String, Value>) -> bool {
        if kind == "rlm.ask" || harness::chat::host_ops::SWARM_KINDS.contains(&kind) {
            return true;
        }
        if kind == "rlm.spawn" {
            let keep = |v: Option<&Value>| v == Some(&Value::Bool(true));
            return keep(payload.get("keep")) || keep(payload.get("kwargs").and_then(|k| k.get("keep")));
        }
        if CHILD_REQUESTS.contains(&kind) {
            let named: Vec<&Value> = match (payload.get("selectors"), payload.get("selector").or(payload.get("id"))) {
                (Some(Value::Array(list)), _) => list.iter().collect(),
                (_, Some(one)) => vec![one],
                _ => Vec::new(),
            };
            return !named.is_empty() && named.iter().all(|s| self.persistent(s));
        }
        false
    }

    /// Persistent (`keep=True`) children of `lane`'s conversation, oldest first.
    fn persistent_children(&self, lane: &str) -> Result<Vec<TaskRecord>, String> {
        let Some(chat) = self.children.chat() else {
            return Ok(Vec::new());
        };
        let Some(conversation) = self.conversation(lane) else {
            return Ok(Vec::new());
        };
        chat.commit(|tx| {
            let query = TaskQuery {
                conversation_id: Some(conversation),
                kind: Some(CHILD_KIND.into()),
                ..TaskQuery::default()
            };
            let mut records = Vec::new();
            let mut cursor = None;
            loop {
                let page = tx.committed(|storage| storage.scan_tasks(&query, 256, cursor.as_ref()))?;
                records.extend(page.items.into_iter().filter(|task| task.input["keep"] == true));
                match page.next {
                    Some(next) => cursor = Some(next),
                    None => break,
                }
            }
            records.sort_by_key(|record| record.id);
            Ok(records)
        })
        .map_err(|err| err.to_string())
    }

    /// Partition `payload["selectors"]` into `(persistent, ordinary)`; `None` when no selectors were given.
    fn partition_selectors(&self, payload: &Map<String, Value>) -> Option<(Vec<Value>, Vec<Value>)> {
        let selectors = payload.get("selectors").and_then(Value::as_array)?;
        if selectors.is_empty() {
            return None;
        }
        let mut persistent = Vec::new();
        let mut ordinary = Vec::new();
        for selector in selectors {
            if self.persistent(selector) {
                persistent.push(selector.clone());
            } else {
                ordinary.push(selector.clone());
            }
        }
        Some((persistent, ordinary))
    }

    /// Non-blocking snapshot of running persistent children matching `selectors` (all when empty).
    fn persistent_progress(&self, lane: &str, selectors: &[Value]) -> Result<Vec<Value>, String> {
        let Some(chat) = self.children.chat() else {
            return Ok(Vec::new());
        };
        let now = jsrt::date::now_ms() as f64;
        let mut entries = Vec::new();
        for record in self.persistent_children(lane)? {
            if let Some(entry) = persistent_progress_entry(&chat, &record, selectors, now) {
                entries.push(entry);
            }
        }
        Ok(entries)
    }

    fn persistent_list(&self, lane: &str) -> Result<Vec<Value>, String> {
        Ok(self
            .persistent_children(lane)?
            .into_iter()
            .map(persistent_list_item)
            .collect())
    }

    fn serve_routed(
        &self,
        lane: &str,
        kind: &str,
        payload: &Map<String, Value>,
        signal: &Signal,
    ) -> Result<Value, String> {
        let serve = |kind: &str, payload: &Map<String, Value>| self.serve(lane, kind, payload, signal);
        let Some(contracts) = &self.contracts else {
            return serve(kind, payload);
        };
        handle_with_contracts(contracts, lane, kind, payload, signal, &serve)
    }

    fn persistent_ids_for(&self, lane: &str, selectors: &[Value]) -> Result<Vec<Value>, String> {
        if !selectors.is_empty() {
            return Ok(selectors.to_vec());
        }
        Ok(self
            .persistent_children(lane)?
            .into_iter()
            .map(|record| Value::String(record.id.0.to_string()))
            .collect())
    }

    fn handle_merged(
        &self,
        lane: &str,
        kind: &str,
        payload: &Map<String, Value>,
        signal: &Signal,
        delegation: &dyn HostHandler,
    ) -> Option<Result<Value, String>> {
        match kind {
            "rlm.list_subagents" => Some(self.merge_list(lane, payload, signal, delegation)),
            "rlm.progress" => self.merge_progress(lane, payload, signal, delegation),
            "rlm.results" => self.merge_routed(kind, lane, payload, signal, delegation, merge_results_objects),
            "rlm.collect" => self.merge_routed(kind, lane, payload, signal, delegation, append_results_field),
            _ => None,
        }
    }

    fn merge_list(
        &self,
        lane: &str,
        payload: &Map<String, Value>,
        signal: &Signal,
        delegation: &dyn HostHandler,
    ) -> Result<Value, String> {
        let mut out = delegation.handle("rlm.list_subagents", payload.clone(), signal)?;
        append_array_field(&mut out, "subagents", self.persistent_list(lane)?);
        Ok(out)
    }

    fn merge_progress(
        &self,
        lane: &str,
        payload: &Map<String, Value>,
        signal: &Signal,
        delegation: &dyn HostHandler,
    ) -> Option<Result<Value, String>> {
        match self.partition_selectors(payload) {
            None => Some(self.merge_progress_pair(lane, payload.clone(), &[], signal, delegation)),
            Some((persistent, ordinary)) if ordinary.is_empty() => Some(
                self.persistent_progress(lane, &persistent)
                    .map(|s| json!({ "subagents": s })),
            ),
            Some((persistent, _)) if persistent.is_empty() => None,
            Some((persistent, ordinary)) => {
                let ord_payload = with_selectors(payload, ordinary);
                Some(self.merge_progress_pair(lane, ord_payload, &persistent, signal, delegation))
            }
        }
    }

    fn merge_progress_pair(
        &self,
        lane: &str,
        ord_payload: Map<String, Value>,
        persistent: &[Value],
        signal: &Signal,
        delegation: &dyn HostHandler,
    ) -> Result<Value, String> {
        let mut out = delegation.handle("rlm.progress", ord_payload, signal)?;
        append_array_field(&mut out, "subagents", self.persistent_progress(lane, persistent)?);
        Ok(out)
    }

    fn merge_routed(
        &self,
        kind: &str,
        lane: &str,
        payload: &Map<String, Value>,
        signal: &Signal,
        delegation: &dyn HostHandler,
        combine: fn(&mut Value, Value),
    ) -> Option<Result<Value, String>> {
        match self.partition_selectors(payload) {
            None => {
                Some(self.merge_routed_pair(kind, lane, payload, payload.clone(), &[], signal, delegation, combine))
            }
            Some((persistent, ordinary)) if ordinary.is_empty() => {
                let kept_payload = with_selectors(payload, persistent);
                Some(self.serve_routed(lane, kind, &kept_payload, signal))
            }
            Some((persistent, _)) if persistent.is_empty() => None,
            Some((persistent, ordinary)) => {
                let ord_payload = with_selectors(payload, ordinary);
                Some(self.merge_routed_pair(
                    kind,
                    lane,
                    payload,
                    ord_payload,
                    &persistent,
                    signal,
                    delegation,
                    combine,
                ))
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal merge helper sharing delegation + persistent fan-out"
    )]
    fn merge_routed_pair(
        &self,
        kind: &str,
        lane: &str,
        base: &Map<String, Value>,
        ord_payload: Map<String, Value>,
        persistent: &[Value],
        signal: &Signal,
        delegation: &dyn HostHandler,
        combine: fn(&mut Value, Value),
    ) -> Result<Value, String> {
        let mut out = delegation.handle(kind, ord_payload, signal)?;
        let ids = self.persistent_ids_for(lane, persistent)?;
        if ids.is_empty() {
            return Ok(out);
        }
        let kept_payload = with_selectors(base, ids);
        let kept = self.serve_routed(lane, kind, &kept_payload, signal)?;
        combine(&mut out, kept);
        Ok(out)
    }

    /// Serve `kind` for `lane`; `None` when it is not served here.
    pub fn handle(
        &self,
        lane: &str,
        kind: &str,
        payload: &Map<String, Value>,
        signal: &Signal,
        delegation: &dyn HostHandler,
    ) -> Option<Result<Value, String>> {
        if kind == "rlm.finish" {
            return self.contracts.as_ref()?.finish(lane, payload);
        }
        if MERGED_REQUESTS.contains(&kind) {
            return self.handle_merged(lane, kind, payload, signal, delegation);
        }
        if !self.serves(kind, payload) {
            return None;
        }
        Some(self.serve_routed(lane, kind, payload, signal))
    }

    /// Serve `kind` for `lane` from the durable runtime's host operations.
    fn serve(&self, lane: &str, kind: &str, payload: &Map<String, Value>, signal: &Signal) -> Result<Value, String> {
        let chat = self.children.chat().ok_or("The durable runtime is not open")?;
        let conversation = self
            .conversation(lane)
            .ok_or_else(|| format!("The lane {lane} has no conversation"))?;
        let call = CellCall {
            conversation_id: conversation,
            task_id: TaskId(0),
            call_id: String::new(),
            name: "rlm".into(),
            arguments: json!({"lane": lane}),
        };
        HostOps::new(chat)
            .handler(call, None)
            .handle(kind, payload.clone(), signal)
    }
}

fn handle_with_contracts(
    contracts: &KeptContracts,
    lane: &str,
    kind: &str,
    payload: &Map<String, Value>,
    signal: &Signal,
    serve: crate::kept_contracts::Serve<'_>,
) -> Result<Value, String> {
    match kind {
        "rlm.spawn" => contracts.spawn(payload, serve).unwrap_or_else(|| serve(kind, payload)),
        "rlm.ask" => handle_ask_with_contracts(contracts, lane, kind, payload, signal, serve),
        "rlm.collect" | "rlm.results" => {
            serve(kind, payload).map(|answer| contracts.reported(answer, lane, signal, serve))
        }
        _ => serve(kind, payload),
    }
}

fn handle_ask_with_contracts(
    contracts: &KeptContracts,
    lane: &str,
    kind: &str,
    payload: &Map<String, Value>,
    signal: &Signal,
    serve: crate::kept_contracts::Serve<'_>,
) -> Result<Value, String> {
    let child = payload.get("child").map(|c| match c {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    });
    if let Some(child) = &child {
        contracts.before_ask(child);
    }
    serve(kind, payload).map(|answer| match &child {
        Some(child) => contracts.ask_answer(child, answer, lane, signal, serve),
        None => answer,
    })
}

fn persistent_list_item(record: TaskRecord) -> Value {
    let status = if record.state.status() == TaskStatus::Terminal {
        "ended"
    } else {
        "kept"
    };
    json!({
        "id": record.id.0.to_string(),
        "name": record.input["name"],
        "keep": true,
        "status": status,
    })
}

fn persistent_progress_entry(
    chat: &harness::chat::ChatHarness,
    record: &TaskRecord,
    selectors: &[Value],
    now: f64,
) -> Option<Value> {
    let id_str = record.id.0.to_string();
    if !selectors.is_empty() && !selector_matches(selectors, record.id, &id_str) {
        return None;
    }
    let (messages, busy) = crate::agent_hub::child_conversation(chat, record.id, &record.state)
        .and_then(|cid| crate::agent_hub::conversation_transcript(chat, cid))
        .unwrap_or_default();
    let active = record.state.status() != TaskStatus::Terminal;
    let initial_running = active && child_report(record).is_none();
    if !initial_running && !busy {
        return None;
    }
    let started = messages
        .iter()
        .filter_map(|m| m["timestamp"].as_f64())
        .find(|at| *at > 0.0)
        .unwrap_or(now);
    let timeout = record.input["timeout_ms"].as_u64().filter(|ms| *ms > 0);
    let elapsed = (now - started).max(0.0);
    let mut entry = delegation::progress::report(&messages, now, elapsed, timeout);
    entry["id"] = Value::String(id_str);
    entry["name"] = record.input["name"].clone();
    Some(entry)
}

fn append_results_field(target: &mut Value, extra: Value) {
    if let Some(items) = extra.get("results").and_then(Value::as_array) {
        append_array_field(target, "results", items.clone());
    }
}

fn selector_matches(selectors: &[Value], id: TaskId, id_str: &str) -> bool {
    selectors.iter().any(|selector| match selector {
        Value::String(text) => text == id_str,
        Value::Number(num) => num.as_u64() == Some(id.0),
        _ => false,
    })
}

fn with_selectors(payload: &Map<String, Value>, selectors: Vec<Value>) -> Map<String, Value> {
    let mut copy = payload.clone();
    copy.insert("selectors".into(), Value::Array(selectors));
    copy
}

fn append_array_field(target: &mut Value, field: &str, mut items: Vec<Value>) {
    if items.is_empty() {
        return;
    }
    let Some(obj) = target.as_object_mut() else {
        return;
    };
    match obj.get_mut(field).and_then(Value::as_array_mut) {
        Some(existing) => existing.append(&mut items),
        None => {
            obj.insert(field.into(), Value::Array(items));
        }
    }
}

fn merge_results_objects(target: &mut Value, extra: Value) {
    if let Some(results) = extra.get("results").and_then(Value::as_array) {
        append_array_field(target, "results", results.clone());
    }
    if let Some(running) = extra.get("running").and_then(Value::as_array) {
        append_array_field(target, "running", running.clone());
    }
}
