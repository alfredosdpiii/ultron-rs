//! `JSON.parse` of a config file. `JSON.stringify` and property order are in
//! [`jsrt::json`].

use ultron_json::{JsonParseError, JsonValue};

/// `JSON.parse(stripBom(text))`.
pub fn parse(text: &str) -> Result<JsonValue, JsonParseError> {
    ultron_json::parse(text.strip_prefix('\u{feff}').unwrap_or(text))
}
