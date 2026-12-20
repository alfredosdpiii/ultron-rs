//! `durable.model`: global only, defaults to `claude-code/claude-opus-5-5`,
//! and saving merges into `durable` without touching other keys.

use config::settings::SettingsManager;

use crate::common::TempDir;

#[test]
fn durable_model_is_global_only() {
    let dir = TempDir::new("durable-model");
    let (agent, cwd) = (dir.path().join("agent"), dir.path().join("cwd"));
    std::fs::create_dir_all(&agent).unwrap();
    std::fs::create_dir_all(cwd.join(".pi")).unwrap();
    let read = || SettingsManager::create(&cwd, &agent, true).durable_model();
    assert_eq!(read(), "claude-code/claude-opus-5-5");

    std::fs::write(
        cwd.join(".pi/settings.json"),
        r#"{"durable":{"model":"openai/gpt-5.5"}}"#,
    )
    .unwrap();
    assert_eq!(read(), "claude-code/claude-opus-5-5");

    std::fs::write(agent.join("settings.json"), r#"{"durable":{"model":"opus"}}"#).unwrap();
    assert_eq!(read(), "claude-code/claude-opus-5-5");

    std::fs::write(
        agent.join("settings.json"),
        concat!(
            r#"{"defaultProvider":"cliproxyapi","defaultModel":"gpt-6-astra","#,
            r#""durable":{"model":" anthropic/claude-haiku-4-5 ","keep":1}}"#
        ),
    )
    .unwrap();
    assert_eq!(read(), "anthropic/claude-haiku-4-5");

    let mut settings = SettingsManager::create(&cwd, &agent, true);
    settings.set_durable_model("claude-code", "claude-haiku-5-5");
    let file =
        ultron_json::parse(&std::fs::read_to_string(agent.join("settings.json")).unwrap()).unwrap();
    let expected = ultron_json::parse(concat!(
        r#"{"defaultProvider":"cliproxyapi","defaultModel":"gpt-6-astra","#,
        r#""durable":{"model":"claude-code/claude-haiku-5-5","keep":1}}"#
    ))
    .unwrap();
    assert_eq!(file, expected);
    assert_eq!(read(), "claude-code/claude-haiku-5-5");
}
