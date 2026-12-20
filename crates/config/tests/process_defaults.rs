//! Process-wide settings defaults (`set_process_defaults`): sit under global
//! and project files, and are never written to disk.

mod common;

use config::settings::{self, SettingsManager};
use ultron_json::JsonValue;

#[test]
fn process_defaults_never_written() {
    let dir = common::TempDir::new("proc-defaults");
    let (agent, cwd) = (dir.path().join("agent"), dir.path().join("cwd"));
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();
    assert!(settings::process_defaults().is_none());
    let before = SettingsManager::create(&cwd, &agent, false);
    assert_eq!(before.settings().get("persona"), None);

    let defaults = ultron_json::parse(r#"{"persona":"ultron","nested":{"a":1,"b":2}}"#)
        .unwrap()
        .as_object()
        .cloned()
        .unwrap();
    settings::set_process_defaults(defaults.clone());

    let other = ultron_json::parse(r#"{"persona":"other"}"#)
        .unwrap()
        .as_object()
        .cloned()
        .unwrap();
    settings::set_process_defaults(other);
    assert_eq!(settings::process_defaults(), Some(&defaults));

    let none = SettingsManager::create(&cwd, &agent, false);
    assert_eq!(none.settings().get("persona"), Some(&JsonValue::from("ultron")));
    assert!(none.global_settings().get("persona").is_none());

    let user_text = r#"{"persona": "off", "nested": {"b": 3}}"#;
    std::fs::write(agent.join("settings.json"), user_text).unwrap();
    let off = SettingsManager::create(&cwd, &agent, false);
    assert_eq!(off.settings().get("persona"), Some(&JsonValue::from("off")));
    assert_eq!(
        off.settings().get("nested"),
        Some(&ultron_json::parse(r#"{"a":1,"b":3}"#).unwrap())
    );
    assert_eq!(std::fs::read_to_string(agent.join("settings.json")).unwrap(), user_text);
}
