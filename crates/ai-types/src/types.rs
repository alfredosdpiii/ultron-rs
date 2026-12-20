//! The message, content, usage, stop-reason, tool, model and stream-event model of
//! `packages/ai/src/types.ts`. JSON shapes match TypeScript: camelCase fields, optional fields
//! omitted when absent, and `type`/`role` tags.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Arc;
use ultron_json::{
    JsonDecode, JsonDecodeError, JsonEncode, JsonMap, JsonValue, expect_object,
    impl_json_string_enum, impl_json_struct, optional_field, require_field,
};

/// Pure-std insertion-ordered map replacing `indexmap::IndexMap`.
///
/// Updates preserve original slot position; `shift_remove` preserves the relative order of all
/// remaining entries.
#[derive(Clone, Debug)]
pub struct OrderedMap<K, V> {
    entries: Vec<(K, V)>,
    index: HashMap<K, usize>,
}

impl<K, V> Default for OrderedMap<K, V> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            index: HashMap::new(),
        }
    }
}

impl<K: Eq + Hash + Clone, V> OrderedMap<K, V> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: Vec::with_capacity(capacity),
            index: HashMap::with_capacity(capacity),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn contains_key<Q>(&self, key: &Q) -> bool
    where
        K: std::borrow::Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.index.contains_key(key)
    }

    pub fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        K: std::borrow::Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let &slot = self.index.get(key)?;
        self.entries.get(slot).map(|(_, value)| value)
    }

    pub fn get_mut<Q>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: std::borrow::Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let &slot = self.index.get(key)?;
        self.entries.get_mut(slot).map(|(_, value)| value)
    }

    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        if let Some(&slot) = self.index.get(&key) {
            return Some(std::mem::replace(&mut self.entries[slot].1, value));
        }
        let slot = self.entries.len();
        self.index.insert(key.clone(), slot);
        self.entries.push((key, value));
        None
    }

    pub fn shift_remove<Q>(&mut self, key: &Q) -> Option<V>
    where
        K: std::borrow::Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let slot = self.index.remove(key)?;
        let (_, removed) = self.entries.remove(slot);
        for (updated_slot, (entry_key, _)) in self.entries.iter().enumerate().skip(slot) {
            self.index.insert(entry_key.clone(), updated_slot);
        }
        Some(removed)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.entries.iter().map(|(key, value)| (key, value))
    }

    pub fn keys(&self) -> impl Iterator<Item = &K> {
        self.entries.iter().map(|(key, _)| key)
    }

    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.entries.iter().map(|(_, value)| value)
    }

    pub fn into_values(self) -> impl Iterator<Item = V> {
        self.entries.into_iter().map(|(_, value)| value)
    }
}

impl<K: Eq + Hash + Clone, V: PartialEq> PartialEq for OrderedMap<K, V> {
    fn eq(&self, other: &Self) -> bool {
        if self.len() != other.len() {
            return false;
        }
        self.entries
            .iter()
            .all(|(key, value)| other.get(key) == Some(value))
    }
}

impl<K: Eq + Hash + Clone, V: Eq> Eq for OrderedMap<K, V> {}

impl<K: Eq + Hash + Clone, V> FromIterator<(K, V)> for OrderedMap<K, V> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        let mut map = Self::new();
        for (key, value) in iter {
            map.insert(key, value);
        }
        map
    }
}

impl<K, V> IntoIterator for OrderedMap<K, V> {
    type Item = (K, V);
    type IntoIter = std::vec::IntoIter<(K, V)>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

impl<'a, K, V> IntoIterator for &'a OrderedMap<K, V> {
    type Item = (&'a K, &'a V);
    type IntoIter = std::iter::Map<std::slice::Iter<'a, (K, V)>, fn(&'a (K, V)) -> (&'a K, &'a V)>;

    fn into_iter(self) -> Self::IntoIter {
        fn split_entry<K, V>(entry: &(K, V)) -> (&K, &V) {
            (&entry.0, &entry.1)
        }
        self.entries.iter().map(split_entry::<K, V>)
    }
}

impl<V: JsonEncode> JsonEncode for OrderedMap<String, V> {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::with_capacity(self.len());
        for (key, value) in self.iter() {
            map.insert(key.clone(), value.to_json());
        }
        JsonValue::Object(map)
    }
}

impl<V: JsonDecode> JsonDecode for OrderedMap<String, V> {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        let mut decoded = OrderedMap::with_capacity(object.len());
        for (key, entry) in object.iter() {
            let item = V::from_json(entry).map_err(|error| error.at_field(key))?;
            decoded.insert(key.clone(), item);
        }
        Ok(decoded)
    }
}

fn prepend_tag(tag_key: &str, tag_value: &str, encoded: JsonValue) -> JsonValue {
    let mut map = JsonMap::new();
    map.insert(tag_key.to_string(), JsonValue::String(tag_value.to_string()));
    if let JsonValue::Object(inner) = encoded {
        for (key, value) in inner {
            map.insert(key, value);
        }
    }
    JsonValue::Object(map)
}

fn require_tag<'a>(object: &'a JsonMap, tag_key: &str) -> Result<&'a str, JsonDecodeError> {
    let entry = object
        .get(tag_key)
        .ok_or_else(|| JsonDecodeError::new(format!("missing required field '{tag_key}'")))?;
    entry.as_str().ok_or_else(|| {
        JsonDecodeError::new(format!(
            "expected string for '{tag_key}', got {}",
            entry.kind_name()
        ))
        .at_field(tag_key)
    })
}

fn insert_optional<T: JsonEncode>(map: &mut JsonMap, key: &str, value: &Option<T>) {
    if let Some(inner) = value {
        map.insert(key.to_string(), inner.to_json());
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextContent {
    pub text: String,
    pub text_signature: Option<String>,
}

impl_json_struct!(TextContent {
    required text: "text",
    optional text_signature: "textSignature",
});

#[derive(Clone, Debug, PartialEq)]
pub struct ThinkingContent {
    pub thinking: String,
    pub thinking_signature: Option<String>,
    pub redacted: Option<bool>,
}

impl_json_struct!(ThinkingContent {
    required thinking: "thinking",
    optional thinking_signature: "thinkingSignature",
    optional redacted: "redacted",
});

#[derive(Clone, Debug, PartialEq)]
pub struct ImageContent {
    pub data: String,
    pub mime_type: String,
}

impl_json_struct!(ImageContent {
    required data: "data",
    required mime_type: "mimeType",
});

/// `arguments` is a JSON object by contract, but streamed arguments can parse to any JSON value,
/// as upstream.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: JsonValue,
    pub thought_signature: Option<String>,
    pub namespace: Option<String>,
}

impl_json_struct!(ToolCall {
    required id: "id",
    required name: "name",
    required arguments: "arguments",
    optional thought_signature: "thoughtSignature",
    optional namespace: "namespace",
});

/// Text or image: user and tool-result content.
#[derive(Clone, Debug, PartialEq)]
pub enum UserContent {
    Text(TextContent),
    Image(ImageContent),
}

impl JsonEncode for UserContent {
    fn to_json(&self) -> JsonValue {
        match self {
            UserContent::Text(content) => prepend_tag("type", "text", content.to_json()),
            UserContent::Image(content) => prepend_tag("type", "image", content.to_json()),
        }
    }
}

impl JsonDecode for UserContent {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        match require_tag(object, "type")? {
            "text" => TextContent::from_json(value).map(UserContent::Text),
            "image" => ImageContent::from_json(value).map(UserContent::Image),
            other => Err(JsonDecodeError::new(format!(
                "unknown UserContent type '{other}'"
            ))),
        }
    }
}

/// Text, thinking or a tool call: assistant content.
#[derive(Clone, Debug, PartialEq)]
pub enum AssistantContent {
    Text(TextContent),
    Thinking(ThinkingContent),
    ToolCall(ToolCall),
}

impl JsonEncode for AssistantContent {
    fn to_json(&self) -> JsonValue {
        match self {
            AssistantContent::Text(content) => prepend_tag("type", "text", content.to_json()),
            AssistantContent::Thinking(content) => {
                prepend_tag("type", "thinking", content.to_json())
            }
            AssistantContent::ToolCall(call) => prepend_tag("type", "toolCall", call.to_json()),
        }
    }
}

impl JsonDecode for AssistantContent {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        match require_tag(object, "type")? {
            "text" => TextContent::from_json(value).map(AssistantContent::Text),
            "thinking" => ThinkingContent::from_json(value).map(AssistantContent::Thinking),
            "toolCall" => ToolCall::from_json(value).map(AssistantContent::ToolCall),
            other => Err(JsonDecodeError::new(format!(
                "unknown AssistantContent type '{other}'"
            ))),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cost {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    pub total: f64,
}

impl_json_struct!(Cost {
    required input: "input",
    required output: "output",
    required cache_read: "cacheRead",
    required cache_write: "cacheWrite",
    required total: "total",
});

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// Subset of `cache_write` written with 1h retention (Anthropic only).
    pub cache_write_1h: Option<u64>,
    /// Reasoning tokens, a subset of `output`, when the provider reports them.
    pub reasoning: Option<u64>,
    pub total_tokens: u64,
    pub cost: Cost,
}

impl_json_struct!(Usage {
    required input: "input",
    required output: "output",
    required cache_read: "cacheRead",
    required cache_write: "cacheWrite",
    optional cache_write_1h: "cacheWrite1h",
    optional reasoning: "reasoning",
    required total_tokens: "totalTokens",
    required cost: "cost",
});

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    Pending,
    Stop,
    Length,
    ToolUse,
    Error,
    Aborted,
    Deferred,
}

impl_json_string_enum!(StopReason {
    Pending => "pending",
    Stop => "stop",
    Length => "length",
    ToolUse => "toolUse",
    Error => "error",
    Aborted => "aborted",
    Deferred => "deferred",
});

#[derive(Clone, Debug, PartialEq)]
pub struct DiagnosticErrorInfo {
    pub name: Option<String>,
    pub message: String,
    pub stack: Option<String>,
    pub code: Option<JsonValue>,
}

impl_json_struct!(DiagnosticErrorInfo {
    optional name: "name",
    required message: "message",
    optional stack: "stack",
    optional code: "code",
});

#[derive(Clone, Debug, PartialEq)]
pub struct AssistantMessageDiagnostic {
    pub kind: String,
    pub timestamp: i64,
    pub error: Option<DiagnosticErrorInfo>,
    pub details: Option<JsonMap>,
}

impl_json_struct!(AssistantMessageDiagnostic {
    required kind: "type",
    required timestamp: "timestamp",
    optional error: "error",
    optional details: "details",
});

#[derive(Clone, Debug, PartialEq)]
pub struct DeferredHandle {
    pub provider: String,
    pub model_id: String,
    pub api: String,
    pub id: String,
    pub expires_at: Option<i64>,
    pub poll_after_ms: Option<i64>,
    pub data: Option<JsonValue>,
}

impl_json_struct!(DeferredHandle {
    required provider: "provider",
    required model_id: "modelId",
    required api: "api",
    required id: "id",
    optional expires_at: "expiresAt",
    optional poll_after_ms: "pollAfterMs",
    optional data: "data",
});

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StrictMode {
    Prefer,
    Require,
}

impl_json_string_enum!(StrictMode {
    Prefer => "prefer",
    Require => "require",
});

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GrammarVariants {
    pub openai_lark: Option<String>,
    pub openai_regex: Option<String>,
}

impl_json_struct!(GrammarVariants {
    optional openai_lark: "openai_lark",
    optional openai_regex: "openai_regex",
});

#[derive(Clone, Debug, PartialEq)]
pub enum ConstrainedSamplingConfig {
    JsonSchema { strict: StrictMode },
    Grammar { variants: GrammarVariants },
}

impl JsonEncode for ConstrainedSamplingConfig {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        match self {
            ConstrainedSamplingConfig::JsonSchema { strict } => {
                map.insert("type".to_string(), JsonValue::String("json_schema".into()));
                map.insert("strict".to_string(), strict.to_json());
            }
            ConstrainedSamplingConfig::Grammar { variants } => {
                map.insert("type".to_string(), JsonValue::String("grammar".into()));
                map.insert("variants".to_string(), variants.to_json());
            }
        }
        JsonValue::Object(map)
    }
}

impl JsonDecode for ConstrainedSamplingConfig {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        match require_tag(object, "type")? {
            "json_schema" => Ok(ConstrainedSamplingConfig::JsonSchema {
                strict: require_field(object, "strict")?,
            }),
            "grammar" => Ok(ConstrainedSamplingConfig::Grammar {
                variants: require_field(object, "variants")?,
            }),
            other => Err(JsonDecodeError::new(format!(
                "unknown ConstrainedSamplingConfig type '{other}'"
            ))),
        }
    }
}

/// `constrainedSampling`: `false` or a config.
#[derive(Clone, Debug, PartialEq)]
pub enum ConstrainedSampling {
    Disabled(bool),
    Config(ConstrainedSamplingConfig),
}

impl JsonEncode for ConstrainedSampling {
    fn to_json(&self) -> JsonValue {
        match self {
            ConstrainedSampling::Disabled(flag) => flag.to_json(),
            ConstrainedSampling::Config(config) => config.to_json(),
        }
    }
}

impl JsonDecode for ConstrainedSampling {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        if let Some(flag) = value.as_bool() {
            return Ok(ConstrainedSampling::Disabled(flag));
        }
        ConstrainedSamplingConfig::from_json(value).map(ConstrainedSampling::Config)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tool {
    pub name: String,
    pub description: String,
    pub parameters: JsonValue,
    pub constrained_sampling: Option<ConstrainedSampling>,
}

impl Tool {
    pub fn sampling_config(&self) -> Option<&ConstrainedSamplingConfig> {
        match &self.constrained_sampling {
            Some(ConstrainedSampling::Config(config)) => Some(config),
            _ => None,
        }
    }
}

impl_json_struct!(Tool {
    required name: "name",
    required description: "description",
    required parameters: "parameters",
    optional constrained_sampling: "constrainedSampling",
});

#[derive(Clone, Debug, PartialEq)]
pub struct ToolReference {
    pub name: String,
}

impl_json_struct!(ToolReference {
    required name: "name",
});

/// A `{type: "text", ...}` block where only text is allowed.
#[derive(Clone, Debug, PartialEq)]
pub enum TypedText {
    Text(TextContent),
}

impl JsonEncode for TypedText {
    fn to_json(&self) -> JsonValue {
        let TypedText::Text(content) = self;
        prepend_tag("type", "text", content.to_json())
    }
}

impl JsonDecode for TypedText {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        match require_tag(object, "type")? {
            "text" => TextContent::from_json(value).map(TypedText::Text),
            other => Err(JsonDecodeError::new(format!(
                "expected TypedText type 'text', got '{other}'"
            ))),
        }
    }
}

/// `string | TextContent[]`.
#[derive(Clone, Debug, PartialEq)]
pub enum SystemContent {
    Text(String),
    Blocks(Vec<TypedText>),
}

impl JsonEncode for SystemContent {
    fn to_json(&self) -> JsonValue {
        match self {
            SystemContent::Text(text) => text.to_json(),
            SystemContent::Blocks(blocks) => blocks.to_json(),
        }
    }
}

impl JsonDecode for SystemContent {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        if let Some(text) = value.as_str() {
            return Ok(SystemContent::Text(text.to_string()));
        }
        Vec::<TypedText>::from_json(value).map(SystemContent::Blocks)
    }
}

/// `string | (TextContent | ImageContent)[]`.
#[derive(Clone, Debug, PartialEq)]
pub enum UserMessageContent {
    Text(String),
    Blocks(Vec<UserContent>),
}

impl JsonEncode for UserMessageContent {
    fn to_json(&self) -> JsonValue {
        match self {
            UserMessageContent::Text(text) => text.to_json(),
            UserMessageContent::Blocks(blocks) => blocks.to_json(),
        }
    }
}

impl JsonDecode for UserMessageContent {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        if let Some(text) = value.as_str() {
            return Ok(UserMessageContent::Text(text.to_string()));
        }
        Vec::<UserContent>::from_json(value).map(UserMessageContent::Blocks)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SystemMessage {
    pub content: SystemContent,
    pub sections: Option<OrderedMap<String, Option<String>>>,
    pub tools_added: Option<Vec<Tool>>,
    pub tools_removed: Option<Vec<ToolReference>>,
    pub timestamp: i64,
}

impl JsonEncode for SystemMessage {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("role".to_string(), JsonValue::String("system".into()));
        map.insert("content".to_string(), self.content.to_json());
        insert_optional(&mut map, "sections", &self.sections);
        insert_optional(&mut map, "toolsAdded", &self.tools_added);
        insert_optional(&mut map, "toolsRemoved", &self.tools_removed);
        map.insert("timestamp".to_string(), self.timestamp.to_json());
        JsonValue::Object(map)
    }
}

impl JsonDecode for SystemMessage {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        let role = require_tag(object, "role")?;
        if role != "system" {
            return Err(JsonDecodeError::new(format!(
                "expected role 'system', got '{role}'"
            )));
        }
        Ok(SystemMessage {
            content: require_field(object, "content")?,
            sections: optional_field(object, "sections")?,
            tools_added: optional_field(object, "toolsAdded")?,
            tools_removed: optional_field(object, "toolsRemoved")?,
            timestamp: require_field(object, "timestamp")?,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct UserMessage {
    pub content: UserMessageContent,
    pub timestamp: i64,
}

impl JsonEncode for UserMessage {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("role".to_string(), JsonValue::String("user".into()));
        map.insert("content".to_string(), self.content.to_json());
        map.insert("timestamp".to_string(), self.timestamp.to_json());
        JsonValue::Object(map)
    }
}

impl JsonDecode for UserMessage {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        let role = require_tag(object, "role")?;
        if role != "user" {
            return Err(JsonDecodeError::new(format!(
                "expected role 'user', got '{role}'"
            )));
        }
        Ok(UserMessage {
            content: require_field(object, "content")?,
            timestamp: require_field(object, "timestamp")?,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AssistantMessage {
    pub content: Vec<AssistantContent>,
    pub api: String,
    pub provider: String,
    pub model: String,
    pub response_model: Option<String>,
    pub response_id: Option<String>,
    pub provider_thinking_level: Option<String>,
    pub diagnostics: Option<Vec<AssistantMessageDiagnostic>>,
    pub usage: Usage,
    pub stop_reason: StopReason,
    pub deferred: Option<DeferredHandle>,
    pub error_message: Option<String>,
    pub raw_stop_reason: Option<String>,
    pub end_turn: Option<bool>,
    /// Provider-owned replay state keyed by provider (an Ultron extension; absent in TypeScript
    /// messages).
    pub provider_metadata: Option<JsonMap>,
    pub timestamp: i64,
}

impl AssistantMessage {
    /// The empty in-progress message every provider starts from.
    pub fn pending(model: &Model, timestamp: i64) -> Self {
        AssistantMessage {
            content: Vec::new(),
            api: model.api.clone(),
            provider: model.provider.clone(),
            model: model.id.clone(),
            response_model: None,
            response_id: None,
            provider_thinking_level: None,
            diagnostics: None,
            usage: Usage::default(),
            stop_reason: StopReason::Pending,
            deferred: None,
            error_message: None,
            raw_stop_reason: None,
            end_turn: None,
            provider_metadata: None,
            timestamp,
        }
    }
}

impl JsonEncode for AssistantMessage {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("role".to_string(), JsonValue::String("assistant".into()));
        map.insert("content".to_string(), self.content.to_json());
        map.insert("api".to_string(), self.api.to_json());
        map.insert("provider".to_string(), self.provider.to_json());
        map.insert("model".to_string(), self.model.to_json());
        insert_optional(&mut map, "responseModel", &self.response_model);
        insert_optional(&mut map, "responseId", &self.response_id);
        insert_optional(
            &mut map,
            "providerThinkingLevel",
            &self.provider_thinking_level,
        );
        insert_optional(&mut map, "diagnostics", &self.diagnostics);
        map.insert("usage".to_string(), self.usage.to_json());
        map.insert("stopReason".to_string(), self.stop_reason.to_json());
        insert_optional(&mut map, "deferred", &self.deferred);
        insert_optional(&mut map, "errorMessage", &self.error_message);
        insert_optional(&mut map, "rawStopReason", &self.raw_stop_reason);
        insert_optional(&mut map, "endTurn", &self.end_turn);
        insert_optional(&mut map, "providerMetadata", &self.provider_metadata);
        map.insert("timestamp".to_string(), self.timestamp.to_json());
        JsonValue::Object(map)
    }
}

impl JsonDecode for AssistantMessage {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        let role = require_tag(object, "role")?;
        if role != "assistant" {
            return Err(JsonDecodeError::new(format!(
                "expected role 'assistant', got '{role}'"
            )));
        }

        let content = require_field(object, "content")?;
        let api = require_field(object, "api")?;
        let provider = require_field(object, "provider")?;
        let model = require_field(object, "model")?;

        let response_model = optional_field(object, "responseModel")?;
        let response_id = optional_field(object, "responseId")?;
        let provider_thinking_level = optional_field(object, "providerThinkingLevel")?;
        let diagnostics = optional_field(object, "diagnostics")?;

        let usage = require_field(object, "usage")?;
        let stop_reason = require_field(object, "stopReason")?;
        let deferred = optional_field(object, "deferred")?;
        let error_message = optional_field(object, "errorMessage")?;

        let raw_stop_reason = optional_field(object, "rawStopReason")?;
        let end_turn = optional_field(object, "endTurn")?;
        let provider_metadata = optional_field(object, "providerMetadata")?;
        let timestamp = require_field(object, "timestamp")?;

        Ok(AssistantMessage {
            content,
            api,
            provider,
            model,
            response_model,
            response_id,
            provider_thinking_level,
            diagnostics,
            usage,
            stop_reason,
            deferred,
            error_message,
            raw_stop_reason,
            end_turn,
            provider_metadata,
            timestamp,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolResultMessage {
    pub tool_call_id: String,
    pub tool_name: String,
    pub content: Vec<UserContent>,
    pub details: Option<JsonValue>,
    pub usage: Option<Usage>,
    pub is_error: bool,
    pub timestamp: i64,
}

impl ToolResultMessage {
    pub fn joined_text(&self) -> String {
        self.content
            .iter()
            .filter_map(|block| match block {
                UserContent::Text(text) => Some(text.text.as_str()),
                UserContent::Image(_) => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn has_images(&self) -> bool {
        self.content
            .iter()
            .any(|block| matches!(block, UserContent::Image(_)))
    }
}

impl JsonEncode for ToolResultMessage {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("role".to_string(), JsonValue::String("toolResult".into()));
        map.insert("toolCallId".to_string(), self.tool_call_id.to_json());
        map.insert("toolName".to_string(), self.tool_name.to_json());
        map.insert("content".to_string(), self.content.to_json());
        insert_optional(&mut map, "details", &self.details);
        insert_optional(&mut map, "usage", &self.usage);
        map.insert("isError".to_string(), self.is_error.to_json());
        map.insert("timestamp".to_string(), self.timestamp.to_json());
        JsonValue::Object(map)
    }
}

impl JsonDecode for ToolResultMessage {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        let role = require_tag(object, "role")?;
        if role != "toolResult" {
            return Err(JsonDecodeError::new(format!(
                "expected role 'toolResult', got '{role}'"
            )));
        }
        Ok(ToolResultMessage {
            tool_call_id: require_field(object, "toolCallId")?,
            tool_name: require_field(object, "toolName")?,
            content: require_field(object, "content")?,
            details: optional_field(object, "details")?,
            usage: optional_field(object, "usage")?,
            is_error: require_field(object, "isError")?,
            timestamp: require_field(object, "timestamp")?,
        })
    }
}

/// A transcript message; each variant's struct carries its own `role` tag.
#[derive(Clone, Debug, PartialEq)]
#[expect(
    clippy::large_enum_variant,
    reason = "transcripts are mostly assistant messages; boxing them would cost more than it saves"
)]
pub enum Message {
    System(SystemMessage),
    User(UserMessage),
    Assistant(AssistantMessage),
    ToolResult(ToolResultMessage),
}

impl JsonEncode for Message {
    fn to_json(&self) -> JsonValue {
        match self {
            Message::System(msg) => msg.to_json(),
            Message::User(msg) => msg.to_json(),
            Message::Assistant(msg) => msg.to_json(),
            Message::ToolResult(msg) => msg.to_json(),
        }
    }
}

impl JsonDecode for Message {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        match object.get("role").and_then(JsonValue::as_str) {
            Some("system") => SystemMessage::from_json(value).map(Message::System),
            Some("user") => UserMessage::from_json(value).map(Message::User),
            Some("assistant") => AssistantMessage::from_json(value).map(Message::Assistant),
            Some("toolResult") => ToolResultMessage::from_json(value).map(Message::ToolResult),
            other => Err(JsonDecodeError::new(format!(
                "unknown message role {other:?}"
            ))),
        }
    }
}

impl Message {
    pub fn timestamp(&self) -> i64 {
        match self {
            Message::System(msg) => msg.timestamp,
            Message::User(msg) => msg.timestamp,
            Message::Assistant(msg) => msg.timestamp,
            Message::ToolResult(msg) => msg.timestamp,
        }
    }
}

/// Request input with the `systemPrompt`/`tools` shorthand;
/// [`crate::transcript::normalize_context`] folds them into a leading system message.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Context {
    pub system_prompt: Option<String>,
    pub messages: Vec<Message>,
    pub tools: Option<Vec<Tool>>,
}

impl_json_struct!(Context {
    optional system_prompt: "systemPrompt",
    required messages: "messages",
    optional tools: "tools",
});

/// Normalized provider input: the prompt and tools live in the transcript's system messages.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TranscriptContext {
    pub messages: Vec<Message>,
}

impl_json_struct!(TranscriptContext {
    required messages: "messages",
});

/// One stream event. `partial` is a snapshot of the response so far at the time of the event.
#[derive(Clone, Debug, PartialEq)]
pub enum AssistantMessageEvent {
    Start {
        partial: AssistantMessage,
    },
    TextStart {
        content_index: usize,
        partial: AssistantMessage,
    },
    TextDelta {
        content_index: usize,
        delta: String,
        partial: AssistantMessage,
    },
    TextEnd {
        content_index: usize,
        content: String,
        partial: AssistantMessage,
    },
    ThinkingStart {
        content_index: usize,
        partial: AssistantMessage,
    },
    ThinkingDelta {
        content_index: usize,
        delta: String,
        partial: AssistantMessage,
    },
    ThinkingEnd {
        content_index: usize,
        content: String,
        partial: AssistantMessage,
    },
    ToolCallStart {
        content_index: usize,
        partial: AssistantMessage,
    },
    ToolCallDelta {
        content_index: usize,
        delta: String,
        partial: AssistantMessage,
    },
    ToolCallEnd {
        content_index: usize,
        tool_call: ToolCall,
        partial: AssistantMessage,
    },
    Done {
        reason: StopReason,
        message: AssistantMessage,
    },
    Error {
        reason: StopReason,
        error: AssistantMessage,
    },
}

impl AssistantMessageEvent {
    /// Snapshot of the in-progress message carried by streaming events; `None` on terminal
    /// `Done`/`Error`.
    pub fn partial(&self) -> Option<&AssistantMessage> {
        match self {
            AssistantMessageEvent::Start { partial }
            | AssistantMessageEvent::TextStart { partial, .. }
            | AssistantMessageEvent::TextDelta { partial, .. }
            | AssistantMessageEvent::TextEnd { partial, .. }
            | AssistantMessageEvent::ThinkingStart { partial, .. }
            | AssistantMessageEvent::ThinkingDelta { partial, .. }
            | AssistantMessageEvent::ThinkingEnd { partial, .. }
            | AssistantMessageEvent::ToolCallStart { partial, .. }
            | AssistantMessageEvent::ToolCallDelta { partial, .. }
            | AssistantMessageEvent::ToolCallEnd { partial, .. } => Some(partial),
            AssistantMessageEvent::Done { .. } | AssistantMessageEvent::Error { .. } => None,
        }
    }
}

fn encode_indexed_event(
    event_type: &str,
    content_index: usize,
    extra: Option<(&str, JsonValue)>,
    partial: &AssistantMessage,
) -> JsonValue {
    let mut map = JsonMap::new();
    map.insert("type".to_string(), JsonValue::String(event_type.to_string()));
    map.insert("contentIndex".to_string(), content_index.to_json());
    if let Some((key, value)) = extra {
        map.insert(key.to_string(), value);
    }
    map.insert("partial".to_string(), partial.to_json());
    JsonValue::Object(map)
}

impl JsonEncode for AssistantMessageEvent {
    fn to_json(&self) -> JsonValue {
        match self {
            AssistantMessageEvent::Start { partial } => {
                let mut map = JsonMap::new();
                map.insert("type".to_string(), JsonValue::String("start".into()));
                map.insert("partial".to_string(), partial.to_json());
                JsonValue::Object(map)
            }
            AssistantMessageEvent::TextStart {
                content_index,
                partial,
            } => encode_indexed_event("text_start", *content_index, None, partial),
            AssistantMessageEvent::TextDelta {
                content_index,
                delta,
                partial,
            } => encode_indexed_event(
                "text_delta",
                *content_index,
                Some(("delta", delta.to_json())),
                partial,
            ),
            AssistantMessageEvent::TextEnd {
                content_index,
                content,
                partial,
            } => encode_indexed_event(
                "text_end",
                *content_index,
                Some(("content", content.to_json())),
                partial,
            ),
            AssistantMessageEvent::ThinkingStart {
                content_index,
                partial,
            } => encode_indexed_event("thinking_start", *content_index, None, partial),
            AssistantMessageEvent::ThinkingDelta {
                content_index,
                delta,
                partial,
            } => encode_indexed_event(
                "thinking_delta",
                *content_index,
                Some(("delta", delta.to_json())),
                partial,
            ),
            AssistantMessageEvent::ThinkingEnd {
                content_index,
                content,
                partial,
            } => encode_indexed_event(
                "thinking_end",
                *content_index,
                Some(("content", content.to_json())),
                partial,
            ),
            AssistantMessageEvent::ToolCallStart {
                content_index,
                partial,
            } => encode_indexed_event("toolcall_start", *content_index, None, partial),
            AssistantMessageEvent::ToolCallDelta {
                content_index,
                delta,
                partial,
            } => encode_indexed_event(
                "toolcall_delta",
                *content_index,
                Some(("delta", delta.to_json())),
                partial,
            ),
            AssistantMessageEvent::ToolCallEnd {
                content_index,
                tool_call,
                partial,
            } => {
                let tagged = AssistantContent::ToolCall(tool_call.clone()).to_json();
                encode_indexed_event(
                    "toolcall_end",
                    *content_index,
                    Some(("toolCall", tagged)),
                    partial,
                )
            }
            AssistantMessageEvent::Done { reason, message } => {
                let mut map = JsonMap::new();
                map.insert("type".to_string(), JsonValue::String("done".into()));
                map.insert("reason".to_string(), reason.to_json());
                map.insert("message".to_string(), message.to_json());
                JsonValue::Object(map)
            }
            AssistantMessageEvent::Error { reason, error } => {
                let mut map = JsonMap::new();
                map.insert("type".to_string(), JsonValue::String("error".into()));
                map.insert("reason".to_string(), reason.to_json());
                map.insert("error".to_string(), error.to_json());
                JsonValue::Object(map)
            }
        }
    }
}

fn decode_tagged_tool_call(object: &JsonMap) -> Result<ToolCall, JsonDecodeError> {
    let content: AssistantContent = require_field(object, "toolCall")?;
    match content {
        AssistantContent::ToolCall(call) => Ok(call),
        _ => Err(JsonDecodeError::new("expected a toolCall block").at_field("toolCall")),
    }
}

impl JsonDecode for AssistantMessageEvent {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        match require_tag(object, "type")? {
            "start" => Ok(AssistantMessageEvent::Start {
                partial: require_field(object, "partial")?,
            }),
            "text_start" => Ok(AssistantMessageEvent::TextStart {
                content_index: require_field(object, "contentIndex")?,
                partial: require_field(object, "partial")?,
            }),
            "text_delta" => Ok(AssistantMessageEvent::TextDelta {
                content_index: require_field(object, "contentIndex")?,
                delta: require_field(object, "delta")?,
                partial: require_field(object, "partial")?,
            }),
            "text_end" => Ok(AssistantMessageEvent::TextEnd {
                content_index: require_field(object, "contentIndex")?,
                content: require_field(object, "content")?,
                partial: require_field(object, "partial")?,
            }),
            "thinking_start" => Ok(AssistantMessageEvent::ThinkingStart {
                content_index: require_field(object, "contentIndex")?,
                partial: require_field(object, "partial")?,
            }),
            "thinking_delta" => Ok(AssistantMessageEvent::ThinkingDelta {
                content_index: require_field(object, "contentIndex")?,
                delta: require_field(object, "delta")?,
                partial: require_field(object, "partial")?,
            }),
            "thinking_end" => Ok(AssistantMessageEvent::ThinkingEnd {
                content_index: require_field(object, "contentIndex")?,
                content: require_field(object, "content")?,
                partial: require_field(object, "partial")?,
            }),
            "toolcall_start" => Ok(AssistantMessageEvent::ToolCallStart {
                content_index: require_field(object, "contentIndex")?,
                partial: require_field(object, "partial")?,
            }),
            "toolcall_delta" => Ok(AssistantMessageEvent::ToolCallDelta {
                content_index: require_field(object, "contentIndex")?,
                delta: require_field(object, "delta")?,
                partial: require_field(object, "partial")?,
            }),
            "toolcall_end" => Ok(AssistantMessageEvent::ToolCallEnd {
                content_index: require_field(object, "contentIndex")?,
                tool_call: decode_tagged_tool_call(object)?,
                partial: require_field(object, "partial")?,
            }),
            "done" => Ok(AssistantMessageEvent::Done {
                reason: require_field(object, "reason")?,
                message: require_field(object, "message")?,
            }),
            "error" => Ok(AssistantMessageEvent::Error {
                reason: require_field(object, "reason")?,
                error: require_field(object, "error")?,
            }),
            other => Err(JsonDecodeError::new(format!(
                "unknown AssistantMessageEvent type '{other}'"
            ))),
        }
    }
}

/// Receives each stream event as it happens.
pub type EventSink<'a> = dyn FnMut(&AssistantMessageEvent) + Send + 'a;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheRetention {
    None,
    Short,
    Long,
}

impl_json_string_enum!(CacheRetention {
    None => "none",
    Short => "short",
    Long => "long",
});

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelCostTier {
    pub input_tokens_above: f64,
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

impl_json_struct!(ModelCostTier {
    required input_tokens_above: "inputTokensAbove",
    required input: "input",
    required output: "output",
    required cache_read: "cacheRead",
    required cache_write: "cacheWrite",
});

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelCost {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    pub tiers: Option<Vec<ModelCostTier>>,
}

impl_json_struct!(ModelCost {
    required input: "input",
    required output: "output",
    required cache_read: "cacheRead",
    required cache_write: "cacheWrite",
    optional tiers: "tiers",
});

/// Resolved request-time auth overrides carried on [`RequestConfig`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StoredRequestAuth {
    pub base_url: Option<String>,
    pub headers: Option<OrderedMap<String, Option<String>>>,
    pub env: Option<crate::env::ProviderEnv>,
}

/// Callback resolving a provider's stored OAuth credential at request time.
pub type StoredAuth = Arc<dyn Fn() -> Option<StoredRequestAuth> + Send + Sync>;

/// Lookup callback for `$VAR` / `!command` templates attached to a resolved model.
pub type HeaderLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Per-model request configuration attached by the model registry when a model is resolved.
/// Never serialized because header values may contain secrets.
#[derive(Clone, Default)]
pub struct RequestConfig {
    pub provider: String,
    pub model: String,
    pub provider_headers: Vec<(String, String)>,
    pub model_headers: Vec<(String, String)>,
    pub auth_header: bool,
    pub lookup: Option<HeaderLookup>,
    pub stored_auth: Option<StoredAuth>,
}

impl std::fmt::Debug for RequestConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RequestConfig")
            .field(
                "provider_headers",
                &self
                    .provider_headers
                    .iter()
                    .map(|(key, _)| key)
                    .collect::<Vec<_>>(),
            )
            .field(
                "model_headers",
                &self
                    .model_headers
                    .iter()
                    .map(|(key, _)| key)
                    .collect::<Vec<_>>(),
            )
            .field("auth_header", &self.auth_header)
            .field("stored_auth", &self.stored_auth.is_some())
            .finish()
    }
}

impl PartialEq for RequestConfig {
    fn eq(&self, other: &Self) -> bool {
        (
            &self.provider,
            &self.model,
            &self.provider_headers,
            &self.model_headers,
            self.auth_header,
        ) == (
            &other.provider,
            &other.model,
            &other.provider_headers,
            &other.model_headers,
            other.auth_header,
        )
    }
}

const MODEL_KNOWN_FIELDS: &[&str] = &[
    "id",
    "name",
    "api",
    "provider",
    "baseUrl",
    "reasoning",
    "thinkingLevelMap",
    "input",
    "inputLimits",
    "cost",
    "promptCache",
    "contextWindow",
    "maxTokens",
    "samplingParams",
    "headers",
    "compat",
];

/// A model. `compat` stays a JSON object: each API reads its own keys with upstream's defaults.
#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub id: String,
    pub name: String,
    pub api: String,
    pub provider: String,
    pub base_url: String,
    pub reasoning: bool,
    pub thinking_level_map: Option<OrderedMap<String, Option<String>>>,
    pub input: Vec<String>,
    pub input_limits: Option<JsonValue>,
    pub cost: ModelCost,
    pub prompt_cache: Option<OrderedMap<String, f64>>,
    pub context_window: u64,
    pub max_tokens: u64,
    pub sampling_params: Option<JsonMap>,
    pub headers: Option<OrderedMap<String, String>>,
    pub compat: Option<JsonMap>,
    /// What `models.json` adds to this model's requests, attached when resolved for use. Never
    /// serialized: header values may be secrets.
    pub request: Option<RequestConfig>,
    /// Catalog fields the provider layer does not read; kept so a model round-trips unchanged.
    pub extra: JsonMap,
}

impl JsonEncode for Model {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("id".to_string(), self.id.to_json());
        map.insert("name".to_string(), self.name.to_json());
        map.insert("api".to_string(), self.api.to_json());
        map.insert("provider".to_string(), self.provider.to_json());
        map.insert("baseUrl".to_string(), self.base_url.to_json());

        map.insert("reasoning".to_string(), self.reasoning.to_json());
        insert_optional(&mut map, "thinkingLevelMap", &self.thinking_level_map);
        map.insert("input".to_string(), self.input.to_json());
        insert_optional(&mut map, "inputLimits", &self.input_limits);

        map.insert("cost".to_string(), self.cost.to_json());
        insert_optional(&mut map, "promptCache", &self.prompt_cache);
        map.insert("contextWindow".to_string(), self.context_window.to_json());
        map.insert("maxTokens".to_string(), self.max_tokens.to_json());

        insert_optional(&mut map, "samplingParams", &self.sampling_params);
        insert_optional(&mut map, "headers", &self.headers);
        insert_optional(&mut map, "compat", &self.compat);

        for (key, value) in self.extra.iter() {
            map.insert(key.clone(), value.clone());
        }
        JsonValue::Object(map)
    }
}

impl JsonDecode for Model {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        let mut extra = JsonMap::new();
        for (key, entry) in object.iter() {
            if !MODEL_KNOWN_FIELDS.contains(&key.as_str()) {
                extra.insert(key.clone(), entry.clone());
            }
        }
        let id = require_field(object, "id")?;
        let name = require_field(object, "name")?;
        let api = require_field(object, "api")?;
        let provider = require_field(object, "provider")?;
        let base_url = require_field(object, "baseUrl")?;

        let reasoning = require_field(object, "reasoning")?;
        let thinking_level_map = optional_field(object, "thinkingLevelMap")?;
        let input = require_field(object, "input")?;
        let input_limits = optional_field(object, "inputLimits")?;

        let cost = require_field(object, "cost")?;
        let prompt_cache = optional_field(object, "promptCache")?;
        let context_window = require_field(object, "contextWindow")?;
        let max_tokens = require_field(object, "maxTokens")?;

        let sampling_params = optional_field(object, "samplingParams")?;
        let headers = optional_field(object, "headers")?;
        let compat = optional_field(object, "compat")?;

        Ok(Model {
            id,
            name,
            api,
            provider,
            base_url,
            reasoning,
            thinking_level_map,
            input,
            input_limits,
            cost,
            prompt_cache,
            context_window,
            max_tokens,
            sampling_params,
            headers,
            compat,
            request: None,
            extra,
        })
    }
}

/// The value of `thinkingLevelMap[level]`: absent, `null` (unsupported), or a provider value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mapped<'a> {
    Missing,
    Unsupported,
    Value(&'a str),
}

impl Model {
    pub fn compat_value(&self, key: &str) -> Option<&JsonValue> {
        self.compat.as_ref()?.get(key).filter(|val| !val.is_null())
    }

    pub fn compat_bool(&self, key: &str) -> Option<bool> {
        self.compat_value(key)?.as_bool()
    }

    pub fn compat_str(&self, key: &str) -> Option<&str> {
        self.compat_value(key)?.as_str()
    }

    pub fn supports_images(&self) -> bool {
        self.input.iter().any(|kind| kind == "image")
    }

    pub fn thinking_level(&self, level: &str) -> Mapped<'_> {
        match self
            .thinking_level_map
            .as_ref()
            .and_then(|map| map.get(&level.to_string()))
        {
            None => Mapped::Missing,
            Some(None) => Mapped::Unsupported,
            Some(Some(value)) => Mapped::Value(value),
        }
    }

    /// `thinkingLevelMap?.[level] ?? level`.
    pub fn mapped_or<'a>(&'a self, level: &'a str) -> &'a str {
        match self.thinking_level(level) {
            Mapped::Value(value) => value,
            _ => level,
        }
    }
}

/// Fill `usage.cost` from the model's rates: the highest tier whose threshold the total input
/// exceeds applies to the whole request; 1h cache writes cost twice the base input rate.
pub fn calculate_cost(model: &Model, usage: &mut Usage) {
    let input_tokens = (usage.input + usage.cache_read + usage.cache_write) as f64;
    let base = ModelCostTier {
        input_tokens_above: -1.0,
        input: model.cost.input,
        output: model.cost.output,
        cache_read: model.cost.cache_read,
        cache_write: model.cost.cache_write,
    };

    let mut rates = &base;
    let mut matched = -1.0;
    for tier in model.cost.tiers.iter().flatten() {
        if input_tokens > tier.input_tokens_above && tier.input_tokens_above > matched {
            rates = tier;
            matched = tier.input_tokens_above;
        }
    }

    let long_write = usage.cache_write_1h.unwrap_or(0) as f64;
    let short_write = usage.cache_write as f64 - long_write;
    let cost = &mut usage.cost;
    cost.input = (rates.input / 1_000_000.0) * usage.input as f64;
    cost.output = (rates.output / 1_000_000.0) * usage.output as f64;
    cost.cache_read = (rates.cache_read / 1_000_000.0) * usage.cache_read as f64;
    cost.cache_write =
        (rates.cache_write * short_write + rates.input * 2.0 * long_write) / 1_000_000.0;
    cost.total = cost.input + cost.output + cost.cache_read + cost.cache_write;
}

pub fn supported_thinking_levels(model: &Model) -> Vec<&'static str> {
    if !model.reasoning {
        return vec!["off"];
    }
    model_scope::THINKING_LEVELS
        .into_iter()
        .filter(|level| match model.thinking_level(level) {
            Mapped::Unsupported => false,
            Mapped::Missing => !matches!(*level, "xhigh" | "max"),
            Mapped::Value(_) => true,
        })
        .collect()
}

/// The requested level if supported, else the nearest supported level above it, else below it.
pub fn clamp_thinking_level(model: &Model, level: &str) -> &'static str {
    let available = supported_thinking_levels(model);
    let first = available.first().copied().unwrap_or("off");
    if let Some(found) = available.iter().find(|candidate| **candidate == level) {
        return found;
    }

    let Some(requested) = model_scope::THINKING_LEVELS
        .iter()
        .position(|candidate| *candidate == level)
    else {
        return first;
    };

    let above = model_scope::THINKING_LEVELS[requested..]
        .iter()
        .find(|candidate| available.contains(candidate));
    let below = model_scope::THINKING_LEVELS[..requested]
        .iter()
        .rev()
        .find(|candidate| available.contains(candidate));
    above.or(below).copied().unwrap_or(first)
}
