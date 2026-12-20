//! Classifies whether a failed subscription call means the Claude plan is out of usage (its
//! five-hour or weekly window is exhausted until reset), as opposed to a transient 429 or
//! overload. Only plan usage exhaustion routes to API credits ([`super::fallback`]).

use super::ClaudeError;
use ultron_json::JsonValue;

/// Additional rate-limit signals recorded alongside an error message.
#[derive(Clone, Debug, Default)]
pub struct Signals {
    /// `rate_limit_info` of the newest `rate_limit_event` native emitted.
    pub event: Option<JsonValue>,
    /// `anthropic-ratelimit-unified-status` of the relayed answer.
    pub header_status: Option<String>,
    /// `anthropic-ratelimit-unified-reset` of the relayed answer.
    pub header_reset: Option<String>,
    /// Native's error code (`rate_limit`, `overloaded`, ...).
    pub native_code: Option<String>,
}

fn epoch_ms(value: f64) -> Option<i64> {
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    let millis = if value < 1e12 { value * 1000.0 } else { value };
    Some(millis as i64)
}

fn worded(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.contains("usage limit")
        || lower.contains("limit reached")
        || lower.contains("out of usage")
        || lower.contains("out of extra usage")
        || lower
            .find("hit your")
            .is_some_and(|offset| lower[offset..].contains("limit"))
}

/// Extracts the reset timestamp from `Claude AI usage limit reached|<epoch>`.
fn text_reset(text: &str) -> Option<i64> {
    let (_, rest) = text.split_once("limit reached|")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    epoch_ms(digits.parse().ok()?)
}

/// Returns `Some(reset)` when `error` is the plan's usage limit (`reset` in epoch ms when
/// reported), else `None`.
pub fn usage_limit(error: &ClaudeError, signals: &Signals) -> Option<Option<i64>> {
    let ClaudeError::Api { message, status } = error else {
        return None;
    };
    let rejected = signals
        .event
        .as_ref()
        .is_some_and(|evt| evt.get("status").and_then(JsonValue::as_str) == Some("rejected"))
        || signals
            .header_status
            .as_deref()
            .is_some_and(|val| val.trim().eq_ignore_ascii_case("rejected"));
    let throttled = *status == Some(429) || signals.native_code.as_deref() == Some("rate_limit");
    if !rejected && !(throttled && worded(message)) {
        return None;
    }

    let from_event = signals
        .event
        .as_ref()
        .and_then(|evt| evt.get("resetsAt"))
        .and_then(JsonValue::as_f64)
        .and_then(epoch_ms);
    let from_header = signals
        .header_reset
        .as_deref()
        .and_then(|raw| raw.trim().parse::<f64>().ok())
        .and_then(epoch_ms);
    Some(from_event.or(from_header).or_else(|| text_reset(message)))
}

/// Converts `error` into [`ClaudeError::UsageLimit`] when it indicates plan usage exhaustion.
pub fn classify(error: ClaudeError, signals: &Signals) -> ClaudeError {
    match usage_limit(&error, signals) {
        Some(resets_at) => ClaudeError::UsageLimit {
            message: error.to_string(),
            resets_at,
        },
        None => error,
    }
}
