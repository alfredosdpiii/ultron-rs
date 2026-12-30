//! In-memory [`SessionStoragePort`] and [`SessionRepositoryPort`] implementation with zero filesystem
//! or `session-journal` dependencies.

use super::helpers::usage::{add_usage, empty_usage};
use super::ns::{BRANCH_TIP, ENTRY_LABEL, LANE_CONFIG, LANE_STATE, OP_RESULT, SESSION_NAME};
use super::{
    BranchScanQuery, CommitReceipt, DurableBackingMode, PortResult, SessionForkOptions, SessionLocator,
    SessionMetadata, SessionRepositoryPort, SessionStoragePort, SessionSummary, SharedSessionStorage, StoragePortError,
    StorageWriteOp, StoredListItem, StoredScalar, is_pending_assistant_write,
};
use jsrt::json::number as num;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const FORMAT_STORAGE_VERSION: i64 = 1;
const KEY_ID: &str = "id";
const KEY_PARENT_ID: &str = "parentId";
const KEY_CUSTOM_TYPE: &str = "customType";
const KEY_TYPE: &str = "type";
const KEY_SEQ: &str = "seq";
const KEY_TIMESTAMP: &str = "timestamp";
const TYPE_MESSAGE: &str = "message";
const ROLE_USER: &str = "user";
const ROLE_ASSISTANT: &str = "assistant";

enum MemoryClock {
    System,
    Deterministic {
        time: i64,
        step: i64,
        generator: jsrt::random::Uuidv7,
    },
}

impl MemoryClock {
    fn now(&mut self) -> i64 {
        match self {
            Self::System => jsrt::date::now_ms(),
            Self::Deterministic { time, step, .. } => {
                let current = *time;
                *time += *step;
                current
            }
        }
    }

    fn next_id(&mut self) -> String {
        match self {
            Self::System => jsrt::random::uuid_v7(jsrt::date::now_ms()),
            Self::Deterministic { time, step, generator } => {
                let current = *time;
                *time += *step;
                generator.generate(None, current, [0; 16])
            }
        }
    }

    fn uuidv7(&mut self, at_ms: i64) -> String {
        match self {
            Self::System => jsrt::random::uuid_v7_exact(at_ms),
            Self::Deterministic { generator, .. } => generator.generate(Some(at_ms), 0, [0; 16]),
        }
    }
}

fn physical_key(namespace: &str, key: &str) -> String {
    format!("{namespace}\u{0}{key}")
}

fn seq_of(value: &Value) -> i64 {
    value
        .get(KEY_SEQ)
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
        .unwrap_or(0)
}

fn str_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

type SharedMemoryClock = Arc<Mutex<MemoryClock>>;

struct MemoryState {
    metadata: SessionMetadata,
    durable_mode: DurableBackingMode,
    clock: SharedMemoryClock,
    entries: HashMap<String, usize>,
    entries_by_seq: Vec<Value>,
    scalars: BTreeMap<String, StoredScalar>,
    lists: HashMap<String, Vec<StoredListItem>>,
    usage: HashMap<String, Value>,
    message_count: i64,
    usage_total: Value,
    next_seq: i64,
}

impl MemoryState {
    fn new(
        id: String,
        cwd: String,
        parent_session_id: Option<String>,
        durable_mode: DurableBackingMode,
        clock: SharedMemoryClock,
    ) -> Self {
        let created_at = jsrt::sync::lock(&clock).now();
        Self::with_created_at(id, cwd, parent_session_id, durable_mode, clock, created_at)
    }

    fn with_created_at(
        id: String,
        cwd: String,
        parent_session_id: Option<String>,
        durable_mode: DurableBackingMode,
        clock: SharedMemoryClock,
        created_at: i64,
    ) -> Self {
        Self {
            metadata: SessionMetadata {
                id,
                created_at,
                storage_version: FORMAT_STORAGE_VERSION,
                cwd,
                modified_at: created_at,
                parent_session_id,
                backing_path: None,
            },
            durable_mode,
            clock,
            entries: HashMap::new(),
            entries_by_seq: Vec::new(),
            scalars: BTreeMap::new(),
            lists: HashMap::new(),
            usage: HashMap::new(),
            message_count: 0,
            usage_total: empty_usage(),
            next_seq: 1,
        }
    }

    fn stats(&self) -> Value {
        json!({
            "messageCount": num(self.message_count as f64),
            "usage": self.usage_total,
        })
    }

    fn entry(&self, id: &str) -> Option<&Value> {
        self.entries.get(id).map(|&index| &self.entries_by_seq[index])
    }

    fn branch_tip(&self, branch: &str) -> Option<Option<String>> {
        self.scalars
            .get(&physical_key(BRANCH_TIP, branch))
            .map(|stored| stored.value.as_str().map(str::to_string))
    }

    fn ancestry(&self, start: &str) -> PortResult<Vec<&Value>> {
        let mut current = self
            .entry(start)
            .ok_or_else(|| StoragePortError::NotFound(format!("Unknown branch start: {start}")))?;
        let mut path = Vec::new();
        let mut visited = HashSet::new();
        loop {
            let id = str_of(current, KEY_ID);
            if !visited.insert(id) {
                return Err(StoragePortError::Corrupt("Corrupt branch: cycle detected".into()));
            }
            path.push(current);
            let Some(parent) = current.get(KEY_PARENT_ID).and_then(Value::as_str) else {
                break;
            };
            current = self
                .entry(parent)
                .ok_or_else(|| StoragePortError::Corrupt("Corrupt branch: missing parent".into()))?;
        }
        Ok(path)
    }

    fn scan_branch(&self, query: &BranchScanQuery) -> PortResult<Vec<Value>> {
        let mut path = self.ancestry(&query.start)?;
        if query.oldest_first {
            path.reverse();
        }
        let mut stopped = Vec::new();
        for candidate in path {
            let stop = Some(str_of(candidate, KEY_ID)) == query.stop_at_id.as_deref()
                || Some(str_of(candidate, KEY_TYPE)) == query.stop_at_type.as_deref();
            stopped.push(candidate);
            if stop {
                break;
            }
        }
        Ok(stopped
            .into_iter()
            .filter(|c| Self::matches_scan_filter(c, query))
            .take(query.limit.unwrap_or(usize::MAX))
            .cloned()
            .collect())
    }

    fn matches_scan_filter(candidate: &Value, query: &BranchScanQuery) -> bool {
        let type_ok = query
            .entry_type
            .as_deref()
            .is_none_or(|t| str_of(candidate, KEY_TYPE) == t);
        let custom_ok = query
            .custom_type
            .as_deref()
            .is_none_or(|t| candidate.get(KEY_CUSTOM_TYPE).and_then(Value::as_str) == Some(t));
        let cursor_ok = query.cursor.is_none_or(|cursor| {
            if query.oldest_first {
                seq_of(candidate) > cursor
            } else {
                seq_of(candidate) < cursor
            }
        });
        type_ok && custom_ok && cursor_ok
    }

    fn validate_unique_id(&self, id: &str, seen_ids: &mut HashSet<String>) -> PortResult<()> {
        if self.entries.contains_key(id) || self.usage.contains_key(id) || seen_ids.contains(id) {
            return Err(StoragePortError::InvalidWrite(format!(
                "Duplicate entry or usage id: {id}"
            )));
        }
        seen_ids.insert(id.to_string());
        Ok(())
    }

    fn validate_entry_op(
        &self,
        entry: &Map<String, Value>,
        seen_ids: &mut HashSet<String>,
        seen_entries: &mut HashSet<String>,
    ) -> PortResult<()> {
        let id = entry.get(KEY_ID).and_then(Value::as_str).unwrap_or("");
        self.validate_unique_id(id, seen_ids)?;
        if let Some(parent) = entry.get(KEY_PARENT_ID).and_then(Value::as_str) {
            let known = self.entries.contains_key(parent) || seen_entries.contains(parent);
            if !known {
                return Err(StoragePortError::InvalidWrite(format!(
                    "Missing parent entry: {parent}"
                )));
            }
        }
        seen_entries.insert(id.to_string());
        Ok(())
    }

    fn validate_writes(&self, writes: &[StorageWriteOp]) -> PortResult<()> {
        let mut seen_ids = HashSet::new();
        let mut seen_entries = HashSet::new();
        for op in writes {
            if is_pending_assistant_write(op) {
                return Err(StoragePortError::PendingAssistantMessage);
            }
            match op {
                StorageWriteOp::InsertEntry(entry) => {
                    self.validate_entry_op(entry, &mut seen_ids, &mut seen_entries)?;
                }
                StorageWriteOp::InsertUsage(row) => {
                    let id = row.get(KEY_ID).and_then(Value::as_str).unwrap_or("");
                    self.validate_unique_id(id, &mut seen_ids)?;
                }
                StorageWriteOp::SetValue { .. }
                | StorageWriteOp::DeleteValue { .. }
                | StorageWriteOp::AppendList { .. }
                | StorageWriteOp::DeleteList { .. } => {}
            }
        }
        Ok(())
    }

    fn apply_write(&mut self, op: &StorageWriteOp, seq: i64, timestamp: i64) {
        match op {
            StorageWriteOp::InsertEntry(fields) => {
                let mut entry = fields.clone();
                entry.insert(KEY_SEQ.into(), seq.into());
                entry.insert(KEY_TIMESTAMP.into(), timestamp.into());
                let value = Value::Object(entry);
                if str_of(&value, KEY_TYPE) == TYPE_MESSAGE {
                    self.message_count += 1;
                }
                let id = str_of(&value, KEY_ID).to_string();
                self.entries.insert(id, self.entries_by_seq.len());
                self.entries_by_seq.push(value);
            }
            StorageWriteOp::InsertUsage(fields) => {
                let mut row = fields.clone();
                row.insert(KEY_SEQ.into(), seq.into());
                let value = Value::Object(row);
                self.usage_total = add_usage(&self.usage_total, &value["usage"]);
                self.usage.insert(str_of(&value, KEY_ID).to_string(), value);
            }
            StorageWriteOp::SetValue { namespace, key, value } => {
                self.scalars.insert(
                    physical_key(namespace, key),
                    StoredScalar {
                        namespace: namespace.clone(),
                        key: key.clone(),
                        value: value.clone(),
                        seq,
                    },
                );
            }
            StorageWriteOp::DeleteValue { namespace, key } => {
                self.scalars.remove(&physical_key(namespace, key));
            }
            StorageWriteOp::AppendList { namespace, key, value } => {
                self.lists
                    .entry(physical_key(namespace, key))
                    .or_default()
                    .push(StoredListItem {
                        seq,
                        value: value.clone(),
                    });
            }
            StorageWriteOp::DeleteList { namespace, key } => {
                self.lists.remove(&physical_key(namespace, key));
            }
        }
        self.next_seq = seq + 1;
    }

    fn commit(&mut self, writes: &[StorageWriteOp]) -> PortResult<CommitReceipt> {
        self.validate_writes(writes)?;
        let timestamp = jsrt::sync::lock(&self.clock).now();
        let first_seq = self.next_seq;
        if writes.is_empty() {
            return Ok(CommitReceipt {
                first_seq,
                seqs: Vec::new(),
                timestamp,
                stats: self.stats(),
            });
        }
        let mut seqs = Vec::with_capacity(writes.len());
        for (offset, op) in writes.iter().enumerate() {
            let seq = first_seq + offset as i64;
            seqs.push(seq);
            self.apply_write(op, seq, timestamp);
        }
        self.metadata.modified_at = timestamp;
        Ok(CommitReceipt {
            first_seq,
            seqs,
            timestamp,
            stats: self.stats(),
        })
    }
}

/// Pure in-memory [`SessionStoragePort`] with zero filesystem or `session-journal` I/O.
pub struct MemorySessionStorage {
    state: Mutex<MemoryState>,
    handed_over: AtomicBool,
}

fn shared_clock(clock: MemoryClock) -> SharedMemoryClock {
    Arc::new(Mutex::new(clock))
}

impl MemorySessionStorage {
    pub fn new(id: impl Into<String>, cwd: impl Into<String>) -> Self {
        Self::with_clock(id, cwd, shared_clock(MemoryClock::System))
    }

    pub fn with_deterministic_clock(
        id: impl Into<String>,
        cwd: impl Into<String>,
        start_ms: i64,
        step_ms: i64,
    ) -> Self {
        Self::with_clock(
            id,
            cwd,
            shared_clock(MemoryClock::Deterministic {
                time: start_ms,
                step: step_ms,
                generator: jsrt::random::Uuidv7::new(),
            }),
        )
    }

    fn with_clock(id: impl Into<String>, cwd: impl Into<String>, clock: SharedMemoryClock) -> Self {
        Self {
            state: Mutex::new(MemoryState::new(
                id.into(),
                cwd.into(),
                None,
                DurableBackingMode::EmbeddedInSessionList,
                clock,
            )),
            handed_over: AtomicBool::new(false),
        }
    }

    pub fn with_durable_mode(self, mode: DurableBackingMode) -> Self {
        jsrt::sync::lock(&self.state).durable_mode = mode;
        self
    }

    fn summary(&self) -> SessionSummary {
        let state = jsrt::sync::lock(&self.state);
        let name = state
            .scalars
            .get(&physical_key(SESSION_NAME, ""))
            .and_then(|s| s.value.as_str().map(str::to_string));
        let mut first_message: Option<String> = None;
        let mut texts = Vec::new();
        for entry in &state.entries_by_seq {
            if str_of(entry, KEY_TYPE) != TYPE_MESSAGE {
                continue;
            }
            let message = &entry["message"];
            let role = str_of(message, "role");
            if role != ROLE_USER && role != ROLE_ASSISTANT {
                continue;
            }
            let text = protocol::pi_message::text(message);
            if text.is_empty() {
                continue;
            }
            if role == ROLE_USER && first_message.is_none() {
                first_message = Some(text.clone());
            }
            texts.push(text);
        }
        SessionSummary {
            metadata: state.metadata.clone(),
            name,
            message_count: state.message_count.max(0) as usize,
            first_message,
            all_messages_text: texts.join(" "),
        }
    }
}

impl SessionStoragePort for MemorySessionStorage {
    fn metadata(&self) -> SessionMetadata {
        jsrt::sync::lock(&self.state).metadata.clone()
    }

    fn durable_backing_mode(&self) -> DurableBackingMode {
        jsrt::sync::lock(&self.state).durable_mode
    }

    fn now_ms(&self) -> i64 {
        let clock = jsrt::sync::lock(&self.state).clock.clone();
        jsrt::sync::lock(&clock).now()
    }

    fn next_id(&self) -> String {
        let clock = jsrt::sync::lock(&self.state).clock.clone();
        jsrt::sync::lock(&clock).next_id()
    }

    fn uuidv7(&self, at_ms: i64) -> String {
        let clock = jsrt::sync::lock(&self.state).clock.clone();
        jsrt::sync::lock(&clock).uuidv7(at_ms)
    }

    fn commit(&self, writes: &[StorageWriteOp]) -> PortResult<CommitReceipt> {
        if self.is_handed_over() {
            return Err(StoragePortError::Closed);
        }
        let mut state = jsrt::sync::lock(&self.state);
        if self.is_handed_over() {
            return Err(StoragePortError::Closed);
        }
        state.commit(writes)
    }

    fn append_branch_entry(
        &self,
        branch: &str,
        fields: Map<String, Value>,
        extra_writes: &[StorageWriteOp],
    ) -> PortResult<(String, CommitReceipt)> {
        if self.is_handed_over() {
            return Err(StoragePortError::Closed);
        }
        let mut state = jsrt::sync::lock(&self.state);
        if self.is_handed_over() {
            return Err(StoragePortError::Closed);
        }
        let tip = state
            .branch_tip(branch)
            .ok_or_else(|| StoragePortError::UnknownBranch(branch.to_string()))?;
        let id = jsrt::sync::lock(&state.clock).next_id();
        let mut all = Vec::with_capacity(extra_writes.len() + 2);
        all.push(StorageWriteOp::entry(&id, tip.as_deref(), fields));
        all.push(StorageWriteOp::set_value(BRANCH_TIP, branch, Value::String(id.clone())));
        all.extend_from_slice(extra_writes);
        let receipt = state.commit(&all)?;
        Ok((id, receipt))
    }

    fn entry(&self, id: &str) -> PortResult<Option<Value>> {
        Ok(jsrt::sync::lock(&self.state).entry(id).cloned())
    }

    fn entries(&self) -> PortResult<Vec<Value>> {
        Ok(jsrt::sync::lock(&self.state).entries_by_seq.clone())
    }

    fn entry_count(&self) -> PortResult<usize> {
        Ok(jsrt::sync::lock(&self.state).entries_by_seq.len())
    }

    fn branch_tip(&self, branch: &str) -> PortResult<Option<Option<String>>> {
        Ok(jsrt::sync::lock(&self.state).branch_tip(branch))
    }

    fn branch_entries(&self, branch: &str) -> PortResult<Vec<Value>> {
        let state = jsrt::sync::lock(&self.state);
        let tip = state.branch_tip(branch).flatten();
        match tip {
            None => Ok(Vec::new()),
            Some(start) => state.scan_branch(&BranchScanQuery {
                start,
                oldest_first: true,
                ..Default::default()
            }),
        }
    }

    fn branch_path(&self, tip: Option<&str>) -> PortResult<Vec<Value>> {
        let state = jsrt::sync::lock(&self.state);
        match tip {
            None => Ok(Vec::new()),
            Some(start) => state.scan_branch(&BranchScanQuery {
                start: start.to_string(),
                oldest_first: true,
                ..Default::default()
            }),
        }
    }

    fn scan_branch(&self, query: &BranchScanQuery) -> PortResult<Vec<Value>> {
        jsrt::sync::lock(&self.state).scan_branch(query)
    }

    fn value(&self, namespace: &str, key: &str) -> PortResult<Option<Value>> {
        Ok(jsrt::sync::lock(&self.state)
            .scalars
            .get(&physical_key(namespace, key))
            .map(|stored| stored.value.clone()))
    }

    fn scan_values(&self, namespace: &str, prefix: &str) -> PortResult<Vec<StoredScalar>> {
        let state = jsrt::sync::lock(&self.state);
        let mut found: Vec<StoredScalar> = state
            .scalars
            .values()
            .filter(|v| v.namespace == namespace && v.key.starts_with(prefix))
            .cloned()
            .collect();
        found.sort_by(|l, r| l.key.cmp(&r.key));
        Ok(found)
    }

    fn read_list(&self, namespace: &str, key: &str, limit: Option<usize>) -> PortResult<Vec<StoredListItem>> {
        let state = jsrt::sync::lock(&self.state);
        let Some(items) = state.lists.get(&physical_key(namespace, key)) else {
            return Ok(Vec::new());
        };
        let count = limit.map_or(items.len(), |n| n.min(items.len()));
        Ok(items[..count].to_vec())
    }

    fn usage_rows(&self) -> PortResult<Vec<Value>> {
        let state = jsrt::sync::lock(&self.state);
        let mut rows: Vec<Value> = state.usage.values().cloned().collect();
        rows.sort_by_key(seq_of);
        Ok(rows)
    }

    fn stats(&self) -> PortResult<Value> {
        Ok(jsrt::sync::lock(&self.state).stats())
    }

    fn hand_over(&self) {
        self.handed_over.store(true, Ordering::SeqCst);
    }

    fn is_handed_over(&self) -> bool {
        self.handed_over.load(Ordering::SeqCst)
    }
}

enum ForkSelection {
    Tree,
    Branch {
        branch: String,
        dest_tip: Option<String>,
        entry_ids: HashSet<String>,
    },
}

fn resolve_fork_selection(src: &MemoryState, options: &SessionForkOptions) -> PortResult<ForkSelection> {
    let SessionForkOptions::Branch {
        branch,
        entry_id,
        any_tree_entry,
        before,
    } = options
    else {
        return Ok(ForkSelection::Tree);
    };
    let tip = src
        .branch_tip(branch)
        .ok_or_else(|| StoragePortError::UnknownBranch(branch.clone()))?;
    let requested = entry_id.clone().or_else(|| tip.clone());
    let start = match (*any_tree_entry, requested.as_deref()) {
        (true, Some(req)) if src.entry(req).is_none() => {
            return Err(StoragePortError::NotFound(format!("Unknown fork entry {req}")));
        }
        (true, _) => requested.clone(),
        (false, _) => tip,
    };
    let (entry_ids, dest_tip) = walk_fork_ancestors(src, start, requested.as_deref(), *before, branch)?;
    let configured = src.scalars.contains_key(&physical_key(LANE_CONFIG, branch))
        && src.scalars.contains_key(&physical_key(LANE_STATE, branch));
    if !configured {
        return Err(StoragePortError::InvalidWrite(format!(
            "Source branch {} is not a configured AgentLane",
            serde_json::to_string(branch).unwrap_or_default()
        )));
    }
    Ok(ForkSelection::Branch {
        branch: branch.clone(),
        dest_tip,
        entry_ids,
    })
}

fn walk_fork_ancestors(
    src: &MemoryState,
    start: Option<String>,
    requested: Option<&str>,
    before: bool,
    branch: &str,
) -> PortResult<(HashSet<String>, Option<String>)> {
    let mut chain: Vec<(String, Option<String>)> = Vec::new();
    let mut cursor = start;
    while let Some(id) = cursor {
        let entry = src
            .entry(&id)
            .ok_or_else(|| StoragePortError::Corrupt(format!("Corrupt source branch: missing parent {id}")))?;
        let parent = entry.get(KEY_PARENT_ID).and_then(Value::as_str).map(str::to_string);
        chain.push((id, parent.clone()));
        cursor = parent;
    }
    let Some(target) = requested else {
        return Ok((chain.into_iter().map(|(id, _)| id).collect(), None));
    };
    let pos = chain
        .iter()
        .position(|(id, _)| id == target)
        .ok_or_else(|| StoragePortError::NotFound(format!("Fork entry {target} is not on source branch {branch}")))?;
    let (skip, dest_tip) = if before {
        (pos + 1, chain[pos].1.clone())
    } else {
        (pos, Some(chain[pos].0.clone()))
    };
    let ids = chain.into_iter().skip(skip).map(|(id, _)| id).collect();
    Ok((ids, dest_tip))
}

fn copy_fork_state(src: &MemoryState, dest: &mut MemoryState, selection: &ForkSelection) {
    let selected = match selection {
        ForkSelection::Tree => None,
        ForkSelection::Branch { entry_ids, .. } => Some(entry_ids),
    };
    for entry in &src.entries_by_seq {
        let id = str_of(entry, KEY_ID);
        if selected.is_some_and(|ids| !ids.contains(id)) {
            continue;
        }
        if str_of(entry, KEY_TYPE) == TYPE_MESSAGE {
            dest.message_count += 1;
        }
        dest.entries.insert(id.to_string(), dest.entries_by_seq.len());
        dest.entries_by_seq.push(entry.clone());
    }
    for scalar in src.scalars.values() {
        if let Some(projected) = project_fork_scalar(scalar, selection, &dest.entries) {
            dest.scalars
                .insert(physical_key(&projected.namespace, &projected.key), projected);
        }
    }
    for (phys, items) in &src.lists {
        let (ns, key) = phys.split_once('\u{0}').unwrap_or((phys.as_str(), ""));
        if fork_keeps_namespace_key(ns, key, selection, &dest.entries) {
            dest.lists.insert(phys.clone(), items.clone());
        }
    }
    dest.next_seq = src.next_seq;
}

fn fork_keeps_namespace_key(
    ns: &str,
    key: &str,
    selection: &ForkSelection,
    copied_entries: &HashMap<String, usize>,
) -> bool {
    if ns == OP_RESULT || ns.starts_with("ultron.op.") || ns.starts_with("ultron.pending.") {
        return false;
    }
    match ns {
        SESSION_NAME => true,
        ENTRY_LABEL => copied_entries.contains_key(key),
        BRANCH_TIP | LANE_CONFIG | LANE_STATE => match selection {
            ForkSelection::Tree => true,
            ForkSelection::Branch { branch, .. } => key == branch,
        },
        _ => matches!(selection, ForkSelection::Tree),
    }
}

fn project_fork_scalar(
    scalar: &StoredScalar,
    selection: &ForkSelection,
    copied_entries: &HashMap<String, usize>,
) -> Option<StoredScalar> {
    let ns = scalar.namespace.as_str();
    if !fork_keeps_namespace_key(ns, &scalar.key, selection, copied_entries) {
        return None;
    }
    let mut copied = scalar.clone();
    if let ForkSelection::Branch { dest_tip, .. } = selection
        && ns == BRANCH_TIP
    {
        copied.value = dest_tip.clone().map_or(Value::Null, Value::from);
    }
    if ns == LANE_STATE {
        copied.value = json!({"currentOperationId": null, "lastOperationId": null, "inbox": []});
    }
    Some(copied)
}

/// Pure in-memory [`SessionRepositoryPort`] managing [`MemorySessionStorage`] instances.
pub struct MemorySessionRepository {
    sessions: Mutex<HashMap<String, Arc<MemorySessionStorage>>>,
    clock: SharedMemoryClock,
}

impl Default for MemorySessionRepository {
    fn default() -> Self {
        Self::new()
    }
}

impl MemorySessionRepository {
    pub fn new() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            clock: shared_clock(MemoryClock::System),
        }
    }

    pub fn with_deterministic_clock(start_ms: i64, step_ms: i64) -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            clock: shared_clock(MemoryClock::Deterministic {
                time: start_ms,
                step: step_ms,
                generator: jsrt::random::Uuidv7::new(),
            }),
        }
    }

    pub fn insert(&self, storage: Arc<MemorySessionStorage>) {
        let id = storage.metadata().id;
        jsrt::sync::lock(&self.sessions).insert(id, storage);
    }

    fn resolve(&self, locator: &SessionLocator) -> PortResult<Arc<MemorySessionStorage>> {
        let id = match locator {
            SessionLocator::ById(id) => id.as_str(),
            SessionLocator::ByMetadata(meta) => meta.id.as_str(),
            SessionLocator::ByBackingPath(path) => path.as_str(),
        };
        jsrt::sync::lock(&self.sessions)
            .get(id)
            .cloned()
            .ok_or_else(|| StoragePortError::NotFound(format!("Session not found: {id}")))
    }

    fn alloc_timestamp_and_id(&self, explicit: Option<&str>) -> (i64, String) {
        let mut clock = jsrt::sync::lock(&self.clock);
        let created_at = clock.now();
        let id = explicit.map_or_else(|| clock.uuidv7(created_at), str::to_string);
        (created_at, id)
    }
}

impl SessionRepositoryPort for MemorySessionRepository {
    fn create(&self, cwd: &str, id: Option<&str>, parent_session_id: Option<&str>) -> PortResult<SharedSessionStorage> {
        let (created_at, session_id) = self.alloc_timestamp_and_id(id);
        let mut sessions = jsrt::sync::lock(&self.sessions);
        if sessions.contains_key(&session_id) {
            return Err(StoragePortError::InvalidWrite(format!(
                "Session already exists: {session_id}"
            )));
        }
        let storage = Arc::new(MemorySessionStorage {
            state: Mutex::new(MemoryState::with_created_at(
                session_id.clone(),
                cwd.to_string(),
                parent_session_id.map(str::to_string),
                DurableBackingMode::EmbeddedInSessionList,
                self.clock.clone(),
                created_at,
            )),
            handed_over: AtomicBool::new(false),
        });
        sessions.insert(session_id, storage.clone());
        Ok(storage)
    }

    fn open(&self, locator: &SessionLocator) -> PortResult<SharedSessionStorage> {
        Ok(self.resolve(locator)?)
    }

    fn list(&self, cwd: Option<&str>) -> PortResult<Vec<SessionSummary>> {
        let sessions: Vec<Arc<MemorySessionStorage>> = jsrt::sync::lock(&self.sessions).values().cloned().collect();
        let mut listed: Vec<SessionSummary> = sessions
            .into_iter()
            .map(|storage| storage.summary())
            .filter(|summary| cwd.is_none_or(|wanted| summary.metadata.cwd == wanted))
            .collect();
        listed.sort_by(|l, r| {
            r.metadata
                .modified_at
                .cmp(&l.metadata.modified_at)
                .then_with(|| r.metadata.created_at.cmp(&l.metadata.created_at))
                .then_with(|| l.metadata.id.cmp(&r.metadata.id))
        });
        Ok(listed)
    }

    fn find(&self, id: &str) -> PortResult<Option<SessionMetadata>> {
        Ok(jsrt::sync::lock(&self.sessions)
            .get(id)
            .map(|storage| storage.metadata()))
    }

    fn fork(
        &self,
        source: &SessionLocator,
        options: &SessionForkOptions,
        new_id: Option<&str>,
    ) -> PortResult<SharedSessionStorage> {
        let src = self.resolve(source)?;
        let (created_at, fork_id) = self.alloc_timestamp_and_id(new_id);
        let src_state = jsrt::sync::lock(&src.state);
        let selection = resolve_fork_selection(&src_state, options)?;
        let mut dest = MemoryState::with_created_at(
            fork_id.clone(),
            src_state.metadata.cwd.clone(),
            Some(src_state.metadata.id.clone()),
            src_state.durable_mode,
            self.clock.clone(),
            created_at,
        );
        copy_fork_state(&src_state, &mut dest, &selection);
        drop(src_state);
        let forked = Arc::new(MemorySessionStorage {
            state: Mutex::new(dest),
            handed_over: AtomicBool::new(false),
        });
        let mut sessions = jsrt::sync::lock(&self.sessions);
        if sessions.contains_key(&fork_id) {
            return Err(StoragePortError::InvalidWrite(format!(
                "Session already exists: {fork_id}"
            )));
        }
        sessions.insert(fork_id, forked.clone());
        Ok(forked)
    }

    fn delete(&self, locator: &SessionLocator) -> PortResult<()> {
        let target = self.resolve(locator)?;
        let id = target.metadata().id;
        jsrt::sync::lock(&self.sessions).remove(&id);
        Ok(())
    }
}
