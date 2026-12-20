//! Typed reads of the settings keys the session, the worker, the host and the
//! TUI apply, over a settings object so a composed session reads them as a
//! [`crate::settings::SettingsManager`] does; plus the value sets of the
//! enumerated settings, which `/settings` offers and validates.

use std::path::Path;

use ultron_json::{JsonMap, JsonValue};

use crate::paths::expand_tilde;
use crate::settings::{Settings, model_ref, token_cap};

/// `steeringMode` and `followUpMode`: deliver every queued message at once, or
/// one per turn.
pub const QUEUE_ALL: &str = "all";
pub const QUEUE_ONE_AT_A_TIME: &str = "one-at-a-time";
/// A session's queue mode when the settings name none.
pub const QUEUE_DEFAULT: &str = QUEUE_ALL;
pub const QUEUE_MODES: [&str; 2] = [QUEUE_ALL, QUEUE_ONE_AT_A_TIME];
/// `transport`: the preferred transport where a provider has several.
pub const TRANSPORTS: [&str; 4] = ["sse", "websocket", "websocket-cached", "auto"];
pub const CACHE_WARMING_MODES: [&str; 3] = ["off", "streaming", "idle"];
pub const TREE_FILTER_MODES: [&str; 5] = [
    "default",
    "no-tools",
    "user-only",
    "labeled-only",
    "all",
];
pub const DOUBLE_ESCAPE_ACTIONS: [&str; 3] = ["fork", "tree", "none"];
/// `markdown.mermaid`.
pub const MERMAID_MODES: [&str; 3] = ["off", "final", "streaming"];
pub const TUI_MODES: [&str; 2] = ["regular", "fullscreen"];
pub const FULLSCREEN_EXIT_OUTPUTS: [&str; 2] = ["transcript", "resume-hint"];
pub const FULLSCREEN_SCROLLBARS: [&str; 3] = ["hidden", "auto", "always"];
/// `persona`: the Ultron persona (`personality.md` in the system prompt), or off.
pub const PERSONA_KEY: &str = "persona";
pub const PERSONA_ULTRON: &str = "ultron";
pub const PERSONA_OFF: &str = "off";
pub const PERSONA_VALUES: [&str; 2] = [PERSONA_ULTRON, PERSONA_OFF];
/// `defaultProjectTrust`.
pub const PROJECT_TRUST_DEFAULTS: [&str; 3] = ["ask", "always", "never"];

/// `parseHttpIdleTimeoutMs`, used for every timeout setting: a non-negative
/// number of milliseconds (floored), a numeric string (`Number(text)`), or
/// `"disabled"` (0). `None` for anything else.
pub fn parse_timeout_ms(value: &JsonValue) -> Option<f64> {
    let parsed = match value {
        JsonValue::String(text) => {
            let trimmed = jsrt::string::trim(text);
            if trimmed.eq_ignore_ascii_case("disabled") {
                return Some(0.0);
            }
            if trimmed.is_empty() {
                return None;
            }
            jsrt::number::parse(trimmed)
        }
        JsonValue::Number(num) => num.as_f64()?,
        _ => return None,
    };
    (parsed.is_finite() && parsed >= 0.0).then(|| parsed.floor())
}

/// `getTerminalCapabilityOverrides`: what the settings force over the detected
/// terminal capabilities.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CapabilityOverrides {
    pub images: Option<Option<&'static str>>,
    pub true_color: Option<bool>,
    pub hyperlinks: Option<bool>,
}

/// `shellPath` with `~` expanded; an empty string stays empty.
pub fn shell_path(settings: &Settings, home: &Path) -> Option<String> {
    match settings.get("shellPath")?.as_str()? {
        "" => Some(String::new()),
        path => Some(expand_tilde(path, home).to_string_lossy().into_owned()),
    }
}

/// `shellCommandPrefix`: prepended (with a newline) to a user `!` command.
pub fn shell_command_prefix(settings: &Settings) -> Option<String> {
    settings.get("shellCommandPrefix")?.as_str().map(str::to_string)
}

pub fn thinking_budgets(settings: &Settings) -> Option<&JsonValue> {
    settings.get("thinkingBudgets").filter(|val| !val.is_null())
}

/// `websocketConnectTimeoutMs`: a non-negative number (floored), a numeric
/// string, or `"disabled"` (0); absent is `None`; anything else fails.
pub fn websocket_connect_timeout_ms(settings: &Settings) -> Result<Option<f64>, String> {
    let Some(value) = settings.get("websocketConnectTimeoutMs") else {
        return Ok(None);
    };
    parse_timeout_ms(value).map(Some).ok_or_else(|| {
        format!(
            "Invalid websocketConnectTimeoutMs setting: {}",
            jsrt::value::string(Some(value))
        )
    })
}

pub fn terminal_capability_overrides(settings: &Settings) -> CapabilityOverrides {
    let terminal = settings.get("terminal");
    let field = |key: &str| terminal.and_then(|term| term.get(key));
    CapabilityOverrides {
        images: match field("images") {
            Some(JsonValue::String(val)) if val == "kitty" => Some(Some("kitty")),
            Some(JsonValue::String(val)) if val == "iterm2" => Some(Some("iterm2")),
            Some(JsonValue::Bool(false)) => Some(None),
            _ => None,
        },
        true_color: field("trueColor").and_then(JsonValue::as_bool),
        hyperlinks: field("hyperlinks").and_then(JsonValue::as_bool),
    }
}

/// `markdown.codeBlockIndent`, default two spaces.
pub fn code_block_indent(settings: &Settings) -> String {
    settings
        .get("markdown")
        .and_then(|md| md.get("codeBlockIndent"))
        .and_then(JsonValue::as_str)
        .unwrap_or("  ")
        .to_string()
}

/// `warnings.anthropicExtraUsage`: only an explicit `false` turns it off.
pub fn anthropic_extra_usage_warning(settings: &Settings) -> bool {
    settings.get("warnings").and_then(|warn| warn.get("anthropicExtraUsage"))
        != Some(&JsonValue::Bool(false))
}

pub const CLEAR_ON_SHRINK_ENV: &str = "PI_CLEAR_ON_SHRINK";
pub const HARDWARE_CURSOR_ENV: &str = "PI_HARDWARE_CURSOR";

/// `DEFAULT_HTTP_IDLE_TIMEOUT_MS`: five minutes.
pub const DEFAULT_HTTP_IDLE_TIMEOUT_MS: u64 = 300_000;
/// What a disabled (0) idle timeout becomes as a request timeout (`2147483647`).
pub const DISABLED_REQUEST_TIMEOUT_MS: u64 = 2_147_483_647;

/// `getRlmModelSettings`: the models of RLM frames and subagents (global only).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RlmModelSettings {
    pub frame_model: Option<String>,
    /// A `claude-code/*` child model runs its tool lanes on the Claude subscription.
    pub child_model: Option<String>,
    pub frame_thinking: Option<String>,
    /// `rlm.mapTokens`: token cap of a top-level `rlm.map`; unset or `"off"` is none.
    pub map_tokens: Option<u64>,
    /// `rlm.raceModels`: `provider/model` refs subagent races run on.
    pub race_models: Vec<String>,
    /// `rlm.roles`: role-to-`provider/model` routing map.
    pub roles: std::collections::BTreeMap<String, String>,
}

/// `getWorktreeSettings`: the default setup of subagent worktrees.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorktreeSettings {
    pub link: Option<Vec<String>>,
    pub copy: Option<Vec<String>>,
    /// The trimmed `setupCommand`, when not empty.
    pub command: Option<String>,
    /// Optional `clove` backend mode (`auto`, `always`, `off`).
    pub clove: Option<String>,
}

/// `getProviderRetrySettings`: `retry.provider.{timeoutMs, maxRetries, maxRetryDelayMs}`.
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderRetrySettings {
    pub timeout_ms: Option<JsonValue>,
    pub max_retries: Option<JsonValue>,
    pub max_retry_delay_ms: JsonValue,
}

fn paths(value: Option<&JsonValue>) -> Option<Vec<String>> {
    let items = value?.as_array()?;
    Some(
        items
            .iter()
            .filter_map(JsonValue::as_str)
            .filter(|path| !path.trim().is_empty())
            .map(str::to_string)
            .collect(),
    )
}

fn object(value: Option<&JsonValue>) -> Option<&JsonMap> {
    value?.as_object()
}

fn trimmed_string(map: &JsonMap, key: &str) -> Option<String> {
    map.get(key)
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|val| !val.is_empty())
        .map(str::to_string)
}

/// `getWorktreeSettings` over merged settings.
pub fn worktree_settings(settings: &Settings) -> WorktreeSettings {
    let singular_clove = object(settings.get("worktree"))
        .and_then(|wt| trimmed_string(wt, "clove"));

    let Some(configured) = object(settings.get("worktrees")) else {
        return WorktreeSettings {
            clove: singular_clove,
            ..WorktreeSettings::default()
        };
    };

    let command = trimmed_string(configured, "setupCommand");
    let clove = trimmed_string(configured, "clove").or(singular_clove);

    WorktreeSettings {
        link: paths(configured.get("link")),
        copy: paths(configured.get("copy")),
        command,
        clove,
    }
}

/// `getHttpIdleTimeoutMs`: the setting, else five minutes; invalid fails.
pub fn http_idle_timeout_ms(settings: &Settings) -> Result<u64, String> {
    match settings.get("httpIdleTimeoutMs") {
        None => Ok(DEFAULT_HTTP_IDLE_TIMEOUT_MS),
        Some(value) => parse_timeout_ms(value).map(|ms| ms as u64).ok_or_else(|| {
            let shown = jsrt::value::string(Some(value));
            format!("Invalid httpIdleTimeoutMs setting: {shown}")
        }),
    }
}

/// `getProviderRetrySettings` over merged settings.
pub fn provider_retry_settings(
    settings: &Settings,
) -> ProviderRetrySettings {
    let provider = settings.get("retry").and_then(|retry| retry.get("provider"));
    let field = |key: &str| provider.and_then(|prov| prov.get(key)).cloned();
    ProviderRetrySettings {
        timeout_ms: field("timeoutMs"),
        max_retries: field("maxRetries"),
        max_retry_delay_ms: field("maxRetryDelayMs")
            .filter(|val| !val.is_null())
            .unwrap_or_else(|| JsonValue::from(60_000)),
    }
}

/// `providerRequestOptions`: `{timeoutMs, maxRetries?, maxRetryDelayMs}`.
pub fn provider_request_options(settings: &Settings) -> Result<JsonValue, String> {
    let provider = provider_retry_settings(settings);
    let timeout = match provider.timeout_ms.filter(|val| !val.is_null()) {
        Some(timeout) => timeout,
        None => match http_idle_timeout_ms(settings)? {
            0 => JsonValue::from(DISABLED_REQUEST_TIMEOUT_MS),
            ms => JsonValue::from(ms),
        },
    };
    let mut options = JsonMap::new();
    options.insert("timeoutMs".into(), timeout);
    if let Some(retries) = provider.max_retries {
        options.insert("maxRetries".into(), retries);
    }
    options.insert("maxRetryDelayMs".into(), provider.max_retry_delay_ms);
    Ok(JsonValue::Object(options))
}

/// `getShowHardwareCursor`: the setting, else `PI_HARDWARE_CURSOR=1`.
pub fn show_hardware_cursor(settings: &Settings, var: &dyn Fn(&str) -> Option<String>) -> bool {
    match settings.get("showHardwareCursor").and_then(JsonValue::as_bool) {
        Some(on) => on,
        None => var(HARDWARE_CURSOR_ENV).as_deref() == Some("1"),
    }
}

/// `getClearOnShrink`: `terminal.clearOnShrink`, else `PI_CLEAR_ON_SHRINK=1`.
pub fn clear_on_shrink(settings: &Settings, var: &dyn Fn(&str) -> Option<String>) -> bool {
    match settings
        .get("terminal")
        .and_then(|term| term.get("clearOnShrink"))
        .and_then(JsonValue::as_bool)
    {
        Some(on) => on,
        None => var(CLEAR_ON_SHRINK_ENV).as_deref() == Some("1"),
    }
}

/// `getRlmModelSettings` over the global settings.
pub fn rlm_model_settings(global: &Settings) -> RlmModelSettings {
    let Some(configured) = object(global.get("rlm")) else {
        return RlmModelSettings::default();
    };
    let frame_thinking = configured
        .get("frameThinking")
        .and_then(JsonValue::as_str)
        .filter(|level| model_scope::THINKING_LEVELS.contains(level))
        .map(str::to_string);
    RlmModelSettings {
        frame_model: model_ref(configured.get("frameModel")),
        child_model: model_ref(configured.get("childModel")),
        frame_thinking,
        map_tokens: token_cap(configured.get("mapTokens")),
        race_models: configured
            .get("raceModels")
            .and_then(JsonValue::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| model_ref(Some(item)))
            .collect(),
        roles: configured
            .get("roles")
            .and_then(JsonValue::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(role, value)| {
                let role = role.trim();
                (!role.is_empty())
                    .then(|| model_ref(Some(value)).map(|model| (role.to_string(), model)))?
            })
            .collect(),
    }
}

/// `rlm.resultFooter` (global): off unless `true`.
pub fn result_footer(global: &Settings) -> bool {
    object(global.get("rlm")).and_then(|rlm| rlm.get("resultFooter"))
        == Some(&JsonValue::Bool(true))
}

/// `getReviewModel`: `review.model` of the global settings.
pub fn review_model(global: &Settings) -> Option<String> {
    model_ref(object(global.get("review"))?.get("model"))
}

/// `memory.backend` (global only): the memory backends a profile may choose.
pub const MEMORY_BACKENDS: [&str; 3] = ["memory-log", "memorantado", "hindsight"];

/// The memory backend `text` names (trimmed, any case), when it names one.
pub fn memory_backend_name(text: &str) -> Option<&'static str> {
    let trimmed = jsrt::string::trim(text);
    MEMORY_BACKENDS
        .into_iter()
        .find(|name| name.eq_ignore_ascii_case(trimmed))
}

/// `memory.backend` of the global settings, when it names a backend.
pub fn memory_backend(global: &Settings) -> Option<&'static str> {
    object(global.get("memory"))?
        .get("backend")?
        .as_str()
        .and_then(memory_backend_name)
}

/// The judge seat's backends, in the order `judge.provider` may name them.
pub const JUDGE_BACKENDS: [&str; 3] = ["subq", "jev", "d1"];
/// `judge.model` when unset: the newest Jev.
pub const JUDGE_DEFAULT_MODEL: &str = "jev-latest";
/// `judge.subq.model` when unset: SubQ Snap 1.3.
pub const JUDGE_DEFAULT_SUBQ_MODEL: &str = "subq-snap-1.3";
/// `judge.subq.pricePerMTok` when unset: $0.04 per million input tokens.
pub const JUDGE_DEFAULT_SUBQ_PRICE_PER_MTOK: f64 = 0.04;
/// `judge.maxCalls` when unset: backend calls one judge seat may make.
pub const JUDGE_DEFAULT_MAX_CALLS: u64 = 1000;

/// `judge.*` (global only): the judge seat's backends and limits.
#[derive(Clone, Debug, PartialEq)]
pub struct JudgeSettings {
    pub providers: Vec<String>,
    pub d1_url: Option<String>,
    pub model: String,
    pub subq_model: String,
    pub subq_price_per_mtok: f64,
    pub escalate_model: Option<String>,
    pub fallback_model: Option<String>,
    pub thresholds: JsonMap,
    pub budget_usd: Option<f64>,
    pub max_calls: u64,
    pub jev_price_per_mtok: Option<f64>,
}

fn threshold(value: &JsonValue) -> Option<f64> {
    value.as_f64().filter(|val| (0.0..=1.0).contains(val))
}

fn valid_threshold_map(kind: &JsonMap) -> JsonMap {
    kind.iter()
        .filter_map(|(backend, num)| {
            threshold(num).map(|val| (backend.clone(), JsonValue::from(val)))
        })
        .collect()
}

fn judge_thresholds(value: Option<&JsonValue>) -> JsonMap {
    let mut out = JsonMap::new();
    for (key, entry) in object(value).into_iter().flatten() {
        if let Some(val) = threshold(entry) {
            out.insert(key.clone(), JsonValue::from(val));
        } else if let Some(kind) = entry.as_object() {
            let valid = valid_threshold_map(kind);
            if !valid.is_empty() {
                out.insert(key.clone(), JsonValue::Object(valid));
            }
        }
    }
    out
}

fn judge_providers(value: Option<&JsonValue>) -> Vec<String> {
    let Some(names) = value.and_then(JsonValue::as_array) else {
        return JUDGE_BACKENDS
            .iter()
            .map(std::string::ToString::to_string)
            .collect();
    };
    let mut picked: Vec<String> = Vec::new();
    for name in names.iter().filter_map(JsonValue::as_str) {
        if JUDGE_BACKENDS.contains(&name) && !picked.iter().any(|existing| existing == name) {
            picked.push(name.to_string());
        }
    }
    picked
}

/// `judge.*` of the global settings.
pub fn judge_settings(global: &Settings) -> JudgeSettings {
    let configured = object(global.get("judge"));
    let field = |key: &str| configured.and_then(|cfg| cfg.get(key));

    let d1_url = object(field("d1"))
        .and_then(|d1_cfg| text_setting(d1_cfg.get("url")))
        .map(|url| url.trim_end_matches('/').to_string())
        .filter(|url| !url.is_empty());

    let model = text_setting(field("model")).unwrap_or_else(|| JUDGE_DEFAULT_MODEL.to_string());

    let subq = object(field("subq"));
    let subq_model = subq
        .and_then(|cfg| text_setting(cfg.get("model")))
        .unwrap_or_else(|| JUDGE_DEFAULT_SUBQ_MODEL.to_string());
    let subq_price_per_mtok = subq
        .and_then(|cfg| cfg.get("pricePerMTok"))
        .and_then(JsonValue::as_f64)
        .filter(|val| val.is_finite() && *val >= 0.0)
        .unwrap_or(JUDGE_DEFAULT_SUBQ_PRICE_PER_MTOK);

    JudgeSettings {
        providers: judge_providers(field("provider")),
        d1_url,
        model,
        subq_model,
        subq_price_per_mtok,
        escalate_model: model_ref(field("escalateModel")),
        fallback_model: model_ref(field("fallbackModel")),
        thresholds: judge_thresholds(field("thresholds")),
        budget_usd: field("budgetUsd")
            .and_then(JsonValue::as_f64)
            .filter(|val| val.is_finite() && *val > 0.0),
        max_calls: token_cap(field("maxCalls")).unwrap_or(JUDGE_DEFAULT_MAX_CALLS),
        jev_price_per_mtok: object(field("jev"))
            .and_then(|jev| jev.get("pricePerMTok"))
            .and_then(JsonValue::as_f64)
            .filter(|val| val.is_finite() && *val >= 0.0),
    }
}

fn text_setting(value: Option<&JsonValue>) -> Option<String> {
    value
        .and_then(JsonValue::as_str)
        .map(jsrt::string::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// `graph.neo4j.database` and `graph.neo4j.user` when unset.
pub const NEO4J_DEFAULT_DATABASE: &str = "neo4j";
pub const NEO4J_DEFAULT_USER: &str = "neo4j";

/// `graph.neo4j.*` (global only): the Neo4j mirror endpoint settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Neo4jSettings {
    pub url: String,
    pub database: String,
    pub user: String,
}

/// `graph.neo4j.*` of the global settings; `None` unless `graph.neo4j.url` is set.
pub fn neo4j_settings(global: &Settings) -> Option<Neo4jSettings> {
    let neo4j = object(object(global.get("graph"))?.get("neo4j"))?;
    let url = text_setting(neo4j.get("url"))?.trim_end_matches('/').to_string();
    Some(Neo4jSettings {
        url,
        database: text_setting(neo4j.get("database"))
            .unwrap_or_else(|| NEO4J_DEFAULT_DATABASE.into()),
        user: text_setting(neo4j.get("user")).unwrap_or_else(|| NEO4J_DEFAULT_USER.into()),
    })
}

/// `engineering`: engineering mode.
pub fn engineering(settings: &Settings) -> bool {
    settings.get("engineering") == Some(&JsonValue::Bool(true))
}

/// `orchestrator`: top-level orchestrator mode.
pub const ORCHESTRATOR_KEY: &str = "orchestrator";
pub const ORCHESTRATOR_ENV: &str = "ULTRON_ORCHESTRATOR";
pub const WORKSTREAM_DIR_ENV: &str = "ULTRON_WORKSTREAM_DIR";
pub const RLM_ROLES_ENV: &str = "ULTRON_RLM_ROLES";

pub fn orchestrator(settings: &Settings) -> bool {
    settings.get(ORCHESTRATOR_KEY) == Some(&JsonValue::Bool(true))
}

/// Process-level override for orchestrator mode (`1|true|on` or `0|false|off`).
pub fn orchestrator_override(value: Option<&str>) -> Option<bool> {
    match value?.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "on" => Some(true),
        "0" | "false" | "off" => Some(false),
        _ => None,
    }
}

/// `alwaysSkills`: string skill names included in the system prompt.
pub fn always_skills(settings: &Settings) -> Vec<String> {
    settings
        .get("alwaysSkills")
        .and_then(JsonValue::as_array)
        .map_or_else(Vec::new, |names| {
            names
                .iter()
                .filter_map(JsonValue::as_str)
                .map(str::to_string)
                .collect()
        })
}

/// `enabledModels`: scoped model patterns for initial model selection.
pub fn enabled_models(settings: &Settings) -> Vec<String> {
    settings
        .get("enabledModels")
        .and_then(JsonValue::as_array)
        .map_or_else(Vec::new, |items| {
            items
                .iter()
                .filter_map(JsonValue::as_str)
                .map(str::to_string)
                .collect()
        })
}

/// `defaultThinkingLevel`: global fallback thinking level.
pub fn default_thinking_level(settings: &Settings) -> Option<String> {
    settings
        .get("defaultThinkingLevel")
        .and_then(JsonValue::as_str)
        .map(str::to_string)
}

/// `modelThinkingLevels`: per-model thinking-level overrides in insertion order.
pub fn model_thinking_levels(settings: &Settings) -> Vec<(String, String)> {
    settings
        .get("modelThinkingLevels")
        .and_then(JsonValue::as_object)
        .map_or_else(Vec::new, |map| {
            map.iter()
                .filter_map(|(key, val)| Some((key.clone(), val.as_str()?.to_string())))
                .collect()
        })
}

/// `modelThinkingLevels["<provider>/<model_id>"]`, falling back to
/// `defaultThinkingLevel`.
pub fn model_thinking_level(settings: &Settings, provider: &str, model_id: &str) -> Option<String> {
    settings
        .get("modelThinkingLevels")
        .and_then(|levels| levels.get(&format!("{provider}/{model_id}")))
        .and_then(JsonValue::as_str)
        .or_else(|| settings.get("defaultThinkingLevel").and_then(JsonValue::as_str))
        .map(str::to_string)
}

/// `rlm.maxLiveKernels`: live kernel pool cap (default 16, clamped to 1..=1024).
pub fn max_live_kernels(settings: &JsonValue) -> usize {
    settings
        .get("rlm")
        .and_then(|rlm| rlm.get("maxLiveKernels"))
        .and_then(JsonValue::as_u64)
        .filter(|count| *count >= 1)
        .map_or(16, |count| count.min(1024) as usize)
}

static NULL_JSON: JsonValue = JsonValue::Null;

/// `rootBudget`: root-turn budget settings object (or `JsonValue::Null` when absent).
pub fn root_budget(settings: &JsonValue) -> &JsonValue {
    settings.get("rootBudget").unwrap_or(&NULL_JSON)
}
