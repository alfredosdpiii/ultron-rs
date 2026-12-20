//! Stream-json event loop, usage/error classification, and `stream` / `stream_simple` entry
//! points for `claude -p`.

use super::probe::{
    ClaudeCliCapabilities, empty_work_dir, ensure_claude_cli, resolve_claude_cli, tail,
};
use super::process::{
    ChildEvent, CliProcess, PROVEN_KEYS, acquire, record_proven_key, start_spare, take_spare,
};
use super::request::{PlannedRequest, payload, plan_request};
use super::{
    ClaudeCodeOptions, Env, RuntimeConfig, TOOLS_UNSUPPORTED, USAGE_LIMIT_DIAGNOSTIC, child_env,
    runtime_config,
};
use crate::async_ext::{Either3, select3};
use ai_anthropic::provider::{Run, emit_text_or_thinking_end, json_pointer};
use ai_types::transcript::current_tools;
use ai_types::types::{
    AssistantContent,
    AssistantMessage,
    AssistantMessageDiagnostic,
    AssistantMessageEvent,
    DiagnosticErrorInfo,
    EventSink,
    Model,
    StopReason,
    TextContent,
    ThinkingContent,
    TranscriptContext,
    Usage,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use ultron_json::{JsonMap, JsonValue};

fn non_negative_num(value: Option<&JsonValue>) -> Option<f64> {
    value
        .and_then(JsonValue::as_f64)
        .filter(|num| num.is_finite() && *num >= 0.0)
}

/// Token counts from a `result` event; cost is `total_cost_usd` or `f64::NAN`.
pub fn usage_from_result(result: &JsonValue) -> Usage {
    let usage = result
        .get("usage")
        .filter(|val| val.is_object())
        .cloned()
        .unwrap_or_else(|| JsonValue::Object(JsonMap::new()));
    let count = |key: &str| non_negative_num(usage.get(key)).unwrap_or(0.0) as u64;

    let mut out = Usage {
        input: count("input_tokens"),
        output: count("output_tokens"),
        cache_read: count("cache_read_input_tokens"),
        cache_write: count("cache_creation_input_tokens"),
        ..Usage::default()
    };
    if let Some(long_write) =
        non_negative_num(json_pointer(&usage, "/cache_creation/ephemeral_1h_input_tokens"))
            .filter(|num| *num > 0.0)
    {
        out.cache_write_1h = Some(long_write as u64);
    }
    if let Some(thinking) =
        non_negative_num(json_pointer(&usage, "/output_tokens_details/thinking_tokens"))
    {
        out.reasoning = Some(thinking as u64);
    }
    out.total_tokens = out.input + out.output + out.cache_read + out.cache_write;
    out.cost.total = non_negative_num(result.get("total_cost_usd")).unwrap_or(f64::NAN);
    out
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RateLimitInfo {
    pub status: Option<String>,
    pub rate_limit_type: Option<String>,
    pub resets_at: Option<f64>,
}

pub fn rate_limit_info(event: &JsonValue) -> Option<RateLimitInfo> {
    let info = event.get("rate_limit_info").filter(|val| val.is_object())?;
    Some(RateLimitInfo {
        status: info.get("status").and_then(JsonValue::as_str).map(str::to_string),
        rate_limit_type: info
            .get("rateLimitType")
            .and_then(JsonValue::as_str)
            .map(str::to_string),
        resets_at: non_negative_num(info.get("resetsAt")),
    })
}

pub fn reset_text(info: Option<&RateLimitInfo>) -> String {
    match info.and_then(|item| item.resets_at).filter(|val| *val != 0.0) {
        Some(resets_at) => {
            let millis = if resets_at < 1e12 {
                resets_at * 1000.0
            } else {
                resets_at
            };
            jsrt::date::time_clip(millis).map_or_else(String::new, |clipped| {
                format!("; resets at {}", jsrt::date::iso_string(clipped))
            })
        }
        None => String::new(),
    }
}

enum Failure {
    Length,
    SchemaRejected(String),
    Error { message: String, usage_limit: bool },
}

fn contains_ci(text: &str, needle: &str) -> bool {
    text.to_lowercase().contains(needle)
}

fn is_usage_limit(lower: &str, rate_limit: Option<&RateLimitInfo>) -> bool {
    rate_limit.and_then(|item| item.status.as_deref()) == Some("rejected")
        || ["usage limit", "limit reached", "out of usage", "out of extra usage"]
            .iter()
            .any(|needle| lower.contains(needle))
}

fn usage_limit_failure(text: String, rate_limit: Option<&RateLimitInfo>) -> Failure {
    let window = match rate_limit.and_then(|item| item.rate_limit_type.as_deref()) {
        Some(kind) => format!(" ({kind} window{})", reset_text(rate_limit)),
        None => String::new(),
    };
    Failure::Error {
        message: format!(
            concat!(
                "Claude Code usage limit reached{}: {}. ",
                "The subscription's capacity is exhausted for now; this is not retried.",
            ),
            window, text,
        ),
        usage_limit: true,
    }
}

fn is_auth_failure(text: &str) -> bool {
    [
        "not logged in",
        "please run /login",
        "invalid api key",
        "authentication",
    ]
    .iter()
    .any(|needle| contains_ci(text, needle))
}

fn classify_failure(result: &JsonValue, rate_limit: Option<&RateLimitInfo>) -> Failure {
    let text = result
        .get("result")
        .and_then(JsonValue::as_str)
        .filter(|val| !val.is_empty())
        .unwrap_or("unknown error")
        .to_string();
    let status = non_negative_num(result.get("api_error_status")).map(|code| code as u64);
    let lower = text.to_lowercase();

    if output_limit_exceeded(&lower) {
        return Failure::Length;
    }
    if status == Some(400) && lower.contains("input_schema") {
        return Failure::SchemaRejected(text);
    }
    if is_usage_limit(&lower, rate_limit) {
        return usage_limit_failure(text, rate_limit);
    }
    if status == Some(429) || ai_types::jsutil::loose_match(&text, "rate", "limit") {
        return Failure::Error {
            message: format!("Claude Code rate limited (429): {text}"),
            usage_limit: false,
        };
    }
    if status == Some(529) || lower.contains("overloaded") {
        return Failure::Error {
            message: format!("Claude Code overloaded (529): {text}"),
            usage_limit: false,
        };
    }
    if is_auth_failure(&text) {
        return Failure::Error {
            message: format!(
                "Claude Code CLI authentication failed: {text}. Run `claude auth login` and try again."
            ),
            usage_limit: false,
        };
    }

    let suffix = status
        .filter(|code| *code != 0)
        .map_or_else(String::new, |code| format!(" ({code})"));
    Failure::Error {
        message: format!("Claude Code CLI error{suffix}: {text}"),
        usage_limit: false,
    }
}

/// Matches `/exceeded the \d+ output token maximum/i`.
fn output_limit_exceeded(lower: &str) -> bool {
    let mut rest = lower;
    while let Some(index) = rest.find("exceeded the ") {
        let after = &rest[index + "exceeded the ".len()..];
        let digits = after.chars().take_while(char::is_ascii_digit).count();
        if digits > 0 && after[digits..].starts_with(" output token maximum") {
            return true;
        }
        rest = &rest[index + 1..];
    }
    false
}

fn diagnostic(kind: &str, message: &str) -> AssistantMessageDiagnostic {
    AssistantMessageDiagnostic {
        kind: kind.into(),
        timestamp: jsrt::date::now_ms(),
        error: Some(DiagnosticErrorInfo {
            name: None,
            message: message.into(),
            stack: None,
            code: None,
        }),
        details: None,
    }
}

struct CliStream {
    blocks: HashMap<i64, usize>,
    streamed: HashSet<String>,
    rate_limit: Option<RateLimitInfo>,
    usage_known: bool,
    warnings: Vec<String>,
}

enum RunError {
    Aborted(String),
    Failed { message: String, usage_limit: bool },
}

impl CliStream {
    fn warn(&mut self, message: String) {
        if !self.warnings.contains(&message) {
            self.warnings.push(message);
        }
    }
}

fn add_text_block(run: &mut Run<'_, '_, CliStream>, text: &str) {
    run.output.content.push(AssistantContent::Text(TextContent {
        text: String::new(),
        text_signature: None,
    }));
    let index = run.output.content.len() - 1;
    run.emit(|partial| AssistantMessageEvent::TextStart {
        content_index: index,
        partial,
    });
    if let AssistantContent::Text(block) = &mut run.output.content[index] {
        block.text = text.to_string();
    }
    let delta = text.to_string();
    run.emit(|partial| AssistantMessageEvent::TextDelta {
        content_index: index,
        delta,
        partial,
    });
    let content = text.to_string();
    run.emit(|partial| AssistantMessageEvent::TextEnd {
        content_index: index,
        content,
        partial,
    });
}

fn on_message_start(run: &mut Run<'_, '_, CliStream>, event: &JsonValue) {
    run.state.blocks.clear();
    if let Some(response_id) = json_pointer(event, "/message/id").and_then(JsonValue::as_str) {
        run.state.streamed.insert(response_id.to_string());
        run.output.response_id = Some(response_id.to_string());
    }
    if let Some(model_name) = json_pointer(event, "/message/model").and_then(JsonValue::as_str)
        && model_name != run.output.model
    {
        run.output.response_model = Some(model_name.to_string());
    }
}

fn on_content_block_start(
    run: &mut Run<'_, '_, CliStream>,
    event: &JsonValue,
    cli_index: i64,
    structured: bool,
) {
    match json_pointer(event, "/content_block/type").and_then(JsonValue::as_str) {
        Some("text") if !structured => {
            run.output.content.push(AssistantContent::Text(TextContent {
                text: String::new(),
                text_signature: None,
            }));
            let index = run.output.content.len() - 1;
            run.state.blocks.insert(cli_index, index);
            run.emit(|partial| AssistantMessageEvent::TextStart {
                content_index: index,
                partial,
            });
        }
        Some("thinking") => {
            run.output
                .content
                .push(AssistantContent::Thinking(ThinkingContent {
                    thinking: String::new(),
                    thinking_signature: None,
                    redacted: None,
                }));
            let index = run.output.content.len() - 1;
            run.state.blocks.insert(cli_index, index);
            run.emit(|partial| AssistantMessageEvent::ThinkingStart {
                content_index: index,
                partial,
            });
        }
        _ => {}
    }
}

fn on_content_block_delta(run: &mut Run<'_, '_, CliStream>, event: &JsonValue, index: usize) {
    let delta = event.get("delta").cloned().unwrap_or(JsonValue::Null);
    match (
        delta.get("type").and_then(JsonValue::as_str),
        &mut run.output.content[index],
    ) {
        (Some("text_delta"), AssistantContent::Text(block)) => {
            if let Some(text) = delta.get("text").and_then(JsonValue::as_str) {
                block.text.push_str(text);
                let piece = text.to_string();
                run.emit(|partial| AssistantMessageEvent::TextDelta {
                    content_index: index,
                    delta: piece,
                    partial,
                });
            }
        }
        (Some("thinking_delta"), AssistantContent::Thinking(block)) => {
            if let Some(text) = delta.get("thinking").and_then(JsonValue::as_str) {
                block.thinking.push_str(text);
                let piece = text.to_string();
                run.emit(|partial| AssistantMessageEvent::ThinkingDelta {
                    content_index: index,
                    delta: piece,
                    partial,
                });
            }
        }
        _ => {}
    }
}

fn on_stream_event(run: &mut Run<'_, '_, CliStream>, event: &JsonValue, structured: bool) {
    let kind = event
        .get("type")
        .and_then(JsonValue::as_str)
        .unwrap_or_default();
    if kind == "message_start" {
        on_message_start(run, event);
        return;
    }
    let cli_index = event.get("index").and_then(JsonValue::as_i64).unwrap_or(-1);
    if kind == "content_block_start" {
        on_content_block_start(run, event, cli_index, structured);
        return;
    }
    let Some(&index) = run.state.blocks.get(&cli_index) else {
        return;
    };
    if kind == "content_block_delta" {
        on_content_block_delta(run, event, index);
    } else if kind == "content_block_stop" {
        run.state.blocks.remove(&cli_index);
        emit_text_or_thinking_end(run, index);
    }
}

fn on_assistant(run: &mut Run<'_, '_, CliStream>, event: &JsonValue, structured: bool) {
    if structured {
        return;
    }
    let Some(message) = event.get("message").filter(|val| val.is_object()) else {
        return;
    };
    if let Some(msg_id) = message.get("id").and_then(JsonValue::as_str)
        && run.state.streamed.contains(msg_id)
    {
        return;
    }
    if message.get("model").and_then(JsonValue::as_str) == Some("<synthetic>") {
        return;
    }
    for part in message
        .get("content")
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten()
    {
        if part.get("type").and_then(JsonValue::as_str) == Some("text")
            && let Some(text) = part
                .get("text")
                .and_then(JsonValue::as_str)
                .filter(|val| !val.is_empty())
        {
            add_text_block(run, text);
        }
    }
}

fn finish_result(
    run: &mut Run<'_, '_, CliStream>,
    result: &JsonValue,
    plan: &PlannedRequest,
) -> Option<Failure> {
    run.output.usage = usage_from_result(result);
    run.state.usage_known = true;
    if result.get("is_error") == Some(&JsonValue::Bool(true)) {
        return match classify_failure(result, run.state.rate_limit.as_ref()) {
            Failure::Length => {
                run.output.stop_reason = StopReason::Length;
                run.output.raw_stop_reason = Some("max_output_tokens".into());
                None
            }
            other => Some(other),
        };
    }

    if plan.structured {
        let text = match result.get("structured_output").filter(|val| !val.is_null()) {
            Some(value) => jsrt::json::stringify(value),
            None => result
                .get("result")
                .and_then(JsonValue::as_str)
                .unwrap_or_default()
                .to_string(),
        };
        add_text_block(run, &text);
    } else if !run
        .output
        .content
        .iter()
        .any(|part| matches!(part, AssistantContent::Text(_)))
        && let Some(text) = result
            .get("result")
            .and_then(JsonValue::as_str)
            .filter(|val| !val.is_empty())
    {
        add_text_block(run, text);
    }

    let stop = result.get("stop_reason").and_then(JsonValue::as_str);
    run.output.stop_reason = if stop == Some("max_tokens") {
        StopReason::Length
    } else {
        StopReason::Stop
    };
    if let Some(stop) = stop {
        run.output.raw_stop_reason = Some(stop.to_string());
    }
    run.output.end_turn = Some(stop == Some("end_turn"));
    None
}

fn on_rate_limit_event(run: &mut Run<'_, '_, CliStream>, event: &JsonValue) {
    if let Some(info) = rate_limit_info(event) {
        run.state.rate_limit = Some(info);
    }
    if let Some(info) = run.state.rate_limit.clone()
        && info.status.as_deref() == Some("allowed_warning")
    {
        run.state.warn(format!(
            "Claude Code subscription usage is near its {} limit{}",
            info.rate_limit_type.as_deref().unwrap_or_default(),
            reset_text(Some(&info))
        ));
    }
}

fn warn_api_key_source(run: &mut Run<'_, '_, CliStream>, event: &JsonValue) {
    let Some(source) = event
        .get("apiKeySource")
        .and_then(JsonValue::as_str)
        .filter(|val| *val != "none")
    else {
        return;
    };
    run.state.warn(format!(
        concat!(
            "the Claude Code CLI is using an API key (apiKeySource: {}) ",
            "instead of the subscription login; calls may be billed to that key",
        ),
        source,
    ));
}

fn dispatch_child_event(
    run: &mut Run<'_, '_, CliStream>,
    event: &JsonValue,
    plan: &PlannedRequest,
) -> Option<Option<Failure>> {
    match (
        event.get("type").and_then(JsonValue::as_str),
        event.get("subtype").and_then(JsonValue::as_str),
    ) {
        (Some("system"), Some("init")) => warn_api_key_source(run, event),
        (Some("stream_event"), _) => {
            if let Some(inner) = event.get("event").filter(|val| val.is_object()) {
                on_stream_event(run, inner, plan.structured);
            }
        }
        (Some("assistant"), _) => on_assistant(run, event, plan.structured),
        (Some("rate_limit_event"), _) => on_rate_limit_event(run, event),
        (Some("result"), _) => return Some(finish_result(run, event, plan)),
        _ => {}
    }
    None
}

async fn drive_child(
    run: &mut Run<'_, '_, CliStream>,
    child: &mut CliProcess,
    plan: &PlannedRequest,
    signal: Option<&ai_types::http::AbortSignal>,
    deadline: Instant,
    timeout_ms: u64,
) -> Result<Option<Failure>, RunError> {
    if ai_types::http::is_aborted(signal) {
        child.kill();
        return Err(RunError::Aborted(
            ai_anthropic::provider::REQUEST_WAS_ABORTED.into(),
        ));
    }
    child.send(&plan.message);
    loop {
        let event = recv_child_event(child, signal, deadline, timeout_ms).await?;
        if let Some(result) = dispatch_child_event(run, &event, plan) {
            return Ok(result);
        }
    }
}

async fn recv_child_event(
    child: &mut CliProcess,
    signal: Option<&ai_types::http::AbortSignal>,
    deadline: Instant,
    timeout_ms: u64,
) -> Result<JsonValue, RunError> {
    let next = match select3(
        child.events.recv(),
        ai_types::http::cancelled(signal),
        ultron_async::sleep_until(deadline),
    )
    .await
    {
        Either3::First(event) => event,
        Either3::Second(()) => {
            child.kill();
            return Err(RunError::Aborted(
                ai_anthropic::provider::REQUEST_WAS_ABORTED.into(),
            ));
        }
        Either3::Third(()) => {
            child.kill();
            return Err(RunError::Failed {
                message: format!(
                    "Claude Code CLI request timed out after {}s",
                    (timeout_ms as f64 / 1000.0).round()
                ),
                usage_limit: false,
            });
        }
    };

    match next {
        Some(ChildEvent::Line(event)) => Ok(event),
        Some(ChildEvent::Exited(code, signal_num)) => Err(child_exit_error(child, code, signal_num)),
        None => Err(child_exit_error(child, None, None)),
    }
}

fn unknown_option_error(stderr: &str) -> Option<RunError> {
    let start = stderr.find("unknown option '")?;
    let rest = &stderr[start + "unknown option '".len()..];
    let end = rest.find('\'')?;
    let rejected = &rest[..end];
    Some(RunError::Failed {
        message: format!(
            concat!(
                "claude-code provider: the installed Claude Code CLI rejected {}. ",
                "Update Claude Code (`claude update`).",
            ),
            rejected,
        ),
        usage_limit: false,
    })
}

fn child_exit_error(child: &CliProcess, code: Option<i32>, signal: Option<i32>) -> RunError {
    if let Some(error) = &child.spawn_error {
        return RunError::Failed {
            message: format!("Claude Code CLI failed to start: {error}"),
            usage_limit: false,
        };
    }

    let stderr = jsrt::sync::lock(&child.stderr).clone();
    if let Some(err) = unknown_option_error(&stderr) {
        return err;
    }

    let how = match (signal, code) {
        (Some(sig), _) => jsrt::process::signal_name(sig),
        (None, code) => format!(
            "code {}",
            code.map_or_else(|| "null".into(), |num| num.to_string())
        ),
    };
    let trimmed = stderr.trim();
    let detail = if trimmed.is_empty() {
        String::new()
    } else {
        format!(": {}", tail(trimmed, 1_000))
    };

    RunError::Failed {
        message: format!("Claude Code CLI exited ({how}) before a result{detail}"),
        usage_limit: false,
    }
}

/// Runs one request against the Claude Code CLI as an assistant-message stream.
pub async fn stream_simple(
    model: &Model,
    context: &TranscriptContext,
    options: &ClaudeCodeOptions,
    sink: &mut EventSink<'_>,
) -> AssistantMessage {
    let mut output = AssistantMessage::pending(model, jsrt::date::now_ms());
    output.stop_reason = StopReason::Stop;
    let state = CliStream {
        blocks: HashMap::new(),
        streamed: HashSet::new(),
        rate_limit: None,
        usage_known: false,
        warnings: Vec::new(),
    };
    let mut run = Run::new(output, sink, state);
    let mut spawned = false;
    let result = drive(&mut run, model, context, options, &mut spawned).await;

    match result {
        Ok(()) => finalize_stream_ok(&mut run),
        Err(error) => finalize_stream_err(&mut run, options, error, spawned),
    }
    run.output.clone()
}

fn finalize_stream_ok(run: &mut Run<'_, '_, CliStream>) {
    if !run.state.warnings.is_empty() {
        run.output.diagnostics = Some(
            run.state
                .warnings
                .iter()
                .map(|warn| diagnostic("claude_code_warning", warn))
                .collect(),
        );
    }
    let reason = if run.output.stop_reason == StopReason::Length {
        StopReason::Length
    } else {
        StopReason::Stop
    };
    run.emit(|message| AssistantMessageEvent::Done { reason, message });
}

fn finalize_stream_err(
    run: &mut Run<'_, '_, CliStream>,
    options: &ClaudeCodeOptions,
    error: RunError,
    spawned: bool,
) {
    let signal_aborted = ai_types::http::is_aborted(options.base.base.signal());
    let (message, usage_limit, aborted) = match error {
        RunError::Aborted(message) => (message, false, true),
        RunError::Failed {
            message,
            usage_limit,
        } => (message, usage_limit, signal_aborted),
    };
    run.output.stop_reason = if aborted {
        StopReason::Aborted
    } else {
        StopReason::Error
    };
    run.output.error_message = Some(message.clone());

    let mut diagnostics: Vec<AssistantMessageDiagnostic> = run
        .state
        .warnings
        .iter()
        .map(|warn| diagnostic("claude_code_warning", warn))
        .collect();
    if usage_limit {
        diagnostics.push(diagnostic(USAGE_LIMIT_DIAGNOSTIC, &message));
    }
    if !diagnostics.is_empty() {
        run.output.diagnostics = Some(diagnostics);
    }
    if spawned && !run.state.usage_known {
        run.output.usage.cost.total = f64::NAN;
    }

    let reason = run.output.stop_reason;
    run.emit(|error_msg| AssistantMessageEvent::Error {
        reason,
        error: error_msg,
    });
}

fn failed(message: String) -> RunError {
    RunError::Failed {
        message,
        usage_limit: false,
    }
}

fn validate_no_tools(model: &Model, context: &TranscriptContext) -> Result<(), RunError> {
    let tools: Vec<String> = current_tools(&context.messages)
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    if tools.is_empty() {
        return Ok(());
    }
    let listed = tools.iter().take(8).cloned().collect::<Vec<_>>().join(", ");
    let more = if tools.len() > 8 { ", ..." } else { "" };
    Err(failed(format!(
        "{}/{} {TOOLS_UNSUPPORTED} (this lane declares tools: {listed}{more}).",
        model.provider, model.id
    )))
}

struct DriveSetup {
    env: Env,
    config: RuntimeConfig,
    bin: String,
    cwd: PathBuf,
    capabilities: ClaudeCliCapabilities,
    request: JsonValue,
}

async fn prepare_drive_setup(
    run: &mut Run<'_, '_, CliStream>,
    model: &Model,
    context: &TranscriptContext,
    options: &ClaudeCodeOptions,
) -> Result<DriveSetup, RunError> {
    let base = &options.base.base;
    let signal = base.signal();
    if ai_types::http::is_aborted(signal) {
        return Err(RunError::Aborted(
            ai_anthropic::provider::OPERATION_ABORTED.into(),
        ));
    }
    validate_no_tools(model, context)?;

    let env = child_env(base);
    let config = runtime_config(&env, base);
    let bin = resolve_claude_cli(&env).map_err(failed)?;
    let cwd = empty_work_dir().map_err(failed)?;
    let capabilities = ensure_claude_cli(&bin, &env, &cwd).await.map_err(failed)?;
    for warning in &capabilities.warnings {
        run.state.warn(warning.clone());
    }
    if ai_types::http::is_aborted(signal) {
        return Err(RunError::Aborted(
            ai_anthropic::provider::OPERATION_ABORTED.into(),
        ));
    }

    let mut request = payload(model, context, options);
    if let Some(next) = base.on_payload.as_ref().and_then(|hook| hook(&request, model)) {
        request = next;
    }

    Ok(DriveSetup {
        env,
        config,
        bin,
        cwd,
        capabilities,
        request,
    })
}

fn remember_proven_key(
    setup: &DriveSetup,
    plan: &PlannedRequest,
    key: &str,
    signal: Option<&ai_types::http::AbortSignal>,
    session_id: Option<&str>,
) {
    if ai_types::http::is_aborted(signal) {
        return;
    }
    record_proven_key(key);
    if plan.system_prompt_file.is_none() && session_id.is_none() {
        start_spare(key, &setup.bin, &plan.args, &plan.env, &setup.cwd, setup.config);
    }
}

fn spawn_or_reuse_child(
    setup: &DriveSetup,
    plan: &PlannedRequest,
    key: &str,
    spawned: &mut bool,
) -> CliProcess {
    let child = take_spare(key)
        .unwrap_or_else(|| CliProcess::spawn(&setup.bin, &plan.args, &plan.env, &setup.cwd));
    *spawned = true;
    if jsrt::sync::lock(&PROVEN_KEYS).contains(key) {
        start_spare(key, &setup.bin, &plan.args, &plan.env, &setup.cwd, setup.config);
    }
    child
}

fn spare_cache_key(setup: &DriveSetup, plan: &PlannedRequest) -> String {
    let args_array = JsonValue::Array(
        plan.args
            .iter()
            .map(|arg| JsonValue::from(arg.as_str()))
            .collect(),
    );
    let mut env_map = JsonMap::new();
    for (key, value) in &plan.env {
        env_map.insert(key.clone(), JsonValue::from(value.as_str()));
    }
    let tuple = JsonValue::Array(vec![
        JsonValue::from(setup.bin.as_str()),
        JsonValue::from(setup.cwd.to_string_lossy().into_owned()),
        args_array,
        JsonValue::Object(env_map),
    ]);
    jsrt::json::stringify(&tuple)
}

enum AttemptOutcome {
    Done,
    RetryWithoutSchema,
}

struct AttemptContext<'a> {
    setup: &'a DriveSetup,
    model: &'a Model,
    options: &'a ClaudeCodeOptions,
    deadline: Instant,
}

async fn run_cli_attempt(
    run: &mut Run<'_, '_, CliStream>,
    ctx: &AttemptContext<'_>,
    use_schema_flag: bool,
    spawned: &mut bool,
) -> Result<AttemptOutcome, RunError> {
    let signal = ctx.options.base.base.signal();
    let session_id = ctx.options.base.base.session_id.as_deref();
    let plan = plan_request(
        ctx.model,
        &ctx.setup.request,
        &ctx.setup.env,
        ctx.model.max_tokens,
        &ctx.setup.capabilities,
        use_schema_flag,
        session_id,
    )
    .map_err(failed)?;

    let key = spare_cache_key(ctx.setup, &plan);
    let mut child = spawn_or_reuse_child(ctx.setup, &plan, &key, spawned);
    let attempt = drive_child(
        run,
        &mut child,
        &plan,
        signal,
        ctx.deadline,
        ctx.setup.config.timeout_ms,
    )
    .await;
    child.finish();

    match attempt? {
        Some(Failure::SchemaRejected(message)) if use_schema_flag => {
            run.state.warn(format!(
                "--json-schema was rejected ({message}); asked for JSON in the prompt instead"
            ));
            Ok(AttemptOutcome::RetryWithoutSchema)
        }
        Some(Failure::SchemaRejected(message)) => Err(failed(message)),
        Some(Failure::Error {
            message,
            usage_limit,
        }) => Err(RunError::Failed {
            message,
            usage_limit,
        }),
        Some(Failure::Length) | None => {
            remember_proven_key(ctx.setup, &plan, &key, signal, session_id);
            Ok(AttemptOutcome::Done)
        }
    }
}

async fn drive(
    run: &mut Run<'_, '_, CliStream>,
    model: &Model,
    context: &TranscriptContext,
    options: &ClaudeCodeOptions,
    spawned: &mut bool,
) -> Result<(), RunError> {
    let setup = prepare_drive_setup(run, model, context, options).await?;
    let _permit = acquire(setup.config.concurrency, options.base.base.signal())
        .await
        .map_err(RunError::Aborted)?;
    let deadline = Instant::now() + Duration::from_millis(setup.config.timeout_ms);
    run.start();

    let attempt_ctx = AttemptContext {
        setup: &setup,
        model,
        options,
        deadline,
    };
    let mut use_schema_flag = true;
    loop {
        match run_cli_attempt(run, &attempt_ctx, use_schema_flag, spawned).await? {
            AttemptOutcome::Done => return Ok(()),
            AttemptOutcome::RetryWithoutSchema => use_schema_flag = false,
        }
    }
}

/// Alias for [`stream_simple`].
pub async fn stream(
    model: &Model,
    context: &TranscriptContext,
    options: &ClaudeCodeOptions,
    sink: &mut EventSink<'_>,
) -> AssistantMessage {
    stream_simple(model, context, options, sink).await
}
