//! HTTP transport seam, cancellation, SDK-shaped API errors and the provider retry policy
//! (`utils/provider-retry.ts`, `utils/error-body.ts`, and the error construction of the pinned
//! OpenAI/Anthropic SDKs), backed by `ultron_http` + `tls_crypto_shim` + `ultron_async`.

use crate::jsutil::Utf8Stream;
use crate::net::{ClientConfig, ProxyEnv};
use crate::types::OrderedMap;
use jsrt::json_parse::parse_json;
use std::collections::BTreeMap;
use std::future::Future;
use std::io::{self, Read as IoRead, Write as IoWrite};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tls_crypto_shim::{TlsContext, TlsMode, TlsStream, min_version};
use ultron_http::codec::{self, ResponseParser};
use ultron_http::types::{Method, Request};
use ultron_http::url::Url;
use ultron_json::JsonValue;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Lower-cased header names, as `fetch` `Headers` presents them.
pub type HeaderMap = BTreeMap<String, String>;

/// What `new WebSocket(...)` throws where the runtime has none.
pub const NO_WEBSOCKET: &str = "WebSocket transport is not available in this runtime";

/// What an open WebSocket delivers (`message`, `close` and `error` events).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WsEvent {
    Text(String),
    Binary(Vec<u8>),
    Closed {
        code: u16,
        reason: String,
        was_clean: bool,
    },
    Error(String),
}

pub trait WebSocketConnection: Send {
    fn send_text<'a>(&'a mut self, text: &'a str) -> BoxFuture<'a, ()>;
    fn next_event(&mut self) -> BoxFuture<'_, WsEvent>;
    fn close<'a>(&'a mut self, code: u16, reason: &'a str) -> BoxFuture<'a, ()>;
    fn is_open(&mut self) -> BoxFuture<'_, bool>;
}

/// The fetch `AbortError` a body read rejects with once the request is aborted.
pub const OPERATION_ABORTED: &str = "This operation was aborted";
/// What the providers throw when the signal fired before or after the stream.
pub const REQUEST_WAS_ABORTED: &str = "Request was aborted";
/// The retry helpers' abort (`retryProviderRequest`, Google and Bedrock SDK retries).
pub const REQUEST_ABORTED: &str = "Request aborted";
pub const UNKNOWN_ERROR: &str = "An unknown error occurred";
/// `AbortSignal.timeout`'s reason when a request outlives its limit.
pub const OPERATION_TIMED_OUT: &str = "The operation was aborted due to timeout";

/// A provider's failure type, as the shared readers build one.
pub trait ProviderError: Sized {
    fn plain(message: String) -> Self;

    fn aborted() -> Self {
        Self::plain(OPERATION_ABORTED.into())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: HeaderMap,
    pub body: String,
}

/// The bytes `request` puts on the wire.
pub fn wire_body(request: &HttpRequest) -> Vec<u8> {
    request.body.as_bytes().to_vec()
}

/// The body of a request received with `content_encoding`.
pub fn decode_wire_body(content_encoding: Option<&str>, bytes: &[u8]) -> Result<Vec<u8>, String> {
    if content_encoding.is_some_and(|enc| enc.trim().eq_ignore_ascii_case("zstd")) {
        return Err("zstd content-encoding is not supported without external crates".into());
    }
    Ok(bytes.to_vec())
}

/// A response body read chunk by chunk; `Ok(None)` is the end.
pub trait Body: Send {
    fn next_chunk(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, String>>;
}

pub struct HttpResponse {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Box<dyn Body>,
}

impl HttpResponse {
    pub async fn read_text(&mut self) -> String {
        let mut decoder = Utf8Stream::default();
        let mut text = String::new();
        while let Ok(Some(chunk)) = self.body.next_chunk().await {
            text.push_str(&decoder.push(&chunk));
        }
        text.push_str(&decoder.finish());
        text
    }
}

/// Sends one request. `Err` is a connection failure (no response).
pub trait Transport: Send + Sync {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, String>>;

    /// This transport presenting a TLS client certificate (mTLS). A transport that cannot fails.
    fn with_client_identity(&self, cert: &[u8], key: &[u8]) -> Result<Arc<dyn Transport>, String> {
        let _ = (cert, key);
        Err("this HTTP transport cannot present a TLS client certificate".into())
    }

    /// A copy of this transport that owns its connections, for work on another thread/runtime.
    fn detached(&self) -> Option<Arc<dyn Transport>> {
        None
    }

    /// This transport speaking HTTP/1.1 only.
    fn http1_only(&self) -> Option<Arc<dyn Transport>> {
        None
    }

    /// Whether [`Transport::websocket`] opens sockets.
    fn websocket_available(&self) -> bool {
        false
    }

    /// `new WebSocket(url, { headers })`, resolved once it is open.
    fn websocket(
        &self,
        url: String,
        headers: HeaderMap,
    ) -> BoxFuture<'_, Result<Box<dyn WebSocketConnection>, String>> {
        let _ = (url, headers);
        Box::pin(async { Err(NO_WEBSOCKET.to_string()) })
    }
}

/// Request cancellation shared between the caller and the provider (`AbortSignal`).
#[derive(Clone, Debug, Default)]
pub struct AbortSignal(Arc<SignalState>);

#[derive(Debug, Default)]
struct SignalState {
    aborted: AtomicBool,
    waiters: Mutex<Vec<Waker>>,
}

impl AbortSignal {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn abort(&self) {
        self.0.aborted.store(true, Ordering::SeqCst);
        let waiters = {
            let mut guard = self.0.waiters.lock().expect("abort waiters lock");
            std::mem::take(&mut *guard)
        };
        for waker in waiters {
            waker.wake();
        }
    }

    pub fn aborted(&self) -> bool {
        self.0.aborted.load(Ordering::SeqCst)
    }

    pub fn cancelled(&self) -> Cancelled {
        Cancelled {
            state: Arc::clone(&self.0),
        }
    }
}

/// Future resolved when an [`AbortSignal`] fires.
pub struct Cancelled {
    state: Arc<SignalState>,
}

impl Future for Cancelled {
    type Output = ();

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<()> {
        if self.state.aborted.load(Ordering::SeqCst) {
            return Poll::Ready(());
        }
        let mut waiters = self.state.waiters.lock().expect("abort waiters lock");
        if self.state.aborted.load(Ordering::SeqCst) {
            return Poll::Ready(());
        }
        waiters.push(context.waker().clone());
        Poll::Pending
    }
}

pub fn is_aborted(signal: Option<&AbortSignal>) -> bool {
    signal.is_some_and(AbortSignal::aborted)
}

/// Resolves when `signal` aborts; never without one.
pub async fn cancelled(signal: Option<&AbortSignal>) {
    match signal {
        Some(signal) => signal.cancelled().await,
        None => std::future::pending().await,
    }
}

enum Either<A, B> {
    First(A),
    Second(B),
}

struct Select2<A, B> {
    first: Pin<Box<A>>,
    second: Pin<Box<B>>,
}

impl<A: Future, B: Future> Future for Select2<A, B> {
    type Output = Either<A::Output, B::Output>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        if let Poll::Ready(val) = this.first.as_mut().poll(context) {
            return Poll::Ready(Either::First(val));
        }
        if let Poll::Ready(val) = this.second.as_mut().poll(context) {
            return Poll::Ready(Either::Second(val));
        }
        Poll::Pending
    }
}

fn select_two<A: Future, B: Future>(first: A, second: B) -> Select2<A, B> {
    Select2 {
        first: Box::pin(first),
        second: Box::pin(second),
    }
}

/// Which SDK's error construction to mirror.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sdk {
    Anthropic,
    OpenAi,
}

/// A failed provider request or stream, carrying what upstream's error objects carry.
#[derive(Clone, Debug, PartialEq)]
pub struct Failure {
    pub message: String,
    pub status: Option<u16>,
    pub headers: Option<Box<HeaderMap>>,
    /// The SDK error's `error` field (OpenAI: the body's `error` object; Anthropic: whole body).
    pub error: Option<Box<JsonValue>>,
    /// An SDK `APIError` (statusless only for connection failures); plain `Error`s are never
    /// retried.
    pub api: bool,
    /// Raw `error.metadata.raw` from an OpenAI error body.
    pub raw_metadata: Option<String>,
}

impl ProviderError for Failure {
    fn plain(message: String) -> Self {
        Failure::plain(message)
    }
}

impl Failure {
    pub fn plain(message: impl Into<String>) -> Self {
        Failure {
            message: message.into(),
            status: None,
            headers: None,
            error: None,
            api: false,
            raw_metadata: None,
        }
    }

    /// `APIError.makeMessage` and `APIError.generate` of both SDKs.
    pub fn api(
        sdk: Sdk,
        status: Option<u16>,
        headers: Option<HeaderMap>,
        body: Option<JsonValue>,
        text: Option<String>,
    ) -> Self {
        let error = match sdk {
            Sdk::Anthropic => body,
            Sdk::OpenAi => body.as_ref().and_then(|val| val.get("error").cloned()),
        };
        let msg = extract_api_message(error.as_ref(), text);
        let message = format_api_message(status, msg);
        let raw_metadata = error
            .as_ref()
            .and_then(|val| val.get("metadata"))
            .and_then(|meta| meta.get("raw"))
            .filter(|raw| jsrt::value::truthy(Some(raw)))
            .map(|raw| jsrt::value::string(Some(raw)));
        Failure {
            message,
            status,
            headers: headers.map(Box::new),
            error: error.map(Box::new),
            api: true,
            raw_metadata,
        }
    }

    fn connection() -> Self {
        Failure {
            api: true,
            ..Failure::plain("Connection error.")
        }
    }

    fn timed_out() -> Self {
        Failure {
            api: true,
            ..Failure::plain(REQUEST_TIMED_OUT)
        }
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.as_ref()?.get(name).map(String::as_str)
    }
}

pub const MAX_PROVIDER_ERROR_BODY_CHARS: usize = 4000;

/// `formatProviderError(normalizeProviderError(error), prefix)`.
pub fn format_provider_error(failure: &Failure, prefix: Option<&str>) -> String {
    let body = failure
        .error
        .as_ref()
        .filter(|err| err.as_object().is_some_and(|obj| !obj.is_empty()))
        .map(|err| jsrt::json::stringify(err))
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .map(|text| truncate_error_text(&text, MAX_PROVIDER_ERROR_BODY_CHARS));

    let carries_body = body
        .as_ref()
        .is_none_or(|snippet| failure.message.contains(snippet.as_str()));
    match (carries_body, failure.status, body) {
        (false, Some(status), Some(body)) => match prefix {
            Some(prefix) => format!("{prefix} ({status}): {body}"),
            None => format!("{status}: {body}"),
        },
        (_, status, _) => match (prefix, status) {
            (Some(prefix), Some(status)) => format!("{prefix} ({status}): {}", failure.message),
            _ => failure.message.clone(),
        },
    }
}

pub fn truncate_error_text(text: &str, max: usize) -> String {
    let len = jsrt::utf16::len(text);
    if len <= max {
        return text.to_string();
    }
    format!(
        "{}... [truncated {} chars]",
        jsrt::utf16::head(text, max),
        len - max
    )
}

#[derive(Clone, Copy, Debug, Default)]
pub struct RetryOptions {
    pub max_retries: Option<u32>,
    pub max_retry_delay_ms: Option<f64>,
    pub timeout_ms: Option<u64>,
}

pub const DEFAULT_MAX_RETRY_DELAY_MS: f64 = 60_000.0;

fn is_retryable_failure(failure: &Failure) -> bool {
    match failure.header("x-should-retry") {
        Some("true") => return true,
        Some("false") => return false,
        _ => {}
    }
    match failure.status {
        None => true,
        Some(status) => matches!(status, 408 | 409 | 429) || status >= 500,
    }
}

fn validate_delay(delay_ms: f64, max: Option<f64>, message: &str) -> Result<f64, Failure> {
    let cap = max.unwrap_or(DEFAULT_MAX_RETRY_DELAY_MS);
    if cap > 0.0 && delay_ms > cap {
        return Err(Failure::plain(format!(
            "Server requested {}s retry delay (max: {}s). {message}",
            (delay_ms / 1000.0).ceil(),
            (cap / 1000.0).ceil()
        )));
    }
    Ok(delay_ms)
}

/// `Date.parse(text) - Date.now()` for a `retry-after` HTTP date; `None` when it is not one.
pub fn until_http_date_ms(text: &str) -> Option<f64> {
    let date = parse_http_date(text)?;
    Some((date - jsrt::date::now_ms()) as f64)
}

/// `Date.parse` of the IMF-fixdate a `retry-after` header holds (`Sun, 06 Nov 1994 08:49:37 GMT`).
/// Only the literal `GMT` zone is read.
pub fn parse_http_date(text: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let parts: Vec<&str> = text.split_whitespace().collect();
    let [_, day, month, year, time, "GMT"] = parts[..] else {
        return None;
    };
    let month_idx = MONTHS
        .iter()
        .position(|name| name.eq_ignore_ascii_case(month))? as u32
        + 1;

    let hms: Vec<i64> = time
        .split(':')
        .map(|part| part.parse().ok())
        .collect::<Option<_>>()?;
    let [hour, minute, second] = hms[..] else {
        return None;
    };
    let days = jsrt::date::days_from_civil(year.parse().ok()?, month_idx, day.parse().ok()?);
    Some((days * 86_400 + hour * 3600 + minute * 60 + second) * 1000)
}

fn retry_delay_ms(failure: &Failure, retry_index: u32, max: Option<f64>) -> Result<f64, Failure> {
    if let Some(value) = failure
        .header("retry-after-ms")
        .filter(|raw| !raw.is_empty())
        .map(jsrt::number::parse_float)
        .filter(|val| !val.is_nan())
    {
        return validate_delay(value, max, &failure.message);
    }
    if let Some(retry_after) = failure.header("retry-after").filter(|raw| !raw.is_empty()) {
        let seconds = jsrt::number::parse_float(retry_after);
        let delay = if seconds.is_nan() {
            until_http_date_ms(retry_after).unwrap_or(0.0)
        } else {
            seconds * 1000.0
        };
        return validate_delay(delay, max, &failure.message);
    }
    let exponential = (0.5 * 2f64.powi(retry_index as i32)).min(8.0) * 1000.0;
    Ok(exponential * (1.0 - jitter() * 0.25))
}

fn jitter() -> f64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |dur| dur.subsec_nanos());
    f64::from(nanos % 1_000_000) / 1_000_000.0
}

fn delay_duration(ms: f64) -> Duration {
    Duration::try_from_secs_f64(ms.max(0.0) / 1000.0).unwrap_or(Duration::from_secs(86_400))
}

/// One retry loop: `send` makes attempt `n` (from 0); a failure goes to `classify` with `n`,
/// which returns the delay in milliseconds before the next attempt, or the error to fail with.
pub async fn retry_loop<T, E, Fut>(
    signal: Option<&AbortSignal>,
    aborted: fn() -> E,
    mut send: impl FnMut(u32) -> Fut,
    mut classify: impl FnMut(E, u32) -> Result<f64, E>,
) -> Result<T, E>
where
    Fut: Future<Output = Result<T, E>>,
{
    let mut attempt = 0;
    loop {
        let error = match send(attempt).await {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        let delay_ms = classify(error, attempt)?;
        match select_two(cancelled(signal), ultron_async::sleep(delay_duration(delay_ms))).await {
            Either::First(()) => return Err(aborted()),
            Either::Second(()) => {}
        }
        attempt += 1;
    }
}

/// Send `request` and turn a non-2xx response into the SDK's `APIError`, retrying like
/// `retryProviderRequest`.
pub async fn send_with_retry(
    transport: &dyn Transport,
    request: &HttpRequest,
    sdk: Sdk,
    retry: RetryOptions,
    signal: Option<&AbortSignal>,
) -> Result<HttpResponse, Failure> {
    let max_retries = retry.max_retries.unwrap_or(0);
    retry_loop(
        signal,
        || Failure::plain(REQUEST_ABORTED),
        |_| send_once(transport, request, sdk, retry.timeout_ms, signal),
        |failure, retry_index| {
            if is_aborted(signal) {
                return Err(Failure::plain(REQUEST_ABORTED));
            }
            if retry_index >= max_retries || !failure.api || !is_retryable_failure(&failure) {
                return Err(failure);
            }
            retry_delay_ms(&failure, retry_index, retry.max_retry_delay_ms)
        },
    )
    .await
}

fn extract_api_message(error: Option<&JsonValue>, text: Option<String>) -> Option<String> {
    let message_field = error
        .and_then(|err| err.get("message"))
        .filter(|msg| jsrt::value::truthy(Some(msg)));
    match (message_field, error) {
        (Some(JsonValue::String(text)), _) => Some(text.clone()),
        (Some(other), _) => Some(jsrt::json::stringify(other)),
        (None, Some(err)) if jsrt::value::truthy(Some(err)) => Some(jsrt::json::stringify(err)),
        _ => text.filter(|raw| !raw.is_empty()),
    }
}

fn format_api_message(status: Option<u16>, msg: Option<String>) -> String {
    match (status, msg) {
        (Some(status), Some(msg)) if !msg.is_empty() => format!("{status} {msg}"),
        (Some(status), _) => format!("{status} status code (no body)"),
        (None, Some(msg)) if !msg.is_empty() => msg,
        _ => "(no status code or body)".to_string(),
    }
}

async fn await_timeout(timeout_ms: Option<u64>) {
    match timeout_ms {
        Some(ms) => ultron_async::sleep(Duration::from_millis(ms)).await,
        None => std::future::pending().await,
    }
}

async fn read_error_failure(sdk: Sdk, mut response: HttpResponse) -> Failure {
    let mut bytes = Vec::new();
    while let Ok(Some(chunk)) = response.body.next_chunk().await {
        bytes.extend_from_slice(&chunk);
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let body = parse_json(&text)
        .ok()
        .filter(|parsed| jsrt::value::truthy(Some(parsed)));
    let text = if body.is_some() { None } else { Some(text) };
    Failure::api(sdk, Some(response.status), Some(response.headers), body, text)
}

async fn send_once(
    transport: &dyn Transport,
    request: &HttpRequest,
    sdk: Sdk,
    timeout_ms: Option<u64>,
    signal: Option<&AbortSignal>,
) -> Result<HttpResponse, Failure> {
    if is_aborted(signal) {
        return Err(Failure {
            api: true,
            ..Failure::plain("Request was aborted.")
        });
    }

    let raced = select_two(
        transport.send(request.clone()),
        select_two(cancelled(signal), await_timeout(timeout_ms)),
    )
    .await;

    let sent = match raced {
        Either::First(sent) => sent,
        Either::Second(Either::First(())) => {
            return Err(Failure {
                api: true,
                ..Failure::plain("Request was aborted.")
            });
        }
        Either::Second(Either::Second(())) => {
            return Err(Failure {
                api: true,
                ..Failure::plain("Request timed out.")
            });
        }
    };

    let response = sent.map_err(|error| {
        if error == REQUEST_TIMED_OUT {
            Failure::timed_out()
        } else {
            Failure::connection()
        }
    })?;
    if (200..300).contains(&response.status) {
        return Ok(response);
    }
    Err(read_error_failure(sdk, response).await)
}

/// What a [`TimeoutTransport`] fails a request with; [`send_with_retry`] reports it as
/// `APIConnectionTimeoutError`.
pub const REQUEST_TIMED_OUT: &str = "Request timed out.";

/// A transport whose requests fail with [`REQUEST_TIMED_OUT`] when the response headers take
/// longer than `timeout`.
pub struct TimeoutTransport<'a> {
    pub inner: &'a dyn Transport,
    pub timeout: Duration,
}

impl Transport for TimeoutTransport<'_> {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, String>> {
        Box::pin(async move {
            ultron_async::timeout(self.timeout, self.inner.send(request))
                .await
                .map_err(|_| REQUEST_TIMED_OUT.to_string())?
        })
    }
}

/// Ordered header assignments: names are case-insensitive, later values win, `None` removes.
#[derive(Clone, Debug, Default)]
pub struct HeaderBuilder(Vec<(String, Option<String>)>);

impl HeaderBuilder {
    pub fn set(&mut self, name: &str, value: impl Into<String>) -> &mut Self {
        self.0.push((name.to_string(), Some(value.into())));
        self
    }

    pub fn remove(&mut self, name: &str) -> &mut Self {
        self.0.push((name.to_string(), None));
        self
    }

    pub fn extend<'a, I>(&mut self, headers: I) -> &mut Self
    where
        I: IntoIterator<Item = (&'a String, &'a Option<String>)>,
    {
        self.0
            .extend(headers.into_iter().map(|(key, val)| (key.clone(), val.clone())));
        self
    }

    pub fn extend_set<'a, I>(&mut self, headers: I) -> &mut Self
    where
        I: IntoIterator<Item = (&'a String, &'a String)>,
    {
        self.0.extend(
            headers
                .into_iter()
                .map(|(key, val)| (key.clone(), Some(val.clone()))),
        );
        self
    }

    /// The OpenAI SDK client's `OpenAI-Organization` and `OpenAI-Project` headers from the
    /// process environment.
    pub fn openai_sdk_identity(&mut self) -> &mut Self {
        for (header, var) in [
            ("OpenAI-Organization", "OPENAI_ORG_ID"),
            ("OpenAI-Project", "OPENAI_PROJECT_ID"),
        ] {
            if let Some(value) = std::env::var(var)
                .ok()
                .map(|raw| raw.trim().to_string())
                .filter(|raw| !raw.is_empty())
            {
                self.set(header, value);
            }
        }
        self
    }

    pub fn build(&self) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in &self.0 {
            let lower = name.to_ascii_lowercase();
            match value {
                Some(val) => {
                    map.insert(lower, val.clone());
                }
                None => {
                    map.remove(&lower);
                }
            }
        }
        map
    }
}

/// `hasHeader`: a non-blank value under `name`, case-insensitively.
pub fn has_header(headers: Option<&OrderedMap<String, Option<String>>>, name: &str) -> bool {
    headers.is_some_and(|map| {
        map.iter().any(|(key, val)| {
            key.eq_ignore_ascii_case(name)
                && val.as_ref().is_some_and(|raw| !raw.trim().is_empty())
        })
    })
}

/// SDK URL join: one duplicate slash between base and path is dropped.
pub fn join_url(base: &str, path: &str) -> String {
    match (base.ends_with('/'), path.strip_prefix('/')) {
        (true, Some(rest)) => format!("{base}{rest}"),
        _ => format!("{base}{path}"),
    }
}

/// `DEFAULT_HTTP_IDLE_TIMEOUT_MS` of `core/http-dispatcher.ts`.
pub const DEFAULT_HTTP_IDLE_TIMEOUT: Duration =
    Duration::from_millis(config::keys::DEFAULT_HTTP_IDLE_TIMEOUT_MS);

/// The idle timeout a `httpIdleTimeoutMs` setting selects (`None`: disabled; an invalid or
/// missing setting is the default).
pub fn http_idle_timeout(setting: Option<&JsonValue>) -> Option<Duration> {
    match setting.and_then(config::keys::parse_timeout_ms) {
        Some(0.0) => None,
        Some(ms) => Some(Duration::from_millis(ms as u64)),
        None => Some(DEFAULT_HTTP_IDLE_TIMEOUT),
    }
}

const MAX_HEADER_BYTES: usize = 64 * 1024;
const READ_CHUNK_BYTES: usize = 8192;

enum NetStream {
    Plain(TcpStream),
    Tls(TlsStream<TcpStream>),
}

impl IoRead for NetStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            NetStream::Plain(stream) => stream.read(buf),
            NetStream::Tls(stream) => stream.read(buf),
        }
    }
}

impl IoWrite for NetStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            NetStream::Plain(stream) => stream.write(buf),
            NetStream::Tls(stream) => stream.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            NetStream::Plain(stream) => stream.flush(),
            NetStream::Tls(stream) => stream.flush(),
        }
    }
}

fn build_tls_context() -> Result<TlsContext, String> {
    let mut context =
        TlsContext::new(TlsMode::Client, min_version()).map_err(|err| err.detail)?;
    context
        .verify_server_certificates()
        .map_err(|err| err.detail)?;
    Ok(context)
}

fn parse_http_method(method: &str) -> Result<Method, String> {
    if method.is_empty() {
        return Err("empty HTTP method".into());
    }
    let parsed = match method {
        "GET" => Method::Get,
        "POST" => Method::Post,
        "PUT" => Method::Put,
        "DELETE" => Method::Delete,
        "PATCH" => Method::Patch,
        "HEAD" => Method::Head,
        "OPTIONS" => Method::Options,
        other => Method::Other(other.to_string()),
    };
    Ok(parsed)
}

fn connect_tcp(host: &str, port: u16, timeout: Option<Duration>) -> Result<TcpStream, String> {
    let addresses: Vec<_> = (host, port)
        .to_socket_addrs()
        .map_err(|err| format!("failed to resolve {host}:{port}: {err}"))?
        .collect();
    let mut last_error = format!("no addresses for {host}:{port}");

    for address in addresses {
        let connected = match timeout {
            Some(limit) => TcpStream::connect_timeout(&address, limit),
            None => TcpStream::connect(address),
        };
        match connected {
            Ok(socket) => return Ok(socket),
            Err(err) => last_error = err.to_string(),
        }
    }

    Err(last_error)
}

fn set_socket_timeouts(socket: &TcpStream, timeout: Option<Duration>) -> Result<(), String> {
    socket
        .set_read_timeout(timeout)
        .map_err(|err| err.to_string())?;
    socket
        .set_write_timeout(timeout)
        .map_err(|err| err.to_string())?;
    Ok(())
}

fn open_connect_tunnel(mut socket: TcpStream, target: &Url) -> Result<TcpStream, String> {
    let connect = codec::write_connect_request(&target.host, target.port);
    socket
        .write_all(&connect)
        .and_then(|()| socket.flush())
        .map_err(|err| err.to_string())?;

    let mut parser = ResponseParser::new(true, MAX_HEADER_BYTES);
    let mut chunk = [0u8; 1024];
    let response = loop {
        if let Some(response) = parser.poll().map_err(|err| err.detail)? {
            break response;
        }
        let read = socket.read(&mut chunk).map_err(|err| err.to_string())?;
        if read == 0 {
            return Err("proxy closed before answering CONNECT".into());
        }
        parser.feed(&chunk[..read]);
    };

    if !(200..300).contains(&response.status.0) {
        return Err(format!(
            "proxy refused the tunnel with {}",
            response.status.0
        ));
    }
    Ok(socket)
}

struct HttpCancel {
    aborted: AtomicBool,
    socket: Mutex<Option<TcpStream>>,
}

impl HttpCancel {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            aborted: AtomicBool::new(false),
            socket: Mutex::new(None),
        })
    }

    fn attach(&self, socket: &TcpStream) -> Result<(), String> {
        let cloned = socket.try_clone().ok();
        let mut slot = self.socket.lock().expect("http cancel lock");
        if self.aborted.load(Ordering::SeqCst) {
            if let Some(handle) = cloned {
                let _ = handle.shutdown(Shutdown::Both);
            }
            return Err(REQUEST_ABORTED.to_string());
        }
        *slot = cloned;
        Ok(())
    }

    fn abort(&self) {
        self.aborted.store(true, Ordering::SeqCst);
        if let Some(socket) = self.socket.lock().expect("http cancel lock").take() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
}

struct CancelOnDrop {
    cancel: Arc<HttpCancel>,
    armed: bool,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.cancel.abort();
        }
    }
}

fn open_connection(
    target: &Url,
    proxy_url: Option<&str>,
    io_timeout: Option<Duration>,
    cancel: &HttpCancel,
) -> Result<(NetStream, bool), String> {
    if let Some(proxy_str) = proxy_url {
        let proxy = Url::parse(proxy_str).map_err(|err| err.detail)?;
        let socket = connect_tcp(&proxy.host, proxy.port, io_timeout)?;
        set_socket_timeouts(&socket, io_timeout)?;
        cancel.attach(&socket)?;
        if !target.is_tls() {
            return Ok((NetStream::Plain(socket), true));
        }
        let tunnel = open_connect_tunnel(socket, target)?;
        let tls = build_tls_context()?;
        let stream = TlsStream::client_connect(&tls, tunnel).map_err(|err| err.detail)?;
        return Ok((NetStream::Tls(stream), false));
    }

    let socket = connect_tcp(&target.host, target.port, io_timeout)?;
    set_socket_timeouts(&socket, io_timeout)?;
    cancel.attach(&socket)?;
    if target.is_tls() {
        let tls = build_tls_context()?;
        let stream = TlsStream::client_connect(&tls, socket).map_err(|err| err.detail)?;
        return Ok((NetStream::Tls(stream), false));
    }
    Ok((NetStream::Plain(socket), false))
}

enum BodyFraming {
    Empty,
    Fixed(usize),
    Chunked {
        pending_chunk: Option<usize>,
        done: bool,
    },
    UntilClose,
}

struct StreamBodyState {
    stream: NetStream,
    buffer: Vec<u8>,
    framing: BodyFraming,
    idle: Option<Duration>,
}

fn is_io_timeout(err: &io::Error) -> bool {
    matches!(err.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock)
}

impl StreamBodyState {
    fn read_more(&mut self) -> Result<usize, String> {
        let mut chunk = [0u8; READ_CHUNK_BYTES];
        match self.stream.read(&mut chunk) {
            Ok(0) => Ok(0),
            Ok(read) => {
                self.buffer.extend_from_slice(&chunk[..read]);
                Ok(read)
            }
            Err(err) if self.idle.is_some() && is_io_timeout(&err) => Err("terminated".into()),
            Err(err) => Err(err.to_string()),
        }
    }

    fn next_fixed_chunk(&mut self, remaining: &mut usize) -> Result<Option<Vec<u8>>, String> {
        if *remaining == 0 {
            return Ok(None);
        }
        if self.buffer.is_empty() && self.read_more()? == 0 {
            return Err("unexpected EOF while reading body".into());
        }
        let take = (*remaining).min(self.buffer.len());
        let out: Vec<u8> = self.buffer.drain(..take).collect();
        *remaining -= take;
        Ok(Some(out))
    }

    fn read_crlf_line(&mut self) -> Result<Vec<u8>, String> {
        loop {
            if let Some(pos) = self.buffer.windows(2).position(|pair| pair == b"\r\n") {
                let line: Vec<u8> = self.buffer.drain(..pos).collect();
                self.buffer.drain(..2);
                return Ok(line);
            }
            if self.read_more()? == 0 {
                return Err("unexpected EOF in chunked stream".into());
            }
        }
    }

    fn read_chunk_slice(&mut self, remaining: usize) -> Result<(Vec<u8>, usize), String> {
        if self.buffer.is_empty() && self.read_more()? == 0 {
            return Err("unexpected EOF inside chunk".into());
        }
        let take = remaining.min(self.buffer.len());
        let out: Vec<u8> = self.buffer.drain(..take).collect();
        Ok((out, remaining - take))
    }

    fn next_chunked_piece(
        &mut self,
        pending_chunk: &mut Option<usize>,
        done: &mut bool,
    ) -> Result<Option<Vec<u8>>, String> {
        if *done {
            return Ok(None);
        }

        loop {
            if let Some(remaining) = *pending_chunk {
                if remaining > 0 {
                    let (out, left) = self.read_chunk_slice(remaining)?;
                    *pending_chunk = Some(left);
                    return Ok(Some(out));
                }
                let _ = self.read_crlf_line()?;
                *pending_chunk = None;
            }

            let size_line = self.read_crlf_line()?;
            let size_str = std::str::from_utf8(&size_line)
                .map_err(|_| "invalid chunk size header".to_string())?;
            let hex_part = size_str.split(';').next().unwrap_or("").trim();
            let size = usize::from_str_radix(hex_part, 16)
                .map_err(|_| format!("invalid chunk size '{hex_part}'"))?;
            if size == 0 {
                *done = true;
                return Ok(None);
            }
            *pending_chunk = Some(size);
        }
    }

    fn next_until_close(&mut self) -> Result<Option<Vec<u8>>, String> {
        if !self.buffer.is_empty() {
            return Ok(Some(std::mem::take(&mut self.buffer)));
        }
        if self.read_more()? == 0 {
            return Ok(None);
        }
        Ok(Some(std::mem::take(&mut self.buffer)))
    }

    fn next_chunk_sync(&mut self) -> Result<Option<Vec<u8>>, String> {
        let mut framing = std::mem::replace(&mut self.framing, BodyFraming::Empty);
        let result = match &mut framing {
            BodyFraming::Empty => Ok(None),
            BodyFraming::Fixed(remaining) => self.next_fixed_chunk(remaining),
            BodyFraming::Chunked {
                pending_chunk,
                done,
            } => self.next_chunked_piece(pending_chunk, done),
            BodyFraming::UntilClose => self.next_until_close(),
        };
        self.framing = framing;
        result
    }
}

struct ChannelBody {
    receiver: ultron_async::channel::Receiver<Result<Vec<u8>, String>>,
    cancel: Arc<HttpCancel>,
}

impl Drop for ChannelBody {
    fn drop(&mut self) {
        self.cancel.abort();
    }
}

impl Body for ChannelBody {
    fn next_chunk(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, String>> {
        Box::pin(async move {
            match self.receiver.recv().await {
                Some(Ok(bytes)) => Ok(Some(bytes)),
                Some(Err(err)) => Err(err),
                None => Ok(None),
            }
        })
    }
}

fn determine_framing(
    head_only: bool,
    status: u16,
    headers: &HeaderMap,
) -> Result<BodyFraming, String> {
    if head_only || (100..200).contains(&status) || status == 204 || status == 304 {
        return Ok(BodyFraming::Empty);
    }
    if headers
        .get("transfer-encoding")
        .is_some_and(|val| val.to_ascii_lowercase().contains("chunked"))
    {
        return Ok(BodyFraming::Chunked {
            pending_chunk: None,
            done: false,
        });
    }
    if let Some(length_str) = headers.get("content-length") {
        let len = length_str
            .trim()
            .parse::<usize>()
            .map_err(|_| format!("invalid content-length '{length_str}'"))?;
        return Ok(BodyFraming::Fixed(len));
    }
    Ok(BodyFraming::UntilClose)
}

fn read_response_head(
    stream: &mut NetStream,
    idle: Option<Duration>,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; READ_CHUNK_BYTES];

    loop {
        if let Some((head, leftover)) = codec::take_header_block(&buffer) {
            return Ok((head.to_vec(), leftover.to_vec()));
        }
        if buffer.len() > MAX_HEADER_BYTES {
            return Err("response headers exceeded limit".into());
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Err("connection closed before response headers".into()),
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
            Err(err) if idle.is_some() && is_io_timeout(&err) => {
                return Err("Headers Timeout Error".into());
            }
            Err(err) => return Err(err.to_string()),
        }
    }
}

fn run_http_exchange(
    request: HttpRequest,
    config: ClientConfig,
    timeout: Option<Duration>,
    idle: Option<Duration>,
    cancel: Arc<HttpCancel>,
    head_tx: ultron_async::channel::OneshotSender<Result<(u16, HeaderMap), String>>,
    body_tx: ultron_async::channel::Sender<Result<Vec<u8>, String>>,
) {
    let setup = open_and_read_head(request, config, timeout, idle, &cancel);
    let (status, headers, mut state) = match setup {
        Ok(ready) => ready,
        Err(err) => {
            let _ = head_tx.send(Err(err));
            return;
        }
    };

    if head_tx.send(Ok((status, headers))).is_err() {
        return;
    }

    loop {
        match state.next_chunk_sync() {
            Ok(Some(bytes)) => {
                if body_tx.send(Ok(bytes)).is_err() {
                    break;
                }
            }
            Ok(None) => break,
            Err(err) => {
                let _ = body_tx.send(Err(err));
                break;
            }
        }
    }
}

fn open_and_read_head(
    request: HttpRequest,
    config: ClientConfig,
    timeout: Option<Duration>,
    idle: Option<Duration>,
    cancel: &HttpCancel,
) -> Result<(u16, HeaderMap, StreamBodyState), String> {
    let method = parse_http_method(&request.method)?;
    let head_only = method == Method::Head;
    let body_bytes = wire_body(&request);
    let mut built = Request::build(method, &request.url, body_bytes).map_err(|err| err.detail)?;

    for name in request.headers.keys() {
        built.headers.remove(name);
    }
    for (name, value) in &request.headers {
        built.headers.append(name, value);
    }

    let io_timeout = match (timeout, idle) {
        (Some(first), Some(second)) => Some(first.min(second)),
        (first, second) => first.or(second),
    };
    let proxy_url = config.proxy_url_for(&request.url);
    let (mut stream, absolute_form) =
        open_connection(&built.url, proxy_url.as_deref(), io_timeout, cancel)?;

    let wire = if absolute_form {
        codec::write_proxy_request(&built)
    } else {
        codec::write_request(&built)
    };
    stream
        .write_all(&wire)
        .and_then(|()| stream.flush())
        .map_err(|err| err.to_string())?;

    let (head_block, leftover) = read_response_head(&mut stream, idle)?;
    let (_, status, raw_headers) = codec::parse_head(&head_block).map_err(|err| err.detail)?;

    let mut headers = HeaderMap::new();
    for (name, value) in raw_headers.iter() {
        headers.insert(name.to_ascii_lowercase(), value.to_string());
    }

    let framing = determine_framing(head_only, status.0, &headers)?;
    let state = StreamBodyState {
        stream,
        buffer: leftover,
        framing,
        idle,
    };

    Ok((status.0, headers, state))
}

/// HTTP/1.1 transport backed by `ultron_http`, `tls_crypto_shim`, and `ultron_async`.
#[derive(Clone, Debug, Default)]
pub struct ReqwestTransport {
    timeout: Option<Duration>,
    idle: Option<Duration>,
    config: ClientConfig,
}

impl ReqwestTransport {
    pub fn new(timeout: Option<Duration>) -> Self {
        ReqwestTransport {
            timeout,
            idle: None,
            config: ClientConfig::default(),
        }
    }

    /// A transport whose connections use `config` (an injected environment's proxies).
    pub fn configured(config: ClientConfig, timeout: Option<Duration>) -> Result<Self, String> {
        Ok(ReqwestTransport {
            timeout,
            idle: None,
            config,
        })
    }

    /// [`ReqwestTransport::configured`] with the proxies of the environment `var` holds.
    pub fn for_env(var: &dyn Fn(&str) -> Option<String>, timeout: Option<Duration>) -> Self {
        ReqwestTransport {
            timeout,
            idle: None,
            config: ClientConfig {
                proxy: Some(ProxyEnv::from_lookup(var)),
                extra_roots: Vec::new(),
            },
        }
    }

    /// Fail a request whose headers, or whose next body chunk, take longer than `idle`.
    pub fn with_idle_timeout(mut self, idle: Option<Duration>) -> Self {
        self.idle = idle;
        self
    }
}

impl Transport for ReqwestTransport {
    fn detached(&self) -> Option<Arc<dyn Transport>> {
        Some(Arc::new(self.clone()))
    }

    fn http1_only(&self) -> Option<Arc<dyn Transport>> {
        Some(Arc::new(self.clone()))
    }

    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, String>> {
        let config = self.config.clone();
        let timeout = self.timeout;
        let idle = self.idle;
        Box::pin(async move {
            let cancel = HttpCancel::new();
            let mut guard = CancelOnDrop {
                cancel: Arc::clone(&cancel),
                armed: true,
            };
            let (head_rx, body_rx) =
                spawn_http_worker(request, config, timeout, idle, Arc::clone(&cancel))?;

            let (status, headers) = head_rx
                .await
                .ok_or_else(|| "http worker exited before sending headers".to_string())??;

            guard.armed = false;
            Ok(HttpResponse {
                status,
                headers,
                body: Box::new(ChannelBody {
                    receiver: body_rx,
                    cancel,
                }),
            })
        })
    }
}

type HeadRx = ultron_async::channel::OneshotReceiver<Result<(u16, HeaderMap), String>>;
type BodyRx = ultron_async::channel::Receiver<Result<Vec<u8>, String>>;

fn spawn_http_worker(
    request: HttpRequest,
    config: ClientConfig,
    timeout: Option<Duration>,
    idle: Option<Duration>,
    cancel: Arc<HttpCancel>,
) -> Result<(HeadRx, BodyRx), String> {
    let (head_tx, head_rx) = ultron_async::oneshot_channel();
    let (body_tx, body_rx) = ultron_async::unbounded_channel();
    std::thread::Builder::new()
        .name("ai-http".into())
        .spawn(move || run_http_exchange(request, config, timeout, idle, cancel, head_tx, body_tx))
        .map_err(|err| format!("failed to spawn http worker: {err}"))?;
    Ok((head_rx, body_rx))
}

/// The SSE body reader both stream loops use: each call yields the next chunk, `End`, or `Aborted`.
pub enum Read {
    Chunk(Vec<u8>),
    End,
    Aborted,
    Failed(String),
}

pub async fn read_chunk(body: &mut dyn Body, signal: Option<&AbortSignal>) -> Read {
    match select_two(body.next_chunk(), cancelled(signal)).await {
        Either::First(Ok(Some(bytes))) => Read::Chunk(bytes),
        Either::First(Ok(None)) => Read::End,
        Either::First(Err(error)) => Read::Failed(error),
        Either::Second(()) => Read::Aborted,
    }
}
