//! Model context from session entries: the active path, compaction, context edits, and settings.

use std::collections::HashMap;

use ultron_json::{JsonMap, JsonValue};

use crate::js;
use crate::ordered::OrderedMap;

/// Owned map key for an id value, matching JavaScript `Map` lookups by primitive without
/// JSON-quoting string ids.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum OwnedIdKey {
    Undefined,
    Str(String),
    Other(String),
}

impl OwnedIdKey {
    pub(crate) fn from_value(value: Option<&JsonValue>) -> Self {
        match value {
            None => Self::Undefined,
            Some(JsonValue::String(text)) => Self::Str(text.clone()),
            Some(val) => Self::Other(jsrt::json::stringify(val)),
        }
    }
}

/// Borrowed map key for an id value: zero allocation for string and `undefined` ids.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum IdKey<'a> {
    Undefined,
    Str(&'a str),
    Other(String),
}

impl<'a> IdKey<'a> {
    pub(crate) fn from_value(value: Option<&'a JsonValue>) -> Self {
        match value {
            None => Self::Undefined,
            Some(JsonValue::String(text)) => Self::Str(text.as_str()),
            Some(val) => Self::Other(jsrt::json::stringify(val)),
        }
    }

    pub(crate) fn to_owned_key(&self) -> OwnedIdKey {
        match self {
            Self::Undefined => OwnedIdKey::Undefined,
            Self::Str(text) => OwnedIdKey::Str((*text).to_string()),
            Self::Other(text) => OwnedIdKey::Other(text.clone()),
        }
    }
}

pub(crate) fn field<'a>(entry: &'a JsonValue, name: &str) -> Option<&'a JsonValue> {
    entry.get(name)
}

pub(crate) fn entry_type(entry: &JsonValue) -> Option<&str> {
    entry.get("type").and_then(JsonValue::as_str)
}

fn message_role(entry: &JsonValue) -> Option<&str> {
    entry.get("message")?.get("role")?.as_str()
}

pub(crate) fn is_message_with_role(entry: &JsonValue, role: &str) -> bool {
    entry_type(entry) == Some("message") && message_role(entry) == Some(role)
}

/// Builds a JSON object from `(key, value)` pairs, skipping `None` (JavaScript `undefined` fields).
pub(crate) fn object(pairs: Vec<(&str, Option<JsonValue>)>) -> JsonValue {
    let mut map = JsonMap::new();
    for (key, value) in pairs {
        if let Some(value) = value {
            map.insert(key.to_string(), value);
        }
    }
    JsonValue::Object(map)
}

/// Sets `key` like a spread override `{ ...value, key }`: in place when present, else appended.
fn with_field(value: &JsonValue, key: &str, new: Option<JsonValue>) -> JsonValue {
    let mut out = value.clone();
    if let JsonValue::Object(map) = &mut out {
        match new {
            Some(val) => {
                map.insert(key.to_string(), val);
            }
            None => {
                map.remove(key);
            }
        }
    }
    out
}

/// Which leaf a context walk starts from: the TypeScript `leafId` argument.
#[derive(Clone, Copy, Debug)]
pub enum Leaf<'a> {
    /// `undefined` (or an empty id): the last entry.
    Last,
    /// `null`: before the first entry, so the context is empty.
    Root,
    /// An entry id; an unknown id falls back to the last entry.
    Id(&'a JsonValue),
}

/// Walks parent links from `leaf` to the root (at most `limit` steps); returns the path root-first.
pub(crate) fn walk_to_root<'a>(
    leaf: Option<&'a JsonValue>,
    limit: usize,
    lookup: impl Fn(&IdKey<'_>) -> Option<&'a JsonValue>,
) -> Vec<&'a JsonValue> {
    let mut path = Vec::new();
    let mut current = leaf;

    while let Some(entry) = current {
        // ponytail: upstream loops forever on a parent cycle; stop once the walk exceeds the index.
        if path.len() > limit {
            break;
        }
        path.push(entry);
        current = entry
            .get("parentId")
            .filter(|parent| jsrt::value::truthy(Some(parent)))
            .and_then(|parent| lookup(&IdKey::from_value(Some(parent))));
    }

    path.reverse();
    path
}

/// `buildSessionPath`: the entries from the root to the selected leaf.
pub(crate) fn session_path<'a>(entries: &[&'a JsonValue], leaf: Leaf<'_>) -> Vec<&'a JsonValue> {
    let mut by_id: HashMap<IdKey<'a>, &'a JsonValue> = HashMap::with_capacity(entries.len());
    for &entry in entries {
        by_id.insert(IdKey::from_value(entry.get("id")), entry);
    }

    let start = match leaf {
        Leaf::Root => return Vec::new(),
        Leaf::Id(id) if jsrt::value::truthy(Some(id)) => by_id
            .get(&IdKey::from_value(Some(id)))
            .copied()
            .or(entries.last().copied()),
        _ => entries.last().copied(),
    };

    walk_to_root(start, by_id.len(), |key| by_id.get(key).copied())
}

/// `buildContextEntries`: the active path with the latest compaction first, then the entries it
/// kept (from `firstKeptEntryId`, without system messages), then everything after it.
pub fn build_context_entries<'a>(entries: &'a [JsonValue], leaf: Leaf<'_>) -> Vec<&'a JsonValue> {
    let refs: Vec<&'a JsonValue> = entries.iter().collect();
    context_entries_of_path(session_path(&refs, leaf))
}

fn context_entries_of_path(path: Vec<&JsonValue>) -> Vec<&JsonValue> {
    let Some(compaction) = path
        .iter()
        .rev()
        .copied()
        .find(|entry| entry_type(entry) == Some("compaction"))
    else {
        return path;
    };

    let Some(compaction_idx) = path
        .iter()
        .position(|entry| entry.get("id") == compaction.get("id"))
    else {
        return path;
    };

    let first_kept = compaction.get("firstKeptEntryId");
    let mut out = vec![compaction];
    let mut found = false;

    for entry in &path[..compaction_idx] {
        if entry.get("id") == first_kept {
            found = true;
        }
        if found && !is_message_with_role(entry, "system") {
            out.push(entry);
        }
    }

    out.extend(&path[compaction_idx + 1..]);
    out
}

fn custom_message(entry: &JsonValue) -> JsonValue {
    let content = entry
        .get("content")
        .filter(|val| !val.is_null())
        .cloned()
        .unwrap_or(JsonValue::Array(Vec::new()));

    object(vec![
        ("role", Some("custom".into())),
        ("customType", entry.get("customType").cloned()),
        ("content", Some(content)),
        ("display", entry.get("display").cloned()),
        ("details", entry.get("details").cloned()),
        ("timestamp", Some(js::date_json(entry.get("timestamp")))),
    ])
}

fn message_entry(entry: &JsonValue) -> Vec<JsonValue> {
    let Some(message) = entry.get("message") else {
        return Vec::new();
    };
    let role = message.get("role").and_then(JsonValue::as_str);
    let empty_content = js::nullish(message.get("content"));

    match role {
        Some("system") if empty_content => vec![with_field(message, "content", Some("".into()))],
        Some("user" | "assistant" | "toolResult") if empty_content => {
            vec![with_field(message, "content", Some(JsonValue::Array(Vec::new())))]
        }
        _ => vec![message.clone()],
    }
}

fn compaction_messages(entry: &JsonValue) -> Vec<JsonValue> {
    let summary = object(vec![
        ("role", Some("compactionSummary".into())),
        ("summary", entry.get("summary").cloned()),
        ("tokensBefore", entry.get("tokensBefore").cloned()),
        ("timestamp", Some(js::date_json(entry.get("timestamp")))),
    ]);

    match entry.get("systemMessage") {
        Some(system) if jsrt::value::truthy(Some(system)) => vec![system.clone(), summary],
        _ => vec![summary],
    }
}

/// `sessionEntryToContextMessages`: the messages one entry contributes to model context.
pub fn entry_messages(entry: &JsonValue) -> Vec<JsonValue> {
    match entry_type(entry) {
        Some("message") => message_entry(entry),
        Some("custom_message") => vec![custom_message(entry)],
        Some("branch_summary") if jsrt::value::truthy(entry.get("summary")) => vec![object(vec![
            ("role", Some("branchSummary".into())),
            ("summary", entry.get("summary").cloned()),
            ("fromId", entry.get("fromId").cloned()),
            ("timestamp", Some(js::date_json(entry.get("timestamp")))),
        ])],
        Some("compaction") => compaction_messages(entry),
        _ => Vec::new(),
    }
}

fn text_block(text: &str) -> JsonValue {
    object(vec![
        ("type", Some("text".into())),
        ("text", Some(text.into())),
    ])
}

fn apply_replacement_to_message(message: JsonValue, replacement: &JsonValue) -> JsonValue {
    let role = message.get("role").and_then(JsonValue::as_str);
    if !matches!(role, Some("user" | "assistant" | "toolResult" | "custom")) {
        return message;
    }

    let content = match replacement.get("content") {
        Some(JsonValue::String(text)) if matches!(role, Some("assistant" | "toolResult")) => {
            Some(JsonValue::Array(vec![text_block(text)]))
        }
        other => other.cloned(),
    };

    with_field(&message, "content", content)
}

fn project_entry(entry: &JsonValue, edit: Option<&JsonValue>) -> Vec<JsonValue> {
    let messages = entry_messages(entry);
    let Some(edit) = edit else { return messages };
    let replacement = match edit.get("replacement") {
        Some(JsonValue::Null) => return Vec::new(),
        None => return messages,
        Some(replacement) => replacement,
    };

    messages
        .into_iter()
        .map(|message| apply_replacement_to_message(message, replacement))
        .collect()
}

/// One context entry and the messages it contributes after context edits.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectedEntry<'a> {
    pub source: &'a JsonValue,
    pub messages: Vec<JsonValue>,
}

/// `SessionProjection`: provenance-preserving model context.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionProjection<'a> {
    pub entries: Vec<ProjectedEntry<'a>>,
    pub messages: Vec<JsonValue>,
    /// The latest thinking level on the path (`"off"` by default; `None` when undefined).
    pub thinking_level: Option<JsonValue>,
    /// `{ provider, modelId }` from the latest model change or assistant message.
    pub model: Option<JsonValue>,
}

/// `SessionContext`: what reaches the model.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionContext {
    pub messages: Vec<JsonValue>,
    pub thinking_level: Option<JsonValue>,
    pub model: Option<JsonValue>,
}

fn model_from_entry(entry: &JsonValue) -> Option<JsonValue> {
    match entry_type(entry) {
        Some("model_change") => Some(object(vec![
            ("provider", entry.get("provider").cloned()),
            ("modelId", entry.get("modelId").cloned()),
        ])),
        Some("message") if message_role(entry) == Some("assistant") => {
            let message = entry.get("message")?;
            Some(object(vec![
                ("provider", message.get("provider").cloned()),
                ("modelId", message.get("model").cloned()),
            ]))
        }
        _ => None,
    }
}

fn settings(path: &[&JsonValue]) -> (Option<JsonValue>, Option<JsonValue>) {
    let mut thinking = Some(JsonValue::from("off"));
    let mut model = None;

    for entry in path {
        if entry_type(entry) == Some("thinking_level_change") {
            thinking = entry.get("thinkingLevel").cloned();
        } else if let Some(found) = model_from_entry(entry) {
            model = Some(found);
        }
    }

    (thinking, model)
}

pub(crate) fn context_entries_from_path(path: Vec<&JsonValue>) -> Vec<&JsonValue> {
    context_entries_of_path(path)
}

fn project_context_entries<'a>(context: Vec<&'a JsonValue>) -> Vec<ProjectedEntry<'a>> {
    let mut edits: HashMap<IdKey<'a>, &'a JsonValue> = HashMap::new();
    for &entry in &context {
        if entry_type(entry) == Some("context_edit") {
            edits.insert(IdKey::from_value(entry.get("targetId")), entry);
        }
    }

    context
        .into_iter()
        .enumerate()
        .map(|(idx, source)| {
            let edit = (!edits.is_empty())
                .then(|| edits.get(&IdKey::from_value(source.get("id"))).copied())
                .flatten();
            let messages = if entry_type(source) == Some("compaction") && idx > 0 {
                Vec::new()
            } else {
                project_entry(source, edit)
            };
            ProjectedEntry { source, messages }
        })
        .collect()
}

pub fn build_projected_entries<'a>(
    entries: &'a [JsonValue],
    leaf: Leaf<'_>,
) -> Vec<ProjectedEntry<'a>> {
    let refs: Vec<&'a JsonValue> = entries.iter().collect();
    let path = session_path(&refs, leaf);
    project_context_entries(context_entries_of_path(path))
}

pub fn build_session_projection<'a>(
    entries: &'a [JsonValue],
    leaf: Leaf<'_>,
) -> SessionProjection<'a> {
    let refs: Vec<&'a JsonValue> = entries.iter().collect();
    session_projection_from_path(session_path(&refs, leaf))
}

pub(crate) fn session_projection_from_path<'a>(
    path: Vec<&'a JsonValue>,
) -> SessionProjection<'a> {
    let (thinking_level, model) = settings(&path);
    let projected = project_context_entries(context_entries_of_path(path));
    let messages = projected
        .iter()
        .flat_map(|entry| entry.messages.iter().cloned())
        .collect();

    SessionProjection {
        entries: projected,
        messages,
        thinking_level,
        model,
    }
}

pub(crate) fn session_context_from_path(path: Vec<&JsonValue>) -> SessionContext {
    let (thinking_level, model) = settings(&path);
    let projected = project_context_entries(context_entries_of_path(path));
    let messages = projected
        .into_iter()
        .flat_map(|entry| entry.messages)
        .collect();

    SessionContext {
        messages,
        thinking_level,
        model,
    }
}

pub fn build_session_context(entries: &[JsonValue], leaf: Leaf<'_>) -> SessionContext {
    let refs: Vec<&JsonValue> = entries.iter().collect();
    session_context_from_path(session_path(&refs, leaf))
}

impl From<SessionProjection<'_>> for SessionContext {
    fn from(projection: SessionProjection<'_>) -> Self {
        SessionContext {
            messages: projection.messages,
            thinking_level: projection.thinking_level,
            model: projection.model,
        }
    }
}

fn content_text(content: Option<&JsonValue>) -> String {
    match content {
        Some(JsonValue::String(text)) => text.clone(),
        Some(JsonValue::Array(blocks)) => blocks
            .iter()
            .filter(|block| block.get("type").and_then(JsonValue::as_str) == Some("text"))
            .map(|block| js::join_string(block.get("text")))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn system_messages(messages: &[JsonValue]) -> impl Iterator<Item = &JsonValue> {
    messages
        .iter()
        .filter(|msg| msg.get("role").and_then(JsonValue::as_str) == Some("system"))
}

fn as_array(value: Option<&JsonValue>) -> &[JsonValue] {
    value.and_then(JsonValue::as_array).map_or(&[], Vec::as_slice)
}

/// `getCurrentTools`: tools after replaying every system message's removals and additions.
pub fn current_tools(messages: &[JsonValue]) -> Vec<JsonValue> {
    let mut tools: OrderedMap<IdKey<'_>, &JsonValue> = OrderedMap::new();
    for message in system_messages(messages) {
        for tool in as_array(message.get("toolsRemoved")) {
            tools.shift_remove(&IdKey::from_value(tool.get("name")));
        }
        for tool in as_array(message.get("toolsAdded")) {
            tools.insert(IdKey::from_value(tool.get("name")), tool);
        }
    }
    tools.into_values().cloned().collect()
}

fn apply_section_patch(sections: &mut JsonMap, patch: &JsonMap) {
    for (name, value) in jsrt::json::object_entries(patch) {
        if value.is_null() {
            sections.remove(name);
        } else {
            sections.insert(name.clone(), value.clone());
        }
    }
}

fn apply_system_message(
    message: &JsonValue,
    content: &mut Vec<String>,
    sections: &mut JsonMap,
    timestamp: &mut Option<JsonValue>,
) {
    if timestamp.is_none() && !js::nullish(message.get("timestamp")) {
        *timestamp = message.get("timestamp").cloned();
    }

    let text = content_text(message.get("content"));
    if !text.is_empty() {
        content.push(text);
    }

    if let Some(JsonValue::Object(patch)) = message.get("sections") {
        apply_section_patch(sections, patch);
    }
}

/// `getCurrentSystemMessage`: every system message replayed into one (content appended,
/// sections patched by name, tools resolved). `None` when there is no system state.
pub fn current_system_message(messages: &[JsonValue]) -> Option<JsonValue> {
    let mut content = Vec::new();
    let mut sections = JsonMap::new();
    let mut timestamp: Option<JsonValue> = None;

    for message in system_messages(messages) {
        apply_system_message(message, &mut content, &mut sections, &mut timestamp);
    }

    let tools = current_tools(messages);
    if timestamp.is_none() && tools.is_empty() {
        return None;
    }

    Some(object(vec![
        ("role", Some("system".into())),
        ("content", Some(content.join("\n\n").into())),
        ("sections", (!sections.is_empty()).then_some(JsonValue::Object(sections))),
        ("toolsAdded", (!tools.is_empty()).then_some(JsonValue::Array(tools))),
        ("timestamp", Some(timestamp.unwrap_or_else(|| 0.into()))),
    ]))
}
