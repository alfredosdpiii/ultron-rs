//! `validateToolArguments` and `prepareToolArguments`: normalize optional nulls, convert/coerce
//! primitives and structures against a JSON schema, and format TypeBox errors on failure.

use ultron_json::{JsonMap as Map, JsonValue as Value};

use crate::check::{SchemaError, check, errors};

fn prop<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).unwrap_or(&Value::Null)
}

pub fn prepare_tool_arguments(
    name: &str,
    schema: &Value,
    params: &Map,
) -> Result<Map, String> {
    let mut args = Value::Object(params.clone());
    normalize_optional_nulls(&mut args, schema);
    let args = coerce(args, schema);
    if check(schema, &args) {
        return Ok(match args {
            Value::Object(map) => map,
            _ => Map::new(),
        });
    }
    Err(failure(name, schema, &args, &Value::Object(params.clone())))
}

/// `validateToolArguments` for a tool whose schema is a TypeBox schema: applies TypeBox
/// `Value.Convert` before JSON-schema coercion.
pub fn validate_tool_arguments(name: &str, schema: &Value, args: &Value) -> Result<Value, String> {
    let mut value = args.clone();
    normalize_optional_nulls(&mut value, schema);
    let convertible = value.is_object()
        && prop(schema, "type").as_str() == Some("object")
        && prop(schema, "properties").is_object()
        && schema.get("anyOf").is_none();
    if convertible {
        value = crate::convert::convert(schema, value);
    }
    let value = coerce(value, schema);
    if check(schema, &value) {
        return Ok(value);
    }
    Err(failure(name, schema, &value, args))
}

/// `formatValidationPath`: dot-separated instance path; `required` names its first missing key.
fn error_path(error: &SchemaError) -> String {
    let path = error
        .instance_path
        .strip_prefix('/')
        .unwrap_or(&error.instance_path)
        .replace('/', ".");
    let first_missing = error
        .params
        .get("requiredProperties")
        .and_then(|val| val.get_index(0))
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty());
    if error.keyword == "required"
        && let Some(first) = first_missing
    {
        return if path.is_empty() {
            first.into()
        } else {
            format!("{path}.{first}")
        };
    }
    if path.is_empty() {
        "root".into()
    } else {
        path
    }
}

/// The thrown message: TypeBox errors for the prepared `value`, then arguments as received.
fn failure(name: &str, schema: &Value, value: &Value, received: &Value) -> String {
    let lines: Vec<String> = errors(schema, value)
        .iter()
        .map(|error| format!("  - {}: {}", error_path(error), error.message))
        .collect();
    let body = if lines.is_empty() {
        "Unknown validation error".to_string()
    } else {
        lines.join("\n")
    };
    format!(
        "Validation failed for tool \"{name}\":\n{body}\n\nReceived arguments:\n{}",
        jsrt::json::stringify_pretty(received)
    )
}

fn types(schema: &Value) -> Vec<&str> {
    match prop(schema, "type") {
        Value::String(kind) => vec![kind.as_str()],
        Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

fn matches_type(value: &Value, kind: &str) -> bool {
    match kind {
        "number" => value.is_number(),
        "integer" => value.as_f64().is_some_and(|num| num.fract() == 0.0),
        "boolean" => value.is_boolean(),
        "string" => value.is_string(),
        "null" => value.is_null(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        _ => false,
    }
}

pub(crate) fn valid(value: &Value, schema: &Value) -> bool {
    check(schema, value)
}

fn normalize_array_nulls(items: &mut [Value], items_schema: &Value) {
    match items_schema {
        Value::Array(schemas) => {
            for (item, item_schema) in items.iter_mut().zip(schemas) {
                normalize_optional_nulls(item, item_schema);
            }
        }
        Value::Object(_) => {
            for item in items {
                normalize_optional_nulls(item, items_schema);
            }
        }
        _ => {}
    }
}

fn should_drop_optional_null(
    key: &str,
    item: &Value,
    property: &Value,
    required: &[&str],
) -> bool {
    let optional = !required.contains(&key) && !prop(property, "$ref").is_string();
    item.is_null() && optional && !valid(&Value::Null, property)
}

fn normalize_object_nulls(object: &mut Map, schema: &Value) {
    let Some(properties) = prop(schema, "properties").as_object() else {
        return;
    };
    let required: Vec<&str> = prop(schema, "required")
        .as_array()
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    for (key, property) in properties {
        let Some(item) = object.get_mut(key) else {
            continue;
        };
        if should_drop_optional_null(key, item, property, &required) {
            object.remove(key);
        } else {
            normalize_optional_nulls(item, property);
        }
    }
}

fn normalize_optional_nulls(value: &mut Value, schema: &Value) {
    match value {
        Value::Array(items) => normalize_array_nulls(items, prop(schema, "items")),
        Value::Object(object) => normalize_object_nulls(object, schema),
        _ => {}
    }
}

/// `Number(text)` for a non-blank string; `None` when not finite.
fn finite_number(text: &str) -> Option<f64> {
    if jsrt::string::trim(text).is_empty() {
        return None;
    }
    let num = jsrt::number::parse(text);
    num.is_finite().then_some(num)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NumericTarget {
    Number,
    Integer,
}

fn coerce_to_number(value: &Value, target: NumericTarget) -> Value {
    match value {
        Value::Null => jsrt::json::number(0.0),
        Value::Bool(flag) => jsrt::json::number(f64::from(u8::from(*flag))),
        Value::String(text) => {
            let parsed = finite_number(text);
            let filtered = if target == NumericTarget::Integer {
                parsed.filter(|num| num.fract() == 0.0)
            } else {
                parsed
            };
            filtered.map_or_else(|| value.clone(), jsrt::json::number)
        }
        _ => value.clone(),
    }
}

fn parse_bool_str(text: &str) -> Option<bool> {
    match text {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn parse_bool_num(num: Option<f64>) -> Option<bool> {
    match num {
        Some(1.0) => Some(true),
        Some(0.0) => Some(false),
        _ => None,
    }
}

fn coerce_to_boolean(value: &Value) -> Value {
    match value {
        Value::Null => Value::Bool(false),
        Value::String(text) => parse_bool_str(text).map_or_else(|| value.clone(), Value::Bool),
        Value::Number(num) => {
            parse_bool_num(num.as_f64()).map_or_else(|| value.clone(), Value::Bool)
        }
        _ => value.clone(),
    }
}

fn coerce_to_string(value: &Value) -> Value {
    match value {
        Value::Null => Value::String(String::new()),
        Value::Number(num) => {
            Value::String(jsrt::number::to_string(num.as_f64().unwrap_or(0.0)))
        }
        Value::Bool(flag) => Value::String(flag.to_string()),
        _ => value.clone(),
    }
}

fn coerce_to_null(value: &Value) -> Value {
    let is_falsy = value.as_str().is_some_and(str::is_empty)
        || value.as_f64() == Some(0.0)
        || *value == Value::Bool(false);
    if is_falsy { Value::Null } else { value.clone() }
}

fn coerce_primitive(value: &Value, kind: &str) -> Value {
    match kind {
        "number" => coerce_to_number(value, NumericTarget::Number),
        "integer" => coerce_to_number(value, NumericTarget::Integer),
        "boolean" => coerce_to_boolean(value),
        "string" => coerce_to_string(value),
        "null" => coerce_to_null(value),
        _ => value.clone(),
    }
}

fn coerce_union(value: Value, schemas: &[Value]) -> Value {
    if schemas.iter().any(|schema| valid(&value, schema)) {
        return value;
    }
    for schema in schemas {
        let candidate = coerce(value.clone(), schema);
        if valid(&candidate, schema) {
            return candidate;
        }
    }
    value
}

fn coerce_combinators(mut value: Value, schema: &Value) -> Value {
    if let Some(all) = prop(schema, "allOf").as_array() {
        for nested in all {
            value = coerce(value, nested);
        }
    }
    if let Some(any) = prop(schema, "anyOf").as_array() {
        value = coerce_union(value, any);
    }
    if let Some(one) = prop(schema, "oneOf").as_array() {
        value = coerce_union(value, one);
    }
    value
}

fn coerce_schema_types(value: Value, kinds: &[&str]) -> Value {
    let union_member = kinds.len() > 1 && kinds.iter().any(|kind| matches_type(&value, kind));
    if kinds.is_empty() || union_member {
        return value;
    }
    for kind in kinds {
        let candidate = coerce_primitive(&value, kind);
        if candidate != value {
            return candidate;
        }
    }
    value
}

fn coerce_object(object: &mut Map, schema: &Value) {
    let properties = prop(schema, "properties").as_object();
    if let Some(properties) = properties {
        for (key, property) in properties {
            let Some(item) = object.get_mut(key) else {
                continue;
            };
            let taken = std::mem::replace(item, Value::Null);
            *item = coerce(taken, property);
        }
    }

    let Some(additional) = prop(schema, "additionalProperties").as_object() else {
        return;
    };
    let additional = Value::Object(additional.clone());
    for (key, item) in object.iter_mut() {
        if properties.is_some_and(|props| props.contains_key(key)) {
            continue;
        }
        let taken = std::mem::replace(item, Value::Null);
        *item = coerce(taken, &additional);
    }
}

fn coerce_array(items: &mut [Value], items_schema: &Value) {
    match items_schema {
        Value::Array(schemas) => {
            for (item, item_schema) in items.iter_mut().zip(schemas) {
                let taken = std::mem::replace(item, Value::Null);
                *item = coerce(taken, item_schema);
            }
        }
        Value::Object(_) => {
            for item in items.iter_mut() {
                let taken = std::mem::replace(item, Value::Null);
                *item = coerce(taken, items_schema);
            }
        }
        _ => {}
    }
}

/// `coerceWithJsonSchema`.
fn coerce(value: Value, schema: &Value) -> Value {
    let mut value = coerce_combinators(value, schema);
    let kinds = types(schema);
    value = coerce_schema_types(value, &kinds);
    match &mut value {
        Value::Object(object) if kinds.contains(&"object") => coerce_object(object, schema),
        Value::Array(items) if kinds.contains(&"array") => {
            coerce_array(items, prop(schema, "items"))
        }
        _ => {}
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use ultron_json::{json_object, parse};

    #[test]
    fn normalize_nulls_array_order() {
        let schema = parse(concat!(
            r#"{"type": "array", "items": {"type": "object", "required": ["req"], "#,
            r#""properties": {"a": {"type": "string"}, "opt": {"type": "string"}, "#,
            r#""req": {"type": "string"}, "z": {"type": "number"}}}}"#,
        ))
        .unwrap();
        let mut val = parse(r#"[{"a": "x", "opt": null, "req": null, "z": 1}]"#).unwrap();
        normalize_optional_nulls(&mut val, &schema);
        assert_eq!(val, parse(r#"[{"a": "x", "req": null, "z": 1}]"#).unwrap());
        let obj = val.get_index(0).and_then(Value::as_object).expect("object");
        let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["a", "req", "z"]);
    }

    #[test]
    fn normalize_nulls_tuples() {
        let schema = parse(concat!(
            r#"{"type": "array", "items": ["#,
            r##"{"type": "object", "properties": {"drop": {"type": "string"}, "##,
            r##""keep": {"$ref": "#/$defs/x"}}},"##,
            r#"{"type": "object", "properties": {"nullable": {"type": ["string", "null"]}}}"#,
            r#"]}"#,
        ))
        .unwrap();
        let mut val = parse(r#"[{"drop": null, "keep": null}, {"nullable": null}]"#).unwrap();
        normalize_optional_nulls(&mut val, &schema);
        assert_eq!(
            val,
            parse(r#"[{"keep": null}, {"nullable": null}]"#).unwrap()
        );
    }

    #[test]
    fn coerce_combinators_behavior() {
        let all_of_schema = parse(concat!(
            r#"{"allOf": ["#,
            r#"{"type": "object", "properties": {"a": {"type": "integer"}}},"#,
            r#"{"type": "object", "properties": {"b": {"type": "boolean"}}}"#,
            r#"]}"#,
        ))
        .unwrap();
        assert_eq!(
            coerce(json_object!("a" => "7", "b" => "true"), &all_of_schema),
            json_object!("a" => 7, "b" => true)
        );

        let one_of_schema =
            parse(r#"{"oneOf": [{"type": "integer"}, {"type": "boolean"}]}"#).unwrap();
        assert_eq!(coerce(Value::from("42"), &one_of_schema), Value::from(42));
        assert_eq!(
            coerce(Value::from("false"), &one_of_schema),
            Value::from(false)
        );

        let null_schema = json_object!("type" => "null");
        assert_eq!(coerce(Value::from(""), &null_schema), Value::Null);
        assert_eq!(coerce(Value::from(0.0), &null_schema), Value::Null);
        assert_eq!(coerce(Value::from(false), &null_schema), Value::Null);
        assert_eq!(coerce(Value::from("x"), &null_schema), Value::from("x"));
    }

    #[test]
    fn test_coerce_primitive_edges() {
        assert_eq!(
            coerce_primitive(&Value::from("TRUE"), "boolean"),
            Value::from("TRUE")
        );
        assert_eq!(
            coerce_primitive(&Value::from(1), "boolean"),
            Value::from(true)
        );
        assert_eq!(
            coerce_primitive(&Value::from(0), "boolean"),
            Value::from(false)
        );
        assert_eq!(
            coerce_primitive(&Value::from("3.5"), "integer"),
            Value::from("3.5")
        );
        assert_eq!(
            coerce_primitive(&Value::from("3.5"), "number"),
            Value::from(3.5)
        );
        assert_eq!(
            coerce_primitive(&Value::from("  "), "number"),
            Value::from("  ")
        );
    }
}
