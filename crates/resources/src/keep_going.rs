//! Per-session persona toggle and keep-going mode (Rust-only, no TypeScript reference).
//!
//! - The session's toggle (`on`, `off`, `auto`) overrides the global `persona` setting.
//! - A prompt asking the agent to keep working unattended ([`trigger`]) turns the persona on and
//!   starts keep-going mode.
//! - Keep-going mode ([`after_run`]) continues runs that made an `rlm` call without the 5-nudge
//!   cap, ending on a report without `rlm` calls, user input, abort, or the ceiling ([`Limits`]).

use std::sync::OnceLock;
use ultron_json::{JsonMap, JsonValue};
use ultron_regex::Regex;

/// The session value's key in `ultron.module`.
pub const STATE_KEY: &str = "persona";
/// Continues allowed in one keep-going stretch.
pub const MAX_CONTINUES: u32 = 100;
/// How long one keep-going stretch may run.
pub const MAX_DURATION_MS: i64 = 8 * 60 * 60 * 1000;
/// Overrides of the ceiling (tests, and a user who wants another one): a count and milliseconds.
pub const ENV_MAX_CONTINUES: &str = "ULTRON_KEEPGOING_MAX_CONTINUES";
pub const ENV_MAX_MS: &str = "ULTRON_KEEPGOING_MAX_MS";

/// What the keep-going nudge says after a run that did work.
pub const KEEP_GOING_TEXT: &str = concat!(
    "Keep going: the user is away and asked you to work until the task is done. ",
    "Take the next step now. Skip irreversible or outward actions ",
    "(pushing, publishing, deploying, deleting data, sending messages, spending money) ",
    "and start schedules only for explicit user-requested watches or loops ",
    "(without authorizing any other outward action); otherwise list them for the user ",
    "in your final report instead of asking. When the work is done and verified, ",
    "write the final report and make no further rlm call."
);
/// The keep-going nudge after a run that ended with a question to the user.
pub const KEEP_GOING_ASKED_TEXT: &str = concat!(
    "The user is away and cannot answer your question. Decide yourself: ",
    "take the safest reversible option, record the decision and the alternative ",
    "in your final report, and continue. Skip irreversible or outward actions ",
    "(pushing, publishing, deploying, deleting data, sending messages, spending money) ",
    "and start schedules only for explicit user-requested watches or loops ",
    "(without authorizing any other outward action); otherwise list them for the user ",
    "in your final report instead of asking. When the work is done and verified, ",
    "write the final report and make no further rlm call."
);
/// The last nudge at the ceiling.
pub const FINAL_TEXT: &str = concat!(
    "Keep-going limit reached: stop working now and write the final report: ",
    "what was done, what was verified, the decisions you made with their alternatives, ",
    "and the irreversible or outward actions left for the user. Make no further rlm call."
);
/// What the model is told when a prompt starts keep-going mode (`ultron claude` hook context).
pub const START_TEXT: &str = concat!(
    "Keep-going mode is on: the user is away. Work until the task is done and verified ",
    "without waiting for answers; decide open questions yourself and record each decision ",
    "and its alternative for the final report. Skip irreversible or outward actions ",
    "(pushing, publishing, deploying, deleting data, sending messages, spending money) ",
    "and start schedules only for explicit user-requested watches or loops ",
    "(without authorizing any other outward action); otherwise list them for the user ",
    "in your final report instead of asking."
);

/// The session's own persona choice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Toggle {
    /// Follow the settings' `persona`.
    #[default]
    Auto,
    On,
    Off,
}

impl Toggle {
    pub fn name(self) -> &'static str {
        match self {
            Toggle::Auto => "auto",
            Toggle::On => "on",
            Toggle::Off => "off",
        }
    }
}

/// One keep-going stretch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeepGoing {
    /// When it started (ms since the epoch).
    pub started_at: i64,
    /// Keep-going nudges sent.
    pub continues: u32,
    /// The phrase that started it (or `/keepgoing on`).
    pub reason: String,
    /// The run in progress made an `rlm` call (survives restart).
    pub worked: bool,
    /// `ultron claude`: tool calls seen in the transcript at the last decision.
    pub tool_calls_seen: Option<u64>,
}

/// The session's persona state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionPersona {
    pub toggle: Toggle,
    pub keep_going: Option<KeepGoing>,
}

impl SessionPersona {
    /// The session value; anything unreadable is the default (auto, no keep-going).
    pub fn from_json(value: Option<&JsonValue>) -> SessionPersona {
        let Some(obj) = value.and_then(JsonValue::as_object) else {
            return SessionPersona::default();
        };
        let toggle = match obj.get("persona").and_then(JsonValue::as_str) {
            Some("on") => Toggle::On,
            Some("off") => Toggle::Off,
            _ => Toggle::Auto,
        };
        let keep_going = obj
            .get("keepGoing")
            .and_then(JsonValue::as_object)
            .map(parse_keep_going);
        SessionPersona { toggle, keep_going }
    }

    pub fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("version".into(), JsonValue::from(1));
        map.insert("persona".into(), JsonValue::from(self.toggle.name()));
        let keep_going = match &self.keep_going {
            Some(stretch) => keep_going_to_json(stretch),
            None => JsonValue::Null,
        };
        map.insert("keepGoing".into(), keep_going);
        JsonValue::Object(map)
    }

    /// Whether the persona is on for this session, given the settings' `persona` (`global`).
    pub fn effective(&self, global: bool) -> bool {
        match self.toggle {
            Toggle::On => true,
            Toggle::Off => false,
            Toggle::Auto => global,
        }
    }

    /// The session's prompt-mode override: `None` follows the settings.
    pub fn prompt_override(&self) -> Option<bool> {
        match self.toggle {
            Toggle::On => Some(true),
            Toggle::Off => Some(false),
            Toggle::Auto => None,
        }
    }

    /// A user's input at `now`: a keep-going phrase starts the mode; any other input ends it.
    pub fn user_input(&mut self, text: &str, now: i64) -> Option<String> {
        if let Some(phrase) = trigger(text) {
            self.toggle = Toggle::On;
            let notice = format!("keep-going on: \"{phrase}\" (/keepgoing off ends it)");
            self.keep_going = Some(KeepGoing {
                started_at: now,
                continues: 0,
                reason: phrase,
                worked: false,
                tool_calls_seen: None,
            });
            return Some(notice);
        }
        self.keep_going
            .take()
            .map(|_| "keep-going off: you sent input".to_string())
    }

    /// The run made an `rlm` call; `true` when the stored state changed.
    pub fn worked(&mut self) -> bool {
        match &mut self.keep_going {
            Some(stretch) if !stretch.worked => {
                stretch.worked = true;
                true
            }
            _ => false,
        }
    }

    /// The status line `/persona` and `/keepgoing` answer with.
    pub fn status(&self, global: bool, limits: Limits) -> String {
        let persona = match self.toggle {
            Toggle::Auto => format!(
                "Persona for this session follows the settings ({})",
                if global { "on" } else { "off" }
            ),
            Toggle::On => "Persona is on for this session".to_string(),
            Toggle::Off => "Persona is off for this session".to_string(),
        };
        let keep_going = match &self.keep_going {
            Some(stretch) => format!(
                "keep-going on ({}/{} continues, \"{}\")",
                stretch.continues, limits.max_continues, stretch.reason
            ),
            None => "keep-going off".to_string(),
        };
        format!("{persona}; {keep_going}")
    }

    /// `/persona on|off|auto` and `/keepgoing on|off`; empty `args` reports status.
    pub fn command(
        &mut self,
        command: &str,
        args: &str,
        now: i64,
        global: bool,
        limits: Limits,
    ) -> Result<String, String> {
        let arg = args.trim().to_lowercase();
        match (command, arg.as_str()) {
            ("persona", "") | ("keepgoing", "") => {}
            ("persona", "on") => self.toggle = Toggle::On,
            ("persona", "off") => {
                self.toggle = Toggle::Off;
                self.keep_going = None;
            }
            ("persona", "auto") => self.toggle = Toggle::Auto,
            ("keepgoing", "on") => self.enable_keep_going(now),
            ("keepgoing", "off") => self.keep_going = None,
            ("persona", _) => return Err("Usage: /persona on|off|auto (this session)".into()),
            _ => return Err("Usage: /keepgoing on|off".into()),
        }
        Ok(self.status(global, limits))
    }

    fn enable_keep_going(&mut self, now: i64) {
        self.toggle = Toggle::On;
        if self.keep_going.is_none() {
            self.keep_going = Some(KeepGoing {
                started_at: now,
                continues: 0,
                reason: "/keepgoing on".into(),
                worked: false,
                tool_calls_seen: None,
            });
        }
    }
}

fn parse_keep_going(obj: &JsonMap) -> KeepGoing {
    KeepGoing {
        started_at: obj.get("startedAt").and_then(JsonValue::as_i64).unwrap_or(0),
        continues: obj
            .get("continues")
            .and_then(JsonValue::as_u64)
            .map_or(0, |count| u32::try_from(count).unwrap_or(u32::MAX)),
        reason: obj
            .get("reason")
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_string(),
        worked: obj.get("worked") == Some(&JsonValue::Bool(true)),
        tool_calls_seen: obj.get("toolCallsSeen").and_then(JsonValue::as_u64),
    }
}

fn keep_going_to_json(stretch: &KeepGoing) -> JsonValue {
    let mut map = JsonMap::new();
    map.insert("startedAt".into(), JsonValue::from(stretch.started_at));
    map.insert("continues".into(), JsonValue::from(stretch.continues));
    map.insert("reason".into(), JsonValue::from(stretch.reason.clone()));
    map.insert("worked".into(), JsonValue::from(stretch.worked));
    let seen = match stretch.tool_calls_seen {
        Some(count) => JsonValue::from(count),
        None => JsonValue::Null,
    };
    map.insert("toolCallsSeen".into(), seen);
    JsonValue::Object(map)
}

/// `/persona <args>` or `/keepgoing <args>` as a whole prompt (with or without the slash).
pub fn toggle_command(prompt: &str) -> Option<(&'static str, String)> {
    let text = prompt.trim();
    let text = text.strip_prefix('/').unwrap_or(text);
    let (head, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let command = match head.to_lowercase().as_str() {
        "persona" => "persona",
        "keepgoing" | "keep-going" => "keepgoing",
        _ => return None,
    };
    let args = rest.trim().to_lowercase();
    let known = match command {
        "persona" => matches!(args.as_str(), "on" | "off" | "auto" | ""),
        _ => matches!(args.as_str(), "on" | "off" | ""),
    };
    (known && (prompt.trim().starts_with('/') || !args.is_empty())).then_some((command, args))
}

/// The keep-going ceiling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_continues: u32,
    pub max_ms: i64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_continues: MAX_CONTINUES,
            max_ms: MAX_DURATION_MS,
        }
    }
}

impl Limits {
    /// The ceiling with [`ENV_MAX_CONTINUES`] / [`ENV_MAX_MS`] over the defaults.
    pub fn from_env(var: &dyn Fn(&str) -> Option<String>) -> Limits {
        let defaults = Limits::default();
        Limits {
            max_continues: var(ENV_MAX_CONTINUES)
                .and_then(|val| val.trim().parse().ok())
                .unwrap_or(defaults.max_continues),
            max_ms: var(ENV_MAX_MS)
                .and_then(|val| val.trim().parse().ok())
                .unwrap_or(defaults.max_ms),
        }
    }
}

/// How a root run ended, for [`after_run`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunEnd<'a> {
    pub aborted: bool,
    pub failed: bool,
    /// A user message is queued, or other input waits for the lane.
    pub pending_input: bool,
    /// `rlm` calls the run made.
    pub tool_calls: usize,
    pub text: &'a str,
}

/// What follows a run in keep-going mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    /// Not in keep-going mode: the persona's own nudge rule decides.
    Persona,
    /// Nothing (the mode ended, or input waits).
    Stop,
    /// Continue with keep-going nudge `n`; `asked`: the run ended with a question.
    Continue { n: u32, asked: bool },
    /// The ceiling: the last nudge, asking for the final report (the mode has ended).
    Final { n: u32 },
}

/// The keep-going decision after a root run at `now`. Changes `state`.
pub fn after_run(state: &mut SessionPersona, end: &RunEnd, now: i64, limits: Limits) -> Next {
    let Some(stretch) = state.keep_going.as_mut() else {
        return Next::Persona;
    };
    if end.aborted || end.failed {
        state.keep_going = None;
        return Next::Stop;
    }
    if end.pending_input {
        return Next::Stop;
    }
    if end.tool_calls == 0 && !stretch.worked {
        state.keep_going = None;
        return Next::Stop;
    }
    let at_ceiling = stretch.continues >= limits.max_continues
        || now.saturating_sub(stretch.started_at) >= limits.max_ms;
    if at_ceiling {
        let next_num = stretch.continues + 1;
        state.keep_going = None;
        return Next::Final { n: next_num };
    }
    stretch.continues += 1;
    stretch.worked = false;
    Next::Continue {
        n: stretch.continues,
        asked: asks(end.text),
    }
}

pub fn asks(text: &str) -> bool {
    text.trim()
        .rsplit("\n\n")
        .next()
        .unwrap_or("")
        .trim_end()
        .ends_with('?')
}

pub fn nudge_text(next: &Next) -> Option<&'static str> {
    match next {
        Next::Continue { asked: false, .. } => Some(KEEP_GOING_TEXT),
        Next::Continue { asked: true, .. } => Some(KEEP_GOING_ASKED_TEXT),
        Next::Final { .. } => Some(FINAL_TEXT),
        Next::Persona | Next::Stop => None,
    }
}

/// A keep-going nudge as a transcript message (`details.keepGoing`).
pub fn nudge_message(next: &Next, limits: Limits, timestamp: i64) -> Option<JsonValue> {
    let text = nudge_text(next)?;
    let (nudge_num, last) = match next {
        Next::Continue { n, .. } => (*n, false),
        Next::Final { n } => (*n, true),
        _ => return None,
    };
    let mut details = JsonMap::new();
    details.insert("nudge".into(), JsonValue::from(nudge_num));
    details.insert("max".into(), JsonValue::from(limits.max_continues));
    details.insert("keepGoing".into(), JsonValue::from(true));
    details.insert("final".into(), JsonValue::from(last));

    let mut message = JsonMap::new();
    message.insert("role".into(), JsonValue::from("custom"));
    message.insert(
        "customType".into(),
        JsonValue::from(protocol::custom_types::NUDGE),
    );
    message.insert("content".into(), JsonValue::from(text));
    message.insert("display".into(), JsonValue::from(true));
    message.insert("details".into(), JsonValue::Object(details));
    message.insert("timestamp".into(), JsonValue::from(timestamp));
    Some(JsonValue::Object(message))
}

fn patterns() -> &'static [Regex; 5] {
    static PATTERNS: OnceLock<[Regex; 5]> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        let continue_until = concat!(
            r"\b(?:continue|carry on|go on|keep working|work|keep at it) ",
            r"(?:until|till|til|'til|untill) ",
            r"(?:(?:you(?:'re| are)?|it(?:'s| is)|everything(?:'s| is)|",
            r"the (?:work|task|job)s? (?:is|are)) )?",
            r"(?:all )?(?:done|finished|complete|completed|finish|finishing|through)\b"
        );
        let away = concat!(
            r"\bi(?:'m| am|m) (?:going to|gonna|off to|about to|heading to) ",
            r"(?:go to )?(?:sleep|bed)\b|",
            r"\bi(?:'m| am|m) (?:going|heading) to bed\b|",
            r"\bi(?:'ll| will|ll) be (?:away|afk|offline|asleep|gone|out)\b|",
            r"\bi(?:'m| am|m) (?:away|afk|stepping away|heading out|logging off)\b"
        );
        [
            Regex::new(r"\b(?:don'?t|do not)(?: ever)? stop\b").expect("pattern"),
            Regex::new(r"\bkeep (?:on )?going\b").expect("pattern"),
            Regex::new(continue_until).expect("pattern"),
            Regex::new(r"\bwork (?:through the night|all night|overnight)\b").expect("pattern"),
            Regex::new(away).expect("pattern"),
        ]
    })
}

/// Words that may precede an instruction in its clause and still leave it addressed to the agent.
const ADDRESS_WORDS: [&str; 30] = [
    "please",
    "pls",
    "plz",
    "just",
    "and",
    "so",
    "then",
    "ok",
    "okay",
    "now",
    "also",
    "but",
    "simply",
    "you",
    "can",
    "could",
    "should",
    "must",
    "will",
    "to",
    "alright",
    "yes",
    "yeah",
    "great",
    "good",
    "thanks",
    "hey",
    "ultron",
    "really",
    "seriously",
];

/// What may follow "don't stop" for it to mean "don't stop working".
const STOP_TAIL_WORDS: [&str; 16] = [
    "until", "till", "til", "'til", "untill", "unless", "working", "now", "at", "even", "no",
    "for", "and", "or", "yet", "there",
];

fn addressed(prefix: &str) -> bool {
    let prefix = prefix.trim();
    let prefix = [
        "i want you to",
        "i need you to",
        "i'd like you to",
        "i would like you to",
    ]
    .iter()
    .find_map(|lead| prefix.strip_suffix(lead).map(str::trim))
    .unwrap_or(prefix);
    let words: Vec<&str> = prefix
        .split_whitespace()
        .map(|word| word.trim_matches(|ch: char| !ch.is_alphanumeric() && ch != '\''))
        .collect();
    let start = words
        .iter()
        .rposition(|word| matches!(*word, "and" | "then"))
        .map_or(0, |index| index + 1);
    words[start..].iter().all(|word| ADDRESS_WORDS.contains(word))
}

fn stop_tail(rest: &str) -> bool {
    match rest.split_whitespace().next() {
        None => true,
        Some(word) => STOP_TAIL_WORDS.contains(&word),
    }
}

fn match_clause(clause: &str) -> Option<String> {
    for (index, pattern) in patterns().iter().enumerate() {
        let Some(found) = pattern.find(clause) else {
            continue;
        };
        let (before, rest) = (&clause[..found.start()], &clause[found.end()..]);
        let matched = match index {
            0 => addressed(before) && stop_tail(rest),
            4 => true,
            _ => addressed(before),
        };
        if matched {
            let phrase = match index {
                0 => format!("{}{}", found.as_str(), rest).trim().to_string(),
                _ => found.as_str().to_string(),
            };
            return Some(phrase);
        }
    }
    None
}

/// The keep-going phrase a user prompt contains, addressed to the agent (lowercased), if any.
pub fn trigger(prompt: &str) -> Option<String> {
    let text = prompt
        .to_lowercase()
        .replace(['\u{2019}', '\u{2018}', '`'], "'");
    for clause in text.split(['.', '!', '?', ';', ':', ',', '\n', '(', ')', '"']) {
        let normalized = clause.split_whitespace().collect::<Vec<_>>().join(" ");
        if let Some(phrase) = match_clause(&normalized) {
            return Some(phrase);
        }
    }
    None
}
