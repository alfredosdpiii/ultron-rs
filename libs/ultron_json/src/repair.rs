//! Malformed-escape JSON repair and incremental `partial-json` parsing for streamed LLM tool calls.

use crate::map::JsonMap;
use crate::parser::{JsonParseError, parse_js};
use crate::value::JsonValue;

const VALID_JSON_ESCAPES: &[char] = &['"', '\\', '/', 'b', 'f', 'n', 'r', 't', 'u'];

fn repair_escape(chars: &[char], index: usize, repaired: &mut String) -> usize {
    let Some(&next) = chars.get(index + 1) else {
        repaired.push_str("\\\\");
        return 1;
    };

    if next == 'u' {
        let digits: String = chars.iter().skip(index + 2).take(4).collect();
        if digits.len() == 4 && digits.chars().all(|digit| digit.is_ascii_hexdigit()) {
            repaired.push_str("\\u");
            repaired.push_str(&digits);
            return 6;
        }
    }

    if VALID_JSON_ESCAPES.contains(&next) {
        repaired.push('\\');
        repaired.push(next);
        return 2;
    }

    repaired.push_str("\\\\");
    1
}

fn push_control_escape(ch: char, repaired: &mut String) {
    match ch {
        '\u{8}' => repaired.push_str("\\b"),
        '\u{c}' => repaired.push_str("\\f"),
        '\n' => repaired.push_str("\\n"),
        '\r' => repaired.push_str("\\r"),
        '\t' => repaired.push_str("\\t"),
        other => repaired.push_str(&format!("\\u{:04x}", other as u32)),
    }
}

/// Escapes raw control characters inside strings and doubles invalid backslashes.
pub fn repair_json(json: &str) -> String {
    let chars: Vec<char> = json.chars().collect();
    let mut repaired = String::with_capacity(json.len());
    let mut in_string = false;
    let mut index = 0;

    while index < chars.len() {
        let ch = chars[index];
        if !in_string {
            repaired.push(ch);
            in_string = ch == '"';
            index += 1;
            continue;
        }
        if ch == '"' {
            repaired.push(ch);
            in_string = false;
            index += 1;
            continue;
        }
        if ch == '\\' {
            index += repair_escape(&chars, index, &mut repaired);
            continue;
        }
        if (ch as u32) <= 0x1f {
            push_control_escape(ch, &mut repaired);
        } else {
            repaired.push(ch);
        }
        index += 1;
    }

    repaired
}

/// Parses JSON directly, falling back to [`repair_json`] if raw escapes fail strict parsing.
pub fn parse_json_with_repair(json: &str) -> Result<JsonValue, JsonParseError> {
    match parse_js(json) {
        Ok(value) => Ok(value),
        Err(error) => {
            let repaired = repair_json(json);
            if repaired != json {
                parse_js(&repaired)
            } else {
                Err(error)
            }
        }
    }
}

/// Parses possibly incomplete streamed JSON without failing (returns `{}` when nothing parses).
pub fn parse_streaming_json(partial: &str) -> JsonValue {
    if partial.trim().is_empty() {
        return JsonValue::Object(JsonMap::new());
    }
    if let Ok(value) = parse_json_with_repair(partial) {
        return value;
    }

    let replace_null = |value: JsonValue| {
        if value.is_null() {
            JsonValue::Object(JsonMap::new())
        } else {
            value
        }
    };

    if let Some(value) = partial_parse(partial) {
        return replace_null(value);
    }
    if let Some(value) = partial_parse(&repair_json(partial)) {
        return replace_null(value);
    }

    JsonValue::Object(JsonMap::new())
}

/// `partial-json` incremental parser (`Allow.ALL`); returns `None` where no prefix parses.
pub fn partial_parse(text: &str) -> Option<JsonValue> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut parser = PartialParser {
        chars: trimmed.chars().collect(),
        cursor: 0,
    };
    parser.parse_any()
}

fn slice_substring(chars: &[char], start: isize, end: isize) -> String {
    let len = chars.len() as isize;
    let clamped_start = start.clamp(0, len) as usize;
    let clamped_end = end.clamp(0, len) as usize;
    let (low, high) = if clamped_start <= clamped_end {
        (clamped_start, clamped_end)
    } else {
        (clamped_end, clamped_start)
    };
    chars[low..high].iter().collect()
}

fn last_index_of(chars: &[char], needle: char) -> isize {
    chars
        .iter()
        .rposition(|&ch| ch == needle)
        .map_or(-1, |pos| pos as isize)
}

fn value_as_key(value: &JsonValue) -> String {
    match value {
        JsonValue::String(text) => text.clone(),
        other => crate::stringify::stringify(other),
    }
}

struct PartialParser {
    chars: Vec<char>,
    cursor: usize,
}

impl PartialParser {
    fn char_at(&self, index: usize) -> Option<char> {
        self.chars.get(index).copied()
    }

    fn substr(&self, start: usize, end: usize) -> String {
        slice_substring(&self.chars, start as isize, end as isize)
    }

    fn skip_blank(&mut self) {
        while self.cursor < self.chars.len()
            && matches!(self.chars[self.cursor], ' ' | '\n' | '\r' | '\t')
        {
            self.cursor += 1;
        }
    }

    fn consume_literal(&mut self, word: &str, min_rest: usize) -> bool {
        let word_len = word.chars().count();
        let remaining = self.chars.len() - self.cursor;
        let ahead = self.substr(self.cursor, self.cursor + word_len);
        let prefix_matches = remaining < word_len
            && remaining > min_rest
            && word.starts_with(&self.substr(self.cursor, self.chars.len()));

        if ahead == word || prefix_matches {
            self.cursor += word_len;
            return true;
        }
        false
    }

    fn parse_keyword(&mut self) -> Option<JsonValue> {
        type KeywordSpec = (&'static str, usize, fn() -> JsonValue);
        const KEYWORDS: [KeywordSpec; 6] = [
            ("null", 0, || JsonValue::Null),
            ("true", 0, || JsonValue::Bool(true)),
            ("false", 0, || JsonValue::Bool(false)),
            ("Infinity", 0, || JsonValue::Null),
            ("-Infinity", 1, || JsonValue::Null),
            ("NaN", 0, || JsonValue::Null),
        ];

        for (word, min_rest, build) in KEYWORDS {
            if self.consume_literal(word, min_rest) {
                return Some(build());
            }
        }
        None
    }

    fn parse_any(&mut self) -> Option<JsonValue> {
        self.skip_blank();
        match self.char_at(self.cursor)? {
            '"' => self.parse_string(),
            '{' => self.parse_object(),
            '[' => self.parse_array(),
            _ => self.parse_keyword().or_else(|| self.parse_number()),
        }
    }

    fn parse_string(&mut self) -> Option<JsonValue> {
        let start = self.cursor;
        let mut escaped = false;
        self.cursor += 1;

        while self.cursor < self.chars.len()
            && (self.chars[self.cursor] != '"'
                || (escaped && self.chars[self.cursor - 1] == '\\'))
        {
            escaped = if self.chars[self.cursor] == '\\' {
                !escaped
            } else {
                false
            };
            self.cursor += 1;
        }

        if self.char_at(self.cursor) == Some('"') {
            self.cursor += 1;
            let raw = self.substr(start, self.cursor - usize::from(escaped));
            return parse_js(&raw).ok();
        }

        let head = self.substr(start, self.cursor - usize::from(escaped));
        match parse_js(&format!("{head}\"")) {
            Ok(value) => Some(value),
            Err(_) => {
                let cut = slice_substring(&self.chars, start as isize, last_index_of(&self.chars, '\\'));
                parse_js(&format!("{cut}\"")).ok()
            }
        }
    }

    fn parse_object(&mut self) -> Option<JsonValue> {
        self.cursor += 1;
        self.skip_blank();
        let mut map = JsonMap::new();

        while self.char_at(self.cursor) != Some('}') {
            self.skip_blank();
            if self.cursor >= self.chars.len() {
                return Some(JsonValue::Object(map));
            }
            let Some(key_value) = self.parse_string() else {
                return Some(JsonValue::Object(map));
            };
            self.skip_blank();
            self.cursor += 1;
            match self.parse_any() {
                Some(entry) => {
                    map.insert(value_as_key(&key_value), entry);
                }
                None => return Some(JsonValue::Object(map)),
            }
            self.skip_blank();
            if self.char_at(self.cursor) == Some(',') {
                self.cursor += 1;
            }
        }

        self.cursor += 1;
        Some(JsonValue::Object(map))
    }

    fn parse_array(&mut self) -> Option<JsonValue> {
        self.cursor += 1;
        let mut items = Vec::new();

        while self.char_at(self.cursor) != Some(']') {
            match self.parse_any() {
                Some(item) => items.push(item),
                None => return Some(JsonValue::Array(items)),
            }
            self.skip_blank();
            if self.char_at(self.cursor) == Some(',') {
                self.cursor += 1;
            }
        }

        self.cursor += 1;
        Some(JsonValue::Array(items))
    }

    fn parse_number(&mut self) -> Option<JsonValue> {
        let last_exp = last_index_of(&self.chars, 'e');
        if self.cursor == 0 {
            let whole: String = self.chars.iter().collect();
            if whole == "-" {
                return None;
            }
            return parse_js(&whole)
                .ok()
                .or_else(|| parse_js(&slice_substring(&self.chars, 0, last_exp)).ok());
        }

        let start = self.cursor;
        if self.char_at(self.cursor) == Some('-') {
            self.cursor += 1;
        }
        while let Some(ch) = self.char_at(self.cursor) {
            if matches!(ch, ',' | ']' | '}') {
                break;
            }
            self.cursor += 1;
        }

        let literal = self.substr(start, self.cursor);
        if let Ok(value) = parse_js(&literal) {
            return Some(value);
        }
        if literal == "-" {
            return None;
        }
        parse_js(&slice_substring(&self.chars, start as isize, last_exp)).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repairs_escapes_and_controls() {
        let broken = "{\"path\":\"C:\\alpha\\new\nline\"}";
        let repaired = parse_json_with_repair(broken).unwrap();
        assert_eq!(
            repaired.get("path").and_then(JsonValue::as_str),
            Some("C:\\alpha\new\nline")
        );
    }

    #[test]
    fn streaming_recovers_partial_json() {
        let partial = parse_streaming_json(r#"{"cmd":"echo hi","args":["a","unterminated"#);
        assert_eq!(partial.get("cmd").and_then(JsonValue::as_str), Some("echo hi"));
        let args = partial.get("args").and_then(JsonValue::as_array).unwrap();
        assert_eq!(args.len(), 2);
        assert_eq!(args[1].as_str(), Some("unterminated"));

        assert_eq!(parse_streaming_json("   "), JsonValue::Object(JsonMap::new()));
    }
}
