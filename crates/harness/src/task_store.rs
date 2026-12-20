//! Port of `packages/coding-agent/src/ultron/rlm/task-store.ts`: the session-scoped journal of RLM tasks
//! (frames, spawns, agents). One owner per store; every change rewrites one JSON document and is
//! published only after the write commits. A failed write poisons the journal; reopening turns
//! unfinished tasks into `interrupted` and never replays them, except a subagent its new owner reattaches
//! ([`TaskJournal::reopen`]), which stays `running` until its end is recorded.

use std::fmt;

use kernel::store::DocumentStore;
use ultron_json::{JsonMap as Map, JsonValue as Value};

/// Finished tasks kept in the persisted document: the newest ones. Memory keeps every task.
pub(crate) const MAX_PERSISTED_FINISHED_TASKS: usize = 100;

const RESULT_KEYS: [&str; 8] = [
    "status",
    "value",
    "error",
    "verification",
    "verdict",
    "check",
    "unverified",
    "worktree",
];
const TASK_KEYS: [&str; 7] = [
    "id",
    "key",
    "fingerprint",
    "definition",
    "state",
    "result",
    "parentId",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskState {
    Admitted,
    Running,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

const TASK_STATE_NAMES: [(TaskState, &str); 6] = [
    (TaskState::Admitted, "admitted"),
    (TaskState::Running, "running"),
    (TaskState::Completed, "completed"),
    (TaskState::Failed, "failed"),
    (TaskState::Cancelled, "cancelled"),
    (TaskState::Interrupted, "interrupted"),
];

impl TaskState {
    pub fn parse(text: &str) -> Option<TaskState> {
        TASK_STATE_NAMES
            .iter()
            .find_map(|&(state, name)| (name == text).then_some(state))
    }

    pub fn as_str(self) -> &'static str {
        TASK_STATE_NAMES
            .iter()
            .find_map(|&(state, name)| (state == self).then_some(name))
            .unwrap_or("interrupted")
    }

    pub fn is_terminal(self) -> bool {
        !matches!(self, TaskState::Admitted | TaskState::Running)
    }

    /// The result status a terminal state must carry (`completed` pairs with `succeeded`).
    fn result_status(self) -> &'static str {
        match self {
            TaskState::Completed => "succeeded",
            other => other.as_str(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Task {
    pub id: String,
    pub key: String,
    pub fingerprint: String,
    pub definition: String,
    pub state: TaskState,
    /// A validated result object; present exactly when the state is terminal.
    pub result: Option<Value>,
    /// Spawning task; absent for tasks started by the root lane.
    pub parent_id: Option<String>,
}

impl Task {
    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("id".into(), self.id.clone().into());
        map.insert("definition".into(), self.definition.clone().into());
        map.insert("fingerprint".into(), self.fingerprint.clone().into());
        map.insert("key".into(), self.key.clone().into());
        map.insert("state".into(), self.state.as_str().into());
        if let Some(parent) = &self.parent_id {
            map.insert("parentId".into(), parent.clone().into());
        }
        if let Some(result) = &self.result {
            map.insert("result".into(), result.clone());
        }
        Value::Object(map)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum TaskStoreError {
    Durability,
    ReadFailed,
    InvalidDocument,
    UnsupportedVersion(Value),
    InvalidResult,
    InvalidDefinition,
    InvalidFingerprint,
    InvalidKey,
    KeyReused,
    InvalidId,
    UnknownTask,
    InvalidTransition,
    StateResultMismatch,
}

impl TaskStoreError {
    fn storage_message(&self) -> Option<&'static str> {
        match self {
            TaskStoreError::Durability => {
                Some("Task store durability is uncertain; reopen the owner")
            }
            TaskStoreError::ReadFailed => Some("Task store could not be read"),
            TaskStoreError::InvalidDocument => Some("Invalid task document"),
            TaskStoreError::InvalidResult => Some("Invalid task result"),
            TaskStoreError::InvalidDefinition => Some("definition must be id@version"),
            TaskStoreError::InvalidFingerprint => {
                Some("fingerprint must be a lowercase SHA-256 hex string")
            }
            _ => None,
        }
    }

    fn task_message(&self) -> Option<&'static str> {
        match self {
            TaskStoreError::InvalidKey => Some("idempotency key must be nonempty"),
            TaskStoreError::KeyReused => Some("Idempotency key reused for a different task"),
            TaskStoreError::InvalidId => Some("task ID must be nonempty"),
            TaskStoreError::UnknownTask => Some("Unknown Ultron task"),
            TaskStoreError::InvalidTransition => Some("Invalid task transition"),
            TaskStoreError::StateResultMismatch => Some("Task state and result do not match"),
            _ => None,
        }
    }
}

const UNSUPPORTED_VERSION_PREFIX: &str =
    "Cannot resume: session value ultron.tasks/root has format version ";
const UNSUPPORTED_VERSION_SUFFIX: &str = concat!(
    ", but this Ultron reads only format version 1. ",
    "It was left unchanged; open the session with the Ultron version that wrote it, or upgrade.",
);

impl fmt::Display for TaskStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let TaskStoreError::UnsupportedVersion(version) = self {
            let formatted = jsrt::json::stringify(version);
            return write!(
                f,
                "{UNSUPPORTED_VERSION_PREFIX}{formatted}{UNSUPPORTED_VERSION_SUFFIX}"
            );
        }
        let message = self
            .storage_message()
            .or_else(|| self.task_message())
            .unwrap_or("Task store error");
        f.write_str(message)
    }
}

impl std::error::Error for TaskStoreError {}

fn write_canonical_array(items: &[Value], out: &mut String) {
    out.push('[');
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        write_canonical(item, out);
    }
    out.push(']');
}

fn write_canonical_object(map: &Map, out: &mut String) {
    let mut keys: Vec<&String> = map.keys().collect();
    jsrt::utf16::sort(&mut keys);
    out.push('{');
    for (index, key) in keys.into_iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&jsrt::json::stringify(&Value::String(key.clone())));
        out.push(':');
        if let Some(entry_val) = map.get(key) {
            write_canonical(entry_val, out);
        }
    }
    out.push('}');
}

fn write_canonical(item: &Value, out: &mut String) {
    match item {
        Value::Array(items) => write_canonical_array(items, out),
        Value::Object(map) => write_canonical_object(map, out),
        other => out.push_str(&jsrt::json::stringify(other)),
    }
}

/// SHA-256 of the canonical JSON (object keys sorted by UTF-16 code units, as JavaScript's sort does).
pub fn task_fingerprint(request: &Value) -> String {
    let mut text = String::new();
    write_canonical(request, &mut text);
    jsrt::hash::sha256_hex(text)
}

/// `id@version`: a lowercase id (`[a-z][a-z0-9-]*`) and a decimal version.
pub fn is_definition(text: &str) -> bool {
    let Some((name, version)) = text.split_once('@') else {
        return false;
    };
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !version.is_empty()
        && version.bytes().all(|b| b.is_ascii_digit())
}

fn is_fingerprint(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_result(result: &Value) -> bool {
    let Some(map) = result.as_object() else {
        return false;
    };
    let status_ok = map
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(|s| ["succeeded", "failed", "cancelled", "interrupted"].contains(&s));
    map.keys().all(|k| RESULT_KEYS.contains(&k.as_str()))
        && status_ok
        && map.get("verification").and_then(Value::as_str) == Some("unverified")
        && map.get("error").is_none_or(Value::is_string)
        && map
            .get("unverified")
            .is_none_or(|v| v == &Value::Bool(true))
}

fn nonempty(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn parse_task_result(map: &Map, state: TaskState) -> Option<Option<Value>> {
    let result = match map.get("result") {
        None => None,
        Some(result) if is_result(result) => Some(result.clone()),
        Some(_) => return None,
    };
    let valid_result = match &result {
        None => !state.is_terminal(),
        Some(result) => {
            state.is_terminal()
                && result.get("status").and_then(Value::as_str) == Some(state.result_status())
        }
    };
    valid_result.then_some(result)
}

fn parse_task_parent(map: &Map) -> Option<Option<String>> {
    match map.get("parentId") {
        None => Some(None),
        some => Some(Some(nonempty(some)?)),
    }
}

fn parse_task_identity(map: &Map) -> Option<(String, String, String, String)> {
    let id = nonempty(map.get("id"))?;
    let key = nonempty(map.get("key"))?;
    let fingerprint = map
        .get("fingerprint")?
        .as_str()
        .filter(|s| is_fingerprint(s))?;
    let definition = map
        .get("definition")?
        .as_str()
        .filter(|s| is_definition(s))?;
    Some((id, key, fingerprint.into(), definition.into()))
}

fn parse_task(value: &Value) -> Option<Task> {
    let map = value.as_object()?;
    if !map.keys().all(|k| TASK_KEYS.contains(&k.as_str())) {
        return None;
    }
    let state = map
        .get("state")
        .and_then(Value::as_str)
        .and_then(TaskState::parse)?;
    let result = parse_task_result(map, state)?;
    let parent_id = parse_task_parent(map)?;
    let (id, key, fingerprint, definition) = parse_task_identity(map)?;
    Some(Task {
        id,
        key,
        fingerprint,
        definition,
        state,
        result,
        parent_id,
    })
}

fn document_items(saved: &Value) -> Result<&Vec<Value>, TaskStoreError> {
    let map = saved.as_object().ok_or(TaskStoreError::InvalidDocument)?;
    if let Some(version) = map.get("version")
        && version.as_f64() != Some(1.0)
    {
        return Err(TaskStoreError::UnsupportedVersion(version.clone()));
    }
    if !map.keys().all(|k| k == "version" || k == "tasks") {
        return Err(TaskStoreError::InvalidDocument);
    }
    map.get("tasks")
        .and_then(Value::as_array)
        .ok_or(TaskStoreError::InvalidDocument)
}

/// `readVersioned` then the schema and invariant checks of the saved document.
pub(crate) fn parse_document(saved: &Value) -> Result<Vec<Task>, TaskStoreError> {
    let items = document_items(saved)?;
    let mut tasks: Vec<Task> = Vec::with_capacity(items.len());
    for item in items {
        let task = parse_task(item).ok_or(TaskStoreError::InvalidDocument)?;
        if tasks
            .iter()
            .any(|seen| seen.id == task.id || seen.key == task.key)
        {
            return Err(TaskStoreError::InvalidDocument);
        }
        tasks.push(task);
    }
    Ok(tasks)
}

/// `json` with the keys of `order` first, in that order, then the rest.
fn ordered(json: Value, order: Option<&Vec<String>>) -> Value {
    let (Some(order), Value::Object(mut map)) = (order, json.clone()) else {
        return json;
    };
    let mut out = Map::new();
    for key in order {
        if let Some(value) = map.remove(key) {
            out.insert(key.clone(), value);
        }
    }
    for (key, value) in map {
        out.insert(key, value);
    }
    Value::Object(out)
}

impl<S> TaskJournal<S> {
    /// A record as the journal stores it (its stored key order kept).
    pub fn stored_json(&self, task: &Task) -> Value {
        ordered(task.to_json(), self.orders.get(&task.id))
    }
}

/// The tasks to persist: every unfinished task and the newest finished ones up to the bound.
pub(crate) fn persisted_tasks(records: &[Task]) -> Vec<Task> {
    let finished = records.iter().filter(|t| t.state.is_terminal()).count();
    let mut excess = finished.saturating_sub(MAX_PERSISTED_FINISHED_TASKS);
    records
        .iter()
        .filter(|task| {
            if excess > 0 && task.state.is_terminal() {
                excess -= 1;
                return false;
            }
            true
        })
        .cloned()
        .collect()
}

/// An unfinished task as reopening records it: its owner ended, and it is never replayed.
fn interrupted(task: Task) -> Task {
    Task {
        state: TaskState::Interrupted,
        result: Some(json!({
            "status": "interrupted",
            "error": "Owner ended; automatic replay is disabled",
            "verification": "unverified",
        })),
        ..task
    }
}

fn random_task_id() -> String {
    format!("ultron-task-{}", jsrt::random::uuid_v4())
}

/// Serialized, commit-before-publish task records. `&mut self` serializes changes the way the
/// TypeScript promise chain does.
pub struct TaskJournal<S> {
    store: S,
    records: Vec<Task>,
    /// Key order of each record as it was stored: task-store.ts rewrites a loaded record by spreading it, so its keys
    /// keep their stored order and new ones follow.
    orders: std::collections::HashMap<String, Vec<String>>,
    loaded: Option<Result<(), TaskStoreError>>,
    /// The tasks this owner recorded `interrupted` when it opened the journal, until [`TaskJournal::reopen`].
    recovered: Vec<String>,
    broken: bool,
    mint: Box<dyn FnMut() -> String + Send>,
}

impl<S: DocumentStore> TaskJournal<S> {
    pub fn new(store: S) -> Self {
        Self::with_id_source(store, Box::new(random_task_id))
    }

    /// A journal whose new task IDs come from `mint` (replay of recorded IDs).
    pub fn with_id_source(store: S, mint: Box<dyn FnMut() -> String + Send>) -> Self {
        TaskJournal {
            store,
            records: Vec::new(),
            orders: std::collections::HashMap::new(),
            loaded: None,
            recovered: Vec::new(),
            broken: false,
            mint,
        }
    }

    pub fn store(&self) -> &S {
        &self.store
    }

    fn assert_healthy(&self) -> Result<(), TaskStoreError> {
        if self.broken {
            Err(TaskStoreError::Durability)
        } else {
            Ok(())
        }
    }

    /// Reads the stored document and records every unfinished task `interrupted`, except those `keep` accepts:
    /// they stay unfinished as `running` (a subagent its new owner reattached). One write when anything changed.
    fn load(&mut self, keep: &mut dyn FnMut(&Task) -> bool) -> Result<(), TaskStoreError> {
        let Some(saved) = self.store.read().map_err(|_| TaskStoreError::ReadFailed)? else {
            return Ok(());
        };
        let parsed = parse_document(&saved)?;
        for task in saved
            .get("tasks")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let (Some(id), Some(map)) =
                (task.get("id").and_then(Value::as_str), task.as_object())
            {
                self.orders
                    .insert(id.to_owned(), map.keys().cloned().collect());
            }
        }
        let unfinished = parsed.iter().any(|t| !t.state.is_terminal());
        let mut recovered = Vec::new();
        let records: Vec<Task> = parsed
            .into_iter()
            .map(|task| recover_loaded_task(task, keep, &mut recovered))
            .collect();
        self.recovered = recovered;

        if unfinished {
            self.write(records)
        } else {
            self.records = records;
            Ok(())
        }
    }

    /// Opens the journal for a new owner: as the first use does, except that the unfinished tasks `keep` accepts
    /// stay `running` instead of `interrupted`, in the same write. On a journal this owner already opened, the tasks
    /// it recovered `interrupted` (and nothing has changed since) that `keep` accepts go back to `running`.
    pub fn reopen(
        &mut self,
        keep: &mut dyn FnMut(&Task) -> bool,
    ) -> Result<Vec<Task>, TaskStoreError> {
        self.assert_healthy()?;
        if self.loaded.is_none() {
            let outcome = self.load(keep);
            self.loaded = Some(outcome);
            self.loaded.clone().unwrap_or(Ok(()))?;
            self.assert_healthy()?;
            return Ok(self.records.clone());
        }
        self.reopen_loaded(keep)
    }

    fn reopen_loaded(
        &mut self,
        keep: &mut dyn FnMut(&Task) -> bool,
    ) -> Result<Vec<Task>, TaskStoreError> {
        self.begin()?;
        let recovered = std::mem::take(&mut self.recovered);
        let mut changed = false;
        let next: Vec<Task> = self
            .records
            .iter()
            .map(|task| restore_recovered_task(task, &recovered, keep, &mut changed))
            .collect();

        if changed {
            self.write(next)?;
        }
        Ok(self.records.clone())
    }

    /// Loads once; a failed load stays failed for this owner.
    fn ensure_loaded(&mut self) -> Result<(), TaskStoreError> {
        if self.loaded.is_none() {
            let outcome = self.load(&mut |_| false);
            self.loaded = Some(outcome);
        }
        self.loaded.clone().unwrap_or(Ok(()))
    }

    fn write(&mut self, next: Vec<Task>) -> Result<(), TaskStoreError> {
        let tasks: Vec<Value> = persisted_tasks(&next)
            .iter()
            .map(|task| ordered(task.to_json(), self.orders.get(&task.id)))
            .collect();
        if self
            .store
            .write(&json!({ "version": 1, "tasks": tasks }))
            .is_err()
        {
            self.broken = true;
            return Err(TaskStoreError::Durability);
        }
        self.records = next;
        Ok(())
    }

    fn begin(&mut self) -> Result<(), TaskStoreError> {
        self.assert_healthy()?;
        self.ensure_loaded()?;
        self.assert_healthy()
    }

    pub fn ready(&mut self) -> Result<(), TaskStoreError> {
        self.ensure_loaded()?;
        self.assert_healthy()
    }

    pub fn list(&mut self) -> Result<Vec<Task>, TaskStoreError> {
        self.begin()?;
        Ok(self.records.clone())
    }

    /// Admits a task under an idempotency key; a repeated key with the same fingerprint returns the
    /// existing task with `created == false`.
    pub fn admit(
        &mut self,
        definition: &str,
        fingerprint: &str,
        key: &str,
        parent_id: Option<&str>,
    ) -> Result<(Task, bool), TaskStoreError> {
        self.begin()?;
        if !is_definition(definition) {
            return Err(TaskStoreError::InvalidDefinition);
        }
        if !is_fingerprint(fingerprint) {
            return Err(TaskStoreError::InvalidFingerprint);
        }
        if key.is_empty() {
            return Err(TaskStoreError::InvalidKey);
        }
        if let Some(previous) = self.records.iter().find(|t| t.key == key) {
            if previous.fingerprint != fingerprint {
                return Err(TaskStoreError::KeyReused);
            }
            return Ok((previous.clone(), false));
        }
        let task = Task {
            id: (self.mint)(),
            key: key.into(),
            fingerprint: fingerprint.into(),
            definition: definition.into(),
            state: TaskState::Admitted,
            result: None,
            parent_id: parent_id.map(str::to_owned),
        };
        let mut next = self.records.clone();
        next.push(task.clone());
        self.write(next)?;
        Ok((task, true))
    }

    /// Moves a task forward. A task already terminal is returned unchanged, so a completion that
    /// races a committed cancellation observes the cancellation.
    pub fn transition(
        &mut self,
        id: &str,
        state: TaskState,
        result: Option<Value>,
    ) -> Result<Task, TaskStoreError> {
        self.begin()?;
        if id.is_empty() {
            return Err(TaskStoreError::InvalidId);
        }
        let index = self
            .records
            .iter()
            .position(|t| t.id == id)
            .ok_or(TaskStoreError::UnknownTask)?;
        let current = &self.records[index];
        if current.state.is_terminal() {
            return Ok(current.clone());
        }
        validate_transition(current.state, state, result.as_ref())?;
        let next_task = Task {
            state,
            result,
            ..current.clone()
        };
        let mut next = self.records.clone();
        next[index] = next_task.clone();
        self.write(next)?;
        Ok(next_task)
    }
}

fn recover_loaded_task(
    task: Task,
    keep: &mut dyn FnMut(&Task) -> bool,
    recovered: &mut Vec<String>,
) -> Task {
    if task.state.is_terminal() {
        return task;
    }
    if keep(&task) {
        return Task {
            state: TaskState::Running,
            ..task
        };
    }
    recovered.push(task.id.clone());
    interrupted(task)
}

fn restore_recovered_task(
    task: &Task,
    recovered: &[String],
    keep: &mut dyn FnMut(&Task) -> bool,
    changed: &mut bool,
) -> Task {
    let should_restore =
        task.state == TaskState::Interrupted && recovered.contains(&task.id) && keep(task);
    if !should_restore {
        return task.clone();
    }
    *changed = true;
    Task {
        state: TaskState::Running,
        result: None,
        ..task.clone()
    }
}

fn validate_transition(
    current: TaskState,
    state: TaskState,
    result: Option<&Value>,
) -> Result<(), TaskStoreError> {
    if state == TaskState::Running {
        if current != TaskState::Admitted || result.is_some() {
            return Err(TaskStoreError::InvalidTransition);
        }
        return Ok(());
    }
    validate_terminal_transition(current, state, result)
}

fn validate_terminal_transition(
    current: TaskState,
    state: TaskState,
    result: Option<&Value>,
) -> Result<(), TaskStoreError> {
    let can_finish = current == TaskState::Running
        || (current == TaskState::Admitted && state == TaskState::Cancelled);
    let Some(result) = result.filter(|_| can_finish && state.is_terminal()) else {
        return Err(TaskStoreError::InvalidTransition);
    };
    if !is_result(result) {
        return Err(TaskStoreError::InvalidResult);
    }
    if result.get("status").and_then(Value::as_str) != Some(state.result_status()) {
        return Err(TaskStoreError::StateResultMismatch);
    }
    Ok(())
}
