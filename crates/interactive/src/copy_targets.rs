//! What `/copy` can copy out of a transcript turn (oh-my-pi packages/tui/src/overlays/copy-targets.ts and the
//! block/label helpers of overlays/copy-selector.ts): fenced code, `>` quotes, http(s) links, bash/eval/rlm
//! commands and tool output, plus the whole-turn payload and its one-line summary.
//!
//! Ultron's model has one tool, `rlm`, whose `code` argument is Python; its cells count as commands next to omp's
//! `bash` and `eval`.

use crate::json_ext::JsonExt;
use ultron_json::JsonValue as Value;
use tui::markdown::Token;
use tui::marked::lex;

/// A persisted transcript entry as the client receives it: id, ISO timestamp and the agent message.
#[derive(Clone, Debug, PartialEq)]
pub struct TranscriptEntry {
    pub id: String,
    pub timestamp: String,
    pub message: Value,
}

impl TranscriptEntry {
    pub fn new(id: &str, timestamp: &str, message: Value) -> Self {
        TranscriptEntry {
            id: id.into(),
            timestamp: timestamp.into(),
            message,
        }
    }

    pub fn role(&self) -> &str {
        self.message.at("role").as_str().unwrap_or("")
    }
}

/// A drillable block of markdown, in document order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MessageBlock {
    /// Fenced code: info string (trimmed) and body without the trailing newline.
    Code { lang: String, code: String },
    /// A run of `>` lines with each marker (and one optional space) removed.
    Quote { text: String },
}

/// `extractBlocks`: fenced code and `>`-quoted runs. Fences mask their bodies; an unclosed fence is text.
pub fn extract_blocks(text: &str) -> Vec<MessageBlock> {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut blocks = Vec::new();
    let mut quote: Option<Vec<String>> = None;
    let flush = |quote: &mut Option<Vec<String>>, blocks: &mut Vec<MessageBlock>| {
        if let Some(q) = quote.take() {
            blocks.push(MessageBlock::Quote { text: q.join("\n") });
        }
    };
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if let Some(info) = line.strip_prefix("```")
            && let Some(close) = (i + 1..lines.len()).find(|&k| lines[k].starts_with("```"))
        {
            flush(&mut quote, &mut blocks);
            blocks.push(MessageBlock::Code {
                lang: info.trim().to_string(),
                code: lines[i + 1..close].join("\n"),
            });
            i = close + 1;
            continue;
        }
        if let Some(rest) = line.strip_prefix('>') {
            quote
                .get_or_insert_with(Vec::new)
                .push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
        } else {
            flush(&mut quote, &mut blocks);
        }
        i += 1;
    }
    flush(&mut quote, &mut blocks);
    blocks
}

/// A hyperlink the renderer draws: its flattened label (the href when empty) and target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkTarget {
    pub text: String,
    pub href: String,
}

fn plain_inline(tokens: &[Token]) -> String {
    let mut out = String::new();
    for token in tokens {
        match token {
            Token::Text { tokens: Some(t), .. } if !t.is_empty() => out.push_str(&plain_inline(t)),
            Token::Text { text, .. } => out.push_str(text),
            Token::Strong { tokens } | Token::Em { tokens } | Token::Del { tokens } | Token::Link { tokens, .. } => {
                out.push_str(&plain_inline(tokens));
            }
            Token::Codespan { text } | Token::Escape { text, .. } => out.push_str(text),
            Token::Br => out.push('\n'),
            Token::Html { raw } => out.push_str(raw),
            Token::Other { text: Some(text), .. } => out.push_str(text),
            _ => {}
        }
    }
    out
}

fn push_link(href: &str, tokens: &[Token], links: &mut Vec<(String, String)>) {
    if href.is_empty() {
        return;
    }
    let label = jsrt::string::flatten(&plain_inline(tokens));
    links.push((
        if label.is_empty() { href.to_string() } else { label },
        href.to_string(),
    ));
}

fn walk_table_links(header: &[Vec<Token>], rows: &[Vec<Vec<Token>>], links: &mut Vec<(String, String)>) {
    for cell in header {
        walk_links(cell, links);
    }
    for row in rows {
        for cell in row {
            walk_links(cell, links);
        }
    }
}

fn walk_links(tokens: &[Token], links: &mut Vec<(String, String)>) {
    for token in tokens {
        match token {
            Token::Link { href, tokens, .. } => push_link(href, tokens, links),
            Token::Heading { tokens, .. }
            | Token::Paragraph { tokens }
            | Token::Blockquote { tokens }
            | Token::Strong { tokens }
            | Token::Em { tokens }
            | Token::Del { tokens }
            | Token::Text {
                tokens: Some(tokens), ..
            } => walk_links(tokens, links),
            Token::List { items, .. } => {
                for item in items {
                    walk_links(&item.tokens, links);
                }
            }
            Token::Table { header, rows, .. } => walk_table_links(header, rows, links),
            _ => {}
        }
    }
}

/// `extractLinks`: http(s) links the renderer would draw, in order, deduplicated by href. The renderer's own lexer
/// decides, so code spans, fences, escapes, reference definitions and GFM autolinks agree with the screen.
pub fn extract_links(text: &str) -> Vec<LinkTarget> {
    let mut found = Vec::new();
    walk_links(&lex(text), &mut found);
    let mut links: Vec<LinkTarget> = Vec::new();
    for (label, href) in found {
        let lower = href.to_ascii_lowercase();
        if !(lower.starts_with("http://") || lower.starts_with("https://")) || links.iter().any(|l| l.href == href) {
            continue;
        }
        links.push(LinkTarget { text: label, href });
    }
    links
}

/// Command kinds a tool call can carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandKind {
    Bash,
    Eval,
    /// Ultron's `rlm` cell.
    Rlm,
}

/// A runnable command found in the transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LastCommand {
    pub kind: CommandKind,
    pub code: String,
    /// Highlight language.
    pub language: String,
}

fn eval_code(args: &Value) -> Option<(String, String)> {
    let cells: Vec<&Value> = match (&args.at("cells"), &args.at("code")) {
        (Value::Array(cells), _) => cells.iter().collect(),
        (_, Value::String(_)) => vec![args],
        _ => return None,
    };
    let mut blocks = Vec::new();
    let mut language: Option<&str> = None;
    for cell in cells {
        let Some(code) = cell.at("code").as_str().filter(|c| !c.is_empty()) else {
            continue;
        };
        blocks.push(code);
        if language.is_none() {
            language = Some(if cell.at("language").as_str() == Some("js") {
                "javascript"
            } else {
                "python"
            });
        }
    }
    (!blocks.is_empty()).then(|| (blocks.join("\n\n"), language.unwrap_or("python").to_string()))
}

pub fn command_from_tool_call(name: &str, args: &Value) -> Option<LastCommand> {
    match name {
        "bash" => args.at("command").as_str().map(|c| LastCommand {
            kind: CommandKind::Bash,
            code: c.to_string(),
            language: "bash".into(),
        }),
        "eval" => eval_code(args).map(|(code, language)| LastCommand {
            kind: CommandKind::Eval,
            code,
            language,
        }),
        "rlm" => args.at("code").as_str().filter(|c| !c.is_empty()).map(|c| LastCommand {
            kind: CommandKind::Rlm,
            code: c.to_string(),
            language: "python".into(),
        }),
        _ => None,
    }
}

fn tool_calls(message: &Value) -> impl Iterator<Item = &Value> {
    message.at("content")
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| b.at("type").as_str() == Some("toolCall"))
}

pub const SEP_DOT: &str = " · ";

/// The kind of a copy block, when it is not plain output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockKind {
    Code,
    Quote,
    Command,
}

/// One copyable inner block of a turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopyBlock {
    /// Short label (`ts code`, `bash command`, `read result`, `link · docs`).
    pub label: String,
    /// Exact clipboard text.
    pub content: String,
    /// Index of the entry that produced it.
    pub entry: usize,
    pub kind: Option<BlockKind>,
    pub language: Option<String>,
    /// Link blocks: the URL `o` opens (`content` is the same URL).
    pub href: Option<String>,
}

fn assistant_visible(message: &Value) -> String {
    protocol::pi_message::content_text(message.at("content"), "")
        .trim()
        .to_string()
}

fn tool_result_text(message: &Value) -> String {
    protocol::pi_message::content_text(message.at("content"), "\n")
        .trim()
        .to_string()
}

fn push_markdown_blocks(blocks: &mut Vec<CopyBlock>, text: &str, entry: usize) {
    for block in extract_blocks(text) {
        blocks.push(match block {
            MessageBlock::Code { lang, code } => CopyBlock {
                label: if lang.is_empty() {
                    "code".into()
                } else {
                    format!("{lang} code")
                },
                content: code,
                entry,
                kind: Some(BlockKind::Code),
                language: (!lang.is_empty()).then_some(lang),
                href: None,
            },
            MessageBlock::Quote { text } => CopyBlock {
                label: "quote".into(),
                content: text,
                entry,
                kind: Some(BlockKind::Quote),
                language: None,
                href: None,
            },
        });
    }
    for link in extract_links(text) {
        blocks.push(CopyBlock {
            label: if link.text != link.href {
                format!("link{SEP_DOT}{}", link.text)
            } else {
                "link".into()
            },
            content: link.href.clone(),
            entry,
            kind: None,
            language: None,
            href: Some(link.href),
        });
    }
}

fn plain_block(label: &str, content: &str, entry: usize, language: Option<&str>) -> CopyBlock {
    CopyBlock {
        label: label.into(),
        content: content.into(),
        entry,
        kind: None,
        language: language.map(str::to_string),
        href: None,
    }
}

fn push_assistant_blocks(blocks: &mut Vec<CopyBlock>, message: &Value, index: usize) {
    push_markdown_blocks(blocks, &assistant_visible(message), index);
    for call in tool_calls(message) {
        if let Some(command) = command_from_tool_call(call.at("name").as_str().unwrap_or(""), call.at("arguments")) {
            let label = match command.kind {
                CommandKind::Bash => "bash command",
                CommandKind::Eval => "eval code",
                CommandKind::Rlm => "rlm code",
            };
            blocks.push(CopyBlock {
                label: label.into(),
                content: command.code,
                entry: index,
                kind: Some(BlockKind::Command),
                language: Some(command.language),
                href: None,
            });
        }
    }
}

fn push_tool_result_block(blocks: &mut Vec<CopyBlock>, message: &Value, index: usize) {
    let text = tool_result_text(message);
    if !text.is_empty() {
        let label = format!("{} result", message.at("toolName").as_str().unwrap_or(""));
        blocks.push(plain_block(&label, &text, index, None));
    }
}

fn push_execution_blocks(
    blocks: &mut Vec<CopyBlock>,
    message: &Value,
    index: usize,
    label: &str,
    code_key: &str,
    language: &str,
) {
    blocks.push(plain_block(
        label,
        message.at(code_key).as_str().unwrap_or(""),
        index,
        Some(language),
    ));
    let output = message.at("output").as_str().unwrap_or("");
    if !output.trim().is_empty() {
        blocks.push(plain_block("output", output, index, None));
    }
}

/// `collectBlocks`: markdown code/quotes/links, commands and tool output of the entries `indices` of `entries`.
pub fn collect_blocks(entries: &[TranscriptEntry], indices: &[usize]) -> Vec<CopyBlock> {
    let mut blocks = Vec::new();
    for &index in indices {
        let message = &entries[index].message;
        match message.at("role").as_str() {
            Some("user") => push_markdown_blocks(
                &mut blocks,
                &protocol::pi_message::content_text(message.at("content"), "\n"),
                index,
            ),
            Some("assistant") => push_assistant_blocks(&mut blocks, message, index),
            Some("toolResult") => push_tool_result_block(&mut blocks, message, index),
            Some("bashExecution") => push_execution_blocks(&mut blocks, message, index, "command", "command", "bash"),
            Some("pythonExecution") => {
                push_execution_blocks(&mut blocks, message, index, "eval code", "code", "python");
            }
            _ => {}
        }
    }
    blocks
}

fn join_non_empty(a: &str, b: &str) -> String {
    [a, b]
        .iter()
        .filter(|p| !p.trim().is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("\n")
}

fn non_empty_pair(text: String, label: String) -> Option<(String, String)> {
    (!text.is_empty()).then_some((text, label))
}

/// `targetCopy`: the clipboard payload of a whole turn (opened by `entries[first]`), falling back to its blocks.
pub fn target_copy(entries: &[TranscriptEntry], first: usize, blocks: &[CopyBlock]) -> (String, String) {
    let message = &entries[first].message;
    let s = |k: &str| message.at(k).as_str().unwrap_or("");
    let direct = match message.at("role").as_str() {
        Some("user") => Some((
            protocol::pi_message::content_text(message.at("content"), "\n"),
            "user message".into(),
        )),
        Some("assistant") => non_empty_pair(assistant_visible(message), "assistant message".into()),
        Some("toolResult") => non_empty_pair(tool_result_text(message), format!("{} result", s("toolName"))),
        Some("bashExecution") => Some((join_non_empty(s("command"), s("output")), "bash execution".into())),
        Some("pythonExecution") => Some((join_non_empty(s("code"), s("output")), "eval execution".into())),
        Some("compactionSummary" | "branchSummary") => Some((s("summary").to_string(), "summary".into())),
        Some("custom" | "hookMessage") => {
            let content = protocol::pi_message::content_text(message.at("content"), "\n");
            (!content.trim().is_empty()).then(|| (content, "message".into()))
        }
        _ => None,
    };
    direct.unwrap_or_else(|| {
        (
            blocks
                .iter()
                .map(|b| b.content.as_str())
                .collect::<Vec<_>>()
                .join("\n\n"),
            "turn content".into(),
        )
    })
}

/// First non-blank line, whitespace collapsed.
pub fn first_line(source: &str) -> String {
    source
        .split('\n')
        .find(|l| !l.trim().is_empty())
        .map_or_else(Default::default, jsrt::string::flatten)
}

/// A user message with prompt text (`userMessageHasText`): a turn rewind can re-edit.
pub fn is_user_turn(message: &Value) -> bool {
    if message.at("role").as_str() != Some("user") {
        return false;
    }
    match &message.at("content") {
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(blocks) => blocks
            .iter()
            .any(|b| b.at("type").as_str() == Some("text") && !b.at("text").as_str().unwrap_or("").trim().is_empty()),
        _ => false,
    }
}

/// Argument keys naming what a tool call works on, in preference order.
const TOOL_TARGET_KEYS: [&str; 7] = ["command", "pattern", "path", "file_path", "query", "url", "code"];

/// `toolCallLabel`: a tool call's name and main argument (`grep ack`, `bash ls -la`).
pub fn tool_call_label(name: &str, args: &Value) -> String {
    TOOL_TARGET_KEYS
        .iter()
        .find_map(|k| args.at(k).as_str().filter(|v| !v.trim().is_empty()))
        .map_or_else(|| name.to_string(), |v| format!("{name} {}", first_line(v)))
}
