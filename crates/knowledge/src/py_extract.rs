//! Pure-Rust Python extractor: constructs, symbols, calls, and imports.

use crate::extract::{Extracted, Graph, Kinds, RECEIVER_CHARS, Symbol, plain_name};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TokKind {
    Ident,
    Str,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Dot,
    Comma,
    Colon,
    At,
    Star,
    Other,
}

#[derive(Clone, Debug)]
struct Token {
    kind: TokKind,
    text: String,
    line: i64,
    start: usize,
}

const NON_CALL_KEYWORDS: &[&str] = &[
    "if", "elif", "while", "for", "return", "yield", "assert", "del", "raise",
    "with", "except", "lambda", "and", "or", "not", "in", "is", "def", "class",
    "import", "from", "as", "pass", "break", "continue", "global", "nonlocal",
];

struct OpenBlock {
    name: String,
    kind: String,
    start_line: i64,
    indent: usize,
    last_body_line: i64,
}

pub(crate) fn extract_python(text: &str) -> Extracted {
    let mut kinds = Kinds::default();
    let mut graph = Graph::default();

    extract_symbols_and_imports(text, &mut kinds, &mut graph);
    let tokens = tokenize_python(text);
    extract_decorators_and_calls(text, &tokens, &mut kinds, &mut graph);

    let (symbols, calls, imports) = graph.nest(true);
    Extracted {
        constructs: kinds.into_constructs(),
        symbols,
        calls,
        imports,
    }
}

fn leading_indent(line: &str) -> usize {
    line.bytes()
        .take_while(|byte| matches!(byte, b' ' | b'\t'))
        .map(|byte| if byte == b'\t' { 4 } else { 1 })
        .sum()
}

fn parse_def_or_class(trimmed: &str) -> Option<(&'static str, &str)> {
    let rest = trimmed.strip_prefix("async ").map_or(trimmed, str::trim_start);
    if let Some(after_def) = rest.strip_prefix("def ") {
        let name = after_def
            .trim_start()
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .next()?;
        return plain_name(name).map(|valid| ("function", valid));
    }
    if let Some(after_class) = trimmed.strip_prefix("class ") {
        let name = after_class
            .trim_start()
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .next()?;
        return plain_name(name).map(|valid| ("class", valid));
    }
    None
}

fn close_blocks(open: &mut Vec<OpenBlock>, indent: usize, graph: &mut Graph) {
    while let Some(top) = open.last() {
        if indent > top.indent {
            break;
        }
        let Some(block) = open.pop() else {
            break;
        };
        graph.symbols.push(Symbol {
            name: block.name,
            kind: block.kind,
            line: block.start_line,
            end_line: block.last_body_line.max(block.start_line),
            parent: None,
        });
    }
}

fn parse_py_import_line(trimmed: &str, line_no: i64, kinds: &mut Kinds, graph: &mut Graph) {
    if let Some(rest) = trimmed.strip_prefix("import ") {
        let code = rest.split('#').next().unwrap_or(rest);
        for part in code.split(',') {
            let module = part.split(" as ").next().unwrap_or(part).trim();
            if !module.is_empty() {
                kinds.add(format!("py:import:{module}"), line_no);
                graph.import(module, None, line_no);
            }
        }
    }
}

fn parse_py_from_import(stmt: &str, line_no: i64, kinds: &mut Kinds, graph: &mut Graph) {
    let Some(rest) = stmt.strip_prefix("from ") else {
        return;
    };
    let Some((module_part, names_part)) = rest.split_once(" import ") else {
        return;
    };
    let module = module_part.trim();
    if !module.is_empty() && !module.starts_with('.') {
        kinds.add(format!("py:import:{module}"), line_no);
    }
    let cleaned = names_part.trim().trim_start_matches('(').trim_end_matches(')');
    let mut names = Vec::new();
    for raw in cleaned.split(',') {
        let without_comment = raw.split('#').next().unwrap_or(raw).trim();
        let item = without_comment.split(" as ").next().unwrap_or(without_comment).trim();
        if !item.is_empty() {
            names.push(item.to_string());
        }
    }
    if names.is_empty() {
        graph.import(module, None, line_no);
    } else {
        for name in &names {
            graph.import(module, Some(name), line_no);
        }
    }
}

fn extract_symbols_and_imports(text: &str, kinds: &mut Kinds, graph: &mut Graph) {
    let lines: Vec<&str> = text.lines().collect();
    let mut open: Vec<OpenBlock> = Vec::new();
    let mut in_triple: Option<&str> = None;
    let mut idx = 0;

    while idx < lines.len() {
        let line = lines[idx];
        let line_no = idx as i64 + 1;
        let trimmed = line.trim();

        if let Some(delim) = in_triple {
            if trimmed.contains(delim) {
                in_triple = None;
            }
            for block in &mut open {
                block.last_body_line = line_no;
            }
            idx += 1;
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            idx += 1;
            continue;
        }
        if let Some(delim) = starts_unclosed_triple(trimmed) {
            in_triple = Some(delim);
            for block in &mut open {
                block.last_body_line = line_no;
            }
            idx += 1;
            continue;
        }

        let indent = leading_indent(line);
        close_blocks(&mut open, indent, graph);

        for block in &mut open {
            block.last_body_line = line_no;
        }

        if let Some((kind, name)) = parse_def_or_class(trimmed) {
            open.push(OpenBlock {
                name: name.to_string(),
                kind: kind.to_string(),
                start_line: line_no,
                indent,
                last_body_line: line_no,
            });
        } else if trimmed.starts_with("import ") {
            parse_py_import_line(trimmed, line_no, kinds, graph);
        } else if trimmed.starts_with("from ") {
            let mut combined = trimmed.to_string();
            while combined.contains('(') && !combined.contains(')') && idx + 1 < lines.len() {
                idx += 1;
                combined.push(' ');
                combined.push_str(lines[idx].trim());
            }
            parse_py_from_import(&combined, line_no, kinds, graph);
        }
        idx += 1;
    }

    while let Some(block) = open.pop() {
        graph.symbols.push(Symbol {
            name: block.name,
            kind: block.kind,
            line: block.start_line,
            end_line: block.last_body_line.max(block.start_line),
            parent: None,
        });
    }
    graph
        .symbols
        .sort_by(|a, b| a.line.cmp(&b.line).then(a.name.cmp(&b.name)));
}

fn starts_unclosed_triple(trimmed: &str) -> Option<&'static str> {
    for delim in ["\"\"\"", "'''"] {
        if let Some(after) = trimmed.strip_prefix(delim)
            && !after.contains(delim)
        {
            return Some(delim);
        }
    }
    None
}

fn is_ident_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_'
}

fn is_ident_continue(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn skip_py_string(bytes: &[u8], index: &mut usize, line: &mut i64) {
    let quote = bytes[*index];
    let triple = bytes.get(*index..*index + 3) == Some(&[quote, quote, quote]);
    *index += if triple { 3 } else { 1 };
    while *index < bytes.len() {
        let byte = bytes[*index];
        if byte == b'\\' {
            if bytes.get(*index + 1) == Some(&b'\n') {
                *line += 1;
            }
            *index = (*index + 2).min(bytes.len());
            continue;
        }
        if byte == b'\n' {
            *line += 1;
        }
        if triple && bytes.get(*index..*index + 3) == Some(&[quote, quote, quote]) {
            *index += 3;
            return;
        }
        *index += 1;
        if !triple && byte == quote {
            return;
        }
    }
}

fn tokenize_python(text: &str) -> Vec<Token> {
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    let mut line: i64 = 1;

    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'\n' {
            line += 1;
            index += 1;
            continue;
        }
        if byte.is_ascii_whitespace() {
            index += 1;
            continue;
        }
        if byte == b'#' {
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if matches!(byte, b'\'' | b'"') {
            let start = index;
            let start_line = line;
            skip_py_string(bytes, &mut index, &mut line);
            tokens.push(Token {
                kind: TokKind::Str,
                text: text[start..index].to_string(),
                line: start_line,
                start,
            });
            continue;
        }
        if is_ident_start(byte) {
            let start = index;
            index += 1;
            while index < bytes.len() && is_ident_continue(bytes[index]) {
                index += 1;
            }
            tokens.push(Token {
                kind: TokKind::Ident,
                text: text[start..index].to_string(),
                line,
                start,
            });
            continue;
        }
        let kind = punctuation_kind(byte);
        let char_len = text[index..].chars().next().map_or(1, char::len_utf8);
        tokens.push(Token {
            kind,
            text: text[index..index + char_len].to_string(),
            line,
            start: index,
        });
        index += char_len;
    }
    tokens
}

fn punctuation_kind(byte: u8) -> TokKind {
    match byte {
        b'(' => TokKind::LParen,
        b')' => TokKind::RParen,
        b'[' => TokKind::LBracket,
        b']' => TokKind::RBracket,
        b'{' => TokKind::LBrace,
        b'}' => TokKind::RBrace,
        b'.' => TokKind::Dot,
        b',' => TokKind::Comma,
        b':' => TokKind::Colon,
        b'@' => TokKind::At,
        b'*' => TokKind::Star,
        _ => TokKind::Other,
    }
}

fn find_matching(tokens: &[Token], open_idx: usize, open: TokKind, close: TokKind) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, tok) in tokens.iter().enumerate().skip(open_idx) {
        if tok.kind == open {
            depth += 1;
        } else if tok.kind == close {
            depth -= 1;
            if depth == 0 {
                return Some(idx);
            }
        }
    }
    None
}

fn mark_header_parens(tokens: &[Token]) -> Vec<bool> {
    let mut skip = vec![false; tokens.len()];
    for idx in 0..tokens.len() {
        if tokens[idx].kind == TokKind::Ident
            && matches!(tokens[idx].text.as_str(), "def" | "class")
            && tokens.get(idx + 1).is_some_and(|t| t.kind == TokKind::Ident)
            && tokens.get(idx + 2).is_some_and(|t| t.kind == TokKind::LParen)
        {
            skip[idx + 2] = true;
        }
    }
    skip
}

fn record_py_decorator(tokens: &[Token], at_idx: usize, kinds: &mut Kinds) {
    let mut cursor = at_idx + 1;
    let Some(first) = tokens.get(cursor) else {
        return;
    };
    if first.kind != TokKind::Ident {
        return;
    }
    let mut last_name = first.text.as_str();
    cursor += 1;
    while cursor + 1 < tokens.len()
        && tokens[cursor].kind == TokKind::Dot
        && tokens[cursor + 1].kind == TokKind::Ident
    {
        last_name = tokens[cursor + 1].text.as_str();
        cursor += 2;
    }
    if let Some(name) = plain_name(last_name) {
        kinds.add(format!("py:decorator:{name}"), tokens[at_idx].line);
    }
}

fn extract_decorators_and_calls(text: &str, tokens: &[Token], kinds: &mut Kinds, graph: &mut Graph) {
    let skip_parens = mark_header_parens(tokens);
    for (idx, tok) in tokens.iter().enumerate() {
        if tok.kind == TokKind::At {
            record_py_decorator(tokens, idx, kinds);
        }
    }
    scan_range_calls(text, tokens, 0, tokens.len(), &skip_parens, kinds, graph);
}

enum Suffix {
    Attr(usize),
    Call(usize, usize),
    Index(usize, usize),
}

fn next_suffix(
    tokens: &[Token],
    cursor: usize,
    end: usize,
    skip_parens: &[bool],
) -> Option<(Suffix, usize)> {
    match tokens[cursor].kind {
        TokKind::Dot if cursor + 1 < end && tokens[cursor + 1].kind == TokKind::Ident => {
            Some((Suffix::Attr(cursor + 1), cursor + 2))
        }
        TokKind::LParen if !skip_parens[cursor] => {
            let close = find_matching(tokens, cursor, TokKind::LParen, TokKind::RParen)?;
            (close < end).then_some((Suffix::Call(cursor, close), close + 1))
        }
        TokKind::LBracket => {
            let close = find_matching(tokens, cursor, TokKind::LBracket, TokKind::RBracket)?;
            (close < end).then_some((Suffix::Index(cursor, close), close + 1))
        }
        _ => None,
    }
}

fn parse_postfix_chain(
    tokens: &[Token],
    start: usize,
    end: usize,
    skip_parens: &[bool],
) -> (usize, Vec<Suffix>) {
    let mut cursor = start + 1;
    let mut suffixes = Vec::new();
    while cursor < end {
        let Some((suffix, next_cursor)) = next_suffix(tokens, cursor, end, skip_parens) else {
            break;
        };
        suffixes.push(suffix);
        cursor = next_cursor;
    }
    (cursor, suffixes)
}

fn format_receiver(text: &str, start_byte: usize, end_byte: usize) -> Option<String> {
    let raw = text.get(start_byte..end_byte)?;
    let flat = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    (!flat.is_empty()).then(|| flat.chars().take(RECEIVER_CHARS).collect())
}

fn emit_chain_calls(
    text: &str,
    tokens: &[Token],
    base_idx: usize,
    suffixes: &[Suffix],
    skip_parens: &[bool],
    kinds: &mut Kinds,
    graph: &mut Graph,
) {
    let Some(last_call_pos) = suffixes.iter().rposition(|s| matches!(s, Suffix::Call(_, _))) else {
        for suffix in suffixes {
            if let Suffix::Index(open, close) = *suffix {
                scan_range_calls(text, tokens, open + 1, close, skip_parens, kinds, graph);
            }
        }
        return;
    };

    let Suffix::Call(open_paren, close_paren) = suffixes[last_call_pos] else {
        return;
    };

    if last_call_pos == 0 {
        let base = &tokens[base_idx];
        if base.kind == TokKind::Ident
            && !NON_CALL_KEYWORDS.contains(&base.text.as_str())
            && let Some(callee) = plain_name(&base.text)
        {
            kinds.add(format!("py:call:{callee}"), base.line);
            graph.call(callee, None, base.line);
        }
    } else if let Suffix::Attr(attr_idx) = suffixes[last_call_pos - 1]
        && let Some(callee) = plain_name(&tokens[attr_idx].text)
    {
        let dot_start = tokens[attr_idx - 1].start;
        let receiver = format_receiver(text, tokens[base_idx].start, dot_start);
        let line = tokens[base_idx].line;
        kinds.add(format!("py:call:{callee}"), line);
        graph.call(callee, receiver, line);
    }

    emit_chain_calls(
        text,
        tokens,
        base_idx,
        &suffixes[..last_call_pos],
        skip_parens,
        kinds,
        graph,
    );
    scan_range_calls(text, tokens, open_paren + 1, close_paren, skip_parens, kinds, graph);
    for suffix in &suffixes[last_call_pos + 1..] {
        if let Suffix::Index(open, close) = *suffix {
            scan_range_calls(text, tokens, open + 1, close, skip_parens, kinds, graph);
        }
    }
}

fn scan_range_calls(
    text: &str,
    tokens: &[Token],
    start: usize,
    end: usize,
    skip_parens: &[bool],
    kinds: &mut Kinds,
    graph: &mut Graph,
) {
    let mut idx = start;
    while idx < end {
        let tok = &tokens[idx];
        if tok.kind == TokKind::Ident {
            if NON_CALL_KEYWORDS.contains(&tok.text.as_str()) {
                idx += 1;
                continue;
            }
            let (next_idx, suffixes) = parse_postfix_chain(tokens, idx, end, skip_parens);
            if !suffixes.is_empty() {
                emit_chain_calls(text, tokens, idx, &suffixes, skip_parens, kinds, graph);
                idx = next_idx;
                continue;
            }
        }
        idx += 1;
    }
}
