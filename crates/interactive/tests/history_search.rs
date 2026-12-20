//! Prompt-history search: replays fixtures/history-search-parity.json (experimental/prompt-history-search.ts and
//! searchPromptHistory, recorded by fixtures/generate-history-search.mjs) key by key, in both themes and three widths.

use crate::support::JsonExt;
use crate::support;
use std::rc::Rc;

use interactive::history_search::{HistorySearchEvent, PromptHistorySearch, search_prompt_history};
use ultron_json::JsonValue as Value;
use theme::{ColorMode, builtin_theme_json, create_theme};
use tui::Component;
use tui::keybindings::KeybindingsManager;

fn fixture() -> Value {
    ultron_json::parse(include_str!("../fixtures/history-search-parity.json")).unwrap()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_string())
        .collect()
}

fn keys() -> KeybindingsManager {
    support::keys()
}

fn key(name: &str) -> &str {
    match name {
        "up" => "\x1b[A",
        "down" => "\x1b[B",
        "enter" => "\r",
        "tab" => "\t",
        "esc" => "\x1b",
        "ctrlc" => "\x03",
        "ctrlr" => "\x12",
        "ctrls" => "\x13",
        "altr" => "\x1br",
        "bs" => "\x7f",
        other => other,
    }
}

#[test]
fn interactive_history_search_filters_like_ts() {
    let f = fixture();
    let history = strings(f.at("history"));
    for case in f.at("searches").as_array().unwrap() {
        assert_eq!(
            search_prompt_history(&history, case.idx(0).as_str().unwrap()),
            strings(case.idx(1)),
            "{case}"
        );
    }
}

#[test]
fn interactive_history_search_keys_and_rows_match_ts() {
    let f = fixture();
    let history = strings(f.at("history"));
    let runs = f.at("runs").as_array().unwrap();
    assert_eq!(runs.len(), 42);
    for run in runs {
        let (name, mode) = match run.at("theme").as_str().unwrap() {
            "dark-truecolor" => ("dark", ColorMode::Truecolor),
            _ => ("light", ColorMode::Ansi256),
        };
        let theme = Rc::new(create_theme(&builtin_theme_json(name).unwrap(), mode, None).unwrap());
        let width = run.at("width").as_u64().unwrap() as usize;
        let mut search = PromptHistorySearch::new(history.clone(), theme, keys(), "");
        search.set_focused(true);
        let mut outcome = Value::Null;
        for step in run.at("steps").as_array().unwrap() {
            if let Some(k) = step.at("key").as_str() {
                match search.handle_input(key(k)) {
                    HistorySearchEvent::Accept(text) => outcome = json!({"accept": text}),
                    HistorySearchEvent::Cancel => outcome = json!({"cancel": true}),
                    HistorySearchEvent::None => {}
                }
                assert_eq!(&outcome, step.at("outcome"), "{} {width} {step}", run.at("theme"));
            }
            assert_eq!(
                search.render(width),
                strings(step.at("lines")),
                "{} {width} {step}",
                run.at("theme")
            );
            assert_eq!(search.query(), step.at("query").as_str().unwrap());
            assert_eq!(search.matches().len() as u64, step.at("matches").as_u64().unwrap());
            assert_eq!(search.selected(), step.at("selected").as_str());
        }
    }
    let theme = support::dark_theme();
    let mut seeded = PromptHistorySearch::new(history, theme, keys(), "parser");
    assert_eq!(seeded.matches(), strings(f.at("seeded").at("matches")));
    assert_eq!(seeded.render(60), strings(f.at("seeded").at("lines")));
}
