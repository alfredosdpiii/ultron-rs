//! Request parameter and tool schema construction for Anthropic Messages requests.

use ai_types::options::StreamOptions;
use ai_types::transcript::{
    current_tools, declared_tools, has_tool_redefinitions, initial_system_message,
    system_message_text, transform_messages,
};
use ai_types::types::{
    AssistantMessage, CacheRetention, Mapped, Message, Model, Tool, TranscriptContext,
};
use ultron_json::{JsonMap, JsonValue};

use super::headers::beta_features;
use super::messages::{convert_messages, to_claude_code_name};
use super::strict::{
    json_schema_tool_parameters,
    resolve_json_schema_strict_sampling,
};
use super::{AnthropicOptions, Compat, fallback_models};

fn cache_control(model: &Model, options: &StreamOptions) -> Option<JsonValue> {
    match options.cache_retention() {
        CacheRetention::None => None,
        CacheRetention::Long if Compat::of(model).long_cache_retention => {
            let mut map = JsonMap::new();
            map.insert("type".into(), JsonValue::from("ephemeral"));
            map.insert("ttl".into(), JsonValue::from("1h"));
            Some(JsonValue::Object(map))
        }
        _ => {
            let mut map = JsonMap::new();
            map.insert("type".into(), JsonValue::from("ephemeral"));
            Some(JsonValue::Object(map))
        }
    }
}

fn empty_json_object() -> JsonValue {
    JsonValue::Object(JsonMap::new())
}

fn empty_json_array() -> JsonValue {
    JsonValue::Array(Vec::new())
}

fn tool_input_schema(parameters: &JsonValue, strict: Option<bool>) -> JsonMap {
    let mut legacy = JsonMap::new();
    legacy.insert("type".into(), JsonValue::from("object"));
    legacy.insert(
        "properties".into(),
        parameters
            .get("properties")
            .filter(|props| !props.is_null())
            .cloned()
            .unwrap_or_else(empty_json_object),
    );
    legacy.insert(
        "required".into(),
        parameters
            .get("required")
            .filter(|req| !req.is_null())
            .cloned()
            .unwrap_or_else(empty_json_array),
    );
    if strict == Some(true) {
        let mut merged = parameters.as_object().cloned().unwrap_or_default();
        for (key, value) in legacy {
            merged.insert(key, value);
        }
        merged
    } else {
        legacy
    }
}

fn convert_tool(
    tool: &Tool,
    oauth: bool,
    eager: bool,
    strict_tools: bool,
    cache_control: Option<&JsonValue>,
) -> Result<JsonValue, String> {
    let strict = resolve_json_schema_strict_sampling(tool, strict_tools)?;
    let parameters = json_schema_tool_parameters(tool, strict)?;
    let input_schema = tool_input_schema(&parameters, strict);

    let mut converted = JsonMap::new();
    let name = if oauth {
        to_claude_code_name(&tool.name)
    } else {
        tool.name.clone()
    };
    converted.insert("name".into(), JsonValue::String(name));
    converted.insert("description".into(), JsonValue::String(tool.description.clone()));
    if eager {
        converted.insert("eager_input_streaming".into(), JsonValue::Bool(true));
    }
    if strict == Some(true) {
        converted.insert("strict".into(), JsonValue::Bool(true));
    }
    converted.insert("input_schema".into(), JsonValue::Object(input_schema));
    if let Some(cache_control) = cache_control {
        converted.insert("cache_control".into(), cache_control.clone());
    }
    Ok(JsonValue::Object(converted))
}

fn convert_tools(
    tools: &[Tool],
    oauth: bool,
    eager: bool,
    strict_tools: bool,
    cache_control: Option<&JsonValue>,
) -> Result<Vec<JsonValue>, String> {
    let mut out = Vec::with_capacity(tools.len());
    for (index, tool) in tools.iter().enumerate() {
        let tool_cache = cache_control.filter(|_| index + 1 == tools.len());
        out.push(convert_tool(tool, oauth, eager, strict_tools, tool_cache)?);
    }
    Ok(out)
}

fn normalize_tool_call_id(id: &str) -> String {
    let replaced: String = id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    replaced.chars().take(64).collect()
}

fn normalize_assistant_tool_call_id(id: &str, _: &AssistantMessage) -> String {
    normalize_tool_call_id(id)
}

fn deferred_tool_placeholder() -> JsonValue {
    let mut schema = JsonMap::new();
    schema.insert("type".into(), JsonValue::from("object"));
    schema.insert("properties".into(), empty_json_object());
    schema.insert("required".into(), empty_json_array());

    let mut placeholder = JsonMap::new();
    placeholder.insert("name".into(), JsonValue::from("__pi_deferred_placeholder__"));
    placeholder.insert(
        "description".into(),
        JsonValue::from("Reserved placeholder. Never available. Never call this."),
    );
    placeholder.insert("input_schema".into(), JsonValue::Object(schema));
    placeholder.insert("defer_loading".into(), JsonValue::Bool(true));
    JsonValue::Object(placeholder)
}

fn has_native_tool_changes(compat: &Compat, initial_tools: &[Tool], messages: &[Message]) -> bool {
    compat.mid_convo_system_messages
        && compat.mid_convo_tool_changes
        && !initial_tools.is_empty()
        && !has_tool_redefinitions(messages)
}

fn effort_system_message(effort: &str) -> JsonValue {
    let mut output_config = JsonMap::new();
    output_config.insert("effort".into(), JsonValue::from(effort));

    let mut message = JsonMap::new();
    message.insert("role".into(), JsonValue::from("system"));
    message.insert("content".into(), empty_json_array());
    message.insert("output_config".into(), JsonValue::Object(output_config));
    JsonValue::Object(message)
}

fn interleave_effort_messages(
    converted: Vec<JsonValue>,
    levels: &[(usize, String)],
    active_effort: &str,
    managed_effort: bool,
) -> Vec<JsonValue> {
    if !managed_effort {
        return converted;
    }
    let mut with_levels = Vec::with_capacity(converted.len() + levels.len() + 1);
    for (index, message) in converted.into_iter().enumerate() {
        if let Some((_, effort)) = levels.iter().find(|(pos, _)| *pos == index) {
            with_levels.push(effort_system_message(effort));
        }
        with_levels.push(message);
    }
    with_levels.push(effort_system_message(active_effort));
    with_levels
}

fn system_text_block(text: &str, cache_control: Option<&JsonValue>) -> JsonValue {
    let mut block = JsonMap::new();
    block.insert("type".into(), JsonValue::from("text"));
    block.insert("text".into(), JsonValue::from(text));
    if let Some(cache_control) = cache_control {
        block.insert("cache_control".into(), cache_control.clone());
    }
    JsonValue::Object(block)
}

fn build_system_prompt(
    oauth: bool,
    initial_text: &str,
    cache_control: Option<&JsonValue>,
) -> Option<JsonValue> {
    if oauth {
        let mut system = vec![system_text_block(
            "You are Claude Code, Anthropic's official CLI for Claude.",
            cache_control,
        )];
        if !initial_text.is_empty() {
            system.push(system_text_block(initial_text, cache_control));
        }
        Some(JsonValue::Array(system))
    } else if !initial_text.is_empty() {
        Some(JsonValue::Array(vec![system_text_block(
            initial_text,
            cache_control,
        )]))
    } else {
        None
    }
}

fn insert_temperature_param(params: &mut JsonMap, compat: &Compat, options: &AnthropicOptions) {
    if let Some(temperature) = options.base.temperature
        && options.thinking_enabled != Some(true)
        && !compat.managed_effort
        && compat.temperature
    {
        params.insert("temperature".into(), JsonValue::from(temperature));
    }
}

fn build_tools_param(
    messages: &[Message],
    initial_tools: &[Tool],
    oauth: bool,
    compat: &Compat,
    native_tool_changes: bool,
    tool_cache_control: Option<&JsonValue>,
) -> Result<Option<JsonValue>, String> {
    if native_tool_changes {
        let initial_names: Vec<&str> = initial_tools.iter().map(|tool| tool.name.as_str()).collect();
        let later: Vec<Tool> = declared_tools(messages)
            .into_iter()
            .filter(|tool| !initial_names.contains(&tool.name.as_str()))
            .collect();
        let mut tools = convert_tools(
            initial_tools,
            oauth,
            compat.eager_tool_input_streaming,
            compat.strict_tools,
            tool_cache_control,
        )?;
        tools.push(deferred_tool_placeholder());
        for mut tool in convert_tools(
            &later,
            oauth,
            compat.eager_tool_input_streaming,
            compat.strict_tools,
            None,
        )? {
            if let Some(object) = tool.as_object_mut() {
                object.insert("defer_loading".into(), JsonValue::Bool(true));
            }
            tools.push(tool);
        }
        return Ok(Some(JsonValue::Array(tools)));
    }

    let tools = current_tools(messages);
    if tools.is_empty() {
        return Ok(None);
    }
    let converted = convert_tools(
        &tools,
        oauth,
        compat.eager_tool_input_streaming,
        compat.strict_tools,
        tool_cache_control,
    )?;
    Ok(Some(JsonValue::Array(converted)))
}

fn thinking_map(kind: &str, budget: Option<u64>, display: Option<&str>) -> JsonMap {
    let mut thinking = JsonMap::new();
    thinking.insert("type".into(), JsonValue::from(kind));
    if let Some(budget) = budget {
        thinking.insert("budget_tokens".into(), JsonValue::from(budget));
    }
    if let Some(display) = display {
        thinking.insert("display".into(), JsonValue::from(display));
    }
    thinking
}

fn effort_config(effort: &str) -> JsonValue {
    let mut output_config = JsonMap::new();
    output_config.insert("effort".into(), JsonValue::from(effort));
    JsonValue::Object(output_config)
}

fn insert_thinking_params(
    params: &mut JsonMap,
    model: &Model,
    compat: &Compat,
    options: &AnthropicOptions,
) {
    let display = options.thinking_display.as_deref().unwrap_or("summarized");
    if compat.managed_effort {
        let mut binding = JsonMap::new();
        binding.insert(
            "prefix_mismatch_behavior".into(),
            JsonValue::from("drop_block"),
        );
        let mut thinking = thinking_map("adaptive", None, Some(display));
        thinking.insert("block_binding".into(), JsonValue::Object(binding));
        params.insert("thinking".into(), JsonValue::Object(thinking));
        params.insert("output_config".into(), effort_config("high"));
    } else if model.reasoning {
        insert_model_thinking_params(params, model, compat, options, display);
    }
}

fn insert_model_thinking_params(
    params: &mut JsonMap,
    model: &Model,
    compat: &Compat,
    options: &AnthropicOptions,
    display: &str,
) {
    if options.thinking_enabled == Some(true) {
        if compat.force_adaptive {
            let thinking = thinking_map("adaptive", None, Some(display));
            params.insert("thinking".into(), JsonValue::Object(thinking));
            if let Some(effort) = options.effort.as_deref().filter(|val| !val.is_empty()) {
                params.insert("output_config".into(), effort_config(effort));
            }
        } else {
            let budget = options
                .thinking_budget_tokens
                .filter(|tokens| *tokens > 0)
                .unwrap_or(1024);
            let thinking = thinking_map("enabled", Some(budget), Some(display));
            params.insert("thinking".into(), JsonValue::Object(thinking));
        }
    } else if options.thinking_enabled == Some(false)
        && model.thinking_level("off") != Mapped::Unsupported
    {
        let thinking = thinking_map("disabled", None, None);
        params.insert("thinking".into(), JsonValue::Object(thinking));
    }
}

fn insert_optional_params(params: &mut JsonMap, model: &Model, options: &AnthropicOptions) {
    if let Some(JsonValue::String(user_id)) = options
        .base
        .metadata
        .as_ref()
        .and_then(|meta| meta.get("user_id"))
    {
        let mut metadata = JsonMap::new();
        metadata.insert("user_id".into(), JsonValue::String(user_id.clone()));
        params.insert("metadata".into(), JsonValue::Object(metadata));
    }
    match &options.tool_choice {
        Some(JsonValue::String(choice)) if !choice.is_empty() => {
            let mut map = JsonMap::new();
            map.insert("type".into(), JsonValue::String(choice.clone()));
            params.insert("tool_choice".into(), JsonValue::Object(map));
        }
        Some(choice @ JsonValue::Object(_)) => {
            params.insert("tool_choice".into(), choice.clone());
        }
        _ => {}
    }
    let fallbacks = fallback_models(model);
    if !fallbacks.is_empty() {
        let models: Vec<JsonValue> = fallbacks
            .iter()
            .map(|entry| {
                let mut map = JsonMap::new();
                map.insert(
                    "model".into(),
                    entry.get("model").cloned().unwrap_or(JsonValue::Null),
                );
                JsonValue::Object(map)
            })
            .collect();
        params.insert("fallbacks".into(), JsonValue::Array(models));
    }
}

/// The request parameters (`buildParams`), `betas` included as upstream passes them to the SDK.
pub(super) fn build_params(
    model: &Model,
    context: &TranscriptContext,
    oauth: bool,
    options: &AnthropicOptions,
    now: i64,
) -> Result<JsonMap, String> {
    let cache_control = cache_control(model, &options.base);
    let compat = Compat::of(model);
    let initial = initial_system_message(&context.messages);
    let initial_text = initial.map_or_else(String::new, system_message_text);
    let normalize = normalize_assistant_tool_call_id;
    let transformed = transform_messages(&context.messages, model, Some(&normalize), now);
    let conversation = if initial.is_some() {
        &transformed[1..]
    } else {
        &transformed[..]
    };
    let initial_tools = initial
        .and_then(|msg| msg.tools_added.clone())
        .unwrap_or_default();
    let native_tool_changes = has_native_tool_changes(&compat, &initial_tools, &context.messages);
    let (converted, levels) = convert_messages(
        conversation,
        oauth,
        cache_control.as_ref(),
        compat.allow_empty_signature,
        compat.managed_effort.then_some(model.provider.as_str()),
        native_tool_changes,
    );
    let active_effort = options.effort.as_deref().unwrap_or("high");
    let betas = beta_features(model, context, oauth, native_tool_changes, options);
    let messages = interleave_effort_messages(converted, &levels, active_effort, compat.managed_effort);

    let mut params = JsonMap::new();
    params.insert("model".into(), JsonValue::String(model.id.clone()));
    params.insert("messages".into(), JsonValue::Array(messages));
    params.insert(
        "max_tokens".into(),
        JsonValue::from(options.base.max_tokens.unwrap_or(model.max_tokens)),
    );
    params.insert("stream".into(), JsonValue::Bool(true));
    if !betas.is_empty() {
        let beta_values: Vec<JsonValue> = betas.into_iter().map(JsonValue::String).collect();
        params.insert("betas".into(), JsonValue::Array(beta_values));
    }
    if let Some(system) = build_system_prompt(oauth, &initial_text, cache_control.as_ref()) {
        params.insert("system".into(), system);
    }
    insert_temperature_param(&mut params, &compat, options);
    let tool_cache_control = cache_control.as_ref().filter(|_| compat.cache_control_on_tools);
    if let Some(tools) = build_tools_param(
        &context.messages,
        &initial_tools,
        oauth,
        &compat,
        native_tool_changes,
        tool_cache_control,
    )? {
        params.insert("tools".into(), tools);
    }
    insert_thinking_params(&mut params, model, &compat, options);
    insert_optional_params(&mut params, model, options);
    Ok(params)
}
