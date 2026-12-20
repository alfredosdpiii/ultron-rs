//! `/reload` re-reads `<agentDir>/keybindings.json` (`KeybindingsManager.reload()`): the app's keys and the
//! editor's follow the file.

use crate::support;

use interactive::app::{App, AppOptions};
use interactive::keybindings::Platform;
use interactive::lane::{LaneEvent, ModelInfo, SessionOpened};

fn app() -> App {
    let model = ModelInfo {
        provider: "p".into(),
        id: "m".into(),
        name: "m".into(),
        api: String::new(),
        reasoning: false,
        context_window: 1000,
        thinking_levels: Vec::new(),
    };
    let mut app = App::new(
        AppOptions {
            models: vec![model.clone()],
            model,
            ..support::options()
        },
        std::sync::mpsc::channel().0,
    );
    app.apply(LaneEvent::Opened(SessionOpened {
        session_id: "sess".into(),
        session_file: None,
        name: None,
        messages: Vec::new(),
    }));
    app
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        app.handle_input(&c.to_string());
    }
}

#[test]
fn interactive_keybindings_reload_applies_the_file_to_app_and_editor() {
    let dir = std::env::temp_dir().join(format!("interactive-keybindings-reload-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = tui::keybindings_file::keybindings_path(&dir);
    // Legacy names migrate (`exit`, `cursorLineStart`, `interrupt`).
    std::fs::write(
        &path,
        r#"{"exit": "ctrl+q", "cursorLineStart": "f6", "interrupt": ["ctrl+x"]}"#,
    )
    .unwrap();
    let defs = interactive::keybindings::app_keybindings(Platform::new("linux", false));
    let user = tui::keybindings_file::load_user_bindings(&path, &defs);
    let _ = std::fs::remove_dir_all(&dir);

    let mut app = app();
    app.apply(LaneEvent::Keybindings(user));
    typed(&mut app, "abc");
    app.handle_input("\x1b[17~");
    typed(&mut app, "X");
    assert_eq!(app.editor_text(), "Xabc");
    // Ctrl+A is no longer cursorLineStart: the cursor stays after "X".
    app.handle_input("\x01");
    typed(&mut app, "Y");
    assert_eq!(app.editor_text(), "XYabc");
    // Ctrl+E (End belongs to the fullscreen viewport).
    app.handle_input("\x05");
    for _ in 0..5 {
        app.handle_input("\x7f");
    }
    assert_eq!(app.editor_text(), "");
    app.handle_input("\x04");
    assert!(!app.exit, "ctrl+d is no longer app.exit");
    app.handle_input("\x11");
    assert!(app.exit, "ctrl+q is app.exit");
}

/// The keybinding platform of a run is this process's (`process.platform`), so macOS gets its bindings and its
/// `option` key labels.
#[test]
fn interactive_keybinding_platform_is_this_process_platform() {
    let platform = jsrt::process::platform();
    let current = Platform::current(false);
    assert_eq!(current.darwin, platform == "darwin");
    assert_eq!(current.win32, platform == "win32");
    let alt = interactive::format_key_text("alt+x", true);
    assert_eq!(alt, if current.darwin { "Option+X" } else { "Alt+X" });
}
