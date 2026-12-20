//! `<agentDir>/keybindings.json` against packages/coding-agent/src/core/keybindings.ts, replaying
//! fixtures/keybindings-file.json (generate-keybindings-file.mjs): `KeybindingsManager.create(agentDir)` (user
//! bindings, the effective config, conflicts), `migrateKeybindingsConfig` and `reload()`.

use crate::support::JsonExt;
use std::path::Path;

use interactive::keybindings::{Platform, app_keybindings};
use ultron_json::JsonValue as Value;
use tui::keybindings::KeybindingsManager;
use tui::keybindings::UserBindings;
use tui::keybindings_file::{keybindings_path, load_user_bindings, migrate_keybindings_config};

fn fixture() -> Value {
    ultron_json::parse(include_str!("../fixtures/keybindings-file.json")).unwrap()
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("tui-keybindings-file-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write(dir: &Path, content: &Value) {
    let path = keybindings_path(dir);
    match content.as_str() {
        Some(text) => std::fs::write(path, text).unwrap(),
        None => {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// The fixture's `[id, "key" | ["keys"]]` pairs as the manager's user bindings.
fn expected_user(pairs: &Value) -> UserBindings {
    pairs
        .as_array()
        .unwrap()
        .iter()
        .map(|pair| {
            let keys = match &pair.idx(1) {
                Value::String(key) => vec![key.clone()],
                keys => keys
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|k| k.as_str().unwrap().to_string())
                    .collect(),
            };
            (pair.idx(0).as_str().unwrap().to_string(), Some(keys))
        })
        .collect()
}

fn resolved_json(manager: &KeybindingsManager) -> Value {
    Value::Array(
        app_keybindings(Platform::new("linux", false))
            .into_iter()
            .map(|d| (d.id, manager.get_keys(d.id)))
            // `getResolvedBindings`: one key as a string, otherwise the array.
            .map(|(id, keys)| match keys.as_slice() {
                [one] => json!([id, one]),
                _ => json!([id, keys]),
            })
            .collect(),
    )
}

fn manager(user: UserBindings) -> KeybindingsManager {
    KeybindingsManager::new(app_keybindings(Platform::new("linux", false)), user, Default::default())
}

#[test]
fn tui_keybindings_file_load_and_migrate_match_ts_create() {
    let fixture = fixture();
    let definitions = app_keybindings(Platform::new("linux", false));
    let order: Vec<&str> = definitions.iter().map(|d| d.id).collect();
    let dir = temp_dir("create");
    for case in fixture.at("cases").as_array().unwrap() {
        write(&dir, case.at("content"));
        let user = load_user_bindings(&keybindings_path(&dir), &definitions);
        assert_eq!(user, expected_user(case.at("user")), "{}", case.at("content"));
        let m = manager(user);
        assert_eq!(&resolved_json(&m), case.at("resolved"), "{}", case.at("content"));
        if let Some(migrated) = case.at("migrated").as_object() {
            let text = case.at("content").as_str().unwrap();
            let raw = match ultron_json::parse(text.trim_start_matches('\u{feff}')).unwrap() {
                Value::Object(map) => map,
                other => panic!("expected object, got {other}"),
            };
            let (config, renamed) = migrate_keybindings_config(&raw, &order);
            let pairs: Vec<Value> = config.into_iter().map(|(k, v)| json!([k, v])).collect();
            assert_eq!(&Value::Array(pairs), migrated.at("config"), "{text}");
            assert_eq!(&Value::Bool(renamed), migrated.at("migrated"), "{text}");
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn tui_keybindings_file_reload_rereads_the_file_like_ts() {
    let fixture = fixture();
    let definitions = app_keybindings(Platform::new("linux", false));
    let dir = temp_dir("reload");
    for case in fixture.at("reloads").as_array().unwrap() {
        write(&dir, case.at("before"));
        let mut m = manager(load_user_bindings(&keybindings_path(&dir), &definitions));
        write(&dir, case.at("after"));
        let user = load_user_bindings(&keybindings_path(&dir), &definitions);
        assert_eq!(user, expected_user(case.at("user")), "{}", case.at("after"));
        m.set_user_bindings(user);
        assert_eq!(&resolved_json(&m), case.at("resolved"), "{}", case.at("after"));
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// `KEYBINDINGS` per platform against packages/coding-agent keybindings.ts, recorded with the TUI's parity cases
/// (`crates/tui/fixtures/generate-editor.mjs`).
#[test]
fn interactive_app_keybinding_defaults_match_ts_for_each_platform() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/editor-parity.json");
    let f: Value = ultron_json::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
    let defs = |defs: &[tui::keybindings::KeybindingDefinition]| -> Vec<Value> {
        defs.iter()
            .map(|d| json!([d.id, d.default_keys, d.description]))
            .collect()
    };
    for p in f.at("platforms").as_array().unwrap() {
        let platform = Platform::new(p.idx(0).as_str().unwrap(), p.idx(1).as_bool().unwrap());
        assert_eq!(
            &Value::Array(defs(&app_keybindings(platform))),
            p.idx(2),
            "platform {} wsl {}",
            p.idx(0),
            p.idx(1)
        );
    }
}
