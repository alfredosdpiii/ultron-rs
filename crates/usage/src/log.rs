//! A native session file read for the session report without opening the session
//! (`ultron/session-log.ts`): a digest of each entry (who wrote it and what it used, never its
//! text), the latest values of the namespaces the report reads, and every operation's lane and
//! result.

use crate::stats::{cell_apis, classify_nudge};
use ai_types::OrderedMap;
use session_journal::catalog::HeaderLine;
use session_journal::ns;
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use ultron_json::{JsonMap, JsonValue};

const PREFIX_SCAN_BYTES: usize = 160;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LogUsage {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    pub total_tokens: f64,
    /// Provider-reported cost; None when the response carried none.
    pub cost: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LogToolCall {
    pub name: String,
    /// For an `rlm` cell: the REPL APIs its code names.
    pub apis: Option<Vec<&'static str>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    User,
    Assistant,
    ToolResult,
    Custom,
    Compaction,
    BranchSummary,
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LogEntry {
    pub id: String,
    pub parent_id: Option<String>,
    pub timestamp: f64,
    pub kind: EntryKind,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub usage: Option<LogUsage>,
    pub tool_calls: Vec<LogToolCall>,
    pub tool_name: Option<String>,
    pub is_error: bool,
    pub redactions: f64,
    pub nudge: Option<&'static str>,
    /// An automatic memory recall (an `ultron.memory` custom message).
    pub recall: Option<Recall>,
}

/// What one automatic recall put in front of the model (`auto_memory::recall_message`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Recall {
    pub memories: usize,
    pub brief: bool,
    pub stale: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LogUsageRow {
    pub usage: LogUsage,
    pub entry_id: Option<String>,
    pub adjustment: bool,
}

/// One model response of a durable runtime conversation other than the root's (an `rlm.spawn`
/// child, a typed agent, another root conversation): its `ultron.assistant` entry in the session's
/// durable records (`ultron.module/durable`). The root conversation's responses are transcript
/// entries already, so they are not listed.
#[derive(Clone, Debug, PartialEq)]
pub struct DurableResponse {
    /// The lane the conversation runs: its owning child task's name (`ultron.rlm-child.<task>`);
    /// none for another root conversation.
    pub lane: Option<String>,
    /// Whether a task (a subagent) owns the conversation.
    pub owned: bool,
    /// `provider/model` of the response.
    pub model: String,
    pub usage: LogUsage,
}

/// What the durable records say, gathered while reading (resolved into [`DurableResponse`]s at the
/// end).
#[derive(Default)]
struct DurableDigest {
    /// Conversation id -> its owning task id (none for a root conversation).
    owners: HashMap<u64, Option<u64>>,
    /// Task id -> its `input.name` (a child task's lane).
    task_names: HashMap<u64, String>,
    /// (conversation, `provider/model`, usage), in commit order.
    responses: Vec<(u64, String, LogUsage)>,
}

/// A durable commit line:
/// `{"kind":"list","op":"append","seq":N,"namespace":"ultron.module","key":"durable",...}`.
static DURABLE_MARK: LazyLock<String> = LazyLock::new(|| {
    let namespace = ns::MODULE;
    let key = ns::DURABLE_KEY;
    format!("\"namespace\":\"{namespace}\",\"key\":\"{key}\"")
});

static USAGE_MARK: LazyLock<String> =
    LazyLock::new(|| format!(r#""namespace":"{}""#, ns::USAGE));

/// Whether a list-append line is a durable commit: its namespace and key come within its first
/// bytes (as `state::commit_write` orders a list append's fields).
fn is_durable_commit(line: &str) -> bool {
    let head = &line.as_bytes()[..line.len().min(PREFIX_SCAN_BYTES)];
    head.windows(DURABLE_MARK.len())
        .any(|window| window == DURABLE_MARK.as_bytes())
}

fn is_usage_list(line: &str) -> bool {
    let head = &line.as_bytes()[..line.len().min(PREFIX_SCAN_BYTES)];
    head.windows(USAGE_MARK.len())
        .any(|window| window == USAGE_MARK.as_bytes())
}

impl DurableDigest {
    /// One durable commit (`{seq, writes}`).
    fn commit(&mut self, record: &JsonValue) {
        let writes = record
            .get("writes")
            .and_then(JsonValue::as_array)
            .into_iter()
            .flatten();

        for write in writes {
            let Some(value) = write.get("value") else {
                continue;
            };
            match write.get("type").and_then(JsonValue::as_str) {
                Some("conversation") => self.record_conversation(value),
                Some("task") => self.record_task(value),
                Some("entry") => self.record_entry(value),
                _ => {}
            }
        }
    }

    fn record_conversation(&mut self, value: &JsonValue) {
        let Some(id) = value.get("id").and_then(JsonValue::as_u64) else {
            return;
        };
        let owner_task = value
            .get("owner")
            .and_then(|owner| owner.get("taskId"))
            .and_then(JsonValue::as_u64);
        self.owners.insert(id, owner_task);
    }

    fn record_task(&mut self, value: &JsonValue) {
        let id = value.get("id").and_then(JsonValue::as_u64);
        let name = value
            .get("input")
            .and_then(|input| input.get("name"))
            .and_then(JsonValue::as_str);
        if let (Some(id), Some(name)) = (id, name) {
            self.task_names.entry(id).or_insert_with(|| name.to_string());
        }
    }

    fn record_entry(&mut self, value: &JsonValue) {
        if value.get("kind").and_then(JsonValue::as_str) != Some(harness::chat::entries::ASSISTANT)
        {
            return;
        }
        let Some(conversation) = value.get("conversationId").and_then(JsonValue::as_u64) else {
            return;
        };
        if conversation == durable::ROOT_CONVERSATION_ID.0 {
            return;
        }
        let Some(message) = value.get("model").and_then(|models| models.get_index(0)) else {
            return;
        };

        let Some(usage) = log_usage(message.get("usage")) else {
            return;
        };

        let provider = message
            .get("provider")
            .and_then(JsonValue::as_str)
            .unwrap_or("unknown");
        let model_id = message
            .get("model")
            .and_then(JsonValue::as_str)
            .unwrap_or("unknown");
        self.responses
            .push((conversation, format!("{provider}/{model_id}"), usage));
    }

    fn resolve(self) -> Vec<DurableResponse> {
        self.responses
            .into_iter()
            .map(|(conversation, model, usage)| {
                let owner = self.owners.get(&conversation).copied().flatten();
                DurableResponse {
                    lane: owner.and_then(|task| self.task_names.get(&task).cloned()),
                    owned: owner.is_some(),
                    model,
                    usage,
                }
            })
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LogOperation {
    pub id: String,
    pub lane: String,
    pub kind: String,
    pub started_at: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LogResult {
    pub operation_id: String,
    pub kind: String,
    pub status: String,
    pub from_tip_id: Option<String>,
    pub tip_id: Option<String>,
    pub started_at: f64,
    pub ended_at: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Header {
    pub id: String,
    pub cwd: String,
    pub created_at: f64,
    pub parent_session_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionLog {
    pub path: PathBuf,
    pub header: Header,
    pub modified_at: f64,
    pub bytes: u64,
    pub entries: Vec<LogEntry>,
    pub usage_rows: Vec<LogUsageRow>,
    /// Latest value by `namespace/key`, for the namespaces in [`KEPT_NAMESPACES`].
    pub values: OrderedMap<String, JsonValue>,
    /// The usage ledger's call records by root (`session_journal::ledger`).
    pub usage_calls: OrderedMap<String, Vec<JsonValue>>,
    pub operations: OrderedMap<String, LogOperation>,
    pub results: Vec<LogResult>,
    /// Responses of the durable runtime's non-root conversations (sub-agents), from its records.
    pub durable_responses: Vec<DurableResponse>,
    pub unreadable_lines: u64,
}

/// A read failure: `Session` for a file that is not a native session (`SessionLogError`), `Io`
/// otherwise.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogError {
    Session(String),
    Io(String),
}

impl LogError {
    pub fn message(&self) -> &str {
        match self {
            LogError::Session(msg) | LogError::Io(msg) => msg,
        }
    }
}

const KEPT_NAMESPACES: [&str; 9] = [
    ns::SESSION_NAME,
    ns::LANE_CONFIG,
    ns::BRANCH_TIP,
    ns::TASKS,
    ns::USAGE,
    ns::RLM_FRAMES,
    ns::MEMORY_STATE,
    ns::MODULE,
    "ultron.claude-code.lanes",
];

pub fn record(value: Option<&JsonValue>) -> Option<&JsonMap> {
    value.and_then(JsonValue::as_object)
}

fn amount(value: Option<&JsonValue>) -> f64 {
    match value.and_then(JsonValue::as_f64) {
        Some(num) if num.is_finite() && num > 0.0 => num,
        _ => 0.0,
    }
}

pub fn log_usage(value: Option<&JsonValue>) -> Option<LogUsage> {
    let usage = record(value)?;
    let cost = record(usage.get("cost"))
        .and_then(|cost_obj| cost_obj.get("total"))
        .and_then(JsonValue::as_f64);
    let input = amount(usage.get("input"));
    let output = amount(usage.get("output"));
    let cache_read = amount(usage.get("cacheRead"));
    let cache_write = amount(usage.get("cacheWrite"));
    let total = amount(usage.get("totalTokens"));

    Some(LogUsage {
        input,
        output,
        cache_read,
        cache_write,
        total_tokens: if total != 0.0 {
            total
        } else {
            input + output + cache_read + cache_write
        },
        cost: cost.filter(|val| val.is_finite() && *val >= 0.0),
    })
}

fn text_of(content: Option<&JsonValue>) -> String {
    match content {
        Some(JsonValue::String(text)) => text.clone(),
        Some(JsonValue::Array(parts)) => parts
            .iter()
            .filter_map(JsonValue::as_object)
            .filter(|part| part.get("type").and_then(JsonValue::as_str) == Some("text"))
            .filter_map(|part| part.get("text").and_then(JsonValue::as_str))
            .collect(),
        _ => String::new(),
    }
}

fn timestamp_of(value: Option<&JsonValue>) -> f64 {
    value
        .and_then(JsonValue::as_f64)
        .filter(|num| num.is_finite())
        .unwrap_or(0.0)
}

fn string_of(value: Option<&JsonValue>) -> Option<String> {
    value.and_then(JsonValue::as_str).map(str::to_string)
}

fn non_message_entry_kind(kind: Option<&str>) -> Option<EntryKind> {
    match kind? {
        "compaction" => Some(EntryKind::Compaction),
        "branch_summary" => Some(EntryKind::BranchSummary),
        "custom" => Some(EntryKind::Custom),
        _ => None,
    }
}

fn extract_tool_calls(message: &JsonMap) -> Vec<LogToolCall> {
    let mut calls = Vec::new();
    let parts = message
        .get("content")
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten();

    for part in parts {
        let Some(item) = part.as_object() else {
            continue;
        };
        if item.get("type").and_then(JsonValue::as_str) != Some("toolCall") {
            continue;
        }
        let Some(name) = item.get("name").and_then(JsonValue::as_str) else {
            continue;
        };
        let code = record(item.get("arguments"))
            .and_then(|args| args.get("code"))
            .and_then(JsonValue::as_str);
        calls.push(LogToolCall {
            name: name.to_string(),
            apis: code.filter(|_| name == "rlm").map(cell_apis),
        });
    }

    calls
}

fn digest_custom_message(entry: &mut LogEntry, message: &JsonMap) {
    entry.kind = EntryKind::Custom;
    if message.get("customType").and_then(JsonValue::as_str)
        != Some(protocol::custom_types::RECALLED_MEMORY)
    {
        return;
    }

    let details = record(message.get("details"));
    let field = |key: &str| details.and_then(|obj| obj.get(key));
    entry.recall = Some(Recall {
        memories: field("ids").and_then(JsonValue::as_array).map_or(0, Vec::len),
        brief: field("digest").is_some_and(|val| !val.is_null()),
        stale: field("stale").and_then(JsonValue::as_u64).unwrap_or(0) as usize,
    });
}

fn digest_message(entry: &mut LogEntry, message: &JsonMap) {
    match message.get("role").and_then(JsonValue::as_str) {
        Some("assistant") => {
            entry.kind = EntryKind::Assistant;
            entry.provider = string_of(message.get("provider"));
            entry.model = string_of(message.get("model"));
            entry.usage = log_usage(message.get("usage"));
            entry.tool_calls = extract_tool_calls(message);
        }
        Some("toolResult") => {
            entry.kind = EntryKind::ToolResult;
            entry.tool_name = string_of(message.get("toolName"));
            entry.is_error = message.get("isError") == Some(&JsonValue::Bool(true));
            entry.redactions =
                text_of(message.get("content")).matches("[REDACTED:").count() as f64;
        }
        Some("user") => {
            entry.kind = EntryKind::User;
            entry.nudge = classify_nudge(&text_of(message.get("content")));
        }
        Some("custom") => digest_custom_message(entry, message),
        _ => {}
    }
}

fn digest_entry(write: &JsonMap) -> Option<LogEntry> {
    let id = write.get("id")?.as_str()?.to_string();
    let mut entry = LogEntry {
        id,
        parent_id: string_of(write.get("parentId")),
        timestamp: timestamp_of(write.get("timestamp")),
        kind: EntryKind::Other,
        provider: None,
        model: None,
        usage: None,
        tool_calls: Vec::new(),
        tool_name: None,
        is_error: false,
        redactions: 0.0,
        nudge: None,
        recall: None,
    };

    let kind = write.get("type").and_then(JsonValue::as_str);
    if let Some(entry_kind) = non_message_entry_kind(kind) {
        entry.kind = entry_kind;
        entry.usage = log_usage(write.get("usage"));
        return Some(entry);
    }
    if let Some(message) = record(write.get("message")).filter(|_| kind == Some("message")) {
        digest_message(&mut entry, message);
    }
    Some(entry)
}

fn parse_header(line: &str, path: &Path) -> Result<Header, LogError> {
    let shown = path.display();
    let not_native = || LogError::Session(format!("{shown} is not a native Ultron session file"));

    let header = match HeaderLine::parse(line) {
        HeaderLine::NotJson => {
            return Err(LogError::Session(format!(
                "{shown} is not a session file (its first line is not JSON)"
            )));
        }
        HeaderLine::Pi(parsed) if parsed.contains_key("version") => {
            return Err(LogError::Session(format!(
                "{shown} is a Pi-format session (version {}); only native Ultron sessions are reported",
                jsrt::value::string(parsed.get("version"))
            )));
        }
        HeaderLine::Native(parsed) => parsed,
        HeaderLine::Pi(_) | HeaderLine::Other => return Err(not_native()),
    };

    let (Some(id), Some(cwd)) = (
        header.get("id").and_then(JsonValue::as_str),
        header.get("cwd").and_then(JsonValue::as_str),
    ) else {
        return Err(not_native());
    };

    Ok(Header {
        id: id.to_string(),
        cwd: cwd.to_string(),
        created_at: timestamp_of(header.get("createdAt")),
        parent_session_id: string_of(header.get("parentSessionId")),
    })
}

/// Lines as `readline` yields them: split on `\n` (a `\r` before it dropped), the last one even
/// without a newline.
fn for_each_line(
    path: &Path,
    mut each: impl FnMut(&str) -> Result<bool, LogError>,
) -> Result<(), LogError> {
    let file = std::fs::File::open(path)
        .map_err(|err| LogError::Io(jsrt::fs::error_message(&err, "open", path)))?;
    let mut reader = BufReader::new(file);
    let mut buffer = Vec::new();

    loop {
        buffer.clear();
        let read = reader
            .read_until(b'\n', &mut buffer)
            .map_err(|err| LogError::Io(err.to_string()))?;
        if read == 0 {
            return Ok(());
        }
        if buffer.last() == Some(&b'\n') {
            buffer.pop();
            if buffer.last() == Some(&b'\r') {
                buffer.pop();
            }
        }
        if !each(&String::from_utf8_lossy(&buffer))? {
            return Ok(());
        }
    }
}

/// Read only a session file's header (its first line).
pub fn read_session_header(path: &Path) -> Result<Header, LogError> {
    let mut header = None;
    for_each_line(path, |line| {
        header = Some(parse_header(line, path)?);
        Ok(false)
    })?;
    header.ok_or_else(|| LogError::Session(format!("{} is empty", path.display())))
}

/// File modification time in milliseconds (`Math.round(stat.mtimeMs)`) and size.
pub fn file_times(path: &Path) -> Result<(f64, u64), LogError> {
    let meta = std::fs::metadata(path)
        .map_err(|err| LogError::Io(jsrt::fs::error_message(&err, "stat", path)))?;
    Ok((
        meta.modified().map_or(0.0, jsrt::date::mtime_ms).round(),
        meta.len(),
    ))
}

/// Read a native session file. Fails with [`LogError::Session`] for a file that is not one.
pub fn read_session_log(path: &Path) -> Result<SessionLog, LogError> {
    let (modified_at, bytes) = file_times(path)?;
    let header = read_session_header(path)?;
    let mut log = SessionLog {
        path: path.to_path_buf(),
        header,
        modified_at,
        bytes,
        entries: Vec::new(),
        usage_rows: Vec::new(),
        values: OrderedMap::new(),
        operations: OrderedMap::new(),
        results: Vec::new(),
        durable_responses: Vec::new(),
        usage_calls: OrderedMap::new(),
        unreadable_lines: 0,
    };

    let mut durable = DurableDigest::default();
    let skip = |line: &str| {
        line.starts_with(r#"{"kind":"list""#) && !is_durable_commit(line) && !is_usage_list(line)
    };
    session_journal::catalog::scan_writes(path, skip, |writes| {
        let Some(writes) = writes else {
            log.unreadable_lines += 1;
            return;
        };
        for write in writes.iter().filter_map(JsonValue::as_object) {
            apply(&mut log, &mut durable, write);
        }
    })
    .map_err(|err| LogError::Io(jsrt::fs::error_message(&err, "open", path)))?;

    log.durable_responses = durable.resolve();
    Ok(log)
}

fn apply_usage_call_write(
    log: &mut SessionLog,
    root: &str,
    op: Option<&str>,
    value: Option<&JsonValue>,
) {
    let root_key = root.to_string();
    let (Some("append"), Some(call)) = (op, value) else {
        log.usage_calls.shift_remove(&root_key);
        return;
    };

    if let Some(calls) = log.usage_calls.get_mut(&root_key) {
        calls.push(call.clone());
    } else {
        log.usage_calls.insert(root_key, vec![call.clone()]);
    }
}

fn apply_list_write(log: &mut SessionLog, durable: &mut DurableDigest, write: &JsonMap) {
    let namespace = write.get("namespace").and_then(JsonValue::as_str);
    let key = write.get("key").and_then(JsonValue::as_str);
    let op = write.get("op").and_then(JsonValue::as_str);

    if namespace == Some(ns::USAGE)
        && let Some(root) =
            key.and_then(|val| val.strip_prefix(session_journal::ledger::CALLS_PREFIX))
    {
        apply_usage_call_write(log, root, op, write.get("value"));
        return;
    }

    if op == Some("append")
        && namespace == Some(ns::MODULE)
        && key == Some(ns::DURABLE_KEY)
        && let Some(commit_record) = write.get("value")
    {
        durable.commit(commit_record);
    }
}

fn apply_op_meta(
    log: &mut SessionLog,
    key: &str,
    op: Option<&str>,
    value: Option<&JsonMap>,
) {
    if op != Some("set") {
        return;
    }
    let Some(meta) = value else { return };
    let Some(lane) = meta.get("lane").and_then(JsonValue::as_str) else {
        return;
    };
    let intent = record(meta.get("intent"))
        .and_then(|obj| obj.get("kind"))
        .and_then(JsonValue::as_str);
    log.operations.insert(
        key.to_string(),
        LogOperation {
            id: key.to_string(),
            lane: lane.to_string(),
            kind: intent.unwrap_or("run").to_string(),
            started_at: timestamp_of(meta.get("startedAt")),
        },
    );
}

fn apply_op_result(
    log: &mut SessionLog,
    key: &str,
    op: Option<&str>,
    value: Option<&JsonMap>,
) {
    if op != Some("set") {
        return;
    }
    let Some(result) = value else { return };
    let text = |field: &str| result.get(field).and_then(JsonValue::as_str);
    log.results.push(LogResult {
        operation_id: text("operationId").unwrap_or(key).to_string(),
        kind: text("kind").unwrap_or("run").to_string(),
        status: text("status").unwrap_or("unknown").to_string(),
        from_tip_id: text("fromTipId").map(str::to_string),
        tip_id: text("tipId").map(str::to_string),
        started_at: timestamp_of(result.get("startedAt")),
        ended_at: timestamp_of(result.get("endedAt")),
    });
}

fn apply_kept_value(
    log: &mut SessionLog,
    namespace: &str,
    key: &str,
    op: Option<&str>,
    value: Option<&JsonValue>,
) {
    let address = format!("{namespace}/{key}");
    match op {
        Some("set") => {
            let stored = value.cloned().unwrap_or(JsonValue::Null);
            log.values.insert(address, stored);
        }
        Some("delete") => {
            log.values.shift_remove(&address);
        }
        _ => {}
    }
}

fn apply_value_write(log: &mut SessionLog, write: &JsonMap) {
    let (Some(namespace), Some(key)) = (
        write.get("namespace").and_then(JsonValue::as_str),
        write.get("key").and_then(JsonValue::as_str),
    ) else {
        return;
    };
    let op = write.get("op").and_then(JsonValue::as_str);
    let value = record(write.get("value"));

    match namespace {
        ns::OP_META => apply_op_meta(log, key, op, value),
        ns::OP_RESULT => apply_op_result(log, key, op, value),
        _ if KEPT_NAMESPACES.contains(&namespace) => {
            apply_kept_value(log, namespace, key, op, write.get("value"));
        }
        _ => {}
    }
}

fn apply_usage_write(log: &mut SessionLog, write: &JsonMap) {
    let Some(usage) = log_usage(write.get("usage")) else {
        return;
    };
    log.usage_rows.push(LogUsageRow {
        usage,
        entry_id: string_of(write.get("entryId")),
        adjustment: write.get("adjustment") == Some(&JsonValue::Bool(true)),
    });
}

fn apply(log: &mut SessionLog, durable: &mut DurableDigest, write: &JsonMap) {
    match write.get("kind").and_then(JsonValue::as_str) {
        Some("list") => apply_list_write(log, durable, write),
        Some("entry") => {
            if let Some(entry) = digest_entry(write) {
                log.entries.push(entry);
            }
        }
        Some("usage") => apply_usage_write(log, write),
        Some("value") => apply_value_write(log, write),
        _ => {}
    }
}

impl SessionLog {
    pub fn value(&self, namespace: &str, key: &str) -> Option<&JsonValue> {
        self.values.get(&format!("{namespace}/{key}"))
    }

    /// The usage ledger's document (`session_journal::ledger`).
    pub fn usage_ledger(&self) -> Option<JsonValue> {
        let keyed = self.values_of(ns::USAGE).into_iter().filter_map(|(key, value)| {
            let id = key
                .strip_prefix(session_journal::ledger::ROOT_PREFIX)
                .or_else(|| key.strip_prefix(session_journal::ledger::FOLDED_PREFIX))?;
            Some((id, value))
        });
        session_journal::ledger::assemble(self.value(ns::USAGE, "root"), keyed, |id| {
            self.usage_calls.get(&id.to_string()).cloned().unwrap_or_default()
        })
    }

    /// The latest values of a namespace, by key, in the order they were first written.
    pub fn values_of(&self, namespace: &str) -> Vec<(&str, &JsonValue)> {
        let prefix = format!("{namespace}/");
        self.values
            .iter()
            .filter_map(|(address, value)| {
                address.strip_prefix(&prefix).map(|key| (key, value))
            })
            .collect()
    }
}
