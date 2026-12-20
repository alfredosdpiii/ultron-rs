//! Minimal YAML 1.2 parser for markdown frontmatter, producing [`JsonValue`].

use ultron_json::{JsonMap, JsonValue};

/// Parse a YAML frontmatter document into a [`JsonValue`].
pub(crate) fn parse_yaml(input: &str) -> Result<JsonValue, String> {
    let lines: Vec<&str> = input.split('\n').collect();
    let mut parser = Parser { lines, pos: 0 };
    parser.skip_blank_and_comments();
    if parser.pos >= parser.lines.len() {
        return Ok(JsonValue::Null);
    }
    let indent = leading_spaces(parser.lines[parser.pos]);
    let value = parser.parse_block(indent)?;
    parser.skip_blank_and_comments();
    if parser.pos < parser.lines.len() {
        return Err(format!("unexpected trailing YAML at line {}", parser.pos + 1));
    }
    Ok(value)
}

struct Parser<'a> {
    lines: Vec<&'a str>,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn skip_blank_and_comments(&mut self) {
        while self.pos < self.lines.len() {
            let trimmed = self.lines[self.pos].trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek_line(&self) -> Option<(usize, &'a str)> {
        let mut idx = self.pos;
        while idx < self.lines.len() {
            let line = self.lines[idx];
            let trimmed = line.trim();
            if !trimmed.is_empty() && !trimmed.starts_with('#') {
                return Some((leading_spaces(line), &line[leading_spaces(line)..]));
            }
            idx += 1;
        }
        None
    }

    fn parse_block(&mut self, indent: usize) -> Result<JsonValue, String> {
        self.skip_blank_and_comments();
        let Some((line_indent, content)) = self.peek_line() else {
            return Ok(JsonValue::Null);
        };
        if line_indent < indent {
            return Ok(JsonValue::Null);
        }
        if is_seq_item(content) {
            return self.parse_sequence(line_indent);
        }
        if find_mapping_colon(content).is_some() {
            return self.parse_mapping(line_indent);
        }
        self.pos += 1;
        parse_inline_value(content)
    }

    fn parse_sequence(&mut self, indent: usize) -> Result<JsonValue, String> {
        let mut items = Vec::new();
        loop {
            self.skip_blank_and_comments();
            let Some((line_indent, content)) = self.peek_line() else {
                break;
            };
            if line_indent != indent || !is_seq_item(content) {
                break;
            }
            self.pos += 1;
            let rest = content.strip_prefix('-').unwrap_or("").trim_start();
            let item = self.parse_seq_item(indent, content, rest)?;
            items.push(item);
        }
        Ok(JsonValue::Array(items))
    }

    fn parse_seq_item(
        &mut self,
        seq_indent: usize,
        raw_content: &'a str,
        rest: &'a str,
    ) -> Result<JsonValue, String> {
        if rest.is_empty() || rest.starts_with('#') {
            return match self.peek_line() {
                Some((next_indent, _)) if next_indent > seq_indent => {
                    self.parse_block(next_indent)
                }
                _ => Ok(JsonValue::Null),
            };
        }
        if let Some(colon) = find_mapping_colon(rest) {
            let item_indent = seq_indent + (raw_content.len() - rest.len());
            let mut map = JsonMap::new();
            self.insert_mapping_entry(&mut map, item_indent, rest, colon)?;
            self.parse_mapping_entries(&mut map, item_indent)?;
            return Ok(JsonValue::Object(map));
        }
        if let Some(header) = parse_block_scalar_header(rest) {
            return Ok(JsonValue::String(self.parse_block_scalar(seq_indent, header)));
        }
        parse_inline_value(rest)
    }

    fn parse_mapping(&mut self, indent: usize) -> Result<JsonValue, String> {
        let mut map = JsonMap::new();
        self.parse_mapping_entries(&mut map, indent)?;
        Ok(JsonValue::Object(map))
    }

    fn parse_mapping_entries(
        &mut self,
        map: &mut JsonMap,
        indent: usize,
    ) -> Result<(), String> {
        loop {
            self.skip_blank_and_comments();
            let Some((line_indent, content)) = self.peek_line() else {
                break;
            };
            if line_indent < indent {
                break;
            }
            if line_indent > indent {
                return Err(format!("unexpected indentation at line {}", self.pos + 1));
            }
            let Some(colon) = find_mapping_colon(content) else {
                return Err(format!("expected mapping key at line {}", self.pos + 1));
            };
            self.pos += 1;
            self.insert_mapping_entry(map, indent, content, colon)?;
        }
        Ok(())
    }

    fn insert_mapping_entry(
        &mut self,
        map: &mut JsonMap,
        indent: usize,
        content: &'a str,
        colon: usize,
    ) -> Result<(), String> {
        let raw_key = content[..colon].trim();
        let key = parse_key(raw_key)?;
        let rest = content[colon + 1..].trim_start();
        let value = self.parse_mapping_value(indent, rest)?;
        map.insert(key, value);
        Ok(())
    }

    fn parse_mapping_value(
        &mut self,
        indent: usize,
        rest: &'a str,
    ) -> Result<JsonValue, String> {
        if rest.is_empty() || rest.starts_with('#') {
            return match self.peek_line() {
                Some((next_indent, _)) if next_indent > indent => self.parse_block(next_indent),
                Some((next_indent, next_content))
                    if next_indent == indent && is_seq_item(next_content) =>
                {
                    self.parse_sequence(next_indent)
                }
                _ => Ok(JsonValue::Null),
            };
        }
        if let Some(header) = parse_block_scalar_header(rest) {
            return Ok(JsonValue::String(self.parse_block_scalar(indent, header)));
        }
        parse_inline_value(rest)
    }

    fn parse_block_scalar(&mut self, parent_indent: usize, header: BlockScalar) -> String {
        let mut raw_lines: Vec<&str> = Vec::new();
        let mut block_indent: Option<usize> = header.explicit_indent.map(|n| parent_indent + n);

        while self.pos < self.lines.len() {
            let line = self.lines[self.pos];
            if line.trim().is_empty() {
                raw_lines.push("");
                self.pos += 1;
                continue;
            }
            let spaces = leading_spaces(line);
            let needed = block_indent.unwrap_or(parent_indent + 1);
            if spaces < needed {
                break;
            }
            let content_indent = *block_indent.get_or_insert(spaces);
            let stripped = if line.len() >= content_indent {
                &line[content_indent..]
            } else {
                ""
            };
            raw_lines.push(stripped);
            self.pos += 1;
        }

        finish_block_scalar(&raw_lines, header)
    }
}

#[derive(Clone, Copy)]
enum ScalarStyle {
    Literal,
    Folded,
}

#[derive(Clone, Copy)]
enum Chomp {
    Clip,
    Strip,
    Keep,
}

#[derive(Clone, Copy)]
struct BlockScalar {
    style: ScalarStyle,
    chomp: Chomp,
    explicit_indent: Option<usize>,
}

fn parse_block_scalar_header(rest: &str) -> Option<BlockScalar> {
    let mut chars = rest.chars();
    let style = match chars.next()? {
        '|' => ScalarStyle::Literal,
        '>' => ScalarStyle::Folded,
        _ => return None,
    };
    let mut chomp = Chomp::Clip;
    let mut explicit_indent = None;
    for ch in chars {
        match ch {
            '-' => chomp = Chomp::Strip,
            '+' => chomp = Chomp::Keep,
            '1'..='9' => explicit_indent = Some((ch as u8 - b'0') as usize),
            ' ' | '\t' => break,
            '#' => break,
            _ => return None,
        }
    }
    Some(BlockScalar {
        style,
        chomp,
        explicit_indent,
    })
}

fn finish_block_scalar(lines: &[&str], header: BlockScalar) -> String {
    let trailing_blanks = lines.iter().rev().take_while(|line| line.is_empty()).count();
    let content_end = lines.len() - trailing_blanks;
    let body_lines = &lines[..content_end];

    let mut out = match header.style {
        ScalarStyle::Literal => body_lines.join("\n"),
        ScalarStyle::Folded => fold_lines(body_lines),
    };

    match header.chomp {
        Chomp::Strip => {}
        Chomp::Clip => {
            if !body_lines.is_empty() {
                out.push('\n');
            }
        }
        Chomp::Keep => {
            if !body_lines.is_empty() {
                out.push('\n');
            }
            for _ in 0..trailing_blanks {
                out.push('\n');
            }
        }
    }
    out
}

fn fold_lines(lines: &[&str]) -> String {
    let mut out = String::new();
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            let prev = lines[idx - 1];
            let keep_newline = line.is_empty()
                || prev.is_empty()
                || prev.starts_with(' ')
                || line.starts_with(' ');
            let sep = if keep_newline { "\n" } else { " " };
            out.push_str(sep);
        }
        out.push_str(line);
    }
    out
}

fn leading_spaces(line: &str) -> usize {
    line.bytes().take_while(|byte| *byte == b' ').count()
}

fn is_seq_item(content: &str) -> bool {
    content == "-" || content.starts_with("- ")
}

fn find_mapping_colon(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut quote: Option<u8> = None;
    let mut depth = 0usize;
    let mut idx = 0;
    while idx < bytes.len() {
        let byte = bytes[idx];
        if let Some(active) = quote {
            if active == b'"' && byte == b'\\' {
                idx += 2;
                continue;
            }
            if byte == active {
                quote = None;
            }
            idx += 1;
            continue;
        }
        match byte {
            b'"' | b'\'' => quote = Some(byte),
            b'[' | b'{' => depth += 1,
            b']' | b'}' => depth = depth.saturating_sub(1),
            b':' if depth == 0 && (idx + 1 == bytes.len() || bytes[idx + 1] == b' ') => {
                return Some(idx);
            }
            _ => {}
        }
        idx += 1;
    }
    None
}

fn parse_key(raw: &str) -> Result<String, String> {
    if raw.is_empty() {
        return Err("empty YAML mapping key".to_string());
    }
    if raw.starts_with('"') {
        let (parsed, rest) = parse_double_quoted(raw)?;
        if !rest.trim().is_empty() {
            return Err("unexpected characters after quoted key".to_string());
        }
        return Ok(parsed);
    }
    if raw.starts_with('\'') {
        let (parsed, rest) = parse_single_quoted(raw)?;
        if !rest.trim().is_empty() {
            return Err("unexpected characters after quoted key".to_string());
        }
        return Ok(parsed);
    }
    if raw.contains(':') {
        return Err(format!("invalid YAML key: {raw}"));
    }
    Ok(raw.to_string())
}

fn parse_inline_value(raw: &str) -> Result<JsonValue, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(JsonValue::Null);
    }
    if trimmed.starts_with('[') {
        let (val, rest) = parse_flow_array(trimmed)?;
        ensure_trailing_comment_only(rest)?;
        return Ok(val);
    }
    if trimmed.starts_with('{') {
        let (val, rest) = parse_flow_object(trimmed)?;
        ensure_trailing_comment_only(rest)?;
        return Ok(val);
    }
    if trimmed.starts_with('"') {
        let (text, rest) = parse_double_quoted(trimmed)?;
        ensure_trailing_comment_only(rest)?;
        return Ok(JsonValue::String(text));
    }
    if trimmed.starts_with('\'') {
        let (text, rest) = parse_single_quoted(trimmed)?;
        ensure_trailing_comment_only(rest)?;
        return Ok(JsonValue::String(text));
    }
    Ok(parse_plain_scalar(strip_inline_comment(trimmed)))
}

fn ensure_trailing_comment_only(rest: &str) -> Result<(), String> {
    let trimmed = rest.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        Ok(())
    } else {
        Err(format!("unexpected trailing YAML: {trimmed}"))
    }
}

fn strip_inline_comment(text: &str) -> &str {
    let bytes = text.as_bytes();
    for idx in 1..bytes.len() {
        if bytes[idx] == b'#' && bytes[idx - 1].is_ascii_whitespace() {
            return text[..idx].trim_end();
        }
    }
    text.trim_end()
}

fn parse_plain_scalar(text: &str) -> JsonValue {
    match text {
        "" | "~" | "null" | "Null" | "NULL" => JsonValue::Null,
        "true" | "True" | "TRUE" => JsonValue::Bool(true),
        "false" | "False" | "FALSE" => JsonValue::Bool(false),
        other => {
            if let Ok(number) = other.parse::<i64>() {
                return JsonValue::from(number);
            }
            if (other.contains('.') || other.contains('e') || other.contains('E'))
                && let Ok(float) = other.parse::<f64>()
                && float.is_finite()
            {
                return JsonValue::from(float);
            }
            JsonValue::String(other.to_string())
        }
    }
}

fn parse_double_quoted(input: &str) -> Result<(String, &str), String> {
    let mut chars = input[1..].char_indices();
    let mut out = String::new();
    while let Some((idx, ch)) = chars.next() {
        match ch {
            '"' => return Ok((out, &input[idx + 2..])),
            '\\' => {
                let (_, esc) = chars
                    .next()
                    .ok_or_else(|| "unterminated escape in double-quoted string".to_string())?;
                out.push(decode_escape(esc));
            }
            other => out.push(other),
        }
    }
    Err("unterminated double-quoted string".to_string())
}

fn decode_escape(esc: char) -> char {
    match esc {
        'n' => '\n',
        'r' => '\r',
        't' => '\t',
        '\\' => '\\',
        '"' => '"',
        '/' => '/',
        other => other,
    }
}

fn parse_single_quoted(input: &str) -> Result<(String, &str), String> {
    let body = &input[1..];
    let mut chars = body.char_indices().peekable();
    let mut out = String::new();
    while let Some((idx, ch)) = chars.next() {
        if ch == '\'' {
            if chars.peek().is_some_and(|(_, next)| *next == '\'') {
                chars.next();
                out.push('\'');
            } else {
                return Ok((out, &body[idx + 1..]));
            }
        } else {
            out.push(ch);
        }
    }
    Err("unterminated single-quoted string".to_string())
}

fn parse_flow_array(input: &str) -> Result<(JsonValue, &str), String> {
    let mut rest = input[1..].trim_start();
    let mut items = Vec::new();
    if let Some(after) = rest.strip_prefix(']') {
        return Ok((JsonValue::Array(items), after));
    }
    loop {
        let (item, next) = parse_flow_value(rest, b']')?;
        items.push(item);
        rest = next.trim_start();
        if let Some(after) = rest.strip_prefix(',') {
            rest = after.trim_start();
            if let Some(closed) = rest.strip_prefix(']') {
                return Ok((JsonValue::Array(items), closed));
            }
        } else if let Some(after) = rest.strip_prefix(']') {
            return Ok((JsonValue::Array(items), after));
        } else {
            return Err("unclosed YAML flow sequence".to_string());
        }
    }
}

fn parse_flow_object(input: &str) -> Result<(JsonValue, &str), String> {
    let mut rest = input[1..].trim_start();
    let mut map = JsonMap::new();
    if let Some(after) = rest.strip_prefix('}') {
        return Ok((JsonValue::Object(map), after));
    }
    loop {
        let (key, after_key) = parse_flow_key(rest)?;
        let after_colon = after_key
            .trim_start()
            .strip_prefix(':')
            .ok_or_else(|| "expected ':' in YAML flow mapping".to_string())?;
        let (val, next) = parse_flow_value(after_colon.trim_start(), b'}')?;
        map.insert(key, val);
        rest = next.trim_start();
        if let Some(after) = rest.strip_prefix(',') {
            rest = after.trim_start();
            if let Some(closed) = rest.strip_prefix('}') {
                return Ok((JsonValue::Object(map), closed));
            }
        } else if let Some(after) = rest.strip_prefix('}') {
            return Ok((JsonValue::Object(map), after));
        } else {
            return Err("unclosed YAML flow mapping".to_string());
        }
    }
}

fn parse_flow_key(input: &str) -> Result<(String, &str), String> {
    if input.starts_with('"') {
        return parse_double_quoted(input);
    }
    if input.starts_with('\'') {
        return parse_single_quoted(input);
    }
    let end = input
        .find([':', ',', '}'])
        .ok_or_else(|| "unclosed YAML flow mapping".to_string())?;
    let key = input[..end].trim();
    if key.is_empty() {
        return Err("empty key in YAML flow mapping".to_string());
    }
    Ok((key.to_string(), &input[end..]))
}

fn parse_flow_value(input: &str, closer: u8) -> Result<(JsonValue, &str), String> {
    let trimmed = input.trim_start();
    if trimmed.starts_with('[') {
        return parse_flow_array(trimmed);
    }
    if trimmed.starts_with('{') {
        return parse_flow_object(trimmed);
    }
    if trimmed.starts_with('"') {
        let (text, rest) = parse_double_quoted(trimmed)?;
        return Ok((JsonValue::String(text), rest));
    }
    if trimmed.starts_with('\'') {
        let (text, rest) = parse_single_quoted(trimmed)?;
        return Ok((JsonValue::String(text), rest));
    }
    let end = trimmed
        .bytes()
        .position(|byte| byte == b',' || byte == closer)
        .ok_or_else(|| "unclosed YAML flow collection".to_string())?;
    Ok((parse_plain_scalar(trimmed[..end].trim()), &trimmed[end..]))
}
