//! Unified TypeBox behavior tests for `ultron-jsonschema`.

use ultron_json::{JsonMap, JsonValue as Value, json_object, parse};

#[test]
fn tool_errors_cap_at_eight() {
    let mut properties = JsonMap::new();
    let mut args = JsonMap::new();
    for idx in 0..10 {
        let key = format!("p{idx}");
        properties.insert(key.clone(), json_object!("type" => "string", "minLength" => 3));
        args.insert(key, Value::from("x"));
    }
    let schema = json_object!("type" => "object", "properties" => Value::Object(properties));
    let error = jsonschema::prepare_tool_arguments("t", &schema, &args).unwrap_err();
    let lines = error.lines().filter(|line| line.starts_with("  - ")).count();
    assert_eq!(lines, 8, "{error}");
}

#[test]
fn tool_arguments_check_one_of() {
    let schema = parse(concat!(
        r#"{"type": "object", "properties": {"v": {"oneOf": ["#,
        r#"{"type": "string"}, {"type": "string", "minLength": 1}"#,
        r#"]}}}"#,
    ))
    .unwrap();
    let args = json_object!("v" => "ab");
    let error = jsonschema::prepare_tool_arguments("t", &schema, args.as_object().unwrap())
        .unwrap_err();
    assert!(
        error.contains("  - v: must match exactly one schema in oneOf"),
        "{error}"
    );
}

#[test]
fn required_error_names_first_missing() {
    let schema = parse(concat!(
        r#"{"type": "object", "required": ["o"], "#,
        r#""properties": {"o": {"type": "object", "required": ["a", "b"]}}}"#,
    ))
    .unwrap();
    let args = json_object!("o" => json_object!());
    let error = jsonschema::prepare_tool_arguments("t", &schema, args.as_object().unwrap())
        .unwrap_err();
    assert!(
        error.contains("  - o.a: must have required properties a, b"),
        "{error}"
    );
}

#[test]
fn time_format_rejects_multibyte_seconds() {
    assert!(!jsonschema::formats::matches("time", "00:00:0\u{e9}Z"));
    assert!(jsonschema::formats::matches("time", "00:00:00Z"));
    let schema = json_object!("type" => "string", "format" => "date-time");
    assert!(!jsonschema::check(&schema, &Value::from("2024-01-01T00:00:0\u{e9}")));
}

#[test]
fn meta_check_refuses_default() {
    assert_eq!(
        jsonschema::validate_json_schema(&json_object!("default" => 1), "$.contract"),
        Err(
            "Invalid JSON schema at $.contract.default: is not a supported JSON Schema keyword"
                .into()
        )
    );
}

#[test]
fn formats_and_patterns_are_checked() {
    let schema = parse(concat!(
        r#"{"type": "object", "properties": {"h": {"#,
        r#""type": "string", "format": "hostname", "pattern": "^a"}}}"#,
    ))
    .unwrap();
    assert_eq!(jsonschema::unchecked_keyword(&schema, "$"), None);
    assert!(jsonschema::check(&schema, &json_object!("h" => "a.example")));

    let errs = jsonschema::errors(&schema, &json_object!("h" => "b_"));
    let messages: Vec<&str> = errs.iter().map(|err| err.message.as_str()).collect();
    assert_eq!(
        messages,
        ["must match format \"hostname\"", "must match pattern \"^a\""]
    );

    let unevaluated =
        parse(r#"{"properties": {"a": {"unevaluatedProperties": false}}}"#).unwrap();
    assert_eq!(
        jsonschema::unchecked_keyword(&unevaluated, "$").as_deref(),
        Some("$.properties.a.unevaluatedProperties")
    );
}

#[test]
fn string_lengths_count_graphemes() {
    let schema = json_object!("type" => "string", "maxLength" => 1);
    assert!(jsonschema::check(&schema, &Value::from("e\u{301}")));
}

#[test]
fn limits_print_as_js_numbers() {
    let errs = jsonschema::errors(&json_object!("minimum" => 1e-7), &Value::from(0));
    assert_eq!(errs[0].message, "must be >= 1e-7");
}
