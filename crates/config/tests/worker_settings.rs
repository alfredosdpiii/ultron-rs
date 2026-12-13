//! Replays crates/config/fixtures/worker-settings.json (settings-manager.ts getters, session-worker.ts
//! `providerRequestOptions` and worker-settings.ts `workerProjectTrusted`, recorded by
//! fixtures/generate-worker-settings.mjs) against `config::keys` and `config::trust`.

use std::fs;
use std::path::Path;

use config::keys::{self, ProviderRetrySettings, RlmModelSettings, WorktreeSettings};
use config::settings::{Settings, SettingsManager, migrate};
use serde_json::{Map, Value, json};

fn fixture() -> Value {
    serde_json::from_str(include_str!("../fixtures/worker-settings.json")).expect("fixture parses")
}

fn ok(value: Value) -> Value {
    json!({ "value": value })
}

fn result(value: Result<Value, String>) -> Value {
    match value {
        Ok(v) => ok(v),
        Err(e) => json!({ "error": e }),
    }
}

fn rlm_json(s: RlmModelSettings) -> Value {
    let mut out = Map::new();
    for (key, value) in [
        ("frameModel", s.frame_model),
        ("childModel", s.child_model),
        ("frameThinking", s.frame_thinking),
    ] {
        if let Some(v) = value {
            out.insert(key.into(), v.into());
        }
    }
    Value::Object(out)
}

fn worktree_json(s: WorktreeSettings) -> Value {
    let mut out = Map::new();
    if let Some(link) = s.link {
        out.insert("link".into(), json!(link));
    }
    if let Some(copy) = s.copy {
        out.insert("copy".into(), json!(copy));
    }
    if let Some(command) = s.command {
        out.insert("command".into(), command.into());
    }
    Value::Object(out)
}

fn retry_json(s: ProviderRetrySettings) -> Value {
    let mut out = Map::new();
    if let Some(t) = s.timeout_ms {
        out.insert("timeoutMs".into(), t);
    }
    if let Some(r) = s.max_retries {
        out.insert("maxRetries".into(), r);
    }
    out.insert("maxRetryDelayMs".into(), s.max_retry_delay_ms);
    Value::Object(out)
}

fn manager(dir: &Path, settings: &Value) -> SettingsManager {
    let agent = dir.join("agent");
    fs::create_dir_all(&agent).unwrap();
    fs::write(agent.join("settings.json"), settings.to_string()).unwrap();
    SettingsManager::create(dir, &agent, false)
}

#[test]
fn config_worker_settings_getters_match_ts() {
    for case in fixture()["getters"].as_array().unwrap() {
        let dir = tempfile::tempdir().unwrap();
        let label = case["settings"].to_string();
        let m = manager(dir.path(), &case["settings"]);
        let merged: Settings = migrate(case["settings"].as_object().unwrap().clone());
        // Rust-only (wave 47): a claude-code child model is kept (its tool lanes run on the Claude subscription);
        // TypeScript dropped it.
        let mut expected = case["rlmModelSettings"].clone();
        if let Some(child) = case["settings"]["rlm"]["childModel"]
            .as_str()
            .filter(|m| m.starts_with("claude-code/"))
        {
            expected["value"]["childModel"] = json!(child);
        }
        assert_eq!(
            ok(rlm_json(keys::rlm_model_settings(m.global_settings()))),
            expected,
            "{label}"
        );
        assert_eq!(
            ok(keys::review_model(m.global_settings()).map_or(Value::Null, Value::from)),
            case["reviewModel"],
            "{label}"
        );
        assert_eq!(
            ok(worktree_json(keys::worktree_settings(m.settings()))),
            case["worktreeSettings"],
            "{label}"
        );
        assert_eq!(
            ok(retry_json(keys::provider_retry_settings(m.settings()))),
            case["providerRetrySettings"],
            "{label}"
        );
        assert_eq!(
            result(keys::http_idle_timeout_ms(m.settings()).map(Value::from)),
            case["httpIdleTimeoutMs"],
            "{label}"
        );
        assert_eq!(
            result(keys::provider_request_options(&merged)),
            case["providerRequestOptions"],
            "{label}"
        );
        assert_eq!(
            result(keys::provider_request_options(m.settings())),
            case["providerRequestOptions"],
            "{label}"
        );
        assert_eq!(ok(m.transport()), case["transport"], "{label}");
        for terminal in case["terminal"].as_array().unwrap() {
            let env = terminal["env"].as_object().unwrap().clone();
            let var = move |key: &str| env.get(key).and_then(Value::as_str).map(str::to_string);
            assert_eq!(
                ok(keys::show_hardware_cursor(m.settings(), &var).into()),
                terminal["showHardwareCursor"],
                "{label} {terminal}"
            );
            assert_eq!(
                ok(keys::clear_on_shrink(m.settings(), &var).into()),
                terminal["clearOnShrink"],
                "{label} {terminal}"
            );
        }
    }
}

/// Lays out one trust scenario: `<dir>/agent` (settings, trust.json) and `<dir>/work/proj` (with `.pi/settings.json`).
pub fn layout(dir: &Path, fixture: &Value, scenario: &Value) -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = fs::canonicalize(dir).unwrap();
    let agent = dir.join("agent");
    let cwd = dir.join("work").join("proj");
    fs::create_dir_all(&agent).unwrap();
    fs::create_dir_all(&cwd).unwrap();
    let mut global = fixture["global"].clone();
    if let Some(default) = scenario["defaultProjectTrust"].as_str() {
        global["defaultProjectTrust"] = default.into();
    }
    fs::write(agent.join("settings.json"), global.to_string()).unwrap();
    if scenario["projectFiles"] == true {
        fs::create_dir_all(cwd.join(".pi")).unwrap();
        fs::write(cwd.join(".pi/settings.json"), fixture["project"].to_string()).unwrap();
    }
    let trust = match &scenario["trust"] {
        Value::Null => None,
        Value::String(s) if s == "parent-false" => Some(json!({ dir.join("work").display().to_string(): false })),
        decision => Some(json!({ cwd.display().to_string(): decision })),
    };
    if let Some(trust) = trust {
        fs::write(agent.join("trust.json"), trust.to_string()).unwrap();
    }
    (cwd, agent)
}

#[test]
fn config_worker_project_trust_decides_which_settings_apply_like_ts() {
    let fixture = fixture();
    for scenario in fixture["trust"].as_array().unwrap() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("fakehome");
        fs::create_dir_all(&home).unwrap();
        let (cwd, agent) = layout(dir.path(), &fixture, scenario);
        let name = scenario["name"].as_str().unwrap();
        let trusted = config::trust::worker_project_trusted(&cwd, &agent, &home);
        assert_eq!(Value::Bool(trusted), scenario["trusted"], "{name}");
        let m = SettingsManager::for_worker(&cwd, &agent, &home);
        assert_eq!(m.is_project_trusted(), trusted, "{name}");
        let s = m.settings();
        let compaction = json!({
            "enabled": m.compaction_enabled(),
            "reserveTokens": s["compaction"].get("reserveTokens").cloned().unwrap_or(json!(16384)),
            "keepRecentTokens": s["compaction"].get("keepRecentTokens").cloned().unwrap_or(json!(20000)),
        });
        assert_eq!(ok(compaction), scenario["compaction"], "{name}");
        assert_eq!(ok(m.retry_settings()), scenario["retry"], "{name}");
        assert_eq!(
            ok(m.default_provider().unwrap_or(Value::Null)),
            scenario["defaultProvider"],
            "{name}"
        );
        assert_eq!(
            ok(m.default_model().unwrap_or(Value::Null)),
            scenario["defaultModel"],
            "{name}"
        );
        assert_eq!(
            ok(s.get("defaultThinkingLevel").cloned().unwrap_or(Value::Null)),
            scenario["defaultThinkingLevel"],
            "{name}"
        );
        assert_eq!(
            result(keys::http_idle_timeout_ms(m.settings()).map(Value::from)),
            scenario["httpIdleTimeoutMs"],
            "{name}"
        );
        assert_eq!(
            ok(keys::thinking_budgets(m.settings()).cloned().unwrap_or(Value::Null)),
            scenario["thinkingBudgets"],
            "{name}"
        );
        assert_eq!(ok(m.transport()), scenario["transport"], "{name}");
        assert_eq!(
            result(keys::provider_request_options(m.settings())),
            scenario["providerRequestOptions"],
            "{name}"
        );
        assert_eq!(
            ok(rlm_json(keys::rlm_model_settings(m.global_settings()))),
            scenario["rlmModelSettings"],
            "{name}"
        );
        assert_eq!(
            ok(keys::review_model(m.global_settings()).map_or(Value::Null, Value::from)),
            scenario["reviewModel"],
            "{name}"
        );
        assert_eq!(
            ok(worktree_json(keys::worktree_settings(m.settings()))),
            scenario["worktreeSettings"],
            "{name}"
        );
    }
}

/// `rlm.mapTokens`: a positive integer is the cap; unset, `"off"` and anything else is none.
#[test]
fn config_rlm_map_tokens_setting() {
    let dir = tempfile::tempdir().unwrap();
    let map_tokens = |value: Value| {
        keys::rlm_model_settings(manager(dir.path(), &json!({"rlm": {"mapTokens": value}})).global_settings())
            .map_tokens
    };
    assert_eq!(map_tokens(json!(2_000_000)), Some(2_000_000));
    for none in [
        json!("off"),
        json!(0),
        json!(1.5),
        json!(-3),
        json!("lots"),
        json!(true),
    ] {
        assert_eq!(map_tokens(none.clone()), None, "{none}");
    }
    assert_eq!(
        keys::rlm_model_settings(manager(dir.path(), &json!({})).global_settings()).map_tokens,
        None
    );
}

/// `rlm.raceModels`: an array of `provider/model` refs; invalid entries are dropped, anything else is none.
#[test]
fn config_rlm_race_models_setting() {
    let dir = tempfile::tempdir().unwrap();
    let race_models = |value: Value| {
        keys::rlm_model_settings(manager(dir.path(), &json!({"rlm": {"raceModels": value}})).global_settings())
            .race_models
    };
    assert_eq!(
        race_models(json!([
            "anthropic/claude-opus-5",
            " openai/gpt-5 ",
            "bogus",
            "",
            3,
            "a/b c"
        ])),
        vec!["anthropic/claude-opus-5".to_string(), "openai/gpt-5".to_string()]
    );
    assert!(race_models(json!("anthropic/claude-opus-5")).is_empty());
    assert!(
        keys::rlm_model_settings(manager(dir.path(), &json!({})).global_settings())
            .race_models
            .is_empty()
    );
}

#[test]
fn worktree_clove_setting_reads_plural_and_singular_keys() {
    let plural = json!({ "worktrees": { "clove": "always" } })
        .as_object()
        .cloned()
        .unwrap();
    assert_eq!(keys::worktree_settings(&plural).clove.as_deref(), Some("always"));

    let singular = json!({ "worktree": { "clove": "off" } }).as_object().cloned().unwrap();
    assert_eq!(keys::worktree_settings(&singular).clove.as_deref(), Some("off"));
}
