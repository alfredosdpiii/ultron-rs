//! Pure-Rattle JSON value model, RFC 8259 / V8 parser, JS-compatible serializer,
//! streaming JSON repair, and Rattle-safe monomorphic `JsonEncode`/`JsonDecode` codecs.

#![forbid(unsafe_code)]

pub mod codec;
pub mod map;
pub mod number;
pub mod parser;
pub mod repair;
pub mod stringify;
pub mod value;

pub use codec::{
    JsonDecode, JsonDecodeError, JsonEncode, JsonError, expect_object, from_json_str,
    optional_field, optional_field_or, require_field, to_json_string, to_json_string_pretty,
};
pub use map::JsonMap;
pub use number::{
    MAX_SAFE_INTEGER, is_safe_integer, js_number, normalize_numbers, parse_js_number,
    round as js_round, safe_integer, to_fixed as js_to_fixed, to_string as js_number_to_string,
};
pub use parser::{JsonParseError, parse, parse_js};
pub use repair::{parse_json_with_repair, parse_streaming_json, partial_parse, repair_json};
pub use stringify::{
    object_entries, stringify, stringify_exact, stringify_indented, stringify_pretty,
};
pub use value::{JsonNumber, JsonValue};
