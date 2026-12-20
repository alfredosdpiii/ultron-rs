//! Provider-side constrained sampling (`api/constrained-sampling.ts`): strict JSON-schema
//! conversion for Google and Mistral tool declarations.

use ai_types::{ConstrainedSamplingConfig, StrictMode, Tool};
use ultron_json::{JsonMap, JsonValue};

const UNSUPPORTED_STRICT_SCHEMA_KEYS: &[&str] = &[
    "$ref",
    "$defs",
    "definitions",
    "allOf",
    "oneOf",
    "patternProperties",
    "dependentSchemas",
    "dependencies",
    "unevaluatedProperties",
    "propertyNames",
    "contains",
    "prefixItems",
    "not",
    "if",
    "then",
    "else",
];

fn is_structured(schema: &JsonValue) -> bool {
    let Some(object) = schema.as_object() else {
        return false;
    };
    let types: Vec<&str> = match object.get("type") {
        Some(JsonValue::String(kind)) => vec![kind.as_str()],
        Some(JsonValue::Array(items)) => items.iter().filter_map(JsonValue::as_str).collect(),
        _ => Vec::new(),
    };
    types.contains(&"object")
        || types.contains(&"array")
        || object.contains_key("properties")
        || object.contains_key("items")
}

fn allows_null(schema: &JsonValue) -> bool {
    let Some(object) = schema.as_object() else {
        return false;
    };
    let type_null = match object.get("type") {
        Some(JsonValue::String(kind)) => kind == "null",
        Some(JsonValue::Array(items)) => items.iter().any(|item| item.as_str() == Some("null")),
        _ => false,
    };
    type_null
        || object.get("const").is_some_and(JsonValue::is_null)
        || object
            .get("enum")
            .and_then(JsonValue::as_array)
            .is_some_and(|entries| entries.iter().any(JsonValue::is_null))
        || object
            .get("anyOf")
            .and_then(JsonValue::as_array)
            .is_some_and(|variants| variants.iter().any(allows_null))
}

fn reject_unsupported_keys(object: &JsonMap) -> Result<(), String> {
    for key in UNSUPPORTED_STRICT_SCHEMA_KEYS {
        if object.get(key).is_some() {
            return Err(format!("{key} schemas are unsupported"));
        }
    }
    Ok(())
}

fn make_any_of_strict(any_of: &mut JsonValue) -> Result<(), String> {
    let Some(variants) = any_of.as_array_mut().filter(|list| !list.is_empty()) else {
        return Err("anyOf must contain at least one schema".into());
    };
    for variant in variants {
        if is_structured(variant) {
            return Err("object and array unions are unsupported".into());
        }
        make_strict(variant)?;
    }
    Ok(())
}

fn make_items_strict(items: &mut JsonValue) -> Result<(), String> {
    if items.is_array() {
        return Err("tuple schemas are unsupported".into());
    }
    make_strict(items)
}

fn parse_required_keys(object: &JsonMap, names: &[String]) -> Result<Vec<String>, String> {
    let required = match object.get("required") {
        None => Vec::new(),
        Some(JsonValue::Array(items)) if items.iter().all(JsonValue::is_string) => items
            .iter()
            .filter_map(JsonValue::as_str)
            .map(str::to_string)
            .collect(),
        Some(_) => return Err("object required must be a string array".into()),
    };
    if required.iter().any(|key| !names.contains(key)) {
        return Err("required contains an unknown property".into());
    }
    Ok(required)
}

fn wrap_nullable_any_of(property: &JsonValue) -> JsonValue {
    let mut null_type = JsonMap::new();
    null_type.insert("type".into(), JsonValue::from("null"));
    let mut wrapper = JsonMap::new();
    wrapper.insert(
        "anyOf".into(),
        JsonValue::Array(vec![property.clone(), JsonValue::Object(null_type)]),
    );
    JsonValue::Object(wrapper)
}

fn make_object_strict(object: &mut JsonMap) -> Result<(), String> {
    if object
        .get("additionalProperties")
        .is_some_and(|value| *value != JsonValue::Bool(false))
    {
        return Err("schema-valued or true additionalProperties is unsupported".into());
    }
    if object
        .get("properties")
        .is_some_and(|props| !props.is_object())
    {
        return Err("object properties must be a schema map".into());
    }
    let names: Vec<String> = object
        .get("properties")
        .and_then(JsonValue::as_object)
        .map_or_else(Vec::new, |props| props.keys().cloned().collect());
    let required = parse_required_keys(object, &names)?;
    if let Some(JsonValue::Object(properties)) = object.get_mut("properties") {
        for (key, property) in properties.iter_mut() {
            make_strict(property)?;
            if !required.contains(key) && !allows_null(property) {
                *property = wrap_nullable_any_of(property);
            }
        }
    }
    object.insert(
        "required".into(),
        JsonValue::Array(names.into_iter().map(JsonValue::String).collect()),
    );
    object.insert("additionalProperties".into(), JsonValue::Bool(false));
    Ok(())
}

fn make_strict(schema: &mut JsonValue) -> Result<(), String> {
    let Some(object) = schema.as_object_mut() else {
        return Err("boolean schemas are unsupported".into());
    };
    reject_unsupported_keys(object)?;
    if let Some(any_of) = object.get_mut("anyOf") {
        make_any_of_strict(any_of)?;
    }
    if let Some(items) = object.get_mut("items") {
        make_items_strict(items)?;
    }
    let is_object = object.get("type").and_then(JsonValue::as_str) == Some("object");
    if object.contains_key("properties") && !is_object {
        return Err("properties require type object".into());
    }
    if !is_object {
        return Ok(());
    }
    make_object_strict(object)
}

/// Convert a tool schema to the strict subset used by provider constrained sampling.
pub fn make_strict_json_schema(schema: &JsonValue) -> Result<JsonValue, String> {
    let mut cloned = schema.clone();
    if !cloned.is_object() {
        return Err("root schema must have type object".into());
    }
    make_strict(&mut cloned)?;
    if cloned.get("type").and_then(JsonValue::as_str) != Some("object") {
        return Err("root schema must have type object".into());
    }
    Ok(cloned)
}

pub fn json_schema_tool_parameters(
    tool: &Tool,
    strict: Option<bool>,
) -> Result<JsonValue, String> {
    if strict == Some(true) {
        make_strict_json_schema(&tool.parameters)
    } else {
        Ok(tool.parameters.clone())
    }
}

/// `resolveJsonSchemaStrictSampling`: `Some(true)` to send strict, `None` to send the plain
/// schema; `Err` when the tool requires strict sampling the provider or schema cannot honor.
pub fn resolve_json_schema_strict_sampling(
    tool: &Tool,
    supports_strict_mode: bool,
) -> Result<Option<bool>, String> {
    let Some(ConstrainedSamplingConfig::JsonSchema { strict }) = tool.sampling_config() else {
        return Ok(None);
    };
    if supports_strict_mode {
        return match make_strict_json_schema(&tool.parameters) {
            Ok(_) => Ok(Some(true)),
            Err(_) if *strict != StrictMode::Require => Ok(None),
            Err(message) => Err(format!(
                "Tool \"{}\" requires JSON-schema constrained sampling, but {message}.",
                tool.name
            )),
        };
    }
    if *strict == StrictMode::Require {
        return Err(format!(
            "Tool \"{}\" requires JSON-schema constrained sampling, but strict tools are unsupported.",
            tool.name
        ));
    }
    Ok(None)
}
