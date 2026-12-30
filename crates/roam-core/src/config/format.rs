//! Config file format parsing (`json` and `jsonc`) with strictly value-free diagnostics.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fmt;

/// Supported configuration file syntax formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigFormat {
    Json,
    Jsonc,
}

/// Value-free parse error category (never embeds input text or values).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParseErrorKind {
    Syntax,
    Range,
}

/// Value-free parse failure location (`1`-indexed line and column when known).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParseDiagnostic {
    pub kind: ParseErrorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<usize>,
}

impl fmt::Display for ParseDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let base = match self.kind {
            ParseErrorKind::Syntax => "not valid JSON",
            ParseErrorKind::Range => "a number out of range",
        };
        match (self.line, self.column) {
            (Some(line), Some(column)) => write!(f, "{base} at line {line}, column {column}"),
            _ => f.write_str(base),
        }
    }
}

impl std::error::Error for ParseDiagnostic {}

/// Result of parsing configuration bytes.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedConfig {
    pub value: Value,
    pub empty: bool,
}

/// Parses config bytes according to `format`.
///
/// Strips a leading UTF-8 BOM, treats empty or whitespace-only input as `{}`, and for `Jsonc`
/// blanks `//` line comments and trailing commas outside strings while preserving line and column
/// positions. Diagnostics never quote raw input text or values.
pub fn parse_config_text(format: ConfigFormat, bytes: &[u8]) -> Result<ParsedConfig, ParseDiagnostic> {
    let decoded = decode_utf8_no_bom(bytes)?;
    if decoded.trim().is_empty() {
        return Ok(ParsedConfig {
            value: Value::Object(Map::new()),
            empty: true,
        });
    }

    let normalized = match format {
        ConfigFormat::Json => decoded.to_owned(),
        ConfigFormat::Jsonc => blank_trailing_commas(&blank_line_comments(decoded)),
    };
    if normalized.trim().is_empty() {
        return Ok(ParsedConfig {
            value: Value::Object(Map::new()),
            empty: true,
        });
    }

    serde_json::from_str::<Value>(&normalized)
        .map(|value| ParsedConfig { value, empty: false })
        .map_err(|err| classify_json_error(&err))
}

fn decode_utf8_no_bom(bytes: &[u8]) -> Result<&str, ParseDiagnostic> {
    let stripped = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    std::str::from_utf8(stripped).map_err(|err| {
        let (line, column) = line_and_column_bytes(stripped, err.valid_up_to());
        ParseDiagnostic {
            kind: ParseErrorKind::Syntax,
            line: Some(line),
            column: Some(column),
        }
    })
}

fn classify_json_error(err: &serde_json::Error) -> ParseDiagnostic {
    let kind = if err.to_string().contains("number out of range") {
        ParseErrorKind::Range
    } else {
        ParseErrorKind::Syntax
    };
    ParseDiagnostic {
        kind,
        line: (err.line() > 0).then_some(err.line()),
        column: (err.column() > 0).then_some(err.column()),
    }
}

/// Advances from the opening `"` of a JSON string literal to the index just past its closing `"`.
fn scan_json_string(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i = (i + 2).min(bytes.len()),
            b'"' => return i + 1,
            _ => i += 1,
        }
    }
    bytes.len()
}

/// Blanks `//` line comments outside string literals with ASCII spaces to preserve line/column positions.
fn blank_line_comments(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = bytes.to_vec();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            i = scan_json_string(bytes, i);
        } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                if bytes[i] != b'\r' {
                    out[i] = b' ';
                }
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_owned())
}

/// Blanks trailing commas before `}` or `]` outside string literals while keeping byte positions intact.
fn blank_trailing_commas(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = bytes.to_vec();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            i = scan_json_string(bytes, i);
        } else if bytes[i] == b',' && next_non_ws_is_closer(bytes, i + 1) {
            out[i] = b' ';
            i += 1;
        } else {
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_owned())
}

fn next_non_ws_is_closer(bytes: &[u8], mut idx: usize) -> bool {
    while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
        idx += 1;
    }
    matches!(bytes.get(idx), Some(b'}' | b']'))
}

fn line_and_column_bytes(bytes: &[u8], offset: usize) -> (usize, usize) {
    let mut line = 1usize;
    let mut column = 1usize;
    for &b in &bytes[..offset.min(bytes.len())] {
        if b == b'\n' {
            line += 1;
            column = 1;
        } else {
            column += 1;
        }
    }
    (line, column)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn strips_bom_and_treats_empty_or_comment_only_as_empty_object() {
        let empty = parse_config_text(ConfigFormat::Json, b"\xEF\xBB\xBF   \n\t ").expect("empty bom");
        assert!(empty.empty);
        assert_eq!(empty.value, json!({}));

        let comment_only =
            parse_config_text(ConfigFormat::Jsonc, b"// just a comment\n  // another\n").expect("comment only");
        assert!(comment_only.empty);
        assert_eq!(comment_only.value, json!({}));
    }

    #[test]
    fn jsonc_strips_comments_and_trailing_commas_while_preserving_strings() {
        let raw = br#"{
  // top comment
  "url": "https://example.test//keep",
  "comma_in_str": "a, ]",
  "items": [
    1,
    2, // trailing comma after comment
  ],
  "port": 9000, // trailing object comma
}"#;
        let parsed = parse_config_text(ConfigFormat::Jsonc, raw).expect("jsonc");
        assert!(!parsed.empty);
        assert_eq!(
            parsed.value,
            json!({
                "url": "https://example.test//keep",
                "comma_in_str": "a, ]",
                "items": [1, 2],
                "port": 9000
            })
        );
    }

    #[test]
    fn strict_json_rejects_comments_and_trailing_commas_without_leaking_values() {
        let secret = "sk-live-SUPER-SECRET-9999";
        let bad = format!("{{\n  \"token\": \"{secret}\",\n}}\n");
        let err = parse_config_text(ConfigFormat::Json, bad.as_bytes()).expect_err("strict json");
        assert_eq!(err.kind, ParseErrorKind::Syntax);
        assert!(err.line.is_some());
        let msg = err.to_string();
        assert!(!msg.contains(secret));
        assert!(!msg.contains("token"));
    }

    #[test]
    fn rejects_out_of_range_number_as_range_without_quoting_value() {
        let bad = b"{\n  \"limit\": 1e500\n}\n";
        let err = parse_config_text(ConfigFormat::Jsonc, bad).expect_err("range");
        assert_eq!(err.kind, ParseErrorKind::Range);
        assert_eq!(err.line, Some(2));
        let msg = err.to_string();
        assert!(msg.starts_with("a number out of range at line 2"));
        assert!(!msg.contains("1e500"));
        assert!(!msg.contains("limit"));
    }

    #[test]
    fn preserves_line_and_column_after_comments() {
        let bad = b"{\n  // line two comment\n  \"a\": 1,\n  \"b\": @@@\n}\n";
        let err = parse_config_text(ConfigFormat::Jsonc, bad).expect_err("syntax");
        assert_eq!(err.kind, ParseErrorKind::Syntax);
        assert_eq!(err.line, Some(4));
        assert_eq!(err.column, Some(8));
        assert!(!err.to_string().contains("@@@"));
    }
}
