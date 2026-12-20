//! Replays `crates/config/fixtures/settings-keys.json` against `config::keys`.

use std::fs;
use std::path::Path;

use config::keys::{self, CapabilityOverrides};
use config::settings::SettingsManager;
use ultron_json::{JsonMap, JsonNumber, JsonValue};

use crate::common::TempDir;

fn fixture() -> JsonValue {
    ultron_json::parse(include_str!("../fixtures/settings-keys.json")).expect("fixture parses")
}

fn ok(value: JsonValue) -> JsonValue {
    let mut map = JsonMap::new();
    map.insert("value".into(), value);
    JsonValue::Object(map)
}

fn err_obj(message: String) -> JsonValue {
    let mut map = JsonMap::new();
    map.insert("error".into(), JsonValue::from(message));
    JsonValue::Object(map)
}

fn overrides_json(overrides: CapabilityOverrides) -> JsonValue {
    let mut out = JsonMap::new();
    if let Some(images) = overrides.images {
        out.insert("images".into(), images.map_or(JsonValue::Null, JsonValue::from));
    }
    if let Some(true_color) = overrides.true_color {
        out.insert("trueColor".into(), true_color.into());
    }
    if let Some(hyperlinks) = overrides.hyperlinks {
        out.insert("hyperlinks".into(), hyperlinks.into());
    }
    JsonValue::Object(out)
}

fn js_timeout_value(timeout: f64) -> JsonValue {
    JsonNumber::from_f64(timeout).map_or(JsonValue::Null, |num| match num.as_f64() {
        Some(val) if val.fract() == 0.0 && val.abs() < 9.0e15 => JsonValue::from(val as i64),
        _ => JsonValue::Number(num),
    })
}

#[test]
fn settings_keys_getters_match_ts() {
    let home = Path::new("<home>");
    for case in fixture().get("cases").unwrap().as_array().unwrap() {
        let settings = case.get("settings").unwrap().as_object().unwrap();
        let label = case.get("settings").unwrap().to_string();
        let text = |val: Option<String>| val.map_or(JsonValue::Null, JsonValue::from);
        assert_eq!(
            ok(text(keys::shell_path(settings, home))),
            *case.get("shellPath").unwrap(),
            "{label}"
        );
        assert_eq!(
            ok(text(keys::shell_command_prefix(settings))),
            *case.get("shellCommandPrefix").unwrap(),
            "{label}"
        );
        assert_eq!(
            ok(keys::thinking_budgets(settings).cloned().unwrap_or(JsonValue::Null)),
            *case.get("thinkingBudgets").unwrap(),
            "{label}"
        );
        let timeout = match keys::websocket_connect_timeout_ms(settings) {
            Ok(val) => ok(val.map_or(JsonValue::Null, js_timeout_value)),
            Err(err) => err_obj(err),
        };
        assert_eq!(timeout, *case.get("websocketConnectTimeoutMs").unwrap(), "{label}");
        assert_eq!(
            ok(overrides_json(keys::terminal_capability_overrides(settings))),
            *case.get("terminalCapabilityOverrides").unwrap(),
            "{label}"
        );
        assert_eq!(
            ok(keys::code_block_indent(settings).into()),
            *case.get("codeBlockIndent").unwrap(),
            "{label}"
        );
        let warnings = case.get("warnings").unwrap().get("value").unwrap();
        assert_eq!(
            keys::anthropic_extra_usage_warning(settings),
            warnings.get("anthropicExtraUsage") != Some(&JsonValue::Bool(false)),
            "{label}"
        );
    }
}

#[test]
fn last_changelog_version_writes_global() {
    for case in fixture().get("writes").unwrap().as_array().unwrap() {
        let dir = TempDir::new("changelog");
        let (agent, cwd) = (dir.path().join("agent"), dir.path().join("cwd"));
        fs::create_dir_all(&agent).unwrap();
        fs::create_dir_all(cwd.join(".pi")).unwrap();
        let before = case.get("before").unwrap();
        if !before.is_null() {
            fs::write(agent.join("settings.json"), before.to_string()).unwrap();
        }
        fs::write(cwd.join(".pi/settings.json"), r#"{"lastChangelogVersion":"9.9.9"}"#).unwrap();

        let mut manager = SettingsManager::create(&cwd, &agent, true);
        let seen = manager
            .last_changelog_version()
            .map_or(JsonValue::Null, JsonValue::from);
        assert_eq!(seen, *case.get("seen").unwrap());

        manager.set_last_changelog_version("1.2.3");
        let after = manager
            .last_changelog_version()
            .map_or(JsonValue::Null, JsonValue::from);
        assert_eq!(after, *case.get("after").unwrap());

        assert_eq!(
            fs::read_to_string(agent.join("settings.json")).unwrap(),
            case.get("global").unwrap().as_str().unwrap()
        );
        assert_eq!(
            fs::read_to_string(cwd.join(".pi/settings.json")).unwrap(),
            case.get("project").unwrap().as_str().unwrap()
        );
    }
}
