//! Shared streaming provider skeleton for OpenAI-family providers: the message being streamed
//! and its events ([`Run`]), stream finalization, stop-reason checks, chunked body reading
//! against an [`AbortSignal`], retry delegation, async select helpers, and common JSON/header
//! helpers.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use ai_types::http::{
    AbortSignal, Body, HeaderBuilder, HttpRequest, Read, is_aborted, read_chunk, retry_loop,
};
use ai_types::options::{
    SimpleStreamOptions, StreamOptions, build_base_options, pi_user_agent, require_api_key,
    simple_reasoning_effort,
};
use ai_types::types::{
    AssistantMessage, AssistantMessageEvent, EventSink, Message, Model, StopReason,
    TranscriptContext, UserContent, UserMessageContent,
};
use ultron_json::{JsonMap, JsonValue, stringify_exact};

pub use ai_types::http::{
    OPERATION_ABORTED,
    OPERATION_TIMED_OUT,
    ProviderError,
    REQUEST_ABORTED,
    REQUEST_WAS_ABORTED,
    UNKNOWN_ERROR,
};

/// One assistant message being streamed: the message so far, where its events go, and the
/// provider's own state.
pub struct Run<'s, 'e, S> {
    pub output: AssistantMessage,
    sink: &'s mut EventSink<'e>,
    pub state: S,
}

impl<'s, 'e, S> Run<'s, 'e, S> {
    pub fn new(output: AssistantMessage, sink: &'s mut EventSink<'e>, state: S) -> Self {
        Run {
            output,
            sink,
            state,
        }
    }

    /// Send the event `event` builds from a snapshot of the message.
    pub fn emit(&mut self, event: impl FnOnce(AssistantMessage) -> AssistantMessageEvent) {
        let event = event(self.output.clone());
        (self.sink)(&event);
    }

    pub fn start(&mut self) {
        self.emit(|partial| AssistantMessageEvent::Start { partial });
    }

    /// End the stream with `done` on success, or an `error`/`aborted` event on failure.
    pub fn end(
        mut self,
        result: Result<(), String>,
        signal: Option<&AbortSignal>,
    ) -> AssistantMessage {
        match result {
            Ok(()) => {
                let reason = self.output.stop_reason;
                self.emit(|message| AssistantMessageEvent::Done { reason, message });
            }
            Err(error) => {
                self.output.stop_reason = if is_aborted(signal) {
                    StopReason::Aborted
                } else {
                    StopReason::Error
                };
                self.output.error_message = Some(error);
                let reason = self.output.stop_reason;
                self.emit(|error| AssistantMessageEvent::Error { reason, error });
            }
        }
        self.output
    }

    /// Check the stream state after the last event: an abort, a missing stop reason, or an
    /// error stop reason fails the stream.
    pub fn stopped(&self, signal: Option<&AbortSignal>, pending: &str) -> Result<(), String> {
        if is_aborted(signal) {
            return Err(REQUEST_WAS_ABORTED.into());
        }
        match self.output.stop_reason {
            StopReason::Pending => Err(pending.into()),
            StopReason::Aborted | StopReason::Error => Err(self
                .output
                .error_message
                .clone()
                .filter(|msg| !msg.is_empty())
                .unwrap_or_else(|| UNKNOWN_ERROR.into())),
            _ => Ok(()),
        }
    }
}

/// The next chunk of `body`, or `None` at EOF. An abort before or during the read fails with
/// [`ProviderError::aborted`].
pub async fn next_chunk<E: ProviderError>(
    body: &mut dyn Body,
    signal: Option<&AbortSignal>,
) -> Result<Option<Vec<u8>>, E> {
    if is_aborted(signal) {
        return Err(E::aborted());
    }
    match read_chunk(body, signal).await {
        Read::Chunk(bytes) => Ok(Some(bytes)),
        Read::End => Ok(None),
        Read::Aborted => Err(E::aborted()),
        Read::Failed(error) => Err(E::plain(error)),
    }
}

/// Retry loop delegating to [`ai_types::http::retry_loop`].
pub async fn retry<T, E, Fut>(
    signal: Option<&AbortSignal>,
    aborted: fn() -> E,
    send: impl FnMut(u32) -> Fut,
    classify: impl FnMut(E, u32) -> Result<f64, E>,
) -> Result<T, E>
where
    Fut: Future<Output = Result<T, E>>,
{
    retry_loop(signal, aborted, send, classify).await
}

/// Read a boolean compat flag on `model`, falling back to `default`.
pub fn compat_flag(model: &Model, key: &str, default: bool) -> bool {
    model.compat_bool(key).unwrap_or(default)
}

/// Whether `model` targets OpenRouter by provider name or base URL.
pub fn is_openrouter(model: &Model) -> bool {
    model.provider == "openrouter" || model.base_url.contains("openrouter.ai")
}

/// Require an API key and build the base options and clamped reasoning effort for
/// `stream_simple`.
pub fn prepare_simple_options(
    model: &Model,
    context: &TranscriptContext,
    options: &SimpleStreamOptions,
) -> Result<(StreamOptions, Option<String>), String> {
    require_api_key(model, &options.base)?;
    Ok((
        build_base_options(model, context, options),
        simple_reasoning_effort(model, options),
    ))
}

fn has_vision_input(messages: &[Message]) -> bool {
    messages.iter().any(|message| match message {
        Message::User(user) => matches!(
            &user.content,
            UserMessageContent::Blocks(blocks)
                if blocks.iter().any(|block| matches!(block, UserContent::Image(_)))
        ),
        Message::ToolResult(result) => result
            .content
            .iter()
            .any(|block| matches!(block, UserContent::Image(_))),
        _ => false,
    })
}

fn copilot_headers(messages: &[Message]) -> Vec<(String, String)> {
    let initiator = match messages.last() {
        Some(last) if !matches!(last, Message::User(_)) => "agent",
        _ => "user",
    };
    let mut headers = vec![
        ("X-Initiator".to_string(), initiator.to_string()),
        ("Openai-Intent".into(), "conversation-edits".into()),
    ];
    if has_vision_input(messages) {
        headers.push(("Copilot-Vision-Request".into(), "true".into()));
    }
    headers
}

fn apply_session_affinity_headers(
    headers: &mut HeaderBuilder,
    session_id: Option<&str>,
    session_affinity_format: Option<&str>,
    include_session_affinity_header: bool,
) {
    let (Some(session_id), Some(format)) = (session_id, session_affinity_format) else {
        return;
    };
    if format == "openrouter" {
        headers.set("x-session-id", session_id);
        return;
    }
    if format == "openai" {
        headers.set("session_id", session_id);
    }
    headers.set("x-client-request-id", session_id);
    if include_session_affinity_header {
        headers.set("x-session-affinity", session_id);
    }
}

/// Shared OpenAI-compatible HTTP headers: bearer auth, SDK identity, Copilot, session
/// affinity, and caller overrides.
pub fn openai_client_headers(
    model: &Model,
    context: &TranscriptContext,
    options: &StreamOptions,
    api_key: &str,
    session_id: Option<&str>,
    session_affinity_format: Option<&str>,
    include_session_affinity_header: bool,
) -> HeaderBuilder {
    let mut headers = HeaderBuilder::default();
    headers
        .set("Accept", "application/json")
        .set("Authorization", format!("Bearer {api_key}"))
        .set("User-Agent", pi_user_agent())
        .openai_sdk_identity()
        .extend_set(model.headers.iter().flatten());

    if model.provider == "github-copilot" {
        for (name, value) in copilot_headers(&context.messages) {
            headers.set(&name, value);
        }
    }

    apply_session_affinity_headers(
        &mut headers,
        session_id,
        session_affinity_format,
        include_session_affinity_header,
    );
    headers.extend(options.headers.iter().flatten());
    headers.set("Content-Type", "application/json");
    headers
}

/// Run the optional `on_payload` hook and serialize a JSON POST request.
pub fn build_json_post_request(
    url: String,
    headers: HeaderBuilder,
    params: JsonMap,
    model: &Model,
    base: &StreamOptions,
) -> HttpRequest {
    let mut payload = JsonValue::Object(params);
    if let Some(next) = base
        .on_payload
        .as_ref()
        .and_then(|hook| hook(&payload, model))
    {
        payload = next;
    }
    HttpRequest {
        method: "POST".into(),
        url,
        headers: headers.build(),
        body: stringify_exact(&payload),
    }
}

/// Insert every `(key, value)` entry of `source` into `target`, preserving insertion order.
pub fn extend_json_map(target: &mut JsonMap, source: &JsonMap) {
    for (key, value) in source {
        target.insert(key.clone(), value.clone());
    }
}

/// Resolve an RFC 6901 JSON Pointer (`"/a/b/0"`) against a [`JsonValue`].
pub fn json_pointer<'a>(value: &'a JsonValue, pointer: &str) -> Option<&'a JsonValue> {
    if pointer.is_empty() {
        return Some(value);
    }
    let rest = pointer.strip_prefix('/')?;
    let mut current = value;
    for raw_token in rest.split('/') {
        let token = raw_token.replace("~1", "/").replace("~0", "~");
        current = match current {
            JsonValue::Object(map) => map.get(&token)?,
            JsonValue::Array(items) => {
                let index: usize = token.parse().ok()?;
                items.get(index)?
            }
            _ => return None,
        };
    }
    Some(current)
}

/// Outcome of racing three futures in poll order.
pub enum Select3Outcome<A, B, C> {
    First(A),
    Second(B),
    Third(C),
}

struct Select3<A, B, C> {
    first: Pin<Box<A>>,
    second: Pin<Box<B>>,
    third: Pin<Box<C>>,
}

impl<A: Future, B: Future, C: Future> Future for Select3<A, B, C> {
    type Output = Select3Outcome<A::Output, B::Output, C::Output>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        if let Poll::Ready(value) = this.first.as_mut().poll(context) {
            return Poll::Ready(Select3Outcome::First(value));
        }
        if let Poll::Ready(value) = this.second.as_mut().poll(context) {
            return Poll::Ready(Select3Outcome::Second(value));
        }
        if let Poll::Ready(value) = this.third.as_mut().poll(context) {
            return Poll::Ready(Select3Outcome::Third(value));
        }
        Poll::Pending
    }
}

/// Race three futures, resolving with the first one to complete.
pub fn select_three<A: Future, B: Future, C: Future>(
    first: A,
    second: B,
    third: C,
) -> impl Future<Output = Select3Outcome<A::Output, B::Output, C::Output>> {
    Select3 {
        first: Box::pin(first),
        second: Box::pin(second),
        third: Box::pin(third),
    }
}
