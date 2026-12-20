//! Replays crates/mcp/fixtures/validation.json, recorded from TypeScript by
//! generate-validation.mjs: `prepareToolArguments` against the `mcp` gateway's schema, V8's
//! `JSON.parse` messages, and the gateway's reply to an `args` string that is not a JSON object.

use crate::common::{json_map, json_obj, parse_json, tempdir};
use mcp::gateway::{Gateway, GatewayOptions, gateway_parameters};
use std::path::Path;
use std::sync::OnceLock;
use ultron_json::JsonValue;

fn fixture() -> &'static JsonValue {
    static FIXTURE: OnceLock<JsonValue> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/validation.json");
        parse_json(&std::fs::read_to_string(path).unwrap())
    })
}

fn outcome<T: Into<JsonValue>>(result: Result<T, String>) -> JsonValue {
    match result {
        Ok(value) => json_obj([("ok", value.into())]),
        Err(error) => json_obj([("err", JsonValue::from(error))]),
    }
}

fn expected(case: &JsonValue) -> JsonValue {
    match case.get("ok") {
        Some(ok) => json_obj([("ok", ok.clone())]),
        None => json_obj([(
            "err",
            case.get("err").cloned().unwrap_or(JsonValue::Null),
        )]),
    }
}

#[test]
fn gateway_schema_parity() {
    assert_eq!(gateway_parameters(), *fixture().get("parameters").unwrap());
}

#[test]
fn prepare_tool_args_parity() {
    for case in fixture().get("prepared").unwrap().as_array().unwrap() {
        let params = case.get("params").unwrap();
        let got = jsonschema::prepare_tool_arguments(
            "mcp",
            &gateway_parameters(),
            params.as_object().unwrap(),
        );
        assert_eq!(outcome(got.map(JsonValue::Object)), expected(case), "{params}");
    }
}

#[test]
fn json_parse_messages_v8() {
    for case in fixture().get("parse").unwrap().as_array().unwrap() {
        let input = case.get("input").unwrap().as_str().unwrap();
        assert_eq!(outcome(jsrt::json::parse(input)), expected(case), "{input:?}");
    }
}

#[test]
fn invalid_args_strings_parity() {
    let dir = tempdir();
    let entry = mcp::config::ServerEntry {
        name: "s".into(),
        config: json_map([("command", JsonValue::from("x"))]),
        source: "test".into(),
        scope: mcp::config::Scope::Global,
    };
    let gateway = Gateway::new(GatewayOptions {
        agent_dir: dir.path().to_path_buf(),
        servers: Some(vec![entry]),
        ..GatewayOptions::default()
    });
    for case in fixture().get("gateway").unwrap().as_array().unwrap() {
        let args = case.get("args").unwrap();
        let params = json_map([("tool", JsonValue::from("t")), ("args", args.clone())]);
        let result = gateway.execute(&params, None).unwrap();
        assert_eq!(
            Gateway::text_of(&result),
            case.get("text").unwrap().as_str().unwrap(),
            "{args}"
        );
        assert_eq!(
            result.get("details"),
            case.get("details"),
            "{args}"
        );
    }
}

#[test]
fn required_and_enum_parity() {
    let data = fixture();
    let schemas = data.get("schemas").unwrap().as_array().unwrap();
    for case in data.get("schemaCases").unwrap().as_array().unwrap() {
        let schema = &schemas[case.get("schema").unwrap().as_u64().unwrap() as usize];
        let params = case.get("params").unwrap();
        let got = jsonschema::prepare_tool_arguments("probe", schema, params.as_object().unwrap());
        assert_eq!(
            outcome(got.map(JsonValue::Object)),
            expected(case),
            "{params}"
        );
    }
}

#[test]
fn formats_match_typebox() {
    for case in fixture().get("formatCases").unwrap().as_array().unwrap() {
        let format = case.get("format").unwrap().as_str().unwrap();
        let value = case.get("value").unwrap().as_str().unwrap();
        assert_eq!(
            jsonschema::formats::matches(format, value),
            case.get("ok") == Some(&JsonValue::Bool(true)),
            "{format} {value:?}"
        );
    }
}

#[test]
fn patterns_match_ecmascript() {
    for case in fixture().get("patternCases").unwrap().as_array().unwrap() {
        let pattern = case.get("pattern").unwrap().as_str().unwrap();
        let value = case.get("value").unwrap().as_str().unwrap();
        let schema = json_obj([
            ("type", JsonValue::from("object")),
            (
                "properties",
                json_obj([(
                    "v",
                    json_obj([
                        ("type", JsonValue::from("string")),
                        ("pattern", JsonValue::from(pattern)),
                    ]),
                )]),
            ),
        ]);
        let params = json_map([("v", JsonValue::from(value))]);
        let got = jsonschema::prepare_tool_arguments("probe", &schema, &params);
        assert_eq!(
            got.is_ok(),
            case.get("ok") == Some(&JsonValue::Bool(true)),
            "{pattern} {value:?}"
        );
        if let Err(error) = got {
            assert_eq!(
                error.split('\n').nth(1),
                case.get("err").and_then(JsonValue::as_str),
                "{pattern} {value:?}"
            );
        }
    }
}
