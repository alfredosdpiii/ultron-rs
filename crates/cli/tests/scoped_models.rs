//! `/scoped-models` and Ctrl+P over the session scope it sets, in a real terminal (tmux): replays
//! `fixtures/scoped_models.json`, recorded from the TypeScript client TUI by `fixtures/scoped_models.mjs` (open,
//! toggle, clear all, filter and enable the filtered models, close, cycle twice inside the scope, reopen, save to
//! settings). Every stable screen and the settings.json it leaves must match. Offline (PI_OFFLINE=1).

use crate::json_ext::JsonExt;
use crate::recorded_version;
use crate::tui_harness;

use ultron_json::JsonValue as Value;
use tui_harness::{TempDir, Tui, normalize};

#[test]
fn cli_scoped_models_selector_and_cycling_like_ts() {
    let fixture: Value = ultron_json::from_json_str(include_str!("../fixtures/scoped_models.json")).unwrap();
    let scenario = fixture.at("scenarios").idx(0).as_value();
    let tmp = TempDir::new();
    let tui = Tui::start_at(
        &tmp.0,
        9,
        fixture.at("cols").as_u64().unwrap(),
        fixture.at("rows").as_u64().unwrap(),
        &["--model", "anthropic/claude-sonnet-4-5"],
        &[
            (session_core::core::AUTO_NAME_ENV, "off"),
            (interactive::qol::PARITY_ENV, "1"),
            (cli::interactive::SPLASH_ENV, "off"),
            (config::env::OFFLINE_ENV, "1"),
        ],
    );
    let root = tmp.0.display().to_string();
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
        screens.push(normalize(&screen, &root));
    }
    let expected: Vec<String> = scenario.at("captures")
        .as_array()
        .unwrap()
        .iter()
        .map(|c| recorded_version::current(c.as_str().unwrap()))
        .collect();
    assert_eq!(screens.len(), expected.len());
    for (index, (got, want)) in screens.iter().zip(&expected).enumerate() {
        assert_eq!(got, want, "step {}", index + 1);
    }
    let settings: Value =
        ultron_json::from_json_str(&std::fs::read_to_string(tmp.0.join("agent/settings.json")).unwrap()).unwrap();
    let want: Value = ultron_json::from_json_str(scenario.at("artifacts").at("agent/settings.json").as_str().unwrap()).unwrap();
    assert_eq!(settings, want, "settings.json");
}
