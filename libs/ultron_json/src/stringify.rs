//! JavaScript-compatible `JSON.stringify` and exact 64-bit integer JSON serialization.

use crate::map::JsonMap;
use crate::value::{JsonNumber, JsonValue};

#[derive(Clone, Copy)]
enum FormatMode {
    JavaScript,
    ExactIntegers,
}

/// JavaScript `JSON.stringify(value)` with array-index-first object key ordering.
pub fn stringify(value: &JsonValue) -> String {
    stringify_with_mode(value, "", FormatMode::JavaScript)
}

/// JavaScript `JSON.stringify(value, null, 2)`.
pub fn stringify_pretty(value: &JsonValue) -> String {
    stringify_with_mode(value, "  ", FormatMode::JavaScript)
}

/// JavaScript `JSON.stringify(value, null, indent)` (clamping `indent` to 10 chars).
pub fn stringify_indented(value: &JsonValue, indent: &str) -> String {
    stringify_with_mode(value, indent, FormatMode::JavaScript)
}

/// Compact JSON serialization preserving exact 64-bit integers and insertion key order.
pub fn stringify_exact(value: &JsonValue) -> String {
    stringify_with_mode(value, "", FormatMode::ExactIntegers)
}

fn stringify_with_mode(value: &JsonValue, indent: &str, mode: FormatMode) -> String {
    let gap: String = indent.chars().take(10).collect();
    let mut output = String::new();
    write_value(&mut output, value, &gap, 0, mode);
    output
}

fn write_newline(output: &mut String, gap: &str, level: usize) {
    if gap.is_empty() {
        return;
    }
    output.push('\n');
    for _ in 0..level {
        output.push_str(gap);
    }
}

fn write_array(output: &mut String, items: &[JsonValue], gap: &str, level: usize, mode: FormatMode) {
    if items.is_empty() {
        output.push_str("[]");
        return;
    }
    output.push('[');
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            output.push(',');
        }
        write_newline(output, gap, level + 1);
        write_value(output, item, gap, level + 1, mode);
    }
    write_newline(output, gap, level);
    output.push(']');
}

fn write_object(output: &mut String, map: &JsonMap, gap: &str, level: usize, mode: FormatMode) {
    if map.is_empty() {
        output.push_str("{}");
        return;
    }

    output.push('{');
    let separator = if gap.is_empty() { ":" } else { ": " };
    let entries: Vec<(&String, &JsonValue)> = match mode {
        FormatMode::JavaScript => object_entries(map),
        FormatMode::ExactIntegers => map.iter().collect(),
    };

    for (index, (key, item)) in entries.into_iter().enumerate() {
        if index > 0 {
            output.push(',');
        }
        write_newline(output, gap, level + 1);
        write_string(output, key);
        output.push_str(separator);
        write_value(output, item, gap, level + 1, mode);
    }

    write_newline(output, gap, level);
    output.push('}');
}

fn write_number(output: &mut String, number: &JsonNumber, mode: FormatMode) {
    match mode {
        FormatMode::JavaScript => output.push_str(&crate::number::json_number_to_string(number)),
        FormatMode::ExactIntegers => output.push_str(&number.to_string()),
    }
}

fn write_value(output: &mut String, value: &JsonValue, gap: &str, level: usize, mode: FormatMode) {
    match value {
        JsonValue::Null => output.push_str("null"),
        JsonValue::Bool(flag) => output.push_str(if *flag { "true" } else { "false" }),
        JsonValue::Number(number) => write_number(output, number, mode),
        JsonValue::String(text) => write_string(output, text),
        JsonValue::Array(items) => write_array(output, items, gap, level, mode),
        JsonValue::Object(map) => write_object(output, map, gap, level, mode),
    }
}

fn escape_json_char(ch: char) -> Option<&'static str> {
    match ch {
        '"' => Some("\\\""),
        '\\' => Some("\\\\"),
        '\u{8}' => Some("\\b"),
        '\u{c}' => Some("\\f"),
        '\n' => Some("\\n"),
        '\r' => Some("\\r"),
        '\t' => Some("\\t"),
        _ => None,
    }
}

/// Writes a JSON string literal matching `JSON.stringify` escaping rules.
pub(crate) fn write_string(output: &mut String, text: &str) {
    output.push('"');
    for ch in text.chars() {
        if let Some(escaped) = escape_json_char(ch) {
            output.push_str(escaped);
        } else if (ch as u32) < 0x20 {
            output.push_str(&format!("\\u{:04x}", ch as u32));
        } else {
            output.push(ch);
        }
    }
    output.push('"');
}

fn array_index(key: &str) -> Option<u32> {
    if key.is_empty()
        || (key.len() > 1 && key.starts_with('0'))
        || !key.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    key.parse::<u32>().ok().filter(|&index| index != u32::MAX)
}

/// JavaScript `Object.entries` order: canonical array-index keys ascending,
/// followed by all remaining keys in insertion order.
pub fn object_entries(map: &JsonMap) -> Vec<(&String, &JsonValue)> {
    let mut indexed: Vec<(u32, &String, &JsonValue)> = map
        .iter()
        .filter_map(|(key, value)| array_index(key).map(|idx| (idx, key, value)))
        .collect();
    indexed.sort_by_key(|(idx, _, _)| *idx);

    let mut ordered: Vec<(&String, &JsonValue)> = indexed
        .into_iter()
        .map(|(_, key, value)| (key, value))
        .collect();
    ordered.extend(map.iter().filter(|(key, _)| array_index(key).is_none()));
    ordered
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse;

    #[test]
    fn matches_js_stringify_output() {
        let input = concat!(
            "[0,-0,1,-1,0.1,0.30000000000000004,1e21,1e-7,1.5e-7,0.000001,",
            "123456789012345678901,9007199254740993,1.7976931348623157e308,",
            "5e-324,-2.5e-10,100,1234.5678,1e20,12345678901234567890,1e16,1.0]"
        );
        let expected = concat!(
            "[0,0,1,-1,0.1,0.30000000000000004,1e+21,1e-7,1.5e-7,0.000001,",
            "123456789012345680000,9007199254740992,1.7976931348623157e+308,",
            "5e-324,-2.5e-10,100,1234.5678,100000000000000000000,",
            "12345678901234567000,10000000000000000,1]"
        );
        let numbers = parse(input).unwrap();
        assert_eq!(stringify(&numbers), expected);

        let object = parse(
            r#"{"b":1,"10":2,"2":3,"a":4,"01":5,"4294967295":6,"4294967294":7,"+1":8}"#,
        )
        .unwrap();
        assert_eq!(
            stringify(&object),
            r#"{"2":3,"10":2,"4294967294":7,"b":1,"a":4,"01":5,"4294967295":6,"+1":8}"#
        );

        let escaped = JsonValue::from("\u{0}\u{8}\u{c}\n\r\t\u{1f}\u{7f}\"\\/\u{2028}é");
        assert_eq!(
            stringify(&escaped),
            "\"\\u0000\\b\\f\\n\\r\\t\\u001f\u{7f}\\\"\\\\/\u{2028}é\""
        );
    }

    #[test]
    fn indented_formatting_clamps_gap() {
        let value = parse(r#"{"b":[],"c":{},"d":[1,{"e":null}]}"#).unwrap();
        assert_eq!(
            stringify_indented(&value, "\t"),
            "{\n\t\"b\": [],\n\t\"c\": {},\n\t\"d\": [\n\t\t1,\n\t\t{\n\t\t\t\"e\": null\n\t\t}\n\t]\n}"
        );
        assert_eq!(stringify_pretty(&parse(r#"{"a":[1]}"#).unwrap()), "{\n  \"a\": [\n    1\n  ]\n}");
        assert_eq!(stringify_indented(&parse("[1]").unwrap(), "            "), "[\n          1\n]");
    }
}
