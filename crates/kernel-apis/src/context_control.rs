//! `ctx.*` (port of the request side of `ultron/context-control.ts`) and the context-edit semantics it relies on
//! (`applyContextEdits` / `contextEditsOf` of `packages/agent/src/harness/session/context.ts`).
//!
//! The model edits what it sees, never the durable transcript: every change is an entry appended to the calling
//! lane's conversation branch (a `context_edit` custom entry for forget/summarize, its own custom entries for pins
//! and notes), and only that branch sees it. Guard rails: the current user message, a tool call still waiting for
//! its result, and pinned items are never edited; entries before the newest compaction are out of reach. A summary
//! moves tool calls and their results together. Entries appended while a turn runs are not on the branch until the
//! turn's next boundary; this module keeps them as pending so later reads in the same cell already see them.
//!
//! The branch itself lives in the session/harness: [`ContextBranches`] is what this module reads and appends.
//! Entries are the TS `Entry` JSON (`{id, parentId, seq, timestamp, type, ...}`).

use crate::util::JsonExt;
mod compaction;
pub use compaction::CONTEXT_KEPT_MESSAGE_TYPE;

use crate::util::{Clock, system_clock};
use crate::{ApiModule, Request};
use session_journal::context::{
    Applied,
    CONTEXT_EDIT_CUSTOM_TYPE,
    CONTEXT_OMITTED_CUSTOM_TYPE,
    apply_context_edits_marked,
    content_call_ids,
    context_edits_of,
};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use ultron_json::{JsonMap, JsonValue};

pub const COMPACTION_TRIM_ENV: &str = "ULTRON_COMPACTION_TRIM";
pub const COMPACTION_PRUNE_ENV: &str = "ULTRON_COMPACTION_PRUNE";

pub const CONTEXT_NOTE_CUSTOM_TYPE: &str = "ultron:context-note";
pub const CONTEXT_PIN_CUSTOM_TYPE: &str = "ultron:context-pin";
/// Custom message type of a note in the model's context.
pub const CONTEXT_NOTE_MESSAGE_TYPE: &str = "ultron-note";

/// `CONTEXT_ENTRY_PROJECTORS[CONTEXT_NOTE_CUSTOM_TYPE]`: a note is a custom message at its place in the branch
/// ("Note (ctx.note): ..."); a note without text projects nothing.
pub fn project_note(entry: &JsonValue) -> Vec<JsonValue> {
    match entry.at("data").get("text").and_then(JsonValue::as_str) {
        Some(text) if !text.is_empty() => vec![json!({
            "role": "custom",
            "customType": CONTEXT_NOTE_MESSAGE_TYPE,
            "content": format!("Note (ctx.note): {text}"),
            "display": true,
            "timestamp": entry.at("timestamp"),
        })],
        _ => Vec::new(),
    }
}

const HISTORY_DEFAULT: i64 = 20;
const HISTORY_MAX: i64 = 200;
const PREVIEW_CHARS: usize = 160;
const NOTE_MAX_CHARS: usize = 4000;
const SUMMARY_MAX_CHARS: usize = 8000;
const REASON_MAX_CHARS: usize = 500;
const COLLAPSE_HEAD_CHARS: usize = 200;
const COLLAPSE_MAX_TASKS: usize = 8;
const TRIM_HEAD_CHARS: usize = 4096;
const TRIM_TAIL_CHARS: usize = 1024;
const STATE_LIST_MAX: usize = 20;
const KINDS: &[&str] = &[
    "user",
    "assistant",
    "tool",
    "custom",
    "note",
    "summary",
    "compaction",
];

/// The conversation branches of the session's lanes, as the harness keeps them.
pub trait ContextBranches: Send + Sync {
    /// The lane's committed branch, oldest first.
    fn entries(&self, lane: &str) -> Result<Vec<JsonValue>, String>;
    /// Appends a custom entry (at once, or at the running turn's next boundary); returns its id.
    fn append_custom(
        &self,
        lane: &str,
        custom_type: &str,
        data: &JsonValue,
    ) -> Result<String, String>;
    /// Id of the branch's newest committed entry.
    fn tip_id(&self, lane: &str) -> Result<Option<String>, String>;
}

fn tool_call_part_text(part: &JsonValue) -> String {
    let name = match &part.at("name") {
        JsonValue::String(name) => name.clone(),
        JsonValue::Null if part.get("name").is_none() => "undefined".into(),
        other => jsrt::json::stringify(other),
    };
    let arguments = match part.get("arguments") {
        Some(value) if !value.is_null() => jsrt::json::stringify(value),
        _ => "{}".into(),
    };
    format!("{name}({})", jsrt::utf16::head(&arguments, 2000))
}

fn content_part_text(part: &JsonValue) -> String {
    if !part.is_object() {
        return String::new();
    }
    match part.at("type").as_str() {
        Some("text") => part.at("text").as_str().unwrap_or_default().to_string(),
        Some("thinking") => part.at("thinking").as_str().unwrap_or_default().to_string(),
        Some("toolCall") => tool_call_part_text(part),
        Some("image") => "[image]".into(),
        _ => String::new(),
    }
}

/// Readable text of a message, for previews and kept items (`messageText`).
pub fn message_text(message: &JsonValue) -> String {
    match message.get("content") {
        Some(JsonValue::String(text)) => return text.clone(),
        Some(JsonValue::Array(parts)) => {
            let texts: Vec<String> = parts
                .iter()
                .map(content_part_text)
                .filter(|text| !text.is_empty())
                .collect();
            return texts.join("\n");
        }
        _ => {}
    }
    for key in ["summary", "output"] {
        if let Some(JsonValue::String(text)) = message.get(key) {
            return text.clone();
        }
    }
    String::new()
}

/// `oneLine`: whitespace runs collapsed to one space, trimmed, cut to `max` UTF-16 units with an ellipsis.
fn one_line(text: &str, max: usize) -> String {
    let flat = jsrt::string::flatten(text);
    let flat = flat.as_str();
    if jsrt::utf16::len(flat) > max {
        format!("{}…", jsrt::utf16::head(flat, max - 1))
    } else {
        flat.to_string()
    }
}

fn note_text(entry: &JsonValue) -> String {
    if entry.at("type").as_str() == Some("custom")
        && let Some(text) = entry.at("data").get("text").and_then(JsonValue::as_str)
    {
        return text.to_string();
    }
    String::new()
}

fn entry_bytes(entry: &JsonValue) -> usize {
    match entry.at("type").as_str() {
        Some("message") => {
            let message = &entry.at("message");
            match message.get("content") {
                Some(content) if !content.is_null() => jsrt::json::stringify(content).len(),
                _ => jsrt::json::stringify(&JsonValue::String(message_text(message))).len(),
            }
        }
        Some("compaction" | "branch_summary") => {
            entry.at("summary").as_str().map_or(0, str::len)
        }
        Some("custom")
            if entry.at("customType").as_str() == Some(CONTEXT_NOTE_CUSTOM_TYPE) =>
        {
            note_text(entry).len()
        }
        _ => 0,
    }
}

fn kind_of(entry: &JsonValue) -> Option<&'static str> {
    match entry.at("type").as_str()? {
        "message" => Some(match entry.at("message").at("role").as_str() {
            Some("user") => "user",
            Some("assistant") => "assistant",
            Some("toolResult") => "tool",
            _ => "custom",
        }),
        "compaction" => Some("compaction"),
        "branch_summary" => Some("summary"),
        "custom" if entry.at("customType").as_str() == Some(CONTEXT_NOTE_CUSTOM_TYPE) => {
            Some("note")
        }
        _ => None,
    }
}

fn entry_text(entry: &JsonValue) -> String {
    match entry.at("type").as_str() {
        Some("message") => message_text(entry.at("message")),
        Some("compaction" | "branch_summary") => {
            entry.at("summary").as_str().unwrap_or_default().to_string()
        }
        _ => note_text(entry),
    }
}

fn tool_call_ids(message: &JsonValue) -> Vec<String> {
    if message.at("role").as_str() != Some("assistant") {
        return Vec::new();
    }
    content_call_ids(message.at("content"))
}

fn is_uuid(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, b)| match index {
            8 | 13 | 18 | 23 => *b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// A finished task as it stands in the root's context after collapse on return.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskLine {
    pub id: String,
    pub definition: String,
    pub key: String,
    pub status: String,
    pub cost: Option<f64>,
}

/// `taskLine`: one line that stands for a finished task.
pub fn task_line(task: &TaskLine) -> String {
    let key = if is_uuid(&task.key) {
        String::new()
    } else {
        format!(" key={}", task.key)
    };
    let cost = match task.cost {
        None => "cost=?".to_string(),
        Some(cost) => format!("cost=${cost:.4}"),
    };
    format!(
        "↳ task {} {}{key} {} {cost} · full result: await agents.result(\"{}\")",
        task.id, task.definition, task.status, task.id
    )
}

/// `collapsedCellText`: the collapsed form of a cell output that returned finished tasks.
pub fn collapsed_cell_text(entry_id: &str, original: &str, tasks: &[TaskLine]) -> String {
    let mut lines = vec![
        format!(
            "[collapsed on return: this cell output was {} bytes; ctx.get(\"{entry_id}\") shows it]",
            original.len()
        ),
        one_line(original, COLLAPSE_HEAD_CHARS),
    ];
    lines.extend(tasks.iter().take(COLLAPSE_MAX_TASKS).map(task_line));
    if tasks.len() > COLLAPSE_MAX_TASKS {
        lines.push(format!(
            "↳ +{} more finished tasks",
            tasks.len() - COLLAPSE_MAX_TASKS
        ));
    }
    lines.join("\n")
}

/// `trimmedResultText`: head and tail of a tool result trimmed before compaction (UTF-16 offsets).
pub fn trimmed_result_text(entry_id: &str, original: &str) -> String {
    let units = jsrt::utf16::len(original);
    let cut = units as i64 - TRIM_HEAD_CHARS as i64 - TRIM_TAIL_CHARS as i64;
    let head = jsrt::utf16::head(original, TRIM_HEAD_CHARS);
    let tail_start =
        jsrt::utf16::head(original, units.saturating_sub(TRIM_TAIL_CHARS)).len();
    format!(
        concat!(
            "{head}\n",
            "[... {cut} characters trimmed before compaction; ",
            "ctx.get(\"{entry_id}\") shows them ...]\n{}"
        ),
        &original[tail_start..],
        head = head,
        cut = cut,
        entry_id = entry_id,
    )
}

#[derive(Debug, Clone)]
struct EditInfo {
    replacement: Option<JsonValue>,
    source: String,
    reason: Option<String>,
}

/// A consistent read of one lane's branch plus this module's entries still pending behind a running turn.
struct BranchView {
    path: Vec<JsonValue>,
    compaction_index: Option<usize>,
    /// Where the window (the entries after the last compaction) starts in `path`.
    window_start: usize,
    applied: Vec<Applied>,
    /// Edit per target, in first-edit order (a later edit of the same target replaces it in place).
    edits: Vec<(String, EditInfo)>,
    /// Pinned ids, in pin order.
    pins: Vec<String>,
    protected: HashSet<String>,
}

impl BranchView {
    fn window(&self) -> &[JsonValue] {
        &self.path[self.window_start..]
    }
    fn by_id(&self, id: &str) -> Option<&JsonValue> {
        self.window()
            .iter()
            .find(|entry| entry.at("id").as_str() == Some(id))
    }
    fn applied(&self, id: &str) -> Option<&Applied> {
        self.applied
            .iter()
            .find(|applied| applied.entry.at("id").as_str() == Some(id))
    }
    fn edit(&self, id: &str) -> Option<&EditInfo> {
        self.edits
            .iter()
            .find(|(target, _)| target == id)
            .map(|(_, info)| info)
    }
    fn pinned(&self, id: &str) -> bool {
        self.pins.iter().any(|pin| pin == id)
    }
}

fn is_omitted(entry: &JsonValue) -> bool {
    entry.at("type").as_str() == Some("custom")
        && entry.at("customType").as_str() == Some(CONTEXT_OMITTED_CUSTOM_TYPE)
}

fn id_list(value: Option<&JsonValue>) -> Result<Vec<String>, String> {
    let items = value
        .and_then(JsonValue::as_array)
        .filter(|items| !items.is_empty())
        .ok_or("ids must be a nonempty list of item ids")?;
    let ids = items
        .iter()
        .map(|id| jsrt::payload::nonempty_string(Some(id), "id"))
        .collect::<Result<Vec<_>, _>>()?;
    if ids.len() > HISTORY_MAX as usize {
        return Err(format!("at most {HISTORY_MAX} ids per edit"));
    }
    let mut seen = HashSet::new();
    Ok(ids
        .into_iter()
        .filter(|id| seen.insert(id.clone()))
        .collect())
}

/// Collapse-on-return bookkeeping and the lanes this module serves.
#[derive(Default)]
struct Tracking {
    /// Root cell running now (tool call id).
    current_cell: Option<String>,
    /// Finished root-level tasks waiting for a cell to be attributed to.
    unattributed: Vec<TaskLine>,
    /// Cells (tool call ids, oldest first) whose output returned finished tasks and is not collapsed yet.
    cells: Vec<(String, Vec<TaskLine>)>,
    /// Per lane: tokens freed by trims since its newest assistant message (whose usage predates them).
    trimmed: Vec<(String, String, i64)>,
    /// Lanes that used ctx, and the root: only these carry notes and pins across compaction.
    lanes: HashSet<String>,
}

pub struct ContextControl {
    branches: Arc<dyn ContextBranches>,
    clock: Clock,
    trim: bool,
    cache_prune: bool,
    /// (lane, entry) appended by this module that the branch does not show yet.
    pending: Mutex<Vec<(String, JsonValue)>>,
    tracking: Mutex<Tracking>,
    /// The last `ctx.state` answer and the main branch it was read from (its tip and the ids pending on it): the TUI
    /// asks every few seconds, and reading the branch copies all of it.
    state_cache: Mutex<Option<(StateKey, JsonValue)>>,
}

type StateKey = (Option<String>, Vec<String>);

impl ContextControl {
    pub fn new(branches: Arc<dyn ContextBranches>) -> Self {
        let tracking = Tracking {
            lanes: HashSet::from([kernel::ROOT_LANE.to_string()]),
            ..Tracking::default()
        };
        Self {
            branches,
            clock: system_clock(),
            trim: true,
            cache_prune: false,
            pending: Mutex::new(Vec::new()),
            tracking: Mutex::new(tracking),
            state_cache: Mutex::new(None),
        }
    }

    /// Trim old tool results before a threshold compaction (default on; `ULTRON_COMPACTION_TRIM=off` turns it off).
    pub fn with_trim(mut self, trim: bool) -> Self {
        self.trim = trim;
        self
    }

    /// Fall back to cache-aware soft pruning before a threshold compaction when trimming alone is not enough.
    pub fn with_cache_prune(mut self, cache_prune: bool) -> Self {
        self.cache_prune = cache_prune;
        self
    }

    fn known(&self, lane: &str) {
        jsrt::sync::lock(&self.tracking)
            .lanes
            .insert(lane.to_string());
    }

    fn append(
        &self,
        lane: &str,
        custom_type: &str,
        data: JsonValue,
    ) -> Result<String, String> {
        let id = self.branches.append_custom(lane, custom_type, &data)?;
        if self.branches.tip_id(lane)?.as_deref() != Some(id.as_str()) {
            jsrt::sync::lock(&self.pending).push((
                lane.to_string(),
                json!({"id": id, "parentId": null, "seq": jsrt::number::MAX_SAFE_INTEGER, "timestamp": (self.clock)(),
                    "type": "custom", "customType": custom_type, "data": data}),
            ));
        }
        Ok(id)
    }
}

fn collect_window_edits(window: &[JsonValue]) -> Vec<(String, EditInfo)> {
    let mut edits: Vec<(String, EditInfo)> = Vec::new();
    for entry in window {
        let data = if entry.at("type").as_str() == Some("custom")
            && entry.at("data").is_object()
        {
            entry.at("data")
        } else {
            &JsonValue::Null
        };
        for edit in context_edits_of(entry) {
            let info = EditInfo {
                replacement: edit.replacement,
                source: data.at("source").as_str().unwrap_or("unknown").to_string(),
                reason: data.at("reason").as_str().map(str::to_string),
            };
            match edits
                .iter_mut()
                .find(|(target, _)| *target == edit.target_id)
            {
                Some(slot) => slot.1 = info,
                None => edits.push((edit.target_id, info)),
            }
        }
    }
    edits
}

fn collect_pins(path: &[JsonValue]) -> Vec<String> {
    let mut pins: Vec<String> = Vec::new();
    for entry in path {
        if entry.at("type").as_str() != Some("custom")
            || entry.at("customType").as_str() != Some(CONTEXT_PIN_CUSTOM_TYPE)
            || !entry.at("data").is_object()
        {
            continue;
        }
        let Some(target) = entry.at("data").at("targetId").as_str() else {
            continue;
        };
        pins.retain(|pin| pin != target);
        if entry.at("data").at("pinned").as_bool() != Some(false) {
            pins.push(target.to_string());
        }
    }
    pins
}

fn collect_protected(window: &[JsonValue]) -> HashSet<String> {
    let mut protected = HashSet::new();
    if let Some(user) = window.iter().rev().find(|entry| {
        entry.at("type").as_str() == Some("message")
            && entry.at("message").at("role").as_str() == Some("user")
    }) {
        protected.insert(user.at("id").as_str().unwrap_or_default().to_string());
    }
    let results: HashSet<&str> = window
        .iter()
        .filter(|entry| {
            entry.at("type").as_str() == Some("message")
                && entry.at("message").at("role").as_str() == Some("toolResult")
        })
        .filter_map(|entry| entry.at("message").at("toolCallId").as_str())
        .collect();
    for entry in window {
        if entry.at("type").as_str() == Some("message")
            && tool_call_ids(entry.at("message"))
                .iter()
                .any(|id| !results.contains(id.as_str()))
        {
            protected.insert(entry.at("id").as_str().unwrap_or_default().to_string());
        }
    }
    protected
}

fn edited_state(own: Option<&EditInfo>, omitted: bool) -> &'static str {
    if let Some(own) = own {
        return match own.source.as_str() {
            "collapse" => "collapsed",
            "ctx.summarize" => "summarized",
            _ if omitted || own.replacement.is_none() => "forgotten",
            _ => "replaced",
        };
    }
    if omitted { "forgotten" } else { "replaced" }
}

fn item_state(
    own: Option<&EditInfo>,
    omitted: bool,
    visible: Option<&Applied>,
) -> &'static str {
    if own.is_none() && !omitted && visible.is_some_and(|applied| !applied.changed) {
        "visible"
    } else {
        edited_state(own, omitted)
    }
}

struct ToolCallIndex {
    call_owner: Vec<(String, String)>,
    results_of: Vec<(String, Vec<String>)>,
}

fn index_tool_calls(window: &[JsonValue]) -> ToolCallIndex {
    let mut call_owner: Vec<(String, String)> = Vec::new();
    let mut results_of: Vec<(String, Vec<String>)> = Vec::new();
    for entry in window {
        if entry.at("type").as_str() != Some("message") {
            continue;
        }
        let id = entry.at("id").as_str().unwrap_or_default().to_string();
        for call in tool_call_ids(entry.at("message")) {
            match call_owner.iter_mut().find(|(known, _)| *known == call) {
                Some(slot) => slot.1 = id.clone(),
                None => call_owner.push((call, id.clone())),
            }
        }
        if entry.at("message").at("role").as_str() == Some("toolResult") {
            record_tool_result(&call_owner, &mut results_of, entry, id);
        }
    }
    ToolCallIndex {
        call_owner,
        results_of,
    }
}

fn record_tool_result(
    call_owner: &[(String, String)],
    results_of: &mut Vec<(String, Vec<String>)>,
    entry: &JsonValue,
    id: String,
) {
    let call = entry
        .at("message")
        .at("toolCallId")
        .as_str()
        .unwrap_or_default();
    let Some((_, owner)) = call_owner.iter().find(|(known, _)| known == call) else {
        return;
    };
    match results_of.iter_mut().find(|(known, _)| known == owner) {
        Some(slot) => slot.1.push(id),
        None => results_of.push((owner.clone(), vec![id])),
    }
}

fn edit_problem(view: &BranchView, id: &str) -> Option<String> {
    let Some(entry) = view.by_id(id) else {
        return Some(format!(
            concat!(
                "{id} is not in the model's context on this branch ",
                "(unknown, or before the last compaction)"
            ),
            id = id,
        ));
    };
    if matches!(kind_of(entry), None | Some("compaction" | "summary")) {
        let entry_type = entry.at("type").as_str().unwrap_or("undefined");
        return Some(format!("{id} is a {entry_type} entry and cannot be edited"));
    }
    if view.protected.contains(id) {
        return Some(format!(
            "{id} belongs to the current user turn and cannot be edited"
        ));
    }
    if view.pinned(id) {
        return Some(format!("{id} is pinned (ctx.unpin it first)"));
    }
    None
}

fn push_unique(out: &mut Vec<String>, id: &str) {
    if !out.iter().any(|known| known == id) {
        out.push(id.to_string());
    }
}

fn tool_result_owner<'a>(
    entry: &JsonValue,
    call_owner: &'a [(String, String)],
) -> Option<&'a str> {
    if entry.at("type").as_str() != Some("message")
        || entry.at("message").at("role").as_str() != Some("toolResult")
    {
        return None;
    }
    let call = entry
        .at("message")
        .at("toolCallId")
        .as_str()
        .unwrap_or_default();
    call_owner
        .iter()
        .find(|(known, _)| known == call)
        .map(|(_, owner)| owner.as_str())
}

fn prune_candidate_json(candidate: &PruneCandidate) -> JsonValue {
    json!({
        "id": candidate.id,
        "kind": candidate.kind,
        "bytes": candidate.bytes,
        "cache_impact_bytes": candidate.cache_impact_bytes,
    })
}

fn parse_kinds_filter(payload: &JsonMap) -> Result<Option<HashSet<&str>>, String> {
    match payload.get("kinds") {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::Array(items))
            if items
                .iter()
                .all(|k| k.as_str().is_some_and(|k| KINDS.contains(&k))) =>
        {
            Ok(Some(items.iter().filter_map(JsonValue::as_str).collect()))
        }
        Some(_) => Err(format!("kinds must be a list of: {}", KINDS.join(", "))),
    }
}

fn parse_cache_impact_flag(payload: &JsonMap) -> Result<bool, String> {
    match payload.get("cache_impact") {
        None | Some(JsonValue::Null) => Ok(false),
        Some(JsonValue::Bool(flag)) => Ok(*flag),
        Some(_) => Err("cache_impact must be a boolean".into()),
    }
}

fn parse_history_filter(
    payload: &JsonMap,
) -> Result<(i64, Option<HashSet<&str>>, bool), String> {
    let limit = match payload.get("limit") {
        None => HISTORY_DEFAULT,
        Some(value) => jsrt::number::safe_integer(value)
            .filter(|limit| (1..=HISTORY_MAX).contains(limit))
            .ok_or_else(|| {
                format!("limit must be an integer between 1 and {HISTORY_MAX}")
            })?,
    };
    let kinds = parse_kinds_filter(payload)?;
    let cache_impact = parse_cache_impact_flag(payload)?;
    Ok((limit, kinds, cache_impact))
}

fn compute_cache_impact(view: &BranchView) -> HashMap<String, usize> {
    let mut impact = HashMap::new();
    let mut after_bytes: usize = 0;
    for entry in view.window().iter().rev() {
        let Some(id) = entry.at("id").as_str() else {
            continue;
        };
        impact.insert(id.to_string(), after_bytes);
        if let Some(applied) = view.applied(id)
            && !is_omitted(&applied.entry)
        {
            after_bytes = after_bytes.saturating_add(entry_bytes(&applied.entry));
        }
    }
    impact
}

struct PruneCandidate {
    id: String,
    kind: &'static str,
    bytes: usize,
    cache_impact_bytes: usize,
    order: usize,
}

fn parse_prune_args(
    payload: &JsonMap,
) -> Result<(Option<usize>, HashSet<&str>, bool), String> {
    let target_bytes = match payload.get("target_bytes") {
        None | Some(JsonValue::Null) => None,
        Some(value) => Some(
            jsrt::number::safe_integer(value)
                .filter(|v| *v >= 1)
                .and_then(|v| usize::try_from(v).ok())
                .ok_or_else(|| "target_bytes must be a positive integer".to_string())?,
        ),
    };
    let kinds = parse_kinds_filter(payload)?.unwrap_or_else(|| HashSet::from(["tool"]));
    let dry_run = match payload.get("dry_run") {
        None | Some(JsonValue::Null) => false,
        Some(JsonValue::Bool(flag)) => *flag,
        Some(_) => return Err("dry_run must be a boolean".into()),
    };
    Ok((target_bytes, kinds, dry_run))
}

fn select_prune_candidates(
    view: &BranchView,
    kinds: &HashSet<&str>,
    target_bytes: Option<usize>,
    answered_only: bool,
) -> Vec<PruneCandidate> {
    let impact = compute_cache_impact(view);
    let last_assistant = answered_only.then(|| {
        view.window().iter().rposition(|entry| {
            entry.at("type").as_str() == Some("message")
                && entry.at("message").at("role").as_str() == Some("assistant")
        })
    });
    let mut candidates = Vec::new();
    for (order, entry) in view.window().iter().enumerate() {
        if let Some(last) = last_assistant
            && last.is_none_or(|idx| order >= idx)
        {
            continue;
        }
        let Some(kind) = kind_of(entry) else { continue };
        if matches!(kind, "compaction" | "summary") || !kinds.contains(kind) {
            continue;
        }
        let id = entry.at("id").as_str().unwrap_or_default();
        if id.is_empty() || view.protected.contains(id) || view.pinned(id) {
            continue;
        }
        let Some(applied) = view.applied(id).filter(|a| !is_omitted(&a.entry)) else {
            continue;
        };
        let bytes = entry_bytes(&applied.entry);
        if bytes == 0 {
            continue;
        }
        let cache_impact_bytes = impact.get(id).copied().unwrap_or(0);
        candidates.push(PruneCandidate {
            id: id.to_string(),
            kind,
            bytes,
            cache_impact_bytes,
            order,
        });
    }
    candidates.sort_by(|a, b| {
        let lhs = (b.bytes as u128).saturating_mul(a.cache_impact_bytes as u128 + 1);
        let rhs = (a.bytes as u128).saturating_mul(b.cache_impact_bytes as u128 + 1);
        lhs.cmp(&rhs)
            .then_with(|| b.bytes.cmp(&a.bytes))
            .then_with(|| a.order.cmp(&b.order))
    });
    let Some(goal) = target_bytes else {
        return candidates;
    };
    let mut chosen = Vec::new();
    let mut freed: usize = 0;
    for candidate in candidates {
        freed = freed.saturating_add(candidate.bytes);
        chosen.push(candidate);
        if freed >= goal {
            break;
        }
    }
    chosen
}

impl ContextControl {
    fn view(&self, lane: &str) -> Result<BranchView, String> {
        let committed = self.branches.entries(lane)?;
        let committed_ids: HashSet<&str> = committed
            .iter()
            .filter_map(|entry| entry.at("id").as_str())
            .collect();

        let mut pending = jsrt::sync::lock(&self.pending);
        pending.retain(|(_, entry)| {
            !entry
                .at("id")
                .as_str()
                .is_some_and(|id| committed_ids.contains(id))
        });

        let mut path = committed;
        path.extend(
            pending
                .iter()
                .filter(|(owner, _)| owner == lane)
                .map(|(_, entry)| entry.clone()),
        );
        drop(pending);

        let compaction_index = path
            .iter()
            .rposition(|entry| entry.at("type").as_str() == Some("compaction"));
        let window_start = compaction_index.map_or(0, |index| index + 1);
        let window = &path[window_start..];

        let applied = apply_context_edits_marked(window);
        let edits = collect_window_edits(window);
        let pins = collect_pins(&path);
        let protected = collect_protected(window);

        Ok(BranchView {
            path,
            compaction_index,
            window_start,
            applied,
            edits,
            pins,
            protected,
        })
    }

    fn item(view: &BranchView, entry: &JsonValue) -> Option<JsonValue> {
        let kind = kind_of(entry)?;
        let id = entry.at("id").as_str().unwrap_or_default();
        let visible = view.applied(id);
        let omitted = visible.is_some_and(|applied| is_omitted(&applied.entry));
        let state = item_state(view.edit(id), omitted, visible);

        let mut item = JsonMap::new();
        item.insert("id".into(), entry.at("id").clone());
        item.insert("kind".into(), kind.into());
        if entry.at("type").as_str() == Some("message")
            && entry.at("message").at("role").as_str() == Some("toolResult")
            && let Some(tool) = entry.at("message").get("toolName")
        {
            item.insert("tool".into(), tool.clone());
        }

        let bytes = match visible {
            Some(applied) if !omitted => entry_bytes(&applied.entry),
            _ => 0,
        };
        item.insert("bytes".into(), bytes.into());
        item.insert("original_bytes".into(), entry_bytes(entry).into());
        item.insert(
            "preview".into(),
            one_line(&entry_text(entry), PREVIEW_CHARS).into(),
        );

        item.insert("state".into(), state.into());
        item.insert("pinned".into(), view.pinned(id).into());
        item.insert("protected".into(), view.protected.contains(id).into());
        item.insert("at".into(), entry.at("timestamp").clone());
        Some(JsonValue::Object(item))
    }

    fn visible_bytes(view: &BranchView) -> usize {
        view.applied
            .iter()
            .filter(|applied| !is_omitted(&applied.entry))
            .map(|applied| entry_bytes(&applied.entry))
            .sum()
    }

    /// Refuses the whole request when any id is unknown, outside the context, protected, or pinned.
    fn guard(view: &BranchView, ids: &[String]) -> Result<(), String> {
        let problems: Vec<String> = ids
            .iter()
            .filter_map(|id| edit_problem(view, id))
            .collect();
        if problems.is_empty() {
            Ok(())
        } else {
            Err(format!("Context edit refused: {}", problems.join("; ")))
        }
    }

    /// Tool calls and their results move together in a summarized span.
    fn closure(view: &BranchView, ids: &[String]) -> Vec<String> {
        let mut out: Vec<String> = ids.to_vec();
        let ToolCallIndex {
            call_owner,
            results_of,
        } = index_tool_calls(view.window());

        for id in ids {
            if let Some(entry) = view.by_id(id)
                && let Some(owner) = tool_result_owner(entry, &call_owner)
            {
                push_unique(&mut out, owner);
            }
        }

        for id in out.clone() {
            let Some((_, results)) = results_of.iter().find(|(owner, _)| *owner == id)
            else {
                continue;
            };
            for result in results {
                push_unique(&mut out, result);
            }
        }

        out
    }

    /// Forgotten, pinned and noted items of the root branch (`ctx.state`, the `/rlm` panel).
    pub fn state(&self) -> Result<JsonValue, String> {
        let pending_ids = jsrt::sync::lock(&self.pending)
            .iter()
            .filter(|(lane, _)| lane == kernel::ROOT_LANE)
            .map(|(_, entry)| entry.at("id").as_str().unwrap_or_default().to_string())
            .collect();
        let key = (self.branches.tip_id(kernel::ROOT_LANE)?, pending_ids);
        if let Some((cached, state)) = &*jsrt::sync::lock(&self.state_cache)
            && *cached == key
        {
            return Ok(state.clone());
        }
        let state = self.read_state()?;
        *jsrt::sync::lock(&self.state_cache) = Some((key, state.clone()));
        Ok(state)
    }

    fn read_state(&self) -> Result<JsonValue, String> {
        let view = self.view(kernel::ROOT_LANE)?;
        let item = |id: &str| match view.by_id(id) {
            Some(entry) => json!({
                "id": id,
                "kind": kind_of(entry).unwrap_or("custom"),
                "preview": one_line(&entry_text(entry), 80),
            }),
            None => json!({"id": id}),
        };

        let edited: Vec<&(String, EditInfo)> = view
            .edits
            .iter()
            .filter(|(id, _)| view.by_id(id).is_some())
            .collect();

        let forgotten: Vec<JsonValue> = edited
            .iter()
            .filter(|(_, info)| info.source != "collapse" && info.source != "trim")
            .map(|(id, info)| {
                let mut value = item(id);
                value.set("source", info.source.clone().into());
                if let Some(reason) = &info.reason {
                    value.set("reason", reason.clone().into());
                }
                value
            })
            .collect();
        let last = |items: Vec<JsonValue>| -> Vec<JsonValue> {
            let skip = items.len().saturating_sub(STATE_LIST_MAX);
            items.into_iter().skip(skip).collect()
        };
        let pinned: Vec<JsonValue> = view.pins.iter().map(|id| item(id)).collect();
        let notes = view
            .path
            .iter()
            .filter(|entry| {
                entry.at("type").as_str() == Some("custom")
                    && entry.at("customType").as_str() == Some(CONTEXT_NOTE_CUSTOM_TYPE)
            })
            .count();
        Ok(json!({
            "forgotten": last(forgotten.clone()),
            "forgottenCount": forgotten.len(),
            "collapsedCount": edited.len() - forgotten.len(),
            "pinned": last(pinned),
            "pinnedCount": view.pins.len(),
            "notes": notes,
        }))
    }

    fn handle_history(view: &BranchView, payload: &JsonMap) -> Result<JsonValue, String> {
        kernel::ops::fields("ctx.history", payload)?;
        let (limit, kinds, include_cache_impact) = parse_history_filter(payload)?;
        let items: Vec<JsonValue> = view
            .window()
            .iter()
            .filter_map(|entry| Self::item(view, entry))
            .filter(|item| {
                kinds.as_ref().is_none_or(|kinds| {
                    kinds.contains(item.at("kind").as_str().unwrap_or(""))
                })
            })
            .collect();
        let visible: u64 = items
            .iter()
            .filter_map(|item| item.at("bytes").as_u64())
            .sum();
        let mut shown: Vec<JsonValue> =
            items[items.len().saturating_sub(limit as usize)..].to_vec();
        if include_cache_impact {
            let impact = compute_cache_impact(view);
            for item in &mut shown {
                let id = item.at("id").as_str().unwrap_or_default();
                item.set(
                    "cache_impact_bytes",
                    impact.get(id).copied().unwrap_or(0).into(),
                );
            }
        }
        Ok(
            json!({"items": shown, "total": items.len(), "visible_bytes": visible,
            "compacted": view.compaction_index.is_some()}),
        )
    }

    fn handle_export(view: &BranchView, payload: &JsonMap) -> Result<JsonValue, String> {
        kernel::ops::fields("ctx.export", payload)?;
        let kinds = parse_kinds_filter(payload)?;
        let mut sections = Vec::new();
        let mut visible_bytes: usize = 0;
        for entry in view.window() {
            let Some(kind) = kind_of(entry) else { continue };
            if kinds.as_ref().is_some_and(|set| !set.contains(kind)) {
                continue;
            }
            let id = entry.at("id").as_str().unwrap_or_default();
            let Some(applied) = view
                .applied(id)
                .filter(|applied| !is_omitted(&applied.entry))
            else {
                continue;
            };
            let bytes = entry_bytes(&applied.entry);
            visible_bytes = visible_bytes.saturating_add(bytes);
            sections.push(format!(
                "[{id}] {kind} ({bytes} bytes)\n{}",
                entry_text(&applied.entry)
            ));
        }
        Ok(json!({
            "text": sections.join("\n\n"),
            "visible_bytes": visible_bytes,
            "items": sections.len(),
        }))
    }

    fn handle_get(view: &BranchView, payload: &JsonMap) -> Result<JsonValue, String> {
        kernel::ops::fields("ctx.get", payload)?;
        let id = jsrt::payload::nonempty_string(payload.get("id"), "id")?;
        let entry = view.by_id(&id);
        let item = entry.and_then(|entry| Self::item(view, entry));
        let (Some(entry), Some(mut item)) = (entry, item) else {
            return Err(format!("Unknown context item: {id}"));
        };
        item.set("text", entry_text(entry).into());
        if entry.at("type").as_str() == Some("message") {
            item.set("message", entry.at("message").clone());
        }
        item.set(
            "visible_text",
            match view.applied(&id) {
                Some(applied) if item.at("state").as_str() != Some("forgotten") => {
                    entry_text(&applied.entry).into()
                }
                _ => JsonValue::Null,
            },
        );
        Ok(item)
    }

    fn handle_forget(
        &self,
        view: &BranchView,
        payload: &JsonMap,
        lane: &str,
    ) -> Result<JsonValue, String> {
        kernel::ops::fields("ctx.forget", payload)?;
        let ids = id_list(payload.get("ids"))?;
        let reason = jsrt::utf16::head(
            &jsrt::payload::nonempty_string(payload.get("reason"), "reason")?,
            REASON_MAX_CHARS,
        )
        .to_string();
        Self::guard(view, &ids)?;
        let fresh: Vec<String> = ids
            .iter()
            .filter(|id| view.edit(id).is_none_or(|info| info.replacement.is_some()))
            .cloned()
            .collect();
        let before = Self::visible_bytes(view);
        if fresh.is_empty() {
            return Ok(
                json!({"forgotten": [], "already": ids, "edit_id": null, "freed_bytes": 0}),
            );
        }
        let edits: Vec<JsonValue> = fresh
            .iter()
            .map(|id| json!({"targetId": id, "replacement": null}))
            .collect();
        let edit_id = self.append(
            lane,
            CONTEXT_EDIT_CUSTOM_TYPE,
            json!({"edits": edits, "source": "ctx.forget", "reason": reason}),
        )?;
        let after = Self::visible_bytes(&self.view(lane)?);
        let already: Vec<&String> = ids.iter().filter(|id| !fresh.contains(id)).collect();
        Ok(
            json!({"forgotten": fresh, "already": already, "edit_id": edit_id,
            "freed_bytes": before.saturating_sub(after)}),
        )
    }

    fn handle_summarize(
        &self,
        view: &BranchView,
        payload: &JsonMap,
        lane: &str,
    ) -> Result<JsonValue, String> {
        kernel::ops::fields("ctx.summarize", payload)?;
        let text = jsrt::payload::nonempty_string(payload.get("text"), "text")?;
        if jsrt::utf16::len(&text) > SUMMARY_MAX_CHARS {
            return Err(format!("text exceeds {SUMMARY_MAX_CHARS} characters"));
        }
        let mut ids = Self::closure(view, &id_list(payload.get("ids"))?);
        Self::guard(view, &ids)?;
        let order = |id: &String| {
            view.window()
                .iter()
                .position(|entry| entry.at("id").as_str() == Some(id.as_str()))
        };
        ids.sort_by_key(order);

        let first = ids[0].clone();
        let plural = if ids.len() == 1 { "" } else { "s" };
        let summary_content = format!(
            "[Summary of {} earlier item{plural} (ctx.summarize)]\n{text}",
            ids.len()
        );
        let mut edits = vec![json!({
            "targetId": first,
            "replacement": {"content": summary_content},
        })];

        edits.extend(
            ids[1..]
                .iter()
                .map(|id| json!({"targetId": id, "replacement": null})),
        );
        let before = Self::visible_bytes(view);
        let edit_id = self.append(
            lane,
            CONTEXT_EDIT_CUSTOM_TYPE,
            json!({"edits": edits, "source": "ctx.summarize"}),
        )?;
        let after = Self::visible_bytes(&self.view(lane)?);
        Ok(
            json!({"summarized": ids, "summary_id": first, "edit_id": edit_id,
            "freed_bytes": before.saturating_sub(after)}),
        )
    }

    fn handle_pin(
        &self,
        view: &BranchView,
        kind: &str,
        payload: &JsonMap,
        lane: &str,
    ) -> Result<JsonValue, String> {
        kernel::ops::fields(kind, payload)?;
        let id = jsrt::payload::nonempty_string(payload.get("id"), "id")?;
        if view.by_id(&id).is_none_or(|entry| kind_of(entry).is_none()) {
            return Err(format!("Unknown context item: {id}"));
        }
        let pin = kind == "ctx.pin";
        if view.pinned(&id) == pin {
            return Ok(json!({"id": id, "pinned": pin, "changed": false}));
        }
        self.append(
            lane,
            CONTEXT_PIN_CUSTOM_TYPE,
            json!({"targetId": id, "pinned": pin}),
        )?;
        Ok(json!({"id": id, "pinned": pin, "changed": true}))
    }

    fn handle_note(&self, payload: &JsonMap, lane: &str) -> Result<JsonValue, String> {
        kernel::ops::fields("ctx.note", payload)?;
        let text = jsrt::payload::nonempty_string(payload.get("text"), "text")?;
        if jsrt::utf16::len(&text) > NOTE_MAX_CHARS {
            return Err(format!("note exceeds {NOTE_MAX_CHARS} characters"));
        }
        Ok(
            json!({"id": self.append(lane, CONTEXT_NOTE_CUSTOM_TYPE, json!({"text": text}))?}),
        )
    }

    fn handle_prune(
        &self,
        view: &BranchView,
        payload: &JsonMap,
        lane: &str,
    ) -> Result<JsonValue, String> {
        kernel::ops::fields("ctx.prune", payload)?;
        let (target_bytes, kinds, dry_run) = parse_prune_args(payload)?;
        let chosen = select_prune_candidates(view, &kinds, target_bytes, false);
        let ids: Vec<String> = chosen.iter().map(|c| c.id.clone()).collect();
        let estimated: usize = chosen.iter().map(|c| c.bytes).sum();
        let max_impact = chosen
            .iter()
            .map(|c| c.cache_impact_bytes)
            .max()
            .unwrap_or(0);
        if dry_run || ids.is_empty() {
            let plan: Vec<JsonValue> = chosen.iter().map(prune_candidate_json).collect();
            return Ok(json!({
                "pruned": if dry_run { Vec::<String>::new() } else { ids },
                "dry_run": dry_run,
                "edit_id": null,
                "freed_bytes": if dry_run { estimated } else { 0 },
                "max_cache_impact_bytes": max_impact,
                "candidates": plan,
            }));
        }
        let before = Self::visible_bytes(view);
        let edits: Vec<JsonValue> = ids
            .iter()
            .map(|id| json!({"targetId": id, "replacement": null}))
            .collect();
        let edit_id = self.append(
            lane,
            CONTEXT_EDIT_CUSTOM_TYPE,
            json!({"edits": edits, "source": "ctx.prune", "reason": "cache-aware prune"}),
        )?;
        let after = Self::visible_bytes(&self.view(lane)?);
        Ok(json!({
            "pruned": ids,
            "dry_run": false,
            "edit_id": edit_id,
            "freed_bytes": before.saturating_sub(after),
            "max_cache_impact_bytes": max_impact,
        }))
    }

    pub fn handle_request(
        &self,
        kind: &str,
        payload: &JsonMap,
        lane: &str,
    ) -> Result<JsonValue, String> {
        if kind == "ctx.state" {
            jsrt::payload::fields(payload, &[])?;
            return self.state();
        }
        self.known(lane);
        let view = self.view(lane)?;
        match kind {
            "ctx.export" => Self::handle_export(&view, payload),
            "ctx.history" => Self::handle_history(&view, payload),
            "ctx.get" => Self::handle_get(&view, payload),
            "ctx.forget" => self.handle_forget(&view, payload, lane),
            "ctx.summarize" => self.handle_summarize(&view, payload, lane),
            "ctx.pin" | "ctx.unpin" => self.handle_pin(&view, kind, payload, lane),
            "ctx.prune" => self.handle_prune(&view, payload, lane),
            "ctx.note" => self.handle_note(payload, lane),
            _ => Err(kernel::ops::not_wired(kind)),
        }
    }
}

impl ApiModule for ContextControl {
    fn prefixes(&self) -> &[&str] {
        &["ctx."]
    }

    fn handle(&self, request: &Request<'_>) -> Result<JsonValue, String> {
        self.handle_request(request.kind, request.payload, request.lane)
    }
}
