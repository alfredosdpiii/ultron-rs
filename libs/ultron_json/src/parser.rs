//! Strict RFC 8259 JSON parser with V8-compatible UTF-16 error locations and nesting guards.

use std::fmt;

use crate::map::JsonMap;
use crate::value::{JsonNumber, JsonValue};

const MIN_LENGTH_FOR_CONTEXT: usize = 21;
const CONTEXT_CHARS: usize = 10;
const MAX_NESTING_DEPTH: usize = 128;

/// Error returned when JSON parsing fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonParseError {
    pub message: String,
    pub position: usize,
    pub line: usize,
    pub column: usize,
}

impl fmt::Display for JsonParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for JsonParseError {}

/// Parses strict RFC 8259 JSON, preserving exact `i64` / `u64` integer values.
pub fn parse(text: &str) -> Result<JsonValue, JsonParseError> {
    parse_with_mode(text, NumberMode::ExactIntegers)
}

/// Parses strict RFC 8259 JSON using JavaScript `JSON.parse` double-precision number
/// semantics and V8-compatible error messages.
pub fn parse_js(text: &str) -> Result<JsonValue, JsonParseError> {
    parse_with_mode(text, NumberMode::JavaScript)
}

#[derive(Clone, Copy)]
enum NumberMode {
    ExactIntegers,
    JavaScript,
}

fn parse_with_mode(text: &str, mode: NumberMode) -> Result<JsonValue, JsonParseError> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut parser = Parser {
        units: &units,
        pos: 0,
        depth: 0,
        mode,
    };

    parser.skip_whitespace();
    let value = parser.parse_value()?;
    parser.skip_whitespace();

    if parser.pos < units.len() {
        return Err(parser.located("Unexpected non-whitespace character after JSON", parser.pos));
    }

    Ok(value)
}

fn parse_exact_int(raw: &str, is_negative: bool) -> Option<JsonNumber> {
    if is_negative {
        raw.parse::<i64>().ok().map(JsonNumber::from_i64)
    } else {
        raw.parse::<u64>().ok().map(JsonNumber::from_u64)
    }
}

fn simple_escape(escaped: u16) -> Option<u16> {
    match escaped {
        0x22 | 0x5c | 0x2f => Some(escaped),
        0x62 => Some(0x08),
        0x66 => Some(0x0c),
        0x6e => Some(0x0a),
        0x72 => Some(0x0d),
        0x74 => Some(0x09),
        _ => None,
    }
}

enum UnexpectedKind {
    End,
    Number,
    Other,
}

struct Parser<'a> {
    units: &'a [u16],
    pos: usize,
    depth: usize,
    mode: NumberMode,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u16> {
        self.units.get(self.pos).copied()
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(0x20 | 0x09 | 0x0a | 0x0d)) {
            self.pos += 1;
        }
    }

    fn slice_text(&self, from: usize, to: usize) -> String {
        let len = self.units.len();
        String::from_utf16_lossy(&self.units[from.min(len)..to.min(len)])
    }

    fn line_and_column(&self, pos: usize) -> (usize, usize) {
        let clamped = pos.min(self.units.len());
        let before = &self.units[..clamped];
        let line = before.iter().filter(|&&unit| unit == 0x0a).count() + 1;
        let line_start = before
            .iter()
            .rposition(|&unit| unit == 0x0a)
            .map_or(0, |idx| idx + 1);
        (line, clamped - line_start + 1)
    }

    fn located(&self, prefix: &str, pos: usize) -> JsonParseError {
        let (line, column) = self.line_and_column(pos);
        JsonParseError {
            message: format!("{prefix} at position {pos} (line {line} column {column})"),
            position: pos,
            line,
            column,
        }
    }

    fn expected(&self, message: &str) -> JsonParseError {
        self.located(&format!("{message} in JSON"), self.pos)
    }

    fn unexpected(&self, kind: UnexpectedKind) -> JsonParseError {
        match kind {
            UnexpectedKind::End => {
                let (line, column) = self.line_and_column(self.pos);
                JsonParseError {
                    message: "Unexpected end of JSON input".to_string(),
                    position: self.pos,
                    line,
                    column,
                }
            }
            UnexpectedKind::Number => self.expected("Unexpected number"),
            UnexpectedKind::Other => self.unexpected_token_error(),
        }
    }

    fn unexpected_token_error(&self) -> JsonParseError {
        let source = self.slice_text(0, self.units.len());
        let (line, column) = self.line_and_column(self.pos);

        if ["NaN", "Infinity", "undefined", "[object Object]"].contains(&source.as_str()) {
            return JsonParseError {
                message: format!("\"{source}\" is not valid JSON"),
                position: self.pos,
                line,
                column,
            };
        }

        let len = self.units.len();
        let pos = self.pos;
        let token = self.slice_text(pos, pos + 1);
        let context = if len < MIN_LENGTH_FOR_CONTEXT {
            format!("\"{source}\"")
        } else if pos < CONTEXT_CHARS {
            format!("\"{}\"...", self.slice_text(0, pos + CONTEXT_CHARS))
        } else if pos + CONTEXT_CHARS >= len {
            format!("...\"{}\"", self.slice_text(pos - CONTEXT_CHARS, len))
        } else {
            format!(
                "...\"{}\"...",
                self.slice_text(pos - CONTEXT_CHARS, pos + CONTEXT_CHARS)
            )
        };

        JsonParseError {
            message: format!("Unexpected token '{token}', {context} is not valid JSON"),
            position: pos,
            line,
            column,
        }
    }

    fn parse_value(&mut self) -> Result<JsonValue, JsonParseError> {
        match self.peek() {
            None => Err(self.unexpected(UnexpectedKind::End)),
            Some(0x22) => self.parse_string().map(JsonValue::String),
            Some(0x7b) => self.parse_object(),
            Some(0x5b) => self.parse_array(),
            Some(0x2d | 0x30..=0x39) => self.parse_number(),
            Some(0x74) => self.parse_literal("true", JsonValue::Bool(true)),
            Some(0x66) => self.parse_literal("false", JsonValue::Bool(false)),
            Some(0x6e) => self.parse_literal("null", JsonValue::Null),
            Some(_) => Err(self.unexpected(UnexpectedKind::Other)),
        }
    }

    fn parse_literal(&mut self, word: &str, value: JsonValue) -> Result<JsonValue, JsonParseError> {
        for expected_unit in word.encode_utf16() {
            match self.peek() {
                None => return Err(self.unexpected(UnexpectedKind::End)),
                Some(unit) if unit == expected_unit => self.pos += 1,
                Some(_) => return Err(self.unexpected(UnexpectedKind::Other)),
            }
        }
        Ok(value)
    }

    fn consume_digits(&mut self) -> usize {
        let start = self.pos;
        while matches!(self.peek(), Some(0x30..=0x39)) {
            self.pos += 1;
        }
        self.pos - start
    }

    fn parse_number(&mut self) -> Result<JsonValue, JsonParseError> {
        let start = self.pos;
        let mut is_negative = false;
        let mut is_float = false;

        if self.peek() == Some(0x2d) {
            is_negative = true;
            self.pos += 1;
            if !matches!(self.peek(), Some(0x30..=0x39)) {
                return Err(self.expected("No number after minus sign"));
            }
        }

        if self.peek() == Some(0x30) {
            self.pos += 1;
            if matches!(self.peek(), Some(0x30..=0x39)) {
                return Err(self.unexpected(UnexpectedKind::Number));
            }
        } else {
            self.consume_digits();
        }

        if self.peek() == Some(0x2e) {
            is_float = true;
            self.pos += 1;
            if self.consume_digits() == 0 {
                return Err(self.expected("Unterminated fractional number"));
            }
        }

        if matches!(self.peek(), Some(0x65 | 0x45)) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(0x2b | 0x2d)) {
                self.pos += 1;
            }
            if self.consume_digits() == 0 {
                return Err(self.expected("Exponent part is missing a number"));
            }
        }

        let raw = self.slice_text(start, self.pos);
        Ok(self.finish_number(&raw, is_negative, is_float))
    }

    fn finish_number(&self, raw: &str, is_negative: bool, is_float: bool) -> JsonValue {
        if matches!(self.mode, NumberMode::JavaScript) {
            let value = raw.parse::<f64>().unwrap_or(f64::NAN);
            return crate::number::js_number(value);
        }

        if !is_float && let Some(exact) = parse_exact_int(raw, is_negative) {
            return JsonValue::Number(exact);
        }

        let float_val = raw.parse::<f64>().unwrap_or(f64::NAN);
        JsonNumber::from_f64(float_val).map_or(JsonValue::Null, JsonValue::Number)
    }

    fn parse_hex_escape(&mut self) -> Result<u16, JsonParseError> {
        let mut code_unit = 0u16;
        for _ in 0..4 {
            let digit = self
                .peek()
                .and_then(|unit| char::from_u32(u32::from(unit)))
                .and_then(|ch| ch.to_digit(16));
            let Some(hex_val) = digit else {
                return Err(self.expected("Bad Unicode escape"));
            };
            code_unit = code_unit * 16 + hex_val as u16;
            self.pos += 1;
        }
        Ok(code_unit)
    }

    fn parse_escape(&mut self) -> Result<u16, JsonParseError> {
        self.pos += 1;
        let Some(escaped) = self.peek() else {
            return Err(self.unexpected(UnexpectedKind::End));
        };
        if escaped == 0x75 {
            self.pos += 1;
            return self.parse_hex_escape();
        }
        let decoded = simple_escape(escaped).ok_or_else(|| self.expected("Bad escaped character"))?;
        self.pos += 1;
        Ok(decoded)
    }

    fn parse_string(&mut self) -> Result<String, JsonParseError> {
        self.pos += 1;
        let mut decoded_units = Vec::new();

        loop {
            let Some(unit) = self.peek() else {
                return Err(self.expected("Unterminated string"));
            };
            match unit {
                0x22 => {
                    self.pos += 1;
                    return Ok(String::from_utf16_lossy(&decoded_units));
                }
                0x5c => decoded_units.push(self.parse_escape()?),
                0..0x20 => return Err(self.expected("Bad control character in string literal")),
                _ => {
                    decoded_units.push(unit);
                    self.pos += 1;
                }
            }
        }
    }

    fn enter_container(&mut self) -> Result<(), JsonParseError> {
        if self.depth >= MAX_NESTING_DEPTH {
            return Err(self.expected("Maximum JSON nesting depth exceeded"));
        }
        self.depth += 1;
        Ok(())
    }

    fn parse_object_entry(&mut self) -> Result<(String, JsonValue), JsonParseError> {
        let key = self.parse_string()?;
        self.skip_whitespace();
        if self.peek() != Some(0x3a) {
            return Err(self.expected("Expected ':' after property name"));
        }
        self.pos += 1;
        self.skip_whitespace();

        let value = self.parse_value()?;
        self.skip_whitespace();
        Ok((key, value))
    }

    fn parse_object(&mut self) -> Result<JsonValue, JsonParseError> {
        self.enter_container()?;
        self.pos += 1;
        let mut map = JsonMap::new();
        self.skip_whitespace();

        if self.peek() == Some(0x7d) {
            self.pos += 1;
            self.depth -= 1;
            return Ok(JsonValue::Object(map));
        }

        if self.peek() != Some(0x22) {
            return Err(self.expected("Expected property name or '}'"));
        }

        loop {
            let (key, value) = self.parse_object_entry()?;
            map.insert(key, value);

            if self.peek() == Some(0x7d) {
                self.pos += 1;
                self.depth -= 1;
                return Ok(JsonValue::Object(map));
            }
            if self.peek() != Some(0x2c) {
                return Err(self.expected("Expected ',' or '}' after property value"));
            }

            self.pos += 1;
            self.skip_whitespace();
            if self.peek() != Some(0x22) {
                return Err(self.expected("Expected double-quoted property name"));
            }
        }
    }

    fn parse_array(&mut self) -> Result<JsonValue, JsonParseError> {
        self.enter_container()?;
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_whitespace();

        if self.peek() == Some(0x5d) {
            self.pos += 1;
            self.depth -= 1;
            return Ok(JsonValue::Array(items));
        }

        loop {
            self.skip_whitespace();
            items.push(self.parse_value()?);
            self.skip_whitespace();

            match self.peek() {
                Some(0x2c) => self.pos += 1,
                Some(0x5d) => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(self.expected("Expected ',' or ']' after array element")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_surrogates_and_containers() {
        let value = parse(r#"{"emoji":"\uD83D\uDE00","nums":[0,-42,3.5,true,false,null]}"#).unwrap();
        assert_eq!(value.get("emoji").and_then(JsonValue::as_str), Some("😀"));
        assert_eq!(value.get("nums").and_then(|v| v.get_index(1)).and_then(JsonValue::as_i64), Some(-42));
    }

    #[test]
    fn preserves_64bit_integers() {
        let big = "9007199254740993";
        let exact = parse(big).unwrap();
        assert_eq!(exact.as_i64(), Some(9_007_199_254_740_993));

        let js_parsed = parse_js(big).unwrap();
        assert_eq!(crate::stringify::stringify(&js_parsed), "9007199254740992");
    }

    #[test]
    fn reports_v8_diagnostics() {
        let err = parse_js("undefined").unwrap_err();
        assert_eq!(err.message, "\"undefined\" is not valid JSON");

        let trailing = parse_js("{\"a\":1,}").unwrap_err();
        assert!(trailing.message.contains("Expected double-quoted property name"));

        let deep = format!("{}{}", "[".repeat(130), "]".repeat(130));
        assert!(parse(&deep).is_err());
    }
}
