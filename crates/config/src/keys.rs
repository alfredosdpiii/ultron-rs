//! Typed reads of the settings keys the session, the worker, the host and the TUI apply (settings-manager.ts
//! `getShellPath`, `getShellCommandPrefix`, `getThinkingBudgets`, `getWebSocketConnectTimeoutMs`,
//! `getTerminalCapabilityOverrides`, `getCodeBlockIndent`, `getWarnings`, `getRlmModelSettings`, `getReviewModel`,
//! `getWorktreeSettings`, `getHttpIdleTimeoutMs`, `getProviderRetrySettings`, `getShowHardwareCursor`,
//! `getClearOnShrink`, session-worker.ts `providerRequestOptions`; Rust-only: [`judge_settings`]), over a settings object so a composed session
//! (which keeps its settings as JSON) reads them as a [`crate::settings::SettingsManager`] does; plus the value sets
//! of the enumerated settings, which `/settings` offers and validates.

use std::path::Path;

use serde_json::{Map, Value, json};

use crate::paths::expand_tilde;
use crate::settings::{Settings, model_ref, token_cap};

/// `steeringMode` and `followUpMode`: deliver every queued message at once, or one per turn.
pub const QUEUE_ALL: &str = "all";
pub const QUEUE_ONE_AT_A_TIME: &str = "one-at-a-time";
/// A session's queue mode when the settings name none: the durable harness's default (harness.ts), and what the
/// TypeScript settings screen shows unset (client-tui-settings.ts). Pi's `SettingsManager` getters
/// ([`crate::settings::SettingsManager::steering_mode`]) still answer one-at-a-time, as settings-manager.ts does; no
/// session reads them.
pub const QUEUE_DEFAULT: &str = QUEUE_ALL;
pub const QUEUE_MODES: [&str; 2] = [QUEUE_ALL, QUEUE_ONE_AT_A_TIME];
/// `transport`: the preferred transport where a provider has several.
pub const TRANSPORTS: [&str; 4] = ["sse", "websocket", "websocket-cached", "auto"];
pub const CACHE_WARMING_MODES: [&str; 3] = ["off", "streaming", "idle"];
pub const TREE_FILTER_MODES: [&str; 5] = ["default", "no-tools", "user-only", "labeled-only", "all"];
pub const DOUBLE_ESCAPE_ACTIONS: [&str; 3] = ["fork", "tree", "none"];
/// `markdown.mermaid`.
pub const MERMAID_MODES: [&str; 3] = ["off", "final", "streaming"];
pub const TUI_MODES: [&str; 2] = ["regular", "fullscreen"];
pub const FULLSCREEN_EXIT_OUTPUTS: [&str; 2] = ["transcript", "resume-hint"];
pub const FULLSCREEN_SCROLLBARS: [&str; 3] = ["hidden", "auto", "always"];
/// `persona`: the Ultron persona (personality.md in the system prompt), or off.
pub const PERSONA_KEY: &str = "persona";
pub const PERSONA_ULTRON: &str = "ultron";
pub const PERSONA_OFF: &str = "off";
pub const PERSONA_VALUES: [&str; 2] = [PERSONA_ULTRON, PERSONA_OFF];
/// `defaultProjectTrust`.
pub const PROJECT_TRUST_DEFAULTS: [&str; 3] = ["ask", "always", "never"];

/// `parseHttpIdleTimeoutMs` (core/http-dispatcher.ts), which `parseTimeoutSetting` uses for every timeout setting:
/// a non-negative number of milliseconds (floored), a numeric string (`Number(text)`), or `"disabled"` (0). `None`
/// for anything else.
pub fn parse_timeout_ms(value: &Value) -> Option<f64> {
    let n = match value {
        Value::String(text) => {
            let trimmed = jsrt::string::trim(text);
            if trimmed.eq_ignore_ascii_case("disabled") {
                return Some(0.0);
            }
            if trimmed.is_empty() {
                return None;
            }
            jsrt::number::parse(trimmed)
        }
        Value::Number(n) => n.as_f64()?,
        _ => return None,
    };
    (n.is_finite() && n >= 0.0).then(|| n.floor())
}

/// `getTerminalCapabilityOverrides`: what the settings force over the detected terminal capabilities. `images` is
/// `Some(None)` for `false` (no inline images), `Some(Some(protocol))` for `"kitty"`/`"iterm2"`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CapabilityOverrides {
    pub images: Option<Option<&'static str>>,
    pub true_color: Option<bool>,
    pub hyperlinks: Option<bool>,
}

/// `shellPath` with `~` expanded (`normalizePath`); an empty string stays empty (it selects the default shell).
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

pub fn thinking_budgets(settings: &Settings) -> Option<&Value> {
    settings.get("thinkingBudgets").filter(|v| !v.is_null())
}

/// `websocketConnectTimeoutMs` (`parseTimeoutSetting`): a non-negative number (floored), a numeric string, or
/// `"disabled"` (0); absent is `None`; anything else fails as TypeScript throws.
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
    let field = |key: &str| terminal.and_then(|t| t.get(key));
    CapabilityOverrides {
        images: match field("images") {
            Some(Value::String(s)) if s == "kitty" => Some(Some("kitty")),
            Some(Value::String(s)) if s == "iterm2" => Some(Some("iterm2")),
            Some(Value::Bool(false)) => Some(None),
            _ => None,
        },
        true_color: field("trueColor").and_then(Value::as_bool),
        hyperlinks: field("hyperlinks").and_then(Value::as_bool),
    }
}

/// `markdown.codeBlockIndent`, default two spaces.
pub fn code_block_indent(settings: &Settings) -> String {
    settings
        .get("markdown")
        .and_then(|m| m.get("codeBlockIndent"))
        .and_then(Value::as_str)
        .unwrap_or("  ")
        .to_string()
}

/// `warnings.anthropicExtraUsage`: only an explicit `false` turns the subscription-auth warning off.
pub fn anthropic_extra_usage_warning(settings: &Settings) -> bool {
    settings.get("warnings").and_then(|w| w.get("anthropicExtraUsage")) != Some(&Value::Bool(false))
}

pub const CLEAR_ON_SHRINK_ENV: &str = "PI_CLEAR_ON_SHRINK";
pub const HARDWARE_CURSOR_ENV: &str = "PI_HARDWARE_CURSOR";

/// `DEFAULT_HTTP_IDLE_TIMEOUT_MS` (core/http-dispatcher.ts): five minutes.
pub const DEFAULT_HTTP_IDLE_TIMEOUT_MS: u64 = 300_000;
/// What a disabled (0) idle timeout becomes as a request timeout (`2147483647`, the largest Node timer).
pub const DISABLED_REQUEST_TIMEOUT_MS: u64 = 2_147_483_647;

/// `getRlmModelSettings`: the models of RLM frames and subagents (global only).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RlmModelSettings {
    pub frame_model: Option<String>,
    /// A `claude-code/*` child model runs its tool lanes on the Claude subscription (ai::dispatch).
    pub child_model: Option<String>,
    pub frame_thinking: Option<String>,
    /// `rlm.mapTokens`: the token cap of a top-level `rlm.map` that sets none (Rust only); unset or `"off"` is none.
    pub map_tokens: Option<u64>,
    /// `rlm.raceModels`: the `provider/model` refs subagent races run on, one arm each (Rust only); invalid
    /// entries are dropped.
    pub race_models: Vec<String>,
    /// `rlm.roles`: role-to-`provider/model` routing map (`code`, `hard`, `judgment`) pre-seeded into `state["models"]`.
    pub roles: std::collections::BTreeMap<String, String>,
}

/// `getWorktreeSettings`: the default setup of subagent worktrees (`worktrees.link`, `.copy`, `.setupCommand`, `.clove`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorktreeSettings {
    pub link: Option<Vec<String>>,
    pub copy: Option<Vec<String>>,
    /// The trimmed `setupCommand`, when not empty.
    pub command: Option<String>,
    /// Optional `clove` backend mode (`auto`, `always`, `off`).
    pub clove: Option<String>,
}

/// `getProviderRetrySettings`: `retry.provider.{timeoutMs, maxRetries, maxRetryDelayMs}` as configured (any JSON
/// value; the cap defaults to 60 s).
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderRetrySettings {
    pub timeout_ms: Option<Value>,
    pub max_retries: Option<Value>,
    pub max_retry_delay_ms: Value,
}

fn paths(value: Option<&Value>) -> Option<Vec<String>> {
    let items = value?.as_array()?;
    Some(
        items
            .iter()
            .filter_map(Value::as_str)
            .filter(|p| !p.trim().is_empty())
            .map(str::to_string)
            .collect(),
    )
}

/// `isMergeableObject`.
fn object(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value?.as_object()
}

/// `getWorktreeSettings` over merged settings.
pub fn worktree_settings(settings: &Settings) -> WorktreeSettings {
    let singular_clove = object(settings.get("worktree"))
        .and_then(|w| w.get("clove"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_string);
    let Some(configured) = object(settings.get("worktrees")) else {
        return WorktreeSettings {
            clove: singular_clove,
            ..WorktreeSettings::default()
        };
    };
    let command = configured
        .get("setupCommand")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_string);
    let clove = configured
        .get("clove")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_string)
        .or(singular_clove);
    WorktreeSettings {
        link: paths(configured.get("link")),
        copy: paths(configured.get("copy")),
        command,
        clove,
    }
}

/// `getHttpIdleTimeoutMs`: the setting, else five minutes; an invalid value fails as `parseTimeoutSetting` throws.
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
pub fn provider_retry_settings(settings: &Settings) -> ProviderRetrySettings {
    let provider = settings.get("retry").and_then(|r| r.get("provider"));
    let field = |key: &str| provider.and_then(|p| p.get(key)).cloned();
    ProviderRetrySettings {
        timeout_ms: field("timeoutMs"),
        max_retries: field("maxRetries"),
        max_retry_delay_ms: field("maxRetryDelayMs")
            .filter(|v| !v.is_null())
            .unwrap_or(json!(60000)),
    }
}

/// `providerRequestOptions` (session-worker.ts): the stream options of every model request, as the harness keeps
/// them (`{timeoutMs, maxRetries?, maxRetryDelayMs}`): the request timeout is `retry.provider.timeoutMs`, else the
/// HTTP idle timeout (disabled: 2147483647). An invalid idle timeout fails as the TypeScript getter throws.
pub fn provider_request_options(settings: &Settings) -> Result<Value, String> {
    let provider = provider_retry_settings(settings);
    let timeout = match provider.timeout_ms.filter(|v| !v.is_null()) {
        Some(timeout) => timeout,
        None => match http_idle_timeout_ms(settings)? {
            0 => json!(DISABLED_REQUEST_TIMEOUT_MS),
            ms => json!(ms),
        },
    };
    let mut options = Map::new();
    options.insert("timeoutMs".into(), timeout);
    if let Some(retries) = provider.max_retries {
        options.insert("maxRetries".into(), retries);
    }
    options.insert("maxRetryDelayMs".into(), provider.max_retry_delay_ms);
    Ok(Value::Object(options))
}

/// `getShowHardwareCursor`: the setting, else `PI_HARDWARE_CURSOR=1`.
pub fn show_hardware_cursor(settings: &Settings, var: &dyn Fn(&str) -> Option<String>) -> bool {
    match settings.get("showHardwareCursor").and_then(Value::as_bool) {
        Some(on) => on,
        None => var(HARDWARE_CURSOR_ENV).as_deref() == Some("1"),
    }
}

/// `getClearOnShrink`: `terminal.clearOnShrink`, else `PI_CLEAR_ON_SHRINK=1`.
pub fn clear_on_shrink(settings: &Settings, var: &dyn Fn(&str) -> Option<String>) -> bool {
    match settings
        .get("terminal")
        .and_then(|t| t.get("clearOnShrink"))
        .and_then(Value::as_bool)
    {
        Some(on) => on,
        None => var(CLEAR_ON_SHRINK_ENV).as_deref() == Some("1"),
    }
}

/// `getRlmModelSettings` over the global settings (a repository cannot pick its models).
pub fn rlm_model_settings(global: &Settings) -> RlmModelSettings {
    let Some(configured) = object(global.get("rlm")) else {
        return RlmModelSettings::default();
    };
    let frame_thinking = configured
        .get("frameThinking")
        .and_then(Value::as_str)
        .filter(|level| model_scope::THINKING_LEVELS.contains(level))
        .map(str::to_string);
    RlmModelSettings {
        frame_model: model_ref(configured.get("frameModel")),
        child_model: model_ref(configured.get("childModel")),
        frame_thinking,
        map_tokens: token_cap(configured.get("mapTokens")),
        race_models: configured
            .get("raceModels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|m| model_ref(Some(m)))
            .collect(),
        roles: configured
            .get("roles")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(role, value)| {
                let role = role.trim();
                (!role.is_empty()).then(|| model_ref(Some(value)).map(|m| (role.to_string(), m)))?
            })
            .collect(),
    }
}

/// `rlm.resultFooter` (global, Rust only): REPL results end with a `[t+... ctx ...]` footer, and the runtime guide
/// says so. Off unless `true`.
pub fn result_footer(global: &Settings) -> bool {
    object(global.get("rlm")).and_then(|rlm| rlm.get("resultFooter")) == Some(&Value::Bool(true))
}

/// `getReviewModel`: `review.model` of the global settings.
pub fn review_model(global: &Settings) -> Option<String> {
    model_ref(object(global.get("review"))?.get("model"))
}

/// `memory.backend` (Rust only, global only: it points at a service): the memory backends a profile may choose.
pub const MEMORY_BACKENDS: [&str; 3] = ["memory-log", "memorantado", "hindsight"];

/// The memory backend `text` names (trimmed, any case), when it names one.
pub fn memory_backend_name(text: &str) -> Option<&'static str> {
    let text = jsrt::string::trim(text);
    MEMORY_BACKENDS.into_iter().find(|name| name.eq_ignore_ascii_case(text))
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
/// `judge.subq.pricePerMTok` when unset: $0.04 per million input tokens (output tokens are free).
pub const JUDGE_DEFAULT_SUBQ_PRICE_PER_MTOK: f64 = 0.04;
/// `judge.maxCalls` when unset: backend calls one judge seat (a session, a bench run) may make.
pub const JUDGE_DEFAULT_MAX_CALLS: u64 = 1000;

/// `judge.*` (Rust only, global only: it points at services and spends money): the judge seat's backends and limits.
#[derive(Clone, Debug, PartialEq)]
pub struct JudgeSettings {
    /// `judge.provider`: the backends tried in order (`subq`, `jev`, `d1`); default all, SubQ first. Unknown names are dropped.
    pub providers: Vec<String>,
    /// `judge.d1.url`: the d1 server (`<url>/decide`); unset, d1 is not configured.
    pub d1_url: Option<String>,
    /// `judge.model`: the Jev model asked for.
    pub model: String,
    /// `judge.subq.model`: the SubQ Decisions model asked for.
    pub subq_model: String,
    /// `judge.subq.pricePerMTok`: USD per million input tokens of a SubQ answer that reports no cost (output is free).
    pub subq_price_per_mtok: f64,
    /// `judge.escalateModel`: the `provider/model` a low-confidence verdict is escalated to.
    pub escalate_model: Option<String>,
    /// `judge.fallbackModel`: the `provider/model` asked when no judge backend answers.
    pub fallback_model: Option<String>,
    /// `judge.thresholds`: `{<backend>: n}` defaults and `{<kind>: {<backend>: n}}` overrides, each in 0..=1.
    pub thresholds: Map<String, Value>,
    /// `judge.budgetUsd`: the USD one seat may spend; unset, no cap (spend is still recorded).
    pub budget_usd: Option<f64>,
    /// `judge.maxCalls`: the backend calls one seat may make.
    pub max_calls: u64,
    /// `judge.jev.pricePerMTok`: USD per million tokens (input and output) of a Jev answer that reports no cost;
    /// unset, such an answer is unpriced. TypeSafe publishes no price this repository records.
    pub jev_price_per_mtok: Option<f64>,
}

/// A confidence threshold: a number in 0..=1.
fn threshold(value: &Value) -> Option<f64> {
    value.as_f64().filter(|n| (0.0..=1.0).contains(n))
}

/// `judge.thresholds` with every invalid entry dropped.
fn judge_thresholds(value: Option<&Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for (key, value) in object(value).into_iter().flatten() {
        if let Some(n) = threshold(value) {
            out.insert(key.clone(), json!(n));
        } else if let Some(kind) = value.as_object() {
            let valid: Map<String, Value> = kind
                .iter()
                .filter_map(|(backend, n)| threshold(n).map(|n| (backend.clone(), json!(n))))
                .collect();
            if !valid.is_empty() {
                out.insert(key.clone(), Value::Object(valid));
            }
        }
    }
    out
}

/// `judge.*` of the global settings (a repository cannot point the judge at a service or spend on it).
pub fn judge_settings(global: &Settings) -> JudgeSettings {
    let configured = object(global.get("judge"));
    let field = |key: &str| configured.and_then(|c| c.get(key));
    let providers = match field("provider").and_then(Value::as_array) {
        Some(names) => {
            let mut picked: Vec<String> = Vec::new();
            for name in names.iter().filter_map(Value::as_str) {
                if JUDGE_BACKENDS.contains(&name) && !picked.iter().any(|p| p == name) {
                    picked.push(name.to_string());
                }
            }
            picked
        }
        None => JUDGE_BACKENDS.iter().map(std::string::ToString::to_string).collect(),
    };
    let d1_url = object(field("d1"))
        .and_then(|d1| d1.get("url"))
        .and_then(Value::as_str)
        .map(|url| jsrt::string::trim(url).trim_end_matches('/').to_string())
        .filter(|url| !url.is_empty());
    let model = field("model")
        .and_then(Value::as_str)
        .map(jsrt::string::trim)
        .filter(|m| !m.is_empty())
        .unwrap_or(JUDGE_DEFAULT_MODEL)
        .to_string();
    let subq = object(field("subq"));
    let subq_model = subq
        .and_then(|s| text_setting(s.get("model")))
        .unwrap_or_else(|| JUDGE_DEFAULT_SUBQ_MODEL.to_string());
    let subq_price_per_mtok = subq
        .and_then(|s| s.get("pricePerMTok"))
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite() && *n >= 0.0)
        .unwrap_or(JUDGE_DEFAULT_SUBQ_PRICE_PER_MTOK);
    JudgeSettings {
        providers,
        d1_url,
        model,
        subq_model,
        subq_price_per_mtok,
        escalate_model: model_ref(field("escalateModel")),
        fallback_model: model_ref(field("fallbackModel")),
        thresholds: judge_thresholds(field("thresholds")),
        budget_usd: field("budgetUsd")
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite() && *n > 0.0),
        max_calls: token_cap(field("maxCalls")).unwrap_or(JUDGE_DEFAULT_MAX_CALLS),
        jev_price_per_mtok: object(field("jev"))
            .and_then(|jev| jev.get("pricePerMTok"))
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite() && *n >= 0.0),
    }
}

/// A non-empty trimmed string setting.
fn text_setting(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(jsrt::string::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// `graph.neo4j.database` and `graph.neo4j.user` when unset: Neo4j's own defaults.
pub const NEO4J_DEFAULT_DATABASE: &str = "neo4j";
pub const NEO4J_DEFAULT_USER: &str = "neo4j";

/// `graph.neo4j.*` (Rust only, global only: it points at a service): the Neo4j server the knowledge store's relations
/// and memory relations are mirrored to. Its password is never a setting (`NEO4J_PASSWORD`, else auth.json
/// `neo4j`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Neo4jSettings {
    /// `graph.neo4j.url`: the server's HTTP endpoint (`<url>/db/<database>/query/v2`).
    pub url: String,
    /// `graph.neo4j.database`.
    pub database: String,
    /// `graph.neo4j.user`.
    pub user: String,
}

/// `graph.neo4j.*` of the global settings; `None` (no mirror) unless `graph.neo4j.url` is set.
pub fn neo4j_settings(global: &Settings) -> Option<Neo4jSettings> {
    let neo4j = object(object(global.get("graph"))?.get("neo4j"))?;
    let url = text_setting(neo4j.get("url"))?.trim_end_matches('/').to_string();
    Some(Neo4jSettings {
        url,
        database: text_setting(neo4j.get("database")).unwrap_or_else(|| NEO4J_DEFAULT_DATABASE.into()),
        user: text_setting(neo4j.get("user")).unwrap_or_else(|| NEO4J_DEFAULT_USER.into()),
    })
}

/// `engineering`: engineering mode (`alwaysSkills` active in the system prompt, proactive skill routing).
pub fn engineering(settings: &Settings) -> bool {
    settings.get("engineering") == Some(&Value::Bool(true))
}

/// `orchestrator`: top-level orchestrator mode (root lane plans and delegates; repo writes blocked outside the shared
/// workstream folder).
pub const ORCHESTRATOR_KEY: &str = "orchestrator";
pub const ORCHESTRATOR_ENV: &str = "ULTRON_ORCHESTRATOR";
pub const WORKSTREAM_DIR_ENV: &str = "ULTRON_WORKSTREAM_DIR";
pub const RLM_ROLES_ENV: &str = "ULTRON_RLM_ROLES";

pub fn orchestrator(settings: &Settings) -> bool {
    settings.get(ORCHESTRATOR_KEY) == Some(&Value::Bool(true))
}

/// Process-level override for orchestrator mode (`ULTRON_ORCHESTRATOR=1|true|on` or `0|false|off`).
/// Child processes pass `0` so spawned workers keep full write permissions even when global orchestrator mode is on.
pub fn orchestrator_override(value: Option<&str>) -> Option<bool> {
    match value?.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "on" => Some(true),
        "0" | "false" | "off" => Some(false),
        _ => None,
    }
}

/// `alwaysSkills`: string skill names included in the system prompt when engineering mode is on.
pub fn always_skills(settings: &Settings) -> Vec<String> {
    settings
        .get("alwaysSkills")
        .and_then(Value::as_array)
        .map_or_default(|names| names.iter().filter_map(Value::as_str).map(str::to_string).collect())
}

/// `enabledModels`: scoped model patterns for initial model selection.
pub fn enabled_models(settings: &Settings) -> Vec<String> {
    settings
        .get("enabledModels")
        .and_then(Value::as_array)
        .map_or_default(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
}

/// `defaultThinkingLevel`: global fallback thinking level.
pub fn default_thinking_level(settings: &Settings) -> Option<String> {
    settings
        .get("defaultThinkingLevel")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// `modelThinkingLevels`: per-model thinking-level overrides (`provider/model` -> level), in insertion order.
pub fn model_thinking_levels(settings: &Settings) -> Vec<(String, String)> {
    settings
        .get("modelThinkingLevels")
        .and_then(Value::as_object)
        .map_or_default(|map| {
            map.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                .collect()
        })
}

/// `modelThinkingLevels["<provider>/<model_id>"]`, falling back to `defaultThinkingLevel`.
pub fn model_thinking_level(settings: &Settings, provider: &str, model_id: &str) -> Option<String> {
    settings
        .get("modelThinkingLevels")
        .and_then(|levels| levels.get(format!("{provider}/{model_id}")))
        .and_then(Value::as_str)
        .or_else(|| settings.get("defaultThinkingLevel").and_then(Value::as_str))
        .map(str::to_string)
}

/// `rlm.maxLiveKernels`: live kernel pool cap (default 16, clamped to 1..=1024).
pub fn max_live_kernels(settings: &Value) -> usize {
    settings["rlm"]["maxLiveKernels"]
        .as_u64()
        .filter(|n| *n >= 1)
        .map_or(16, |n| n.min(1024) as usize)
}

/// `rootBudget`: root-turn budget settings object (or `Value::Null` when absent).
pub fn root_budget(settings: &Value) -> &Value {
    &settings["rootBudget"]
}
