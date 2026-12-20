//! The user's `models.json` (`coding-agent/src/core/model-config.ts`): one immutable,
//! credential-blind load with the upstream error strings and schema validation.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use ultron_json::{JsonMap, JsonValue, parse};

/// One immutable load of `models.json`: raw provider objects in JS property order and any error.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelConfig {
    providers: JsonMap,
    error: Option<String>,
}

impl ModelConfig {
    /// Loads `models.json`, expanding `~` against `$HOME`.
    pub fn load(models_json_path: Option<&str>) -> Self {
        let home = std::env::var_os("HOME").map_or_else(PathBuf::new, PathBuf::from);
        Self::load_with_home(models_json_path, &home)
    }

    /// Loads `models.json` with an explicit home directory for `~` expansion.
    pub fn load_with_home(models_json_path: Option<&str>, home: &Path) -> Self {
        let Some(input) = models_json_path.filter(|path| !path.is_empty()) else {
            return Self::default();
        };
        let path = normalize_path(input, home);
        let shown = path.display().to_string();

        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == ErrorKind::NotFound => return Self::default(),
            Err(err) => {
                return Self::failed(format!(
                    "Failed to load models.json: {}\n\nFile: {shown}",
                    node_fs_error(&err, &shown)
                ));
            }
        };

        let text = String::from_utf8_lossy(&bytes);
        let stripped = text.strip_prefix('\u{feff}').unwrap_or(&text);
        let parsed = match parse(&strip_json_comments(stripped)) {
            Ok(value) => js_order(jsrt::json::normalize_numbers(value)),
            Err(err) => {
                return Self::failed(format!(
                    "Failed to parse models.json: {err}\n\nFile: {shown}"
                ));
            }
        };

        let mut errors = Vec::new();
        if !validate(&models_config_schema(), &parsed, "", &mut errors) {
            let list = errors
                .iter()
                .map(|err| format!("  - {}: {}", err.path, err.message))
                .collect::<Vec<_>>()
                .join("\n");
            let list = if list.is_empty() {
                "Unknown schema error".to_owned()
            } else {
                list
            };
            return Self::failed(format!(
                "Invalid models.json schema:\n{list}\n\nFile: {shown}"
            ));
        }

        let providers = parsed
            .get("providers")
            .and_then(JsonValue::as_object)
            .cloned()
            .unwrap_or_default();
        Self {
            providers,
            error: None,
        }
    }

    fn failed(error: String) -> Self {
        Self {
            providers: JsonMap::new(),
            error: Some(error),
        }
    }

    pub fn provider(&self, provider_id: &str) -> Option<&JsonValue> {
        self.providers.get(provider_id)
    }

    pub fn provider_ids(&self) -> Vec<&str> {
        self.providers.keys().map(String::as_str).collect()
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
}

/// Warning `ultron --list-models` prints when `models.json` failed to load.
pub fn models_json_warning(error: &str) -> String {
    format!("Warning: errors loading models.json:\n{error}")
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = input.get(index + 1..index + 3)?;
            let value = u8::from_str_radix(hex, 16).ok()?;
            decoded.push(value);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

fn file_url_to_path(input: &str) -> Option<PathBuf> {
    let rest = input.strip_prefix("file://")?;
    let path_part = rest.strip_prefix("localhost").unwrap_or(rest);
    if !path_part.starts_with('/') {
        return None;
    }
    let without_query = path_part.split(['?', '#']).next().unwrap_or(path_part);
    percent_decode(without_query).map(PathBuf::from)
}

fn normalize_path(input: &str, home: &Path) -> PathBuf {
    if input == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = input.strip_prefix("~/") {
        return home.join(rest);
    }
    if input.starts_with("file://")
        && let Some(path) = file_url_to_path(input)
    {
        return path;
    }
    PathBuf::from(input)
}

const ERRNO_EISDIR: i32 = 21;
const ERRNO_EACCES: i32 = 13;
const ERRNO_ENOTDIR: i32 = 20;
const ERRNO_ELOOP: i32 = 40;
const ERRNO_ENAMETOOLONG: i32 = 36;

fn node_fs_error(error: &std::io::Error, path: &str) -> String {
    let (code, description, syscall) = match error.raw_os_error() {
        Some(ERRNO_EISDIR) => ("EISDIR", "illegal operation on a directory", "read"),
        Some(ERRNO_EACCES) => ("EACCES", "permission denied", "open"),
        Some(ERRNO_ENOTDIR) => ("ENOTDIR", "not a directory", "open"),
        Some(ERRNO_ELOOP) => ("ELOOP", "too many symbolic links encountered", "open"),
        Some(ERRNO_ENAMETOOLONG) => ("ENAMETOOLONG", "name too long", "open"),
        _ => return error.to_string(),
    };
    format!("{code}: {description}, {syscall} '{path}'")
}

/// Drops `//` line comments and trailing commas before `}`/`]`, preserving string literals.
pub fn strip_json_comments(input: &str) -> String {
    let without_comments = scan_json_text(input, |chars, index, output| {
        if chars[index] == '/' && chars.get(index + 1) == Some(&'/') {
            return Some(skip_to_newline(chars, index));
        }
        let _ = output;
        None
    });
    scan_json_text(&without_comments, |chars, index, output| {
        let close = trailing_comma_close(chars, index)?;
        output.extend(&chars[index + 1..=close]);
        Some(close + 1)
    })
}

fn scan_json_text(
    input: &str,
    on_token: impl Fn(&[char], usize, &mut String) -> Option<usize>,
) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut output = String::with_capacity(input.len());
    let mut index = 0;

    while index < chars.len() {
        if let Some(end) = string_literal_end(&chars, index) {
            output.extend(&chars[index..end]);
            index = end;
        } else if let Some(next) = on_token(&chars, index, &mut output) {
            index = next;
        } else {
            output.push(chars[index]);
            index += 1;
        }
    }
    output
}

fn skip_to_newline(chars: &[char], mut index: usize) -> usize {
    while index < chars.len() && chars[index] != '\n' {
        index += 1;
    }
    index
}

fn trailing_comma_close(chars: &[char], index: usize) -> Option<usize> {
    if chars[index] != ',' {
        return None;
    }
    let mut cursor = index + 1;
    while cursor < chars.len() && jsrt::string::is_space(chars[cursor]) {
        cursor += 1;
    }
    matches!(chars.get(cursor), Some('}' | ']')).then_some(cursor)
}

fn string_literal_end(chars: &[char], start: usize) -> Option<usize> {
    if chars.get(start) != Some(&'"') {
        return None;
    }
    let mut index = start + 1;
    loop {
        match *chars.get(index)? {
            '"' => return Some(index + 1),
            '\\' => match chars.get(index + 1) {
                Some(ch) if !is_line_terminator(*ch) => index += 2,
                _ => return None,
            },
            _ => index += 1,
        }
    }
}

fn is_line_terminator(ch: char) -> bool {
    matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn array_index(key: &str) -> Option<u32> {
    if key.is_empty()
        || (key.len() > 1 && key.starts_with('0'))
        || !key.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    key.parse::<u64>()
        .ok()
        .filter(|num| *num < u64::from(u32::MAX))
        .map(|num| num as u32)
}

/// Reorders every object's keys the way a JavaScript object enumerates them.
pub fn js_order(value: JsonValue) -> JsonValue {
    match value {
        JsonValue::Array(items) => JsonValue::Array(items.into_iter().map(js_order).collect()),
        JsonValue::Object(map) => {
            let mut entries: Vec<(String, JsonValue)> = map
                .into_iter()
                .map(|(key, val)| (key, js_order(val)))
                .collect();
            entries.sort_by_key(|(key, _)| array_index(key).map_or((1, 0), |idx| (0, idx)));
            let mut ordered = JsonMap::with_capacity(entries.len());
            for (key, val) in entries {
                ordered.insert(key, val);
            }
            JsonValue::Object(ordered)
        }
        other => other,
    }
}

enum Schema {
    Unknown,
    Str {
        min_length: Option<usize>,
    },
    Literal(&'static str),
    Num {
        exclusive_minimum: Option<f64>,
    },
    Int {
        minimum: Option<f64>,
        maximum: Option<f64>,
    },
    Bool,
    Null,
    Obj(Vec<(&'static str, bool, Schema)>),
    Record(Box<Schema>),
    Array {
        items: Box<Schema>,
        max_items: Option<usize>,
    },
    AnyOf(Vec<Schema>),
}

struct SchemaError {
    path: String,
    message: String,
}

const MAX_ERRORS: usize = 8;

fn push_error(errors: &mut Vec<SchemaError>, instance_path: &str, message: String) {
    if errors.len() < MAX_ERRORS {
        errors.push(SchemaError {
            path: display_path(instance_path),
            message,
        });
    }
}

fn display_path(instance_path: &str) -> String {
    let path = instance_path
        .strip_prefix('/')
        .unwrap_or(instance_path)
        .replace('/', ".");
    if path.is_empty() {
        "root".into()
    } else {
        path
    }
}

fn push_type_error(errors: &mut Vec<SchemaError>, path: &str, name: &str) -> bool {
    push_error(errors, path, format!("must be {name}"));
    false
}

fn check_type(ok: bool, errors: &mut Vec<SchemaError>, path: &str, name: &str) -> bool {
    if ok {
        true
    } else {
        push_type_error(errors, path, name)
    }
}

fn validate(schema: &Schema, value: &JsonValue, path: &str, errors: &mut Vec<SchemaError>) -> bool {
    if errors.len() >= MAX_ERRORS {
        return false;
    }
    match schema {
        Schema::Obj(properties) => validate_obj(properties, value, path, errors),
        Schema::Record(inner) => validate_record(inner, value, path, errors),
        Schema::Array { items, max_items } => validate_array(items, *max_items, value, path, errors),
        Schema::AnyOf(options) => validate_any_of(options, value, path, errors),
        scalar => validate_scalar(scalar, value, path, errors),
    }
}

fn validate_scalar(
    schema: &Schema,
    value: &JsonValue,
    path: &str,
    errors: &mut Vec<SchemaError>,
) -> bool {
    match schema {
        Schema::Unknown => true,
        Schema::Bool => check_type(value.is_boolean(), errors, path, "boolean"),
        Schema::Null => check_type(value.is_null(), errors, path, "null"),
        Schema::Str { min_length } => validate_str(*min_length, value, path, errors),
        Schema::Literal(constant) => validate_literal(constant, value, path, errors),
        Schema::Num { exclusive_minimum } => validate_num(*exclusive_minimum, value, path, errors),
        Schema::Int { minimum, maximum } => validate_int(*minimum, *maximum, value, path, errors),
        _ => true,
    }
}

fn validate_str(
    min_length: Option<usize>,
    value: &JsonValue,
    path: &str,
    errors: &mut Vec<SchemaError>,
) -> bool {
    let Some(text) = value.as_str() else {
        return push_type_error(errors, path, "string");
    };
    match min_length {
        Some(min) if text.encode_utf16().count() < min => {
            push_error(errors, path, format!("must not have fewer than {min} characters"));
            false
        }
        _ => true,
    }
}

fn validate_literal(
    constant: &str,
    value: &JsonValue,
    path: &str,
    errors: &mut Vec<SchemaError>,
) -> bool {
    let typed = check_type(value.is_string(), errors, path, "string");
    let equal = value.as_str() == Some(constant);
    if !equal {
        push_error(errors, path, "must be equal to constant".into());
    }
    typed && equal
}

fn validate_num(
    exclusive_minimum: Option<f64>,
    value: &JsonValue,
    path: &str,
    errors: &mut Vec<SchemaError>,
) -> bool {
    let Some(num) = value.as_f64() else {
        return push_type_error(errors, path, "number");
    };
    match exclusive_minimum {
        Some(limit) if num <= limit => {
            push_error(
                errors,
                path,
                format!("must be > {}", jsrt::number::to_string(limit)),
            );
            false
        }
        _ => true,
    }
}

fn validate_int(
    minimum: Option<f64>,
    maximum: Option<f64>,
    value: &JsonValue,
    path: &str,
    errors: &mut Vec<SchemaError>,
) -> bool {
    let Some(num) = value.as_f64() else {
        return push_type_error(errors, path, "integer");
    };
    let mut valid = check_type(num.fract() == 0.0, errors, path, "integer");
    if let Some(limit) = maximum
        && num > limit
    {
        push_error(
            errors,
            path,
            format!("must be <= {}", jsrt::number::to_string(limit)),
        );
        valid = false;
    }
    if let Some(limit) = minimum
        && num < limit
    {
        push_error(
            errors,
            path,
            format!("must be >= {}", jsrt::number::to_string(limit)),
        );
        valid = false;
    }
    valid
}

fn report_missing_properties(missing: &[&str], path: &str, errors: &mut Vec<SchemaError>) -> bool {
    let Some(first) = missing.first() else {
        return true;
    };
    let shown = if path.is_empty() {
        (*first).to_owned()
    } else {
        format!("{}.{first}", display_path(path))
    };
    if errors.len() < MAX_ERRORS {
        errors.push(SchemaError {
            path: shown,
            message: format!("must have required properties {}", missing.join(", ")),
        });
    }
    false
}

fn validate_obj(
    properties: &[(&'static str, bool, Schema)],
    value: &JsonValue,
    path: &str,
    errors: &mut Vec<SchemaError>,
) -> bool {
    let Some(map) = value.as_object() else {
        return push_type_error(errors, path, "object");
    };
    let missing: Vec<&str> = properties
        .iter()
        .filter(|(key, required, _)| *required && !map.contains_key(key))
        .map(|(key, ..)| *key)
        .collect();
    let mut valid = report_missing_properties(&missing, path, errors);
    for (key, _, schema) in properties {
        if let Some(child) = map.get(key) {
            valid &= validate(schema, child, &format!("{path}/{key}"), errors);
        }
    }
    valid
}

fn validate_record(
    schema: &Schema,
    value: &JsonValue,
    path: &str,
    errors: &mut Vec<SchemaError>,
) -> bool {
    let Some(map) = value.as_object() else {
        return push_type_error(errors, path, "object");
    };
    let mut valid = true;
    for (key, child) in map.iter() {
        if key.chars().any(is_line_terminator) {
            continue;
        }
        valid &= validate(schema, child, &format!("{path}/{key}"), errors);
    }
    valid
}

fn validate_array(
    items: &Schema,
    max_items: Option<usize>,
    value: &JsonValue,
    path: &str,
    errors: &mut Vec<SchemaError>,
) -> bool {
    let Some(list) = value.as_array() else {
        return push_type_error(errors, path, "array");
    };
    let mut valid = true;
    for (index, item) in list.iter().enumerate() {
        valid &= validate(items, item, &format!("{path}/{index}"), errors);
    }
    if let Some(max) = max_items
        && list.len() > max
    {
        push_error(errors, path, format!("must not have more than {max} items"));
        valid = false;
    }
    valid
}

fn validate_any_of(
    options: &[Schema],
    value: &JsonValue,
    path: &str,
    errors: &mut Vec<SchemaError>,
) -> bool {
    let mut failed = Vec::new();
    for option in options {
        let mut branch = Vec::new();
        if validate(option, value, path, &mut branch) {
            return true;
        }
        failed.push(branch);
    }
    for error in failed.into_iter().flatten() {
        if errors.len() < MAX_ERRORS {
            errors.push(error);
        }
    }
    push_error(errors, path, "must match a schema in anyOf".into());
    false
}

fn opt(key: &'static str, schema: Schema) -> (&'static str, bool, Schema) {
    (key, false, schema)
}

fn req(key: &'static str, schema: Schema) -> (&'static str, bool, Schema) {
    (key, true, schema)
}

fn string_schema() -> Schema {
    Schema::Str { min_length: None }
}

fn non_empty_schema() -> Schema {
    Schema::Str {
        min_length: Some(1),
    }
}

fn number_schema() -> Schema {
    Schema::Num {
        exclusive_minimum: None,
    }
}

fn int_schema(minimum: Option<f64>, maximum: Option<f64>) -> Schema {
    Schema::Int { minimum, maximum }
}

fn array_schema(items: Schema) -> Schema {
    Schema::Array {
        items: Box::new(items),
        max_items: None,
    }
}

fn literals_schema(values: &[&'static str]) -> Schema {
    Schema::AnyOf(values.iter().map(|val| Schema::Literal(val)).collect())
}

fn record_schema(schema: Schema) -> Schema {
    Schema::Record(Box::new(schema))
}

fn bool_fields(keys: &[&'static str]) -> Vec<(&'static str, bool, Schema)> {
    keys.iter().map(|key| opt(key, Schema::Bool)).collect()
}

fn percentile_cutoffs() -> Schema {
    Schema::Obj(vec![
        opt("p50", number_schema()),
        opt("p75", number_schema()),
        opt("p90", number_schema()),
        opt("p99", number_schema()),
    ])
}

fn open_router_routing() -> Schema {
    let num_or_string = || Schema::AnyOf(vec![number_schema(), string_schema()]);
    let num_or_cutoffs = || Schema::AnyOf(vec![number_schema(), percentile_cutoffs()]);
    let sort_schema = Schema::AnyOf(vec![
        string_schema(),
        Schema::Obj(vec![
            opt("by", string_schema()),
            opt("partition", Schema::AnyOf(vec![string_schema(), Schema::Null])),
        ]),
    ]);
    let max_price_schema = Schema::Obj(vec![
        opt("prompt", num_or_string()),
        opt("completion", num_or_string()),
        opt("image", num_or_string()),
        opt("audio", num_or_string()),
        opt("request", num_or_string()),
    ]);

    Schema::Obj(vec![
        opt("allow_fallbacks", Schema::Bool),
        opt("require_parameters", Schema::Bool),
        opt("data_collection", literals_schema(&["deny", "allow"])),
        opt("zdr", Schema::Bool),
        opt("enforce_distillable_text", Schema::Bool),

        opt("order", array_schema(string_schema())),
        opt("only", array_schema(string_schema())),
        opt("ignore", array_schema(string_schema())),
        opt("quantizations", array_schema(string_schema())),

        opt("sort", sort_schema),
        opt("max_price", max_price_schema),
        opt("preferred_min_throughput", num_or_cutoffs()),
        opt("preferred_max_latency", num_or_cutoffs()),
    ])
}

fn chat_template_kwargs() -> Schema {
    record_schema(Schema::AnyOf(vec![
        Schema::AnyOf(vec![string_schema(), number_schema(), Schema::Bool, Schema::Null]),
        Schema::Obj(vec![
            req("$var", literals_schema(&["thinking.enabled", "thinking.effort"])),
            opt("omitWhenOff", Schema::Bool),
        ]),
    ]))
}

fn session_affinity_format() -> Schema {
    literals_schema(&["openai", "openai-nosession", "openrouter"])
}

fn cost_rates(mut head: Vec<(&'static str, bool, Schema)>) -> Vec<(&'static str, bool, Schema)> {
    head.extend(["input", "output", "cacheRead", "cacheWrite"].map(|key| req(key, number_schema())));
    head
}

fn cost_tier() -> Schema {
    Schema::Obj(cost_rates(vec![req("inputTokensAbove", number_schema())]))
}

fn model_cost() -> Schema {
    let mut fields = cost_rates(Vec::new());
    fields.push(opt("tiers", array_schema(cost_tier())));
    Schema::Obj(fields)
}

fn completions_compat() -> Schema {
    let mut fields = bool_fields(&[
        "supportsStore",
        "supportsDeveloperRole",
        "supportsReasoningEffort",
        "supportsTemperature",
        "supportsUsageInStreaming",
        "supportsFinishReason",
    ]);
    fields.push(opt(
        "maxTokensField",
        literals_schema(&["max_completion_tokens", "max_tokens"]),
    ));
    fields.extend(bool_fields(&[
        "requiresToolResultName",
        "requiresAssistantAfterToolResult",
        "requiresThinkingAsText",
        "requiresReasoningContentOnAssistantMessages",
        "requiresDoneMarker",
    ]));
    fields.push(opt(
        "thinkingFormat",
        literals_schema(&[
            "openai",
            "openrouter",
            "together",
            "baseten",
            "deepseek",
            "zai",
            "qwen",
            "chat-template",
            "qwen-chat-template",
            "string-thinking",
            "ant-ling",
        ]),
    ));
    fields.push(opt("chatTemplateKwargs", chat_template_kwargs()));
    fields.push(opt("chatTemplateArgs", chat_template_kwargs()));
    fields.push(opt("cacheControlFormat", Schema::Literal("anthropic")));
    fields.push(opt("openRouterRouting", open_router_routing()));
    fields.push(opt(
        "vercelGatewayRouting",
        Schema::Obj(vec![
            opt("only", array_schema(string_schema())),
            opt("order", array_schema(string_schema())),
        ]),
    ));
    fields.extend(bool_fields(&[
        "supportsOpenAIGrammarTools",
        "supportsStrictMode",
        "sendSessionAffinityHeaders",
    ]));
    fields.push(opt("sessionAffinityFormat", session_affinity_format()));
    fields.push(opt("supportsLongCacheRetention", Schema::Bool));
    fields.push(opt("vllmPriority", number_schema()));
    Schema::Obj(fields)
}

fn responses_compat() -> Schema {
    Schema::Obj(vec![
        opt("supportsDeveloperRole", Schema::Bool),
        opt("sessionAffinityFormat", session_affinity_format()),
        opt("supportsLongCacheRetention", Schema::Bool),
        opt("supportsStrictMode", Schema::Bool),
        opt("supportsOpenAIGrammarTools", Schema::Bool),
        opt("supportsMaxOutputTokens", Schema::Bool),
    ])
}

fn anthropic_compat() -> Schema {
    let mut fields = bool_fields(&[
        "supportsEagerToolInputStreaming",
        "supportsLongCacheRetention",
        "sendSessionAffinityHeaders",
        "supportsCacheControlOnTools",
        "supportsTemperature",
        "forceAdaptiveThinking",
        "allowEmptySignature",
        "supportsStrictTools",
        "supportsMidConvoEffort",
    ]);
    fields.push(opt(
        "allowedFallbackModels",
        Schema::Array {
            items: Box::new(Schema::Obj(vec![
                req("provider", non_empty_schema()),
                req("model", non_empty_schema()),
                req("cost", model_cost()),
            ])),
            max_items: Some(3),
        },
    ));
    Schema::Obj(fields)
}

fn provider_compat() -> Schema {
    Schema::AnyOf(vec![
        completions_compat(),
        responses_compat(),
        anthropic_compat(),
    ])
}

fn thinking_level_map() -> Schema {
    Schema::Obj(
        model_scope::THINKING_LEVELS
            .map(|level| opt(level, Schema::AnyOf(vec![string_schema(), Schema::Null])))
            .into(),
    )
}

fn input_kinds() -> Schema {
    array_schema(literals_schema(&["text", "image"]))
}

fn image_resize_limits() -> Schema {
    let positive = || int_schema(Some(1.0), None);
    Schema::Obj(vec![
        opt("maxWidth", positive()),
        opt("maxHeight", positive()),
        opt("maxBytes", positive()),
        opt("jpegQuality", int_schema(Some(1.0), Some(100.0))),
    ])
}

fn input_limits() -> Schema {
    let positive = || int_schema(Some(1.0), None);
    let images = Schema::Obj(vec![
        opt("resize", image_resize_limits()),
        opt("maxPerMessage", positive()),
        opt("maxPerRequest", positive()),
    ]);
    Schema::Obj(vec![
        opt("maxRequestBytes", positive()),
        opt("images", images),
    ])
}

fn prompt_cache() -> Schema {
    let positive = || Schema::Num {
        exclusive_minimum: Some(0.0),
    };
    Schema::Obj(vec![opt("short", positive()), opt("long", positive())])
}

fn model_definition() -> Schema {
    Schema::Obj(vec![
        req("id", non_empty_schema()),
        opt("name", non_empty_schema()),
        opt("api", non_empty_schema()),
        opt("baseUrl", non_empty_schema()),

        opt("reasoning", Schema::Bool),
        opt("thinkingLevelMap", thinking_level_map()),
        opt("input", input_kinds()),
        opt("inputLimits", input_limits()),

        opt("cost", model_cost()),
        opt("promptCache", prompt_cache()),
        opt("contextWindow", number_schema()),
        opt("maxTokens", number_schema()),

        opt("samplingParams", record_schema(Schema::Unknown)),
        opt("headers", record_schema(string_schema())),
        opt("compat", provider_compat()),
    ])
}

fn model_override() -> Schema {
    let mut cost: Vec<_> = ["input", "output", "cacheRead", "cacheWrite"]
        .map(|key| opt(key, number_schema()))
        .into();
    cost.push(opt("tiers", array_schema(cost_tier())));

    Schema::Obj(vec![
        opt("name", non_empty_schema()),
        opt("reasoning", Schema::Bool),
        opt("thinkingLevelMap", thinking_level_map()),

        opt("input", input_kinds()),
        opt("inputLimits", input_limits()),
        opt("cost", Schema::Obj(cost)),
        opt("promptCache", prompt_cache()),

        opt("contextWindow", number_schema()),
        opt("maxTokens", number_schema()),
        opt("samplingParams", record_schema(Schema::Unknown)),
        opt("headers", record_schema(string_schema())),
        opt("compat", provider_compat()),
    ])
}

fn models_config_schema() -> Schema {
    let provider = Schema::Obj(vec![
        opt("name", non_empty_schema()),
        opt("baseUrl", non_empty_schema()),
        opt("apiKey", non_empty_schema()),
        opt("api", non_empty_schema()),
        opt("oauth", Schema::Literal("radius")),
        opt("headers", record_schema(string_schema())),
        opt("compat", provider_compat()),
        opt("authHeader", Schema::Bool),
        opt("models", array_schema(model_definition())),
        opt("modelOverrides", record_schema(model_override())),
    ]);
    Schema::Obj(vec![req("providers", record_schema(provider))])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ai-catalog-config-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn strip_comments_and_commas() {
        let raw = r#"{
            // comment
            "url": "https://example.com//keep",
            "list": [1, 2,],
        }"#;
        let cleaned = strip_json_comments(raw);
        let parsed = parse(&cleaned).expect("cleaned json parses");
        assert_eq!(
            parsed.get("url").and_then(JsonValue::as_str),
            Some("https://example.com//keep")
        );
    }

    #[test]
    fn load_valid_and_invalid_models_json() {
        let dir = temp_dir("valid");
        let file = dir.join("models.json");
        fs::write(
            &file,
            r#"{
                // custom provider
                "providers": {
                    "custom": {
                        "baseUrl": "https://api.example.com/v1",
                        "api": "openai-completions",
                        "models": [{ "id": "m1" }],
                    }
                }
            }"#,
        )
        .expect("write valid file");

        let loaded = ModelConfig::load_with_home(file.to_str(), &dir);
        assert_eq!(loaded.error(), None);
        assert_eq!(loaded.provider_ids(), vec!["custom"]);

        fs::write(&file, r#"{"providers": {"bad": {"authHeader": "nope"}}}"#).expect("write bad");
        let invalid = ModelConfig::load_with_home(file.to_str(), &dir);
        let err = invalid.error().expect("schema error");
        assert!(err.contains("Invalid models.json schema:"));
        assert!(err.contains("providers.bad.authHeader: must be boolean"));
        assert!(models_json_warning(err).starts_with("Warning: errors loading models.json:\n"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_file_is_empty() {
        let dir = temp_dir("missing");
        let missing = dir.join("does-not-exist.json");
        let loaded = ModelConfig::load_with_home(missing.to_str(), &dir);
        assert_eq!(loaded.error(), None);
        assert!(loaded.provider_ids().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn js_order_sorts_indices() {
        let parsed = parse(r#"{"b": 1, "10": 2, "2": 3, "a": 4, "0": 5}"#).expect("parse");
        let ordered = js_order(parsed);
        let keys: Vec<&str> = ordered
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, vec!["0", "2", "10", "b", "a"]);
    }
}
