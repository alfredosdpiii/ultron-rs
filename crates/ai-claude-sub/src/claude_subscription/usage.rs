//! Converts Claude Code `rate_limit_event` payloads into the `claude_code_usage` diagnostic
//! displayed in the TUI footer.

use ai_types::types::AssistantMessageDiagnostic;
use ultron_json::{JsonMap, JsonValue};

pub const CLAUDE_USAGE_DIAGNOSTIC: &str = "claude_code_usage";

/// Plan status and per-window utilization/reset entries in event order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClaudeRateLimits {
    pub status: Option<String>,
    pub windows: Vec<(String, Option<JsonValue>, Option<JsonValue>)>,
}

fn non_negative_number(value: Option<&JsonValue>) -> Option<JsonValue> {
    value
        .filter(|val| val.as_f64().is_some_and(|num| num.is_finite() && num >= 0.0))
        .cloned()
}

/// Extracts unified rate-limit windows plus the event's own `rateLimitType` window if absent.
pub fn rate_limits_from_event(event: &JsonValue) -> Option<ClaudeRateLimits> {
    let info = event.get("rate_limit_info").and_then(JsonValue::as_object)?;
    let mut windows: Vec<(String, Option<JsonValue>, Option<JsonValue>)> = Vec::new();

    if let Some(unified) = info.get("unifiedWindows").and_then(JsonValue::as_object) {
        for (name, value) in unified {
            let Some(window) = value.as_object() else {
                continue;
            };
            let entry = (
                name.clone(),
                non_negative_number(window.get("utilization")),
                non_negative_number(window.get("resetsAt")),
            );
            match windows.iter_mut().find(|(existing, _, _)| existing == name) {
                Some(slot) => *slot = entry,
                None => windows.push(entry),
            }
        }
    }

    if let Some(kind) = info.get("rateLimitType").and_then(JsonValue::as_str)
        && !windows.iter().any(|(existing, _, _)| existing == kind)
    {
        windows.push((
            kind.to_string(),
            non_negative_number(info.get("utilization")),
            non_negative_number(info.get("resetsAt")),
        ));
    }

    Some(ClaudeRateLimits {
        status: info
            .get("status")
            .and_then(JsonValue::as_str)
            .map(str::to_string),
        windows,
    })
}

/// Builds a `claude_code_usage` diagnostic with `details.windows` and optional `details.status`.
pub fn usage_diagnostic(limits: &ClaudeRateLimits, timestamp: i64) -> AssistantMessageDiagnostic {
    let mut windows = JsonMap::new();
    for (name, utilization, resets_at) in &limits.windows {
        let mut window = JsonMap::new();
        if let Some(util) = utilization {
            window.insert("utilization".into(), util.clone());
        }
        if let Some(reset) = resets_at {
            window.insert("resetsAt".into(), reset.clone());
        }
        windows.insert(name.clone(), JsonValue::Object(window));
    }

    let mut details = JsonMap::new();
    if let Some(status) = &limits.status {
        details.insert("status".into(), JsonValue::String(status.clone()));
    }
    details.insert("windows".into(), JsonValue::Object(windows));

    AssistantMessageDiagnostic {
        kind: CLAUDE_USAGE_DIAGNOSTIC.into(),
        timestamp,
        error: None,
        details: Some(details),
    }
}
