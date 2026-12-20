//! `judge.*` and `memory.backend` from `/settings` (crate::worker_settings, Rust only; literal expectations): each
//! key is checked, saved in the global settings (never the project's) and applies to the next `judge.decide` (the
//! memory backend to the next session); null clears it.

use crate::common::JsonExt;
use config::settings::SettingsManager;
use daemon::worker_settings::{self, Applied};
use ultron_json::JsonValue as Value;

fn saved(agent: &std::path::Path) -> Value {
    ultron_json::parse(&std::fs::read_to_string(agent.join("settings.json")).unwrap()).unwrap().at("judge")
        .clone()
}

#[test]
fn daemon_worker_settings_judge_keys_are_saved_globally_and_checked() {
    let tmp = crate::common::tempdir().unwrap();
    let (agent, cwd) = (tmp.path().join("agent"), tmp.path().join("cwd"));
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::create_dir_all(cwd.join(".pi")).unwrap();
    let mut settings = SettingsManager::create(&cwd, &agent, true);
    let mut apply = |key: &str, value: Value| worker_settings::apply(&mut settings, key, &value, None);
    for (key, value) in [
        ("judge.provider", json!(["d1", "subq", "jev", "d1"])),
        ("judge.d1.url", json!(" https://mini.tail.example:18091/ ")),
        ("judge.model", json!("jev-1.13")),
        ("judge.subq.model", json!(" subq-snap-latest ")),
        ("judge.escalateModel", json!("anthropic/claude-haiku-5-5")),
        ("judge.fallbackModel", json!("openai/gpt-5-mini")),
        ("judge.thresholds", json!({"jev": 0.8, "memory": {"d1": 0.9}})),
        ("judge.budgetUsd", json!(2.5)),
        ("judge.maxCalls", json!(200)),
    ] {
        let (applied, changes) = apply(key, value).unwrap_or_else(|e| panic!("{key}: {e}"));
        assert_eq!((applied, changes.len()), (Applied::Live, 0), "{key}");
    }
    assert_eq!(
        saved(&agent),
        json!({"provider": ["d1", "subq", "jev"], "d1": {"url": "https://mini.tail.example:18091"}, "model": "jev-1.13",
            "subq": {"model": "subq-snap-latest"}, "escalateModel": "anthropic/claude-haiku-5-5",
            "fallbackModel": "openai/gpt-5-mini", "thresholds": {"jev": 0.8, "memory": {"d1": 0.9}},
            "budgetUsd": 2.5, "maxCalls": 200})
    );
    assert!(!cwd.join(".pi/settings.json").exists());
    for (key, value, error) in [
        (
            "judge.provider",
            json!(["gpt"]),
            "judge.provider must be one of: subq, jev, d1",
        ),
        (
            "judge.provider",
            json!("jev"),
            "judge.provider must be a list of subq, jev, d1 (or null for all, SubQ first)",
        ),
        (
            "judge.d1.url",
            json!("ftp://mini"),
            "judge.d1.url must be an http(s) URL",
        ),
        (
            "judge.d1.url",
            json!("http://mini.tail.example:18091"),
            "judge.d1.url: http://mini.tail.example:18091 is not https: a credential goes over plain http only to this machine",
        ),
        (
            "judge.escalateModel",
            json!("haiku"),
            "judge.escalateModel must be provider/model (or null to clear it)",
        ),
        (
            "judge.thresholds",
            json!({"jev": 1.5}),
            "judge.thresholds must map backends (and kinds to backends) to numbers from 0 to 1 (or null to clear it)",
        ),
        (
            "judge.budgetUsd",
            json!(0),
            "judge.budgetUsd must be a positive number of US dollars (or null to clear it)",
        ),
        (
            "judge.maxCalls",
            json!(1.5),
            "judge.maxCalls must be a positive whole number (or null to clear it)",
        ),
    ] {
        assert_eq!(apply(key, value).unwrap_err(), error);
    }
    for key in [
        "judge.provider",
        "judge.d1.url",
        "judge.model",
        "judge.subq.model",
        "judge.escalateModel",
        "judge.fallbackModel",
        "judge.thresholds",
        "judge.budgetUsd",
        "judge.maxCalls",
    ] {
        apply(key, Value::Null).unwrap();
    }
    assert_eq!(saved(&agent), json!({}));
}

#[test]
fn daemon_worker_settings_judge_jev_price_is_saved_globally_and_checked() {
    let tmp = crate::common::tempdir().unwrap();
    let (agent, cwd) = (tmp.path().join("agent"), tmp.path().join("cwd"));
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::create_dir_all(cwd.join(".pi")).unwrap();
    let mut settings = SettingsManager::create(&cwd, &agent, true);
    let mut apply = |key: &str, value: Value| worker_settings::apply(&mut settings, key, &value, None);
    let (applied, _) = apply("judge.jev.pricePerMTok", json!(0.4)).unwrap();
    assert_eq!(applied, Applied::Live);
    assert_eq!(saved(&agent), json!({"jev": {"pricePerMTok": 0.4}}));
    assert_eq!(
        apply("judge.jev.pricePerMTok", json!("cheap")).unwrap_err(),
        "judge.jev.pricePerMTok must be a number of US dollars per million tokens (or null to clear it)"
    );
    apply("judge.jev.pricePerMTok", Value::Null).unwrap();
    assert_eq!(saved(&agent), json!({}));
    let (applied, _) = apply("judge.subq.pricePerMTok", json!(0.04)).unwrap();
    assert_eq!(applied, Applied::Live);
    assert_eq!(saved(&agent), json!({"subq": {"pricePerMTok": 0.04}}));
    assert_eq!(
        apply("judge.subq.pricePerMTok", json!(-0.1)).unwrap_err(),
        "judge.subq.pricePerMTok must be a number of US dollars per million tokens (or null to clear it)"
    );
    apply("judge.subq.pricePerMTok", Value::Null).unwrap();
    assert_eq!(saved(&agent), json!({}));
    assert!(!cwd.join(".pi/settings.json").exists());
}

#[test]
fn daemon_worker_settings_memory_backend_is_saved_globally_and_checked() {
    let tmp = crate::common::tempdir().unwrap();
    let (agent, cwd) = (tmp.path().join("agent"), tmp.path().join("cwd"));
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::create_dir_all(cwd.join(".pi")).unwrap();
    let mut settings = SettingsManager::create(&cwd, &agent, true);
    let mut apply = |key: &str, value: Value| worker_settings::apply(&mut settings, key, &value, None);
    let memory = |agent: &std::path::Path| {
        ultron_json::parse(&std::fs::read_to_string(agent.join("settings.json")).unwrap()).unwrap().at("memory")
            .clone()
    };
    assert_eq!(
        apply("memory.backend", json!("memorantado")).unwrap().0,
        Applied::Restart
    );
    assert_eq!(memory(&agent), json!({"backend": "memorantado"}));
    assert_eq!(
        apply("memory.backend", json!("redis")).unwrap_err(),
        "memory.backend must be one of: memory-log, memorantado, hindsight"
    );
    apply("memory.backend", Value::Null).unwrap();
    assert_eq!(memory(&agent), json!({}));
    assert!(!cwd.join(".pi/settings.json").exists());
}

#[test]
fn daemon_worker_settings_result_footer_is_saved_globally_and_checked() {
    let tmp = crate::common::tempdir().unwrap();
    let (agent, cwd) = (tmp.path().join("agent"), tmp.path().join("cwd"));
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::create_dir_all(cwd.join(".pi")).unwrap();
    let mut settings = SettingsManager::create(&cwd, &agent, true);
    let mut apply = |key: &str, value: Value| worker_settings::apply(&mut settings, key, &value, None);
    let rlm = |agent: &std::path::Path| {
        ultron_json::parse(&std::fs::read_to_string(agent.join("settings.json")).unwrap()).unwrap().at("rlm")
            .clone()
    };
    assert_eq!(apply("rlm.resultFooter", json!(true)).unwrap().0, Applied::Restart);
    assert_eq!(rlm(&agent), json!({"resultFooter": true}));
    assert_eq!(
        apply("rlm.resultFooter", json!("yes")).unwrap_err(),
        "rlm.resultFooter must be true or false"
    );
    apply("rlm.resultFooter", Value::Null).unwrap();
    assert_eq!(rlm(&agent).at("resultFooter"), &Value::Null);
    assert!(!cwd.join(".pi/settings.json").exists());
}
