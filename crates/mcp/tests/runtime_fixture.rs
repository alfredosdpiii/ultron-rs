//! Replays crates/mcp/fixtures/runtime.json, recorded from the TypeScript MCP extension by
//! generate-runtime.mjs.

use crate::common::{json_map, json_obj, parse_json};
use mcp::http::{SseItem, SseParser};
use mcp::resolve::{headers, value};
use mcp::results::{convert_mcp_result, is_mcp_app_resource, listed};
use mcp::runtime::{TransportSpec, transport_spec};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;
use ultron_json::{JsonMap, JsonValue};

fn fixture() -> &'static JsonValue {
    static FIXTURE: OnceLock<JsonValue> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/runtime.json");
        parse_json(&std::fs::read_to_string(path).unwrap())
    })
}

/// The fixture's variables are passed as the explicit env map, so the test does not mutate the
/// process environment.
fn env() -> HashMap<String, String> {
    fixture()
        .get("env")
        .unwrap()
        .as_object()
        .unwrap()
        .iter()
        .map(|(key, val)| (key.clone(), val.as_str().unwrap().into()))
        .collect()
}

fn outcome<T: Into<JsonValue>>(result: Result<T, String>) -> JsonValue {
    match result {
        Ok(val) => json_obj([("ok", val.into())]),
        Err(err) => json_obj([("err", JsonValue::from(err))]),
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
fn resolve_values_parity() {
    for case in fixture().get("resolveCases").unwrap().as_array().unwrap() {
        let raw = case.get("value").unwrap().as_str().unwrap();
        let got = outcome(value(raw, "thing", &env()));
        assert_eq!(got, expected(case), "{raw}");
    }
}

#[test]
fn resolve_headers_parity() {
    for case in fixture().get("headerCases").unwrap().as_array().unwrap() {
        let pairs: Vec<(String, String)> = case
            .get("headers")
            .unwrap()
            .as_object()
            .unwrap()
            .iter()
            .map(|(key, val)| (key.clone(), val.as_str().unwrap().into()))
            .collect();

        let got = outcome(headers(&pairs, "MCP server \"s\"", &env()).map(|res| match res {
            None => JsonValue::Null,
            Some(list) => JsonValue::Object(
                list.into_iter()
                    .map(|(key, val)| (key, JsonValue::String(val)))
                    .collect(),
            ),
        }));
        assert_eq!(got, expected(case), "{}", case.get("headers").unwrap());
    }
}

fn format_stdio_spec(spec: TransportSpec, config: &JsonMap) -> JsonValue {
    let TransportSpec::Stdio(opts) = spec else {
        panic!("stdio expected");
    };
    let mut out = JsonMap::new();
    out.insert("command".into(), JsonValue::from(opts.command));
    if opts.inherit_env == Some(false) {
        out.insert("inheritEnv".into(), JsonValue::Bool(false));
    }
    if config.contains_key("args") {
        let args = opts.args.into_iter().map(JsonValue::from).collect();
        out.insert("args".into(), JsonValue::Array(args));
    }
    out.insert(
        "cwd".into(),
        JsonValue::from(opts.cwd.unwrap().to_string_lossy().into_owned()),
    );
    let env_map = opts
        .env
        .into_iter()
        .map(|(key, val)| (key, JsonValue::String(val)))
        .collect();
    out.insert("env".into(), JsonValue::Object(env_map));
    out.insert("stderr".into(), JsonValue::from("pipe"));
    JsonValue::Object(out)
}

#[test]
fn stdio_transport_options_parity() {
    let data = fixture();
    let home = Path::new(data.get("home").unwrap().as_str().unwrap());
    for case in data.get("transportCases").unwrap().as_array().unwrap() {
        let config = case.get("config").unwrap().as_object().unwrap();
        let got = transport_spec("srv", config, Path::new("/proj/root"), home, &env())
            .map(|(spec, _)| format_stdio_spec(spec, config));
        assert_eq!(outcome(got), expected(case), "{}", case.get("config").unwrap());
    }
}

#[test]
fn convert_results_parity() {
    for case in fixture().get("convertCases").unwrap().as_array().unwrap() {
        let saved = RefCell::new(Vec::<JsonValue>::new());
        let failing = case.get("failing").unwrap().as_bool().unwrap();
        let save = |data: &[u8], ext: &str| -> Result<String, String> {
            if failing {
                return Err("disk full".into());
            }
            let mut list = saved.borrow_mut();
            list.push(json_obj([
                ("data", JsonValue::from(jsrt::base64::encode(data))),
                ("extension", JsonValue::from(ext)),
            ]));
            Ok(format!("/saved/{}{ext}", list.len()))
        };
        let out = convert_mcp_result(
            "srv",
            "tool",
            case.get("result").unwrap(),
            case.get("readable").unwrap().as_bool().unwrap(),
            &save,
        );
        assert_eq!(
            out,
            *case.get("out").unwrap(),
            "{}",
            case.get("result").unwrap()
        );
        assert_eq!(
            JsonValue::Array(saved.into_inner()),
            *case.get("saved").unwrap()
        );
    }
}

#[test]
fn app_resources_and_listing_parity() {
    let data = fixture();
    for case in data.get("appCases").unwrap().as_array().unwrap() {
        let item = case.get("item").unwrap();
        assert_eq!(
            JsonValue::Bool(is_mcp_app_resource(item)),
            *case.get("app").unwrap(),
            "{item}"
        );
    }
    for case in data.get("listedCases").unwrap().as_array().unwrap() {
        let got = listed("srv", case.get("item").unwrap());
        let want = case.get("out").unwrap();
        assert_eq!(&got, want);
        assert_eq!(got.to_string(), want.to_string());
    }
}

fn sse_item_to_json(item: SseItem) -> JsonValue {
    match item {
        SseItem::Id(id) => json_obj([("kind", JsonValue::from("id")), ("id", JsonValue::from(id))]),
        SseItem::Retry(millis) => json_obj([
            ("kind", JsonValue::from("retry")),
            ("ms", JsonValue::from(millis)),
        ]),
        SseItem::Event(event) => {
            let mut out = json_map([("kind", JsonValue::from("event"))]);
            if let Some(name) = event.event {
                out.insert("event".into(), JsonValue::from(name));
            }
            out.insert("data".into(), JsonValue::from(event.data));
            if let Some(id) = event.id {
                out.insert("id".into(), JsonValue::from(id));
            }
            JsonValue::Object(out)
        }
    }
}

#[test]
fn sse_parser_parity() {
    for case in fixture().get("sseCases").unwrap().as_array().unwrap() {
        let mut parser = SseParser::new(12);
        let mut events = Vec::new();
        let mut error = JsonValue::Null;
        let mut run = || -> Result<(), String> {
            for chunk in case.get("chunks").unwrap().as_array().unwrap() {
                events.extend(parser.feed(chunk.as_str().unwrap().as_bytes())?);
            }
            events.extend(parser.finish()?);
            Ok(())
        };
        if let Err(err) = run() {
            error = JsonValue::from(err);
        }

        let events: Vec<JsonValue> = events.into_iter().map(sse_item_to_json).collect();
        assert_eq!(
            json_obj([("events", JsonValue::Array(events)), ("error", error)]),
            json_obj([
                ("events", case.get("events").unwrap().clone()),
                ("error", case.get("error").unwrap().clone()),
            ]),
            "{}",
            case.get("chunks").unwrap()
        );
    }
}

#[test]
fn saved_binary_file_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let path = mcp::results::save_to_temp_file(b"\x00\x01", ".bin").unwrap();
    let meta = std::fs::metadata(&path).unwrap();
    let data = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    assert_eq!(data, b"\x00\x01");
    assert!(
        Path::new(&path)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("ultron-mcp-")
    );
}
