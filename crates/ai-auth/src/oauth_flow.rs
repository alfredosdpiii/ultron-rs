//! Shared pieces of every OAuth flow (`auth/oauth/device-code.ts`, `pkce.ts`, `callback-host.ts`,
//! `oauth-page.ts`): RFC 8628 device-code polling, PKCE, callback host selection, browser result
//! pages, login clock/timer/randomness ([`LoginEnv`]), and form/JSON requests over [`Transport`].

use std::future::Future;
use std::net::{SocketAddr, ToSocketAddrs};
use std::pin::Pin;
use std::task::{Context, Poll as TaskPoll};
use std::time::Duration;

use ai_types::env::provider_env_value;
use ai_types::http::{
    AbortSignal, BoxFuture, HttpRequest, HttpResponse, OPERATION_ABORTED, OPERATION_TIMED_OUT,
    Transport, cancelled, is_aborted,
};
use ai_types::jsutil::Utf8Stream;
use config::browser;
use ultron_async::AsyncTcpStream;
use ultron_encoding::{Url, encode_url};
use ultron_hash::{fill_random, sha256};
use ultron_json::JsonValue;

const LOGO_SVG: &str = concat!(
    r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 800 800" aria-hidden="true">"##,
    r##"<path fill="#fff" fill-rule="evenodd" d="M165.29 165.29 H517.36 V400 H400 V517.36 "##,
    r##"H282.65 V634.72 H165.29 Z M282.65 282.65 V400 H400 V282.65 Z"/>"##,
    r##"<path fill="#fff" d="M517.36 400 H634.72 V634.72 H517.36 Z"/></svg>"##,
);

const LOOPBACK: &str = "127.0.0.1";
const HEAD_READ_CHUNK_BYTES: usize = 4096;

pub(crate) const CANCEL_MESSAGE: &str = "Login cancelled";
const TIMEOUT_MESSAGE: &str = "Device flow timed out";
const SLOW_DOWN_TIMEOUT_MESSAGE: &str = concat!(
    "Device flow timed out after one or more slow_down responses. ",
    "This is often caused by clock drift in WSL or VM environments. ",
    "Please sync or restart the VM clock and try again.",
);
const MINIMUM_INTERVAL_MS: f64 = 1000.0;
const DEFAULT_POLL_INTERVAL_SECONDS: f64 = 5.0;
const SLOW_DOWN_STEP_MS: f64 = 5000.0;

/// Outcome of racing two futures with [`select_two`].
pub(crate) enum Either<A, B> {
    First(A),
    Second(B),
}

pub(crate) struct Select2<A, B> {
    first: Pin<Box<A>>,
    second: Pin<Box<B>>,
}

impl<A: Future, B: Future> Future for Select2<A, B> {
    type Output = Either<A::Output, B::Output>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> TaskPoll<Self::Output> {
        let this = self.get_mut();
        if let TaskPoll::Ready(val) = this.first.as_mut().poll(context) {
            return TaskPoll::Ready(Either::First(val));
        }
        if let TaskPoll::Ready(val) = this.second.as_mut().poll(context) {
            return TaskPoll::Ready(Either::Second(val));
        }
        TaskPoll::Pending
    }
}

pub(crate) fn select_two<A: Future, B: Future>(first: A, second: B) -> Select2<A, B> {
    Select2 {
        first: Box::pin(first),
        second: Box::pin(second),
    }
}

pub(crate) fn resolve_bind_addr(host: &str, port: u16) -> Result<SocketAddr, String> {
    let trimmed = host.trim_matches(|ch| ch == '[' || ch == ']');
    let addr_spec = if trimmed.contains(':') {
        format!("[{trimmed}]:{port}")
    } else {
        format!("{trimmed}:{port}")
    };
    addr_spec
        .to_socket_addrs()
        .map_err(|error| error.to_string())?
        .next()
        .ok_or_else(|| format!("Could not resolve bind address {addr_spec}"))
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn render_page(title: &str, heading: &str, message: &str, details: Option<&str>) -> String {
    let title = escape_html(title);
    let heading = escape_html(heading);
    let message = escape_html(message);
    let details = details
        .filter(|detail| !detail.is_empty())
        .map_or_else(String::new, |detail| {
            format!("<div class=\"details\">{}</div>", escape_html(detail))
        });
    let logo = LOGO_SVG;

    format!(
        r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>{title}</title>
  <style>
    :root {{
      --text: #fafafa;
      --text-dim: #a1a1aa;
      --page-bg: #09090b;
      --font-sans: ui-sans-serif, system-ui, -apple-system, BlinkMacSystemFont,
        "Segoe UI", Roboto, "Helvetica Neue", Arial, "Noto Sans", sans-serif,
        "Apple Color Emoji", "Segoe UI Emoji", "Segoe UI Symbol", "Noto Color Emoji";
      --font-mono: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas,
        "Liberation Mono", "Courier New", monospace;
    }}
    * {{ box-sizing: border-box; }}
    html {{ color-scheme: dark; }}
    body {{
      margin: 0;
      min-height: 100vh;
      display: flex;
      align-items: center;
      justify-content: center;
      padding: 24px;
      background: var(--page-bg);
      color: var(--text);
      font-family: var(--font-sans);
      text-align: center;
    }}
    main {{
      width: 100%;
      max-width: 560px;
      display: flex;
      flex-direction: column;
      align-items: center;
      justify-content: center;
    }}
    .logo {{
      width: 72px;
      height: 72px;
      display: block;
      margin-bottom: 24px;
    }}
    h1 {{
      margin: 0 0 10px;
      font-size: 28px;
      line-height: 1.15;
      font-weight: 650;
      color: var(--text);
    }}
    p {{
      margin: 0;
      line-height: 1.7;
      color: var(--text-dim);
      font-size: 15px;
    }}
    .details {{
      margin-top: 16px;
      font-family: var(--font-mono);
      font-size: 13px;
      color: var(--text-dim);
      white-space: pre-wrap;
      word-break: break-word;
    }}
  </style>
</head>
<body>
  <main>
    <div class="logo">{logo}</div>
    <h1>{heading}</h1>
    <p>{message}</p>
    {details}
  </main>
</body>
</html>"#
    )
}

pub fn oauth_success_html(message: &str) -> String {
    render_page(
        "Authentication successful",
        "Authentication successful",
        message,
        None,
    )
}

pub fn oauth_error_html(message: &str, details: Option<&str>) -> String {
    render_page("Authentication failed", "Authentication failed", message, details)
}

/// `oauthCallbackHost`: loopback unless `ULTRON_OAUTH_CALLBACK_HOST` (or `PI_OAUTH_CALLBACK_HOST`)
/// names another address.
pub fn oauth_callback_host() -> String {
    provider_env_value(browser::OAUTH_CALLBACK_HOST_ENV, None)
        .or_else(|| provider_env_value(browser::LEGACY_OAUTH_CALLBACK_HOST_ENV, None))
        .unwrap_or_else(|| LOOPBACK.into())
}

/// `oauthRedirectHost`: wildcard addresses are reached over loopback.
pub fn oauth_redirect_host(host: &str) -> String {
    if matches!(host, "0.0.0.0" | "::" | "[::]") {
        LOOPBACK.into()
    } else {
        host.into()
    }
}

/// `Date.now()` for credential expiry, replaceable in tests.
pub type Clock = fn() -> i64;

pub fn system_clock() -> i64 {
    jsrt::date::now_ms()
}

/// Clock, timers and randomness of a login (`Date.now`, `setTimeout`, `crypto.getRandomValues`).
pub trait LoginEnv: Send + Sync {
    fn now_ms(&self) -> f64;
    fn sleep(&self, ms: f64) -> BoxFuture<'_, ()>;
    fn fill_random(&self, buf: &mut [u8]);
}

fn async_sleep(ms: f64) -> BoxFuture<'static, ()> {
    let millis = if ms.is_finite() && ms > 0.0 {
        ms.min(u64::MAX as f64) as u64
    } else {
        0
    };
    Box::pin(ultron_async::sleep(Duration::from_millis(millis)))
}

/// The real clock, `ultron_async` timers, and the OS random source.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemLoginEnv;

impl LoginEnv for SystemLoginEnv {
    fn now_ms(&self) -> f64 {
        jsrt::date::now_ms() as f64
    }

    fn sleep(&self, ms: f64) -> BoxFuture<'_, ()> {
        async_sleep(ms)
    }

    fn fill_random(&self, buf: &mut [u8]) {
        fill_random(buf);
    }
}

/// An injected [`Clock`] with real timers and the OS random source.
#[derive(Clone, Copy, Debug)]
pub struct ClockLoginEnv(pub Clock);

impl LoginEnv for ClockLoginEnv {
    fn now_ms(&self) -> f64 {
        (self.0)() as f64
    }

    fn sleep(&self, ms: f64) -> BoxFuture<'_, ()> {
        async_sleep(ms)
    }

    fn fill_random(&self, buf: &mut [u8]) {
        SystemLoginEnv.fill_random(buf);
    }
}

/// `generatePKCE` with the OS random source.
pub fn generate_pkce() -> (String, String) {
    generate_pkce_from(&SystemLoginEnv)
}

/// `generatePKCE`: a base64url verifier of 32 random bytes and its S256 challenge.
pub fn generate_pkce_from(env: &dyn LoginEnv) -> (String, String) {
    let mut bytes = [0u8; 32];
    env.fill_random(&mut bytes);
    let verifier = encode_url(bytes);
    let challenge = pkce_challenge(&verifier);
    (verifier, challenge)
}

pub fn pkce_challenge(verifier: &str) -> String {
    encode_url(sha256(verifier.as_bytes()))
}

/// `application/x-www-form-urlencoded` (`URLSearchParams.toString()`).
pub fn form_urlencode(fields: &[(&str, &str)]) -> String {
    let encode = |text: &str| {
        let mut out = String::new();
        for byte in text.bytes() {
            match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                    out.push(byte as char);
                }
                b' ' => out.push('+'),
                other => out.push_str(&format!("%{other:02X}")),
            }
        }
        out
    };

    fields
        .iter()
        .map(|(key, value)| format!("{}={}", encode(key), encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// An HTTP response read whole.
#[derive(Clone, Debug)]
pub struct TextResponse {
    pub status: u16,
    pub text: String,
}

impl TextResponse {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

async fn read_all(mut response: HttpResponse) -> TextResponse {
    let mut decoder = Utf8Stream::default();
    let mut text = String::new();
    while let Ok(Some(chunk)) = response.body.next_chunk().await {
        text.push_str(&decoder.push(&chunk));
    }
    text.push_str(&decoder.finish());
    TextResponse {
        status: response.status,
        text,
    }
}

async fn await_optional_timeout(timeout: Option<Duration>) {
    match timeout {
        Some(limit) => ultron_async::sleep(limit).await,
        None => std::future::pending().await,
    }
}

/// Send `request` and read the whole body; `Err` is a network failure, abort, or timeout.
pub async fn fetch_text(
    transport: &dyn Transport,
    request: HttpRequest,
    signal: Option<&AbortSignal>,
    timeout: Option<Duration>,
) -> Result<TextResponse, FetchError> {
    if is_aborted(signal) {
        return Err(FetchError::Aborted);
    }

    let raced = select_two(
        transport.send(request),
        select_two(cancelled(signal), await_optional_timeout(timeout)),
    )
    .await;

    match raced {
        Either::First(Ok(response)) => Ok(read_all(response).await),
        Either::First(Err(error)) => Err(FetchError::Network(error)),
        Either::Second(Either::First(())) => Err(FetchError::Aborted),
        Either::Second(Either::Second(())) => Err(FetchError::Timeout),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchError {
    Network(String),
    Aborted,
    Timeout,
}

impl FetchError {
    pub fn message(&self) -> String {
        match self {
            Self::Network(message) => message.clone(),
            Self::Aborted => OPERATION_ABORTED.into(),
            Self::Timeout => OPERATION_TIMED_OUT.into(),
        }
    }
}

pub fn form_request(url: &str, fields: &[(&str, &str)], headers: &[(&str, &str)]) -> HttpRequest {
    HttpRequest {
        method: "POST".into(),
        url: url.into(),
        headers: headers
            .iter()
            .map(|(key, value)| (key.to_ascii_lowercase(), (*value).to_string()))
            .collect(),
        body: form_urlencode(fields),
    }
}

/// One poll's outcome (`OAuthDeviceCodePollResult`).
pub enum Poll<T> {
    Pending,
    SlowDown(Option<f64>),
    Failed(String),
    Complete(T),
}

/// `abortableSleep`: sleeps on `env`'s timer unless `signal` aborts first.
pub async fn abortable_sleep(
    env: &dyn LoginEnv,
    ms: f64,
    signal: Option<&AbortSignal>,
    cancel_message: &str,
) -> Result<(), String> {
    if is_aborted(signal) {
        return Err(cancel_message.into());
    }

    match select_two(env.sleep(ms), cancelled(signal)).await {
        Either::First(()) => Ok(()),
        Either::Second(()) => Err(cancel_message.into()),
    }
}

fn next_slow_down_interval(current_ms: f64, server_seconds: Option<f64>) -> f64 {
    match server_seconds.filter(|seconds| seconds.is_finite() && *seconds > 0.0) {
        Some(seconds) => MINIMUM_INTERVAL_MS.max((seconds * 1000.0).floor()),
        None => MINIMUM_INTERVAL_MS.max(current_ms + SLOW_DOWN_STEP_MS),
    }
}

async fn sleep_until_deadline(
    env: &dyn LoginEnv,
    deadline: f64,
    interval_ms: f64,
    signal: Option<&AbortSignal>,
) -> Result<bool, String> {
    let remaining = deadline - env.now_ms();
    if remaining <= 0.0 {
        return Ok(false);
    }
    abortable_sleep(env, interval_ms.min(remaining), signal, CANCEL_MESSAGE).await?;
    Ok(true)
}

fn device_flow_timeout_message(slow_downs: u32) -> String {
    if slow_downs > 0 {
        SLOW_DOWN_TIMEOUT_MESSAGE.into()
    } else {
        TIMEOUT_MESSAGE.into()
    }
}

enum PollStep<T> {
    Done(Result<T, String>),
    Continue { interval_ms: f64, slow_downs: u32 },
}

fn apply_poll_outcome<T>(outcome: Poll<T>, interval_ms: f64, slow_downs: u32) -> PollStep<T> {
    match outcome {
        Poll::Complete(value) => PollStep::Done(Ok(value)),
        Poll::Failed(message) => PollStep::Done(Err(message)),
        Poll::SlowDown(server) => PollStep::Continue {
            interval_ms: next_slow_down_interval(interval_ms, server),
            slow_downs: slow_downs + 1,
        },
        Poll::Pending => PollStep::Continue {
            interval_ms,
            slow_downs,
        },
    }
}

/// `pollOAuthDeviceCodeFlow`: polls until `poll` completes or fails, the deadline passes, or
/// `signal` aborts.
pub async fn poll_device_code_flow<T, F, Fut>(
    env: &dyn LoginEnv,
    signal: Option<&AbortSignal>,
    interval_seconds: Option<f64>,
    expires_in_seconds: Option<f64>,
    wait_before_first_poll: bool,
    mut poll: F,
) -> Result<T, String>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Poll<T>, String>>,
{
    let deadline = expires_in_seconds.map_or(f64::INFINITY, |secs| env.now_ms() + secs * 1000.0);
    let initial_seconds = interval_seconds.unwrap_or(DEFAULT_POLL_INTERVAL_SECONDS);
    let mut interval_ms = MINIMUM_INTERVAL_MS.max((initial_seconds * 1000.0).floor());
    let mut slow_downs = 0u32;

    if wait_before_first_poll {
        let _ = sleep_until_deadline(env, deadline, interval_ms, signal).await?;
    }

    while env.now_ms() < deadline {
        if is_aborted(signal) {
            return Err(CANCEL_MESSAGE.into());
        }
        match apply_poll_outcome(poll().await?, interval_ms, slow_downs) {
            PollStep::Done(result) => return result,
            PollStep::Continue {
                interval_ms: next_interval,
                slow_downs: next_slow_downs,
            } => {
                interval_ms = next_interval;
                slow_downs = next_slow_downs;
            }
        }
        if !sleep_until_deadline(env, deadline, interval_ms, signal).await? {
            break;
        }
    }

    Err(device_flow_timeout_message(slow_downs))
}

/// `new URL(text)` accepting only http(s) (`trustedHttpUrl`), normalized (`url.href`).
pub fn trusted_http_url(value: Option<&JsonValue>, https_only: bool) -> Option<String> {
    let text = value?.as_str().filter(|raw| !raw.is_empty())?;
    let url = Url::parse(text).ok()?;
    let allowed = url.scheme() == "https" || (!https_only && url.scheme() == "http");
    allowed.then(|| url.to_string())
}

/// Read an HTTP/1.x request head (up to `\r\n\r\n`) from a local OAuth callback socket.
pub(crate) async fn read_http_head(socket: &AsyncTcpStream) -> String {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; HEAD_READ_CHUNK_BYTES];
    while !buffer.windows(4).any(|window| window == b"\r\n\r\n") {
        match socket.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(count) => buffer.extend_from_slice(&chunk[..count]),
        }
    }
    String::from_utf8_lossy(&buffer).into_owned()
}

/// Notify the user of a browser OAuth callback listener and authorization URL, and start the
/// manual fallback prompt.
pub(crate) fn start_browser_auth_prompt<'a>(
    interaction: &'a dyn crate::auth::AuthInteraction,
    progress_message: String,
    authorize_url: String,
    instructions: &str,
    placeholder: String,
) -> (AbortSignal, BoxFuture<'a, Result<String, String>>) {
    interaction.notify(crate::auth::AuthEvent::Progress {
        message: progress_message,
    });
    interaction.notify(crate::auth::AuthEvent::AuthUrl {
        url: authorize_url,
        instructions: Some(instructions.into()),
    });

    let manual_abort = AbortSignal::new();
    let manual_message = concat!(
        "Complete sign-in in your browser, or paste the authorization code / ",
        "redirect URL here:",
    );
    let manual = interaction.prompt(
        crate::auth::AuthPrompt::ManualCode {
            message: manual_message.into(),
            placeholder: Some(placeholder),
        },
        Some(manual_abort.clone()),
    );
    (manual_abort, manual)
}

/// Convert an OAuth credential's access token into a [`crate::auth::ModelAuth`] carrying an API
/// key.
pub(crate) fn api_key_model_auth(
    credential: &crate::auth::OAuthCredential,
) -> Result<crate::auth::ModelAuth, String> {
    Ok(crate::auth::ModelAuth {
        api_key: Some(credential.access.clone()),
        ..Default::default()
    })
}

/// Map a failed login result to [`CANCEL_MESSAGE`] when the abort signal has fired.
pub(crate) fn map_aborted_login(
    result: Result<crate::auth::OAuthCredential, String>,
    signal: Option<&AbortSignal>,
) -> Result<crate::auth::OAuthCredential, String> {
    match result {
        Err(_) if is_aborted(signal) => Err(CANCEL_MESSAGE.into()),
        other => other,
    }
}
