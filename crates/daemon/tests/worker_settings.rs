//! Replays `fixtures/worker-settings.json` (recorded by `fixtures/generate-worker-settings.mjs` from the TypeScript
//! worker-settings.ts and session-control-provider.ts) against `daemon::worker_settings`, in temp profile directories.

use crate::common::JsonExt;
use config::settings::SettingsManager;
use daemon::worker_settings::{self, Live};
use ultron_json::JsonValue as Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

fn fixture() -> Value {
    ultron_json::parse(include_str!("../fixtures/worker-settings.json")).unwrap()
}

/// A case's profile and project directories with its files (as the generator lays them out).
fn dirs(root: &Path, case: usize, files: &Value) -> (PathBuf, PathBuf) {
    let base = root.join(format!("case-{case}"));
    let (agent, cwd) = (base.join("agent"), base.join("project"));
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::create_dir_all(cwd.join(".pi")).unwrap();
    if let Some(raw) = files.at("raw").as_str() {
        std::fs::write(agent.join("settings.json"), raw).unwrap();
    } else if !files.at("global").is_null() {
        std::fs::write(agent.join("settings.json"), files.at("global").to_string()).unwrap();
    }
    if !files.at("project").is_null() {
        std::fs::write(cwd.join(".pi/settings.json"), files.at("project").to_string()).unwrap();
    }
    if let Some(trust) = files.at("trust").as_array() {
        let updates: Vec<config::trust::TrustUpdate> = trust
            .iter()
            .map(|t| config::trust::TrustUpdate {
                path: match t.at("path").as_str().unwrap() {
                    "." => cwd.clone(),
                    ".." => base.clone(),
                    other => PathBuf::from(other),
                },
                decision: t.at("decision").as_bool(),
            })
            .collect();
        config::trust::ProjectTrustStore::new(&agent)
            .set_many(&updates)
            .unwrap();
    }
    (agent, cwd)
}

fn normalized(value: Value, root: &Path) -> Value {
    let text = value.to_string().replace(&root.display().to_string(), "<root>");
    ultron_json::parse(&text).unwrap()
}

fn env_of(case: &Value) -> HashMap<String, String> {
    case.as_object().map_or_default(|m| {
        m.iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
            .collect()
    })
}

/// Rust-only: a claude-code sub-agent model is kept (its tool lanes run on the Claude subscription), where
/// TypeScript refused or dropped it. Whether the fixture's `key = value` is such a model.
fn claude_code_child(key: &str, value: &Value) -> bool {
    matches!(key, "rlm.childModel" | "claudeCode.ultronChildModel")
        && value.as_str().is_some_and(|v| v.trim().starts_with("claude-code/"))
}

#[test]
fn daemon_worker_settings_read_matches_typescript() {
    let tmp = crate::common::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    for (index, case) in fixture().at("reads").as_array().unwrap().iter().enumerate() {
        let name = case.at("name").as_str().unwrap();
        let (agent, cwd) = dirs(&root, index + 1, case.at("files"));
        let settings = SettingsManager::create(&cwd, &agent, case.at("projectTrusted").as_bool() == Some(true));
        let live = Live {
            compaction: case.at("live").at("compaction").as_bool() == Some(true),
            retry: case.at("live").at("retry").as_bool() == Some(true),
            steering_mode: case.at("live").at("steeringMode").as_str().unwrap().into(),
            follow_up_mode: case.at("live").at("followUpMode").as_str().unwrap().into(),
        };
        let env = env_of(case.at("env"));
        let read = worker_settings::read(&settings, &live, &cwd, &agent, &|name| env.get(name).cloned()).unwrap();
        let mut expected = case.at("read").clone();
        if let Some(vals) = expected.get_mut("values") {
            vals.set("observer.model", Value::Null);
        }
        let child = case.at("files").at("global").at("rlm").at("childModel");
        if claude_code_child("rlm.childModel", child)
            && let Some(vals) = expected.get_mut("values")
        {
            vals.set("rlm.childModel", json!(child.as_str().unwrap().trim()));
        }
        assert_eq!(normalized(read, &root), expected, "{name}");
    }
}

#[test]
fn daemon_worker_settings_apply_matches_typescript() {
    let tmp = crate::common::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    for (index, case) in fixture().at("applies").as_array().unwrap().iter().enumerate() {
        let name = case.at("name").as_str().unwrap();
        let (agent, cwd) = dirs(&root, index + 1, case.at("files"));
        let mut settings = SettingsManager::create(&cwd, &agent, false);
        let model = (
            case.at("model").at("provider").as_str().unwrap(),
            case.at("model").at("id").as_str().unwrap(),
        );
        for step in case.at("steps").as_array().unwrap() {
            let key = step.at("key").as_str().unwrap();
            let label = format!("{name}: {key} = {}", step.at("value"));
            if claude_code_child(key, step.at("value")) {
                // Saved, as any provider/model; then the fixture's file (which kept the old value) is put back so its
                // later steps start where TypeScript's did.
                worker_settings::apply(&mut settings, key, step.at("value"), Some(model))
                    .unwrap_or_else(|e| panic!("{label}: {e}"));
                let text = std::fs::read_to_string(agent.join("settings.json")).unwrap();
                let (section, field) = key.split_once('.').unwrap();
                assert_eq!(
                    ultron_json::parse(&text).unwrap().at(section).at(field),
                    step.at("value"),
                    "{label}"
                );
                let previous = step.at("file").at(section).at(field);
                worker_settings::apply(&mut settings, key, previous, Some(model)).unwrap();
                let text = std::fs::read_to_string(agent.join("settings.json")).unwrap();
                assert_eq!(
                    &ultron_json::parse(&text).unwrap(),
                    step.at("file"),
                    "{label}: restored"
                );
                continue;
            }
            let outcome = worker_settings::apply(&mut settings, key, step.at("value"), Some(model));
            match outcome {
                Ok((applied, changes)) => {
                    assert_eq!(&json!({"applied": applied.name()}), step.at("result"), "{label}");
                    let live: Vec<String> = changes.iter().map(daemon::worker_settings::Change::describe).collect();
                    assert_eq!(&json!(live), step.at("live"), "{label}");
                }
                Err(error) => {
                    assert_eq!(Some(error.as_str()), step.at("error").as_str(), "{label}");
                    assert_eq!(step.at("live"), &json!([]), "{label}");
                }
            }
            let text = std::fs::read_to_string(agent.join("settings.json")).unwrap();
            let file = ultron_json::parse(&text).unwrap_or(Value::String(text));
            assert_eq!(&normalized(file, &root), step.at("file"), "{label}: settings.json");
        }
    }
}

#[test]
fn daemon_worker_settings_model_env_overrides_match_typescript() {
    for case in fixture().at("envOverrides").as_array().unwrap() {
        let env = env_of(case.at("env"));
        let overrides = worker_settings::model_env_overrides(&|name| env.get(name).cloned());
        assert_eq!(&Value::Object(overrides), case.at("overrides"), "{}", case.at("env"));
    }
}

#[test]
fn daemon_worker_settings_debug_environment_redacts_like_typescript() {
    for case in fixture().at("debugEnvironments").as_array().unwrap() {
        let env = env_of(case.at("env"));
        let shown = worker_settings::debug_environment(env);
        // Key order is part of the contract (`/debug` prints the object as is).
        let keys: Vec<&String> = shown.keys().collect();
        let expected: Vec<&String> = case.at("environment").as_object().unwrap().keys().collect();
        assert_eq!(keys, expected);
        assert_eq!(&Value::Object(shown), case.at("environment"));
    }
}

#[test]
fn daemon_worker_settings_debug_environment_sorts_like_locale_compare() {
    // `["PI_AB", "PI_A_B", "PI_A1", "PI_Ab", "PI_ab"].sort((a, b) => a.localeCompare(b))` in Node.
    let vars = ["PI_AB", "PI_A_B", "PI_A1", "PI_Ab", "PI_ab"].map(|n| (n.to_string(), "v".to_string()));
    let shown = worker_settings::debug_environment(vars);
    let keys: Vec<&str> = shown.keys().map(String::as_str).collect();
    assert_eq!(keys, ["PI_A_B", "PI_A1", "PI_ab", "PI_Ab", "PI_AB"]);
}

#[test]
fn daemon_worker_settings_invalid_idle_timeout_prints_like_string_of_value() {
    // `String([1, null])` is "1," and `String(-1.0)` is "-1" (serde printed "[1,null]"-style "1,null" and "-1.0").
    for (setting, shown) in [(json!([1, null]), "1,"), (json!(-1.0), "-1")] {
        let tmp = crate::common::tempdir().unwrap();
        let (cwd, agent) = (tmp.path().join("cwd"), tmp.path().join("agent"));
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&agent).unwrap();
        std::fs::write(
            agent.join("settings.json"),
            json!({ "httpIdleTimeoutMs": setting }).to_string(),
        )
        .unwrap();
        let settings = SettingsManager::create(&cwd, &agent, false);
        assert_eq!(
            config::keys::http_idle_timeout_ms(settings.settings()),
            Err(format!("Invalid httpIdleTimeoutMs setting: {shown}"))
        );
    }
}

#[test]
fn daemon_worker_settings_debug_environment_sorts_punctuation_like_icu() {
    // `["PI_A-B", "PI_A_B", "PI_A~", "PI_A$"].sort((a, b) => a.localeCompare(b))` in Node: CLDR punctuation order.
    let vars = ["PI_A-B", "PI_A_B", "PI_A~", "PI_A$"].map(|n| (n.to_string(), "v".to_string()));
    let shown = worker_settings::debug_environment(vars);
    let keys: Vec<&str> = shown.keys().map(String::as_str).collect();
    assert_eq!(keys, ["PI_A_B", "PI_A-B", "PI_A~", "PI_A$"]);
}

#[test]
fn daemon_session_command_trims_like_js_trim() {
    // `" /goal ship it\u0085 ".trim()` keeps the U+0085 (NEL is not JavaScript whitespace).
    let (name, op) = daemon::session_commands::command(" /goal ship it\u{85} ").unwrap();
    assert_eq!(name, "goal");
    assert_eq!(
        op,
        session_core::core::Op::Goal {
            args: "ship it\u{85}".into()
        }
    );
}

/// The Rust-only keys the TUI's `/settings` writes (the TUI saves through `setSetting`): `rlm.raceModels` (a list of
/// `provider/model`), and the token caps `rlm.mapTokens` and `rootBudget.maxTotalTokens` (a positive whole number);
/// null removes each.
#[test]
fn daemon_worker_settings_apply_takes_the_rust_only_tui_keys() {
    let tmp = crate::common::tempdir().unwrap();
    let (agent, cwd) = (tmp.path().join("agent"), tmp.path().join("cwd"));
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();
    let file =
        || -> Value { ultron_json::parse(&std::fs::read_to_string(agent.join("settings.json")).unwrap()).unwrap() };
    let mut settings = SettingsManager::create(&cwd, &agent, false);
    let mut apply = |key: &str, value: Value| worker_settings::apply(&mut settings, key, &value, None);
    let (applied, _) = apply("rlm.raceModels", json!(["anthropic/a", "openai/b"])).unwrap();
    assert_eq!(applied, worker_settings::Applied::Live);
    let (applied, _) = apply("rlm.mapTokens", json!(500_000)).unwrap();
    assert_eq!(applied, worker_settings::Applied::Live);
    let (applied, _) = apply("rootBudget.maxTotalTokens", json!(25_000_000)).unwrap();
    assert_eq!(applied, worker_settings::Applied::Restart);
    assert_eq!(
        file(),
        json!({"rlm": {"raceModels": ["anthropic/a", "openai/b"], "mapTokens": 500_000},
            "rootBudget": {"maxTotalTokens": 25_000_000}})
    );
    assert!(apply("rlm.mapTokens", json!(0)).is_err());
    assert!(apply("rlm.raceModels", json!(["nope"])).is_err());
    apply("rlm.mapTokens", Value::Null).unwrap();
    apply("rlm.raceModels", Value::Null).unwrap();
    apply("rootBudget.maxTotalTokens", Value::Null).unwrap();
    assert_eq!(file(), json!({"rlm": {}, "rootBudget": {}}));
}

#[test]
fn daemon_worker_settings_observer_model_persists_and_clears() {
    let tmp = crate::common::tempdir().unwrap();
    let agent = tmp.path().join("agent");
    let cwd = tmp.path().join("project");
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();
    let mut settings = SettingsManager::create(&cwd, &agent, false);
    worker_settings::apply(
        &mut settings,
        "observer.model",
        &json!("anthropic/claude-haiku-4-5"),
        None,
    )
    .unwrap();
    let saved = SettingsManager::create(&cwd, &agent, false);
    assert_eq!(
        saved.settings().at("observer").at("model").as_str(),
        Some("anthropic/claude-haiku-4-5")
    );
    assert!(worker_settings::apply(&mut settings, "observer.model", &json!("invalid"), None).is_err());
    worker_settings::apply(&mut settings, "observer.model", &Value::Null, None).unwrap();
    assert!(
        SettingsManager::create(&cwd, &agent, false).settings().at("observer")
            .get("model")
            .is_none()
    );
}
