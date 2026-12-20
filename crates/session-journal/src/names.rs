//! Session names: the listing a picker shows (cwd-scoped, newest first, with name and first
//! message), `--resume <name|id>` resolution, and automatic names.
//!
//! A name is the session value `ultron.session.name` (what TypeScript's `setName` writes; a v3
//! file's `session_info`). An automatic name is also recorded in `ultron.module/session-name` as
//! `{ version: 1, automatic: <name> }`; the name is automatic exactly while the two agree.

use crate::ns::SESSION_NAME;
use crate::repo::{Metadata, SessionRepo};
use crate::session::Session;
use crate::state::Write;
use std::path::Path;
use ultron_json::{JsonValue as Value, json_object};

pub const AUTO_NAME_KEY: &str = "session-name";
/// Longest automatic name from a prompt, in characters (before the ellipsis).
pub const AUTO_NAME_MAX: usize = 50;
/// Longest model-made title, in characters.
pub const TITLE_MAX: usize = 60;

/// `normalizeSessionName`: trimmed (JavaScript whitespace), `None` when empty.
pub fn normalize_session_name(value: &str) -> Option<String> {
    let name = jsrt::string::trim(value);
    (!name.is_empty()).then(|| name.to_string())
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Cut `text` to at most `max` characters at a word boundary; `ellipsis` is appended when cut.
fn cut_at_word(text: &str, max: usize, ellipsis: bool) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max + 1).collect();
    let cut = match head.rfind(' ') {
        Some(space) if space > 0 => head[..space].to_string(),
        _ => text.chars().take(max).collect(),
    };
    let cut = cut.trim_end().to_string();
    if ellipsis { format!("{cut}…") } else { cut }
}

fn strip_markdown(line: &str) -> String {
    let mut text = line.trim_start();
    loop {
        let before = text;
        text = text.trim_start_matches(['#', '>']).trim_start();
        for bullet in ["- ", "* ", "+ "] {
            if let Some(rest) = text.strip_prefix(bullet) {
                text = rest.trim_start();
            }
        }
        let digits = text.chars().take_while(char::is_ascii_digit).count();
        if digits > 0 && (text[digits..].starts_with(". ") || text[digits..].starts_with(") ")) {
            text = text[digits + 2..].trim_start();
        }
        if text == before {
            break;
        }
    }
    text.chars().filter(|c| !matches!(c, '*' | '_' | '`' | '~')).collect()
}

/// The deterministic automatic name of a first prompt: its first non-empty line without leading
/// `/command` and `@file` tokens and markdown markers, whitespace collapsed, cut at a word
/// boundary to 50 characters ("…" when cut), normalized. `None` when nothing is left.
pub fn auto_name(prompt: &str) -> Option<String> {
    let line = prompt.lines().find(|l| !l.trim().is_empty())?;
    let text = strip_markdown(line);
    let words: Vec<&str> = text.split_whitespace().collect();
    let skip = words
        .iter()
        .take_while(|w| w.starts_with('/') || w.starts_with('@'))
        .count();
    let text = collapse_whitespace(&strip_markdown(&words[skip..].join(" ")));
    normalize_session_name(&cut_at_word(&text, AUTO_NAME_MAX, true))
}

/// A model reply made into a title: its first non-empty line without markdown, quotes and
/// trailing punctuation, whitespace collapsed, at most 60 characters (word boundary), normalized.
pub fn clean_title(reply: &str) -> Option<String> {
    let line = reply.lines().find(|l| !l.trim().is_empty())?;
    let mut text = collapse_whitespace(&strip_markdown(line));
    if let Some(rest) = text.strip_prefix("Title:").or_else(|| text.strip_prefix("title:")) {
        text = rest.trim().to_string();
    }
    let quotes = ['"', '\'', '“', '”', '‘', '’', '«', '»'];
    let text = text
        .trim_matches(|c: char| quotes.contains(&c) || c.is_whitespace())
        .trim_end_matches(['.', '!', '?', ':', ';', ','])
        .trim_matches(|c: char| quotes.contains(&c) || c.is_whitespace());
    normalize_session_name(&cut_at_word(text, TITLE_MAX, false))
}

fn recorded_automatic(session: &Session) -> Option<String> {
    session
        .value(crate::ns::MODULE, AUTO_NAME_KEY)
        .and_then(|v| v.get("automatic"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Whether the session's name is an automatic one.
pub fn is_automatic(session: &Session) -> bool {
    let name = session.name();
    name.is_some() && name == recorded_automatic(session)
}

/// Rename the session (`-n`, `/name`): the user's name always replaces an automatic one. `None`
/// or an empty name removes it.
pub fn set_user_name(session: &mut Session, name: Option<&str>) -> Result<Option<String>, String> {
    let name = name.and_then(normalize_session_name);
    let mut writes = vec![match &name {
        Some(name) => Write::set(SESSION_NAME, "", name.clone().into()),
        None => Write::delete(SESSION_NAME, ""),
    }];
    if session.value(crate::ns::MODULE, AUTO_NAME_KEY).is_some() {
        writes.push(Write::delete(crate::ns::MODULE, AUTO_NAME_KEY));
    }
    session.commit(&writes)?;
    Ok(name)
}

fn write_automatic(session: &mut Session, name: &str) -> Result<(), String> {
    session.commit(&[
        Write::set(SESSION_NAME, "", name.into()),
        Write::set(
            crate::ns::MODULE,
            AUTO_NAME_KEY,
            json_object!("version" => 1, "automatic" => name),
        ),
    ])?;
    Ok(())
}

/// Name a session from its first prompt, before that prompt is committed: only a session with no
/// name and no message yet is named. Returns the name given.
pub fn apply_auto_name(session: &mut Session, prompt: &str) -> Result<Option<String>, String> {
    let has_message = session
        .state()
        .entries()
        .iter()
        .any(|e| e.get("type").and_then(Value::as_str) == Some("message"));
    if session.name().is_some() || has_message {
        return Ok(None);
    }
    let Some(name) = auto_name(prompt) else {
        return Ok(None);
    };
    write_automatic(session, &name)?;
    Ok(Some(name))
}

/// Replace an automatic name by a better one (the model's title); a user-set name wins.
pub fn replace_auto_name(session: &mut Session, title: &str) -> Result<bool, String> {
    let Some(title) = normalize_session_name(title) else {
        return Ok(false);
    };
    if !is_automatic(session) {
        return Ok(false);
    }
    write_automatic(session, &title)?;
    Ok(true)
}

/// Compact session summary for CLI resume (`ultron -r`), pickers, and ACP listings.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionBrief {
    pub metadata: Metadata,
    pub name: Option<String>,
    pub automatic_name: bool,
    /// Text of the first user message (text parts joined by spaces).
    pub first_message: String,
}

/// One session as a picker lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionListing {
    pub metadata: Metadata,
    pub name: Option<String>,
    pub automatic_name: bool,
    /// Text of the first user message (text parts joined by spaces).
    pub first_message: String,
    /// `SessionInfo.allMessagesText`: every user and assistant message's text, joined by spaces.
    pub all_messages_text: String,
    pub message_count: usize,
}

/// What a session file says about itself (`nativeSessionDetails`, plus `allMessagesText`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionDetails {
    pub name: Option<String>,
    /// The name is the automatic one (the user never set it).
    pub automatic_name: bool,
    pub first_message: String,
    pub all_messages_text: String,
    pub message_count: usize,
}

fn search_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) if !blocks.iter().any(Value::is_null) => blocks
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .map(|b| crate::context::join_string(b.get("text")))
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

fn content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|p| p.get("type").and_then(Value::as_str) == Some("text"))
            .map(|p| match p.get("text") {
                Some(Value::String(s)) => s.clone(),
                None | Some(Value::Null) => String::new(),
                Some(other) => jsrt::json::stringify(other),
            })
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

#[derive(Default)]
pub(crate) struct DetailsAcc {
    name: Option<String>,
    automatic: Option<String>,
    first: String,
    all: Vec<String>,
    count: usize,
}

impl DetailsAcc {
    pub(crate) fn needs_first_message(&self) -> bool {
        self.first.is_empty()
    }

    fn apply_message(&mut self, m: &Value, summary_only: bool) {
        let Some(message) = m.get("message") else {
            return;
        };
        let role = message.get("role").and_then(Value::as_str);
        if summary_only {
            if role == Some("user")
                && self.first.is_empty()
                && let Some(content) = message.get("content")
            {
                self.first = content_text(content);
            }
            return;
        }
        if !matches!(role, Some("user" | "assistant")) {
            return;
        }
        self.count += 1;
        if role == Some("user")
            && self.first.is_empty()
            && let Some(content) = message.get("content")
        {
            self.first = content_text(content);
        }
        if let Some(content) = message.get("content") {
            let text = search_text(content);
            if !text.is_empty() {
                self.all.push(text);
            }
        }
    }

    fn apply_value_mutation(&mut self, m: &Value) -> bool {
        let ns = m.get("namespace").and_then(Value::as_str);
        let op = m.get("op").and_then(Value::as_str);
        if ns == Some(SESSION_NAME) {
            self.name = (op == Some("set"))
                .then(|| m.get("value").and_then(Value::as_str).map(str::to_string))
                .flatten();
            return true;
        }
        let key = m.get("key").and_then(Value::as_str);
        if ns == Some(crate::ns::MODULE) && key == Some(AUTO_NAME_KEY) {
            let auto_val = m.get("value").and_then(|v| v.get("automatic")).and_then(Value::as_str);
            self.automatic = (op == Some("set")).then(|| auto_val.map(str::to_string)).flatten();
            return true;
        }
        false
    }

    pub(crate) fn apply_mutation_mode(&mut self, m: &Value, summary_only: bool) {
        let kind = m.get("kind").and_then(Value::as_str);
        if kind == Some("value") && self.apply_value_mutation(m) {
            return;
        }
        let entry_type = m.get("type").and_then(Value::as_str);
        if entry_type == Some("session_info") {
            self.name = m
                .get("name")
                .and_then(Value::as_str)
                .map(jsrt::string::trim)
                .filter(|n| !n.is_empty())
                .map(str::to_string);
            return;
        }
        if (kind == Some("entry") || kind.is_none()) && entry_type == Some("message") {
            self.apply_message(m, summary_only);
        }
    }

    pub(crate) fn into_summary(self) -> crate::scan::SummaryFields {
        crate::scan::SummaryFields {
            automatic_name: self.name.is_some() && self.name == self.automatic,
            name: self.name,
            first_message: self.first,
        }
    }

    pub(crate) fn into_details(self) -> SessionDetails {
        SessionDetails {
            automatic_name: self.name.is_some() && self.name == self.automatic,
            name: self.name,
            first_message: self.first,
            all_messages_text: self.all.join(" "),
            message_count: self.count,
        }
    }
}

/// `nativeSessionDetails` of a file's text (format 4 or v3), plus whether the name is automatic
/// and `allMessagesText`.
pub fn session_details(text: &str) -> SessionDetails {
    crate::scan::scan_text_details(text)
}

/// The listing of one session file.
pub fn listing(metadata: Metadata) -> SessionListing {
    let mut buf = Vec::with_capacity(64 * 1024);
    let details = crate::scan::scan_file_details(&metadata.path, &mut buf);
    SessionListing {
        metadata,
        name: details.name,
        automatic_name: details.automatic_name,
        first_message: details.first_message,
        all_messages_text: details.all_messages_text,
        message_count: details.message_count,
    }
}

/// Compact session summaries of `cwd` under `root`, most recently modified first.
pub fn list_briefs(root: &Path, cwd: &str) -> Vec<SessionBrief> {
    crate::index::list_briefs(root, cwd)
}

/// The sessions of `cwd` under `root`, most recently modified first.
pub fn list_sessions(root: &Path, cwd: &str) -> Vec<SessionListing> {
    crate::index::list_details(root, Some(cwd))
}

/// Every session under `root` (any cwd), most recently modified first.
pub fn list_all_sessions(repo: &SessionRepo) -> Vec<SessionListing> {
    crate::index::list_details(Path::new(repo.root()), None)
}

fn describe_pair(id: &str, name: Option<&str>) -> String {
    match name {
        Some(name) => format!("{id} ({name})"),
        None => id.to_string(),
    }
}

fn resolve_resume_by<'a, T>(
    sessions: &'a [T],
    selector: &str,
    id_of: impl Fn(&T) -> &str,
    name_of: impl Fn(&T) -> Option<&str>,
) -> Result<&'a T, String> {
    if let Some(exact) = sessions.iter().find(|s| id_of(s) == selector) {
        return Ok(exact);
    }
    let wanted = selector.trim().to_lowercase();
    if wanted.is_empty() {
        return Err("Session selector is empty".into());
    }
    let lower_name = |s: &T| name_of(s).map(str::to_lowercase);
    if let Some(named) = sessions
        .iter()
        .find(|s| lower_name(s).as_deref() == Some(wanted.as_str()))
    {
        return Ok(named);
    }
    let matches: Vec<&T> = sessions
        .iter()
        .filter(|s| {
            id_of(s).starts_with(selector)
                || lower_name(s).is_some_and(|n| n.starts_with(&wanted))
        })
        .collect();
    match matches[..] {
        [one] => Ok(one),
        [] => {
            let mut message = format!("No session found matching '{selector}' in this directory.");
            let named: Vec<String> = sessions
                .iter()
                .filter(|s| name_of(s).is_some())
                .map(|s| describe_pair(id_of(s), name_of(s)))
                .collect();
            if !named.is_empty() {
                message.push_str(&format!(" Named sessions: {}", named.join(", ")));
            }
            Err(message)
        }
        _ => Err(format!(
            "Session selector '{selector}' is ambiguous; matches: {}",
            matches
                .iter()
                .map(|s| describe_pair(id_of(s), name_of(s)))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// `--resume <selector>` among `sessions` (newest first).
pub fn resolve_resume<'a>(
    sessions: &'a [SessionListing],
    selector: &str,
) -> Result<&'a SessionListing, String> {
    resolve_resume_by(sessions, selector, |s| &s.metadata.id, |s| s.name.as_deref())
}

/// `--resume <selector>` among compact `SessionBrief` rows (newest first).
pub fn resolve_resume_brief<'a>(
    sessions: &'a [SessionBrief],
    selector: &str,
) -> Result<&'a SessionBrief, String> {
    resolve_resume_by(sessions, selector, |s| &s.metadata.id, |s| s.name.as_deref())
}
