//! Service payloads are JSON on the CBOR wire. Both directions are total: a CBOR value JSON
//! cannot hold reads as `JSON.stringify` writes the decoded JavaScript value (a byte string or
//! a non-finite float is `null`, an integral float below 2^53 an integer, `-0` is `0`).

use ultron_json::JsonValue as Json;

use crate::cbor::Value;

pub fn to_cbor(json: &Json) -> Value {
    match json {
        Json::Null => Value::Null,
        Json::Bool(flag) => Value::Bool(*flag),
        Json::Number(number) => number
            .as_i64()
            .map_or_else(|| Value::Float(number.as_f64().unwrap_or(f64::NAN)), Value::Int),
        Json::String(text) => Value::Text(text.clone()),
        Json::Array(items) => Value::Array(items.iter().map(to_cbor).collect()),
        Json::Object(map) => Value::Map(
            map.iter()
                .map(|(key, val)| (key.clone(), to_cbor(val)))
                .collect(),
        ),
    }
}

pub fn to_json(value: &Value) -> Json {
    match value {
        Value::Null | Value::Bytes(_) => Json::Null,
        Value::Bool(flag) => Json::Bool(*flag),
        Value::Int(number) => Json::from(*number),
        Value::Float(number) => jsrt::json::number(*number),
        Value::Text(text) => Json::String(text.clone()),
        Value::Array(items) => Json::Array(items.iter().map(to_json).collect()),
        Value::Map(entries) => Json::Object(
            entries
                .iter()
                .map(|(key, val)| (key.clone(), to_json(val)))
                .collect(),
        ),
    }
}
