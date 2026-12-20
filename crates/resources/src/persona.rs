//! The Ultron persona (`"persona": "ultron"` in settings.json): `<agent dir>/personality.md`
//! as a section of the system prompt, and the auto-nudge that continues a root turn which
//! ended by announcing its next step instead of taking it.

use config::keys::{PERSONA_KEY, PERSONA_ULTRON};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use ultron_json::{JsonMap, JsonValue};
use ultron_regex::Regex;

pub const PERSONALITY_FILE: &str = "personality.md";
/// Nudges allowed since the user last sent input.
pub const MAX_NUDGES: u32 = 5;
pub const NUDGE_TEXT: &str = concat!(
    "Continue: take that next step now. End the turn only when the work is done and verified, ",
    "or when you need the user; then ask one direct question."
);

/// Host rules closing the persona section, regardless of `personality.md`.
pub const GUARDRAILS: &str = concat!(
    "Ask the user before an irreversible or outward action ",
    "(pushing, publishing, deploying, deleting data, sending messages, spending money); ",
    "in keep-going mode, while the user is away, skip it and list it for the user in the ",
    "final report instead of asking. Never start a schedule (schedule.every, schedule.at) ",
    "unless the user asked for one."
);

/// The persona section's text: the persona's own text, then [`GUARDRAILS`].
pub fn section_text(personality: &str) -> String {
    format!("{personality}\n\n{GUARDRAILS}")
}

/// Whether the settings' `persona` is `ultron` (any other value, or none, is off).
pub fn enabled(settings: &JsonMap) -> bool {
    settings.get(PERSONA_KEY).and_then(JsonValue::as_str) == Some(PERSONA_ULTRON)
}

pub fn personality_path(agent_dir: &Path) -> PathBuf {
    agent_dir.join(PERSONALITY_FILE)
}

/// The persona's text for the system prompt: `Ok(None)` when empty, `Err(warning)` if unreadable.
pub fn read_personality(agent_dir: &Path) -> Result<Option<String>, String> {
    let path = personality_path(agent_dir);
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let text = text.trim();
            Ok((!text.is_empty()).then(|| text.to_string()))
        }
        Err(error) => Err(format!(
            "persona: cannot read {}: {error}; the persona is not in the system prompt",
            path.display()
        )),
    }
}

fn announce() -> &'static Regex {
    static ANNOUNCE: OnceLock<Regex> = OnceLock::new();
    ANNOUNCE.get_or_init(|| {
        let pattern = concat!(
            r"(?i)\b(next,? I(?:'ll| will)|",
            r"I(?:'ll| will) (?:now|next|then|start|run|add|fix|write|check)|",
            r"then I(?:'ll| will)|let me|next step|going to|about to)\b"
        );
        Regex::new(pattern).expect("the announce pattern compiles")
    })
}

/// Whether the turn made a tool call and its last paragraph announces a next step without asking.
pub fn should_nudge(text: &str, tool_calls: usize) -> bool {
    if tool_calls == 0 || text.is_empty() {
        return false;
    }
    if crate::keep_going::asks(text) {
        return false;
    }
    announce().is_match(text.trim().rsplit("\n\n").next().unwrap_or(""))
}

/// How a root turn ended, for [`decide`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnEnd<'a> {
    pub persona: bool,
    /// The user (or a client) aborted the run.
    pub aborted: bool,
    pub failed: bool,
    /// A user message is queued, or other input waits for the lane.
    pub pending_input: bool,
    /// Tool (`rlm`) calls the turn made.
    pub tool_calls: usize,
    pub text: &'a str,
    /// Nudges since the user last sent input.
    pub nudges: u32,
}

/// Whether the host sends a nudge after this turn.
pub fn decide(end: &TurnEnd) -> bool {
    end.persona
        && !end.aborted
        && !end.failed
        && !end.pending_input
        && end.nudges < MAX_NUDGES
        && should_nudge(end.text, end.tool_calls)
}

/// The nudge chain since the user's last input: how many ran, and what the current run did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Chain {
    pub nudges: u32,
    pub tool_calls: usize,
    pub text: String,
}

impl Chain {
    /// The user sent input: the count starts over.
    pub fn user_input(&mut self) {
        self.nudges = 0;
    }

    /// A run starts: its own calls and text.
    pub fn run_started(&mut self) {
        self.tool_calls = 0;
        self.text.clear();
    }

    /// An assistant message ended: count its tool calls and keep its text when non-empty.
    pub fn assistant_message(&mut self, message: &JsonValue) {
        let blocks = message
            .get("content")
            .and_then(JsonValue::as_array)
            .map_or(&[][..], Vec::as_slice);
        self.tool_calls += blocks
            .iter()
            .filter(|block| block.get("type").and_then(JsonValue::as_str) == Some("toolCall"))
            .count();
        let text = blocks
            .iter()
            .filter(|block| block.get("type").and_then(JsonValue::as_str) == Some("text"))
            .map(|block| block.get("text").and_then(JsonValue::as_str).unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n");
        let text = text.trim();
        if !text.is_empty() {
            self.text = text.to_string();
        }
    }

    /// The run ended: 1-based nudge number if one is due. An abort ends the chain until input.
    pub fn run_ended(
        &mut self,
        persona: bool,
        aborted: bool,
        failed: bool,
        pending_input: bool,
    ) -> Option<u32> {
        if aborted {
            self.nudges = MAX_NUDGES;
        }
        let due = decide(&TurnEnd {
            persona,
            aborted,
            failed,
            pending_input,
            tool_calls: self.tool_calls,
            text: &self.text,
            nudges: self.nudges,
        });
        due.then(|| {
            self.nudges += 1;
            self.nudges
        })
    }
}

/// The nudge as a transcript message: a displayed custom message the model reads as a user message.
pub fn nudge_message(nudge_num: u32, timestamp: i64) -> JsonValue {
    let mut details = JsonMap::new();
    details.insert("nudge".into(), JsonValue::from(nudge_num));
    details.insert("max".into(), JsonValue::from(MAX_NUDGES));

    let mut message = JsonMap::new();
    message.insert("role".into(), JsonValue::from("custom"));
    message.insert(
        "customType".into(),
        JsonValue::from(protocol::custom_types::NUDGE),
    );
    message.insert("content".into(), JsonValue::from(NUDGE_TEXT));
    message.insert("display".into(), JsonValue::from(true));
    message.insert("details".into(), JsonValue::Object(details));
    message.insert("timestamp".into(), JsonValue::from(timestamp));
    JsonValue::Object(message)
}
