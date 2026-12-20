//! Request options shared by every provider (`StreamOptions`, `SimpleStreamOptions`) and the
//! simple-option helpers of `api/simple-options.ts`.

use crate::env::{ProviderEnv, provider_env_value};
use crate::http::{AbortSignal, RetryOptions};
use crate::transcript::estimate_context_tokens;
use crate::types::{
    CacheRetention, Model, OrderedMap, TranscriptContext, clamp_thinking_level,
};
use std::sync::Arc;
use ultron_json::{
    JsonDecode, JsonDecodeError, JsonMap, JsonValue, expect_object, optional_field,
};

pub const CACHE_RETENTION_ENV: &str = "PI_CACHE_RETENTION";

/// Inspect or replace the provider payload before it is sent; `None` keeps it.
pub type PayloadHook = Arc<dyn Fn(&JsonValue, &Model) -> Option<JsonValue> + Send + Sync>;

/// Header overrides; a `None` value suppresses a default header of that name.
pub type ProviderHeaders = OrderedMap<String, Option<String>>;

#[derive(Clone, Default)]
pub struct StreamOptions {
    pub api_key: Option<String>,
    pub headers: Option<ProviderHeaders>,
    pub env: Option<ProviderEnv>,
    pub temperature: Option<f64>,
    pub sampling_params: Option<JsonMap>,
    pub max_tokens: Option<u64>,
    pub cache_retention: Option<CacheRetention>,
    pub session_id: Option<String>,
    pub metadata: Option<JsonMap>,
    pub timeout_ms: Option<u64>,
    pub max_retries: Option<u32>,
    pub max_retry_delay_ms: Option<f64>,
    /// Preferred transport where a provider has several
    /// (`"sse" | "websocket" | "websocket-cached" | "auto"`).
    pub transport: Option<String>,
    pub websocket_connect_timeout_ms: Option<f64>,
    pub signal: Option<AbortSignal>,
    pub on_payload: Option<PayloadHook>,
}

impl JsonDecode for StreamOptions {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(StreamOptions {
            api_key: optional_field(object, "apiKey")?,
            headers: optional_field(object, "headers")?,
            env: optional_field(object, "env")?,
            temperature: optional_field(object, "temperature")?,
            sampling_params: optional_field(object, "samplingParams")?,
            max_tokens: optional_field(object, "maxTokens")?,
            cache_retention: optional_field(object, "cacheRetention")?,
            session_id: optional_field(object, "sessionId")?,
            metadata: optional_field(object, "metadata")?,
            timeout_ms: optional_field(object, "timeoutMs")?,
            max_retries: optional_field(object, "maxRetries")?,
            max_retry_delay_ms: optional_field(object, "maxRetryDelayMs")?,
            transport: optional_field(object, "transport")?,
            websocket_connect_timeout_ms: optional_field(object, "websocketConnectTimeoutMs")?,
            signal: None,
            on_payload: None,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ThinkingBudgets {
    pub minimal: Option<u64>,
    pub low: Option<u64>,
    pub medium: Option<u64>,
    pub high: Option<u64>,
}

impl JsonDecode for ThinkingBudgets {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(ThinkingBudgets {
            minimal: optional_field(object, "minimal")?,
            low: optional_field(object, "low")?,
            medium: optional_field(object, "medium")?,
            high: optional_field(object, "high")?,
        })
    }
}

impl ThinkingBudgets {
    /// The custom budget of `level` (`xhigh` and `max` read `high`).
    pub fn level(&self, level: &str) -> Option<u64> {
        match clamp_reasoning(level) {
            "minimal" => self.minimal,
            "low" => self.low,
            "medium" => self.medium,
            _ => self.high,
        }
    }

    fn set_level(&mut self, level: &str, budget: u64) {
        let slot = match clamp_reasoning(level) {
            "minimal" => &mut self.minimal,
            "low" => &mut self.low,
            "medium" => &mut self.medium,
            _ => &mut self.high,
        };
        *slot = Some(budget);
    }

    /// These budgets with `level`'s fitted into `max_tokens` with room for an answer.
    pub fn fitted(mut self, level: &str, budget: u64, max_tokens: u64) -> Self {
        self.set_level(
            level,
            clamp_thinking_budget_to_answer_room(budget, max_tokens),
        );
        self
    }
}

/// Options of `streamSimple()`: provider-neutral reasoning and tool choice.
#[derive(Clone, Default)]
pub struct SimpleStreamOptions {
    pub base: StreamOptions,
    /// `"auto"` or `"none"`.
    pub tool_choice: Option<String>,
    /// `"minimal" | "low" | "medium" | "high" | "xhigh" | "max"`.
    pub reasoning: Option<String>,
    pub thinking_budgets: Option<ThinkingBudgets>,
}

impl JsonDecode for SimpleStreamOptions {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(SimpleStreamOptions {
            base: StreamOptions::from_json(value)?,
            tool_choice: optional_field(object, "toolChoice")?,
            reasoning: optional_field(object, "reasoning")?,
            thinking_budgets: optional_field(object, "thinkingBudgets")?,
        })
    }
}

impl StreamOptions {
    pub fn signal(&self) -> Option<&AbortSignal> {
        self.signal.as_ref()
    }

    pub fn retry(&self) -> RetryOptions {
        RetryOptions {
            max_retries: self.max_retries,
            max_retry_delay_ms: self.max_retry_delay_ms,
            timeout_ms: self.timeout_ms,
        }
    }

    /// `cacheRetention`, else `long` when `PI_CACHE_RETENTION=long`, else `short`.
    pub fn cache_retention(&self) -> CacheRetention {
        if let Some(retention) = self.cache_retention {
            return retention;
        }
        if provider_env_value(CACHE_RETENTION_ENV, self.env.as_ref()).as_deref() == Some("long") {
            return CacheRetention::Long;
        }
        CacheRetention::Short
    }
}

const CONTEXT_SAFETY_TOKENS: i64 = 4096;
const MIN_MAX_TOKENS: i64 = 1;

pub fn clamp_max_tokens_to_context(
    model: &Model,
    context: &TranscriptContext,
    max_tokens: u64,
) -> u64 {
    if model.context_window == 0 {
        return max_tokens.max(MIN_MAX_TOKENS as u64);
    }
    let estimated = estimate_context_tokens(&context.messages).tokens as i64;
    let available = model.context_window as i64 - estimated - CONTEXT_SAFETY_TOKENS;
    (max_tokens as i64).min(available.max(MIN_MAX_TOKENS)) as u64
}

/// `buildBaseOptions`: the simple options as stream options, `maxTokens` clamped to the remaining
/// context.
pub fn build_base_options(
    model: &Model,
    context: &TranscriptContext,
    options: &SimpleStreamOptions,
) -> StreamOptions {
    let base = &options.base;
    let sampling_params = if model.sampling_params.is_some() || base.sampling_params.is_some() {
        let mut merged = model.sampling_params.clone().unwrap_or_default();
        if let Some(overrides) = &base.sampling_params {
            for (key, value) in overrides.iter() {
                merged.insert(key.clone(), value.clone());
            }
        }
        Some(merged)
    } else {
        None
    };

    StreamOptions {
        sampling_params,
        max_tokens: Some(clamp_max_tokens_to_context(
            model,
            context,
            base.max_tokens.unwrap_or(model.max_tokens),
        )),
        api_key: base.api_key.clone().filter(|key| !key.is_empty()),
        ..base.clone()
    }
}

pub const MIN_ANSWER_TOKENS: u64 = 1024;

/// `minimal`/`low`/`medium`/`high` (with `xhigh`/`max` clamped to `high`).
pub fn clamp_reasoning(level: &str) -> &str {
    if level == "xhigh" || level == "max" {
        "high"
    } else {
        level
    }
}

pub fn thinking_budget_for_level(level: &str, custom: Option<&ThinkingBudgets>) -> u64 {
    let default = match clamp_reasoning(level) {
        "minimal" => 1024,
        "low" => 2048,
        "medium" => 8192,
        _ => 16384,
    };
    custom.and_then(|budgets| budgets.level(level)).unwrap_or(default)
}

pub fn clamp_thinking_budget_to_answer_room(budget: u64, ceiling: u64) -> u64 {
    budget.min(ceiling.saturating_sub(MIN_ANSWER_TOKENS))
}

/// `(maxTokens, thinkingBudget)`: thinking added to the caller's cap (or fitted inside the model
/// cap).
pub fn adjust_max_tokens_for_thinking(
    base_max_tokens: Option<u64>,
    model_max_tokens: u64,
    level: &str,
    custom: Option<&ThinkingBudgets>,
) -> (u64, u64) {
    let mut budget = thinking_budget_for_level(level, custom);
    let max_tokens = match base_max_tokens {
        None => model_max_tokens,
        Some(base) => (base + budget).min(model_max_tokens),
    };
    if max_tokens <= budget {
        budget = clamp_thinking_budget_to_answer_room(budget, max_tokens);
    }
    (max_tokens, budget)
}

/// `pi (<platform> <release>; <arch>)`, with Node's platform and arch names.
pub fn pi_user_agent() -> String {
    let (platform, arch) = (jsrt::process::platform(), jsrt::process::arch());
    let release = std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map_or_else(|_| String::new(), |raw| raw.trim().to_string());
    format!("pi ({platform} {release}; {arch})")
}

/// Clamped reasoning effort for OpenAI-style `stream_simple` callers (`None` when off or unset).
pub fn simple_reasoning_effort(model: &Model, options: &SimpleStreamOptions) -> Option<String> {
    options
        .reasoning
        .as_deref()
        .map(|level| clamp_thinking_level(model, level))
        .filter(|effort| *effort != "off")
        .map(str::to_string)
}

/// Validates that a non-empty API key is present on `base`.
pub fn require_api_key(model: &Model, base: &StreamOptions) -> Result<(), String> {
    if base.api_key.as_deref().is_none_or(str::is_empty) {
        return Err(format!("No API key for provider: {}", model.provider));
    }
    Ok(())
}
