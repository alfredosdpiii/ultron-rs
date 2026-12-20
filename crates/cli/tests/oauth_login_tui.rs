//! `/login` with an account for the built-in providers, in a real terminal (tmux): each test replays a scenario of
//! `fixtures/oauth_login_tui.json`, recorded from the TypeScript client TUI by `fixtures/oauth_login_tui.mjs`, up to
//! the flow's first question and then Esc: Anthropic (auth URL and paste prompt), OpenAI Codex (method choice),
//! GitHub Copilot (enterprise domain prompt) and OpenRouter (auth URL on its own callback port, paste prompt). No step
//! reaches a provider; browser logins listen on a system-chosen port (`ULTRON_OAUTH_CALLBACK_PORT=0`) and the
//! browser opener is a stub that only logs the address. Screens are normalized as the recording's are.

use crate::json_ext::JsonExt;
use crate::recorded_version;
use crate::tui_harness;

use ultron_json::JsonValue as Value;
use tui_harness::{TempDir, Tui, normalize};

fn fixture() -> &'static Value {
    static FIXTURE: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    FIXTURE.get_or_init(|| ultron_json::from_json_str(include_str!("../fixtures/oauth_login_tui.json")).unwrap())
}

/// `maskUrl` of the generator: the authorize URL's lines as `<url>`.
fn mask_url(screen: &str) -> String {
    let mut lines: Vec<String> = screen.split('\n').map(str::to_string).collect();
    let Some(start) = lines.iter().position(|l| l.contains(" Login to ")) else {
        return screen.to_string();
    };
    let Some(end) = lines
        .iter()
        .enumerate()
        .position(|(i, l)| i > start && l.contains("Ctrl+click to open"))
    else {
        return screen.to_string();
    };
    for line in &mut lines[start + 1..end] {
        if !line.trim().is_empty() {
            *line = "<url>".into();
        }
    }
    lines.join("\n")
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
    let bin = tmp.0.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let opened = tmp.0.join("opened.log");
    let opener = bin.join("xdg-open");
    std::fs::write(&opener, format!("#!/bin/sh\necho \"$1\" >> '{}'\n", opened.display())).unwrap();
    std::fs::set_permissions(&opener, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let path = format!("{}:/usr/bin:/bin", bin.display());
    let tui = Tui::start_at(
        &tmp.0,
        9,
        fixture.at("cols").as_u64().unwrap(),
        fixture.at("rows").as_u64().unwrap(),
        &["--model", "anthropic/claude-sonnet-4-5"],
        &[
            ("PATH", &path),
            (session_core::core::AUTO_NAME_ENV, "off"),
            (interactive::qol::PARITY_ENV, "1"),
            (cli::interactive::SPLASH_ENV, "off"),
            (config::env::OFFLINE_ENV, "1"),
            (cli::tui_login::OAUTH_CALLBACK_PORT_ENV, "0"),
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
        screens.push(mask_url(&normalize(&screen, &root)));
    }
    let expected: Vec<String> = scenario.at("captures")
        .as_array()
        .unwrap()
        .iter()
        .map(|c| recorded_version::current(c.as_str().unwrap()))
        .collect();
    assert_eq!(screens.len(), expected.len(), "{name}");
    for (index, (got, want)) in screens.iter().zip(&expected).enumerate() {
        assert_eq!(got, want, "{name} step {}", index + 1);
    }
    let count = std::fs::read_to_string(&opened).map_or(0, |t| t.lines().count());
    assert_eq!(
        count as u64,
        scenario.at("opened").as_u64().unwrap(),
        "{name}: browser opened"
    );
}

#[test]
fn cli_anthropic_account_login_dialog_like_ts() {
    replay("anthropic");
}

#[test]
fn cli_openai_codex_account_login_dialog_like_ts() {
    replay("openai-codex");
}

#[test]
fn cli_github_copilot_account_login_dialog_like_ts() {
    replay("github-copilot");
}

#[test]
fn cli_openrouter_account_login_dialog_like_ts() {
    replay("openrouter");
}
