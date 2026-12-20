//! Finalization and reconciliation of a completed `claude -p` turn against the admission relay's
//! captured response.

use super::super::admission::Outcome;
use super::super::limit::{self, Signals};
use super::super::{ClaudeError, LOGGED_OUT_HINT};
use super::{
    Finish, NativeCall, NativeResponse, Prepared, StreamOutcome, extract_calls,
    native_error_status, python_str, text_of,
};
use crate::json_ext::{json_obj, set_field};
use ultron_json::{JsonMap, JsonValue};

fn incomplete_upstream_error(
    outcome: &Outcome,
    native_error: Option<&(String, Option<String>)>,
    signals: &Signals,
) -> ClaudeError {
    let complete = outcome.capture.complete;
    let status_text = outcome
        .status
        .map_or_else(|| "None".into(), |code| code.to_string());
    let capture_state = if complete { "complete" } else { "incomplete" };
    let mut first = format!("first upstream attempt: status {status_text}, capture {capture_state}");

    if let Some(failure) = &outcome.failure {
        first.push_str(&format!(", relay failure {failure}"));
    }
    first.push_str(&format!(", native retries denied: {}", outcome.denied));

    let said = outcome.error_text();
    if !said.is_empty() {
        let preview: String = said.chars().take(500).collect();
        first.push_str(&format!(", upstream said: {preview}"));
    }

    let mut message = format!("Incomplete upstream response ({first})");
    if let Some((detail, _)) = native_error {
        message.push_str(&format!(": {detail}"));
    }
    let status = outcome.status.filter(|code| *code >= 400);
    limit::classify(ClaudeError::Api { message, status }, signals)
}

fn classify_native_error(
    detail: &str,
    code: Option<&str>,
    used: bool,
    err_tail: &str,
    signals: &Signals,
) -> ClaudeError {
    if code == Some("authentication_failed") && !used {
        return ClaudeError::LoggedOut(format!("{LOGGED_OUT_HINT} (native: {detail}){err_tail}"));
    }
    let error = ClaudeError::Api {
        message: format!("Native API error: {detail}{err_tail}"),
        status: code.and_then(native_error_status),
    };
    limit::classify(error, signals)
}

fn validate_native_result(
    last_result: &JsonValue,
    calls: &[NativeCall],
    code: Option<i32>,
    handled: bool,
    err_tail: &str,
) -> Result<(), ClaudeError> {
    let subtype = last_result.get("subtype");
    let subtype_str = subtype.and_then(JsonValue::as_str);
    let boundary = !calls.is_empty() && subtype_str == Some("error_max_turns") && code == Some(1);
    let failed = code != Some(0)
        || jsrt::value::truthy(last_result.get("is_error"))
        || subtype_str != Some("success");

    if !boundary && !handled && failed {
        return Err(ClaudeError::Failed(format!(
            "Native request failed: {}{err_tail}",
            python_str(subtype)
        )));
    }
    Ok(())
}

fn compute_text_tail(blocks: &[JsonValue], emitted: &str) -> Result<String, ClaudeError> {
    let text = text_of(blocks, "text", "text");
    if emitted == text {
        Ok(String::new())
    } else if let Some(rest) = text.strip_prefix(emitted) {
        Ok(rest.to_string())
    } else {
        Err(ClaudeError::Failed(
            "Native final text differs from incremental stream".into(),
        ))
    }
}

fn extract_refusal(assistants: &[JsonValue]) -> Option<String> {
    let details = assistants
        .iter()
        .find_map(|item| item.get("stop_details").filter(|val| val.is_object()))
        .cloned()
        .unwrap_or_else(|| JsonValue::Object(JsonMap::new()));
    let explanation = details
        .get("explanation")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|val| !val.is_empty());
    let category = details
        .get("category")
        .and_then(JsonValue::as_str)
        .filter(|val| !val.is_empty());

    explanation
        .map(str::to_string)
        .or_else(|| category.map(|cat| format!("provider refusal category: {cat}")))
}

fn determine_finish(refused: bool, calls: &[NativeCall], assistants: &[JsonValue]) -> Finish {
    if refused {
        return Finish::ContentFilter;
    }
    if !calls.is_empty() {
        return Finish::ToolCalls;
    }
    let hit_length = assistants.iter().any(|item| {
        matches!(
            item.get("stop_reason").and_then(JsonValue::as_str),
            Some("max_tokens" | "model_context_window_exceeded")
        )
    });
    if hit_length {
        Finish::Length
    } else {
        Finish::Stop
    }
}

fn build_admission_report(outcome: &Outcome) -> JsonValue {
    let request_id = outcome
        .request_id
        .as_deref()
        .map_or(JsonValue::Null, JsonValue::from);
    let mut report = json_obj([
        ("upstream_requests", JsonValue::from(u64::from(outcome.used))),
        ("blocked_requests", JsonValue::from(outcome.denied)),
        ("request_id", request_id),
    ]);
    if let Some(unrestored) = &outcome.unrestored {
        set_field(&mut report, "unrestored", JsonValue::from(unrestored.as_str()));
    }
    report
}

fn reconcile_refusal_and_calls(
    assistants: &[JsonValue],
    calls: &mut Vec<NativeCall>,
) -> (bool, Option<String>) {
    let refused = assistants
        .iter()
        .any(|item| item.get("stop_reason").and_then(JsonValue::as_str) == Some("refusal"));
    if refused {
        calls.clear();
        return (true, extract_refusal(assistants));
    }
    (false, None)
}

struct ReconciledTurn {
    assistants: Vec<JsonValue>,
    last_result: JsonValue,
    handled: bool,
    emitted: String,
}

fn apply_captured_outcome(
    outcome: &Outcome,
    native_error: Option<&(String, Option<String>)>,
    signals: &Signals,
    assistants: &mut Vec<JsonValue>,
    stopped: &mut bool,
) -> Result<(), ClaudeError> {
    if !outcome.used {
        return Ok(());
    }
    if outcome.status != Some(200) || !outcome.capture.complete {
        return Err(incomplete_upstream_error(outcome, native_error, signals));
    }
    *assistants = vec![outcome.capture.message.clone().unwrap_or(JsonValue::Null)];
    *stopped = true;
    Ok(())
}

fn reconcile_turn(
    stream: StreamOutcome,
    outcome: &Outcome,
    err_tail: &str,
) -> Result<ReconciledTurn, ClaudeError> {
    let StreamOutcome {
        mut assistants,
        mut results,
        mut stopped,
        emitted,
        native_error,
        mut signals,
        ..
    } = stream;
    signals.header_status = outcome.unified_status.clone();
    signals.header_reset = outcome.unified_reset.clone();
    signals.native_code = native_error.as_ref().and_then(|(_, code)| code.clone());

    apply_captured_outcome(
        outcome,
        native_error.as_ref(),
        &signals,
        &mut assistants,
        &mut stopped,
    )?;

    let first_refusal = assistants
        .first()
        .and_then(|msg| msg.get("stop_reason"))
        .and_then(JsonValue::as_str)
        == Some("refusal");
    let handled = outcome.denied > 0 || (outcome.used && first_refusal);
    if let Some((detail, err_code)) = &native_error
        && !handled
    {
        return Err(classify_native_error(
            detail,
            err_code.as_deref(),
            outcome.used,
            err_tail,
            &signals,
        ));
    }
    if results.len() != 1 || assistants.is_empty() || !stopped {
        return Err(ClaudeError::Failed(format!(
            "Incomplete native response: assistant, message_stop and one result required{err_tail}"
        )));
    }

    Ok(ReconciledTurn {
        assistants,
        last_result: results.remove(0),
        handled,
        emitted,
    })
}

fn extract_usage(
    outcome_used: bool,
    assistants: &[JsonValue],
    last_result: &JsonValue,
) -> Result<JsonValue, ClaudeError> {
    let usage = if outcome_used {
        assistants[0]
            .get("usage")
            .cloned()
            .unwrap_or(JsonValue::Null)
    } else {
        last_result
            .get("usage")
            .cloned()
            .unwrap_or(JsonValue::Null)
    };
    let has_input = usage.get("input_tokens").is_some_and(JsonValue::is_number);
    let has_output = usage.get("output_tokens").is_some_and(JsonValue::is_number);
    if !has_input || !has_output {
        return Err(ClaudeError::Failed(
            "Native result missing complete token usage".into(),
        ));
    }
    Ok(usage)
}

pub(super) fn finalize_response(
    stream: StreamOutcome,
    outcome: &Outcome,
    prepared: &Prepared,
    code: Option<i32>,
    err_tail: &str,
    warnings: Vec<String>,
) -> Result<NativeResponse, ClaudeError> {
    let ReconciledTurn {
        mut assistants,
        last_result,
        handled,
        emitted,
    } = reconcile_turn(stream, outcome, err_tail)?;

    let mut calls = extract_calls(&mut assistants, &prepared.body.names);
    validate_native_result(&last_result, &calls, code, handled, err_tail)?;
    let usage = extract_usage(outcome.used, &assistants, &last_result)?;

    let blocks: Vec<JsonValue> = assistants
        .iter()
        .flat_map(|item| {
            item.get("content")
                .and_then(JsonValue::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .collect();
    let tail = compute_text_tail(&blocks, &emitted)?;
    let (refused, refusal) = reconcile_refusal_and_calls(&assistants, &mut calls);
    let finish = determine_finish(refused, &calls, &assistants);
    let cost = json_obj([
        (
            "total_cost_usd",
            last_result
                .get("total_cost_usd")
                .cloned()
                .unwrap_or(JsonValue::Null),
        ),
        (
            "modelUsage",
            last_result
                .get("modelUsage")
                .cloned()
                .unwrap_or(JsonValue::Null),
        ),
    ]);

    Ok(NativeResponse {
        assistants,
        blocks,
        calls,
        refusal,
        finish,
        usage,
        cost,
        admission: build_admission_report(outcome),
        tail,
        warnings,
    })
}
