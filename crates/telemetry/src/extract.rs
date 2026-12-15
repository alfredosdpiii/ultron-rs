//! One session file as telemetry rows: its tool calls paired with their results, the operations inside `rlm`
//! cells, and its usage.

use crate::query::{ActionRow, SessionRow};
use serde_json::Value;
use session_journal::Metadata;
use session_journal::search::{self, SpanRef};
use std::collections::HashMap;

pub const PREVIEW_CHARS: usize = 500;

/// One assistant message's usage.
#[derive(Clone, Debug, PartialEq)]
pub struct UsageRow {
    pub session_id: String,
    pub seq: i64,
    pub model: Option<String>,
    pub total_tokens: i64,
    pub cost: f64,
    pub at: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExtractedSession {
    pub session: SessionRow,
    pub actions: Vec<ActionRow>,
    pub usage: Vec<UsageRow>,
}

/// Where an entry sits: its session, id, seq and timestamp.
struct Site<'a> {
    session_id: &'a str,
    entry_id: &'a str,
    seq: i64,
    at: Option<i64>,
}

impl<'a> Site<'a> {
    fn of(session_id: &'a str, entry: &'a Value) -> Site<'a> {
        Site {
            session_id,
            entry_id: str_field(entry, "id"),
            seq: entry.get("seq").and_then(Value::as_i64).unwrap_or(0),
            at: entry
                .get("timestamp")
                .and_then(Value::as_i64)
                .or_else(|| entry["message"].get("timestamp").and_then(Value::as_i64)),
        }
    }
}

#[derive(Default)]
struct Collector {
    calls: Vec<(ActionRow, Option<String>)>,
    by_call_id: HashMap<String, usize>,
    usage: Vec<UsageRow>,
    model: Option<String>,
}

impl Collector {
    fn message(&mut self, site: &Site, message: &Value) {
        match str_field(message, "role") {
            "assistant" => self.assistant(site, message),
            "toolResult" => {
                if let Some(&index) = self.by_call_id.get(str_field(message, "toolCallId")) {
                    complete(&mut self.calls[index].0, message, site);
                }
            }
            _ => {}
        }
    }

    fn assistant(&mut self, site: &Site, message: &Value) {
        let model = message.get("model").and_then(Value::as_str).map(str::to_string);
        if model.is_some() {
            self.model.clone_from(&model);
        }
        if let Some(row) = message.get("usage") {
            self.usage.push(UsageRow {
                session_id: site.session_id.into(),
                seq: site.seq,
                model,
                total_tokens: row.get("totalTokens").and_then(Value::as_i64).unwrap_or(0),
                cost: row.pointer("/cost/total").and_then(Value::as_f64).unwrap_or(0.0),
                at: site.at.unwrap_or(0),
            });
        }
        let blocks = message.get("content").and_then(Value::as_array).into_iter().flatten();
        for block in blocks.filter(|b| str_field(b, "type") == "toolCall") {
            self.by_call_id.insert(str_field(block, "id").into(), self.calls.len());
            self.calls.push(tool_call(site, block));
        }
    }

    /// Each call followed by the operations of its `rlm` cell.
    fn actions(self) -> Vec<ActionRow> {
        let mut actions = Vec::new();
        for (action, code) in self.calls {
            let ops = match code {
                Some(code) if action.tool_name == "rlm" => rlm_ops(&code),
                _ => Vec::new(),
            };
            let parent = action.clone();
            actions.push(action);
            actions.extend(
                ops.into_iter()
                    .enumerate()
                    .map(|(index, (tool_name, command))| ActionRow {
                        id: format!("{}:op:{index}", parent.id),
                        parent_action_id: Some(parent.id.clone()),
                        kind: "rlm_op".into(),
                        tool_name: tool_name.into(),
                        normalized_command: command.as_deref().map(normalize_command),
                        command,
                        input_preview: None,
                        output_preview: None,
                        ..parent.clone()
                    }),
            );
        }
        actions
    }
}

/// The session at `metadata.path`, replayed read-only; every entry of the file counts, on every branch and lane.
///
/// A paired call's `seq` is its result's, so a row never changes once its seq is in the file; an unpaired call is
/// `pending` at the call's seq.
pub fn extract(metadata: &Metadata) -> Result<ExtractedSession, String> {
    let state = search::replay(&metadata.path)?;
    let mut collector = Collector::default();
    for entry in state.entries().iter().filter(|e| str_field(e, "type") == "message") {
        collector.message(&Site::of(&metadata.id, entry), &entry["message"]);
    }
    let usage = std::mem::take(&mut collector.usage);
    let model = collector.model.take();
    let actions = collector.actions();
    let top = || actions.iter().filter(|a| a.kind == "tool");
    let session = SessionRow {
        id: metadata.id.clone(),
        cwd: metadata.cwd.clone(),
        parent_session_id: metadata.parent_session_id.clone(),
        name: search::name_of(&state),
        created_at: metadata.created_at,
        modified_at: metadata.modified_at as i64,
        model,
        total_tokens: usage.iter().map(|u| u.total_tokens).sum(),
        total_cost: usage.iter().map(|u| u.cost).sum(),
        action_count: top().count() as i64,
        error_count: top().filter(|a| a.status == "error").count() as i64,
    };
    Ok(ExtractedSession {
        session,
        actions,
        usage,
    })
}

fn tool_input(arguments: &Value) -> String {
    ["code", "command"]
        .iter()
        .find_map(|key| arguments.get(*key).and_then(Value::as_str))
        .map_or_else(|| arguments.to_string(), str::to_string)
}

fn tool_command(tool_name: &str, arguments: &Value) -> Option<String> {
    if tool_name == "rlm" {
        return None;
    }
    ["command", "path", "pattern", "url", "query"]
        .iter()
        .find_map(|key| arguments.get(*key).and_then(Value::as_str))
        .and_then(if tool_name == "bash" { shell_command } else { first_line })
}

fn tool_call(site: &Site, block: &Value) -> (ActionRow, Option<String>) {
    let tool_name = str_field(block, "name").to_string();
    let arguments = &block["arguments"];
    let command = tool_command(&tool_name, arguments);
    let action = ActionRow {
        id: format!("{}:{}", site.session_id, str_field(block, "id")),
        session_id: site.session_id.into(),
        seq: site.seq,
        parent_action_id: None,
        kind: "tool".into(),
        normalized_command: command.as_deref().map(normalize_command),
        command,
        input_preview: Some(preview(&tool_input(arguments))),
        tool_name,
        output_preview: None,
        status: "pending".into(),
        exit_code: None,
        error_text: None,
        duration_ms: None,
        started_at: site.at.unwrap_or(0),
        span: SpanRef::entry(site.session_id, site.entry_id).to_string(),
    };
    (
        action,
        arguments.get("code").and_then(Value::as_str).map(str::to_string),
    )
}

fn complete(action: &mut ActionRow, message: &Value, site: &Site) {
    let output = match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter(|p| str_field(p, "type") == "text")
            .map(|p| str_field(p, "text"))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };
    action.seq = site.seq;
    action.exit_code = parse_exit_code(&output);
    let failed =
        message.get("isError").and_then(Value::as_bool) == Some(true) || action.exit_code.is_some_and(|code| code != 0);
    action.status = (if failed { "error" } else { "ok" }).into();
    action.error_text = failed.then(|| preview(&output));
    action.output_preview = Some(preview(&output));
    action.duration_ms = site
        .at
        .filter(|_| action.started_at > 0)
        .map(|end| end - action.started_at);
}

fn str_field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

/// `text` cut to [`PREVIEW_CHARS`] characters.
pub fn preview(text: &str) -> String {
    match text.char_indices().nth(PREVIEW_CHARS) {
        Some((end, _)) => text[..end].to_string(),
        None => text.to_string(),
    }
}

fn first_line(text: &str) -> Option<String> {
    text.lines().map(str::trim).find(|l| !l.is_empty()).map(preview)
}

/// The first line of a shell script that does work: setup lines (`cd`, `set`, `export`, assignments) are passed over
/// and leading setup commands joined by `&&` are cut, so scripts differing only in where they run group together. A
/// script of setup lines alone is its first line.
fn shell_command(script: &str) -> Option<String> {
    let lines = || script.lines().map(str::trim).filter(|l| !l.is_empty());
    let work = lines().find_map(|line| {
        let mut line = line;
        while let Some((head, rest)) = line.split_once("&&") {
            if !is_setup(head.trim()) {
                break;
            }
            line = rest.trim();
        }
        (!is_setup(line)).then_some(line)
    });
    work.or_else(|| lines().next()).map(preview)
}

fn is_setup(line: &str) -> bool {
    let word = line.split_whitespace().next().unwrap_or("");
    matches!(word, "cd" | "set" | "export" | "source" | ".")
        || word
            .split_once('=')
            .is_some_and(|(name, _)| !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

/// The last `[exit code N]` in `text`.
pub fn parse_exit_code(text: &str) -> Option<i32> {
    const MARK: &str = "[exit code ";
    text.rmatch_indices(MARK).find_map(|(at, _)| {
        let rest = &text[at + MARK.len()..];
        rest[..rest.find(']')?].trim().parse().ok()
    })
}

const OPS: [(&str, &str); 5] = [
    ("bash(", "bash"),
    ("mcp.call(", "mcp.call"),
    ("rlm.spawn(", "rlm.spawn"),
    ("edit(", "edit"),
    ("write(", "write"),
];

/// The `bash`, `mcp.call`, `rlm.spawn`, `edit` and `write` calls in an `rlm` cell, in source order, each with its
/// command when it is a string literal: a bash command's first line, an MCP tool's name, a brief's first line, or
/// the path edited or written.
pub fn rlm_ops(code: &str) -> Vec<(&'static str, Option<String>)> {
    let mut ops = Vec::new();
    let mut previous: Option<char> = None;
    for (at, c) in code.char_indices() {
        let starts_word = previous.is_none_or(|p| !(p.is_alphanumeric() || p == '_' || p == '.'));
        previous = Some(c);
        if !starts_word {
            continue;
        }
        let Some(&(needle, tool)) = OPS.iter().find(|(needle, _)| code[at..].starts_with(needle)) else {
            continue;
        };
        let args = &code[at + needle.len()..];
        let target = match tool {
            "edit" | "write" => keyword_string(args, "path").or_else(|| leading_string(args)),
            _ => leading_string(args),
        };
        let command = match tool {
            "bash" => target.as_deref().and_then(shell_command),
            _ => target.as_deref().and_then(first_line),
        };
        ops.push((tool, command));
    }
    ops
}

/// The Python string literal starting `text` (after whitespace), unquoted.
fn leading_string(text: &str) -> Option<String> {
    let rest = text.trim_start();
    let prefix = rest.find(['\'', '"'])?;
    if prefix > 2 || !rest[..prefix].chars().all(|c| "rRfFbBuU".contains(c)) {
        return None;
    }
    let raw = rest[..prefix].contains(['r', 'R']);
    let body = &rest[prefix..];
    let quote = ["'''", "\"\"\"", "'", "\""].into_iter().find(|q| body.starts_with(q))?;
    let body = &body[quote.len()..];
    let mut out = String::new();
    let mut chars = body.char_indices();
    while let Some((index, c)) = chars.next() {
        if body[index..].starts_with(quote) {
            return Some(out);
        }
        if c == '\\' && !raw {
            match chars.next().map(|(_, escaped)| escaped) {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}

/// The string literal passed as keyword `key` in a call's arguments `args`.
fn keyword_string(args: &str, key: &str) -> Option<String> {
    let mut search = 0;
    while let Some(found) = args[search..].find(key) {
        let at = search + found;
        search = at + key.len();
        let standalone = args[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
        if let Some(value) = args[search..].trim_start().strip_prefix('=')
            && standalone
            && !value.starts_with('=')
        {
            return leading_string(value);
        }
    }
    None
}

/// `raw` with its variable parts replaced so repeated commands group: whitespace collapsed, home directories as `~`,
/// UUIDs as `<uuid>`, hex hashes of 7 or more digits as `<hex>`, and standalone integers as `<n>`.
pub fn normalize_command(raw: &str) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let homed = replace_home(&collapsed);
    let mut out = String::with_capacity(homed.len());
    let mut word = String::new();
    for c in homed.chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            word.push(c);
        } else {
            out.push_str(&normalize_word(&word));
            word.clear();
            out.push(c);
        }
    }
    out.push_str(&normalize_word(&word));
    out
}

fn replace_home(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((index, len)) = ["/home/", "/Users/"]
        .iter()
        .filter_map(|p| rest.find(p).map(|i| (i, p.len())))
        .min()
    {
        let after = &rest[index + len..];
        let user_end = after
            .find(|c: char| c == '/' || c.is_whitespace() || "'\")".contains(c))
            .unwrap_or(after.len());
        if user_end == 0 {
            out.push_str(&rest[..index + len]);
        } else {
            out.push_str(&rest[..index]);
            out.push('~');
        }
        rest = &after[user_end..];
    }
    out.push_str(rest);
    out
}

fn is_hex(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_hexdigit())
}

fn normalize_word(word: &str) -> String {
    let parts: Vec<&str> = word.split('-').collect();
    if parts.iter().map(|p| p.len()).eq([8, 4, 4, 4, 12]) && parts.iter().all(|p| is_hex(p)) {
        return "<uuid>".into();
    }
    parts
        .iter()
        .map(|&part| {
            if !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()) {
                "<n>"
            } else if part.len() >= 7 && is_hex(part) && part.bytes().any(|b| b.is_ascii_digit()) {
                "<hex>"
            } else {
                part
            }
        })
        .collect::<Vec<_>>()
        .join("-")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_command_replaces_variable_tokens() {
        assert_eq!(
            normalize_command("cd  /home/bryan/p &&\n git show 3f2a9c1d   --stat -n 40"),
            "cd ~/p && git show <hex> --stat -n <n>"
        );
        assert_eq!(
            normalize_command("cat /tmp/0190a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b.json"),
            "cat /tmp/<uuid>.json"
        );
        assert_eq!(
            normalize_command("head -40 file2.txt defaced"),
            "head -<n> file2.txt defaced"
        );
        assert_eq!(normalize_command("ls /home/"), "ls /home/");
    }

    #[test]
    fn exit_codes_and_previews() {
        assert_eq!(parse_exit_code("boom\n[exit code 2]"), Some(2));
        assert_eq!(parse_exit_code("[exit code 1] then [exit code 0]"), Some(0));
        assert_eq!(parse_exit_code("fine"), None);
        let long = "é".repeat(600);
        assert_eq!(preview(&long).chars().count(), PREVIEW_CHARS);
    }

    #[test]
    fn rlm_ops_finds_calls_and_their_targets() {
        let code = r#"
out = await bash('''git status --short
ls''')
r = await mcp.call("exa_search", query="x")
h = await rlm.spawn("Review the diff\nmore", name="r")
await edit(path=f"{W}/src/a.rs", old_str="a", new_str="b")
await write("/home/bryan/x.txt", "hi")
ctx.edit(1)
mybash("no")
"#;
        assert_eq!(
            rlm_ops(code),
            vec![
                ("bash", Some("git status --short".into())),
                ("mcp.call", Some("exa_search".into())),
                ("rlm.spawn", Some("Review the diff".into())),
                ("edit", Some("{W}/src/a.rs".into())),
                ("write", Some("/home/bryan/x.txt".into())),
            ]
        );
        assert_eq!(rlm_ops("await bash(cmd)"), vec![("bash", None)]);
        let setup = "await bash(f'''cd {W} && git log -3\nls''')\n\
                     await bash('''set -e\nREPO=x\ncd $REPO\ncargo test -q''')\nawait bash('cd /tmp')";
        assert_eq!(
            rlm_ops(setup),
            vec![
                ("bash", Some("git log -3".into())),
                ("bash", Some("cargo test -q".into())),
                ("bash", Some("cd /tmp".into())),
            ]
        );
    }
}
