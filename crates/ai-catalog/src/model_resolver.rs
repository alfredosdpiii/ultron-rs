//! Model reference resolution (`coding-agent/src/core/model-resolver.ts`): exact and partial
//! pattern matching, model scope resolution, CLI `--provider`/`--model` resolution, and initial
//! model fallback selection.

use ai_types::Model;
use model_scope::{ScopeDiagnostic, ScopeModel, is_valid_thinking_level};

/// Preferred fallback model for each known provider, in declaration order.
pub const DEFAULT_MODEL_PER_PROVIDER: &[(&str, &str)] = &[
    ("amazon-bedrock", "us.anthropic.claude-opus-4-6-v1"),
    ("ant-ling", "Ring-2.6-1T"),
    ("anthropic", "claude-opus-4-8"),
    ("openai", "gpt-5.5"),
    ("azure-openai-responses", "gpt-5.4"),
    ("openai-codex", "gpt-5.5"),
    ("radius", "balanced"),
    ("nvidia", "nvidia/nemotron-3-super-120b-a12b"),
    ("deepseek", "deepseek-v4-pro"),
    ("google", "gemini-3.1-pro-preview"),
    ("google-vertex", "gemini-3.1-pro-preview"),
    ("github-copilot", "gpt-5.4"),
    ("openrouter", "moonshotai/kimi-k2.6"),
    ("vercel-ai-gateway", "zai/glm-5.1"),
    ("xai", "grok-4.7"),
    ("groq", "openai/gpt-oss-120b"),
    ("cerebras", "gpt-oss-120b"),
    ("zai", "glm-5.3"),
    ("zai-coding-cn", "glm-5.3"),
    ("mistral", "devstral-medium-latest"),
    ("minimax", "MiniMax-M2.7"),
    ("minimax-cn", "MiniMax-M2.7"),
    ("moonshotai", "kimi-k2.6"),
    ("moonshotai-cn", "kimi-k2.6"),
    ("huggingface", "moonshotai/Kimi-K2.6"),
    ("fireworks", "accounts/fireworks/models/kimi-k2p6"),
    ("together", "moonshotai/Kimi-K2.6"),
    ("baseten", "zai-org/GLM-5.2"),
    ("opencode", "kimi-k2.6"),
    ("opencode-go", "kimi-k2.6"),
    ("kimi-coding", "kimi-for-coding"),
    ("meta", "muse-spark-1.3"),
    ("cloudflare-workers-ai", "@cf/moonshotai/kimi-k2.6"),
    ("cloudflare-ai-gateway", "workers-ai/@cf/moonshotai/kimi-k2.6"),
    ("qwen-token-plan", "qwen3.7-max"),
    ("qwen-token-plan-cn", "qwen3.7-max"),
    ("qwen-token-plan-individual", "qwen3.8-max"),
    ("xiaomi", "mimo-v2.5-pro"),
    ("xiaomi-token-plan-cn", "mimo-v2.5-pro"),
    ("xiaomi-token-plan-ams", "mimo-v2.5-pro"),
    ("xiaomi-token-plan-sgp", "mimo-v2.5-pro"),
    ("subq", "subq-savant-1.4"),
];

fn default_model_id(provider: &str) -> Option<&'static str> {
    DEFAULT_MODEL_PER_PROVIDER
        .iter()
        .find(|(prov, _)| *prov == provider)
        .map(|(_, id)| *id)
}

/// Returns whether `model` is a Claude Code CLI model (full-reference only).
pub fn is_claude_code_model(model: &Model) -> bool {
    model.api == crate::claude_code::API
}

/// Local adapter implementing [`ScopeModel`] for `&Model` without violating orphan rules.
struct ScopeModelRef<'a>(&'a Model);

impl ScopeModel for ScopeModelRef<'_> {
    fn provider(&self) -> &str {
        &self.0.provider
    }

    fn id(&self) -> &str {
        &self.0.id
    }

    fn name(&self) -> &str {
        &self.0.name
    }

    fn full_reference_only(&self) -> bool {
        config::providers::full_reference_only(&self.0.provider, &self.0.api)
    }
}

fn model_reference(model: &Model) -> String {
    format!("{}/{}", model.provider, model.id)
}

fn same_model(left: &Model, right: &Model) -> bool {
    left.id == right.id && left.provider == right.provider
}

/// A model chosen by a pattern, with the thinking level the pattern named.
#[derive(Clone, Debug, PartialEq)]
pub struct ScopedModel {
    pub model: Model,
    pub thinking_level: Option<String>,
}

/// Result of parsing a single model pattern.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedModel {
    pub model: Option<Model>,
    pub thinking_level: Option<String>,
    pub warning: Option<String>,
}

/// Parses a model pattern against `models`, returning an owned model on match.
pub fn parse_model_pattern(
    pattern: &str,
    models: &[Model],
    allow_invalid_fallback: bool,
) -> ParsedModel {
    let adapters: Vec<ScopeModelRef<'_>> = models.iter().map(ScopeModelRef).collect();
    let parsed = model_scope::parse_model_pattern(pattern, &adapters, allow_invalid_fallback);
    ParsedModel {
        model: parsed.model.map(|entry| entry.0.clone()),
        thinking_level: parsed.thinking_level,
        warning: parsed.warning,
    }
}

/// Resolves `--models` / `enabledModels` patterns against `models`.
pub fn resolve_model_scope(
    patterns: &[String],
    models: &[Model],
) -> (Vec<ScopedModel>, Vec<ScopeDiagnostic>) {
    let adapters: Vec<ScopeModelRef<'_>> = models.iter().map(ScopeModelRef).collect();
    let (scoped, diagnostics) = model_scope::resolve_model_scope(patterns, &adapters);
    let owned = scoped
        .into_iter()
        .map(|entry| ScopedModel {
            model: entry.model.0.clone(),
            thinking_level: entry.thinking_level,
        })
        .collect();
    (owned, diagnostics)
}

/// Result of resolving CLI `--provider` and `--model` flags.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CliModel {
    pub model: Option<Model>,
    pub thinking_level: Option<String>,
    pub warning: Option<String>,
    pub error: Option<String>,
}

impl CliModel {
    fn found(model: &Model) -> Self {
        CliModel {
            model: Some(model.clone()),
            ..CliModel::default()
        }
    }
}

fn build_fallback_model(provider: &str, id: &str, models: &[Model]) -> Option<Model> {
    let ours: Vec<&Model> = models.iter().filter(|model| model.provider == provider).collect();
    let first = *ours.first()?;
    let base = default_model_id(provider)
        .and_then(|default_id| ours.iter().copied().find(|model| model.id == default_id))
        .unwrap_or(first);
    let mut model = base.clone();
    model.id = id.to_string();
    model.name = id.to_string();
    Some(model)
}

fn canonical_provider(models: &[Model], name: &str) -> Option<String> {
    let lower = name.to_lowercase();
    models
        .iter()
        .rev()
        .find(|model| model.provider.to_lowercase() == lower)
        .map(|model| model.provider.clone())
}

fn is_raw_exact(model: &Model, lower: &str) -> bool {
    model.id.to_lowercase() == lower || model_reference(model).to_lowercase() == lower
}

fn resolve_explicit_provider(
    cli_provider: Option<&str>,
    models: &[Model],
) -> Result<Option<String>, String> {
    let Some(name) = cli_provider.filter(|prov| !prov.is_empty()) else {
        return Ok(None);
    };
    canonical_provider(models, name).map(Some).ok_or_else(|| {
        format!("Unknown provider \"{name}\". Use --list-models to see available providers/models.")
    })
}

fn resolve_unscoped_exact(
    cli_model: &str,
    lower: &str,
    models: &[Model],
    has_auth: &dyn Fn(&str) -> bool,
) -> Option<CliModel> {
    let exact: Vec<&Model> = models.iter().filter(|model| is_raw_exact(model, lower)).collect();
    if exact.is_empty() {
        return None;
    }
    if exact.len() == 1 {
        return Some(CliModel::found(exact[0]));
    }

    let authenticated: Vec<&Model> = exact
        .iter()
        .copied()
        .filter(|model| has_auth(&model.provider))
        .collect();
    if authenticated.len() == 1 {
        return Some(CliModel::found(authenticated[0]));
    }

    let mut refs: Vec<String> = exact.iter().map(|model| model_reference(model)).collect();
    refs.sort_by(|left, right| jsrt::collate::locale_compare(left, right));
    let hint = if authenticated.is_empty() {
        "No matching provider is authenticated."
    } else {
        "More than one matching provider is authenticated."
    };
    let joined_refs = refs.join(", ");
    Some(CliModel {
        error: Some(format!(
            concat!(
                "Model \"{}\" is ambiguous across providers: {}. ",
                "{} Use --provider or provider/model.",
            ),
            cli_model, joined_refs, hint
        )),
        ..CliModel::default()
    })
}

fn strip_provider_prefix(cli_model: &str, provider: &str) -> Option<String> {
    let prefix = format!("{provider}/");
    if cli_model.to_lowercase().starts_with(&prefix.to_lowercase()) {
        return cli_model.get(prefix.len()..).map(str::to_string);
    }
    None
}

fn resolve_parsed_match(
    parsed: ParsedModel,
    inferred: bool,
    lower: &str,
    models: &[Model],
    has_auth: &dyn Fn(&str) -> bool,
) -> CliModel {
    if inferred
        && let Some(model) = &parsed.model
        && !has_auth(&model.provider)
    {
        let authenticated: Vec<&Model> = models
            .iter()
            .filter(|entry| entry.id.to_lowercase() == lower && !same_model(entry, model))
            .filter(|entry| has_auth(&entry.provider))
            .collect();
        if authenticated.len() == 1 {
            return CliModel::found(authenticated[0]);
        }
    }
    CliModel {
        model: parsed.model,
        thinking_level: parsed.thinking_level,
        warning: parsed.warning,
        error: None,
    }
}

fn resolve_inferred_fallback(cli_model: &str, lower: &str, models: &[Model]) -> Option<CliModel> {
    if let Some(exact) = models.iter().find(|model| is_raw_exact(model, lower)) {
        return Some(CliModel::found(exact));
    }
    let fallback = parse_model_pattern(cli_model, models, false);
    fallback.model.map(|model| CliModel {
        model: Some(model),
        thinking_level: fallback.thinking_level,
        warning: fallback.warning,
        error: None,
    })
}

fn resolve_custom_provider_model(
    provider: &str,
    pattern: &str,
    cli_thinking: Option<&str>,
    prior_warning: Option<&str>,
    models: &[Model],
) -> Option<CliModel> {
    let mut id = pattern.to_string();
    let mut thinking = None;
    if cli_thinking.is_none()
        && let Some((head, suffix)) = pattern.rsplit_once(':')
        && is_valid_thinking_level(suffix)
    {
        id = head.to_string();
        thinking = Some(suffix.to_string());
    }

    let mut model = build_fallback_model(provider, &id, models)?;
    if cli_thinking.or(thinking.as_deref()).is_some_and(|level| level != "off") {
        model.reasoning = true;
    }

    let note = format!("Model \"{id}\" not found for provider \"{provider}\". Using custom model id.");
    let warning = match prior_warning {
        Some(prev) => format!("{prev} {note}"),
        None => note,
    };
    Some(CliModel {
        model: Some(model),
        thinking_level: thinking,
        warning: Some(warning),
        error: None,
    })
}

fn infer_provider_and_pattern(
    explicit: Option<String>,
    cli_provider: Option<&str>,
    cli_model: &str,
    models: &[Model],
) -> (Option<String>, String, bool) {
    if explicit.is_none()
        && let Some((head, rest)) = cli_model.split_once('/')
        && let Some(found) = canonical_provider(models, head)
    {
        return (Some(found), rest.to_string(), true);
    }

    let pattern = if cli_provider.is_some()
        && let Some(prov) = explicit.as_deref()
        && let Some(stripped) = strip_provider_prefix(cli_model, prov)
    {
        stripped
    } else {
        cli_model.to_string()
    };
    (explicit, pattern, false)
}

struct CandidateContext<'a> {
    provider: Option<&'a str>,
    pattern: &'a str,
    cli_model: &'a str,
    lower: &'a str,
    inferred: bool,
    cli_thinking: Option<&'a str>,
}

/// Resolves `--provider` and `--model` against `models` using `has_auth` for disambiguation.
pub fn resolve_cli_model(
    cli_provider: Option<&str>,
    cli_model: Option<&str>,
    cli_thinking: Option<&str>,
    models: &[Model],
    has_auth: &dyn Fn(&str) -> bool,
) -> CliModel {
    let Some(cli_model) = cli_model.filter(|raw| !raw.is_empty()) else {
        return CliModel::default();
    };
    if models.is_empty() {
        return CliModel {
            error: Some(
                "No models available. Check your installation or add models to models.json.".into(),
            ),
            ..CliModel::default()
        };
    }

    let explicit = match resolve_explicit_provider(cli_provider, models) {
        Ok(prov) => prov,
        Err(error) => {
            return CliModel {
                error: Some(error),
                ..CliModel::default()
            };
        }
    };

    let (provider, pattern, inferred) =
        infer_provider_and_pattern(explicit, cli_provider, cli_model, models);
    let lower = cli_model.to_lowercase();
    if provider.is_none()
        && let Some(exact) = resolve_unscoped_exact(cli_model, &lower, models, has_auth)
    {
        return exact;
    }

    let ctx = CandidateContext {
        provider: provider.as_deref(),
        pattern: &pattern,
        cli_model,
        lower: &lower,
        inferred,
        cli_thinking,
    };
    resolve_with_candidates(&ctx, models, has_auth)
}

fn resolve_with_candidates(
    ctx: &CandidateContext<'_>,
    models: &[Model],
    has_auth: &dyn Fn(&str) -> bool,
) -> CliModel {
    let candidates: Vec<Model> = match ctx.provider {
        Some(prov) => models.iter().filter(|model| model.provider == prov).cloned().collect(),
        None => models.to_vec(),
    };

    let parsed = parse_model_pattern(ctx.pattern, &candidates, false);
    if parsed.model.is_some() {
        return resolve_parsed_match(parsed, ctx.inferred, ctx.lower, models, has_auth);
    }
    if ctx.inferred
        && let Some(fallback) = resolve_inferred_fallback(ctx.cli_model, ctx.lower, models)
    {
        return fallback;
    }
    if let Some(prov) = ctx.provider
        && let Some(custom) = resolve_custom_provider_model(
            prov,
            ctx.pattern,
            ctx.cli_thinking,
            parsed.warning.as_deref(),
            models,
        )
    {
        return custom;
    }

    let display = match ctx.provider {
        Some(prov) => format!("{prov}/{}", ctx.pattern),
        None => ctx.cli_model.to_string(),
    };
    CliModel {
        warning: parsed.warning,
        error: Some(format!(
            "Model \"{display}\" not found. Use --list-models to see available models."
        )),
        ..CliModel::default()
    }
}

/// Saved settings read by [`find_initial_model`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InitialSettings {
    pub default_provider: Option<String>,
    pub default_model_id: Option<String>,
    pub default_thinking_level: Option<String>,
    pub model_thinking_levels: Vec<(String, String)>,
}

impl InitialSettings {
    fn per_model(&self, provider: &str, id: &str) -> Option<String> {
        let key = format!("{provider}/{id}");
        self.model_thinking_levels
            .iter()
            .find(|(entry_key, _)| *entry_key == key)
            .map(|(_, value)| value.clone())
    }
}

fn resolve_thinking_level(
    explicit: Option<&str>,
    settings: &InitialSettings,
    provider: &str,
    id: &str,
) -> String {
    explicit
        .map(str::to_string)
        .or_else(|| settings.per_model(provider, id))
        .or_else(|| settings.default_thinking_level.clone())
        .unwrap_or_else(|| model_scope::DEFAULT_THINKING_LEVEL.into())
}

fn pick_fallback_model(available: &[Model]) -> Option<Model> {
    let eligible: Vec<&Model> = available
        .iter()
        .filter(|model| {
            !is_claude_code_model(model) && model.provider != crate::models::ANTIGRAVITY_PROVIDER
        })
        .collect();
    DEFAULT_MODEL_PER_PROVIDER
        .iter()
        .find_map(|(provider, id)| {
            eligible
                .iter()
                .copied()
                .find(|model| model.provider == *provider && model.id == *id)
        })
        .or(eligible.first().copied())
        .cloned()
}

/// Selects the initial model and thinking level from scoped models, saved defaults, or fallbacks.
pub fn find_initial_model(
    scoped: &[ScopedModel],
    is_continuing: bool,
    settings: &InitialSettings,
    models: &[Model],
    available: &[Model],
    has_auth: &dyn Fn(&str) -> bool,
) -> (Option<Model>, String) {
    if let Some(first) = scoped.first().filter(|_| !is_continuing) {
        let thinking = resolve_thinking_level(
            first.thinking_level.as_deref(),
            settings,
            &first.model.provider,
            &first.model.id,
        );
        return (Some(first.model.clone()), thinking);
    }

    if let (Some(provider), Some(id)) = (&settings.default_provider, &settings.default_model_id)
        && let Some(found) = models
            .iter()
            .find(|model| &model.provider == provider && &model.id == id)
        && has_auth(&found.provider)
    {
        let thinking = resolve_thinking_level(None, settings, provider, id);
        return (Some(found.clone()), thinking);
    }

    (
        pick_fallback_model(available),
        model_scope::DEFAULT_THINKING_LEVEL.into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{builtin_model, builtin_models};

    fn sample_models() -> Vec<Model> {
        let mut list = Vec::new();
        if let Some(opus) = builtin_model("anthropic", "claude-opus-4-8") {
            list.push(opus.clone());
        }
        if let Some(gpt) = builtin_model("openai", "gpt-5.5") {
            list.push(gpt.clone());
        }
        list.extend(builtin_models(crate::claude_code::PROVIDER).cloned());
        list
    }

    #[test]
    fn cli_prefix_and_thinking() {
        let models = sample_models();
        let resolved = resolve_cli_model(
            None,
            Some("anthropic/claude-opus-4-8:high"),
            None,
            &models,
            &|_| true,
        );
        assert_eq!(resolved.error, None);
        assert_eq!(
            resolved.model.as_ref().map(|entry| entry.id.as_str()),
            Some("claude-opus-4-8")
        );
        assert_eq!(resolved.thinking_level.as_deref(), Some("high"));
    }

    #[test]
    fn cli_custom_id_fallback() {
        let models = sample_models();
        let resolved = resolve_cli_model(
            Some("openai"),
            Some("gpt-custom-99:high"),
            None,
            &models,
            &|_| true,
        );
        assert_eq!(resolved.error, None);
        let model = resolved.model.expect("fallback model");
        assert_eq!(model.id, "gpt-custom-99");
        assert!(model.reasoning);
        assert!(
            resolved
                .warning
                .as_deref()
                .is_some_and(|msg| msg.contains("Using custom model id"))
        );
    }

    #[test]
    fn initial_skips_claude_code() {
        let models = sample_models();
        let claude_only: Vec<Model> = builtin_models(crate::claude_code::PROVIDER).cloned().collect();
        let (picked, _) = find_initial_model(
            &[],
            false,
            &InitialSettings::default(),
            &claude_only,
            &claude_only,
            &|_| true,
        );
        assert_eq!(picked, None);

        let (default_picked, level) = find_initial_model(
            &[],
            false,
            &InitialSettings::default(),
            &models,
            &models,
            &|_| true,
        );
        assert_eq!(default_picked.as_ref().map(|entry| entry.provider.as_str()), Some("anthropic"));
        assert_eq!(level, model_scope::DEFAULT_THINKING_LEVEL);
    }
}
