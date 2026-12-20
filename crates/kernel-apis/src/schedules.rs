//! `schedules.*` and `goals.*` (port of `ultron/schedules.ts`): recurring task firings and goals with required
//! checks. Firings are admitted through [`TaskHost::spawn`] with a slot-derived key (`schedule:<id>:<slot>`), and
//! each slot is claimed durably (`last_slot`, `pending_slot`) before admission, so duplicate ticks and restarts never
//! run a slot twice; a claimed slot that fails is recorded once and never retried. Missed slots coalesce into one run
//! of the latest slot (`skipped`). A goal is achieved only when every required check succeeds with `passed: true`;
//! `max_tasks` caps firings, verification and attachments. The document is `{version: 1, schedules, goals}`.
//!
//! The TS module ticks on a background interval timer (1 s). Here [`crate::schedule_tick::ScheduleTicker`] sleeps
//! until the earliest due slot ([`SchedulesModule::next_fire`], derived from each schedule's durable `start_at`,
//! `every_ms`, `last_slot` and `pending_slot`, so a reopened module recomputes it) and is woken by every committed
//! change; the model may still send `schedules.tick`.

use crate::store::read_versioned;
use crate::tasks::TaskHost;
use crate::util::Clock;
use crate::util::JsonExt;
use kernel::store::DocumentStore;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use ultron_json::{JsonMap, JsonValue};

const MAX_EVERY_MS: i64 = 366 * 24 * 60 * 60 * 1000;

fn definition_key(value: Option<&JsonValue>, name: &str) -> Result<String, String> {
    match value.and_then(JsonValue::as_str) {
        Some(text) if crate::util::valid_definition(text) => Ok(text.to_string()),
        _ => Err(format!("{name} must be id@version")),
    }
}

fn integer(
    value: Option<&JsonValue>,
    name: &str,
    min: i64,
    max: i64,
) -> Result<i64, String> {
    value
        .filter(|value| value.is_number())
        .and_then(jsrt::number::safe_integer)
        .filter(|number| (min..=max).contains(number))
        .ok_or_else(|| format!("{name} must be an integer between {min} and {max}"))
}

fn optional_integer(
    value: Option<&JsonValue>,
    name: &str,
    min: i64,
) -> Result<Option<i64>, String> {
    match value {
        None | Some(JsonValue::Null) => Ok(None),
        value => integer(value, name, min, jsrt::number::MAX_SAFE_INTEGER).map(Some),
    }
}

fn validate_document(saved: JsonValue) -> Result<JsonValue, String> {
    let invalid = || "Invalid schedule document".to_string();
    let map = saved.as_object().ok_or_else(invalid)?;
    let (Some(schedules), Some(goals)) = (
        map.get("schedules").and_then(JsonValue::as_array),
        map.get("goals").and_then(JsonValue::as_array),
    ) else {
        return Err(invalid());
    };
    if map.get("version") != Some(&json!(1)) {
        return Err(invalid());
    }
    let mut ids = HashSet::new();
    for item in schedules.iter().chain(goals) {
        let id = item
            .as_object()
            .and_then(|item| item.get("id"))
            .and_then(JsonValue::as_str)
            .ok_or_else(invalid)?;
        if !ids.insert(id.to_string()) {
            return Err(invalid());
        }
    }
    Ok(saved)
}

/// Slot index for `now`; negative before the schedule starts.
pub fn schedule_slot(start_at: i64, every_ms: i64, now: i64) -> i64 {
    (now - start_at).div_euclid(every_ms)
}

fn schedule_key(schedule: &JsonValue, slot: i64) -> String {
    format!(
        "schedule:{}:{slot}",
        schedule.at("id").as_str().unwrap_or("")
    )
}

fn check_outcome(definition: &str, task_id: Option<&str>, result: &JsonValue) -> JsonValue {
    let status = result.at("status").clone();
    let mut outcome = json!({
        "definition": definition,
        "task_id": task_id,
        "status": status,
        "passed": false,
    });
    if result.at("status").as_str() != Some("succeeded") {
        let error = match result
            .get("error")
            .and_then(JsonValue::as_str)
            .filter(|e| !e.is_empty())
        {
            Some(error) => format!(": {error}"),
            None => String::new(),
        };
        outcome.set(
            "reason",
            format!(
                "{definition} {}{error}",
                result.at("status").as_str().unwrap_or("")
            )
            .into(),
        );
        return outcome;
    }
    match result
        .at("value")
        .get("passed")
        .and_then(JsonValue::as_bool)
        .filter(|_| result.at("value").is_object())
    {
        None => outcome.set(
            "reason",
            format!("{definition} did not report a boolean passed value").into(),
        ),
        Some(passed) => {
            outcome.set("passed", passed.into());
            if !passed {
                outcome.set(
                    "reason",
                    format!("{definition} reported passed=false").into(),
                );
            }
        }
    }
    outcome
}

fn missing(definition: &str, task_id: Option<&str>, error: &str) -> JsonValue {
    json!({"definition": definition, "task_id": task_id, "status": "missing", "passed": false,
        "reason": format!("{definition}: {error}")})
}

fn find<'a>(items: &'a mut JsonValue, key: &str, id: &str) -> Option<&'a mut JsonValue> {
    items
        .get_mut(key)?
        .as_array_mut()?
        .iter_mut()
        .find(|item| item.at("id").as_str() == Some(id))
}

fn lookup(
    document: &JsonValue,
    key: &str,
    id: Option<&JsonValue>,
    unknown: &str,
) -> Result<JsonValue, String> {
    let id = jsrt::payload::nonempty_string(id, "id")?;
    document
        .at(key)
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|item| item.at("id").as_str() == Some(id.as_str()))
        })
        .cloned()
        .ok_or_else(|| unknown.to_string())
}

/// Remaining task slots of a goal (`None`: unlimited).
fn capacity(goal: &JsonValue) -> Option<i64> {
    let used = goal.at("task_ids").as_array().map_or(0, Vec::len) as i64;
    goal.at("max_tasks").as_i64().map(|max| max - used)
}

fn has_capacity(goal: &JsonValue, needed: i64) -> bool {
    capacity(goal).is_none_or(|left| left >= needed)
}

fn push_task(goal: &mut JsonValue, task_id: &JsonValue) {
    if let Some(ids) = goal.get_mut("task_ids").and_then(JsonValue::as_array_mut)
        && !ids.contains(task_id)
    {
        ids.push(task_id.clone());
    }
}

/// When `schedule` next fires: a claimed slot whose admission was not recorded is due at once (`i64::MIN`); else the
/// start of the slot after `last_slot` (slot 0 at `start_at`). `None` when it does not fire: not active, or its goal is
/// missing or not active. A time in the past means due now; missed slots then coalesce into one run.
pub fn next_fire_at(schedule: &JsonValue, goals: &[JsonValue]) -> Option<i64> {
    if schedule.at("state").as_str() != Some("active") {
        return None;
    }
    if let Some(goal_id) = schedule.at("goal_id").as_str()
        && !goals.iter().any(|goal| {
            goal.at("id").as_str() == Some(goal_id)
                && goal.at("state").as_str() == Some("active")
        })
    {
        return None;
    }
    if schedule.at("pending_slot").as_i64().is_some() {
        return Some(i64::MIN);
    }
    let every_ms = schedule
        .at("every_ms")
        .as_i64()
        .filter(|every| *every > 0)?;
    let next_slot = schedule
        .at("last_slot")
        .as_i64()
        .map_or(0, |last| last.saturating_add(1));
    Some(
        schedule
            .at("start_at")
            .as_i64()
            .unwrap_or(0)
            .saturating_add(next_slot.saturating_mul(every_ms)),
    )
}

/// Called after every committed change (the ticker re-reads the next fire time).
pub type ChangeHook = Arc<dyn Fn() + Send + Sync>;

pub struct SchedulesModule {
    store: Arc<dyn DocumentStore>,
    on_change: Mutex<Option<ChangeHook>>,
    /// `None`: the host's clock.
    clock: Option<Clock>,
    /// The loaded document; every read-modify-write runs under this lock.
    document: Mutex<Option<JsonValue>>,
}

impl SchedulesModule {
    pub fn new(store: Arc<dyn DocumentStore>, clock: Option<Clock>) -> Self {
        Self {
            store,
            on_change: Mutex::new(None),
            clock,
            document: Mutex::new(None),
        }
    }

    /// Calls `hook` after every committed change (the ticker's wake-up).
    pub fn on_change(&self, hook: Option<ChangeHook>) {
        *jsrt::sync::lock(&self.on_change) = hook;
    }

    fn changed(&self) {
        let hook = jsrt::sync::lock(&self.on_change).clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    /// The earliest time a schedule fires (see [`next_fire_at`]), after the document loads; `None`: none will.
    pub fn next_fire(&self) -> Result<Option<i64>, String> {
        let mut guard = jsrt::sync::lock(&self.document);
        let document = self.loaded(&mut guard)?;
        let goals = document.at("goals").as_array().cloned().unwrap_or_default();
        Ok(document
            .at("schedules")
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|schedule| next_fire_at(schedule, &goals))
            .min())
    }

    fn now(&self, host: &dyn TaskHost) -> i64 {
        self.clock
            .as_ref()
            .map_or_else(|| host.now(), |clock| clock())
    }

    fn loaded<'a>(
        &self,
        slot: &'a mut Option<JsonValue>,
    ) -> Result<&'a mut JsonValue, String> {
        if slot.is_none() {
            *slot = Some(match self.store.read()? {
                None => json!({"version": 1, "schedules": [], "goals": []}),
                saved => validate_document(
                    read_versioned("ultron.module/schedules", saved, "version")?
                        .unwrap_or_default(),
                )?,
            });
        }
        Ok(slot.as_mut().expect("loaded"))
    }

    /// Mutates a copy, commits it, then publishes it; a failed mutation or write leaves the old state.
    fn update<T>(
        &self,
        document: &mut JsonValue,
        mutate: impl FnOnce(&mut JsonValue) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut draft = document.clone();
        let result = mutate(&mut draft)?;
        self.store.write(&draft)?;
        *document = draft;
        self.changed();
        Ok(result)
    }
}

fn goal_has_task(goal: &JsonValue, task_id: &JsonValue) -> bool {
    goal.at("task_ids")
        .as_array()
        .is_some_and(|ids| ids.contains(task_id))
}

fn reconcile_single_goal(goal: &mut JsonValue, tasks: &[JsonValue]) -> bool {
    let mut changed = false;
    let prefix = format!("goal:{}:", goal.at("id").as_str().unwrap_or(""));
    for task in tasks {
        let matches_prefix = task
            .at("key")
            .as_str()
            .is_some_and(|key| key.starts_with(&prefix));
        if matches_prefix && !goal_has_task(goal, task.at("id")) {
            push_task(goal, task.at("id"));
            changed = true;
        }
    }
    changed
}

fn reconcile_goal_tasks(draft: &mut JsonValue, tasks: &[JsonValue]) -> bool {
    let mut changed = false;
    for goal in draft
        .get_mut("goals")
        .and_then(JsonValue::as_array_mut)
        .into_iter()
        .flatten()
    {
        if reconcile_single_goal(goal, tasks) {
            changed = true;
        }
    }
    changed
}

fn reconcile_schedule_goals(draft: &mut JsonValue, tasks: &[JsonValue]) -> bool {
    let mut changed = false;
    let schedules = draft
        .at("schedules")
        .as_array()
        .cloned()
        .unwrap_or_default();
    for schedule in schedules {
        let Some(goal_id) = schedule.at("goal_id").as_str() else {
            continue;
        };
        let slot = schedule
            .at("pending_slot")
            .as_i64()
            .or_else(|| schedule.at("last_slot").as_i64());
        let task = slot.and_then(|slot| {
            let key = schedule_key(&schedule, slot);
            tasks
                .iter()
                .find(|task| task.at("key").as_str() == Some(key.as_str()))
        });
        if let (Some(goal), Some(task)) = (find(draft, "goals", goal_id), task)
            && !goal
                .at("task_ids")
                .as_array()
                .is_some_and(|ids| ids.contains(task.at("id")))
        {
            push_task(goal, task.at("id"));
            changed = true;
        }
    }
    changed
}

struct ScheduleInput {
    definition: String,
    input: JsonValue,
    every_ms: i64,
    start_at: i64,
    max_runs: Option<i64>,
    model: JsonValue,
    goal_id: JsonValue,
}

fn parse_schedule_input(payload: &JsonMap, now: i64) -> Result<ScheduleInput, String> {
    kernel::ops::fields("schedules.create", payload)?;
    let definition = definition_key(payload.get("definition"), "definition")?;
    let input = payload.get("input").cloned().ok_or("input must be JSON")?;
    let every_ms = integer(payload.get("every_ms"), "every_ms", 1, MAX_EVERY_MS)?;
    let start_at = optional_integer(payload.get("start_at"), "start_at", 0)?.unwrap_or(now);
    let max_runs = optional_integer(payload.get("max_runs"), "max_runs", 1)?;
    let model = match payload.get("model") {
        None | Some(JsonValue::Null) => JsonValue::Null,
        Some(model) => model_scope::model_ref(model)?.into(),
    };
    let goal_id = payload.get("goal_id").cloned().unwrap_or(JsonValue::Null);
    Ok(ScheduleInput {
        definition,
        input,
        every_ms,
        start_at,
        max_runs,
        model,
        goal_id,
    })
}

struct DueSlot {
    slot: i64,
    resuming: bool,
    skipped: i64,
    goal: Option<JsonValue>,
}

fn resolve_due_slot(document: &JsonValue, id: &str, now: i64) -> Option<DueSlot> {
    let current = document
        .at("schedules")
        .as_array()
        .and_then(|items| items.iter().find(|item| item.at("id").as_str() == Some(id)))?;
    if current.at("state").as_str() != Some("active") {
        return None;
    }
    let pending = current.at("pending_slot").as_i64();
    let slot = pending.unwrap_or_else(|| {
        schedule_slot(
            current.at("start_at").as_i64().unwrap_or(0),
            current.at("every_ms").as_i64().unwrap_or(1),
            now,
        )
    });
    if slot < 0 {
        return None;
    }
    let resuming = pending.is_some();
    let last = current.at("last_slot").as_i64();
    if !resuming && last.is_some_and(|last| slot <= last) {
        return None;
    }
    let goal = current.at("goal_id").as_str().and_then(|goal_id| {
        document
            .at("goals")
            .as_array()
            .and_then(|goals| {
                goals
                    .iter()
                    .find(|goal| goal.at("id").as_str() == Some(goal_id))
            })
            .cloned()
    });
    if !current.at("goal_id").is_null()
        && goal
            .as_ref()
            .is_none_or(|goal| goal.at("state").as_str() != Some("active"))
    {
        return None;
    }
    let skipped = if resuming {
        current.at("last_skipped").as_i64().unwrap_or(0)
    } else {
        slot - last.unwrap_or(-1) - 1
    };
    Some(DueSlot {
        slot,
        resuming,
        skipped,
        goal,
    })
}

fn spawn_due_slot(
    claimed: &JsonValue,
    due: &DueSlot,
    host: &dyn TaskHost,
) -> Result<JsonValue, String> {
    if let Some(goal) = due.goal.as_ref().filter(|goal| !has_capacity(goal, 1)) {
        return Err(format!(
            "Goal task limit reached ({})",
            goal.at("max_tasks")
        ));
    }
    let mut request = json!({
        "definition": claimed.at("definition"),
        "input": claimed.at("input"),
        "key": schedule_key(claimed, due.slot),
    });
    if !claimed.at("model").is_null() {
        request.set("model", claimed.at("model").clone());
    }
    host.spawn(&request, claimed.at("owner").as_str())
}

fn validate_verify_goal(goal: &JsonValue) -> Result<Vec<String>, String> {
    if goal.at("state").as_str() == Some("achieved") {
        return Err("Goal is already achieved".into());
    }
    if goal.at("state").as_str() == Some("paused") {
        return Err("Goal is paused".into());
    }
    let checks: Vec<String> = goal
        .at("required_checks")
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|check| check.as_str().map(str::to_string))
        .collect();
    if !has_capacity(goal, checks.len() as i64) {
        return Err(format!(
            "Goal task limit reached: verification needs {} tasks, {} remain",
            checks.len(),
            capacity(goal).unwrap_or(0).max(0)
        ));
    }
    Ok(checks)
}

type SpawnedCheck = (String, Result<JsonValue, String>);

struct VerifyRound {
    goal_id: String,
    round: i64,
    spawned: Vec<SpawnedCheck>,
}

fn collect_verify_checks(spawned: &[SpawnedCheck], host: &dyn TaskHost) -> Vec<JsonValue> {
    spawned
        .iter()
        .map(|(definition, task)| match task {
            Err(error) => missing(definition, None, error),
            Ok(task) => {
                let id = task.at("id").as_str().unwrap_or("");
                match host.result(id) {
                    Ok(result) => check_outcome(definition, Some(id), &result),
                    Err(error) => missing(definition, Some(id), &error),
                }
            }
        })
        .collect()
}

impl SchedulesModule {
    /// Recovers goal task links written by keys the host already admitted before a crash.
    fn reconcile(
        &self,
        document: &mut JsonValue,
        host: &dyn TaskHost,
    ) -> Result<(), String> {
        if document.at("goals").as_array().is_none_or(Vec::is_empty) {
            return Ok(());
        }
        let tasks = host.tasks()?;
        let mut draft = document.clone();
        let changed = reconcile_goal_tasks(&mut draft, &tasks)
            | reconcile_schedule_goals(&mut draft, &tasks);
        if changed {
            self.store.write(&draft)?;
            *document = draft;
        }
        Ok(())
    }

    pub fn start(&self, host: &dyn TaskHost) -> Result<(), String> {
        let mut guard = jsrt::sync::lock(&self.document);
        let document = self.loaded(&mut guard)?;
        self.reconcile(document, host)
    }

    fn delete_schedule(
        &self,
        document: &mut JsonValue,
        payload: &JsonMap,
    ) -> Result<JsonValue, String> {
        kernel::ops::fields("schedules.delete", payload)?;
        self.update(document, |draft| {
            let schedule =
                lookup(draft, "schedules", payload.get("id"), "Unknown schedule")?;
            if let Some(items) =
                draft.get_mut("schedules").and_then(JsonValue::as_array_mut)
            {
                items.retain(|item| item.at("id") != schedule.at("id"));
            }
            Ok(json!({"deleted": true}))
        })
    }

    fn handle_schedule_op(
        &self,
        document: &mut JsonValue,
        kind: &str,
        payload: &JsonMap,
        caller: Option<&str>,
        host: &dyn TaskHost,
    ) -> Result<JsonValue, String> {
        match kind {
            "schedules.create" => self.create_schedule(document, payload, caller, host),
            "schedules.list" => {
                kernel::ops::fields("schedules.list", payload)?;
                Ok(document.at("schedules").clone())
            }
            "schedules.pause" => self.set_schedule_state(document, kind, payload, "paused"),
            "schedules.resume" => {
                self.set_schedule_state(document, kind, payload, "active")
            }
            "schedules.delete" => self.delete_schedule(document, payload),
            "schedules.tick" => {
                kernel::ops::fields("schedules.tick", payload)?;
                self.tick_locked(document, host)
            }
            _ => Err(format!("Unknown schedule request: {kind}")),
        }
    }

    fn handle_goal_op(
        &self,
        document: &mut JsonValue,
        kind: &str,
        payload: &JsonMap,
        caller: Option<&str>,
        host: &dyn TaskHost,
    ) -> Result<JsonValue, String> {
        match kind {
            "goals.create" => self.create_goal(document, payload, caller, host),
            "goals.list" => {
                kernel::ops::fields("goals.list", payload)?;
                Ok(document.at("goals").clone())
            }
            "goals.get" => {
                kernel::ops::fields("goals.get", payload)?;
                lookup(document, "goals", payload.get("id"), "Unknown goal")
            }
            "goals.pause" => self.set_goal_state(document, kind, payload, "paused"),
            "goals.resume" => self.set_goal_state(document, kind, payload, "active"),
            "goals.attach" => self.attach(document, payload, host),
            _ => Err(format!("Unknown schedule request: {kind}")),
        }
    }

    pub fn handle(
        &self,
        kind: &str,
        payload: &JsonMap,
        caller: Option<&str>,
        host: &dyn TaskHost,
    ) -> Result<JsonValue, String> {
        if kind == "goals.verify" {
            return self.verify(payload, caller, host);
        }
        let mut guard = jsrt::sync::lock(&self.document);
        let document = self.loaded(&mut guard)?;
        if kind.starts_with("schedules.") {
            self.handle_schedule_op(document, kind, payload, caller, host)
        } else {
            self.handle_goal_op(document, kind, payload, caller, host)
        }
    }

    fn create_schedule(
        &self,
        document: &mut JsonValue,
        payload: &JsonMap,
        owner: Option<&str>,
        host: &dyn TaskHost,
    ) -> Result<JsonValue, String> {
        let now = self.now(host);
        let input = parse_schedule_input(payload, now)?;
        self.update(document, |draft| {
            if !input.goal_id.is_null() {
                let goal = lookup(draft, "goals", Some(&input.goal_id), "Unknown goal")?;
                if goal.at("state").as_str() == Some("achieved") {
                    return Err("Cannot attach a schedule to an achieved goal".into());
                }
            }
            let schedule = json!({
                "id": format!("schedule-{}", jsrt::random::uuid_v4()),
                "definition": input.definition,
                "input": input.input,
                "every_ms": input.every_ms,
                "start_at": input.start_at,
                "max_runs": input.max_runs,
                "goal_id": input.goal_id,
                "model": input.model,
                "owner": owner,
                "state": "active",
                "created_at": now,
                "runs": 0,
                "last_slot": null,
                "pending_slot": null,
                "last_task_id": null,
                "last_fired_at": null,
                "last_skipped": 0,
                "skipped_total": 0,
                "last_failure": null,
                "failures": 0,
            });
            if let Some(items) = draft.get_mut("schedules").and_then(JsonValue::as_array_mut) {
                items.push(schedule.clone());
            }
            Ok(schedule)
        })
    }

    fn set_schedule_state(
        &self,
        document: &mut JsonValue,
        kind: &str,
        payload: &JsonMap,
        state: &str,
    ) -> Result<JsonValue, String> {
        kernel::ops::fields(kind, payload)?;
        self.update(document, |draft| {
            let id = lookup(draft, "schedules", payload.get("id"), "Unknown schedule")?
                .at("id")
                .clone();
            let schedule =
                find(draft, "schedules", id.as_str().unwrap_or("")).expect("found above");
            if schedule.at("state").as_str() == Some("completed") {
                return Err("Schedule is completed".into());
            }
            schedule.set("state", state.into());
            Ok(schedule.clone())
        })
    }

    fn create_goal(
        &self,
        document: &mut JsonValue,
        payload: &JsonMap,
        owner: Option<&str>,
        host: &dyn TaskHost,
    ) -> Result<JsonValue, String> {
        kernel::ops::fields("goals.create", payload)?;
        let title = jsrt::payload::nonempty_string(payload.get("title"), "title")?;
        let items = payload
            .get("required_checks")
            .and_then(JsonValue::as_array)
            .ok_or("required_checks must be an array")?;
        let checks = items
            .iter()
            .map(|item| definition_key(Some(item), "required_checks entry"))
            .collect::<Result<Vec<_>, _>>()?;
        if checks.iter().collect::<HashSet<_>>().len() != checks.len() {
            return Err("required_checks must not repeat".into());
        }
        let max_tasks = optional_integer(payload.get("max_tasks"), "max_tasks", 0)?;
        let now = self.now(host);
        self.update(document, |draft| {
            let goal = json!({
                "id": format!("goal-{}", jsrt::random::uuid_v4()),
                "title": title,
                "required_checks": checks,
                "max_tasks": max_tasks,
                "owner": owner,
                "state": "active",
                "created_at": now,
                "task_ids": [],
                "verify_rounds": 0,
                "verification": null,
            });
            if let Some(items) = draft.get_mut("goals").and_then(JsonValue::as_array_mut) {
                items.push(goal.clone());
            }
            Ok(goal)
        })
    }

    fn set_goal_state(
        &self,
        document: &mut JsonValue,
        kind: &str,
        payload: &JsonMap,
        state: &str,
    ) -> Result<JsonValue, String> {
        kernel::ops::fields(kind, payload)?;
        self.update(document, |draft| {
            let id = lookup(draft, "goals", payload.get("id"), "Unknown goal")?
                .at("id")
                .clone();
            let goal =
                find(draft, "goals", id.as_str().unwrap_or("")).expect("found above");
            if goal.at("state").as_str() == Some("achieved") {
                return Err("Goal is already achieved".into());
            }
            goal.set("state", state.into());
            Ok(goal.clone())
        })
    }

    fn attach(
        &self,
        document: &mut JsonValue,
        payload: &JsonMap,
        host: &dyn TaskHost,
    ) -> Result<JsonValue, String> {
        kernel::ops::fields("goals.attach", payload)?;
        let task_id = jsrt::payload::nonempty_string(payload.get("task_id"), "task_id")?;
        let goal_id = lookup(document, "goals", payload.get("id"), "Unknown goal")?
            .at("id")
            .clone();
        if !host
            .tasks()?
            .iter()
            .any(|task| task.at("id").as_str() == Some(task_id.as_str()))
        {
            return Err("Unknown Ultron task".into());
        }
        self.update(document, |draft| {
            attach_task_to_goal(draft, goal_id.as_str().unwrap_or(""), &task_id)
        })
    }

    /// Fires due schedules (the TS background timer's work); returns `{fired, failed}`.
    pub fn tick(&self, host: &dyn TaskHost) -> Result<JsonValue, String> {
        let mut guard = jsrt::sync::lock(&self.document);
        let document = self.loaded(&mut guard)?;
        self.tick_locked(document, host)
    }

    fn claim_due_slot(
        &self,
        document: &mut JsonValue,
        id: &str,
        due: &DueSlot,
    ) -> Result<JsonValue, String> {
        self.update(document, |draft| {
            let schedule = find(draft, "schedules", id).ok_or("Unknown schedule")?;
            schedule.set("last_slot", due.slot.into());
            schedule.set("pending_slot", due.slot.into());
            schedule.set("last_skipped", due.skipped.into());
            if !due.resuming {
                schedule.set(
                    "skipped_total",
                    (schedule.at("skipped_total").as_i64().unwrap_or(0) + due.skipped)
                        .into(),
                );
            }
            Ok(schedule.clone())
        })
    }

    fn record_slot_outcome(
        &self,
        document: &mut JsonValue,
        id: &str,
        slot: i64,
        now: i64,
        outcome: &Result<JsonValue, String>,
    ) -> Result<(), String> {
        self.update(document, |draft| {
            let schedule = find(draft, "schedules", id).ok_or("Unknown schedule")?;
            schedule.set("pending_slot", JsonValue::Null);
            let linked = match outcome {
                Ok(task) => apply_slot_success(schedule, task, now),
                Err(error) => {
                    apply_slot_failure(schedule, slot, error, now);
                    None
                }
            };
            if let (Some(goal_id), Ok(task)) = (linked, outcome)
                && let Some(goal) = find(draft, "goals", &goal_id)
            {
                push_task(goal, task.at("id"));
            }
            Ok(())
        })
    }

    fn tick_locked(
        &self,
        document: &mut JsonValue,
        host: &dyn TaskHost,
    ) -> Result<JsonValue, String> {
        let mut fired = Vec::new();
        let mut failed = Vec::new();
        let now = self.now(host);
        let ids: Vec<String> = document
            .at("schedules")
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item.at("id").as_str().map(str::to_string))
            .collect();
        for id in ids {
            let Some(due) = resolve_due_slot(document, &id, now) else {
                continue;
            };
            let claimed = self.claim_due_slot(document, &id, &due)?;
            let outcome = spawn_due_slot(&claimed, &due, host);
            self.record_slot_outcome(document, &id, due.slot, now, &outcome)?;
            match outcome {
                Ok(task) => fired.push(json!({
                    "schedule_id": id, "slot": due.slot, "task_id": task.at("id"), "skipped": due.skipped,
                })),
                Err(error) => failed.push(json!({"schedule_id": id, "slot": due.slot, "error": error})),
            }
        }
        Ok(json!({"fired": fired, "failed": failed}))
    }

    fn link_spawned_tasks(
        &self,
        document: &mut JsonValue,
        goal_id: &str,
        spawned: &[SpawnedCheck],
    ) -> Result<(), String> {
        self.update(document, |draft| {
            let target = find(draft, "goals", goal_id).ok_or("Unknown goal")?;
            for (_, task) in spawned {
                if let Ok(task) = task {
                    push_task(target, task.at("id"));
                }
            }
            Ok(())
        })
    }

    fn start_verify_round(
        &self,
        payload: &JsonMap,
        caller: Option<&str>,
        host: &dyn TaskHost,
    ) -> Result<VerifyRound, String> {
        let mut guard = jsrt::sync::lock(&self.document);
        let document = self.loaded(&mut guard)?;
        let goal = lookup(document, "goals", payload.get("id"), "Unknown goal")?;
        let checks = validate_verify_goal(&goal)?;
        let goal_id = goal.at("id").as_str().unwrap_or("").to_string();

        let round = self.update(document, |draft| {
            let target = find(draft, "goals", &goal_id).ok_or("Unknown goal")?;
            let round = target.at("verify_rounds").as_i64().unwrap_or(0) + 1;
            target.set("verify_rounds", round.into());
            Ok(round)
        })?;

        let input = payload
            .get("input")
            .cloned()
            .unwrap_or_else(|| json!({"goal_id": goal_id, "title": goal.at("title")}));
        let spawned: Vec<SpawnedCheck> = checks
            .iter()
            .enumerate()
            .map(|(index, definition)| {
                let request = json!({
                    "definition": definition,
                    "input": input,
                    "key": format!("goal:{goal_id}:verify:{round}:{index}"),
                });
                (definition.clone(), host.spawn(&request, caller))
            })
            .collect();

        self.link_spawned_tasks(document, &goal_id, &spawned)?;
        Ok(VerifyRound {
            goal_id,
            round,
            spawned,
        })
    }

    fn record_verify_round(
        &self,
        goal_id: &str,
        round: i64,
        checks: Vec<JsonValue>,
        host: &dyn TaskHost,
    ) -> Result<JsonValue, String> {
        let mut guard = jsrt::sync::lock(&self.document);
        let document = self.loaded(&mut guard)?;
        let now = self.now(host);
        self.update(document, |draft| {
            apply_verify_round(draft, goal_id, round, checks, now)
        })
    }

    /// Runs every required check and accepts the goal only on unanimous, explicit passes. Admission is serialized
    /// with other mutations; waiting for results is not.
    fn verify(
        &self,
        payload: &JsonMap,
        caller: Option<&str>,
        host: &dyn TaskHost,
    ) -> Result<JsonValue, String> {
        kernel::ops::fields("goals.verify", payload)?;
        let round = self.start_verify_round(payload, caller, host)?;
        let checks = collect_verify_checks(&round.spawned, host);
        self.record_verify_round(&round.goal_id, round.round, checks, host)
    }
}

fn attach_task_to_goal(
    draft: &mut JsonValue,
    goal_id: &str,
    task_id: &str,
) -> Result<JsonValue, String> {
    let goal = find(draft, "goals", goal_id).ok_or("Unknown goal")?;
    let task = JsonValue::from(task_id.to_string());
    if goal_has_task(goal, &task) {
        return Ok(goal.clone());
    }
    if !has_capacity(goal, 1) {
        return Err(format!(
            "Goal task limit reached ({})",
            goal.at("max_tasks")
        ));
    }
    push_task(goal, &task);
    Ok(goal.clone())
}

fn apply_verify_round(
    draft: &mut JsonValue,
    goal_id: &str,
    round: i64,
    checks: Vec<JsonValue>,
    now: i64,
) -> Result<JsonValue, String> {
    let goal = find(draft, "goals", goal_id).ok_or("Unknown goal")?;
    let mut reasons: Vec<JsonValue> = checks
        .iter()
        .filter_map(|check| check.get("reason").cloned())
        .collect();
    let status = if checks.is_empty() {
        reasons.push("Goal has no required checks".into());
        "unverified"
    } else if checks
        .iter()
        .all(|check| check.at("passed").as_bool() == Some(true))
    {
        "achieved"
    } else {
        "unachieved"
    };

    let is_newer = goal
        .at("verification")
        .at("round")
        .as_i64()
        .is_none_or(|recorded| recorded < round);
    if is_newer {
        let verification = json!({
            "round": round,
            "status": status,
            "at": now,
            "checks": checks,
            "reasons": reasons,
        });
        goal.set("verification", verification);
        let state = verified_state(goal.at("state").as_str().unwrap_or_default(), status);
        goal.set("state", state.into());
    }

    Ok(goal.clone())
}

fn apply_slot_success(
    schedule: &mut JsonValue,
    task: &JsonValue,
    now: i64,
) -> Option<String> {
    let runs = schedule.at("runs").as_i64().unwrap_or(0) + 1;
    schedule.set("runs", runs.into());
    schedule.set("last_task_id", task.at("id").clone());
    schedule.set("last_fired_at", now.into());
    if schedule
        .at("max_runs")
        .as_i64()
        .is_some_and(|max| runs >= max)
    {
        schedule.set("state", "completed".into());
    }
    schedule.at("goal_id").as_str().map(str::to_string)
}

fn apply_slot_failure(schedule: &mut JsonValue, slot: i64, error: &str, now: i64) {
    let failures = schedule.at("failures").as_i64().unwrap_or(0) + 1;
    schedule.set("failures", failures.into());
    schedule.set(
        "last_failure",
        json!({"slot": slot, "error": error, "at": now}),
    );
}

/// A goal's state once a verification round with `status` is recorded (the latest round decides, the check results
/// arrive with the lock released): an active goal it passes is achieved, an achieved goal it does not pass (an
/// older round passed first) is active again, and a goal paused meanwhile stays paused.
fn verified_state<'a>(state: &'a str, status: &str) -> &'a str {
    match (state, status) {
        ("active", "achieved") => "achieved",
        ("achieved", status) if status != "achieved" => "active",
        (state, _) => state,
    }
}

impl crate::ApiModule for SchedulesModule {
    fn prefixes(&self) -> &[&str] {
        &["schedules.", "goals."]
    }

    fn start(&self, host: &dyn TaskHost) -> Result<(), String> {
        SchedulesModule::start(self, host)
    }

    fn handle(&self, request: &crate::Request<'_>) -> Result<JsonValue, String> {
        SchedulesModule::handle(
            self,
            request.kind,
            request.payload,
            request.caller_task,
            request.host,
        )
    }
}
