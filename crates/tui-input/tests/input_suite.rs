//! Focused tests for keys, keybindings, keybindings_file, keyboard_protocol,
//! stdin_buffer, mouse, fuzzy matching, editing primitives, and single-line Input.

use std::time::{Duration, Instant};

use tui_input::editing::{
    KillRing, find_word_backward, find_word_forward, next_grapheme_len, prev_grapheme_len,
};
use tui_input::fuzzy::{fuzzy_filter, fuzzy_match};
use tui_input::input::{Input, InputEvent};
use tui_input::keybindings::{KeybindingsManager, tui_keybindings};
use tui_input::keybindings_file::{keybindings_path, load_user_bindings};
use tui_input::keybindings_file::{migrate_keybindings_config, to_user_bindings};
use tui_input::keyboard_protocol::{
    KeyboardProtocol, NegotiationSequence, parse_negotiation_sequence,
};
use tui_input::keys::{KeyContext, decode_printable_key, is_key_release, matches_key, parse_key};
use tui_input::mouse::{MouseButton, MouseEvent, MouseEventType, parse_sgr_mouse};
use tui_input::stdin_buffer::{StdinBuffer, StdinEvent};
use ultron_json::{JsonMap, JsonValue};

#[test]
fn parse_key_kitty_and_modify_other() {
    let ctx = KeyContext::default();
    let cases = [
        ("\x1b[107;9u", "super+k"),
        ("\x1b[13;9u", "super+enter"),
        ("\x1b[107;13u", "ctrl+super+k"),
        ("\x1b[107;14u", "shift+ctrl+super+k"),
        ("\x1b[49;5u", "ctrl+1"),
        ("\x1b[57399u", "0"),
        ("\x1b[57413u", "+"),
        ("\x1b[57417u", "left"),
        ("\x1b[57426u", "delete"),
        ("\x1b[27;5;99~", "ctrl+c"),
        ("\x1b[27;5;13~", "ctrl+enter"),
        ("\x1b[27;3;13~", "alt+enter"),
        ("\x1b[27;2;9~", "shift+tab"),
        ("\x1b[27;1;127~", "backspace"),
    ];
    for (seq, want) in cases {
        assert_eq!(parse_key(seq, ctx).as_deref(), Some(want), "{seq:?}");
    }
}

#[test]
fn parse_key_context_variants() {
    let ctx = KeyContext::default();
    let kitty = KeyContext {
        kitty_active: true,
        windows_terminal: false,
    };
    let wt = KeyContext {
        kitty_active: false,
        windows_terminal: true,
    };
    assert_eq!(parse_key("\x1b\r", kitty).as_deref(), Some("shift+enter"));
    assert_eq!(parse_key("\x1b\r", ctx).as_deref(), Some("alt+enter"));
    assert_eq!(parse_key("\x08", wt).as_deref(), Some("ctrl+backspace"));
    assert_eq!(parse_key("\x08", ctx).as_deref(), Some("backspace"));

    let env_wt = |name: &str| (name == "WT_SESSION").then(|| "1".to_string());
    assert!(KeyContext::from_env(&env_wt).windows_terminal);
    let env_ssh = |name: &str| match name {
        "WT_SESSION" | "SSH_TTY" => Some("1".to_string()),
        _ => None,
    };
    assert!(!KeyContext::from_env(&env_ssh).windows_terminal);
}

#[test]
fn matches_key_and_printable_decode() {
    let ctx = KeyContext::default();
    assert!(matches_key("\x03", "ctrl+c", ctx));
    assert!(matches_key("\x1b[Z", "shift+tab", ctx));
    assert!(matches_key("\x1b[1;5D", "ctrl+left", ctx));
    assert!(matches_key("\x1b[97;5u", "ctrl+a", ctx));
    assert!(matches_key("\x1b[27;5;99~", "ctrl+c", ctx));
    assert!(!matches_key("a", "ctrl+a", ctx));

    assert!(is_key_release("\x1b[97;1:3u"));
    assert!(!is_key_release("\x1b[200~\x1b[97;1:3u\x1b[201~"));
    assert!(!is_key_release("\x1b[97;1:1u"));

    assert_eq!(decode_printable_key("\x1b[97u").as_deref(), Some("a"));
    assert_eq!(decode_printable_key("\x1b[97:65;2u").as_deref(), Some("A"));
    assert_eq!(decode_printable_key("\x1b[97;5u"), None);
    assert_eq!(
        decode_printable_key("\x1b[27;2;65~").as_deref(),
        Some("A")
    );
}

#[test]
fn keybindings_manager_overrides() {
    let defs = tui_keybindings();
    let user = vec![(
        "tui.input.submit".to_string(),
        Some(vec!["ctrl+enter".to_string(), "ctrl+enter".to_string()]),
    )];
    let mut manager = KeybindingsManager::new(defs, user, KeyContext::default());
    let shared = manager.clone();

    assert_eq!(manager.get_keys("tui.input.submit"), vec!["ctrl+enter"]);
    assert!(manager.matches("\x1b[13;5u", "tui.input.submit"));
    assert!(!manager.matches("\r", "tui.input.submit"));

    manager.set_kitty_active(true);
    assert!(shared.ctx().kitty_active);
    assert!(shared.matches("\x1b\r", "tui.input.newLine"));

    manager.set_user_bindings(Vec::new());
    assert_eq!(manager.get_keys("tui.input.submit"), vec!["enter"]);
}

#[test]
fn keybindings_file_migration_and_load() {
    let mut raw = JsonMap::new();
    raw.insert("exit".into(), JsonValue::String("ctrl+q".into()));
    raw.insert("submit".into(), JsonValue::String("enter".into()));
    raw.insert("tui.input.submit".into(), JsonValue::String("ctrl+s".into()));
    raw.insert(
        "custom.action".into(),
        JsonValue::Array(vec![JsonValue::String("alt+x".into())]),
    );
    raw.insert("bad.entry".into(), JsonValue::Bool(true));

    let order = ["tui.input.submit", "app.exit"];
    let (migrated, changed) = migrate_keybindings_config(&raw, &order);
    assert!(changed);
    let keys: Vec<&str> = migrated.keys().map(String::as_str).collect();
    assert_eq!(keys, vec!["tui.input.submit", "app.exit", "bad.entry", "custom.action"]);
    assert_eq!(
        migrated.get("tui.input.submit"),
        Some(&JsonValue::String("ctrl+s".into()))
    );

    let bindings = to_user_bindings(&migrated);
    assert_eq!(bindings.len(), 3);
    assert_eq!(bindings[0], ("tui.input.submit".into(), Some(vec!["ctrl+s".into()])));

    let dir = std::env::temp_dir().join(format!("tui-kb-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = keybindings_path(&dir);
    std::fs::write(&path, "\u{feff}{\"cursorUp\": \"ctrl+p\"}").unwrap();
    let loaded = load_user_bindings(&path, &tui_keybindings());
    assert_eq!(
        loaded,
        vec![("tui.editor.cursorUp".into(), Some(vec!["ctrl+p".into()]))]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn keyboard_protocol_negotiation_flow() {
    let mut proto = KeyboardProtocol::new();
    let now = Instant::now();
    assert_eq!(proto.query(), "\x1b[>7u\x1b[?u\x1b[c");

    let first = proto.input("\x1b[?7", now);
    assert!(first.forward.is_empty());
    let second = proto.input("u", now + Duration::from_millis(10));
    assert!(second.kitty_activated);
    assert!(proto.kitty_active());
    assert_eq!(proto.stop(), "\x1b[<u");

    let mut fallback = KeyboardProtocol::new();
    fallback.query();
    let da = fallback.input("\x1b[?62;c", now);
    assert_eq!(da.write, "\x1b[>4;2m");
    assert!(fallback.modify_other_keys_active());
    assert_eq!(fallback.stop(), "\x1b[<u\x1b[>4;0m");

    assert_eq!(
        parse_negotiation_sequence("\x1b[?7u"),
        Some(NegotiationSequence::KittyFlags(7))
    );
    assert_eq!(
        parse_negotiation_sequence("\x1b[?62;22c"),
        Some(NegotiationSequence::DeviceAttributes)
    );
}

#[test]
fn stdin_buffer_splits_and_pastes() {
    let mut buf = StdinBuffer::new().with_escape_timeout(Duration::from_millis(100));
    assert!(buf.process("\x1b[").is_empty());
    assert_eq!(buf.flush_after(), Some(Duration::from_millis(50)));
    assert_eq!(
        buf.process("1;5A"),
        vec![StdinEvent::Data("\x1b[1;5A".into())]
    );
    assert!(buf.process("\x1b").is_empty());
    assert_eq!(buf.flush_after(), Some(Duration::from_millis(100)));
    assert_eq!(buf.flush(), vec!["\x1b".to_string()]);
    assert_eq!(
        buf.process("x\x1b[200~hi\x1b[201~y"),
        vec![
            StdinEvent::Data("x".into()),
            StdinEvent::Paste("hi".into()),
            StdinEvent::Data("y".into()),
        ]
    );
    assert_eq!(
        buf.process_bytes(&[0xe1]),
        vec![StdinEvent::Data("\x1ba".into())]
    );
}

#[test]
fn parse_sgr_mouse_events() {
    let click = parse_sgr_mouse("\x1b[<0;10;5M").unwrap();
    assert!(click.left_click);
    assert!(!click.release && !click.motion);
    assert_eq!((click.col, click.row, click.wheel), (9, 4, None));

    let release = parse_sgr_mouse("\x1b[<0;10;5m").unwrap();
    assert!(release.release && !release.left_click);

    let wheel_up = parse_sgr_mouse("\x1b[<64;1;1M").unwrap();
    assert_eq!(wheel_up.wheel, Some(-1));
    let wheel_down = parse_sgr_mouse("\x1b[<65;1;1M").unwrap();
    assert_eq!(wheel_down.wheel, Some(1));
    let wheel_horiz = parse_sgr_mouse("\x1b[<66;1;1M").unwrap();
    assert_eq!(wheel_horiz.wheel, None);

    let drag = parse_sgr_mouse("\x1b[<32;4;2M").unwrap();
    assert!(drag.motion && !drag.left_click);

    assert_eq!(parse_sgr_mouse("\x1b[<0;10M"), None);
    assert_eq!(parse_sgr_mouse("plain"), None);
}

#[test]
fn fuzzy_match_and_filter() {
    let exact = fuzzy_match("abc", "abc");
    let partial = fuzzy_match("abc", "axbxc");
    assert!(exact.matches && partial.matches);
    assert!(exact.score < partial.score);

    let swapped = fuzzy_match("abc12", "12abc");
    assert!(swapped.matches);
    assert!(!fuzzy_match("xyz", "abc").matches);

    let items = vec![
        "src/foo_bar.rs".to_string(),
        "src/other.rs".to_string(),
        "tests/foo_bar.rs".to_string(),
    ];
    let filtered = fuzzy_filter(&items, "src fb", |item| item.clone());
    assert_eq!(filtered, vec!["src/foo_bar.rs".to_string()]);
}

#[test]
fn editing_kill_ring_and_words() {
    let mut ring = KillRing::default();
    assert!(ring.is_empty());
    ring.push("world", false, false);
    ring.push("hello ", true, true);
    assert_eq!(ring.peek(), Some("hello world"));
    ring.push("next", false, false);
    assert_eq!(ring.len(), 2);
    ring.rotate();
    assert_eq!(ring.peek(), Some("hello world"));

    let text = "foo_bar baz-qux";
    assert_eq!(find_word_backward(text, text.len()), 12);
    assert_eq!(find_word_forward(text, 0), 7);
    assert_eq!(find_word_forward("baz-qux", 0), 3);
    assert_eq!(prev_grapheme_len("aé", "aé".len()), "é".len());
    assert_eq!(next_grapheme_len("éa", 0), "é".len());
}

#[test]
fn input_editing_mouse_and_render() {
    let keys = KeybindingsManager::new(tui_keybindings(), Vec::new(), KeyContext::default());
    let mut input = Input::new(keys).with_options(Some("> "), Some("type..."), None, None);
    input.focused = true;

    let placeholder_lines = input.render(20);
    assert_eq!(placeholder_lines.len(), 1);
    assert!(placeholder_lines[0].contains("\x1b[7mt\x1b[27mype..."));

    for ch in ["h", "e", "l", "l", "o", " ", "w", "o", "r", "l", "d"] {
        assert_eq!(input.handle_input(ch), None);
    }
    assert_eq!(input.value(), "hello world");

    input.handle_input("\x17");
    assert_eq!(input.value(), "hello ");
    input.handle_input("\x19");
    assert_eq!(input.value(), "hello world");
    input.handle_input("\x1f");
    assert_eq!(input.value(), "hello ");

    input.handle_input("\x1b[200~there\n\x1b[201~");
    assert_eq!(input.value(), "hello there");

    let click = MouseEvent {
        kind: MouseEventType::Press,
        button: MouseButton::Left,
        x: 4,
        y: 0,
        screen_x: 4,
        screen_y: 0,
        width: 20,
        height: 1,
        shift: false,
        alt: false,
        ctrl: false,
        wheel_delta: None,
        click_count: Some(1),
    };
    let mouse_res = input.handle_mouse(&click).unwrap();
    assert_eq!(mouse_res.handled, Some(true));
    assert_eq!(input.cursor(), 2);

    assert_eq!(
        input.handle_input("\r"),
        Some(InputEvent::Submit("hello there".into()))
    );
    assert_eq!(input.handle_input("\x1b"), Some(InputEvent::Escape));
}
