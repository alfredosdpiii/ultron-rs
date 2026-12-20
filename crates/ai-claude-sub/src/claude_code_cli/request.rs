//! Prompt rendering, payload construction, and CLI argument/environment planning for `claude -p`.

use super::probe::ClaudeCliCapabilities;
use super::{
    ClaudeCodeOptions,
    Env,
    MAX_SYSTEM_PROMPT_ARG_CHARS,
    NEUTRAL_SYSTEM_PROMPT,
};
use crate::json_ext::{json_obj, set_field};
use ai_types::transcript::{current_system_message, system_message_text};
use ai_types::types::{
    AssistantContent, Mapped, Message, Model, TranscriptContext, UserContent, UserMessageContent,
};
use ultron_json::{JsonMap, JsonValue};

fn push_text(blocks: &mut Vec<JsonValue>, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = blocks.last_mut()
        && last.get("type").and_then(JsonValue::as_str) == Some("text")
    {
        let existing = last
            .get("text")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        let joined = format!("{existing}{text}");
        set_field(last, "text", JsonValue::from(joined));
        return;
    }
    blocks.push(json_obj([
        ("type", JsonValue::from("text")),
        ("text", JsonValue::from(text)),
    ]));
}

fn image_block(image: &ai_types::types::ImageContent) -> JsonValue {
    let source = json_obj([
        ("type", JsonValue::from("base64")),
        ("media_type", JsonValue::from(image.mime_type.as_str())),
        ("data", JsonValue::from(image.data.as_str())),
    ]);
    json_obj([("type", JsonValue::from("image")), ("source", source)])
}

fn push_content(blocks: &mut Vec<JsonValue>, content: &[UserContent], images: bool) {
    for part in content {
        match part {
            UserContent::Text(text) => push_text(blocks, &text.text),
            UserContent::Image(image) if images => blocks.push(image_block(image)),
            UserContent::Image(_) => {
                push_text(blocks, "[image omitted: this model takes text only]");
            }
        }
    }
}

fn push_user(blocks: &mut Vec<JsonValue>, content: &UserMessageContent, images: bool) {
    match content {
        UserMessageContent::Text(text) => push_text(blocks, text),
        UserMessageContent::Blocks(parts) => push_content(blocks, parts, images),
    }
}

fn format_assistant_parts(assistant: &ai_types::types::AssistantMessage) -> String {
    assistant
        .content
        .iter()
        .filter_map(|part| match part {
            AssistantContent::Text(text) => Some(text.text.clone()),
            AssistantContent::ToolCall(call) => Some(format!(
                "[tool call {} (id {}): {}]",
                call.name,
                call.id,
                jsrt::json::stringify(&call.arguments)
            )),
            AssistantContent::Thinking(_) => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Renders one user turn directly, or a multi-turn conversation as an XML-delimited transcript.
pub fn render_claude_code_prompt(messages: &[Message], images: bool) -> Vec<JsonValue> {
    let turns: Vec<&Message> = messages
        .iter()
        .filter(|msg| !matches!(msg, Message::System(_)))
        .collect();
    let mut blocks = Vec::new();
    if let [Message::User(user)] = turns.as_slice() {
        push_user(&mut blocks, &user.content, images);
        if blocks.is_empty() {
            push_text(&mut blocks, "(empty message)");
        }
        return blocks;
    }

    push_text(&mut blocks, "<conversation>\n");
    for message in turns {
        match message {
            Message::User(user) => {
                push_text(&mut blocks, "<user>\n");
                push_user(&mut blocks, &user.content, images);
                push_text(&mut blocks, "\n</user>\n");
            }
            Message::Assistant(assistant) => {
                let body = format_assistant_parts(assistant);
                push_text(&mut blocks, &format!("<assistant>\n{body}\n</assistant>\n"));
            }
            Message::ToolResult(result) => {
                let error_attr = if result.is_error { " error=\"true\"" } else { "" };
                push_text(
                    &mut blocks,
                    &format!(
                        "<tool_result name=\"{}\" id=\"{}\"{error_attr}>\n",
                        result.tool_name, result.tool_call_id
                    ),
                );
                push_content(&mut blocks, &result.content, images);
                push_text(&mut blocks, "\n</tool_result>\n");
            }
            Message::System(_) => {}
        }
    }
    push_text(
        &mut blocks,
        concat!(
            "</conversation>\n\nYou are the assistant in the conversation above. ",
            "Write the assistant's next reply to the latest user message; ",
            "reply with that text only.",
        ),
    );
    blocks
}

/// Request payload exposed to `on_payload`.
pub(super) fn payload(
    model: &Model,
    context: &TranscriptContext,
    options: &ClaudeCodeOptions,
) -> JsonValue {
    let system = current_system_message(&context.messages)
        .map_or_else(String::new, |msg| system_message_text(&msg));
    let max_tokens = options
        .base
        .base
        .max_tokens
        .unwrap_or(model.max_tokens)
        .min(model.max_tokens);

    let mut map = JsonMap::new();
    map.insert("model".into(), JsonValue::from(model.id.as_str()));
    map.insert("system".into(), JsonValue::from(system));
    map.insert(
        "content".into(),
        JsonValue::Array(render_claude_code_prompt(
            &context.messages,
            model.supports_images(),
        )),
    );
    map.insert("max_tokens".into(), JsonValue::from(max_tokens));

    if let Some(schema) = options.json_schema.as_ref().filter(|val| val.is_object()) {
        map.insert("json_schema".into(), schema.clone());
    }
    if let Some(effort) = effort_for(model, options.base.reasoning.as_deref()) {
        map.insert("effort".into(), JsonValue::from(effort));
    }
    JsonValue::Object(map)
}

fn effort_for(model: &Model, level: Option<&str>) -> Option<String> {
    let level = level?;
    if !model.reasoning {
        return None;
    }
    match model.thinking_level(level) {
        Mapped::Unsupported => None,
        Mapped::Value(value) => Some(value.to_string()),
        Mapped::Missing => Some(level.to_string()),
    }
}

pub(super) struct TempPromptFile(pub(super) std::path::PathBuf);

impl Drop for TempPromptFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn write_temp_system_prompt(system: &str) -> std::io::Result<TempPromptFile> {
    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = jsrt::fs::temp_dir().join(format!(
        "ultron-claude-sys-{}-{seq}.txt",
        std::process::id()
    ));
    std::fs::write(&path, system)?;
    Ok(TempPromptFile(path))
}

pub(super) struct PlannedRequest {
    pub(super) args: Vec<String>,
    pub(super) env: Env,
    pub(super) message: JsonValue,
    pub(super) structured: bool,
    pub(super) system_prompt_file: Option<TempPromptFile>,
}

fn resolve_system_prompt(
    mut system: String,
    content: &mut Vec<JsonValue>,
    capabilities: &ClaudeCliCapabilities,
    is_resume: bool,
) -> (String, Option<TempPromptFile>) {
    if system.is_empty() {
        system = NEUTRAL_SYSTEM_PROMPT.into();
    }
    if is_resume || system.encode_utf16().count() <= MAX_SYSTEM_PROMPT_ARG_CHARS {
        return (system, None);
    }
    if capabilities.flags.contains("--system-prompt-file")
        && let Ok(file) = write_temp_system_prompt(&system)
    {
        return (system, Some(file));
    }
    content.insert(
        0,
        json_obj([
            ("type", JsonValue::from("text")),
            (
                "text",
                JsonValue::from(format!("<instructions>\n{system}\n</instructions>\n\n")),
            ),
        ]),
    );
    (NEUTRAL_SYSTEM_PROMPT.into(), None)
}

fn resolve_schema_mode<'a>(
    payload: &'a JsonValue,
    content: &mut Vec<JsonValue>,
    capabilities: &ClaudeCliCapabilities,
    use_schema_flag: bool,
) -> Result<(Option<&'a JsonValue>, bool), String> {
    let schema = payload.get("json_schema").filter(|val| !val.is_null());
    let is_object_schema = schema.is_some_and(|val| {
        val.is_object() && val.get("type").and_then(JsonValue::as_str) == Some("object")
    });
    let structured = is_object_schema && use_schema_flag;

    if structured && !capabilities.flags.contains("--json-schema") {
        let ver = &capabilities.version;
        return Err(format!(
            concat!(
                "claude-code provider: this request needs --json-schema, ",
                "which the installed Claude Code CLI ({}) does not list in `claude --help`.",
            ),
            ver,
        ));
    }

    if let Some(schema) = schema
        && !structured
    {
        let serialized = jsrt::json::stringify(schema);
        push_text(
            content,
            &format!(
                concat!(
                    "\n\nReply with only one JSON value (no prose, no code fences) ",
                    "that satisfies this JSON schema: {}",
                ),
                serialized,
            ),
        );
    }
    Ok((schema, structured))
}

struct CliArgSpec<'a> {
    model_id: &'a str,
    resume_id: Option<&'a str>,
    create_id: Option<&'a str>,
    system: &'a str,
    system_prompt_file: Option<&'a TempPromptFile>,
    effort: Option<&'a str>,
    structured_schema: Option<&'a JsonValue>,
}

fn build_cli_args(spec: &CliArgSpec<'_>) -> Vec<String> {
    let mut args: Vec<String> = [
        "--print",
        "--output-format=stream-json",
        "--input-format=stream-json",
        "--verbose",
        "--include-partial-messages",
        "--tools=",
        "--strict-mcp-config",
        "--mcp-config={\"mcpServers\":{}}",
        "--setting-sources=",
        "--permission-prompts=none",
        "--disable-slash-commands",
    ]
    .iter()
    .map(std::string::ToString::to_string)
    .collect();

    if let Some(session_id) = spec.resume_id {
        args.push(format!("--resume={session_id}"));
    } else if let Some(session_id) = spec.create_id {
        args.push(format!("--session-id={session_id}"));
    } else {
        args.push("--no-session-persistence".into());
    }

    args.push(format!("--model={}", spec.model_id));
    if spec.resume_id.is_none() {
        if let Some(file) = spec.system_prompt_file {
            args.push("--system-prompt-file".into());
            args.push(file.0.to_string_lossy().into_owned());
        } else {
            args.push(format!("--system-prompt={}", spec.system));
        }
    }

    args.push(match spec.effort {
        Some(effort) => format!("--effort={effort}"),
        None => "--settings={\"alwaysThinkingEnabled\":false}".into(),
    });

    if let Some(schema) = spec.structured_schema {
        args.push(format!("--json-schema={}", jsrt::json::stringify(schema)));
    }
    args
}

fn build_request_env(base_env: &Env, max_tokens: Option<u64>, default_max_tokens: u64) -> Env {
    let mut env = base_env.clone();
    let extra = [
        ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1"),
        ("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "1"),
    ];
    for (key, value) in crate::claude_subscription::process::ALWAYS_QUIET
        .iter()
        .chain(crate::claude_subscription::process::CALLER_IDENTITY)
        .chain(&extra)
    {
        env.insert((*key).into(), (*value).into());
    }
    crate::claude_subscription::process::reap_orphaned_refresh_lock(&env);
    if let Some(max_tokens) = max_tokens
        && max_tokens > 0
        && max_tokens != default_max_tokens
    {
        env.insert(
            "CLAUDE_CODE_MAX_OUTPUT_TOKENS".into(),
            max_tokens.to_string(),
        );
    }
    env
}

pub(super) fn plan_request(
    model: &Model,
    payload: &JsonValue,
    base_env: &Env,
    default_max_tokens: u64,
    capabilities: &ClaudeCliCapabilities,
    use_schema_flag: bool,
    session_id: Option<&str>,
) -> Result<PlannedRequest, String> {
    let mut content: Vec<JsonValue> = payload
        .get("content")
        .and_then(JsonValue::as_array)
        .cloned()
        .unwrap_or_default();
    let resume_id = session_id
        .and_then(|raw| raw.strip_prefix("resume:"))
        .filter(|raw| !raw.is_empty());
    let create_id = session_id
        .and_then(|raw| raw.strip_prefix("create:"))
        .filter(|raw| !raw.is_empty());

    let raw_system = payload
        .get("system")
        .and_then(JsonValue::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let (system, system_prompt_file) = resolve_system_prompt(
        raw_system,
        &mut content,
        capabilities,
        resume_id.is_some(),
    );
    let (schema, structured) =
        resolve_schema_mode(payload, &mut content, capabilities, use_schema_flag)?;

    let effort = payload
        .get("effort")
        .and_then(JsonValue::as_str)
        .filter(|val| !val.is_empty());
    if effort.is_some() && !capabilities.flags.contains("--effort") {
        let ver = &capabilities.version;
        return Err(format!(
            concat!(
                "claude-code provider: a thinking level needs --effort, ",
                "which the installed Claude Code CLI ({}) does not list in `claude --help`.",
            ),
            ver,
        ));
    }

    let model_id = payload
        .get("model")
        .and_then(JsonValue::as_str)
        .filter(|val| !val.is_empty())
        .unwrap_or(&model.id);
    let args = build_cli_args(&CliArgSpec {
        model_id,
        resume_id,
        create_id,
        system: &system,
        system_prompt_file: system_prompt_file.as_ref(),
        effort,
        structured_schema: structured.then_some(schema).flatten(),
    });
    let max_tokens = payload.get("max_tokens").and_then(JsonValue::as_u64);
    let env = build_request_env(base_env, max_tokens, default_max_tokens);

    let message = json_obj([
        ("type", JsonValue::from("user")),
        (
            "message",
            json_obj([
                ("role", JsonValue::from("user")),
                ("content", JsonValue::Array(content)),
            ]),
        ),
    ]);
    Ok(PlannedRequest {
        args,
        env,
        message,
        structured,
        system_prompt_file,
    })
}
