//! Built-in model catalog, cost calculation, and thinking-level clamping (`models.ts`).

use ai_types::{Model, ModelCost, OrderedMap};
use std::sync::{LazyLock, Mutex, OnceLock};
use ultron_json::{JsonMap, from_json_str};

pub use ai_types::{calculate_cost, clamp_thinking_level, supported_thinking_levels};

type Catalog = OrderedMap<String, OrderedMap<String, Model>>;

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    let mut raw = String::new();
    for chunk in [
        include_str!("data/models.part00.json"),
        include_str!("data/models.part01.json"),
        include_str!("data/models.part02.json"),
        include_str!("data/models.part03.json"),
        include_str!("data/models.part04.json"),
        include_str!("data/models.part05.json"),
        include_str!("data/models.part06.json"),
        include_str!("data/models.part07.json"),
        include_str!("data/models.part08.json"),
        include_str!("data/models.part09.json"),
        include_str!("data/models.part10.json"),
        include_str!("data/models.part11.json"),
        include_str!("data/models.part12.json"),
        include_str!("data/models.part13.json"),
    ] {
        raw.push_str(chunk);
    }
    from_json_str(&raw).expect("built-in model catalog parses")
});

fn provider_models(provider: &str) -> Option<&'static OrderedMap<String, Model>> {
    if provider == crate::claude_code::PROVIDER {
        return Some(&crate::claude_code::MODELS);
    }
    CATALOG.get(&provider.to_string())
}

/// Built-in providers in catalog order, with `claude-code` last so fallbacks avoid it.
pub fn builtin_providers() -> impl Iterator<Item = &'static str> {
    CATALOG
        .keys()
        .map(String::as_str)
        .chain(std::iter::once(crate::claude_code::PROVIDER))
}

/// Built-in models of `provider` in catalog order; empty for an unknown provider.
pub fn builtin_models(provider: &str) -> impl Iterator<Item = &'static Model> {
    provider_models(provider)
        .into_iter()
        .flat_map(OrderedMap::values)
}

/// Looks up a built-in model, including dynamic `claude-subscription` and `antigravity-cli` ids.
pub fn builtin_model(provider: &str, id: &str) -> Option<&'static Model> {
    if provider == crate::claude_subscription_catalog::PROVIDER {
        return crate::claude_subscription_catalog::interned(id);
    }
    if provider == ANTIGRAVITY_PROVIDER {
        return antigravity_interned(id);
    }
    provider_models(provider)?.get(&id.to_string())
}

pub const ANTIGRAVITY_PROVIDER: &str = config::providers::ANTIGRAVITY_CLI;
pub const ANTIGRAVITY_API: &str = config::providers::ANTIGRAVITY_CLI;
pub const ANTIGRAVITY_REQUEST_KEY: &str = "<antigravity-cli>";

const MAX_ANTIGRAVITY_ID_LEN: usize = 64;
pub const ANTIGRAVITY_DEFAULT_CONTEXT_WINDOW: u64 = 200_000;
pub const ANTIGRAVITY_NEON_CONTEXT_WINDOW: u64 = 512_000;
const ANTIGRAVITY_MAX_TOKENS: u64 = 32_000;

/// Checks whether `id` matches the shape printed by `agy models`.
pub fn antigravity_valid_id(id: &str) -> bool {
    id.len() <= MAX_ANTIGRAVITY_ID_LEN
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'))
}

pub fn antigravity_model(id: &str) -> Option<Model> {
    if !antigravity_valid_id(id) {
        return None;
    }

    let context_window = if id.starts_with("gemini-4-neon") {
        ANTIGRAVITY_NEON_CONTEXT_WINDOW
    } else {
        ANTIGRAVITY_DEFAULT_CONTEXT_WINDOW
    };

    Some(Model {
        id: id.to_string(),
        name: format!("{id} (Antigravity CLI)"),
        api: ANTIGRAVITY_API.to_string(),
        provider: ANTIGRAVITY_PROVIDER.to_string(),
        base_url: "antigravity-cli://agy".to_string(),
        reasoning: true,
        thinking_level_map: None,
        input: vec!["text".to_string(), "image".to_string()],
        input_limits: None,
        cost: ModelCost::default(),
        prompt_cache: None,
        context_window,
        max_tokens: ANTIGRAVITY_MAX_TOKENS,
        sampling_params: None,
        headers: None,
        compat: None,
        request: None,
        extra: JsonMap::new(),
    })
}

const MAX_INTERNED_MODELS: usize = 128;

fn antigravity_interned(id: &str) -> Option<&'static Model> {
    static SLOTS: LazyLock<Box<[OnceLock<Model>]>> =
        LazyLock::new(|| (0..MAX_INTERNED_MODELS).map(|_| OnceLock::new()).collect());
    static IDS: LazyLock<Mutex<Vec<String>>> = LazyLock::new(|| Mutex::new(Vec::new()));
    let mut ids = jsrt::sync::lock(&IDS);
    if let Some(idx) = ids.iter().position(|key| key == id) {
        return SLOTS[idx].get();
    }
    if ids.len() >= MAX_INTERNED_MODELS {
        return None;
    }
    let built = antigravity_model(id)?;
    let idx = ids.len();
    let _ = SLOTS[idx].set(built);
    ids.push(id.to_string());
    SLOTS[idx].get()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ai_types::{ModelCostTier, Usage};

    #[test]
    fn builtin_catalog_order() {
        let providers: Vec<&str> = builtin_providers().collect();
        assert!(providers.contains(&"anthropic"));
        assert!(providers.contains(&"openai"));
        assert_eq!(providers.last(), Some(&crate::claude_code::PROVIDER));

        let claude_models: Vec<&Model> = builtin_models(crate::claude_code::PROVIDER).collect();
        assert!(!claude_models.is_empty());
        assert!(builtin_model("anthropic", "claude-opus-4-8").is_some());
    }

    #[test]
    fn dynamic_models_resolve() {
        let neon = builtin_model(ANTIGRAVITY_PROVIDER, "gemini-4-neon-high").expect("neon model");
        assert_eq!(neon.context_window, ANTIGRAVITY_NEON_CONTEXT_WINDOW);

        let flash =
            builtin_model(ANTIGRAVITY_PROVIDER, "gemini-3.8-flash-high").expect("flash model");
        assert_eq!(flash.context_window, ANTIGRAVITY_DEFAULT_CONTEXT_WINDOW);
        assert!(builtin_model(ANTIGRAVITY_PROVIDER, "../bad").is_none());

        let sub = builtin_model("claude-subscription", "sonnet").expect("subscription model");
        assert_eq!(sub.context_window, 1_000_000);
        assert!(builtin_model("claude-subscription", "claude-haiku-4-5[1m]").is_none());
    }

    #[test]
    fn cost_tiers_and_long_cache() {
        let mut model = antigravity_model("gemini-3.8-flash-high").expect("model");
        model.cost = ModelCost {
            input: 1.0,
            output: 2.0,
            cache_read: 0.2,
            cache_write: 1.25,
            tiers: Some(vec![ModelCostTier {
                input_tokens_above: 100_000.0,
                input: 2.0,
                output: 4.0,
                cache_read: 0.4,
                cache_write: 2.5,
            }]),
        };

        let mut usage = Usage {
            input: 150_000,
            output: 10_000,
            cache_read: 50_000,
            cache_write: 20_000,
            cache_write_1h: Some(5_000),
            ..Usage::default()
        };
        calculate_cost(&model, &mut usage);

        assert!((usage.cost.input - 0.3).abs() < 1e-9);
        assert!((usage.cost.output - 0.04).abs() < 1e-9);
        assert!((usage.cost.cache_read - 0.02).abs() < 1e-9);
        let expected_write = (2.5 * 15_000.0 + 2.0 * 2.0 * 5_000.0) / 1_000_000.0;
        assert!((usage.cost.cache_write - expected_write).abs() < 1e-9);
    }

    #[test]
    fn clamp_thinking_levels() {
        let mut model = antigravity_model("gemini-3.8-flash-high").expect("model");
        assert_eq!(clamp_thinking_level(&model, "xhigh"), "high");

        model.reasoning = false;
        assert_eq!(supported_thinking_levels(&model), vec!["off"]);
        assert_eq!(clamp_thinking_level(&model, "high"), "off");
    }
}
