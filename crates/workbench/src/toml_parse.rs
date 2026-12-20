//! Minimal zero-dependency TOML parser producing `ultron_json::JsonValue`.
//!
//! Supports tables (`[a.b]`), array-of-tables (`[[a.b]]`), dotted keys, basic and literal
//! strings (single-line and multiline), booleans, integers, floats, arrays, inline tables,
//! and `#` comments.

use ultron_json::{JsonDecode, JsonMap, JsonNumber, JsonValue};

/// Parse TOML text into a root `JsonValue::Object` and decode into `T`.
pub fn from_toml_str<T: JsonDecode>(input: &str) -> Result<T, String> {
    let value = parse_toml(input)?;
    T::from_json(&value).map_err(|err| err.to_string())
}

/// Parse TOML text into a `JsonValue::Object`.
pub fn parse_toml(input: &str) -> Result<JsonValue, String> {
    let mut parser = Parser::new(input);
    parser.parse_document().map(JsonValue::Object)
}

struct Parser<'a> {
    input: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: usize,
}

impl<'a> Parser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            input,
            bytes: input.as_bytes(),
            pos: 0,
            line: 1,
        }
    }

    fn err(&self, message: impl Into<String>) -> String {
        format!("line {}: {}", self.line, message.into())
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn starts_with(&self, prefix: &str) -> bool {
        self.input[self.pos..].starts_with(prefix)
    }

    fn advance(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.pos += 1;
        if byte == b'\n' {
            self.line += 1;
        }
        Some(byte)
    }

    fn skip_inline_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.advance();
        }
    }

    fn skip_comment(&mut self) {
        if self.peek() != Some(b'#') {
            return;
        }
        while self.peek().is_some_and(|byte| byte != b'\n') {
            self.advance();
        }
    }

    fn skip_ws_and_comments(&mut self) {
        loop {
            while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                self.advance();
            }
            if self.peek() == Some(b'#') {
                self.skip_comment();
            } else {
                break;
            }
        }
    }

    fn expect_line_end(&mut self) -> Result<(), String> {
        self.skip_inline_ws();
        self.skip_comment();
        match self.peek() {
            None => Ok(()),
            Some(b'\n') => {
                self.advance();
                Ok(())
            }
            Some(b'\r') => {
                self.advance();
                if self.peek() == Some(b'\n') {
                    self.advance();
                }
                Ok(())
            }
            Some(other) => Err(self.err(format!(
                "unexpected character '{}' at end of line",
                other as char
            ))),
        }
    }

    fn parse_document(&mut self) -> Result<JsonMap, String> {
        let mut root = JsonMap::new();
        let mut current_path: Vec<String> = Vec::new();
        let mut current_is_array_elem = false;

        loop {
            self.skip_ws_and_comments();
            let Some(byte) = self.peek() else {
                break;
            };
            if byte == b'[' {
                let (path, is_array) = self.parse_table_header()?;
                apply_table_header(&mut root, &path, is_array)?;
                current_path = path;
                current_is_array_elem = is_array;
                continue;
            }
            let (key_path, value) = self.parse_key_value_line()?;
            let target = resolve_active_table(&mut root, &current_path, current_is_array_elem)?;
            insert_dotted_key(target, &key_path, value)?;
        }
        Ok(root)
    }

    fn parse_key_value_line(&mut self) -> Result<(Vec<String>, JsonValue), String> {
        let key_path = self.parse_key_path()?;
        self.skip_inline_ws();
        if self.advance() != Some(b'=') {
            return Err(self.err("expected '=' after key"));
        }
        self.skip_inline_ws();
        let value = self.parse_value()?;
        self.expect_line_end()?;
        Ok((key_path, value))
    }

    fn parse_table_header(&mut self) -> Result<(Vec<String>, bool), String> {
        self.advance();
        let is_array = if self.peek() == Some(b'[') {
            self.advance();
            true
        } else {
            false
        };
        self.skip_inline_ws();
        let path = self.parse_key_path()?;
        self.skip_inline_ws();
        if self.advance() != Some(b']') {
            return Err(self.err("expected ']' to close table header"));
        }
        if is_array && self.advance() != Some(b']') {
            return Err(self.err("expected ']]' to close array-of-tables header"));
        }
        self.expect_line_end()?;
        Ok((path, is_array))
    }

    fn parse_key_path(&mut self) -> Result<Vec<String>, String> {
        let mut segments = Vec::new();
        loop {
            self.skip_inline_ws();
            segments.push(self.parse_single_key()?);
            self.skip_inline_ws();
            if self.peek() == Some(b'.') {
                self.advance();
            } else {
                break;
            }
        }
        Ok(segments)
    }

    fn parse_single_key(&mut self) -> Result<String, String> {
        match self.peek() {
            Some(b'"') => self.parse_basic_string(),
            Some(b'\'') => self.parse_literal_string(),
            Some(byte) if is_bare_key_byte(byte) => {
                let start = self.pos;
                while self.peek().is_some_and(is_bare_key_byte) {
                    self.advance();
                }
                Ok(self.input[start..self.pos].to_string())
            }
            Some(other) => Err(self.err(format!("invalid key character '{}'", other as char))),
            None => Err(self.err("unexpected end of input while parsing key")),
        }
    }

    fn parse_value(&mut self) -> Result<JsonValue, String> {
        let Some(byte) = self.peek() else {
            return Err(self.err("expected value, found end of input"));
        };
        if byte == b'"' && self.starts_with("\"\"\"") {
            return self.parse_multiline_basic_string().map(JsonValue::String);
        }
        if byte == b'"' {
            return self.parse_basic_string().map(JsonValue::String);
        }
        if byte == b'\'' && self.starts_with("'''") {
            return self.parse_multiline_literal_string().map(JsonValue::String);
        }
        if byte == b'\'' {
            return self.parse_literal_string().map(JsonValue::String);
        }
        match byte {
            b'[' => self.parse_array(),
            b'{' => self.parse_inline_table(),
            _ => self.parse_scalar(),
        }
    }

    fn parse_basic_string(&mut self) -> Result<String, String> {
        self.advance();
        let mut out = String::new();
        while let Some(byte) = self.peek() {
            if byte == b'"' {
                self.advance();
                return Ok(out);
            }
            if byte == b'\\' {
                self.advance();
                self.parse_escape(&mut out)?;
                continue;
            }
            if byte == b'\n' || byte == b'\r' {
                return Err(self.err("unterminated basic string"));
            }
            out.push(self.next_char()?);
        }
        Err(self.err("unterminated basic string"))
    }

    fn skip_multiline_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.advance();
        }
    }

    fn parse_multiline_basic_string(&mut self) -> Result<String, String> {
        self.pos += 3;
        if self.peek() == Some(b'\r') {
            self.advance();
        }
        if self.peek() == Some(b'\n') {
            self.advance();
        }
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            if self.starts_with("\"\"\"") {
                self.pos += 3;
                return Ok(out);
            }
            if self.peek() != Some(b'\\') {
                out.push(self.next_char()?);
                continue;
            }
            self.advance();
            if matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
                self.skip_multiline_ws();
            } else {
                self.parse_escape(&mut out)?;
            }
        }
        Err(self.err("unterminated multiline basic string"))
    }

    fn parse_literal_string(&mut self) -> Result<String, String> {
        self.advance();
        let start = self.pos;
        while let Some(byte) = self.peek() {
            if byte == b'\'' {
                let text = self.input[start..self.pos].to_string();
                self.advance();
                return Ok(text);
            }
            if byte == b'\n' || byte == b'\r' {
                return Err(self.err("unterminated literal string"));
            }
            self.advance();
        }
        Err(self.err("unterminated literal string"))
    }

    fn parse_multiline_literal_string(&mut self) -> Result<String, String> {
        self.pos += 3;
        if self.peek() == Some(b'\r') {
            self.advance();
        }
        if self.peek() == Some(b'\n') {
            self.advance();
        }
        let start = self.pos;
        while self.pos < self.bytes.len() {
            if self.starts_with("'''") {
                let text = self.input[start..self.pos].to_string();
                self.pos += 3;
                return Ok(text);
            }
            self.advance();
        }
        Err(self.err("unterminated multiline literal string"))
    }

    fn parse_escape(&mut self, out: &mut String) -> Result<(), String> {
        let Some(code) = self.advance() else {
            return Err(self.err("unterminated escape sequence"));
        };
        match code {
            b'b' => out.push('\u{0008}'),
            b't' => out.push('\t'),
            b'n' => out.push('\n'),
            b'f' => out.push('\u{000C}'),
            b'r' => out.push('\r'),
            b'"' => out.push('"'),
            b'\\' => out.push('\\'),
            b'u' => out.push(self.parse_unicode_escape(4)?),
            b'U' => out.push(self.parse_unicode_escape(8)?),
            other => return Err(self.err(format!("invalid escape '\\{}'", other as char))),
        }
        Ok(())
    }

    fn parse_unicode_escape(&mut self, digits: usize) -> Result<char, String> {
        let end = self.pos.saturating_add(digits);
        if end > self.bytes.len() {
            return Err(self.err("truncated unicode escape"));
        }
        let hex = &self.input[self.pos..end];
        self.pos = end;
        let scalar = u32::from_str_radix(hex, 16)
            .map_err(|_| self.err(format!("invalid hex in unicode escape '{hex}'")))?;
        char::from_u32(scalar).ok_or_else(|| self.err(format!("invalid unicode scalar '{hex}'")))
    }

    fn next_char(&mut self) -> Result<char, String> {
        let ch = self.input[self.pos..]
            .chars()
            .next()
            .ok_or_else(|| self.err("unexpected end of input"))?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
        }
        Ok(ch)
    }

    fn parse_array(&mut self) -> Result<JsonValue, String> {
        self.advance();
        let mut items = Vec::new();
        loop {
            self.skip_ws_and_comments();
            if self.peek() == Some(b']') {
                self.advance();
                return Ok(JsonValue::Array(items));
            }
            items.push(self.parse_value()?);
            self.skip_ws_and_comments();
            match self.peek() {
                Some(b',') => {
                    self.advance();
                }
                Some(b']') => {
                    self.advance();
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(self.err("expected ',' or ']' in array")),
            }
        }
    }

    fn parse_inline_table(&mut self) -> Result<JsonValue, String> {
        self.advance();
        let mut table = JsonMap::new();
        self.skip_inline_ws();
        if self.peek() == Some(b'}') {
            self.advance();
            return Ok(JsonValue::Object(table));
        }
        loop {
            self.skip_inline_ws();
            let key_path = self.parse_key_path()?;
            self.skip_inline_ws();
            if self.advance() != Some(b'=') {
                return Err(self.err("expected '=' in inline table"));
            }
            self.skip_inline_ws();
            let value = self.parse_value()?;
            insert_dotted_key(&mut table, &key_path, value)?;
            self.skip_inline_ws();
            match self.peek() {
                Some(b',') => {
                    self.advance();
                }
                Some(b'}') => {
                    self.advance();
                    return Ok(JsonValue::Object(table));
                }
                _ => return Err(self.err("expected ',' or '}' in inline table")),
            }
        }
    }

    fn parse_scalar(&mut self) -> Result<JsonValue, String> {
        let start = self.pos;
        while let Some(byte) = self.peek() {
            if matches!(
                byte,
                b' ' | b'\t' | b'\r' | b'\n' | b',' | b']' | b'}' | b'#'
            ) {
                break;
            }
            self.advance();
        }
        let raw = &self.input[start..self.pos];
        if raw.is_empty() {
            return Err(self.err("expected scalar value"));
        }
        if raw == "true" {
            return Ok(JsonValue::Bool(true));
        }
        if raw == "false" {
            return Ok(JsonValue::Bool(false));
        }
        parse_number(raw).ok_or_else(|| self.err(format!("invalid TOML value '{raw}'")))
    }
}

fn is_bare_key_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'
}

fn parse_number(raw: &str) -> Option<JsonValue> {
    let cleaned = raw.replace('_', "");
    if let Some(hex) = cleaned.strip_prefix("0x") {
        return i64::from_str_radix(hex, 16)
            .ok()
            .map(|val| JsonValue::Number(JsonNumber::from_i64(val)));
    }
    if let Some(oct) = cleaned.strip_prefix("0o") {
        return i64::from_str_radix(oct, 8)
            .ok()
            .map(|val| JsonValue::Number(JsonNumber::from_i64(val)));
    }
    if let Some(bin) = cleaned.strip_prefix("0b") {
        return i64::from_str_radix(bin, 2)
            .ok()
            .map(|val| JsonValue::Number(JsonNumber::from_i64(val)));
    }
    if cleaned.contains('.') || cleaned.contains('e') || cleaned.contains('E') {
        let float_val: f64 = cleaned.parse().ok()?;
        return JsonNumber::from_f64(float_val).map(JsonValue::Number);
    }
    cleaned
        .parse::<i64>()
        .ok()
        .map(|val| JsonValue::Number(JsonNumber::from_i64(val)))
}

fn ensure_table_path(root: &mut JsonMap, path: &[String]) -> Result<(), String> {
    let mut current = root;
    for segment in path {
        if !current.contains_key(segment) {
            current.insert(segment.clone(), JsonValue::Object(JsonMap::new()));
        }
        let entry = current
            .get_mut(segment)
            .ok_or_else(|| format!("missing table segment '{segment}'"))?;
        current = match entry {
            JsonValue::Object(map) => map,
            JsonValue::Array(items) => items
                .last_mut()
                .and_then(JsonValue::as_object_mut)
                .ok_or_else(|| format!("expected table array at '{segment}'"))?,
            _ => return Err(format!("key '{segment}' is not a table")),
        };
    }
    Ok(())
}

fn ensure_array_table(root: &mut JsonMap, path: &[String]) -> Result<(), String> {
    let Some((last, prefix)) = path.split_last() else {
        return Err("empty array-of-tables header".to_string());
    };
    let mut current = root;
    for segment in prefix {
        if !current.contains_key(segment) {
            current.insert(segment.clone(), JsonValue::Object(JsonMap::new()));
        }
        let entry = current
            .get_mut(segment)
            .ok_or_else(|| format!("missing table segment '{segment}'"))?;
        current = match entry {
            JsonValue::Object(map) => map,
            JsonValue::Array(items) => items
                .last_mut()
                .and_then(JsonValue::as_object_mut)
                .ok_or_else(|| format!("expected table array at '{segment}'"))?,
            _ => return Err(format!("key '{segment}' is not a table")),
        };
    }
    if !current.contains_key(last) {
        current.insert(last.clone(), JsonValue::Array(Vec::new()));
    }
    let Some(JsonValue::Array(items)) = current.get_mut(last) else {
        return Err(format!("key '{last}' is not an array of tables"));
    };
    items.push(JsonValue::Object(JsonMap::new()));
    Ok(())
}

fn apply_table_header(root: &mut JsonMap, path: &[String], is_array: bool) -> Result<(), String> {
    if is_array {
        ensure_array_table(root, path)
    } else {
        ensure_table_path(root, path)
    }
}

fn unwrap_table_slot<'a>(
    entry: &'a mut JsonValue,
    segment: &str,
    empty_err: bool,
) -> Result<&'a mut JsonMap, String> {
    match entry {
        JsonValue::Object(map) => Ok(map),
        JsonValue::Array(items) => {
            let err_msg = if empty_err {
                format!("empty array-of-tables '{segment}'")
            } else {
                format!("expected table array '{segment}'")
            };
            items
                .last_mut()
                .and_then(JsonValue::as_object_mut)
                .ok_or(err_msg)
        }
        _ => Err(format!("key '{segment}' is not a table")),
    }
}

fn resolve_active_table<'a>(
    root: &'a mut JsonMap,
    path: &[String],
    is_array_elem: bool,
) -> Result<&'a mut JsonMap, String> {
    let mut current = root;
    let last_idx = path.len().saturating_sub(1);
    for (idx, segment) in path.iter().enumerate() {
        let entry = current
            .get_mut(segment)
            .ok_or_else(|| format!("missing table '{segment}'"))?;
        current = unwrap_table_slot(entry, segment, idx == last_idx && is_array_elem)?;
    }
    Ok(current)
}

fn insert_dotted_key(
    target: &mut JsonMap,
    key_path: &[String],
    value: JsonValue,
) -> Result<(), String> {
    let Some((last, prefix)) = key_path.split_last() else {
        return Err("empty key path".to_string());
    };
    let mut current = target;
    for segment in prefix {
        if !current.contains_key(segment) {
            current.insert(segment.clone(), JsonValue::Object(JsonMap::new()));
        }
        let Some(JsonValue::Object(map)) = current.get_mut(segment) else {
            return Err(format!("key '{segment}' is not a table"));
        };
        current = map;
    }
    current.insert(last.clone(), value);
    Ok(())
}

/// Serializes a `JsonEncode` value (whose JSON representation is an object) as pretty TOML.
pub fn to_toml_string_pretty<T: ultron_json::JsonEncode>(value: &T) -> Result<String, String> {
    let json = value.to_json();
    let Some(map) = json.as_object() else {
        return Err("TOML root must be a table/object".to_string());
    };
    let mut out = String::new();
    emit_table(&mut out, &[], map)?;
    Ok(out)
}

fn emit_table(out: &mut String, path: &[String], map: &JsonMap) -> Result<(), String> {
    if !path.is_empty() {
        if !out.is_empty() && !out.ends_with("\n\n") {
            out.push('\n');
        }
        out.push('[');
        out.push_str(&format_table_path(path));
        out.push_str("]\n");
    }
    emit_table_body(out, path, map)
}

fn emit_table_body(out: &mut String, path: &[String], map: &JsonMap) -> Result<(), String> {
    let mut sub_tables: Vec<(&String, &JsonMap)> = Vec::new();
    let mut array_tables: Vec<(&String, &Vec<JsonValue>)> = Vec::new();

    for (key, value) in map.iter() {
        match value {
            JsonValue::Null => {}
            JsonValue::Object(child) => sub_tables.push((key, child)),
            JsonValue::Array(items)
                if !items.is_empty() && items.iter().all(JsonValue::is_object) =>
            {
                array_tables.push((key, items));
            }
            _ => {
                out.push_str(&format_toml_key(key));
                out.push_str(" = ");
                emit_inline_value(out, value)?;
                out.push('\n');
            }
        }
    }

    for (key, child) in sub_tables {
        let mut child_path = path.to_vec();
        child_path.push(key.clone());
        emit_table(out, &child_path, child)?;
    }

    for (key, items) in array_tables {
        let mut child_path = path.to_vec();
        child_path.push(key.clone());
        for item in items {
            let Some(item_map) = item.as_object() else {
                continue;
            };
            if !out.is_empty() && !out.ends_with("\n\n") {
                out.push('\n');
            }
            out.push_str("[[");
            out.push_str(&format_table_path(&child_path));
            out.push_str("]]\n");
            emit_table_body(out, &child_path, item_map)?;
        }
    }

    Ok(())
}

fn emit_inline_value(out: &mut String, value: &JsonValue) -> Result<(), String> {
    match value {
        JsonValue::Null => out.push_str("\"\""),
        JsonValue::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        JsonValue::Number(num) => out.push_str(&num.to_string()),
        JsonValue::String(text) => emit_basic_string(out, text),
        JsonValue::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                emit_inline_value(out, item)?;
            }
            out.push(']');
        }
        JsonValue::Object(map) => emit_inline_table(out, map)?,
    }
    Ok(())
}

fn emit_inline_table(out: &mut String, map: &JsonMap) -> Result<(), String> {
    out.push_str("{ ");
    let mut first = true;
    for (key, entry) in map.iter() {
        if matches!(entry, JsonValue::Null) {
            continue;
        }
        if !first {
            out.push_str(", ");
        }
        first = false;
        out.push_str(&format_toml_key(key));
        out.push_str(" = ");
        emit_inline_value(out, entry)?;
    }
    out.push_str(" }");
    Ok(())
}

fn format_table_path(path: &[String]) -> String {
    path.iter()
        .map(|segment| format_toml_key(segment))
        .collect::<Vec<_>>()
        .join(".")
}

fn format_toml_key(key: &str) -> String {
    if !key.is_empty() && key.bytes().all(is_bare_key_byte) {
        return key.to_string();
    }
    let mut quoted = String::new();
    emit_basic_string(&mut quoted, key);
    quoted
}

fn emit_basic_string(out: &mut String, text: &str) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}
