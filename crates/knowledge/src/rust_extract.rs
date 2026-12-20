//! Rust source extraction: symbols, imports, calls, and architectural constructs.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use ultron_regex::Regex;

use crate::extract::{Call, Construct, Extracted, Import, MAX_CALLS, MAX_IMPORTS, Symbol};

static USE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(?:pub(?:\([^)]*\))?\s+)?use\s+([^;]+);").expect("valid use regex"));

static MOD_DECL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;").expect("valid mod regex")
});

static FN_RE: LazyLock<Regex> = LazyLock::new(|| {
    let pat = concat!(
        r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:const\s+)?(?:async\s+)?",
        r"(?:unsafe\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)",
    );
    Regex::new(pat).expect("valid fn regex")
});

static TYPE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(struct|enum|trait)\s+([A-Za-z_][A-Za-z0-9_]*)")
        .expect("valid type regex")
});

static IMPL_RE: LazyLock<Regex> = LazyLock::new(|| {
    let pat = concat!(
        r"^\s*(?:unsafe\s+)?impl(?:<[^>]*>)?\s+",
        r"(?:[A-Za-z0-9_:]+(?:<[^>]*>)?\s+for\s+)?([A-Za-z_][A-Za-z0-9_]*)",
    );
    Regex::new(pat).expect("valid impl regex")
});

static CALL_RE: LazyLock<Regex> = LazyLock::new(|| {
    let pat = r"(?:([A-Za-z_][A-Za-z0-9_:.]*)\.)?([A-Za-z_][A-Za-z0-9_]*)(\s*!)?\s*\(";
    Regex::new(pat).expect("valid call regex")
});

const IGNORED_CALLEES: &[&str] = &[
    "if", "while", "for", "match", "return", "let", "fn", "struct",
    "enum", "trait", "impl", "where", "Some", "None", "Ok", "Err",
];

struct OpenBlock {
    name: String,
    kind: String,
    start_line: i64,
    entry_depth: i32,
}

/// Extracts Rust symbols, imports, call sites, and architectural constructs from `text`.
pub(crate) fn extract_rust(text: &str) -> Extracted {
    let mut kinds: BTreeMap<String, (i64, i64)> = BTreeMap::new();
    let mut symbols = Vec::new();
    let mut imports = Vec::new();
    let mut calls = Vec::new();
    let mut open_blocks: Vec<OpenBlock> = Vec::new();
    let mut brace_depth: i32 = 0;

    for (zero_idx, raw_line) in text.lines().enumerate() {
        let line_no = (zero_idx as i64) + 1;
        let code = strip_line_comment(raw_line);
        let trimmed = code.trim();
        if trimmed.is_empty() {
            continue;
        }

        record_attribute_constructs(trimmed, line_no, &mut kinds);
        collect_imports(trimmed, line_no, &mut imports);
        detect_declaration(trimmed, line_no, brace_depth, &mut open_blocks, &mut kinds);

        let caller = open_blocks.last().map(|block| block.name.clone());
        collect_calls(trimmed, line_no, caller.as_deref(), &mut calls, &mut kinds);

        brace_depth += count_brace_delta(trimmed);
        close_completed_blocks(&mut open_blocks, brace_depth, line_no, &mut symbols);
    }

    let last_line = text.lines().count().max(1) as i64;
    close_completed_blocks(&mut open_blocks, i32::MIN, last_line, &mut symbols);
    symbols.sort_by(|left, right| left.line.cmp(&right.line).then(left.name.cmp(&right.name)));

    let constructs = kinds
        .into_iter()
        .map(|(kind, (line, count))| Construct { kind, line, count })
        .collect();

    Extracted {
        constructs,
        symbols,
        calls,
        imports,
    }
}

fn strip_line_comment(line: &str) -> &str {
    let mut in_string = false;
    let mut escaped = false;
    let bytes = line.as_bytes();
    for idx in 0..bytes.len() {
        let byte = bytes[idx];
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        if byte == b'"' {
            in_string = true;
        } else if byte == b'/' && bytes.get(idx + 1) == Some(&b'/') {
            return &line[..idx];
        }
    }
    line
}

fn count_brace_delta(code: &str) -> i32 {
    let mut delta = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    for byte in code.bytes() {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' => delta += 1,
            b'}' => delta -= 1,
            _ => {}
        }
    }
    delta
}

fn record_kind(kinds: &mut BTreeMap<String, (i64, i64)>, kind: String, line: i64) {
    let entry = kinds.entry(kind).or_insert((line, 0));
    entry.0 = entry.0.min(line);
    entry.1 += 1;
}

fn record_attribute_constructs(trimmed: &str, line: i64, kinds: &mut BTreeMap<String, (i64, i64)>) {
    if !trimmed.starts_with("#[") {
        return;
    }
    if trimmed.contains("test]") || trimmed.contains("::test") {
        record_kind(kinds, "rs:attr:test".to_string(), line);
    }
    if trimmed.contains("kani::proof") {
        record_kind(kinds, "rs:attr:kani-proof".to_string(), line);
    }
    if trimmed.contains("Subcommand") || trimmed.contains("Parser") {
        record_kind(kinds, "rs:attr:clap".to_string(), line);
    }
    if trimmed.contains("tauri::command") {
        record_kind(kinds, "rs:attr:tauri-command".to_string(), line);
    }
}

fn collect_imports(trimmed: &str, line: i64, imports: &mut Vec<Import>) {
    if imports.len() >= MAX_IMPORTS {
        return;
    }
    if let Some(caps) = MOD_DECL_RE.captures(trimmed) {
        if let Some(name) = caps.get(1) {
            imports.push(Import {
                module: format!("mod::{}", name.as_str()),
                name: Some(name.as_str().to_string()),
                line,
            });
        }
        return;
    }
    let Some(caps) = USE_RE.captures(trimmed) else {
        return;
    };
    let Some(path_match) = caps.get(1) else {
        return;
    };
    expand_use_tree(path_match.as_str().trim(), line, imports);
}

fn expand_use_group(base: &str, group: &str, line: i64, imports: &mut Vec<Import>) {
    let inner = group.trim_end_matches('}');
    for item in inner.split(',') {
        if imports.len() >= MAX_IMPORTS {
            break;
        }
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let name = item.split_whitespace().next().unwrap_or(item);
        let imported_name = (name != "self").then(|| name.to_string());
        imports.push(Import {
            module: base.to_string(),
            name: imported_name,
            line,
        });
    }
}

fn expand_use_tree(raw: &str, line: i64, imports: &mut Vec<Import>) {
    if let Some((prefix, group)) = raw.split_once('{') {
        let base = prefix.trim().trim_end_matches("::");
        expand_use_group(base, group, line, imports);
        return;
    }

    let cleaned = raw.split(" as ").next().unwrap_or(raw).trim();
    if let Some((module, name)) = cleaned.rsplit_once("::") {
        imports.push(Import {
            module: module.to_string(),
            name: Some(name.to_string()),
            line,
        });
    } else if !cleaned.is_empty() {
        imports.push(Import {
            module: cleaned.to_string(),
            name: None,
            line,
        });
    }
}

fn detect_declaration(
    trimmed: &str,
    line: i64,
    brace_depth: i32,
    open_blocks: &mut Vec<OpenBlock>,
    kinds: &mut BTreeMap<String, (i64, i64)>,
) {
    if let Some(caps) = FN_RE.captures(trimmed) {
        if let Some(name) = caps.get(1) {
            let kind = if open_blocks.iter().any(|block| block.kind == "impl") {
                "method"
            } else {
                "function"
            };
            open_blocks.push(OpenBlock {
                name: name.as_str().to_string(),
                kind: kind.to_string(),
                start_line: line,
                entry_depth: brace_depth,
            });
        }
        return;
    }
    if let Some(caps) = TYPE_RE.captures(trimmed) {
        if let (Some(kind_match), Some(name_match)) = (caps.get(1), caps.get(2)) {
            let kind = kind_match.as_str();
            if kind == "enum" {
                record_kind(kinds, "rs:enum".to_string(), line);
            }
            open_blocks.push(OpenBlock {
                name: name_match.as_str().to_string(),
                kind: kind.to_string(),
                start_line: line,
                entry_depth: brace_depth,
            });
        }
        return;
    }
    if let Some(caps) = IMPL_RE.captures(trimmed)
        && let Some(name) = caps.get(1)
    {
        open_blocks.push(OpenBlock {
            name: name.as_str().to_string(),
            kind: "impl".to_string(),
            start_line: line,
            entry_depth: brace_depth,
        });
    }
}

fn collect_calls(
    trimmed: &str,
    line: i64,
    caller: Option<&str>,
    calls: &mut Vec<Call>,
    kinds: &mut BTreeMap<String, (i64, i64)>,
) {
    if trimmed.starts_with("fn ") || trimmed.starts_with("pub fn ") || trimmed.starts_with("pub(") {
        return;
    }
    for caps in CALL_RE.captures_iter(trimmed) {
        let Some(callee_match) = caps.get(2) else {
            continue;
        };
        let callee = callee_match.as_str();
        if IGNORED_CALLEES.contains(&callee) {
            continue;
        }
        let is_macro = caps.get(3).is_some();
        if is_macro {
            match callee {
                "assert" | "assert_eq" | "assert_ne" | "debug_assert" | "debug_assert_eq" => {
                    record_kind(kinds, "rs:macro:assert".to_string(), line);
                }
                "proptest" => record_kind(kinds, "rs:macro:proptest".to_string(), line),
                _ => {}
            }
        }
        if callee == "route" {
            record_kind(kinds, "rs:call:route".to_string(), line);
        }
        if calls.len() < MAX_CALLS {
            calls.push(Call {
                caller: caller.map(str::to_string),
                callee: callee.to_string(),
                receiver: caps.get(1).map(|m| m.as_str().to_string()),
                line,
            });
        }
    }
}

fn close_completed_blocks(
    open_blocks: &mut Vec<OpenBlock>,
    brace_depth: i32,
    line: i64,
    symbols: &mut Vec<Symbol>,
) {
    while let Some(top) = open_blocks.last() {
        if brace_depth > top.entry_depth {
            break;
        }
        let Some(block) = open_blocks.pop() else {
            break;
        };
        if block.kind == "impl" {
            continue;
        }
        let parent = open_blocks.last().map(|outer| outer.name.clone());
        symbols.push(Symbol {
            name: block.name,
            kind: block.kind,
            line: block.start_line,
            end_line: line.max(block.start_line),
            parent,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_rust_graph_and_constructs() {
        let source = r"
use crate::store::{Store, Error};
mod helper;

#[derive(Debug)]
pub enum JobState {
    Pending,
    Running,
    Done,
}

impl JobState {
    pub fn advance(&self) -> Self {
        assert!(!matches!(self, JobState::Done));
        helper::next_step(self)
    }
}

#[test]
fn verifies_transition() {
    let state = JobState::Pending;
    let _ = state.advance();
}
";
        let extracted = extract_rust(source);
        assert!(
            extracted
                .symbols
                .iter()
                .any(|s| s.name == "JobState" && s.kind == "enum")
        );
        assert!(extracted.symbols.iter().any(|sym| {
            sym.name == "advance"
                && sym.kind == "method"
                && sym.parent.as_deref() == Some("JobState")
        }));
        assert!(
            extracted
                .imports
                .iter()
                .any(|i| i.module == "crate::store" && i.name.as_deref() == Some("Store"))
        );
        assert!(extracted.imports.iter().any(|i| i.module == "mod::helper"));
        assert!(extracted.constructs.iter().any(|c| c.kind == "rs:macro:assert"));
        assert!(extracted.constructs.iter().any(|c| c.kind == "rs:attr:test"));
    }
}
