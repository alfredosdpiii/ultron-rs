//! TypeBox 1.x `Value.Convert`, applied to a TypeBox tool schema before JSON-schema coercion.

use ultron_json::{JsonNumber, JsonValue as Value};

use crate::tool::valid;

fn prop<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).unwrap_or(&Value::Null)
}

/// `FromType`: the converted value.
pub(crate) fn convert(schema: &Value, value: Value) -> Value {
    if let Some(members) = prop(schema, "anyOf").as_array() {
        return from_union(schema, members, value);
    }
    if let Some(constant) = schema.get("const") {
        return from_literal(constant, value);
    }
    match prop(schema, "type").as_str() {
        Some("object") if prop(schema, "properties").is_object() => from_object(schema, value),
        Some("array") if prop(schema, "items").is_object() => {
            from_array(prop(schema, "items"), value)
        }
        Some(kind) => from_primitive(kind, value),
        None => value,
    }
}

fn from_array(item_schema: &Value, value: Value) -> Value {
    let items = match value {
        Value::Array(items) => items,
        other => vec![other],
    };
    Value::Array(
        items
            .into_iter()
            .map(|item| convert(item_schema, item))
            .collect(),
    )
}

fn from_primitive(kind: &str, value: Value) -> Value {
    match kind {
        "string" => try_string(&value).unwrap_or(value),
        "number" => try_number(&value).map_or(value, jsrt::json::number),
        "integer" => try_number(&value).map_or(value, |num| jsrt::json::number(num.trunc())),
        "boolean" => try_boolean(&value).map_or(value, Value::Bool),
        "null" if try_null(&value) => Value::Null,
        _ => value,
    }
}

fn convert_object_entry(object: &mut ultron_json::JsonMap, key: &str, schema: &Value) {
    let Some(slot) = object.get_mut(key) else {
        return;
    };
    let item = std::mem::replace(slot, Value::Null);
    *slot = convert(schema, item);
}

/// `FromObject`: each present property by its schema; then TypeBox's `FromAdditionalProperties`.
fn from_object(schema: &Value, value: Value) -> Value {
    let Value::Object(mut object) = value else {
        return value;
    };
    let properties = prop(schema, "properties")
        .as_object()
        .cloned()
        .unwrap_or_default();
    let keys: Vec<String> = object.keys().cloned().collect();

    for (name, property) in &properties {
        if object.contains_key(name) {
            convert_object_entry(&mut object, name, property);
        }
    }

    if let Some(additional) = schema.get("additionalProperties").filter(|val| val.is_object()) {
        convert_additional_entries(&mut object, &properties, &keys, additional);
    }
    Value::Object(object)
}

fn convert_additional_entries(
    object: &mut ultron_json::JsonMap,
    properties: &ultron_json::JsonMap,
    keys: &[String],
    additional: &Value,
) {
    for name in properties.keys() {
        for key in keys {
            if key != name {
                convert_object_entry(object, key, additional);
            }
        }
    }
}

/// `FromUnion`: unchanged when a member accepts the value; else first member conversion accepted.
fn from_union(schema: &Value, members: &[Value], value: Value) -> Value {
    if members.iter().any(|member| valid(&value, member)) {
        return value;
    }
    members
        .iter()
        .map(|member| convert(member, value.clone()))
        .find(|candidate| valid(candidate, schema))
        .unwrap_or(value)
}

fn same(lhs: &Value, rhs: &Value) -> bool {
    match (lhs, rhs) {
        (Value::Number(left), Value::Number(right)) => left.as_f64() == right.as_f64(),
        _ => lhs == rhs,
    }
}

/// `FromLiteral`: the literal when the value converts to exactly it.
fn from_literal(constant: &Value, value: Value) -> Value {
    if same(constant, &value) {
        return value;
    }
    let converted = match constant {
        Value::Bool(_) => try_boolean(&value).map(Value::Bool),
        Value::Number(_) => try_number(&value).map(jsrt::json::number),
        Value::String(_) => try_string(&value),
        _ => None,
    };
    match converted {
        Some(converted) if same(constant, &converted) => converted,
        _ => value,
    }
}

fn try_string(value: &Value) -> Option<Value> {
    match value {
        Value::Bool(flag) => Some(Value::String(flag.to_string())),
        Value::Number(num) => Some(Value::String(jsrt::number::to_string(
            num.as_f64().unwrap_or(0.0),
        ))),
        Value::Null => Some(Value::String("null".into())),
        Value::String(_) => Some(value.clone()),
        _ => None,
    }
}

/// `TryNumber`: finite numbers only; strings via unary plus, then `true`/`false`, then BigInt.
fn try_number(value: &Value) -> Option<f64> {
    match value {
        Value::Bool(flag) => Some(f64::from(u8::from(*flag))),
        Value::Number(num) => num.as_f64().filter(|val| val.is_finite()),
        Value::Null => Some(0.0),
        Value::String(text) => try_number_from_string(value, text),
        _ => None,
    }
}

fn try_number_from_string(value: &Value, text: &str) -> Option<f64> {
    let coerced = jsrt::value::number(value);
    if coerced.is_finite() {
        return Some(coerced);
    }
    let lower = text.to_lowercase();
    if lower == "false" {
        return Some(0.0);
    }
    if lower == "true" {
        return Some(1.0);
    }
    big_int(text).filter(|num| num.abs() <= jsrt::number::MAX_SAFE_INTEGER as f64)
}

fn is_decimal_int(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let all_digits = !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit());
    all_digits && (digits == "0" || !digits.starts_with('0'))
}

fn big_int_digits(text: &str) -> Option<&str> {
    if let Some(body) = text.strip_suffix('n') {
        return is_decimal_int(body).then_some(body);
    }
    if let Some((whole, fraction)) = text.split_once('.') {
        let valid_fraction =
            !fraction.is_empty() && fraction.bytes().all(|byte| byte.is_ascii_digit());
        return (is_decimal_int(whole) && valid_fraction).then_some(whole);
    }
    is_decimal_int(text).then_some(text)
}

/// `TryBigInt` of a string that `+value` rejected: `-?(0|[1-9]\d*)n`, a decimal, or an integer.
fn big_int(text: &str) -> Option<f64> {
    if let Some(digits) = big_int_digits(text) {
        return digits.parse::<f64>().ok();
    }
    match text.to_lowercase().as_str() {
        "false" => Some(0.0),
        "true" => Some(1.0),
        _ => None,
    }
}

fn number_to_boolean(number: &JsonNumber) -> Option<bool> {
    match number.as_f64() {
        Some(0.0) => Some(false),
        Some(1.0) => Some(true),
        _ => None,
    }
}

fn string_to_boolean(text: &str) -> Option<bool> {
    match text.to_lowercase().as_str() {
        "false" | "0" => Some(false),
        "true" | "1" => Some(true),
        _ => None,
    }
}

fn try_boolean(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(flag) => Some(*flag),
        Value::Number(number) => number_to_boolean(number),
        Value::Null => Some(false),
        Value::String(text) => string_to_boolean(text),
        _ => None,
    }
}

fn try_null(value: &Value) -> bool {
    match value {
        Value::Bool(flag) => !flag,
        Value::Number(num) => num.as_f64() == Some(0.0),
        Value::Null => true,
        Value::String(text) => {
            let lower = text.to_lowercase();
            lower == "undefined" || lower == "null" || text.is_empty() || text == "0"
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ultron_json::{json_object, parse};

    #[test]
    fn test_big_int_formats() {
        assert_eq!(big_int("42n"), Some(42.0));
        assert_eq!(big_int("-0n"), Some(-0.0));
        assert_eq!(big_int("01n"), None);
        assert_eq!(big_int("12.34"), Some(12.0));
        assert_eq!(big_int("01.2"), None);
        assert_eq!(big_int("12."), None);
        assert_eq!(big_int(".5"), None);
        assert_eq!(big_int("TRUE"), Some(1.0));
        assert_eq!(big_int("false"), Some(0.0));
    }

    #[test]
    fn test_try_boolean_values() {
        assert_eq!(try_boolean(&Value::from(0)), Some(false));
        assert_eq!(try_boolean(&Value::from(1.0)), Some(true));
        assert_eq!(try_boolean(&Value::from(2)), None);
        assert_eq!(try_boolean(&Value::from("0")), Some(false));
        assert_eq!(try_boolean(&Value::from("1")), Some(true));
        assert_eq!(try_boolean(&Value::from("True")), Some(true));
        assert_eq!(try_boolean(&Value::from("FALSE")), Some(false));
        assert_eq!(try_boolean(&Value::from("yes")), None);
        assert_eq!(try_boolean(&Value::Null), Some(false));
    }

    #[test]
    fn test_convert_guards() {
        let obj_no_props = json_object!("type" => "object");
        assert_eq!(
            convert(&obj_no_props, json_object!("a" => "1")),
            json_object!("a" => "1")
        );

        let arr_no_items = json_object!("type" => "array");
        assert_eq!(convert(&arr_no_items, Value::from("x")), Value::from("x"));

        let arr_with_items = json_object!(
            "type" => "array",
            "items" => json_object!("type" => "number")
        );
        assert_eq!(
            convert(&arr_with_items, Value::from("42")),
            parse("[42]").unwrap()
        );
        assert_eq!(
            convert(&arr_with_items, parse(r#"["1", "2"]"#).unwrap()),
            parse("[1, 2]").unwrap()
        );
    }
}
