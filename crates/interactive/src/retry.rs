//! Retry of the last failed turn (omp `app.retry`, F5): whether the transcript tail is retryable (oh-my-pi
//! turn-recovery.ts `hasAbortedToolCallTail`). The retry itself is a session request the client sends.

use crate::json_ext::JsonExt;
use ultron_json::JsonValue as Value;

/// The tail is a failed or aborted assistant turn, possibly followed by the placeholder tool results an aborted
/// tool call leaves (or by an errored tool result when Esc landed during execution). A settled successful
/// assistant message leaves nothing to retry.
pub fn failed_turn_tail(messages: &[Value]) -> bool {
    let mut i = messages.len();
    let mut errored_result = false;
    while i > 0 && messages[i - 1].at("role").as_str() == Some("toolResult") {
        errored_result |= messages[i - 1].at("isError").as_bool() == Some(true);
        i -= 1;
    }
    let Some(last) = i.checked_sub(1).map(|i| &messages[i]) else {
        return false;
    };
    if last.at("role").as_str() != Some("assistant") {
        return false;
    }
    match last.at("stopReason").as_str() {
        Some("error") | Some("aborted") => true,
        Some("toolUse") => errored_result && i < messages.len(),
        _ => false,
    }
}
