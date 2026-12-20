//! `/trust`, `/debug` and `/reload`: replays fixtures/trust-debug.json (recorded by fixtures/generate-trust-debug.mjs
//! from client-tui-pi-commands.ts `showTrustSelector` / `writeDebugLog` and trust-selector.ts) and drives the app with
//! the commands the app sends (slash-commands-provider.ts `/reload`).

use crate::support::JsonExt;
use std::rc::Rc;

use crate::support;
use support::Sent;

use interactive::app::{App, AppOptions};
use interactive::debug_log::{ClientFacts, DebugCapture, debug_log, notice};
use interactive::lane::{LaneCommand, LaneEvent, ModelInfo, SessionOpened};
use interactive::trust_selector::{TrustAction, TrustChoice, TrustSelector, TrustView, saved_status};
use ultron_json::JsonValue as Value;
use theme::{ColorMode, builtin_theme_json, create_theme};
use tui::Component;
use tui::keybindings::KeybindingsManager;

fn fixture() -> Value {
    ultron_json::parse(include_str!("../fixtures/trust-debug.json")).unwrap()
}

fn keys() -> KeybindingsManager {
    support::keys()
}

fn key(name: &str) -> &str {
    match name {
        "up" => "\x1b[A",
        "down" => "\x1b[B",
        "enter" => "\r",
        "esc" => "\x1b",
        other => other,
    }
}

fn theme(name: &str) -> Rc<theme::Theme> {
    let (theme, mode) = name.split_once('-').unwrap();
    let mode = if mode == "truecolor" {
        ColorMode::Truecolor
    } else {
        ColorMode::Ansi256
    };
    Rc::new(create_theme(&builtin_theme_json(theme).unwrap(), mode, None).unwrap())
}

/// `getProjectTrustOptions("/work/project")` (the cli computes them with `config::trust::trust_options`).
fn choices() -> Vec<TrustChoice> {
    let update = |p: &str, d: Option<bool>| (p.to_string(), d);
    vec![
        TrustChoice {
            label: "Trust".into(),
            trusted: true,
            updates: vec![update("/work/project", Some(true))],
            saved_path: Some("/work/project".into()),
        },
        TrustChoice {
            label: "Trust parent folder (/work)".into(),
            trusted: true,
            updates: vec![update("/work", Some(true)), update("/work/project", None)],
            saved_path: Some("/work".into()),
        },
        TrustChoice {
            label: "Do not trust".into(),
            trusted: false,
            updates: vec![update("/work/project", Some(false))],
            saved_path: Some("/work/project".into()),
        },
    ]
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_string())
        .collect()
}

#[test]
fn interactive_trust_selector_renders_and_selects_like_ts() {
    let f = fixture();
    let cases = f.at("trust").as_array().unwrap();
    assert_eq!(cases.len(), 2 * 2 * 5 * 2 * 5);
    for case in cases {
        let label = format!(
            "{} w{} saved={} trusted={} {:?}",
            case.at("theme"), case.at("width"), case.at("saved"), case.at("projectTrusted"), case.at("script")
        );
        let width = case.at("width").as_u64().unwrap() as usize;
        let saved = case.at("saved")
            .as_object()
            .map(|s| (s.at("path").as_str().unwrap().to_string(), s.at("decision").as_bool() == Some(true)));
        let view = TrustView {
            cwd: f.at("cwd").as_str().unwrap().into(),
            choices: choices(),
            saved,
            project_trusted: case.at("projectTrusted").as_bool() == Some(true),
        };
        let mut selector = TrustSelector::new(theme(case.at("theme").as_str().unwrap()), keys(), view);
        let steps = case.at("steps").as_array().unwrap();
        assert_eq!(
            selector.render(width),
            strings(steps[0].at("lines")),
            "{label}: first frame"
        );
        let mut outcome = None;
        for step in &steps[1..] {
            outcome = selector.handle_input(key(step.at("key").as_str().unwrap()));
            if step.at("lines").is_null() {
                assert!(outcome.is_some(), "{label}: closed after {}", step.at("key"));
            } else {
                assert_eq!(outcome, None, "{label}");
                assert_eq!(
                    selector.render(width),
                    strings(step.at("lines")),
                    "{label}: after {}",
                    step.at("key")
                );
            }
        }
        match outcome {
            Some(TrustAction::Selected { trusted, updates }) => {
                let updates: Vec<Value> = updates
                    .into_iter()
                    .map(|(path, decision)| json!({"path": path, "decision": decision}))
                    .collect();
                assert_eq!(&json!(updates), case.at("updates"), "{label}");
                assert_eq!(&json!(saved_status(trusted)), case.at("status"), "{label}");
            }
            Some(TrustAction::Cancelled) => assert!(case.at("updates").is_null() && case.at("status").is_null(), "{label}"),
            None => panic!("{label}: the script ends the selector"),
        }
    }
    assert_eq!(
        f.at("failed"),
        &json!([
            "Error: No Session is attached",
            "Error: worker gone",
            "Error: trust.json is read-only"
        ])
    );
}

#[test]
fn interactive_debug_log_text_and_notice_match_ts() {
    let f = fixture();
    let dark = theme("dark-truecolor");
    for case in f.at("debug").as_array().unwrap() {
        let name = case.at("name").as_str().unwrap();
        if name == "unwritable" {
            assert_eq!(case.at("status").as_str(), Some("Error: Could not write debug log: <reason>"));
            continue;
        }
        let input = &case.at("input");
        let text = |v: &Value| v.as_str().map(str::to_string);
        let capture = DebugCapture {
            width: input.at("width").as_u64().unwrap() as usize,
            height: input.at("height").as_u64().unwrap() as usize,
            lines: strings(input.at("lines")),
            messages: input.at("messages").as_array().unwrap().clone(),
            session_id: text(input.at("sessionId")),
        };
        let client = ClientFacts {
            time: "<time>".into(),
            process: "<client>".into(),
            cwd: "<cwd>".into(),
            server_id: text(input.at("server").at("serverId")),
            transport: text(input.at("server").at("transport")),
            socket_path: text(input.at("server").at("socketPath")),
        };
        let worker = match case.at("worker").at("error").as_str() {
            Some(error) => Err(error.to_string()),
            None => Ok(case.at("worker").clone()),
        };
        let (log, summary) = debug_log(&capture, &client, &worker);
        assert_eq!(log, case.at("text").as_str().unwrap(), "{name}");
        // The notice pads to its width; the recorded path was replaced after rendering.
        let trimmed = |lines: Vec<String>| -> Vec<String> { lines.iter().map(|l| l.trim_end().to_string()).collect() };
        assert_eq!(
            trimmed(notice(&dark, "<path>", &summary, 200)),
            trimmed(strings(case.at("notice"))),
            "{name}"
        );
        assert!(case.at("status").is_null());
    }
}

fn record(command: &LaneCommand) -> Option<String> {
    Some(match command {
        LaneCommand::Prompt { text, .. } => format!("prompt {text}"),
        LaneCommand::ReadTrust => "read_trust".into(),
        LaneCommand::SetProjectTrust { trusted, updates } => format!("set_project_trust {trusted} {updates:?}"),
        LaneCommand::WriteDebugLog(capture) => format!(
            "write_debug_log {}x{} lines={} messages={} session={:?}",
            capture.width,
            capture.height,
            capture.lines.len(),
            capture.messages.len(),
            capture.session_id
        ),
        LaneCommand::ReloadPlugins => "reload_plugins".into(),
        _ => return None,
    })
}

fn app() -> (App, Rc<Sent>) {
    let model = ModelInfo {
        provider: "anthropic".into(),
        id: "a".into(),
        name: "A".into(),
        api: String::new(),
        reasoning: true,
        context_window: 1000,
        thinking_levels: Vec::new(),
    };
    let (lane, calls) = Sent::new(record);
    let mut app = App::new(
        AppOptions {
            theme: theme("dark-truecolor"),
            models: vec![model.clone()],
            model,
            ..support::options()
        },
        lane,
    );
    app.apply(LaneEvent::Opened(SessionOpened {
        session_id: "sess".into(),
        session_file: None,
        name: None,
        messages: vec![json!({"role": "user", "content": "hi", "timestamp": 1})],
    }));
    (app, calls)
}

fn submit(app: &mut App, text: &str) {
    for c in text.chars() {
        app.handle_input(&c.to_string());
    }
    app.handle_input("\r");
}

fn screen(app: &mut App) -> String {
    app.render(80, 30)
        .iter()
        .map(|l| tui::utils::strip_terminal_sequences(l).trim_end().to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

fn take(calls: &Sent) -> Vec<String> {
    let taken = calls.calls();
    calls.clear();
    taken
}

#[test]
fn interactive_trust_command_reads_shows_and_saves_through_the_client() {
    let (mut app, calls) = app();
    submit(&mut app, "/trust");
    assert_eq!(take(&calls), vec!["read_trust"]);
    app.apply(LaneEvent::Trust(TrustView {
        cwd: "/work/project".into(),
        choices: choices(),
        saved: Some(("/work".into(), true)),
        project_trusted: true,
    }));
    let shown = screen(&mut app);
    assert!(shown.contains("Project trust"), "{shown}");
    assert!(
        shown.contains("Saved decision: trusted (inherited from /work)"),
        "{shown}"
    );
    assert!(shown.contains("→ ✓ Trust parent folder (/work)"), "{shown}");
    app.handle_input("\x1b[B");
    app.handle_input("\r");
    assert_eq!(
        take(&calls),
        vec![r#"set_project_trust false [("/work/project", Some(false))]"#]
    );
    assert!(!screen(&mut app).contains("Project trust"));
    // Escape closes it without saving.
    submit(&mut app, "/trust");
    app.apply(LaneEvent::Trust(TrustView {
        cwd: "/work/project".into(),
        choices: choices(),
        saved: None,
        project_trusted: false,
    }));
    app.handle_input("\x1b");
    assert_eq!(take(&calls), vec!["read_trust"]);
    assert!(!screen(&mut app).contains("Project trust"));
}

#[test]
fn interactive_debug_and_reload_commands_go_through_the_client() {
    let (mut app, calls) = app();
    app.render(80, 30);
    submit(&mut app, "/debug");
    assert_eq!(
        take(&calls),
        vec!["write_debug_log 80x30 lines=30 messages=1 session=Some(\"sess\")"]
    );
    app.apply(LaneEvent::DebugLogWritten {
        path: "/agent/ultron-debug.log".into(),
        summary: vec![
            "Session: sess".into(),
            "Server: s (unix) in /run".into(),
            "Worker: pid 1 · no model · kernels {}".into(),
        ],
    });
    let shown = screen(&mut app);
    assert!(
        shown.contains("✓ Debug log written\n /agent/ultron-debug.log\n Session: sess"),
        "{shown}"
    );
    submit(&mut app, "/reload");
    assert_eq!(take(&calls), vec!["reload_plugins"]);
    assert!(screen(&mut app).contains("Reloading plugins…"));
    app.apply(LaneEvent::Status("Reloaded plugins.".into()));
    assert!(screen(&mut app).contains("Reloaded plugins."));
    assert!(!screen(&mut app).contains("not available in the Rust build"));
}
