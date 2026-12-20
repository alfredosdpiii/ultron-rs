//! Replays crates/mcp/fixtures/config.json (recorded from the TypeScript mcp.json validation and
//! loading) and ports packages/mcp/test/content.test.ts.

use crate::common::{json_obj, parse_json, pretty_json, tempdir};
use mcp::config::{
    load_config, mcp_namespace, normalize_adapter_server_config, tool_exposure,
    validate_server_config,
};
use mcp::content::to_llm_content;
use std::path::Path;
use ultron_json::JsonValue;

fn fixture() -> JsonValue {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/config.json");
    parse_json(&std::fs::read_to_string(path).unwrap())
}

fn text(value: &JsonValue) -> String {
    value.to_string()
}

#[test]
fn config_validation_parity() {
    for case in fixture().get("validate").unwrap().as_array().unwrap() {
        let name = case.get("name").unwrap().as_str().unwrap();
        let raw = case.get("raw").unwrap();
        let actual = match validate_server_config(name, raw) {
            Ok(config) => JsonValue::Object(config),
            Err(error) => JsonValue::String(error),
        };
        assert_eq!(
            text(&actual),
            text(case.get("result").unwrap()),
            "{}",
            text(raw)
        );
    }
}

#[test]
fn adapter_normalization_parity() {
    for case in fixture().get("normalize").unwrap().as_array().unwrap() {
        let raw = case.get("raw").unwrap();
        let actual = normalize_adapter_server_config(raw, case.get("defaults").unwrap());
        assert_eq!(
            text(&actual),
            text(case.get("result").unwrap()),
            "{}",
            text(raw)
        );
    }
}

#[test]
fn tool_exposure_and_namespace() {
    let data = fixture();
    for case in data.get("exposure").unwrap().as_array().unwrap() {
        let config = case.get("config").unwrap().as_object().unwrap();
        assert_eq!(
            tool_exposure(config, case.get("tool").unwrap().as_str().unwrap()),
            case.get("result").unwrap().as_str().unwrap(),
            "{}",
            text(case)
        );
    }
    for case in data.get("namespace").unwrap().as_array().unwrap() {
        assert_eq!(
            mcp_namespace(case.get("name").unwrap().as_str().unwrap()),
            case.get("result").unwrap().as_str().unwrap()
        );
    }
}

#[test]
fn config_merges_global_and_project() {
    for case in fixture().get("loads").unwrap().as_array().unwrap() {
        let dir = tempdir();
        let root = dir.path().to_string_lossy().to_string();
        let agent = dir.path().join("agent");
        let cwd = dir.path().join("project");
        std::fs::create_dir_all(&agent).unwrap();
        std::fs::create_dir_all(cwd.join(".pi")).unwrap();

        for (key, path) in [
            ("global", agent.join("mcp.json")),
            ("project", cwd.join(".pi/mcp.json")),
        ] {
            if let Some(content) = case.get(key) {
                std::fs::write(path, pretty_json(content)).unwrap();
            }
        }

        let loaded = load_config(&agent, &cwd, case.get("trusted") == Some(&JsonValue::Bool(true)));
        let servers: Vec<JsonValue> = loaded
            .servers
            .iter()
            .map(|server| {
                json_obj([
                    ("name", JsonValue::from(server.name.as_str())),
                    ("config", JsonValue::Object(server.config.clone())),
                    ("source", JsonValue::from(server.source.as_str())),
                    ("scope", JsonValue::from(server.scope.as_str())),
                ])
            })
            .collect();
        let actual = json_obj([
            ("servers", JsonValue::Array(servers)),
            (
                "errors",
                JsonValue::Array(
                    loaded
                        .errors
                        .iter()
                        .map(|err| JsonValue::from(err.as_str()))
                        .collect(),
                ),
            ),
        ]);

        let mut expected = case.get("result").unwrap().clone();
        if let Some(result) = expected.as_object_mut() {
            result.remove("autoEnableCodemode");
        }
        let actual = text(&actual).replace(&root, "$ROOT");
        assert_eq!(actual, text(&expected));
    }
}

#[test]
fn config_reports_unparsable_files() {
    let dir = tempdir();
    std::fs::write(dir.path().join("mcp.json"), "{ not json").unwrap();
    let loaded = load_config(dir.path(), dir.path(), false);
    assert!(loaded.servers.is_empty());
    assert_eq!(loaded.errors.len(), 1);
    assert!(loaded.errors[0].starts_with(&format!(
        "{}: ",
        dir.path().join("mcp.json").display()
    )));
}

#[test]
fn content_converts_blocks() {
    let result = parse_json(
        r#"{ "content": [
            { "type": "text", "text": "hello", "annotations": { "priority": 1 } },
            { "type": "image", "data": "aW1n", "mimeType": "image/png", "_meta": { "x": 1 } },
            { "type": "audio", "data": "YXVk", "mimeType": "audio/wav" },
            { "type": "resource_link", "uri": "file:///a.txt", "name": "a.txt" },
            { "type": "resource", "resource": { "uri": "file:///b.txt", "text": "inline" } },
            { "type": "resource", "resource": { "uri": "file:///c.png", "mimeType": "image/png", "blob": "Yw==" } },
            { "type": "resource", "resource": { "uri": "file:///d.bin", "blob": "ZA==" } },
            { "type": "video" }
        ]}"#,
    );
    let expected = parse_json(
        r#"[
            { "type": "text", "text": "hello" },
            { "type": "image", "data": "aW1n", "mimeType": "image/png" },
            { "type": "text", "text": "[audio audio/wav omitted]" },
            { "type": "text", "text": "a.txt: file:///a.txt" },
            { "type": "text", "text": "inline" },
            { "type": "image", "data": "Yw==", "mimeType": "image/png" },
            { "type": "text", "text": "[binary resource file:///d.bin (unknown type) omitted]" },
            { "type": "text", "text": "[unsupported MCP content video]" }
        ]"#,
    );
    assert_eq!(
        JsonValue::Array(to_llm_content(&result)),
        expected
    );
}

#[test]
fn content_structured_fallback() {
    assert_eq!(
        to_llm_content(&parse_json(r#"{ "content": [], "structuredContent": { "n": 1 } }"#)),
        vec![json_obj([
            ("type", JsonValue::from("text")),
            ("text", JsonValue::from("{\n  \"n\": 1\n}")),
        ])]
    );
    assert_eq!(
        to_llm_content(&parse_json(
            r#"{ "content": [{ "type": "text", "text": "n=1" }], "structuredContent": { "n": 1 } }"#
        )),
        vec![json_obj([
            ("type", JsonValue::from("text")),
            ("text", JsonValue::from("n=1")),
        ])]
    );
}
