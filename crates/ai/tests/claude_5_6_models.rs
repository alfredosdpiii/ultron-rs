//! Claude Opus 5.6 and Sonnet 5.6 across the built-in catalogs: the Anthropic API entries take their 5.5
//! predecessors' limits, price and policy, every 5.6 entry defaults to medium effort, and that default sits between a
//! per-model setting and the global `defaultThinkingLevel` when a session picks its level.

use ai::Model;
use ai::claude_subscription::{catalog, fallback};
use ai::model_resolver::{InitialSettings, find_initial_model};

const NEW: [(&str, &str, &str); 2] = [
    ("claude-opus-5-6", "claude-opus-5-5", "Claude Opus 5.6"),
    ("claude-sonnet-5-6", "claude-sonnet-5-5", "Claude Sonnet 5.6"),
];

fn anthropic(id: &str) -> &'static Model {
    ai::models::builtin_model("anthropic", id).unwrap_or_else(|| panic!("anthropic/{id} is in the catalog"))
}

fn subscription(id: &str) -> Model {
    catalog::model(id).unwrap_or_else(|| panic!("claude-subscription/{id}"))
}

#[test]
fn ai_claude_5_6_anthropic_entries_clone_5_5_and_default_to_medium() {
    for (id, predecessor, name) in NEW {
        let model = anthropic(id);
        let base = anthropic(predecessor);
        assert_eq!((model.id.as_str(), model.name.as_str()), (id, name));
        assert_eq!((model.context_window, model.max_tokens), (1_000_000, 128_000), "{id}");
        assert_eq!(model.default_thinking_level.as_deref(), Some("medium"), "{id}");
        assert_eq!(model.cost, base.cost, "{id} costs what {predecessor} costs");
        assert_eq!(model.compat, base.compat, "{id}");
        assert_eq!(model.thinking_level_map, base.thinking_level_map, "{id}");
        assert_eq!(model.prompt_cache, base.prompt_cache, "{id}");
        assert_eq!(model.input_limits, base.input_limits, "{id}");
        assert_eq!(model.input, base.input, "{id}");
        assert_eq!(
            (model.api.as_str(), model.base_url.as_str(), model.reasoning),
            (base.api.as_str(), base.base_url.as_str(), base.reasoning),
            "{id}"
        );
        assert_eq!(
            base.default_thinking_level, None,
            "{predecessor} keeps the global default"
        );
    }
}

#[test]
fn ai_claude_5_6_default_thinking_level_serializes_only_when_set() {
    let opus = serde_json::to_value(anthropic("claude-opus-5-6")).unwrap();
    assert_eq!(opus["defaultThinkingLevel"], "medium");
    let older = serde_json::to_value(anthropic("claude-opus-5-5")).unwrap();
    assert!(older.get("defaultThinkingLevel").is_none(), "{older}");
    let back: Model = serde_json::from_value(opus).unwrap();
    assert_eq!(back.default_thinking_level.as_deref(), Some("medium"));
}

#[test]
fn ai_claude_5_6_claude_code_models_list_with_medium_effort() {
    for (id, label) in [
        ("claude-opus-5-6", "Claude Opus 5.6 (Claude Code CLI)"),
        ("claude-sonnet-5-6", "Claude Sonnet 5.6 (Claude Code CLI)"),
    ] {
        let model = ai::claude_code::MODELS
            .get(id)
            .unwrap_or_else(|| panic!("claude-code/{id}"));
        assert_eq!(model.name, label);
        assert_eq!((model.context_window, model.max_tokens), (1_000_000, 128_000), "{id}");
        assert_eq!(model.default_thinking_level.as_deref(), Some("medium"), "{id}");
        assert!(std::ptr::eq(
            ai::models::builtin_model("claude-code", id).unwrap(),
            model
        ));
    }
    for id in ["opus", "sonnet"] {
        assert_eq!(
            ai::claude_code::MODELS[id].default_thinking_level.as_deref(),
            Some("medium"),
            "claude-code/{id} resolves to a 5.6 model"
        );
    }
    for id in [
        "claude-opus-5-5",
        "claude-fable-5-1",
        "claude-fable-5-2",
        "claude-haiku-5-5",
        "haiku",
    ] {
        assert_eq!(ai::claude_code::MODELS[id].default_thinking_level, None, "{id}");
    }
}

fn initial_level(id: &str, settings: InitialSettings) -> String {
    let settings = InitialSettings {
        default_provider: Some("anthropic".into()),
        default_model_id: Some(id.into()),
        ..settings
    };
    let models = vec![anthropic(id).clone()];
    let (model, level) = find_initial_model(&[], false, &settings, &models, &models, &|_| true);
    assert_eq!(model.map(|m| m.id), Some(id.to_string()));
    level
}

#[test]
fn ai_claude_5_6_initial_level_puts_the_model_default_between_per_model_and_global_settings() {
    let global_high = || InitialSettings {
        default_thinking_level: Some("high".into()),
        ..InitialSettings::default()
    };
    for (id, _, _) in NEW {
        assert_eq!(
            initial_level(id, global_high()),
            "medium",
            "{id} overrides defaultThinkingLevel"
        );
        let per_model = InitialSettings {
            model_thinking_levels: vec![(format!("anthropic/{id}"), "high".into())],
            ..global_high()
        };
        assert_eq!(
            initial_level(id, per_model),
            "high",
            "modelThinkingLevels wins over {id}'s default"
        );
    }
    assert_eq!(initial_level("claude-opus-5-5", global_high()), "high");
}

#[test]
fn ai_claude_subscription_5_6_models_resolve_pinned_with_medium_effort() {
    for (requested, canonical) in [
        ("claude-opus-5-6", "claude-opus-5-6"),
        ("opus", "claude-opus-5-6"),
        ("opus-5.6", "claude-opus-5-6"),
        ("opus-5-6", "claude-opus-5-6"),
        ("claude-opus-5-6[1m]", "claude-opus-5-6"),
        ("claude-sonnet-5-6", "claude-sonnet-5-6"),
        ("sonnet", "claude-sonnet-5-6"),
        ("sonnet-5.6", "claude-sonnet-5-6"),
        ("sonnet-5-6", "claude-sonnet-5-6"),
    ] {
        assert_eq!(catalog::canonical(requested), canonical, "{requested}");
        assert_eq!(
            catalog::native_model(requested).unwrap(),
            format!("{canonical}[1m]"),
            "{requested}"
        );
        assert_eq!(catalog::context_window(requested), 1_000_000, "{requested}");
        assert!(
            !catalog::accepts_thinking_disable(requested),
            "{requested} needs thinking"
        );
        assert_eq!(
            catalog::default_thinking_level(requested),
            Some("medium"),
            "{requested}"
        );
        let model = catalog::model(requested).unwrap();
        assert_eq!(
            (model.context_window, model.max_tokens),
            (1_000_000, 128_000),
            "{requested}"
        );
        assert_eq!(model.default_thinking_level.as_deref(), Some("medium"), "{requested}");
    }
    assert_eq!(
        catalog::version_hint("opus").unwrap(),
        "Opus 5.6 needs Claude Code 2.1.354 or newer; run `claude update`"
    );
    assert_eq!(
        catalog::version_hint("claude-sonnet-5-6").unwrap(),
        "Sonnet 5.6 needs Claude Code 2.1.354 or newer; run `claude update`"
    );
    let routes: Vec<&str> = catalog::pinned_routes().into_iter().map(|(_, id, _)| id).collect();
    let at = |id: &str| routes.iter().position(|r| *r == id).unwrap();
    assert_eq!(at("claude-sonnet-5-6") + 1, at("claude-sonnet-5-5"));
    assert_eq!(at("claude-opus-5-6") + 1, at("claude-opus-5-5"));
    for older in [
        "claude-opus-5-5",
        "claude-sonnet-5-5",
        "haiku",
        "fable",
        "unqualified-future-model",
    ] {
        assert_eq!(catalog::default_thinking_level(older), None, "{older}");
        assert_eq!(catalog::model(older).unwrap().default_thinking_level, None, "{older}");
    }
}

#[test]
fn ai_claude_subscription_fallback_5_6_routes_to_the_api_entry_and_antigravity_5_5() {
    for (id, api_id) in [
        ("claude-opus-5-6", "claude-opus-5-6"),
        ("opus", "claude-opus-5-6"),
        ("claude-sonnet-5-6[1m]", "claude-sonnet-5-6"),
        ("sonnet", "claude-sonnet-5-6"),
    ] {
        let api = fallback::api_model(&subscription(id));
        assert_eq!(
            format!("{}/{}", api.provider, api.id),
            format!("anthropic/{api_id}"),
            "{id}"
        );
        assert_eq!(api.default_thinking_level.as_deref(), Some("medium"), "{id}");
    }
    let agy = |model_id: &str, reasoning: Option<&str>| {
        fallback::antigravity_fallback_model(&subscription(model_id), reasoning)
            .map(|m| format!("{}/{}", m.provider, m.id))
    };
    for (id, family) in [
        ("claude-opus-5-6", "opus"),
        ("opus", "opus"),
        ("claude-sonnet-5-6", "sonnet"),
        ("sonnet", "sonnet"),
    ] {
        for (reasoning, tier) in [(Some("low"), "low"), (None, "medium"), (Some("xhigh"), "high")] {
            assert_eq!(
                agy(id, reasoning).as_deref(),
                Some(format!("antigravity-cli/claude-{family}-5-5-{tier}").as_str()),
                "{id} {reasoning:?}"
            );
        }
    }
}
