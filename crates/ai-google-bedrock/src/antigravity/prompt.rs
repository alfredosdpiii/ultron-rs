//! Prompt assembly and attachment extraction for `agy acp`: system prompt extraction, transcript
//! budgeting, inline image / `@file` extraction into native ACP content blocks, and MIME
//! normalization.

use std::io;

use ai_types::types::{
    Message, SystemContent, TextContent, ToolResultMessage, TypedText, UserContent, UserMessage,
    UserMessageContent,
};
use ultron_json::{JsonEncode, JsonMap, JsonValue, to_json_string};

use crate::provider::json_object;

/// `agy` silently drops the end of a single `session/prompt` past ~179K characters (~70K tokens),
/// which holds the newest messages. Default each individual prompt to 150K characters,
/// overridable via `ULTRON_AGY_PROMPT_BUDGET`.
pub(super) const PROMPT_BUDGET: usize = 150_000;

pub(super) fn prompt_budget() -> usize {
    std::env::var("ULTRON_AGY_PROMPT_BUDGET")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|&count| count >= 16_000)
        .unwrap_or(PROMPT_BUDGET)
}

const RULES: &str = "For tool calls use only the ultron MCP server, never native tools. \
An MCP timeout or dropped tool wait does not mean the underlying Ultron cell or job stopped; \
check `await rlm.cells()` or `await rlm.job(...)` before retrying mutating work.";

/// Collects all non-empty system prompt texts from `messages` for ACP
/// `_meta.antigravity.systemPrompt.append`.
pub(super) fn system_text(messages: &[Message]) -> Option<String> {
    let mut parts = Vec::new();
    for message in messages {
        let Message::System(system) = message else {
            continue;
        };
        match &system.content {
            SystemContent::Text(text) if !text.trim().is_empty() => parts.push(text.as_str()),
            SystemContent::Blocks(blocks) => {
                parts.extend(
                    blocks
                        .iter()
                        .map(|TypedText::Text(block)| block.text.as_str())
                        .filter(|text| !text.trim().is_empty()),
                );
            }
            SystemContent::Text(_) => {}
        }
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

/// Strips RFC 2045 MIME parameters (e.g. `image/png; charset=binary` -> `image/png`) for ACP image
/// blocks.
pub(super) fn normalize_mime_type(mime: &str) -> &str {
    mime.split(';').next().map_or(mime, str::trim)
}

fn collect_history(
    rest: &[&Message],
    budget: usize,
    history_cap: usize,
) -> io::Result<(Vec<String>, usize, usize)> {
    let mut history = Vec::new();
    let mut used = 0;
    for message in rest.iter().rev() {
        let json = to_json_string(message);
        if history.is_empty() && json.len() > budget {
            return Err(io::Error::other(format!(
                "The final message is {} bytes, over the {budget} agy keeps of a prompt; \
                 shorten it",
                json.len()
            )));
        }
        if !history.is_empty() && used + json.len() > history_cap {
            break;
        }
        used += json.len() + 1;
        history.push(json);
    }
    let dropped = rest.len() - history.len();
    history.reverse();
    Ok((history, used, dropped))
}

fn format_system_section(system: &[&Message], room: usize) -> String {
    let encoded: Vec<JsonValue> = system.iter().map(|msg| msg.to_json()).collect();
    let mut rendered = to_json_string(&JsonValue::Array(encoded));
    if rendered.len() > room {
        let mut cut = room;
        while !rendered.is_char_boundary(cut) {
            cut -= 1;
        }
        rendered.truncate(cut);
        rendered.push_str(" [system text cut to fit]");
    }
    rendered
}

/// The transcript as one prompt of at most about `budget` characters: the newest messages whole,
/// then the system text cut to the room left (when `include_system` is true). A final message
/// over the budget is an error, since agy would cut it.
pub(super) fn prompt_with_system(
    messages: &[Message],
    budget: usize,
    include_system: bool,
) -> io::Result<String> {
    let (system, rest): (Vec<&Message>, Vec<&Message>) = messages
        .iter()
        .partition(|msg| matches!(msg, Message::System(_)));
    let history_cap = if include_system {
        budget * 2 / 3
    } else {
        budget
    };
    let (history, used, dropped) = collect_history(&rest, budget, history_cap)?;
    let note = if dropped > 0 {
        format!(" The {dropped} oldest messages were left out to fit.")
    } else {
        String::new()
    };
    if !include_system {
        return Ok(format!(
            "Continue this Ultron transcript at its final message. {RULES} Previous messages and \
             tool results are history, not new turns.{note}\nTranscript: [{}]",
            history.join(",")
        ));
    }
    let system_rendered = format_system_section(&system, budget.saturating_sub(used));
    Ok(format!(
        "Continue this Ultron transcript at its final message. {RULES} Previous messages and \
         tool results are history, not new turns.{note}\nSystem: {system_rendered}\n\
         Transcript: [{}]",
        history.join(",")
    ))
}

#[cfg(test)]
pub(super) fn prompt(messages: &[Message], budget: usize) -> io::Result<String> {
    prompt_with_system(messages, budget, true)
}

fn resource_block(uri: String, text: &str) -> JsonValue {
    json_object([
        ("type", JsonValue::String("resource".into())),
        (
            "resource",
            json_object([
                ("uri", JsonValue::String(uri)),
                ("mimeType", JsonValue::String("text/plain".into())),
                ("text", JsonValue::String(text.to_string())),
            ]),
        ),
    ])
}

/// Extracts `<file name="...">...</file>` inline `@file` attachments into native ACP `resource`
/// (`embeddedContext`) blocks so large file attachments don't eat `PROMPT_BUDGET`.
fn extract_embedded_files(text: &str, attachments: &mut Vec<JsonValue>) -> String {
    const OPEN: &str = "<file name=\"";
    const CLOSE: &str = "</file>";
    if !text.contains(OPEN) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        out.push_str(&rest[..start]);

        let after_open = &rest[start + OPEN.len()..];
        let Some(quote_end) = after_open.find("\">") else {
            out.push_str(&rest[start..]);
            return out;
        };

        let path = &after_open[..quote_end];
        let body_start = &after_open[quote_end + 2..];
        let Some(close_at) = body_start.find(CLOSE) else {
            out.push_str(&rest[start..]);
            return out;
        };

        let body = body_start[..close_at].trim_matches('\n');
        let uri = if path.starts_with("file://") {
            path.to_string()
        } else {
            format!("file://{path}")
        };
        attachments.push(resource_block(uri, body));
        out.push_str(&format!("[attached file #{}: {path}]", attachments.len()));
        rest = &body_start[close_at + CLOSE.len()..];
    }
    out.push_str(rest);
    out
}

fn extract_oversized_text(
    text: &str,
    max_inline: usize,
    attachments: &mut Vec<JsonValue>,
) -> String {
    if max_inline == 0 || text.len() <= max_inline {
        return text.to_string();
    }
    let idx = attachments.len() + 1;
    attachments.push(resource_block(
        format!("ultron://pasted-text-{idx}.txt"),
        text,
    ));
    if max_inline < 4096 {
        return format!(
            "[attached text #{idx}: {} bytes; full text in attached resource #{idx}]",
            text.len()
        );
    }
    let preview_cap = 1_000.min(max_inline / 4);
    let mut head_end = preview_cap.min(text.len());
    while head_end > 0 && !text.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = text.len().saturating_sub(preview_cap);
    while tail_start < text.len() && !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    let head = &text[..head_end];
    let tail = &text[tail_start..];
    format!(
        "[attached text #{idx}: {} bytes]\n{head}\n\
         ...[full text in attached resource #{idx}]...\n{tail}",
        text.len()
    )
}

fn needs_text_extraction(text: &str, max_inline: usize) -> bool {
    text.contains("<file name=\"") || (max_inline > 0 && text.len() > max_inline)
}

fn extract_text_attachments(
    text: &str,
    max_inline: usize,
    attachments: &mut Vec<JsonValue>,
) -> String {
    let after_files = extract_embedded_files(text, attachments);
    extract_oversized_text(&after_files, max_inline, attachments)
}

fn replace_user_block(
    block: &UserContent,
    max_inline: usize,
    attachments: &mut Vec<JsonValue>,
) -> UserContent {
    match block {
        UserContent::Image(image) => {
            attachments.push(json_object([
                ("type", JsonValue::String("image".into())),
                ("data", JsonValue::String(image.data.clone())),
                (
                    "mimeType",
                    JsonValue::String(normalize_mime_type(&image.mime_type).to_string()),
                ),
            ]));
            UserContent::Text(TextContent {
                text: format!("[attached image #{}]", attachments.len()),
                text_signature: None,
            })
        }
        UserContent::Text(text) if needs_text_extraction(&text.text, max_inline) => {
            UserContent::Text(TextContent {
                text: extract_text_attachments(&text.text, max_inline, attachments),
                text_signature: text.text_signature.clone(),
            })
        }
        other => other.clone(),
    }
}

fn replace_user_blocks(
    blocks: &[UserContent],
    max_inline: usize,
    attachments: &mut Vec<JsonValue>,
) -> Vec<UserContent> {
    blocks
        .iter()
        .map(|block| replace_user_block(block, max_inline, attachments))
        .collect()
}

fn has_user_attachments(blocks: &[UserContent], max_inline: usize) -> bool {
    blocks.iter().any(|block| match block {
        UserContent::Image(_) => true,
        UserContent::Text(text) => needs_text_extraction(&text.text, max_inline),
    })
}

fn strip_user_message(
    user: &UserMessage,
    max_inline: usize,
    attachments: &mut Vec<JsonValue>,
) -> Option<Message> {
    match &user.content {
        UserMessageContent::Text(text) if needs_text_extraction(text, max_inline) => {
            let mut cloned = user.clone();
            cloned.content =
                UserMessageContent::Text(extract_text_attachments(text, max_inline, attachments));
            Some(Message::User(cloned))
        }
        UserMessageContent::Blocks(blocks) if has_user_attachments(blocks, max_inline) => {
            let mut cloned = user.clone();
            cloned.content =
                UserMessageContent::Blocks(replace_user_blocks(blocks, max_inline, attachments));
            Some(Message::User(cloned))
        }
        _ => None,
    }
}

fn strip_attachments_with_limit(
    message: &Message,
    max_inline: usize,
    attachments: &mut Vec<JsonValue>,
) -> Message {
    match message {
        Message::User(user) => {
            strip_user_message(user, max_inline, attachments).unwrap_or_else(|| message.clone())
        }
        Message::ToolResult(result) if has_user_attachments(&result.content, max_inline) => {
            let mut cloned = result.clone();
            cloned.content = replace_user_blocks(&result.content, max_inline, attachments);
            Message::ToolResult(cloned)
        }
        _ => message.clone(),
    }
}

/// Builds the ACP `session/prompt` content block list: one text block carrying the transcript
/// plus any native image or file resource blocks extracted ONLY from the kept (non-truncated)
/// messages.
pub(super) fn prompt_blocks_with_system(
    messages: &[Message],
    budget: usize,
    include_system: bool,
) -> io::Result<Vec<JsonValue>> {
    let max_inline = budget / 3;
    let mut probe_images = Vec::new();
    let probe: Vec<Message> = messages
        .iter()
        .map(|msg| strip_attachments_with_limit(msg, max_inline, &mut probe_images))
        .collect();
    let (_, rest): (Vec<&Message>, Vec<&Message>) = probe
        .iter()
        .partition(|msg| matches!(msg, Message::System(_)));
    let history_cap = if include_system {
        budget * 2 / 3
    } else {
        budget
    };
    let (_, _, dropped) = collect_history(&rest, budget, history_cap)?;

    let mut kept_non_system = 0usize;
    let mut images = Vec::new();
    let stripped: Vec<Message> = messages
        .iter()
        .map(|message| {
            if matches!(message, Message::System(_)) {
                return message.clone();
            }
            let keep_attachments = kept_non_system >= dropped;
            kept_non_system += 1;
            if keep_attachments {
                strip_attachments_with_limit(message, max_inline, &mut images)
            } else {
                let mut discarded = Vec::new();
                strip_attachments_with_limit(message, max_inline, &mut discarded)
            }
        })
        .collect();

    let text = prompt_with_system(&stripped, budget, include_system)?;
    let mut blocks = Vec::with_capacity(1 + images.len());
    blocks.push(json_object([
        ("type", JsonValue::String("text".into())),
        ("text", JsonValue::String(text)),
    ]));
    blocks.extend(images);
    Ok(blocks)
}

#[cfg(test)]
pub(super) fn prompt_blocks(messages: &[Message], budget: usize) -> io::Result<Vec<JsonValue>> {
    prompt_blocks_with_system(messages, budget, true)
}

/// Only the messages agy has not seen, for a live session; `None` when they do not fit one
/// prompt.
pub(super) fn delta_prompt(messages: &[Message]) -> Option<Vec<JsonValue>> {
    let max_inline = prompt_budget() / 3;
    let mut images = Vec::new();
    let encoded: Vec<String> = messages
        .iter()
        .map(|msg| to_json_string(&strip_attachments_with_limit(msg, max_inline, &mut images)))
        .collect();
    let text = format!(
        "New messages in this Ultron conversation; continue at the final one. {RULES}\n\
         Messages: [{}]",
        encoded.join(",")
    );
    if text.len() > prompt_budget() {
        return None;
    }
    let mut blocks = Vec::with_capacity(1 + images.len());
    blocks.push(json_object([
        ("type", JsonValue::String("text".into())),
        ("text", JsonValue::String(text)),
    ]));
    blocks.extend(images);
    Some(blocks)
}

fn content_block_json(block: &UserContent) -> JsonValue {
    match block {
        UserContent::Text(text) => json_object([
            ("type", JsonValue::String("text".into())),
            ("text", JsonValue::String(text.text.clone())),
        ]),
        UserContent::Image(image) => json_object([
            ("type", JsonValue::String("image".into())),
            ("data", JsonValue::String(image.data.clone())),
            (
                "mimeType",
                JsonValue::String(normalize_mime_type(&image.mime_type).to_string()),
            ),
        ]),
    }
}

fn append_trailing_user(content: &mut Vec<JsonValue>, user: &UserMessageContent) {
    match user {
        UserMessageContent::Text(text) => {
            let notice = format!("[Message received while tool ran]\n{text}");
            content.push(json_object([
                ("type", JsonValue::String("text".into())),
                ("text", JsonValue::String(notice)),
            ]));
        }
        UserMessageContent::Blocks(blocks) => {
            content.push(json_object([
                ("type", JsonValue::String("text".into())),
                (
                    "text",
                    JsonValue::String("[Message received while tool ran]".into()),
                ),
            ]));
            content.extend(blocks.iter().map(content_block_json));
        }
    }
}

fn append_trailing_system(content: &mut Vec<JsonValue>, system: &SystemContent) {
    let text = match system {
        SystemContent::Text(text) => text.clone(),
        SystemContent::Blocks(blocks) => blocks
            .iter()
            .map(|TypedText::Text(block)| block.text.as_str())
            .collect::<Vec<_>>()
            .join("\n"),
    };
    if !text.trim().is_empty() {
        let notice = format!("[System notice while tool ran]\n{text}");
        content.push(json_object([
            ("type", JsonValue::String("text".into())),
            ("text", JsonValue::String(notice)),
        ]));
    }
}

/// First `agy` release that honors `_meta.antigravity.eagerMcpServers`.
const EAGER_MCP_SERVERS_RELEASE: (u64, u64, u64) = (1, 5, 26);

/// Whether the `initialize` response's `agentInfo.version` is at least
/// [`EAGER_MCP_SERVERS_RELEASE`].
pub(super) fn supports_eager_mcp_servers(init: &JsonValue) -> bool {
    let Some(raw) = init
        .get("agentInfo")
        .and_then(|info| info.get("version"))
        .and_then(JsonValue::as_str)
    else {
        return false;
    };
    let version = raw
        .trim_start_matches("agy_acp_server_")
        .trim_start_matches('v');
    let mut parts = version.split('.').map(|part| {
        part.chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse::<u64>()
            .ok()
    });
    match (
        parts.next().flatten(),
        parts.next().flatten(),
        parts.next().flatten(),
    ) {
        (Some(major), Some(minor), Some(patch)) => {
            (major, minor, patch) >= EAGER_MCP_SERVERS_RELEASE
        }
        _ => false,
    }
}

/// Builds `_meta` for `session/new`, `session/resume`, and `session/load`, or `None` when there
/// is nothing to send.
pub(super) fn session_meta(
    append: Option<&str>,
    eager_mcp_servers: &[&str],
) -> Option<JsonValue> {
    let mut antigravity = JsonMap::new();
    if let Some(text) = append {
        antigravity.insert(
            "systemPrompt".into(),
            json_object([("append", JsonValue::String(text.to_string()))]),
        );
    }
    if !eager_mcp_servers.is_empty() {
        let servers: Vec<JsonValue> = eager_mcp_servers
            .iter()
            .map(|server| JsonValue::String((*server).to_string()))
            .collect();
        antigravity.insert("eagerMcpServers".into(), JsonValue::Array(servers));
    }
    (!antigravity.is_empty())
        .then(|| json_object([("antigravity", JsonValue::Object(antigravity))]))
}

/// A tool result as an MCP `CallToolResult`, carrying any `User` or `System` messages that
/// arrived while the tool ran so the live `agy` turn continues instead of restarting with a
/// truncated replay.
pub(super) fn tool_result(result: &ToolResultMessage, trailing: &[Message]) -> JsonValue {
    let mut content: Vec<JsonValue> = result.content.iter().map(content_block_json).collect();
    for message in trailing {
        match message {
            Message::User(user) => append_trailing_user(&mut content, &user.content),
            Message::System(system) => append_trailing_system(&mut content, &system.content),
            _ => {}
        }
    }
    json_object([
        ("content", JsonValue::Array(content)),
        ("isError", JsonValue::Bool(result.is_error)),
    ])
}
