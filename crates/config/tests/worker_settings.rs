//! Replays `crates/config/fixtures/worker-settings.json` against
//! `config::keys` and `config::trust`.

use std::fs;
use std::path::Path;

use config::keys;
use config::settings::{Settings, SettingsManager, migrate};
use ultron_json::{JsonMap, JsonValue};

use crate::common::TempDir;

fn fixture() -> JsonValue {
    ultron_json::parse(include_str!("../fixtures/worker-settings.json")).expect("fixture parses")
}

fn ok(value: JsonValue) -> JsonValue {
    let mut map = JsonMap::new();
    map.insert("value".into(), value);
    JsonValue::Object(map)
}

fn result(value: Result<JsonValue, String>) -> JsonValue {
    match value {
        Ok(val) => ok(val),
        Err(err) => {
            let mut map = JsonMap::new();
            map.insert("error".into(), JsonValue::from(err));
            JsonValue::Object(map)
        }
    }
}

fn rlm_json(settings: keys::RlmModelSettings) -> JsonValue {
    let mut out = JsonMap::new();
    for (key, value) in [
        ("frameModel", settings.frame_model),
        ("childModel", settings.child_model),
        ("frameThinking", settings.frame_thinking),
    ] {
        if let Some(val) = value {
            out.insert(key.into(), val.into());
        }
    }
    JsonValue::Object(out)
}

fn str_array(items: Vec<String>) -> JsonValue {
    JsonValue::Array(items.into_iter().map(JsonValue::from).collect())
}

fn worktree_json(settings: keys::WorktreeSettings) -> JsonValue {
    let mut out = JsonMap::new();
    if let Some(link) = settings.link {
        out.insert("link".into(), str_array(link));
    }
    if let Some(copy) = settings.copy {
        out.insert("copy".into(), str_array(copy));
    }
    if let Some(command) = settings.command {
        out.insert("command".into(), command.into());
    }
    JsonValue::Object(out)
}

fn retry_json(settings: keys::ProviderRetrySettings) -> JsonValue {
    let mut out = JsonMap::new();
    if let Some(timeout) = settings.timeout_ms {
        out.insert("timeoutMs".into(), timeout);
    }
    if let Some(retries) = settings.max_retries {
        out.insert("maxRetries".into(), retries);
    }
    out.insert("maxRetryDelayMs".into(), settings.max_retry_delay_ms);
    JsonValue::Object(out)
}

fn manager(dir: &Path, settings: &JsonValue) -> SettingsManager {
    let agent = dir.join("agent");
    fs::create_dir_all(&agent).unwrap();
    fs::write(agent.join("settings.json"), settings.to_string()).unwrap();
    SettingsManager::create(dir, &agent, false)
}

fn check_terminal_cases(mgr: &SettingsManager, case: &JsonValue, label: &str) {
    for terminal in case.get("terminal").unwrap().as_array().unwrap() {
        let env = terminal.get("env").unwrap().as_object().unwrap().clone();
        let var = move |key: &str| env.get(key).and_then(JsonValue::as_str).map(str::to_string);
        assert_eq!(
            ok(keys::show_hardware_cursor(mgr.settings(), &var).into()),
            *terminal.get("showHardwareCursor").unwrap(),
            "{label} {terminal}"
        );
        assert_eq!(
            ok(keys::clear_on_shrink(mgr.settings(), &var).into()),
            *terminal.get("clearOnShrink").unwrap(),
            "{label} {terminal}"
        );
    }
}

#[test]
fn worker_settings_getters_match_ts() {
    for case in fixture().get("getters").unwrap().as_array().unwrap() {
        let dir = TempDir::new("worker-get");
        let raw_settings = case.get("settings").unwrap();
        let label = raw_settings.to_string();
        let mgr = manager(dir.path(), raw_settings);
        let merged: Settings = migrate(raw_settings.as_object().unwrap().clone());

        let mut expected = case.get("rlmModelSettings").unwrap().clone();
        if let Some(child) = raw_settings
            .get("rlm")
            .and_then(|rlm| rlm.get("childModel"))
            .and_then(JsonValue::as_str)
            .filter(|model| model.starts_with("claude-code/"))
            && let Some(val) = expected.get_mut("value").and_then(JsonValue::as_object_mut)
        {
            val.insert("childModel".into(), JsonValue::from(child));
        }

        assert_eq!(ok(rlm_json(keys::rlm_model_settings(mgr.global_settings()))), expected, "{label}");
        assert_eq!(
            ok(keys::review_model(mgr.global_settings()).map_or(JsonValue::Null, JsonValue::from)),
            *case.get("reviewModel").unwrap(),
            "{label}"
        );
        assert_eq!(
            ok(worktree_json(keys::worktree_settings(mgr.settings()))),
            *case.get("worktreeSettings").unwrap(),
            "{label}"
        );
        assert_eq!(
            ok(retry_json(keys::provider_retry_settings(mgr.settings()))),
            *case.get("providerRetrySettings").unwrap(),
            "{label}"
        );
        assert_eq!(
            result(keys::http_idle_timeout_ms(mgr.settings()).map(JsonValue::from)),
            *case.get("httpIdleTimeoutMs").unwrap(),
            "{label}"
        );
        assert_eq!(
            result(keys::provider_request_options(&merged)),
            *case.get("providerRequestOptions").unwrap(),
            "{label}"
        );
        assert_eq!(
            result(keys::provider_request_options(mgr.settings())),
            *case.get("providerRequestOptions").unwrap(),
            "{label}"
        );
        assert_eq!(ok(mgr.transport()), *case.get("transport").unwrap(), "{label}");
        check_terminal_cases(&mgr, case, &label);
    }
}

pub fn layout(
    dir: &Path,
    fixture: &JsonValue,
    scenario: &JsonValue,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = fs::canonicalize(dir).unwrap();
    let agent = dir.join("agent");
    let cwd = dir.join("work").join("proj");
    fs::create_dir_all(&agent).unwrap();
    fs::create_dir_all(&cwd).unwrap();
    let mut global = fixture.get("global").unwrap().clone();
    if let Some(default) = scenario
        .get("defaultProjectTrust")
        .and_then(JsonValue::as_str)
        && let Some(map) = global.as_object_mut()
    {
        map.insert("defaultProjectTrust".into(), default.into());
    }
    fs::write(agent.join("settings.json"), global.to_string()).unwrap();
    if scenario.get("projectFiles") == Some(&JsonValue::Bool(true)) {
        fs::create_dir_all(cwd.join(".pi")).unwrap();
        fs::write(
            cwd.join(".pi/settings.json"),
            fixture.get("project").unwrap().to_string(),
        )
        .unwrap();
    }
    let trust = match scenario.get("trust").unwrap() {
        JsonValue::Null => None,
        JsonValue::String(val) if val == "parent-false" => {
            let mut map = JsonMap::new();
            map.insert(dir.join("work").display().to_string(), JsonValue::Bool(false));
            Some(JsonValue::Object(map))
        }
        decision => {
            let mut map = JsonMap::new();
            map.insert(cwd.display().to_string(), decision.clone());
            Some(JsonValue::Object(map))
        }
    };
    if let Some(trust) = trust {
        fs::write(agent.join("trust.json"), trust.to_string()).unwrap();
    }
    (cwd, agent)
}

fn compaction_json(mgr: &SettingsManager) -> JsonValue {
    let comp = mgr.settings().get("compaction");
    let mut out = JsonMap::new();
    out.insert("enabled".into(), mgr.compaction_enabled());
    out.insert(
        "reserveTokens".into(),
        comp.and_then(|obj| obj.get("reserveTokens"))
            .cloned()
            .unwrap_or_else(|| JsonValue::from(16_384)),
    );
    out.insert(
        "keepRecentTokens".into(),
        comp.and_then(|obj| obj.get("keepRecentTokens"))
            .cloned()
            .unwrap_or_else(|| JsonValue::from(20_000)),
    );
    JsonValue::Object(out)
}

#[test]
fn worker_project_trust_matches_ts() {
    let fixture = fixture();
    for scenario in fixture.get("trust").unwrap().as_array().unwrap() {
        let dir = TempDir::new("worker-trust");
        let home = dir.path().join("fakehome");
        fs::create_dir_all(&home).unwrap();
        let (cwd, agent) = layout(dir.path(), &fixture, scenario);
        let name = scenario.get("name").unwrap().as_str().unwrap();

        let trusted = config::trust::worker_project_trusted(&cwd, &agent, &home);
        assert_eq!(JsonValue::Bool(trusted), *scenario.get("trusted").unwrap(), "{name}");

        let mgr = SettingsManager::for_worker(&cwd, &agent, &home);
        assert_eq!(mgr.is_project_trusted(), trusted, "{name}");

        let settings = mgr.settings();
        assert_eq!(ok(compaction_json(&mgr)), *scenario.get("compaction").unwrap(), "{name}");
        assert_eq!(ok(mgr.retry_settings()), *scenario.get("retry").unwrap(), "{name}");
        assert_eq!(
            ok(mgr.default_provider().unwrap_or(JsonValue::Null)),
            *scenario.get("defaultProvider").unwrap(),
            "{name}"
        );
        assert_eq!(
            ok(mgr.default_model().unwrap_or(JsonValue::Null)),
            *scenario.get("defaultModel").unwrap(),
            "{name}"
        );
        assert_eq!(
            ok(settings
                .get("defaultThinkingLevel")
                .cloned()
                .unwrap_or(JsonValue::Null)),
            *scenario.get("defaultThinkingLevel").unwrap(),
            "{name}"
        );
        assert_eq!(
            result(keys::http_idle_timeout_ms(mgr.settings()).map(JsonValue::from)),
            *scenario.get("httpIdleTimeoutMs").unwrap(),
            "{name}"
        );
        assert_eq!(
            ok(keys::thinking_budgets(mgr.settings())
                .cloned()
                .unwrap_or(JsonValue::Null)),
            *scenario.get("thinkingBudgets").unwrap(),
            "{name}"
        );
        assert_eq!(ok(mgr.transport()), *scenario.get("transport").unwrap(), "{name}");
        assert_eq!(
            result(keys::provider_request_options(mgr.settings())),
            *scenario.get("providerRequestOptions").unwrap(),
            "{name}"
        );
        assert_eq!(
            ok(rlm_json(keys::rlm_model_settings(mgr.global_settings()))),
            *scenario.get("rlmModelSettings").unwrap(),
            "{name}"
        );
        assert_eq!(
            ok(keys::review_model(mgr.global_settings()).map_or(JsonValue::Null, JsonValue::from)),
            *scenario.get("reviewModel").unwrap(),
            "{name}"
        );
        assert_eq!(
            ok(worktree_json(keys::worktree_settings(mgr.settings()))),
            *scenario.get("worktreeSettings").unwrap(),
            "{name}"
        );
    }
}

#[test]
fn rlm_map_tokens_setting() {
    let dir = TempDir::new("rlm-map");
    let map_tokens = |value: JsonValue| {
        let mut rlm = JsonMap::new();
        rlm.insert("mapTokens".into(), value);
        let mut root = JsonMap::new();
        root.insert("rlm".into(), JsonValue::Object(rlm));
        keys::rlm_model_settings(manager(dir.path(), &JsonValue::Object(root)).global_settings())
            .map_tokens
    };
    assert_eq!(map_tokens(JsonValue::from(2_000_000)), Some(2_000_000));
    for none in [
        JsonValue::from("off"),
        JsonValue::from(0),
        JsonValue::from(1.5),
        JsonValue::from(-3),
        JsonValue::from("lots"),
        JsonValue::Bool(true),
    ] {
        assert_eq!(map_tokens(none.clone()), None, "{none}");
    }
    let empty = JsonValue::Object(JsonMap::new());
    assert_eq!(
        keys::rlm_model_settings(manager(dir.path(), &empty).global_settings()).map_tokens,
        None
    );
}

#[test]
fn rlm_race_models_setting() {
    let dir = TempDir::new("rlm-race");
    let race_models = |value: JsonValue| {
        let mut rlm = JsonMap::new();
        rlm.insert("raceModels".into(), value);
        let mut root = JsonMap::new();
        root.insert("rlm".into(), JsonValue::Object(rlm));
        keys::rlm_model_settings(manager(dir.path(), &JsonValue::Object(root)).global_settings())
            .race_models
    };
    let mixed =
        ultron_json::parse(r#"["anthropic/claude-opus-5"," openai/gpt-5 ","bogus","",3,"a/b c"]"#)
            .unwrap();
    assert_eq!(
        race_models(mixed),
        vec![
            "anthropic/claude-opus-5".to_string(),
            "openai/gpt-5".to_string()
        ]
    );
    assert!(race_models(JsonValue::from("anthropic/claude-opus-5")).is_empty());
    let empty = JsonValue::Object(JsonMap::new());
    assert!(
        keys::rlm_model_settings(manager(dir.path(), &empty).global_settings())
            .race_models
            .is_empty()
    );
}

#[test]
fn worktree_clove_plural_and_singular() {
    let plural = ultron_json::parse(r#"{"worktrees":{"clove":"always"}}"#)
        .unwrap()
        .as_object()
        .cloned()
        .unwrap();
    assert_eq!(keys::worktree_settings(&plural).clove.as_deref(), Some("always"));

    let singular = ultron_json::parse(r#"{"worktree":{"clove":"off"}}"#)
        .unwrap()
        .as_object()
        .cloned()
        .unwrap();
    assert_eq!(keys::worktree_settings(&singular).clove.as_deref(), Some("off"));
}
