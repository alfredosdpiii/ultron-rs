//! Shared streaming provider skeleton for Google, Vertex, Antigravity, Mistral, and AWS
//! Bedrock providers: [`Run`], chunked body reading against an [`AbortSignal`], retry
//! delegation, async select helpers, and common JSON/model helpers.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use ai_types::http::{AbortSignal, Body, Read, is_aborted, read_chunk, retry_loop};
use ai_types::types::{
    AssistantMessage, AssistantMessageEvent, EventSink, Model, ModelCost, StopReason,
};
use ultron_json::{JsonMap, JsonValue};

pub use ai_types::http::{OPERATION_ABORTED, OPERATION_TIMED_OUT, UNKNOWN_ERROR};
pub use ai_types::http::{ProviderError, REQUEST_ABORTED, REQUEST_WAS_ABORTED};

pub const ANTIGRAVITY_PROVIDER: &str = "antigravity-cli";
pub const ANTIGRAVITY_API: &str = "antigravity-cli";
const MAX_ANTIGRAVITY_ID_LEN: usize = 64;
const ANTIGRAVITY_DEFAULT_CONTEXT_WINDOW: u64 = 200_000;
const ANTIGRAVITY_NEON_CONTEXT_WINDOW: u64 = 512_000;
const ANTIGRAVITY_MAX_TOKENS: u64 = 32_000;

/// Checks whether `id` matches the shape printed by `agy models`.
pub fn antigravity_valid_id(id: &str) -> bool {
    id.len() <= MAX_ANTIGRAVITY_ID_LEN
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'))
}

/// Construct a dynamic Antigravity CLI [`Model`] descriptor from its model id.
pub fn antigravity_model(id: &str) -> Option<Model> {
    if !antigravity_valid_id(id) {
        return None;
    }

    let context_window = if id.starts_with("gemini-4-neon") {
        ANTIGRAVITY_NEON_CONTEXT_WINDOW
    } else {
        ANTIGRAVITY_DEFAULT_CONTEXT_WINDOW
    };

    Some(Model {
        id: id.to_string(),
        name: format!("{id} (Antigravity CLI)"),
        api: ANTIGRAVITY_API.to_string(),
        provider: ANTIGRAVITY_PROVIDER.to_string(),
        base_url: "antigravity-cli://agy".to_string(),
        reasoning: true,
        thinking_level_map: None,
        input: vec!["text".to_string(), "image".to_string()],
        input_limits: None,
        cost: ModelCost::default(),
        prompt_cache: None,
        context_window,
        max_tokens: ANTIGRAVITY_MAX_TOKENS,
        sampling_params: None,
        headers: None,
        compat: None,
        request: None,
        extra: JsonMap::new(),
    })
}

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

/// Insert every `(key, value)` entry of `source` into `target`, preserving insertion order.
pub fn extend_json_map(target: &mut JsonMap, source: &JsonMap) {
    for (key, value) in source {
        target.insert(key.clone(), value.clone());
    }
}

/// Outcome of racing two futures in poll order.
pub enum Select2Outcome<A, B> {
    First(A),
    Second(B),
}

struct Select2<A, B> {
    first: Pin<Box<A>>,
    second: Pin<Box<B>>,
}

impl<A: Future, B: Future> Future for Select2<A, B> {
    type Output = Select2Outcome<A::Output, B::Output>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        if let Poll::Ready(value) = this.first.as_mut().poll(context) {
            return Poll::Ready(Select2Outcome::First(value));
        }
        if let Poll::Ready(value) = this.second.as_mut().poll(context) {
            return Poll::Ready(Select2Outcome::Second(value));
        }
        Poll::Pending
    }
}

/// Race two futures, resolving with the first one to complete.
pub fn select_two<A: Future, B: Future>(
    first: A,
    second: B,
) -> impl Future<Output = Select2Outcome<A::Output, B::Output>> {
    Select2 {
        first: Box::pin(first),
        second: Box::pin(second),
    }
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

/// Construct a [`JsonValue::Object`] from key/value pairs in insertion order.
pub fn json_object<const N: usize>(entries: [(&str, JsonValue); N]) -> JsonValue {
    let mut map = JsonMap::new();
    for (key, value) in entries {
        map.insert(key.to_string(), value);
    }
    JsonValue::Object(map)
}
