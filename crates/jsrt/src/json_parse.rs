//! JSON parsing with JS number normalization, escape repair, and incremental partial parsing.

use ultron_json::{JsonParseError, JsonValue};

pub use ultron_json::repair::{
    parse_json_with_repair, parse_streaming_json, partial_parse, repair_json,
};

/// Parses strict JSON and normalizes integral floats to integer representation (`-3e2` -> `-300`).
pub fn parse_json(text: &str) -> Result<JsonValue, JsonParseError> {
    ultron_json::parse(text).map(crate::json::normalize_numbers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_integral_floats() {
        let parsed = parse_json("[-3e2, 1.5, {\"a\": 2.0}]").unwrap();
        assert_eq!(parsed.to_string(), r#"[-300,1.5,{"a":2}]"#);
    }

    #[test]
    fn repairs_and_streams() {
        let repaired = parse_json_with_repair("{\"p\":\"C:\\a\\n\"}").unwrap();
        assert_eq!(repaired.get("p").and_then(JsonValue::as_str), Some("C:\\a\n"));

        let partial = parse_streaming_json(r#"{"k":"val","arr":[1,2"#);
        assert_eq!(partial.get("k").and_then(JsonValue::as_str), Some("val"));
        assert_eq!(partial.get("arr").and_then(JsonValue::as_array).unwrap().len(), 2);
    }
}
