//! Automatic compaction of the root lane: the settings it runs with and when it starts. The session worker's
//! harness (packages/agent/src/harness/runtime/drive) compacts at a run's checkpoints, before the run ends or before
//! its next request, when the context crosses `contextWindow - reserveTokens` (`checkpoint.ts`,
//! `prepareCompactionThreshold`), and on a response that overflowed the window, compacting and retrying the request
//! once (`response.ts`, `publishResponse`). The session actor runs both ([`crate::core`]); this module is the
//! arithmetic and the classification, ported from pi-ai `isContextOverflow` / `isRecoverableLength` and the settings
//! manager's `getCompactionSettings`.

use crate::json_ext::JsonExt;
use ai::{AssistantMessage, StopReason};
use compaction::CompactionSettings;
use ultron_json::JsonValue as Value;

/// Why an automatic compaction runs (`compaction_start.reason`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Threshold,
    Overflow,
}

impl Reason {
    pub fn name(self) -> &'static str {
        match self {
            Reason::Threshold => "threshold",
            Reason::Overflow => "overflow",
        }
    }

    pub fn parse(name: &str) -> Option<Reason> {
        match name {
            "threshold" => Some(Reason::Threshold),
            "overflow" => Some(Reason::Overflow),
            _ => None,
        }
    }
}

/// `getCompactionTokenSetting`: a token setting must be a non-negative safe integer.
fn token_setting(value: Option<&Value>, what: &str) -> Result<Option<u64>, String> {
    let Some(value) = value else { return Ok(None) };
    match value.as_f64() {
        Some(n) if jsrt::number::is_safe_integer(n) && n >= 0.0 && value.is_number() => Ok(Some(n as u64)),
        _ => Err(format!(
            "Invalid {what} setting: {}. Expected a non-negative safe integer.",
            jsrt::value::string(Some(value))
        )),
    }
}

/// `getCompactionSettings(model)`: `compaction.enabled` (default on), and each token setting from the model's
/// `compaction.modelOverrides["provider/id"]`, else the ordinary setting, else the default (16384 reserved, 20000
/// kept). `enabled` overrides the setting (`set_auto_compaction` on a live session).
pub fn settings(
    settings: &Value,
    provider: &str,
    model_id: &str,
    enabled: Option<bool>,
) -> Result<CompactionSettings, String> {
    let defaults = CompactionSettings::default();
    let compaction = settings.get("compaction");
    let key = format!("{provider}/{model_id}");
    let reserve_tokens = resolve_token_field(compaction, &key, "reserveTokens", defaults.reserve_tokens)?;
    let keep_recent_tokens = resolve_token_field(compaction, &key, "keepRecentTokens", defaults.keep_recent_tokens)?;
    let configured = compaction_enabled_setting(compaction);
    Ok(CompactionSettings {
        enabled: enabled.unwrap_or(configured),
        reserve_tokens,
        keep_recent_tokens,
    })
}

fn resolve_token_field(compaction: Option<&Value>, key: &str, field: &str, fallback: u64) -> Result<u64, String> {
    let ordinary = token_setting(compaction.and_then(|c| c.get(field)), &format!("compaction.{field}"))?;
    let entry = compaction
        .and_then(|c| c.get("modelOverrides"))
        .and_then(|o| o.get(key));
    if let Some(entry) = entry
        && !entry.is_object()
    {
        return Err(format!(
            "Invalid compaction.modelOverrides[\"{key}\"] setting: {}. Expected an object.",
            jsrt::value::string(Some(entry))
        ));
    }
    let overridden = token_setting(
        entry.and_then(|e| e.get(field)),
        &format!("compaction.modelOverrides[\"{key}\"].{field}"),
    )?;
    Ok(overridden.or(ordinary).unwrap_or(fallback))
}

fn compaction_enabled_setting(compaction: Option<&Value>) -> bool {
    match compaction.and_then(|c| c.get("enabled")) {
        None | Some(Value::Null) => true,
        Some(Value::Bool(on)) => *on,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

/// pi-ai `isContextOverflow(message, contextWindow)`: an error a provider uses for an oversized request, a successful
/// response whose input exceeds the window (silent overflow), or a length stop with no output that filled it.
pub fn is_context_overflow(message: &AssistantMessage, context_window: u64) -> bool {
    if harness::chat::models::is_context_overflow(message) {
        return true;
    }
    let input = message.usage.input + message.usage.cache_read;
    if context_window > 0 && message.stop_reason == StopReason::Stop && input > context_window {
        return true;
    }
    context_window > 0
        && message.stop_reason == StopReason::Length
        && message.usage.output == 0
        && input as f64 >= context_window as f64 * 0.99
}

/// pi-ai `isRecoverableLength`: a length stop below the output limit the request asked for.
pub fn is_recoverable_length(message: &AssistantMessage, desired_max_output: u64) -> bool {
    message.stop_reason == StopReason::Length && desired_max_output > 0 && message.usage.output < desired_max_output
}

/// `publishResponse`'s overflow: the response overflowed the window, or stopped for length below the requested
/// limit; either one compacts and retries once.
pub fn overflowed(message: &AssistantMessage, context_window: u64, intended_output_limit: u64) -> bool {
    is_context_overflow(message, context_window) || is_recoverable_length(message, intended_output_limit)
}

/// `normalizeError`: an overflowed response as the error it is committed as.
pub fn as_error(message: &AssistantMessage) -> AssistantMessage {
    let mut error = message.clone();
    error.error_message = Some(
        message
            .error_message
            .clone()
            .unwrap_or_else(|| "Assistant request exceeded the context window".into()),
    );
    error.stop_reason = StopReason::Error;
    error
}

/// Whether a threshold compaction can be due at all: automatic compaction is on and the model has a window. The cheap
/// half of [`threshold_due`], for callers that would otherwise build the whole context to learn nothing is due.
pub fn may_be_due(settings: &CompactionSettings, context_window: u64) -> bool {
    settings.enabled && context_window != 0
}

/// `prepareCompactionThreshold`: a threshold compaction is due at a checkpoint when compaction is on, the branch has
/// no compaction at or after the checkpoint's trigger entry, and the context leaves less than `reserveTokens` of the
/// window. `path` is the branch, oldest first; `tokens_before` the preparation's context estimate.
pub fn threshold_due<V: std::borrow::Borrow<Value>>(
    settings: &CompactionSettings,
    path: &[V],
    trigger: Option<&str>,
    tokens_before: u64,
    context_window: u64,
) -> bool {
    if !may_be_due(settings, context_window) {
        return false;
    }
    let newest_compaction = path.iter().rposition(|e| e.borrow().at("type").as_str() == Some("compaction"));
    let trigger_index = trigger.and_then(|t| path.iter().position(|e| e.borrow().at("id").as_str() == Some(t)));
    if let Some(compaction) = newest_compaction
        && trigger_index.is_none_or(|trigger| compaction >= trigger)
    {
        return false;
    }
    compaction::should_compact(tokens_before, context_window, settings)
}
