//! `instances.*` (port of `ultron/instances.ts`): a completed RLM task can be retained so later invocations run on
//! the same lane, continuing its conversation and declared `state`, while each invocation gets its own task record.
//! An open instance pins its lane's kernel (holder `instance:<id>`); closing unpins it, and a restarted owner re-pins
//! every open instance. Pinning is best effort: retain reports `pinned: false` when the pool has no capacity.

use crate::store::read_versioned;
use crate::util::Clock;
use crate::util::JsonExt;
use crate::{ApiModule, Request, TaskHost};
use kernel::store::DocumentStore;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use ultron_json::JsonValue;

const TERMINAL: &[&str] = &["completed", "failed", "cancelled", "interrupted"];

fn text(value: Option<&JsonValue>, name: &str) -> Result<String, String> {
    match value.and_then(JsonValue::as_str) {
        Some(text) if !jsrt::string::trim(text).is_empty() => Ok(text.to_string()),
        _ => Err(format!("{name} must be a nonempty string")),
    }
}

fn holder(instance: &JsonValue) -> String {
    format!("instance:{}", instance.at("id").as_str().unwrap_or(""))
}

/// Root may inspect and drive every instance; a task only its own.
fn assert_owner(instance: &JsonValue, caller: Option<&str>) -> Result<(), String> {
    match caller {
        Some(caller) if instance.at("owner").as_str() != Some(caller) => {
            Err("Instance belongs to another task".into())
        }
        _ => Ok(()),
    }
}

fn find_index(document: &JsonValue, id: Option<&JsonValue>) -> Result<usize, String> {
    let id = text(id, "id")?;
    document
        .at("instances")
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .position(|item| item.at("id").as_str() == Some(id.as_str()))
        })
        .ok_or_else(|| "Unknown instance".to_string())
}

struct State {
    document: Option<JsonValue>,
    pinned: HashSet<String>,
}

pub struct InstancesModule {
    store: Arc<dyn DocumentStore>,
    now: Option<Clock>,
    state: Mutex<State>,
}

impl InstancesModule {
    /// `now`: the module's clock; `None` uses the host's.
    pub fn new(store: Arc<dyn DocumentStore>, now: Option<Clock>) -> Self {
        Self {
            store,
            now,
            state: Mutex::new(State {
                document: None,
                pinned: HashSet::new(),
            }),
        }
    }

    fn validate_document(saved: Option<JsonValue>) -> Result<JsonValue, String> {
        let Some(doc) = saved else {
            return Ok(json!({"version": 1, "instances": []}));
        };
        if doc.at("version").as_i64() != Some(1) || !doc.at("instances").is_array() {
            return Err("Invalid instance document".into());
        }
        Ok(doc)
    }

    fn load(&self, state: &mut State) -> Result<JsonValue, String> {
        if let Some(document) = &state.document {
            return Ok(document.clone());
        }

        let raw = self.store.read()?;
        let saved = read_versioned("ultron.module/instances", raw, "version")?;
        let document = Self::validate_document(saved)?;

        state.document = Some(document.clone());
        Ok(document)
    }

    fn commit(&self, state: &mut State, next: JsonValue) -> Result<(), String> {
        self.store.write(&next)?;
        state.document = Some(next);
        Ok(())
    }

    fn pin(state: &mut State, instance: &JsonValue, host: &dyn TaskHost) -> bool {
        let id = instance.at("id").as_str().unwrap_or("").to_string();
        if state.pinned.contains(&id) {
            return true;
        }
        let ok = host.pin_lane(
            instance.at("lane").as_str().unwrap_or(""),
            &holder(instance),
        );
        if ok {
            state.pinned.insert(id);
        }
        ok
    }

    fn unpin(state: &mut State, instance: &JsonValue, host: &dyn TaskHost) {
        if state
            .pinned
            .remove(instance.at("id").as_str().unwrap_or(""))
        {
            host.unpin_lane(
                instance.at("lane").as_str().unwrap_or(""),
                &holder(instance),
            );
        }
    }

    fn with_pinned(mut instance: JsonValue, pinned: bool) -> JsonValue {
        instance.set("pinned", pinned.into());
        instance
    }

    fn validate_retain_task(
        host: &dyn TaskHost,
        task_id: &str,
        caller: Option<&str>,
    ) -> Result<String, String> {
        let task = host
            .tasks()?
            .into_iter()
            .find(|task| task.at("id").as_str() == Some(task_id))
            .ok_or("Unknown Ultron task")?;
        if task.at("parentId").as_str() != caller {
            return Err("Only the task's parent can retain it".into());
        }
        if task.at("state").as_str() != Some("completed") {
            return Err("Only a completed task can be retained".into());
        }
        let definition = task.at("definition").as_str().unwrap_or("").to_string();
        if host.strategy(&definition)? != "rlm" {
            return Err("Only RLM tasks have a lane to retain".into());
        }
        Ok(definition)
    }

    fn retain(
        &self,
        state: &mut State,
        current: JsonValue,
        request: &Request<'_>,
        now: i64,
    ) -> Result<JsonValue, String> {
        kernel::ops::fields("instances.retain", request.payload)?;
        let task_id = text(request.payload.get("task_id"), "task_id")?;
        let existing = current
            .at("instances")
            .as_array()
            .and_then(|items| {
                items
                    .iter()
                    .find(|item| item.at("task_id").as_str() == Some(task_id.as_str()))
            })
            .cloned();
        if let Some(existing) = existing {
            assert_owner(&existing, request.caller_task)?;
            let pinned = existing.at("state").as_str() == Some("open")
                && Self::pin(state, &existing, request.host);
            return Ok(Self::with_pinned(existing, pinned));
        }
        let definition =
            Self::validate_retain_task(request.host, &task_id, request.caller_task)?;
        let lane = request.host.task_lane(&task_id).unwrap_or_else(|| {
            format!(
                "ultron.{}.{task_id}",
                definition.split('@').next().unwrap_or("")
            )
        });
        let record = json!({
            "id": format!("ultron-instance-{}", jsrt::random::uuid_v4()),
            "task_id": task_id,
            "definition": definition,
            "lane": lane,
            "owner": request.caller_task,
            "state": "open",
            "created_at": now,
            "closed_at": null,
            "invocations": [],
        });
        let mut next = current;
        if let Some(JsonValue::Array(items)) = next.get_mut("instances") {
            items.push(record.clone());
        }
        self.commit(state, next)?;
        let pinned = Self::pin(state, &record, request.host);
        Ok(Self::with_pinned(record, pinned))
    }

    fn ensure_idle(host: &dyn TaskHost, instance: &JsonValue) -> Result<(), String> {
        let last = instance
            .at("invocations")
            .as_array()
            .and_then(|items| items.last())
            .map_or_else(
                || instance.at("task_id").clone(),
                |item| item.at("task_id").clone(),
            );
        let last_state = host
            .tasks()?
            .into_iter()
            .find(|task| task.at("id") == &last)
            .map(|task| task.at("state").as_str().unwrap_or("").to_string());
        if last_state.is_some_and(|state| !TERMINAL.contains(&state.as_str())) {
            return Err("Instance is busy with a previous invocation".into());
        }
        Ok(())
    }

    fn build_invoke_spawn<'a>(
        instance: &JsonValue,
        payload: &'a ultron_json::JsonMap,
    ) -> Result<(JsonValue, &'a JsonValue), String> {
        let input = payload.get("input").ok_or("input must be JSON")?;
        let mut spawn = json!({
            "definition": instance.at("definition"),
            "input": input,
            "lane": instance.at("lane"),
        });
        if let Some(key) = payload.get("key").filter(|key| !key.is_null()) {
            let key = text(Some(key), "key")?;
            spawn.set(
                "key",
                format!(
                    "instance:{}:{key}",
                    instance.at("id").as_str().unwrap_or("")
                )
                .into(),
            );
        }
        Ok((spawn, input))
    }

    fn record_invocation(
        &self,
        state: &mut State,
        mut next: JsonValue,
        index: usize,
        task_id: &JsonValue,
        input: &JsonValue,
        now: i64,
    ) -> Result<(), String> {
        let invoked = next
            .at("instances")
            .idx(index)
            .at("invocations")
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item.at("task_id") == task_id));
        if invoked {
            return Ok(());
        }

        let entry = json!({
            "task_id": task_id,
            "at": now,
            "input_sha256": jsrt::hash::sha256_hex(jsrt::json::stringify(input).as_bytes()),
        });
        if let Some(JsonValue::Array(items)) = next
            .get_mut("instances")
            .and_then(JsonValue::as_array_mut)
            .and_then(|arr| arr.get_mut(index))
            .and_then(|inst| inst.get_mut("invocations"))
        {
            items.push(entry);
        }

        self.commit(state, next)?;
        Ok(())
    }

    fn invoke(
        &self,
        state: &mut State,
        current: JsonValue,
        request: &Request<'_>,
        now: i64,
    ) -> Result<JsonValue, String> {
        kernel::ops::fields("instances.invoke", request.payload)?;
        let index = find_index(&current, request.payload.get("id"))?;
        let instance = current.at("instances").idx(index).clone();
        assert_owner(&instance, request.caller_task)?;
        if instance.at("state").as_str() != Some("open") {
            return Err("Instance is closed".into());
        }
        Self::ensure_idle(request.host, &instance)?;
        let (spawn, input) = Self::build_invoke_spawn(&instance, request.payload)?;
        let task = request.host.spawn(&spawn, request.caller_task)?;
        self.record_invocation(state, current, index, task.at("id"), input, now)?;
        Ok(json!({"instance_id": instance.at("id"), "task_id": task.at("id")}))
    }

    fn close(
        &self,
        state: &mut State,
        current: JsonValue,
        request: &Request<'_>,
        now: i64,
    ) -> Result<JsonValue, String> {
        kernel::ops::fields("instances.close", request.payload)?;
        let index = find_index(&current, request.payload.get("id"))?;
        let instance = current.at("instances").idx(index).clone();
        assert_owner(&instance, request.caller_task)?;
        if instance.at("state").as_str() == Some("closed") {
            return Ok(instance);
        }
        let mut next = current;
        if let Some(inst) = next
            .get_mut("instances")
            .and_then(JsonValue::as_array_mut)
            .and_then(|items| items.get_mut(index))
        {
            inst.set("state", "closed".into());
            inst.set("closed_at", now.into());
        }
        let closed = next.at("instances").idx(index).clone();
        self.commit(state, next)?;
        Self::unpin(state, &instance, request.host);
        Ok(closed)
    }

    fn get(current: &JsonValue, request: &Request<'_>) -> Result<JsonValue, String> {
        kernel::ops::fields("instances.get", request.payload)?;
        let index = find_index(current, request.payload.get("id"))?;
        let instance = current.at("instances").idx(index).clone();
        assert_owner(&instance, request.caller_task)?;
        Ok(instance)
    }

    fn list(current: &JsonValue, request: &Request<'_>) -> Result<JsonValue, String> {
        kernel::ops::fields("instances.list", request.payload)?;
        Ok(JsonValue::Array(
            current
                .at("instances")
                .as_array()
                .into_iter()
                .flatten()
                .filter(|instance| {
                    request
                        .caller_task
                        .is_none_or(|caller| instance.at("owner").as_str() == Some(caller))
                })
                .cloned()
                .collect(),
        ))
    }
}

impl ApiModule for InstancesModule {
    fn prefixes(&self) -> &[&str] {
        &["instances."]
    }

    fn start(&self, host: &dyn TaskHost) -> Result<(), String> {
        let mut state = jsrt::sync::lock(&self.state);
        let document = self.load(&mut state)?;
        for instance in document.at("instances").as_array().into_iter().flatten() {
            if instance.at("state").as_str() == Some("open") {
                Self::pin(&mut state, instance, host);
            }
        }
        Ok(())
    }

    fn handle(&self, request: &Request<'_>) -> Result<JsonValue, String> {
        let mut state = jsrt::sync::lock(&self.state);
        let current = self.load(&mut state)?;
        let now = self
            .now
            .as_ref()
            .map_or_else(|| request.host.now(), |now| now());
        match request.kind {
            "instances.retain" => self.retain(&mut state, current, request, now),
            "instances.invoke" => self.invoke(&mut state, current, request, now),
            "instances.close" => self.close(&mut state, current, request, now),
            "instances.get" => Self::get(&current, request),
            "instances.list" => Self::list(&current, request),
            other => Err(format!("Unknown instance request: {other}")),
        }
    }
}
