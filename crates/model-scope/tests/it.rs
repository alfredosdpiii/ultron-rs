//! Integration tests for model pattern resolution and model-reference validation.

use model_scope::{ScopeModel, parse_model_pattern, resolve_model_scope};
use ultron_json::JsonValue;

struct FakeModel(&'static str);

impl ScopeModel for FakeModel {
    fn provider(&self) -> &str {
        "p"
    }

    fn id(&self) -> &str {
        self.0
    }

    fn name(&self) -> &str {
        self.0
    }

    fn full_reference_only(&self) -> bool {
        false
    }
}

#[test]
fn partial_match_uses_locale() {
    let models = [FakeModel("a b"), FakeModel("a1")];
    assert_eq!(parse_model_pattern("a", &models, false).model.map(|m| m.0), Some("a1"));

    let accented = [FakeModel("fa"), FakeModel("éa")];
    assert_eq!(
        parse_model_pattern("a", &accented, false).model.map(|m| m.0),
        Some("fa")
    );
}

#[test]
fn validates_model_refs() {
    for valid in ["a/b", "openrouter/x/y-1"] {
        assert!(model_scope::is_model_ref(valid), "{valid}");
        assert_eq!(
            model_scope::model_ref(&JsonValue::from(valid)),
            Ok(valid.to_string())
        );
    }

    for invalid in ["a", "a/", "/b", "a//b", "a/b c", "a/\u{feff}b", ""] {
        assert!(!model_scope::is_model_ref(invalid), "{invalid:?}");
        assert!(model_scope::model_ref(&JsonValue::from(invalid)).is_err());
    }
}

#[test]
fn resolves_glob_and_thinking() {
    let models = [FakeModel("claude-sonnet-4"), FakeModel("gpt-5")];
    let patterns = vec!["p/claude-*:high".to_string(), "gpt:invalid".to_string()];
    let (scoped, diagnostics) = resolve_model_scope(&patterns, &models);

    assert_eq!(scoped.len(), 2);
    assert_eq!(scoped[0].model.id(), "claude-sonnet-4");
    assert_eq!(scoped[0].thinking_level.as_deref(), Some("high"));
    assert_eq!(scoped[1].model.id(), "gpt-5");
    assert_eq!(scoped[1].thinking_level, None);

    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].code, "invalid-thinking-level");
    assert_eq!(
        model_scope::thinking_level(&JsonValue::from("high")),
        Ok("high".to_string())
    );
    assert!(model_scope::thinking_level(&JsonValue::from("turbo")).is_err());
}
