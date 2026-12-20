//! Pure-Rust TypeScript, TSX, and JavaScript extractor: constructs, symbols, calls, and imports.

use crate::extract::{Extracted, Graph, Kinds, RECEIVER_CHARS, Symbol, plain_name};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TokKind {
    Ident,
    Str,
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Dot,
    Comma,
    Semi,
    Colon,
    At,
    Star,
    Arrow,
    Eq,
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
    "if",
    "for",
    "while",
    "switch",
    "catch",
    "return",
    "throw",
    "typeof",
    "void",
    "delete",
    "await",
    "yield",
    "case",
    "in",
    "of",
    "instanceof",
    "new",
    "function",
    "class",
    "export",
    "extends",
    "implements",
    "interface",
    "type",
    "enum",
    "const",
    "let",
    "var",
];

const METHOD_MODIFIERS: &[&str] = &[
    "public",
    "private",
    "protected",
    "static",
    "async",
    "readonly",
    "override",
    "abstract",
    "get",
    "set",
    "declare",
];

const NON_METHOD_KEYWORDS: &[&str] = &[
    "if",
    "for",
    "while",
    "switch",
    "catch",
    "return",
    "throw",
    "class",
    "function",
    "const",
    "let",
    "var",
    "new",
    "try",
    "else",
    "do",
    "case",
    "interface",
    "type",
    "enum",
];

pub(crate) fn extract_typescript(text: &str) -> Extracted {
    let tokens = tokenize(text);
    let mut kinds = Kinds::default();
    let mut graph = Graph::default();
    let mut non_call_parens = vec![false; tokens.len()];

    collect_symbols_and_imports(text, &tokens, &mut kinds, &mut graph, &mut non_call_parens);
    collect_decorators_and_calls(text, &tokens, &non_call_parens, &mut kinds, &mut graph);

    let (symbols, calls, imports) = graph.nest(false);
    Extracted {
        constructs: kinds.into_constructs(),
        symbols,
        calls,
        imports,
    }
}

fn is_ident_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte == b'$'
}

fn is_ident_continue(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

fn skip_line_comment(bytes: &[u8], index: &mut usize) {
    *index += 2;
    while *index < bytes.len() && bytes[*index] != b'\n' {
        *index += 1;
    }
}

fn skip_block_comment(bytes: &[u8], index: &mut usize, line: &mut i64) {
    *index += 2;
    while *index < bytes.len() {
        if bytes[*index] == b'\n' {
            *line += 1;
            *index += 1;
        } else if bytes[*index..].starts_with(b"*/") {
            *index += 2;
            break;
        } else {
            *index += 1;
        }
    }
}

fn read_string_token(text: &str, bytes: &[u8], index: &mut usize, line: &mut i64) -> Token {
    let quote = bytes[*index];
    let start = *index;
    let start_line = *line;
    *index += 1;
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
        *index += 1;
        if byte == quote {
            break;
        }
    }
    Token {
        kind: TokKind::Str,
        text: text[start..*index].to_string(),
        line: start_line,
        start,
    }
}

fn tokenize(text: &str) -> Vec<Token> {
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
        if bytes[index..].starts_with(b"//") {
            skip_line_comment(bytes, &mut index);
            continue;
        }
        if bytes[index..].starts_with(b"/*") {
            skip_block_comment(bytes, &mut index, &mut line);
            continue;
        }
        if matches!(byte, b'\'' | b'"' | b'`') {
            tokens.push(read_string_token(text, bytes, &mut index, &mut line));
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
        if bytes[index..].starts_with(b"=>") {
            tokens.push(Token {
                kind: TokKind::Arrow,
                text: "=>".to_string(),
                line,
                start: index,
            });
            index += 2;
            continue;
        }
        if bytes[index..].starts_with(b"?.") {
            tokens.push(Token {
                kind: TokKind::Dot,
                text: "?.".to_string(),
                line,
                start: index,
            });
            index += 2;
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
        b'{' => TokKind::LBrace,
        b'}' => TokKind::RBrace,
        b'(' => TokKind::LParen,
        b')' => TokKind::RParen,
        b'[' => TokKind::LBracket,
        b']' => TokKind::RBracket,
        b'.' => TokKind::Dot,
        b',' => TokKind::Comma,
        b';' => TokKind::Semi,
        b':' => TokKind::Colon,
        b'@' => TokKind::At,
        b'*' => TokKind::Star,
        b'=' => TokKind::Eq,
        _ => TokKind::Other,
    }
}

fn find_matching_delim(tokens: &[Token], open_idx: usize, open: TokKind, close: TokKind) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, token) in tokens.iter().enumerate().skip(open_idx) {
        if token.kind == open {
            depth += 1;
        } else if token.kind == close {
            depth -= 1;
            if depth == 0 {
                return Some(idx);
            }
        }
    }
    None
}

fn find_matching_angle(tokens: &[Token], open_idx: usize) -> Option<usize> {
    if tokens.get(open_idx)?.text != "<" {
        return None;
    }
    let mut depth = 0usize;
    for (idx, token) in tokens.iter().enumerate().skip(open_idx) {
        if token.text == "<" {
            depth += 1;
        } else if token.text == ">" {
            depth -= 1;
            if depth == 0 {
                return Some(idx);
            }
        } else if matches!(token.kind, TokKind::Semi | TokKind::LBrace | TokKind::RBrace) {
            return None;
        }
    }
    None
}

fn trim_quotes(raw: &str) -> &str {
    raw.trim_matches(|ch| matches!(ch, '"' | '\'' | '`'))
}

fn parse_specifier_list(tokens: &[Token], open_brace: usize, close_brace: usize, names: &mut Vec<String>) {
    let mut idx = open_brace + 1;
    while idx < close_brace {
        if tokens[idx].kind == TokKind::Comma {
            idx += 1;
            continue;
        }
        if tokens[idx].kind == TokKind::Ident && tokens[idx].text == "type" && idx + 1 < close_brace {
            idx += 1;
        }
        if tokens[idx].kind == TokKind::Ident
            && let Some(name) = plain_name(&tokens[idx].text)
        {
            names.push(name.to_string());
        }
        while idx < close_brace && tokens[idx].kind != TokKind::Comma {
            idx += 1;
        }
    }
}

fn record_import_names(module: &str, names: &[String], line: i64, kinds: &mut Kinds, graph: &mut Graph) {
    if !module.is_empty() && !module.starts_with('.') && !module.starts_with('/') {
        kinds.add(format!("ts:import:{module}"), line);
    }
    if names.is_empty() {
        graph.import(module, None, line);
        return;
    }
    for name in names {
        graph.import(module, Some(name), line);
    }
}

fn parse_import_statement(
    tokens: &[Token],
    start: usize,
    kinds: &mut Kinds,
    graph: &mut Graph,
) -> Option<usize> {
    let line = tokens[start].line;
    let next = tokens.get(start + 1)?;
    if next.kind == TokKind::LParen || next.kind == TokKind::Dot {
        return None;
    }
    if next.kind == TokKind::Str {
        record_import_names(trim_quotes(&next.text), &[], line, kinds, graph);
        return Some(start + 1);
    }

    let mut idx = start + 1;
    if tokens.get(idx).is_some_and(|t| t.kind == TokKind::Ident && t.text == "type") {
        idx += 1;
    }

    let mut names: Vec<String> = Vec::new();
    while idx < tokens.len() {
        let tok = &tokens[idx];
        if tok.kind == TokKind::Ident && tok.text == "from" {
            let source_tok = tokens.get(idx + 1)?;
            if source_tok.kind != TokKind::Str {
                return None;
            }
            record_import_names(trim_quotes(&source_tok.text), &names, line, kinds, graph);
            return Some(idx + 1);
        }
        if tok.kind == TokKind::Semi {
            return None;
        }
        idx = consume_import_clause_token(tokens, idx, &mut names)?;
    }
    None
}

fn consume_import_clause_token(tokens: &[Token], idx: usize, names: &mut Vec<String>) -> Option<usize> {
    match tokens[idx].kind {
        TokKind::Star => {
            names.push("*".to_string());
            let next = idx + 1;
            if tokens.get(next).is_some_and(|t| t.kind == TokKind::Ident && t.text == "as") {
                return Some(next + 2);
            }
            Some(next)
        }
        TokKind::LBrace => {
            let close = find_matching_delim(tokens, idx, TokKind::LBrace, TokKind::RBrace)?;
            parse_specifier_list(tokens, idx, close, names);
            Some(close + 1)
        }
        TokKind::Ident => {
            names.push("default".to_string());
            Some(idx + 1)
        }
        _ => Some(idx + 1),
    }
}

fn parse_reexport_statement(tokens: &[Token], start: usize, graph: &mut Graph) -> Option<usize> {
    let line = tokens[start].line;
    let mut idx = start + 1;
    if tokens.get(idx).is_some_and(|t| t.kind == TokKind::Ident && t.text == "type") {
        idx += 1;
    }
    let mut names: Vec<String> = Vec::new();
    match tokens.get(idx)?.kind {
        TokKind::Star => {
            names.push("*".to_string());
            idx += 1;
            if tokens.get(idx).is_some_and(|t| t.kind == TokKind::Ident && t.text == "as") {
                idx += 2;
            }
        }
        TokKind::LBrace => {
            let close = find_matching_delim(tokens, idx, TokKind::LBrace, TokKind::RBrace)?;
            parse_specifier_list(tokens, idx, close, &mut names);
            idx = close + 1;
        }
        _ => return None,
    }
    let from_tok = tokens.get(idx)?;
    if from_tok.kind != TokKind::Ident || from_tok.text != "from" {
        return None;
    }
    let source_tok = tokens.get(idx + 1)?;
    if source_tok.kind != TokKind::Str {
        return None;
    }
    let module = trim_quotes(&source_tok.text);
    if names.is_empty() {
        graph.import(module, None, line);
    } else {
        for name in &names {
            graph.import(module, Some(name), line);
        }
    }
    Some(idx + 1)
}

fn is_preceded_by_dot(tokens: &[Token], idx: usize) -> bool {
    idx > 0 && tokens[idx - 1].kind == TokKind::Dot
}

fn find_body_brace(tokens: &[Token], mut idx: usize) -> Option<usize> {
    while idx < tokens.len() {
        match tokens[idx].kind {
            TokKind::LBrace => return Some(idx),
            TokKind::Semi => return None,
            TokKind::LParen => {
                idx = find_matching_delim(tokens, idx, TokKind::LParen, TokKind::RParen)? + 1;
            }
            TokKind::LBracket => {
                idx = find_matching_delim(tokens, idx, TokKind::LBracket, TokKind::RBracket)? + 1;
            }
            _ => idx += 1,
        }
    }
    None
}

fn try_parse_class(
    tokens: &[Token],
    idx: usize,
    graph: &mut Graph,
    class_body_depths: &mut Vec<usize>,
    depth: usize,
) {
    let Some(name_tok) = tokens.get(idx + 1).filter(|t| t.kind == TokKind::Ident) else {
        return;
    };
    let Some(name) = plain_name(&name_tok.text) else {
        return;
    };

    let Some(open_brace) = find_body_brace(tokens, idx + 2) else {
        return;
    };
    let Some(close_brace) = find_matching_delim(tokens, open_brace, TokKind::LBrace, TokKind::RBrace) else {
        return;
    };

    graph.symbols.push(Symbol {
        name: name.to_string(),
        kind: "class".to_string(),
        line: tokens[idx].line,
        end_line: tokens[close_brace].line,
        parent: None,
    });
    class_body_depths.push(depth + 1);
}

fn try_parse_function(tokens: &[Token], idx: usize, graph: &mut Graph, non_call_parens: &mut [bool]) {
    let mut name_idx = idx + 1;
    if tokens.get(name_idx).is_some_and(|t| t.kind == TokKind::Star) {
        name_idx += 1;
    }
    let Some(name_tok) = tokens.get(name_idx).filter(|t| t.kind == TokKind::Ident) else {
        return;
    };
    let Some(name) = plain_name(&name_tok.text) else {
        return;
    };

    let mut cursor = name_idx + 1;
    if let Some(close_angle) = find_matching_angle(tokens, cursor) {
        cursor = close_angle + 1;
    }
    if tokens.get(cursor).is_none_or(|t| t.kind != TokKind::LParen) {
        return;
    }

    non_call_parens[cursor] = true;
    let Some(rparen) = find_matching_delim(tokens, cursor, TokKind::LParen, TokKind::RParen) else {
        return;
    };
    let Some(open_brace) = find_body_brace(tokens, rparen + 1) else {
        return;
    };
    let Some(close_brace) = find_matching_delim(tokens, open_brace, TokKind::LBrace, TokKind::RBrace) else {
        return;
    };

    graph.symbols.push(Symbol {
        name: name.to_string(),
        kind: "function".to_string(),
        line: tokens[idx].line,
        end_line: tokens[close_brace].line,
        parent: None,
    });
}

fn try_parse_var_function(tokens: &[Token], idx: usize, graph: &mut Graph) {
    let Some(name_tok) = tokens.get(idx + 1) else {
        return;
    };
    if name_tok.kind != TokKind::Ident {
        return;
    }
    let Some(name) = plain_name(&name_tok.text) else {
        return;
    };
    let mut cursor = idx + 2;
    while cursor < tokens.len() && tokens[cursor].kind != TokKind::Eq {
        if matches!(tokens[cursor].kind, TokKind::Semi | TokKind::LBrace | TokKind::RBrace) {
            return;
        }
        cursor += 1;
    }
    if cursor >= tokens.len() {
        return;
    }
    let mut rhs = cursor + 1;
    if tokens.get(rhs).is_some_and(|t| t.kind == TokKind::Ident && t.text == "async") {
        rhs += 1;
    }
    let is_fn_expr = tokens
        .get(rhs)
        .is_some_and(|t| t.kind == TokKind::Ident && t.text == "function");
    let arrow_body = if is_fn_expr {
        find_body_brace(tokens, rhs + 1)
    } else {
        find_arrow_body(tokens, rhs)
    };
    let Some(body_start) = arrow_body else {
        return;
    };
    let end_line = if tokens.get(body_start).is_some_and(|t| t.kind == TokKind::LBrace) {
        find_matching_delim(tokens, body_start, TokKind::LBrace, TokKind::RBrace)
            .map_or(tokens[body_start].line, |close| tokens[close].line)
    } else {
        find_expression_end_line(tokens, body_start)
    };
    graph.symbols.push(Symbol {
        name: name.to_string(),
        kind: "function".to_string(),
        line: name_tok.line,
        end_line,
        parent: None,
    });
}

fn scan_to_arrow(tokens: &[Token], mut cursor: usize) -> Option<usize> {
    while cursor < tokens.len() {
        let kind = tokens[cursor].kind;
        if kind == TokKind::Arrow {
            return Some(cursor + 1);
        }
        if matches!(kind, TokKind::Semi | TokKind::LBrace | TokKind::RBrace) {
            return None;
        }
        cursor += 1;
    }
    None
}

fn find_arrow_body(tokens: &[Token], mut idx: usize) -> Option<usize> {
    if let Some(close_angle) = find_matching_angle(tokens, idx) {
        idx = close_angle + 1;
    }
    match tokens.get(idx)?.kind {
        TokKind::LParen => {
            let rparen = find_matching_delim(tokens, idx, TokKind::LParen, TokKind::RParen)?;
            scan_to_arrow(tokens, rparen + 1)
        }
        TokKind::Ident => {
            let arrow = tokens.get(idx + 1)?;
            (arrow.kind == TokKind::Arrow).then_some(idx + 2)
        }
        _ => None,
    }
}

fn update_delim_depth(kind: TokKind, depth: &mut [i32; 3]) -> bool {
    match kind {
        TokKind::LParen => depth[0] += 1,
        TokKind::RParen => {
            if depth[0] == 0 {
                return false;
            }
            depth[0] -= 1;
        }
        TokKind::LBrace => depth[1] += 1,
        TokKind::RBrace => {
            if depth[1] == 0 {
                return false;
            }
            depth[1] -= 1;
        }
        TokKind::LBracket => depth[2] += 1,
        TokKind::RBracket => {
            if depth[2] == 0 {
                return false;
            }
            depth[2] -= 1;
        }
        _ => {}
    }
    true
}

fn find_expression_end_line(tokens: &[Token], start: usize) -> i64 {
    let mut depth = [0i32; 3];
    let mut last_line = tokens.get(start).map_or(1, |t| t.line);
    for token in tokens.iter().skip(start) {
        if depth == [0, 0, 0] && token.kind == TokKind::Semi {
            break;
        }
        if !update_delim_depth(token.kind, &mut depth) {
            break;
        }
        last_line = token.line;
    }
    last_line
}

fn try_parse_method(
    tokens: &[Token],
    idx: usize,
    graph: &mut Graph,
    non_call_parens: &mut [bool],
) -> Option<usize> {
    let mut cursor = idx;
    while cursor < tokens.len()
        && tokens[cursor].kind == TokKind::Ident
        && METHOD_MODIFIERS.contains(&tokens[cursor].text.as_str())
    {
        cursor += 1;
    }
    if tokens.get(cursor).is_some_and(|t| t.kind == TokKind::Star) {
        cursor += 1;
    }
    let name_tok = tokens.get(cursor)?;
    if name_tok.kind != TokKind::Ident || NON_METHOD_KEYWORDS.contains(&name_tok.text.as_str()) {
        return None;
    }
    let name = plain_name(&name_tok.text)?;
    let mut next = cursor + 1;
    if let Some(close_angle) = find_matching_angle(tokens, next) {
        next = close_angle + 1;
    }
    if tokens.get(next)?.kind != TokKind::LParen {
        return None;
    }
    let rparen = find_matching_delim(tokens, next, TokKind::LParen, TokKind::RParen)?;
    let mut body = rparen + 1;
    if tokens.get(body).is_some_and(|t| t.kind == TokKind::Colon) {
        body += 1;
        while body < tokens.len() && tokens[body].kind != TokKind::LBrace {
            if matches!(tokens[body].kind, TokKind::Semi | TokKind::Eq | TokKind::RBrace) {
                return None;
            }
            body += 1;
        }
    }
    if tokens.get(body)?.kind != TokKind::LBrace {
        return None;
    }
    let close_brace = find_matching_delim(tokens, body, TokKind::LBrace, TokKind::RBrace)?;
    non_call_parens[next] = true;
    graph.symbols.push(Symbol {
        name: name.to_string(),
        kind: "method".to_string(),
        line: tokens[idx].line,
        end_line: tokens[close_brace].line,
        parent: None,
    });
    Some(body)
}

fn is_statement_start(tokens: &[Token], idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    matches!(
        tokens[idx - 1].kind,
        TokKind::LBrace | TokKind::RBrace | TokKind::Semi
    ) || tokens[idx - 1].line < tokens[idx].line
}

fn handle_ident_token(
    tokens: &[Token],
    idx: usize,
    brace_depth: usize,
    class_body_depths: &mut Vec<usize>,
    kinds: &mut Kinds,
    graph: &mut Graph,
    non_call_parens: &mut [bool],
) -> usize {
    if class_body_depths.last().copied() == Some(brace_depth)
        && is_statement_start(tokens, idx)
        && let Some(body_open) = try_parse_method(tokens, idx, graph, non_call_parens)
    {
        return body_open;
    }
    match tokens[idx].text.as_str() {
        "import" => parse_import_statement(tokens, idx, kinds, graph).map_or(idx + 1, |end| end + 1),
        "export" => parse_reexport_statement(tokens, idx, graph).map_or(idx + 1, |end| end + 1),
        "class" => {
            try_parse_class(tokens, idx, graph, class_body_depths, brace_depth);
            idx + 1
        }
        "function" => {
            try_parse_function(tokens, idx, graph, non_call_parens);
            idx + 1
        }
        "const" | "let" | "var" => {
            try_parse_var_function(tokens, idx, graph);
            idx + 1
        }
        _ => idx + 1,
    }
}

fn collect_symbols_and_imports(
    _text: &str,
    tokens: &[Token],
    kinds: &mut Kinds,
    graph: &mut Graph,
    non_call_parens: &mut [bool],
) {
    let mut brace_depth = 0usize;
    let mut class_body_depths: Vec<usize> = Vec::new();
    let mut idx = 0;

    while idx < tokens.len() {
        let kind = tokens[idx].kind;
        if kind == TokKind::LBrace {
            brace_depth += 1;
            idx += 1;
            continue;
        }
        if kind == TokKind::RBrace {
            if class_body_depths.last().copied() == Some(brace_depth) {
                class_body_depths.pop();
            }
            brace_depth = brace_depth.saturating_sub(1);
            idx += 1;
            continue;
        }
        if kind == TokKind::Ident && !is_preceded_by_dot(tokens, idx) {
            idx = handle_ident_token(
                tokens,
                idx,
                brace_depth,
                &mut class_body_depths,
                kinds,
                graph,
                non_call_parens,
            );
            continue;
        }
        idx += 1;
    }
}

fn collect_decorators_and_calls(
    text: &str,
    tokens: &[Token],
    non_call_parens: &[bool],
    kinds: &mut Kinds,
    graph: &mut Graph,
) {
    for (idx, tok) in tokens.iter().enumerate() {
        if tok.kind == TokKind::At {
            record_decorator(tokens, idx, kinds);
            continue;
        }
        if tok.kind != TokKind::LParen || non_call_parens[idx] {
            continue;
        }
        record_call_at_paren(text, tokens, idx, kinds, graph);
    }
}

fn record_decorator(tokens: &[Token], at_idx: usize, kinds: &mut Kinds) {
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
        kinds.add(format!("ts:decorator:{name}"), tokens[at_idx].line);
    }
}

fn find_callee_ident(tokens: &[Token], lparen_idx: usize) -> Option<usize> {
    if lparen_idx == 0 {
        return None;
    }
    let prev = lparen_idx - 1;
    if tokens[prev].kind == TokKind::Ident {
        return Some(prev);
    }
    if tokens[prev].text != ">" {
        return None;
    }
    let mut depth = 0usize;
    for idx in (0..=prev).rev() {
        if tokens[idx].text == ">" {
            depth += 1;
        } else if tokens[idx].text == "<" {
            depth -= 1;
            if depth == 0 {
                let before = idx.checked_sub(1)?;
                return (tokens[before].kind == TokKind::Ident).then_some(before);
            }
        }
    }
    None
}

fn step_back_balanced(tokens: &[Token], idx: usize, open: TokKind, close: TokKind) -> (usize, bool) {
    let Some(open_idx) = find_matching_open(tokens, idx, open, close) else {
        return (idx, false);
    };
    if open_idx > 0 && tokens[open_idx - 1].kind == TokKind::Ident {
        return (open_idx - 1, true);
    }
    (open_idx, false)
}

fn receiver_chain_start(tokens: &[Token], mut idx: usize) -> usize {
    while idx >= 2 && tokens[idx - 1].kind == TokKind::Dot {
        idx -= 2;
        let pair = match tokens[idx].kind {
            TokKind::Ident => continue,
            TokKind::RParen => (TokKind::LParen, TokKind::RParen),
            TokKind::RBracket => (TokKind::LBracket, TokKind::RBracket),
            _ => return idx + 1,
        };
        let (next, cont) = step_back_balanced(tokens, idx, pair.0, pair.1);
        idx = next;
        if !cont {
            return idx;
        }
    }
    idx
}

fn find_matching_open(tokens: &[Token], close_idx: usize, open: TokKind, close: TokKind) -> Option<usize> {
    let mut depth = 0usize;
    for idx in (0..=close_idx).rev() {
        if tokens[idx].kind == close {
            depth += 1;
        } else if tokens[idx].kind == open {
            depth -= 1;
            if depth == 0 {
                return Some(idx);
            }
        }
    }
    None
}

fn format_receiver(text: &str, start_byte: usize, end_byte: usize) -> Option<String> {
    let raw = text.get(start_byte..end_byte)?;
    let flat = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    (!flat.is_empty()).then(|| flat.chars().take(RECEIVER_CHARS).collect())
}

fn record_call_at_paren(
    text: &str,
    tokens: &[Token],
    lparen_idx: usize,
    kinds: &mut Kinds,
    graph: &mut Graph,
) {
    let Some(callee_idx) = find_callee_ident(tokens, lparen_idx) else {
        return;
    };
    let callee_tok = &tokens[callee_idx];
    if NON_CALL_KEYWORDS.contains(&callee_tok.text.as_str()) {
        return;
    }
    let Some(callee) = plain_name(&callee_tok.text) else {
        return;
    };

    let chain_start = receiver_chain_start(tokens, callee_idx);
    let is_new = chain_start > 0
        && tokens[chain_start - 1].kind == TokKind::Ident
        && tokens[chain_start - 1].text == "new"
        && !is_preceded_by_dot(tokens, chain_start - 1);

    let has_receiver = callee_idx > 0
        && tokens[callee_idx - 1].kind == TokKind::Dot
        && chain_start < callee_idx - 1;
    let receiver = if has_receiver {
        let dot_start = tokens[callee_idx - 1].start;
        format_receiver(text, tokens[chain_start].start, dot_start)
    } else {
        None
    };

    let prefix = if is_new { "ts:new" } else { "ts:call" };
    let line = if is_new {
        tokens[chain_start - 1].line
    } else {
        tokens[chain_start].line
    };
    kinds.add(format!("{prefix}:{callee}"), line);
    graph.call(callee, receiver, line);
}
