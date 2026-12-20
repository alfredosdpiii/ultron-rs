//! JavaScript `JSON.stringify`, `Object.entries` key ordering, V8 `JSON.parse`,
//! normalized JS numbers, and string preview truncation.

use ultron_json::{JsonDecode, JsonDecodeError, JsonEncode, JsonValue};

pub use ultron_json::number::{js_number as number, normalize_numbers};
pub use ultron_json::stringify::{
    object_entries, stringify, stringify_indented, stringify_pretty,
};

/// A JavaScript number encoded as an integer when integral within ±2^53.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct Num(pub f64);

impl JsonEncode for Num {
    fn to_json(&self) -> JsonValue {
        number(self.0)
    }
}

impl JsonDecode for Num {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        f64::from_json(value).map(Num)
    }
}

/// Formats `value` as a single-line preview capped to `limit` UTF-16 code units.
pub fn preview(value: &JsonValue, limit: usize) -> String {
    let text = match value {
        JsonValue::String(raw) => raw.clone(),
        other => stringify(other),
    };

    let flat = crate::string::flatten(&text);
    if crate::utf16::len(&flat) > limit {
        format!("{}…", crate::utf16::head(&flat, limit.saturating_sub(1)))
    } else {
        flat
    }
}

/// Parses strict JSON using V8 `JSON.parse` double-precision semantics and error text.
pub fn parse(text: &str) -> Result<JsonValue, String> {
    ultron_json::parse_js(text).map_err(|error| error.message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_counts_utf16() {
        assert_eq!(preview(&JsonValue::from("😀😀ab"), 6), "😀😀ab");
        assert_eq!(preview(&JsonValue::from("😀😀abc"), 6), "😀😀a…");
        assert_eq!(preview(&JsonValue::from(" a\u{feff}b\u{85}c\n"), 100), "a b\u{85}c");
        let obj = ultron_json::parse(r#"{"a":" x\n\ty "}"#).unwrap();
        assert_eq!(preview(&obj, 100), r#"{"a":" x\n\ty "}"#);
    }

    #[test]
    fn stringify_js_semantics() {
        let input = r#"{"b":1,"10":2,"2":3,"a":4,"01":5,"4294967295":6,"4294967294":7,"+1":8}"#;
        let parsed = ultron_json::parse(input).unwrap();
        assert_eq!(
            stringify(&parsed),
            r#"{"2":3,"10":2,"4294967294":7,"b":1,"a":4,"01":5,"4294967295":6,"+1":8}"#
        );

        let raw_nums = "[0,-0,1e21,1e-7,0.000001,9007199254740993,1.0]";
        let parsed_nums = ultron_json::parse(raw_nums).unwrap();
        assert_eq!(
            stringify(&parsed_nums),
            "[0,0,1e+21,1e-7,0.000001,9007199254740992,1]"
        );
    }

    #[test]
    fn num_codec_round_trip() {
        assert_eq!(Num(3.0).to_json().to_string(), "3");
        assert_eq!(Num(-0.0).to_json().to_string(), "0");
        assert_eq!(Num(0.5).to_json().to_string(), "0.5");
        assert_eq!(Num(f64::NAN).to_json(), JsonValue::Null);
        assert_eq!(Num::from_json(&JsonValue::from(42)).unwrap(), Num(42.0));
    }
}
