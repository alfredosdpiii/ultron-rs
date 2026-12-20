//! Provider-side constrained sampling (`api/constrained-sampling.ts`): strict JSON-schema
//! conversion and OpenAI grammar tools.

use ai_types::{ConstrainedSamplingConfig, OrderedMap, StrictMode, Tool};
use ultron_json::{JsonMap, JsonValue, json_object};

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
        Some(JsonValue::Array(items)) => items
            .iter()
            .any(|item| item.as_str() == Some("null")),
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

fn wrap_nullable(property: &JsonValue) -> JsonValue {
    let variants = vec![property.clone(), json_object!("type" => "null")];
    json_object!("anyOf" => JsonValue::Array(variants))
}

fn make_object_strict(object: &mut JsonMap) -> Result<(), String> {
    if object
        .get("additionalProperties")
        .is_some_and(|value| *value != JsonValue::Bool(false))
    {
        return Err("schema-valued or true additionalProperties is unsupported".into());
    }
    if object.get("properties").is_some_and(|props| !props.is_object()) {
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
                *property = wrap_nullable(property);
            }
        }
    }

    let required_array = names.into_iter().map(JsonValue::String).collect();
    object.insert("required".into(), JsonValue::Array(required_array));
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

/// Converts a tool schema to the strict subset used by provider constrained sampling.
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

pub fn json_schema_tool_parameters(tool: &Tool, strict: Option<bool>) -> Result<JsonValue, String> {
    if strict == Some(true) {
        make_strict_json_schema(&tool.parameters)
    } else {
        Ok(tool.parameters.clone())
    }
}

/// Resolves whether a tool should send strict JSON schema constrained sampling.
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

#[derive(Clone, Debug, PartialEq)]
pub struct GrammarConstrainedSampling {
    pub format: &'static str,
    pub definition: String,
    pub input_property: String,
}

fn infer_grammar_input_property(tool: &Tool) -> Result<String, String> {
    let schema = &tool.parameters;
    if schema.get("type").and_then(JsonValue::as_str) != Some("object") {
        return Err("grammar constrained sampling requires an object parameter schema".into());
    }

    let required = schema.get("required").and_then(JsonValue::as_array);
    let Some(property) = required
        .filter(|list| list.len() == 1)
        .and_then(|list| list[0].as_str())
    else {
        return Err(
            "grammar constrained sampling requires exactly one required string property".into(),
        );
    };

    let Some(definition) = schema
        .get("properties")
        .and_then(|props| props.get(property))
        .filter(|entry| !entry.is_null())
    else {
        return Err(format!(
            "grammar constrained sampling requires a properties entry for {property}"
        ));
    };

    if definition.get("type").and_then(JsonValue::as_str) != Some("string") {
        return Err(format!(
            "grammar constrained sampling property {property} must have type string"
        ));
    }
    Ok(property.to_string())
}

fn resolve_grammar(
    tool: &Tool,
    supports_grammar: bool,
) -> Result<Option<GrammarConstrainedSampling>, String> {
    let Some(ConstrainedSamplingConfig::Grammar { variants }) = tool.sampling_config() else {
        return Ok(None);
    };
    if !supports_grammar {
        return Ok(None);
    }

    let lark = variants
        .openai_lark
        .as_deref()
        .filter(|def| !def.trim().is_empty());
    let regex = variants
        .openai_regex
        .as_deref()
        .filter(|def| !def.trim().is_empty());
    let (format, definition) = match (lark, regex) {
        (Some(lark_def), _) => ("lark", lark_def),
        (None, Some(regex_def)) => ("regex", regex_def),
        (None, None) => {
            return Err(format!(
                concat!(
                    "Tool \"{}\" cannot use grammar constrained sampling: ",
                    "no supported grammar variant was provided.",
                ),
                tool.name
            ));
        }
    };

    let input_property = infer_grammar_input_property(tool).map_err(|message| {
        format!(
            "Tool \"{}\" cannot use grammar constrained sampling: {message}.",
            tool.name
        )
    })?;
    Ok(Some(GrammarConstrainedSampling {
        format,
        definition: definition.to_string(),
        input_property,
    }))
}

pub fn resolve_grammar_constrained_sampling(
    tool: &Tool,
    supports_openai_grammar_tools: bool,
) -> Result<Option<GrammarConstrainedSampling>, String> {
    resolve_grammar(tool, supports_openai_grammar_tools)
}

pub fn grammar_tool_input_properties(
    tools: &[Tool],
    supports_grammar: bool,
) -> Result<OrderedMap<String, String>, String> {
    let mut properties = OrderedMap::new();
    for tool in tools {
        if let Some(grammar) = resolve_grammar(tool, supports_grammar)? {
            properties.insert(tool.name.clone(), grammar.input_property);
        }
    }
    Ok(properties)
}

pub fn grammar_tool_input(
    tool_name: &str,
    arguments: &JsonValue,
    property: &str,
) -> Result<String, String> {
    match arguments.get(property) {
        Some(JsonValue::String(input)) => Ok(input.clone()),
        _ => Err(format!(
            "Grammar tool call \"{tool_name}\" requires argument \"{property}\" to be a string."
        )),
    }
}

/// Re-encodes streamed grammar input as a JSON-object argument delta.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GrammarInputBuffer {
    pub input: String,
    pub started: bool,
    pub closed: bool,
}

impl GrammarInputBuffer {
    pub fn append(
        &mut self,
        property: &str,
        next: &str,
        close: bool,
    ) -> Result<Option<String>, String> {
        if self.closed {
            if close && next == self.input {
                return Ok(None);
            }
            return Err(format!(
                "grammar tool input for property \"{property}\" changed after it was closed"
            ));
        }

        let Some(input_delta) = next.strip_prefix(self.input.as_str()) else {
            return Err(format!(
                "grammar tool input for property \"{property}\" changed non-monotonically"
            ));
        };
        if !close && input_delta.is_empty() {
            return Ok(None);
        }

        let mut delta = String::new();
        if !self.started {
            let encoded_prop = jsrt::json::stringify(&JsonValue::String(property.to_string()));
            delta.push_str(&format!("{{{encoded_prop}:\""));
            self.started = true;
        }
        let encoded = jsrt::json::stringify(&JsonValue::String(input_delta.to_string()));
        delta.push_str(&encoded[1..encoded.len() - 1]);
        self.input = next.to_string();
        if close {
            delta.push_str("\"}");
            self.closed = true;
        }
        Ok(Some(delta))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ai_types::{ConstrainedSampling, GrammarVariants};
    use ultron_json::parse;

    fn sample_tool(parameters: JsonValue, sampling: Option<ConstrainedSampling>) -> Tool {
        Tool {
            name: "edit".into(),
            description: "Apply edit".into(),
            parameters,
            constrained_sampling: sampling,
        }
    }

    #[test]
    fn strict_optional_nullable() {
        let schema = parse(
            r#"{
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "line": { "type": "number" }
                },
                "required": ["path"]
            }"#,
        )
        .expect("schema parses");

        let strict = make_strict_json_schema(&schema).expect("strict conversion");
        assert_eq!(strict.get("additionalProperties"), Some(&JsonValue::Bool(false)));
        let required = strict
            .get("required")
            .and_then(JsonValue::as_array)
            .expect("required array");
        assert_eq!(required.len(), 2);

        let line_prop = strict
            .get("properties")
            .and_then(|props| props.get("line"))
            .expect("line prop");
        assert!(line_prop.get("anyOf").is_some());
    }

    #[test]
    fn strict_rejects_one_of() {
        let schema = parse(r#"{"type": "object", "oneOf": [{"type": "string"}]}"#).expect("parse");
        let error = make_strict_json_schema(&schema).expect_err("oneOf rejected");
        assert!(error.contains("oneOf"));
    }

    #[test]
    fn strict_sampling_modes() {
        let bad_schema = parse(r#"{"type": "object", "allOf": []}"#).expect("parse");
        let prefer_tool = sample_tool(
            bad_schema.clone(),
            Some(ConstrainedSampling::Config(ConstrainedSamplingConfig::JsonSchema {
                strict: StrictMode::Prefer,
            })),
        );
        assert_eq!(
            resolve_json_schema_strict_sampling(&prefer_tool, true).expect("prefer falls back"),
            None
        );

        let require_tool = sample_tool(
            bad_schema,
            Some(ConstrainedSampling::Config(ConstrainedSamplingConfig::JsonSchema {
                strict: StrictMode::Require,
            })),
        );
        assert!(resolve_json_schema_strict_sampling(&require_tool, true).is_err());
        assert!(resolve_json_schema_strict_sampling(&require_tool, false).is_err());
    }

    #[test]
    fn grammar_buffer_deltas() {
        let params = parse(
            r#"{"type":"object","properties":{"patch":{"type":"string"}},"required":["patch"]}"#,
        )
        .expect("parse");
        let tool = sample_tool(
            params,
            Some(ConstrainedSampling::Config(ConstrainedSamplingConfig::Grammar {
                variants: GrammarVariants {
                    openai_lark: Some("start: /.+/".into()),
                    openai_regex: None,
                },
            })),
        );

        let resolved = resolve_grammar_constrained_sampling(&tool, true)
            .expect("grammar resolves")
            .expect("some grammar");
        assert_eq!(resolved.format, "lark");
        assert_eq!(resolved.input_property, "patch");

        let mut buffer = GrammarInputBuffer::default();
        let first = buffer.append("patch", "hello", false).expect("first").expect("delta");
        let second = buffer
            .append("patch", "hello \"world\"", true)
            .expect("second")
            .expect("delta");
        let combined = format!("{first}{second}");
        let parsed = parse(&combined).expect("valid json");
        assert_eq!(
            grammar_tool_input("edit", &parsed, "patch").expect("extracted"),
            "hello \"world\""
        );
    }
}
