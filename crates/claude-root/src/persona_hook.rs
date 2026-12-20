//! The persona's auto-nudge for `ultron claude` (resources::persona): the server's answer to Claude Code's Stop hook
//! blocks the stop with the nudge text when the turn (read from Claude Code's transcript) made a tool call and ended
//! by announcing its next step, at most [`resources::persona::MAX_NUDGES`] times since the user's last prompt. The
//! same rule and text as the user's Claude Code hook (ultron-persona.py), with nothing installed in ~/.claude.

use ultron_json::{JsonMap as Map, JsonValue as Value};

/// The Stop hook's answer: `{"decision": "block", "reason": <nudge>}` when a nudge is due (counted in `nudges`),
/// else `{}`. `transcript` is Claude Code's JSONL transcript; `stop_hook_active` (a stop that a nudge already
/// continued) does not stop the chain, the cap does.
pub fn stop_answer(persona: bool, transcript: &str, nudges: &mut u32) -> Value {
    if !persona || *nudges >= resources::persona::MAX_NUDGES {
        return json!({});
    }
    let (text, tool_calls) = last_turn(transcript);
    if !resources::persona::should_nudge(&text, tool_calls) {
        return json!({});
    }
    *nudges += 1;
    json!({"decision": "block", "reason": resources::persona::NUDGE_TEXT})
}

/// The transcript a hook input names (`transcript_path`); "" when there is none or it cannot be read.
pub fn transcript_of(input: &Map) -> String {
    input
        .get("transcript_path")
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty())
        .and_then(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_default()
}

/// Every tool call in Claude Code's transcript (JSONL), whatever turn it belongs to.
pub fn tool_calls_total(transcript: &str) -> u64 {
    use crate::json_ext::JsonExt;
    transcript
        .lines()
        .filter_map(|line| ultron_json::parse(line).ok())
        .filter(|entry| entry.at("type").as_str() == Some("assistant"))
        .map(|entry| {
            entry.at("message").at("content").as_array().map_or(0, |blocks| {
                blocks
                    .iter()
                    .filter(|b| b.at("type").as_str() == Some("tool_use"))
                    .count() as u64
            })
        })
        .sum()
}

/// The Stop hook's answer with the session's persona state (resources::keep_going): in keep-going mode a run that
/// did work is continued (`{"decision": "block", "reason": <keep-going nudge>}`) up to the ceiling, where the last
/// nudge asks for the final report; a run that did none ends the mode. Otherwise the persona's own rule applies,
/// with the session's toggle over the settings' `persona` (`global`). `state` and `nudges` are updated.
///
/// A run did work when the transcript's tool calls grew since the last decision (the first decision counts those
/// since the user's prompt), however Claude Code records a blocked stop's reason.
pub fn stop_answer_in(
    state: &mut resources::keep_going::SessionPersona,
    nudges: &mut u32,
    global: bool,
    transcript: &str,
    now: i64,
    limits: resources::keep_going::Limits,
) -> Value {
    use resources::keep_going::{Next, RunEnd, after_run, nudge_text};
    let (text, since_prompt) = last_turn(transcript);
    let total = tool_calls_total(transcript);
    let worked = match state.keep_going.as_ref().and_then(|k| k.tool_calls_seen) {
        Some(seen) => total > seen,
        None => since_prompt > 0,
    };
    let end = RunEnd {
        tool_calls: usize::from(worked),
        text: &text,
        ..RunEnd::default()
    };
    let next = after_run(state, &end, now, limits);
    if let Some(stretch) = state.keep_going.as_mut() {
        stretch.tool_calls_seen = Some(total);
    }
    match next {
        Next::Persona => stop_answer(state.effective(global), transcript, nudges),
        Next::Stop => json!({}),
        Next::Continue { .. } | Next::Final { .. } => {
            if matches!(next, Next::Final { .. }) {
                *nudges = resources::persona::MAX_NUDGES;
            }
            json!({"decision": "block", "reason": nudge_text(&next).unwrap_or_default()})
        }
    }
}

/// The UserPromptSubmit hook's persona part for `prompt`: a whole-prompt toggle (`/persona on|off|auto`,
/// `/keepgoing on|off`) is applied and the prompt is blocked with the new status as its reason (no turn starts);
/// otherwise the prompt is user input ([`SessionPersona::user_input`]): a keep-going phrase starts the mode (a
/// `systemMessage` notice and the start text for the model), other input ends a stretch in progress. `None` for a
/// toggle means the prompt goes on; `Some(answer)` is the whole hook answer.
///
/// [`SessionPersona::user_input`]: resources::keep_going::SessionPersona::user_input
pub fn prompt_toggle(
    state: &mut resources::keep_going::SessionPersona,
    prompt: &str,
    now: i64,
    global: bool,
    limits: resources::keep_going::Limits,
) -> Option<Value> {
    let (command, args) = resources::keep_going::toggle_command(prompt)?;
    let reason = match state.command(command, &args, now, global, limits) {
        Ok(text) | Err(text) => text,
    };
    Some(json!({"decision": "block", "reason": reason}))
}

/// What a prompt that is not a toggle adds to the UserPromptSubmit answer: `(systemMessage, additionalContext)`.
pub fn prompt_input(
    state: &mut resources::keep_going::SessionPersona,
    prompt: &str,
    now: i64,
) -> (Option<String>, Option<String>) {
    let notice = state.user_input(prompt, now);
    let context =
        (notice.is_some() && state.keep_going.is_some()).then(|| resources::keep_going::START_TEXT.to_string());
    (notice, context)
}

/// The hook's `last_turn` over a Claude Code transcript (JSONL): the final assistant text and the tool calls since
/// the last real user prompt. A line that is not JSON makes the whole transcript unreadable (`("", 0)`).
pub fn last_turn(jsonl: &str) -> (String, usize) {
    let mut entries = Vec::new();
    for line in jsonl.lines().filter(|l| !l.trim().is_empty()) {
        match ultron_json::parse(line) {
            Ok(entry) => entries.push(entry),
            Err(_) => return (String::new(), 0),
        }
    }
    use crate::json_ext::JsonExt;
    let (mut text, mut tools) = (String::new(), 0);
    for entry in entries.iter().rev() {
        let content = entry.at("message").at("content");
        if entry.at("type").as_str() == Some("user") {
            let prompt = content.is_string()
                || content
                    .as_array()
                    .is_some_and(|blocks| blocks.iter().any(|b| b.is_object() && b.at("type").as_str() == Some("text")));
            if prompt {
                break;
            }
            continue;
        }
        let Some(blocks) = content.as_array().filter(|_| entry.at("type").as_str() == Some("assistant")) else {
            continue;
        };
        tools += blocks.iter().filter(|b| b.at("type").as_str() == Some("tool_use")).count();
        if text.is_empty() {
            text = blocks
                .iter()
                .filter(|b| b.at("type").as_str() == Some("text"))
                .map(|b| b.at("text").as_str().unwrap_or(""))
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
                .to_string();
        }
    }
    (text, tools)
}
