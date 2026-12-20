//! The `claude-subscription` provider: drives the official `claude` CLI as a request-scoped
//! model client on the user's Claude Pro/Max login while Ultron retains the agent loop.

pub mod admission;
pub mod catalog;
pub mod claude_code_lane;
pub mod fallback;
pub mod history;
pub mod inert_mcp;
pub mod limit;
pub mod process;
pub mod rewrite;
pub mod usage;

use crate::async_ext::{Either, Either3, select2, select3};
use ai_anthropic::provider::Run;
use ai_types::options::SimpleStreamOptions;
use ai_types::transcript::{current_tools, system_message_text, transform_messages};
use ai_types::types::{
    AssistantContent,
    AssistantMessage,
    AssistantMessageDiagnostic,
    AssistantMessageEvent,
    DiagnosticErrorInfo,
    EventSink,
    Message,
    Model,
    StopReason,
    TextContent,
    ThinkingContent,
    ToolCall,
    TranscriptContext,
};
use history::{BodyParams, CARRIER_KEY, Reasoning};
use process::{Delta, Finish, Handle, NativeResponse, Prepared};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;
use ultron_json::{JsonMap, JsonValue};

pub use catalog::{API, PROVIDER};

pub type Env = BTreeMap<String, String>;

pub const INSTALL_HINT: &str = concat!(
    "Claude Code is not installed (no `claude` on PATH or in the usual install directories). ",
    "Install it with `npm install -g @anthropic-ai/claude-code` or set ULTRON_CLAUDE_COMMAND ",
    "to the binary.",
);
pub const LOGGED_OUT_HINT: &str = concat!(
    "Claude Code is installed but has no usable login in the environment Ultron runs it in. ",
    "Run `claude auth login` as the user Ultron runs as, set CLAUDE_CODE_OAUTH_TOKEN ",
    "(from `claude setup-token`) in Ultron's environment, or point CLAUDE_CONFIG_DIR at a ",
    "logged-in config directory, then try again.",
);
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(600);
pub const TIMEOUT_ENV: &str = "ULTRON_CLAUDE_TIMEOUT_MS";
pub const USAGE_DIAGNOSTIC: &str = "claude_subscription_usage";
pub const ERROR_DIAGNOSTIC: &str = "claude_subscription_error";

/// Error produced by a `claude-subscription` call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClaudeError {
    Invalid(String),
    Missing(String),
    LoggedOut(String),
    Api {
        message: String,
        status: Option<u16>,
    },
    UsageLimit {
        message: String,
        resets_at: Option<i64>,
    },
    Failed(String),
    Cancelled,
    Timeout,
}

impl ClaudeError {
    pub fn status(&self) -> Option<u16> {
        match self {
            ClaudeError::Missing(_) => Some(503),
            ClaudeError::LoggedOut(_) => Some(401),
            ClaudeError::Api { status, .. } => *status,
            ClaudeError::UsageLimit { .. } => Some(429),
            _ => None,
        }
    }
}

impl std::fmt::Display for ClaudeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClaudeError::Invalid(msg)
            | ClaudeError::Missing(msg)
            | ClaudeError::LoggedOut(msg)
            | ClaudeError::Failed(msg) => f.write_str(msg),
            ClaudeError::Api { message, .. } | ClaudeError::UsageLimit { message, .. } => {
                f.write_str(message)
            }
            ClaudeError::Cancelled => f.write_str("Claude request cancelled"),
            ClaudeError::Timeout => f.write_str("Claude request timed out"),
        }
    }
}

/// Configuration for running a `claude-subscription` call.
#[derive(Clone, Debug)]
pub struct Config {
    pub command: Option<Vec<String>>,
    pub env: Option<Env>,
    pub inert_mcp: Option<Vec<String>>,
    pub timeout: Duration,
    pub idle: Duration,
    pub telemetry: Option<bool>,
    pub temp_root: Option<PathBuf>,
    pub upstream: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            command: None,
            env: None,
            inert_mcp: None,
            timeout: DEFAULT_TIMEOUT,
            idle: admission::UPSTREAM_IDLE,
            telemetry: None,
            temp_root: None,
            upstream: catalog::UPSTREAM.into(),
        }
    }
}

/// Returns the allowed upstream URL for `model`: Anthropic itself or a loopback HTTP fixture.
pub fn upstream_for(model: &Model) -> Result<String, ClaudeError> {
    let base = model.base_url.trim_end_matches('/');
    if base.is_empty() || base == catalog::UPSTREAM {
        return Ok(catalog::UPSTREAM.into());
    }
    let url = admission::check_upstream(base).map_err(ClaudeError::Invalid)?;
    if url.scheme() == "http" {
        return Ok(base.to_string());
    }
    Err(ClaudeError::Invalid(format!(
        concat!(
            "claude-subscription only sends the subscription's requests to {}; ",
            "models.json baseUrl {} is refused",
        ),
        catalog::UPSTREAM,
        base,
    )))
}

/// Converts an Ultron transcript request into native system prompt, frames, and extra body.
pub fn prepare(
    model: &Model,
    context: &TranscriptContext,
    options: &SimpleStreamOptions,
) -> Result<Prepared, ClaudeError> {
    let leading = context
        .messages
        .iter()
        .take_while(|msg| matches!(msg, Message::System(_)))
        .count();
    let system = ai_types::transcript::current_system_message(&context.messages[..leading])
        .map_or_else(String::new, |msg| system_message_text(&msg));
    let tools = current_tools(&context.messages);
    let reasoning = match options.reasoning.as_deref() {
        Some(level) => Reasoning {
            enabled: Some(true),
            effort: Some(level.to_string()),
        },
        None => Reasoning {
            enabled: Some(false),
            effort: None,
        },
    };

    let body = history::request_body(&BodyParams {
        model: &model.id,
        tools: &tools,
        max_tokens: options.base.max_tokens,
        reasoning: Some(reasoning),
        json_schema: None,
        stop_sequences: None,
    })?;

    let normalize = |id: &str, _: &AssistantMessage| -> String {
        id.chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                    ch
                } else {
                    '_'
                }
            })
            .take(64)
            .collect()
    };
    let transformed = transform_messages(
        &context.messages[leading..],
        model,
        Some(&normalize),
        jsrt::date::now_ms(),
    );
    let frames = history::prepare_history(&transformed, &body.names)?;

    Ok(Prepared {
        model: model.id.clone(),
        system,
        frames,
        body,
    })
}

/// Builds the default [`Config`] and child [`Env`] for a dispatched call.
pub fn config_for(
    model: &Model,
    options: &SimpleStreamOptions,
) -> Result<(Config, Env), ClaudeError> {
    let mut config = Config {
        upstream: upstream_for(model)?,
        ..Config::default()
    };
    let env = process::base_env(&config, options.base.env.as_ref());
    let timeout_ms = options.base.timeout_ms.or_else(|| {
        env.get(TIMEOUT_ENV)
            .and_then(|val| val.trim().parse::<u64>().ok())
            .filter(|ms| *ms > 0)
    });
    if let Some(ms) = timeout_ms {
        config.timeout = Duration::from_millis(ms);
    }
    Ok((config, env))
}

fn diagnostic(
    kind: &str,
    details: Option<JsonMap>,
    error: Option<String>,
) -> AssistantMessageDiagnostic {
    AssistantMessageDiagnostic {
        kind: kind.into(),
        timestamp: jsrt::date::now_ms(),
        error: error.map(|message| DiagnosticErrorInfo {
            name: None,
            message,
            stack: None,
            code: None,
        }),
        details,
    }
}

fn json_u64(value: Option<&JsonValue>) -> u64 {
    let Some(val) = value else { return 0 };
    val.as_u64()
        .unwrap_or_else(|| val.as_f64().map_or(0, |num| num.max(0.0) as u64))
}

struct SubscriptionStream {
    streamed: Vec<(Option<u64>, &'static str, usize)>,
}

fn block_to_content(block: &JsonValue, calls: &[process::NativeCall]) -> Option<AssistantContent> {
    let field_str = |key: &str| block.get(key).and_then(JsonValue::as_str);
    match field_str("type") {
        Some("text") => Some(AssistantContent::Text(TextContent {
            text: field_str("text").unwrap_or_default().to_string(),
            text_signature: None,
        })),
        Some("thinking") => Some(AssistantContent::Thinking(ThinkingContent {
            thinking: field_str("thinking").unwrap_or_default().to_string(),
            thinking_signature: field_str("signature").map(str::to_string),
            redacted: None,
        })),
        Some("redacted_thinking") => Some(AssistantContent::Thinking(ThinkingContent {
            thinking: String::new(),
            thinking_signature: field_str("data").map(str::to_string),
            redacted: Some(true),
        })),
        Some("tool_use") => build_final_tool_call(block, calls),
        _ => None,
    }
}

fn build_final_content(response: &NativeResponse) -> Vec<AssistantContent> {
    response
        .blocks
        .iter()
        .filter_map(|block| block_to_content(block, &response.calls))
        .collect()
}

fn build_final_tool_call(
    block: &JsonValue,
    calls: &[process::NativeCall],
) -> Option<AssistantContent> {
    let id = block
        .get("id")
        .and_then(JsonValue::as_str)
        .unwrap_or_default();
    if !calls.iter().any(|call| call.id == id) {
        return None;
    }
    let name = block
        .get("name")
        .and_then(JsonValue::as_str)
        .unwrap_or_default();
    let host = name.strip_prefix(history::PREFIX).unwrap_or(name);
    Some(AssistantContent::ToolCall(ToolCall {
        id: id.to_string(),
        name: host.to_string(),
        arguments: block
            .get("input")
            .cloned()
            .unwrap_or_else(|| JsonValue::Object(JsonMap::new())),
        thought_signature: None,
        namespace: None,
    }))
}

fn find_or_create_streamed(
    emitter: &mut Run<'_, '_, SubscriptionStream>,
    index: Option<u64>,
    kind: &'static str,
) -> usize {
    let existing = match index {
        Some(_) => emitter
            .state
            .streamed
            .iter()
            .find(|(idx, tag, _)| *idx == index && *tag == kind),
        None => emitter
            .state
            .streamed
            .last()
            .filter(|(idx, tag, _)| idx.is_none() && *tag == kind),
    };
    if let Some((_, _, slot)) = existing {
        return *slot;
    }

    let slot = emitter.output.content.len();
    if kind == "text" {
        emitter
            .output
            .content
            .push(AssistantContent::Text(TextContent {
                text: String::new(),
                text_signature: None,
            }));
        emitter.state.streamed.push((index, kind, slot));
        emitter.emit(|partial| AssistantMessageEvent::TextStart {
            content_index: slot,
            partial,
        });
    } else {
        emitter
            .output
            .content
            .push(AssistantContent::Thinking(ThinkingContent {
                thinking: String::new(),
                thinking_signature: None,
                redacted: None,
            }));
        emitter.state.streamed.push((index, kind, slot));
        emitter.emit(|partial| AssistantMessageEvent::ThinkingStart {
            content_index: slot,
            partial,
        });
    }
    slot
}

fn apply_delta(emitter: &mut Run<'_, '_, SubscriptionStream>, delta: Delta) {
    let (index, kind, text) = match delta {
        Delta::Text(idx, piece) => (idx, "text", piece),
        Delta::Thinking(idx, piece) => (idx, "thinking", piece),
    };
    let slot = find_or_create_streamed(emitter, index, kind);
    match &mut emitter.output.content[slot] {
        AssistantContent::Text(block) => block.text.push_str(&text),
        AssistantContent::Thinking(block) => block.thinking.push_str(&text),
        AssistantContent::ToolCall(_) => {}
    }
    if kind == "text" {
        emitter.emit(|partial| AssistantMessageEvent::TextDelta {
            content_index: slot,
            delta: text,
            partial,
        });
    } else {
        emitter.emit(|partial| AssistantMessageEvent::ThinkingDelta {
            content_index: slot,
            delta: text,
            partial,
        });
    }
}

fn emit_block_start(emitter: &mut Run<'_, '_, SubscriptionStream>, index: usize, is_text: bool) {
    if is_text {
        emitter.emit(|partial| AssistantMessageEvent::TextStart {
            content_index: index,
            partial,
        });
    } else {
        emitter.emit(|partial| AssistantMessageEvent::ThinkingStart {
            content_index: index,
            partial,
        });
    }
}

fn emit_block_delta(
    emitter: &mut Run<'_, '_, SubscriptionStream>,
    index: usize,
    delta: String,
    is_text: bool,
) {
    if is_text {
        emitter.emit(|partial| AssistantMessageEvent::TextDelta {
            content_index: index,
            delta,
            partial,
        });
    } else {
        emitter.emit(|partial| AssistantMessageEvent::ThinkingDelta {
            content_index: index,
            delta,
            partial,
        });
    }
}

fn emit_final_streamed(
    emitter: &mut Run<'_, '_, SubscriptionStream>,
    index: usize,
    content: String,
    before: Option<String>,
    is_text: bool,
) {
    match before {
        Some(prefix) if content.starts_with(&prefix) => {
            let rest = content[prefix.len()..].to_string();
            if !rest.is_empty() {
                emit_block_delta(emitter, index, rest, is_text);
            }
        }
        _ => {
            emit_block_start(emitter, index, is_text);
            emit_block_delta(emitter, index, content.clone(), is_text);
        }
    }

    if is_text {
        emitter.emit(|partial| AssistantMessageEvent::TextEnd {
            content_index: index,
            content,
            partial,
        });
    } else {
        emitter.emit(|partial| AssistantMessageEvent::ThinkingEnd {
            content_index: index,
            content,
            partial,
        });
    }
}

fn finish_streamed_blocks(
    emitter: &mut Run<'_, '_, SubscriptionStream>,
    response: &NativeResponse,
) {
    let streamed: Vec<(usize, String)> = emitter
        .output
        .content
        .iter()
        .enumerate()
        .map(|(idx, block)| match block {
            AssistantContent::Text(part) => (idx, part.text.clone()),
            AssistantContent::Thinking(part) => (idx, part.thinking.clone()),
            AssistantContent::ToolCall(_) => (idx, String::new()),
        })
        .collect();

    emitter.output.content = build_final_content(response);
    for index in 0..emitter.output.content.len() {
        let before = streamed
            .iter()
            .find(|(idx, _)| *idx == index)
            .map(|(_, text)| text.clone());
        match emitter.output.content[index].clone() {
            AssistantContent::Text(part) => {
                emit_final_streamed(emitter, index, part.text, before, true);
            }
            AssistantContent::Thinking(part) => {
                emit_final_streamed(emitter, index, part.thinking, before, false);
            }
            AssistantContent::ToolCall(call) => {
                emitter.emit(|partial| AssistantMessageEvent::ToolCallStart {
                    content_index: index,
                    partial,
                });
                emitter.emit(|partial| AssistantMessageEvent::ToolCallEnd {
                    content_index: index,
                    tool_call: call,
                    partial,
                });
            }
        }
    }
}

fn complete(output: &mut AssistantMessage, response: &NativeResponse) {
    let usage = &response.usage;
    output.usage.input = json_u64(usage.get("input_tokens"));
    output.usage.output = json_u64(usage.get("output_tokens"));
    output.usage.cache_read = json_u64(usage.get("cache_read_input_tokens"));
    output.usage.cache_write = json_u64(usage.get("cache_creation_input_tokens"));
    output.usage.cache_write_1h = usage
        .get("cache_creation")
        .and_then(|val| val.get("ephemeral_1h_input_tokens"))
        .and_then(JsonValue::as_u64);
    output.usage.reasoning = usage
        .get("output_tokens_details")
        .and_then(|val| val.get("thinking_tokens"))
        .and_then(JsonValue::as_u64);
    output.usage.total_tokens = output.usage.input
        + output.usage.output
        + output.usage.cache_read
        + output.usage.cache_write;

    let last_assistant = response.assistants.last();
    output.response_id = last_assistant
        .and_then(|item| item.get("id"))
        .and_then(JsonValue::as_str)
        .map(str::to_string);
    output.response_model = last_assistant
        .and_then(|item| item.get("model"))
        .and_then(JsonValue::as_str)
        .map(str::to_string);
    output.raw_stop_reason = last_assistant
        .and_then(|item| item.get("stop_reason"))
        .and_then(JsonValue::as_str)
        .map(str::to_string);

    output.stop_reason = match response.finish {
        Finish::ToolCalls => StopReason::ToolUse,
        Finish::Length => StopReason::Length,
        Finish::Stop => StopReason::Stop,
        Finish::ContentFilter => StopReason::Error,
    };
    if response.finish == Finish::ContentFilter {
        output.error_message = Some(
            response
                .refusal
                .clone()
                .unwrap_or_else(|| ai_anthropic::anthropic::REFUSAL_TEXT.into()),
        );
    }

    let carrier_val = history::carrier(response.assistants.clone(), history::projection(output));
    let mut meta = JsonMap::new();
    meta.insert(CARRIER_KEY.to_string(), carrier_val);
    output.provider_metadata = Some(meta);

    let mut details = JsonMap::new();
    details.insert("native_usage".into(), usage.clone());
    details.insert("native_cost".into(), response.cost.clone());
    details.insert("native_admission".into(), response.admission.clone());
    let mut diagnostics = vec![diagnostic(USAGE_DIAGNOSTIC, Some(details), None)];
    for warning in &response.warnings {
        diagnostics.push(diagnostic(
            "claude_subscription_warning",
            None,
            Some(warning.clone()),
        ));
    }
    output.diagnostics = Some(diagnostics);
}

/// Runs one `claude-subscription` model call as an assistant-message stream.
pub async fn stream_simple(
    model: &Model,
    context: &TranscriptContext,
    options: &SimpleStreamOptions,
    sink: &mut EventSink<'_>,
) -> AssistantMessage {
    let prepared = prepare(model, context, options);
    let setup = config_for(model, options);
    run_with(model, prepared, setup, options, sink).await
}

/// Runs [`stream_simple`] with an explicit [`Config`].
pub async fn stream_with(
    model: &Model,
    context: &TranscriptContext,
    options: &SimpleStreamOptions,
    config: Config,
    sink: &mut EventSink<'_>,
) -> AssistantMessage {
    let prepared = prepare(model, context, options);
    let env = process::base_env(&config, options.base.env.as_ref());
    run_with(model, prepared, Ok((config, env)), options, sink).await
}

async fn drain_deltas(
    emitter: &mut Run<'_, '_, SubscriptionStream>,
    received: &ultron_async::channel::Receiver<Delta>,
) {
    while let Some(delta) = received.recv().await {
        apply_delta(emitter, delta);
    }
}

fn unwrap_worker_outcome(
    outcome: Option<Result<NativeResponse, ClaudeError>>,
) -> Result<NativeResponse, ClaudeError> {
    outcome.unwrap_or_else(|| Err(ClaudeError::Failed("Native response missing".into())))
}

async fn pump_cancelling_events(
    emitter: &mut Run<'_, '_, SubscriptionStream>,
    received: &ultron_async::channel::Receiver<Delta>,
    finished: &mut ultron_async::channel::OneshotReceiver<Result<NativeResponse, ClaudeError>>,
) -> Result<NativeResponse, ClaudeError> {
    loop {
        match select2(received.recv(), &mut *finished).await {
            Either::First(Some(delta)) => apply_delta(emitter, delta),
            Either::First(None) => return unwrap_worker_outcome(finished.await),
            Either::Second(outcome) => {
                drain_deltas(emitter, received).await;
                return unwrap_worker_outcome(outcome);
            }
        }
    }
}

async fn pump_native_events(
    emitter: &mut Run<'_, '_, SubscriptionStream>,
    received: &ultron_async::channel::Receiver<Delta>,
    finished: &mut ultron_async::channel::OneshotReceiver<Result<NativeResponse, ClaudeError>>,
    handle: &Handle,
    signal: Option<&ai_types::http::AbortSignal>,
) -> Result<NativeResponse, ClaudeError> {
    loop {
        match select3(
            received.recv(),
            &mut *finished,
            ai_types::http::cancelled(signal),
        )
        .await
        {
            Either3::First(Some(delta)) => apply_delta(emitter, delta),
            Either3::First(None) => return unwrap_worker_outcome(finished.await),
            Either3::Second(outcome) => {
                drain_deltas(emitter, received).await;
                return unwrap_worker_outcome(outcome);
            }
            Either3::Third(()) => {
                handle.cancel();
                return pump_cancelling_events(emitter, received, finished).await;
            }
        }
    }
}

async fn execute_native_call(
    emitter: &mut Run<'_, '_, SubscriptionStream>,
    prepared: Prepared,
    config: Config,
    env: Env,
    signal: Option<&ai_types::http::AbortSignal>,
) -> (
    Result<NativeResponse, ClaudeError>,
    Option<usage::ClaudeRateLimits>,
) {
    let handle = Handle::new();
    let (deltas, received) = ultron_async::unbounded_channel::<Delta>();
    let (done, mut finished) = ultron_async::oneshot_channel();
    let worker = handle.clone();

    std::thread::spawn(move || {
        let outcome = {
            let mut forward = |delta: Delta| {
                let _ = deltas.send(delta);
            };
            process::run(&config, env, &prepared, &worker, &mut forward)
        };
        drop(deltas);
        let _ = done.send(outcome);
    });

    let result = pump_native_events(emitter, &received, &mut finished, &handle, signal).await;
    let rate_limits = handle
        .rate_limit_event()
        .as_ref()
        .and_then(usage::rate_limits_from_event);
    (result, rate_limits)
}

fn finish_run_ok(
    emitter: &mut Run<'_, '_, SubscriptionStream>,
    response: NativeResponse,
    usage_diag: Option<AssistantMessageDiagnostic>,
) {
    finish_streamed_blocks(emitter, &response);
    complete(&mut emitter.output, &response);
    if let Some(diag) = usage_diag {
        emitter.output.diagnostics.get_or_insert_with(Vec::new).push(diag);
    }
    if emitter.output.stop_reason == StopReason::Error {
        let reason = StopReason::Error;
        emitter.emit(|error| AssistantMessageEvent::Error { reason, error });
    } else {
        let reason = emitter.output.stop_reason;
        emitter.emit(|message| AssistantMessageEvent::Done { reason, message });
    }
}

fn finish_run_err(
    emitter: &mut Run<'_, '_, SubscriptionStream>,
    model: &Model,
    error: ClaudeError,
    signal: Option<&ai_types::http::AbortSignal>,
    usage_diag: Option<AssistantMessageDiagnostic>,
) {
    let aborted = error == ClaudeError::Cancelled
        && signal.is_some_and(ai_types::http::AbortSignal::aborted);
    let mut message = error.to_string();
    if message
        .to_ascii_lowercase()
        .contains("does not support this model")
        && let Some(hint) = catalog::version_hint(&model.id)
    {
        message.push_str(&format!(" ({hint})"));
    }

    let output = &mut emitter.output;
    output.stop_reason = if aborted {
        StopReason::Aborted
    } else {
        StopReason::Error
    };
    output.error_message = Some(message.clone());

    let mut details = JsonMap::new();
    details.insert(
        "status".into(),
        error
            .status()
            .map_or(JsonValue::Null, |code| JsonValue::from(u64::from(code))),
    );
    if let ClaudeError::UsageLimit { resets_at, .. } = &error {
        details.insert("usage_limit".into(), JsonValue::Bool(true));
        details.insert(
            "resets_at".into(),
            resets_at.map_or(JsonValue::Null, JsonValue::from),
        );
    }

    let mut diagnostics = vec![diagnostic(
        ERROR_DIAGNOSTIC,
        Some(details),
        Some(message.clone()),
    )];
    diagnostics.extend(usage_diag);
    if error.status() == Some(429) {
        diagnostics.push(diagnostic(
            crate::claude_code_cli::USAGE_LIMIT_DIAGNOSTIC,
            None,
            Some(message),
        ));
    }
    output.diagnostics = Some(diagnostics);

    let reason = output.stop_reason;
    emitter.emit(|error_msg| AssistantMessageEvent::Error {
        reason,
        error: error_msg,
    });
}

async fn run_with(
    model: &Model,
    prepared: Result<Prepared, ClaudeError>,
    setup: Result<(Config, Env), ClaudeError>,
    options: &SimpleStreamOptions,
    sink: &mut EventSink<'_>,
) -> AssistantMessage {
    let mut output = AssistantMessage::pending(model, jsrt::date::now_ms());
    output.stop_reason = StopReason::Stop;
    let mut emitter = Run::new(output, sink, SubscriptionStream { streamed: Vec::new() });
    emitter.start();

    let signal = options.base.signal.clone();
    let (result, rate_limits) = match (prepared, setup) {
        (Err(error), _) | (_, Err(error)) => (Err(error), None),
        (Ok(_), Ok(_))
            if signal
                .as_ref()
                .is_some_and(ai_types::http::AbortSignal::aborted) =>
        {
            (Err(ClaudeError::Cancelled), None)
        }
        (Ok(prepared), Ok((config, env))) => {
            execute_native_call(&mut emitter, prepared, config, env, signal.as_ref()).await
        }
    };

    let usage_diag = rate_limits.map(|limits| usage::usage_diagnostic(&limits, jsrt::date::now_ms()));
    match result {
        Ok(response) => finish_run_ok(&mut emitter, response, usage_diag),
        Err(error) => finish_run_err(&mut emitter, model, error, signal.as_ref(), usage_diag),
    }
    emitter.output.clone()
}
