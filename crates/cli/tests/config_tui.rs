//! `ultron config` in a real terminal (tmux): each test replays a scenario of `fixtures/config_tui.json`, recorded
//! from the TypeScript resource selector by `fixtures/config_tui.mjs`, and compares every screen and the settings
//! files the run leaves (local resources only: Pi packages are not supported by ultron-rs).

use crate::json_ext::JsonExt;
use crate::tui_harness;

use ultron_json::JsonValue as Value;
use tui_harness::{TempDir, Tui};

fn fixture() -> &'static Value {
    static FIXTURE: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    FIXTURE.get_or_init(|| ultron_json::from_json_str(include_str!("../fixtures/config_tui.json")).unwrap())
}

fn replay(name: &str) {
    let fixture = fixture();
    let scenario = fixture.at("scenarios")
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s.at("name") == name)
        .unwrap();
    let tmp = TempDir::new();
    for (rel, text) in scenario.at("files").as_object().unwrap() {
        let path = tmp.0.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text.as_str().unwrap()).unwrap();
    }
    let args: Vec<&str> = scenario.at("args")
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    let tui = Tui::start_at(
        &tmp.0,
        9,
        fixture.at("cols").as_u64().unwrap(),
        fixture.at("rows").as_u64().unwrap(),
        &args,
        &[("PATH", "/usr/bin:/bin"), (config::env::OFFLINE_ENV, "1")],
    );
    let mut screens = Vec::new();
    for step in scenario.at("steps").as_array().unwrap() {
        if let Some(text) = step.at("type").as_str() {
            tui.send_text(text);
        }
        if let Some(keys) = step.at("keys").as_array() {
            let keys: Vec<&str> = keys.iter().map(|k| k.as_str().unwrap()).collect();
            tui.send_keys(&keys);
        }
        let mut screen = tui.wait(step.at("wait").as_str().unwrap());
        if let Some(gone) = step.at("gone").as_str() {
            while screen.contains(gone) {
                screen = tui.wait_change(&screen);
            }
        }
        let want = scenario.at("captures").idx(screens.len()).as_str().unwrap_or_default();
        screens.push(tui.wait_screen(screen, want));
    }
    let expected: Vec<&str> = scenario.at("captures")
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap())
        .collect();
    assert_eq!(screens.len(), expected.len(), "{name}");
    for (index, (got, want)) in screens.iter().zip(&expected).enumerate() {
        assert_eq!(got, want, "{name} step {}", index + 1);
    }
    let root = tmp.0.display().to_string();
    for (rel, want) in scenario.at("artifacts").as_object().unwrap() {
        let got = std::fs::read_to_string(tmp.0.join(rel))
            .ok()
            .map(|t| t.replace(&root, "<TMP>"));
        assert_eq!(got.as_deref(), want.as_str(), "{name}: {rel}");
    }
}

#[test]
fn cli_config_selector_global_mode_like_ts() {
    replay("global");
}

#[test]
fn cli_config_selector_project_mode_like_ts() {
    replay("project");
}

#[test]
fn cli_config_selector_untrusted_local_is_refused_like_ts() {
    replay("untrusted local");
}
