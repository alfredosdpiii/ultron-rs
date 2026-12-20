//! `config::env`: the offline flag and the model settings env overrides.

use config::env::{
    CLAUDE_CHILD_MODEL_ENV, CLAUDE_FRAME_MODEL_ENV, CLAUDE_MODEL_ENV, OFFLINE_ENV,
    REVIEW_MODEL_ENV, RLM_FRAME_MODEL_ENV, env_model, model_env_overrides, offline,
};

fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let pairs: Vec<(String, String)> = pairs
        .iter()
        .map(|(key, val)| ((*key).to_string(), (*val).to_string()))
        .collect();
    move |key| pairs.iter().find(|(name, _)| name == key).map(|(_, val)| val.clone())
}

#[test]
fn env_offline_is_truthy_flag() {
    for (value, expected) in [
        ("1", true),
        ("true", true),
        ("TRUE", true),
        ("Yes", true),
        ("0", false),
        ("", false),
        ("no", false),
        ("false", false),
        (" 1", false),
        ("on", false),
    ] {
        assert_eq!(offline(&env(&[(OFFLINE_ENV, value)])), expected, "{value:?}");
    }
    assert!(!offline(&env(&[])));
}

#[test]
fn env_model_overrides_validate_refs() {
    let var = env(&[
        (RLM_FRAME_MODEL_ENV, " groq/llama "),
        (REVIEW_MODEL_ENV, "a//b"),
        (CLAUDE_FRAME_MODEL_ENV, "sonnet"),
        (CLAUDE_CHILD_MODEL_ENV, " haiku "),
        (CLAUDE_MODEL_ENV, "  "),
    ]);
    assert_eq!(
        model_env_overrides(&var),
        [
            ("rlm.frameModel", RLM_FRAME_MODEL_ENV, "groq/llama".to_string()),
            ("claudeCode.childModel", CLAUDE_CHILD_MODEL_ENV, "haiku".to_string()),
        ]
    );
    assert_eq!(
        env_model(&env(&[(REVIEW_MODEL_ENV, "a/b/")]), REVIEW_MODEL_ENV),
        None
    );
    assert_eq!(
        env_model(&env(&[(REVIEW_MODEL_ENV, "a/b c")]), REVIEW_MODEL_ENV),
        None
    );
}
