//! Interactive OAuth logins (`auth/oauth/*.ts`): Anthropic and OpenAI Codex browser logins (PKCE
//! with a loopback callback server raced against a pasted code), OpenAI Codex and GitHub Copilot
//! device-code logins, and Copilot model enablement.

use std::sync::{Arc, Mutex};

use ai_types::http::{AbortSignal, BoxFuture, OPERATION_ABORTED, Transport, parse_http_date};
use jsrt::json_parse::parse_json;
use ultron_async::channel::{OneshotReceiver, OneshotSender, oneshot_channel};
use ultron_async::{AsyncTcpListener, AsyncTcpStream};
use ultron_encoding::Url;
use ultron_json::{JsonMap, JsonValue};

use crate::auth::{AuthEvent, AuthInteraction, AuthPrompt, SelectOption};
use crate::oauth::{self, CopilotCatalog, OAuthCredential, OAuthProvider, Reply, SendError};
use crate::oauth_flow::{
    CANCEL_MESSAGE as LOGIN_CANCELLED, Either, LoginEnv, Poll, abortable_sleep, form_urlencode,
    generate_pkce_from, oauth_callback_host, oauth_error_html, oauth_success_html,
    poll_device_code_flow, resolve_bind_addr, select_two,
};

const ANTHROPIC_AUTHORIZE_URL: &str = "https://claude.ai/oauth/authorize";
const ANTHROPIC_CALLBACK_PORT: u16 = 53692;
const ANTHROPIC_REDIRECT_URI: &str = "http://localhost:53692/callback";
const ANTHROPIC_SCOPES: &str = concat!(
    "org:create_api_key user:profile user:inference ",
    "user:sessions:claude_code user:mcp_servers user:file_upload",
);
const CODEX_AUTHORIZE_URL: &str = "https://auth.openai.com/oauth/authorize";
const CODEX_CALLBACK_PORT: u16 = 1455;
const CODEX_REDIRECT_URI: &str = "http://localhost:1455/auth/callback";
const CODEX_SCOPE: &str = "openid profile email offline_access";
const CODEX_DEVICE_USER_CODE_URL: &str = "https://auth.openai.com/api/accounts/deviceauth/usercode";
const CODEX_DEVICE_TOKEN_URL: &str = "https://auth.openai.com/api/accounts/deviceauth/token";
const CODEX_DEVICE_VERIFICATION_URI: &str = "https://auth.openai.com/codex/device";
const CODEX_DEVICE_REDIRECT_URI: &str = "https://auth.openai.com/deviceauth/callback";
const CODEX_DEVICE_TIMEOUT_SECONDS: f64 = 15.0 * 60.0;
const COPILOT_CLIENT_ID: &str = "Iv1.b507a08c87ecfe98";
const MANUAL_INSTRUCTIONS: &str = concat!(
    "Complete login in your browser. If the browser is on another machine, ",
    "paste the final redirect URL here.",
);
const MANUAL_MESSAGE: &str =
    "Complete login in your browser, or paste the authorization code / redirect URL here:";

const HTML_CONTENT_TYPE: &str = "text/html; charset=utf-8";
const MAX_REQUEST_HEAD_BYTES: usize = 16 * 1024;
const REQUEST_CHUNK_BYTES: usize = 2048;
const LOGIN_RETRY_MAX: u32 = 2;
const LOGIN_RETRY_BUDGET_MS: f64 = 5000.0;

/// Everything a login needs.
pub struct LoginContext<'a> {
    pub transport: &'a dyn Transport,
    pub interaction: &'a dyn AuthInteraction,
    pub env: &'a dyn LoginEnv,
    /// Aborts the whole login.
    pub signal: AbortSignal,
    /// Interface the callback server listens on ([`oauth_callback_host`] by default).
    pub callback_host: String,
    /// Listen on this port instead of the registered one (tests); the redirect URI keeps the
    /// registered port.
    pub callback_port: Option<u16>,
}

impl<'a> LoginContext<'a> {
    pub fn new(
        transport: &'a dyn Transport,
        interaction: &'a dyn AuthInteraction,
        env: &'a dyn LoginEnv,
    ) -> Self {
        LoginContext {
            transport,
            interaction,
            env,
            signal: AbortSignal::new(),
            callback_host: oauth_callback_host(),
            callback_port: None,
        }
    }
}

impl OAuthProvider {
    /// Display name (`OAuthAuth.name`).
    pub fn name(self) -> &'static str {
        match self {
            Self::Anthropic => "Anthropic (Claude Pro/Max)",
            Self::OpenAiCodex => "OpenAI (ChatGPT Plus/Pro)",
            Self::GitHubCopilot => "GitHub Copilot",
        }
    }

    /// `OAuthAuth.login`: runs the interactive login and returns the credential to store.
    pub async fn login(self, ctx: &LoginContext<'_>) -> Result<OAuthCredential, String> {
        match self {
            Self::Anthropic => login_anthropic(ctx).await,
            Self::OpenAiCodex => login_codex(ctx).await,
            Self::GitHubCopilot => login_copilot(ctx).await,
        }
    }
}

/// What a pasted redirect URL, query string, `code#state`, or bare code carries
/// (`parseAuthorizationInput`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuthorizationInput {
    pub code: Option<String>,
    pub state: Option<String>,
}

pub fn parse_authorization_input(input: &str) -> AuthorizationInput {
    let value = input.trim();
    if value.is_empty() {
        return AuthorizationInput::default();
    }

    let get_param = |url: &Url, key: &str| {
        url.query_pairs()
            .into_iter()
            .find(|(pair_key, _)| pair_key == key)
            .map(|(_, val)| val)
    };

    if let Ok(url) = Url::parse(value) {
        return AuthorizationInput {
            code: get_param(&url, "code"),
            state: get_param(&url, "state"),
        };
    }

    if value.contains('#') {
        let mut parts = value.split('#');
        return AuthorizationInput {
            code: parts.next().map(str::to_owned),
            state: parts.next().map(str::to_owned),
        };
    }

    if value.contains("code=") {
        let query = value.strip_prefix('?').unwrap_or(value);
        if let Ok(url) = Url::parse(&format!("http://x/?{query}")) {
            return AuthorizationInput {
                code: get_param(&url, "code"),
                state: get_param(&url, "state"),
            };
        }
    }

    AuthorizationInput {
        code: Some(value.to_owned()),
        state: None,
    }
}

/// Which provider's callback route rules apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallbackKind {
    Anthropic,
    OpenAiCodex,
}

/// A callback server's answer to one browser request; `code` is set when it completes the login.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallbackReply {
    pub status: u16,
    pub content_type: &'static str,
    pub body: String,
    pub code: Option<(String, String)>,
}

fn html_reply(status: u16, body: String) -> CallbackReply {
    CallbackReply {
        status,
        content_type: HTML_CONTENT_TYPE,
        body,
        code: None,
    }
}

/// The request handler of the Anthropic and Codex callback servers, for a request target such as
/// `/callback?code=...`.
pub fn callback_reply(kind: CallbackKind, target: &str, expected_state: &str) -> CallbackReply {
    let Ok(url) = Url::parse("http://localhost").and_then(|base| base.join(target)) else {
        return match kind {
            CallbackKind::Anthropic => CallbackReply {
                status: 500,
                content_type: "text/plain; charset=utf-8",
                body: "Internal error".into(),
                code: None,
            },
            CallbackKind::OpenAiCodex => html_reply(
                500,
                oauth_error_html("Internal error while processing OAuth callback.", None),
            ),
        };
    };

    let param = |key: &str| {
        url.query_pairs()
            .into_iter()
            .find(|(pair_key, _)| pair_key == key)
            .map(|(_, val)| val)
    };
    let code = param("code");
    let state = param("state");

    match kind {
        CallbackKind::Anthropic => anthropic_callback_reply(url.path(), param, expected_state),
        CallbackKind::OpenAiCodex => codex_callback_reply(url.path(), code, state, expected_state),
    }
}

fn anthropic_callback_reply(
    path: &str,
    param: impl Fn(&str) -> Option<String>,
    expected_state: &str,
) -> CallbackReply {
    if path != "/callback" {
        return html_reply(404, oauth_error_html("Callback route not found.", None));
    }
    if let Some(error) = param("error").filter(|text| !text.is_empty()) {
        let details = format!("Error: {error}");
        let body = oauth_error_html("Anthropic authentication did not complete.", Some(&details));
        return html_reply(400, body);
    }

    let code = param("code").filter(|text| !text.is_empty());
    let state = param("state").filter(|text| !text.is_empty());
    let (Some(code), Some(state)) = (code, state) else {
        return html_reply(400, oauth_error_html("Missing code or state parameter.", None));
    };
    if state != expected_state {
        return html_reply(400, oauth_error_html("State mismatch.", None));
    }

    CallbackReply {
        code: Some((code, state)),
        ..html_reply(
            200,
            oauth_success_html("Anthropic authentication completed. You can close this window."),
        )
    }
}

fn codex_callback_reply(
    path: &str,
    code: Option<String>,
    state: Option<String>,
    expected_state: &str,
) -> CallbackReply {
    if path != "/auth/callback" {
        return html_reply(404, oauth_error_html("Callback route not found.", None));
    }
    if state.as_deref() != Some(expected_state) {
        return html_reply(400, oauth_error_html("State mismatch.", None));
    }
    let Some(code) = code.filter(|text| !text.is_empty()) else {
        return html_reply(400, oauth_error_html("Missing authorization code.", None));
    };

    CallbackReply {
        code: Some((code, expected_state.to_owned())),
        ..html_reply(
            200,
            oauth_success_html("OpenAI authentication completed. You can close this window."),
        )
    }
}

/// A loopback HTTP server that answers browser redirects with [`callback_reply`] until one
/// delivers a code. It stops accepting when dropped.
pub struct CallbackServer {
    code: OneshotReceiver<(String, String)>,
    stop: Option<OneshotSender<()>>,
}

impl Drop for CallbackServer {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

impl CallbackServer {
    pub fn start(
        host: &str,
        port: u16,
        kind: CallbackKind,
        expected_state: &str,
    ) -> std::io::Result<Self> {
        let addr = resolve_bind_addr(host, port)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?;
        let listener = AsyncTcpListener::bind(addr)?;
        let (sender, code) = oneshot_channel();
        let (stop, stopped) = oneshot_channel::<()>();
        let sender = Arc::new(Mutex::new(Some(sender)));
        let expected_state = expected_state.to_owned();

        drop(ultron_async::spawn(accept_callback_loop(
            listener,
            stopped,
            sender,
            kind,
            expected_state,
        )));

        Ok(CallbackServer {
            code,
            stop: Some(stop),
        })
    }

    /// Resolves with the first `(code, state)` a browser delivered.
    pub async fn wait_for_code(&mut self) -> Option<(String, String)> {
        (&mut self.code).await
    }
}

type CodeSender = Arc<Mutex<Option<OneshotSender<(String, String)>>>>;

async fn accept_callback_loop(
    listener: AsyncTcpListener,
    mut stopped: OneshotReceiver<()>,
    sender: CodeSender,
    kind: CallbackKind,
    expected_state: String,
) {
    loop {
        let accepted = match select_two(listener.accept(), &mut stopped).await {
            Either::First(accepted) => accepted,
            Either::Second(_) => return,
        };
        let Ok(stream) = accepted else {
            continue;
        };
        let sender = Arc::clone(&sender);
        let expected_state = expected_state.clone();
        drop(ultron_async::spawn(handle_callback_stream(
            stream,
            sender,
            kind,
            expected_state,
        )));
    }
}

async fn handle_callback_stream(
    stream: AsyncTcpStream,
    sender: CodeSender,
    kind: CallbackKind,
    expected_state: String,
) {
    let Some(target) = read_request_target(&stream).await else {
        return;
    };
    let reply = callback_reply(kind, &target, &expected_state);
    let reason = oauth::status_text(reply.status);
    let head = format!(
        concat!(
            "HTTP/1.1 {} {}\r\n",
            "Content-Type: {}\r\n",
            "Content-Length: {}\r\n",
            "Connection: close\r\n\r\n",
        ),
        reply.status,
        reason,
        reply.content_type,
        reply.body.len()
    );
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(reply.body.as_bytes()).await;
    let _ = stream.shutdown();

    if let Some(delivered) = reply.code
        && let Some(tx) = jsrt::sync::lock(&sender).take()
    {
        let _ = tx.send(delivered);
    }
}

async fn read_request_target(stream: &AsyncTcpStream) -> Option<String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; REQUEST_CHUNK_BYTES];
    while !buf.windows(4).any(|window| window == b"\r\n\r\n") && buf.len() < MAX_REQUEST_HEAD_BYTES
    {
        let count = stream.read(&mut chunk).await.ok()?;
        if count == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..count]);
    }
    let head = String::from_utf8_lossy(&buf);
    let line = head.lines().next()?;
    line.split(' ').nth(1).map(str::to_owned)
}

fn parse_checked_input(
    input: &str,
    check_state: &impl Fn(&AuthorizationInput) -> Result<(), String>,
) -> Result<(Option<String>, Option<String>), String> {
    if input.is_empty() {
        return Ok((None, None));
    }
    let parsed = parse_authorization_input(input);
    check_state(&parsed)?;
    Ok((parsed.code, parsed.state))
}

async fn resolve_manual_fallback(
    manual: Option<Result<String, String>>,
    prompt: &mut BoxFuture<'_, Result<String, String>>,
    check_state: &impl Fn(&AuthorizationInput) -> Result<(), String>,
) -> Result<(Option<String>, Option<String>), String> {
    let mut found = match &manual {
        Some(Ok(input)) => parse_checked_input(input, check_state)?,
        Some(Err(error)) => return Err(error.clone()),
        None => (None, None),
    };
    if found.0.as_deref().is_none_or(str::is_empty) {
        let input = match manual {
            Some(answer) => answer?,
            None => prompt.await?,
        };
        found = parse_checked_input(&input, check_state)?;
    }
    Ok(found)
}

async fn race_server_or_manual(
    ctx: &LoginContext<'_>,
    server: Option<&mut CallbackServer>,
    prompt: &mut BoxFuture<'_, Result<String, String>>,
    check_state: &impl Fn(&AuthorizationInput) -> Result<(), String>,
) -> Result<(Option<String>, Option<String>), String> {
    let mut manual: Option<Result<String, String>> = None;
    let from_server = match server {
        Some(server) => {
            match select_two(
                select_two(server.wait_for_code(), &mut *prompt),
                ctx.signal.cancelled(),
            )
            .await
            {
                Either::First(Either::First(code)) => code,
                Either::First(Either::Second(answer)) => {
                    manual = Some(answer);
                    None
                }
                Either::Second(()) => None,
            }
        }
        None => {
            manual = Some((&mut *prompt).await);
            None
        }
    };

    if let Some(Err(error)) = &manual {
        return Err(error.clone());
    }
    if let Some((code, state)) = from_server {
        return Ok((Some(code), Some(state)));
    }
    resolve_manual_fallback(manual, prompt, check_state).await
}

async fn race_callback_and_prompt(
    ctx: &LoginContext<'_>,
    server: Option<&mut CallbackServer>,
    placeholder: &str,
    check_state: impl Fn(&AuthorizationInput) -> Result<(), String>,
) -> Result<(Option<String>, Option<String>), String> {
    let manual_signal = AbortSignal::new();
    let mut prompt = ctx.interaction.prompt(
        AuthPrompt::ManualCode {
            message: MANUAL_MESSAGE.into(),
            placeholder: Some(placeholder.into()),
        },
        Some(manual_signal.clone()),
    );
    let result = race_server_or_manual(ctx, server, &mut prompt, &check_state).await;
    manual_signal.abort();
    result
}

async fn login_anthropic(ctx: &LoginContext<'_>) -> Result<OAuthCredential, String> {
    let (verifier, challenge) = generate_pkce_from(ctx.env);
    let port = ctx.callback_port.unwrap_or(ANTHROPIC_CALLBACK_PORT);
    let mut server =
        CallbackServer::start(&ctx.callback_host, port, CallbackKind::Anthropic, &verifier)
            .map_err(|error| format!("listen {}:{port}: {error}", ctx.callback_host))?;

    let params = form_urlencode(&[
        ("code", "true"),
        ("client_id", oauth::ANTHROPIC_CLIENT_ID),
        ("response_type", "code"),
        ("redirect_uri", ANTHROPIC_REDIRECT_URI),
        ("scope", ANTHROPIC_SCOPES),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
        ("state", &verifier),
    ]);
    ctx.interaction.notify(AuthEvent::AuthUrl {
        url: format!("{ANTHROPIC_AUTHORIZE_URL}?{params}"),
        instructions: Some(MANUAL_INSTRUCTIONS.into()),
    });

    let (code, state) =
        race_callback_and_prompt(ctx, Some(&mut server), ANTHROPIC_REDIRECT_URI, |parsed| {
            match parsed.state.as_deref() {
                Some(parsed_state) if !parsed_state.is_empty() && parsed_state != verifier => {
                    Err("OAuth state mismatch".into())
                }
                _ => Ok(()),
            }
        })
        .await?;
    drop(server);

    let code = code
        .filter(|text| !text.is_empty())
        .ok_or("Missing authorization code")?;
    let state = state.unwrap_or_else(|| verifier.clone());
    if state.is_empty() {
        return Err("Missing OAuth state".into());
    }

    ctx.interaction.notify(AuthEvent::Progress {
        message: "Exchanging authorization code for tokens...".into(),
    });

    let mut body_map = JsonMap::new();
    body_map.insert(
        "grant_type".into(),
        JsonValue::String("authorization_code".into()),
    );
    body_map.insert(
        "client_id".into(),
        JsonValue::String(oauth::ANTHROPIC_CLIENT_ID.into()),
    );
    body_map.insert("code".into(), JsonValue::String(code));
    body_map.insert("state".into(), JsonValue::String(state));
    body_map.insert(
        "redirect_uri".into(),
        JsonValue::String(ANTHROPIC_REDIRECT_URI.into()),
    );
    body_map.insert("code_verifier".into(), JsonValue::String(verifier));
    let body = JsonValue::Object(body_map);

    let token_url = oauth::ANTHROPIC_TOKEN_URL;
    oauth::anthropic_token_request(
        ctx.transport,
        &body,
        ctx.env.now_ms(),
        Some(&ctx.signal),
        |details| {
            format!(
                concat!(
                    "Token exchange request failed. url={}; ",
                    "redirect_uri={}; ",
                    "response_type=authorization_code; details={}",
                ),
                token_url, ANTHROPIC_REDIRECT_URI, details
            )
        },
        "Token exchange",
    )
    .await
}

async fn login_codex(ctx: &LoginContext<'_>) -> Result<OAuthCredential, String> {
    let option = |id: &str, label: &str| SelectOption {
        id: id.into(),
        label: label.into(),
        description: None,
    };
    let method = ctx
        .interaction
        .prompt(
            AuthPrompt::Select {
                message: "Select OpenAI Codex login method:".into(),
                options: vec![
                    option("browser", "Browser login (default)"),
                    option("device_code", "Device code login (headless)"),
                ],
            },
            None,
        )
        .await?;

    match method.as_str() {
        "device_code" => login_codex_device(ctx).await,
        "browser" => login_codex_browser(ctx).await,
        _ => Err(format!("Unknown OpenAI Codex login method: {method}")),
    }
}

/// `fetchWithLoginCancellation`: a transport failure after the login was aborted reads
/// `"Login cancelled"`.
async fn codex_send(
    ctx: &LoginContext<'_>,
    url: &str,
    headers: &[(&str, &str)],
    body: String,
) -> Result<Reply, String> {
    oauth::send(ctx.transport, "POST", url, headers, body, Some(&ctx.signal))
        .await
        .map_err(|error| match error {
            _ if ctx.signal.aborted() => LOGIN_CANCELLED.to_owned(),
            SendError::Aborted | SendError::Network(_) => error.message(),
        })
}

async fn codex_exchange(
    ctx: &LoginContext<'_>,
    code: &str,
    verifier: &str,
    redirect_uri: &str,
) -> Result<OAuthCredential, String> {
    let body = form_urlencode(&[
        ("grant_type", "authorization_code"),
        ("client_id", oauth::CODEX_CLIENT_ID),
        ("code", code),
        ("code_verifier", verifier),
        ("redirect_uri", redirect_uri),
    ]);
    let headers = [("Content-Type", "application/x-www-form-urlencoded")];
    let reply = codex_send(ctx, oauth::CODEX_TOKEN_URL, &headers, body).await?;
    oauth::codex_credential(&reply, "exchange", ctx.env.now_ms())
}

async fn login_codex_browser(ctx: &LoginContext<'_>) -> Result<OAuthCredential, String> {
    let (verifier, challenge) = generate_pkce_from(ctx.env);
    let mut state_bytes = [0u8; 16];
    ctx.env.fill_random(&mut state_bytes);
    let state: String = state_bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();

    let params = form_urlencode(&[
        ("response_type", "code"),
        ("client_id", oauth::CODEX_CLIENT_ID),
        ("redirect_uri", CODEX_REDIRECT_URI),
        ("scope", CODEX_SCOPE),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
        ("state", &state),
        ("id_token_add_organizations", "true"),
        ("codex_cli_simplified_flow", "true"),
        ("originator", "pi"),
    ]);
    let port = ctx.callback_port.unwrap_or(CODEX_CALLBACK_PORT);
    let mut server =
        CallbackServer::start(&ctx.callback_host, port, CallbackKind::OpenAiCodex, &state).ok();

    ctx.interaction.notify(AuthEvent::AuthUrl {
        url: format!("{CODEX_AUTHORIZE_URL}?{params}"),
        instructions: Some(MANUAL_INSTRUCTIONS.into()),
    });

    let (code, _) =
        race_callback_and_prompt(ctx, server.as_mut(), CODEX_REDIRECT_URI, |parsed| {
            match parsed.state.as_deref() {
                Some(parsed_state) if !parsed_state.is_empty() && parsed_state != state => {
                    Err("State mismatch".into())
                }
                _ => Ok(()),
            }
        })
        .await?;
    drop(server);

    let code = code
        .filter(|text| !text.is_empty())
        .ok_or("Missing authorization code")?;
    codex_exchange(ctx, &code, &verifier, CODEX_REDIRECT_URI).await
}

struct CodexDeviceAuth {
    device_auth_id: String,
    user_code: String,
    interval: f64,
}

fn reply_error_suffix(text: &str) -> String {
    if text.is_empty() {
        String::new()
    } else {
        format!(": {text}")
    }
}

fn parse_codex_interval(data: &JsonValue) -> Option<f64> {
    match data.get("interval") {
        Some(JsonValue::String(text)) => Some(jsrt::number::parse(text)),
        Some(JsonValue::Number(num)) => num.as_f64(),
        _ => None,
    }
    .filter(|interval| interval.is_finite() && *interval >= 0.0)
}

fn parse_codex_device_auth(reply: &Reply) -> Result<CodexDeviceAuth, String> {
    if !reply.ok() {
        if reply.status == 404 {
            return Err(concat!(
                "OpenAI Codex device code login is not enabled for this server. ",
                "Use browser login or verify the server URL.",
            )
            .into());
        }
        return Err(format!(
            "OpenAI Codex device code request failed with status {}{}",
            reply.status,
            reply_error_suffix(&reply.text)
        ));
    }

    let data = parse_json(&reply.text).map_err(|error| format!("SyntaxError: {error}"))?;
    let truthy_str = |key: &str| {
        data.get(key)
            .and_then(JsonValue::as_str)
            .filter(|_| jsrt::value::truthy(data.get(key)))
            .map(str::to_owned)
    };
    let (Some(device_auth_id), Some(user_code), Some(interval)) = (
        truthy_str("device_auth_id"),
        truthy_str("user_code"),
        parse_codex_interval(&data),
    ) else {
        return Err(format!(
            "Invalid OpenAI Codex device code response: {}",
            jsrt::json::stringify(&data)
        ));
    };

    Ok(CodexDeviceAuth {
        device_auth_id,
        user_code,
        interval,
    })
}

fn codex_device_error_code(text: &str) -> Option<String> {
    parse_json(text).ok().and_then(|json| match json.get("error") {
        Some(JsonValue::Object(error)) => {
            error.get("code").and_then(JsonValue::as_str).map(str::to_owned)
        }
        Some(JsonValue::String(error)) => Some(error.clone()),
        _ => None,
    })
}

fn parse_codex_device_poll(reply: &Reply) -> Result<Poll<(String, String)>, String> {
    if reply.ok() {
        let data = parse_json(&reply.text).map_err(|error| format!("SyntaxError: {error}"))?;
        let field = |key| {
            data.get(key)
                .and_then(JsonValue::as_str)
                .filter(|text| !text.is_empty())
        };
        return Ok(match (field("authorization_code"), field("code_verifier")) {
            (Some(code), Some(verifier)) => Poll::Complete((code.to_owned(), verifier.to_owned())),
            _ => Poll::Failed(format!(
                "Invalid OpenAI Codex device auth token response: {}",
                jsrt::json::stringify(&data)
            )),
        });
    }

    if matches!(reply.status, 403 | 404) {
        return Ok(Poll::Pending);
    }

    Ok(match codex_device_error_code(&reply.text).as_deref() {
        Some("deviceauth_authorization_pending") => Poll::Pending,
        Some("slow_down") => Poll::SlowDown(None),
        _ => Poll::Failed(format!(
            "OpenAI Codex device auth failed with status {}{}",
            reply.status,
            reply_error_suffix(&reply.text)
        )),
    })
}

async fn login_codex_device(ctx: &LoginContext<'_>) -> Result<OAuthCredential, String> {
    let headers = [("Content-Type", "application/json")];
    let mut start_map = JsonMap::new();
    start_map.insert(
        "client_id".into(),
        JsonValue::String(oauth::CODEX_CLIENT_ID.into()),
    );
    let body = jsrt::json::stringify(&JsonValue::Object(start_map));

    let reply = codex_send(ctx, CODEX_DEVICE_USER_CODE_URL, &headers, body).await?;
    let auth = parse_codex_device_auth(&reply)?;

    ctx.interaction.notify(AuthEvent::DeviceCode {
        user_code: auth.user_code.clone(),
        verification_uri: CODEX_DEVICE_VERIFICATION_URI.into(),
        interval_seconds: Some(auth.interval),
        expires_in_seconds: Some(CODEX_DEVICE_TIMEOUT_SECONDS),
    });

    let mut poll_map = JsonMap::new();
    poll_map.insert(
        "device_auth_id".into(),
        JsonValue::String(auth.device_auth_id),
    );
    poll_map.insert("user_code".into(), JsonValue::String(auth.user_code));
    let poll_body = jsrt::json::stringify(&JsonValue::Object(poll_map));

    let (code, verifier) = poll_device_code_flow(
        ctx.env,
        Some(&ctx.signal),
        Some(auth.interval),
        Some(CODEX_DEVICE_TIMEOUT_SECONDS),
        false,
        || async {
            let reply = codex_send(ctx, CODEX_DEVICE_TOKEN_URL, &headers, poll_body.clone()).await?;
            parse_codex_device_poll(&reply)
        },
    )
    .await?;

    codex_exchange(ctx, &code, &verifier, CODEX_DEVICE_REDIRECT_URI).await
}

struct CopilotDeviceCode {
    device_code: String,
    user_code: String,
    verification_uri: String,
    interval: Option<f64>,
    expires_in: f64,
}

async fn prompt_copilot_enterprise(ctx: &LoginContext<'_>) -> Result<Option<String>, String> {
    let input = ctx
        .interaction
        .prompt(
            AuthPrompt::Text {
                message: "GitHub Enterprise URL/domain (blank for github.com)".into(),
                placeholder: Some("company.ghe.com".into()),
            },
            None,
        )
        .await?;
    if ctx.signal.aborted() {
        return Err(LOGIN_CANCELLED.into());
    }
    let enterprise = oauth::normalize_domain(&input);
    if !input.trim().is_empty() && enterprise.is_none() {
        return Err("Invalid GitHub Enterprise URL/domain".into());
    }
    Ok(enterprise)
}

fn parse_copilot_device_code(raw: &JsonValue) -> Result<CopilotDeviceCode, String> {
    if !raw.is_object() && !raw.is_array() {
        return Err("Invalid device code response".into());
    }
    let interval = match raw.get("interval") {
        None => Ok(None),
        Some(JsonValue::Number(num)) => Ok(num.as_f64()),
        Some(_) => Err(()),
    };
    let (
        Some(device_code),
        Some(user_code),
        Some(verification_uri),
        Ok(interval),
        Some(expires_in),
    ) = (
        raw.get("device_code").and_then(JsonValue::as_str),
        raw.get("user_code").and_then(JsonValue::as_str),
        raw.get("verification_uri").and_then(JsonValue::as_str),
        interval,
        raw.get("expires_in").and_then(JsonValue::as_f64),
    ) else {
        return Err("Invalid device code response fields".into());
    };

    let verification_uri = Url::parse(verification_uri)
        .ok()
        .filter(|url| matches!(url.scheme(), "https" | "http"))
        .ok_or("Untrusted verification_uri in device code response")?
        .to_string();

    Ok(CopilotDeviceCode {
        device_code: device_code.to_owned(),
        user_code: user_code.to_owned(),
        verification_uri,
        interval,
        expires_in,
    })
}

fn parse_copilot_poll(raw: &JsonValue) -> Poll<String> {
    if let Some(token) = raw.get("access_token").and_then(JsonValue::as_str) {
        return Poll::Complete(token.to_owned());
    }
    let Some(error) = raw.get("error").and_then(JsonValue::as_str) else {
        return Poll::Failed("Invalid device token response".into());
    };
    match error {
        "authorization_pending" => Poll::Pending,
        "slow_down" => Poll::SlowDown(raw.get("interval").and_then(JsonValue::as_f64)),
        _ => {
            let description = raw
                .get("error_description")
                .and_then(JsonValue::as_str)
                .filter(|detail| !detail.is_empty())
                .map_or(String::new(), |detail| format!(": {detail}"));
            Poll::Failed(format!("Device flow failed: {error}{description}"))
        }
    }
}

async fn enable_pending_copilot_models(
    ctx: &LoginContext<'_>,
    token: &str,
    base_url: &str,
    catalog: CopilotCatalog,
) -> Result<Vec<String>, String> {
    let mut available = catalog.available;
    if catalog.policy.is_empty() {
        return Ok(available);
    }
    ctx.interaction.notify(AuthEvent::Progress {
        message: "Enabling models...".into(),
    });
    for id in enable_copilot_models(ctx, token, base_url, &catalog.policy).await? {
        if !available.contains(&id) {
            available.push(id);
        }
    }
    Ok(available)
}

async fn login_copilot(ctx: &LoginContext<'_>) -> Result<OAuthCredential, String> {
    let enterprise = prompt_copilot_enterprise(ctx).await?;
    let domain = enterprise.as_deref().unwrap_or("github.com");
    let signal = Some(&ctx.signal);
    let form_headers = [
        ("Accept", "application/json"),
        ("Content-Type", "application/x-www-form-urlencoded"),
        ("User-Agent", "GitHubCopilotChat/0.35.0"),
    ];

    let raw = oauth::fetch_copilot_json(
        ctx.transport,
        "POST",
        &format!("https://{domain}/login/device/code"),
        &form_headers,
        form_urlencode(&[("client_id", COPILOT_CLIENT_ID), ("scope", "read:user")]),
        signal,
    )
    .await?;
    let device = parse_copilot_device_code(&raw)?;

    ctx.interaction.notify(AuthEvent::DeviceCode {
        user_code: device.user_code,
        verification_uri: device.verification_uri,
        interval_seconds: device.interval,
        expires_in_seconds: Some(device.expires_in),
    });

    let poll_body = form_urlencode(&[
        ("client_id", COPILOT_CLIENT_ID),
        ("device_code", &device.device_code),
        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
    ]);
    let token_url = format!("https://{domain}/login/oauth/access_token");

    let github_token = poll_device_code_flow(
        ctx.env,
        signal,
        device.interval,
        Some(device.expires_in),
        true,
        || async {
            let raw = oauth::fetch_copilot_json(
                ctx.transport,
                "POST",
                &token_url,
                &form_headers,
                poll_body.clone(),
                signal,
            )
            .await?;
            Ok(parse_copilot_poll(&raw))
        },
    )
    .await?;

    let mut credential =
        oauth::copilot_access_token(ctx.transport, &github_token, enterprise.as_deref(), signal)
            .await?;
    let base_url = oauth::copilot_base_url(Some(&credential.access), enterprise.as_deref());
    let catalog = fetch_copilot_models(ctx, &credential.access, &base_url).await?;
    let available =
        enable_pending_copilot_models(ctx, &credential.access, &base_url, catalog).await?;
    let available_json = available.into_iter().map(JsonValue::String).collect();
    credential
        .extra
        .insert("availableModelIds".into(), JsonValue::Array(available_json));
    Ok(credential)
}

/// `fetchWithRateLimitRetry` with the login policy (two retries within five seconds).
async fn send_with_rate_limit_retry(
    ctx: &LoginContext<'_>,
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> Result<Reply, SendError> {
    let env = ctx.env;
    let deadline = env.now_ms() + LOGIN_RETRY_BUDGET_MS;
    let mut retry = 0;

    loop {
        let reply = oauth::send(
            ctx.transport,
            method,
            url,
            headers,
            body.to_owned(),
            Some(&ctx.signal),
        )
        .await?;
        if reply.status != 429 || retry == LOGIN_RETRY_MAX {
            return Ok(reply);
        }

        let mut delay = 500.0 * f64::from(2u32.pow(retry));
        if let Some(retry_after) = reply
            .headers
            .get("retry-after")
            .filter(|val| !val.is_empty())
        {
            let seconds = jsrt::number::parse_float(retry_after);
            delay = if seconds.is_nan() {
                parse_http_date(retry_after).map_or(f64::NAN, |at| at as f64 - env.now_ms())
            } else {
                seconds * 1000.0
            };
            if !delay.is_finite() {
                return Ok(reply);
            }
        }

        let delay = delay.max(0.0);
        if delay >= deadline - env.now_ms() {
            return Ok(reply);
        }
        abortable_sleep(env, delay, Some(&ctx.signal), OPERATION_ABORTED)
            .await
            .map_err(|_| SendError::Aborted)?;
        retry += 1;
    }
}

async fn fetch_copilot_models(
    ctx: &LoginContext<'_>,
    token: &str,
    base_url: &str,
) -> Result<CopilotCatalog, String> {
    let bearer = format!("Bearer {token}");
    let mut headers = oauth::copilot_headers(&bearer);
    headers.push(("X-GitHub-Api-Version", oauth::COPILOT_API_VERSION));

    let reply =
        send_with_rate_limit_retry(ctx, "GET", &format!("{base_url}/models"), &headers, "")
            .await
            .map_err(|error| error.message())?;
    if !reply.ok() {
        return Err(format!(
            "{} {}: {}",
            reply.status,
            reply.status_text(),
            reply.text
        ));
    }

    let raw = parse_json(&reply.text).map_err(|error| format!("SyntaxError: {error}"))?;
    CopilotCatalog::parse(&raw, base_url == oauth::COPILOT_INDIVIDUAL_URL)
}

/// `enableGitHubCopilotModels`: best effort per model; a rate limit that outlasts retries stops
/// the batch.
async fn enable_copilot_models(
    ctx: &LoginContext<'_>,
    token: &str,
    base_url: &str,
    ids: &[String],
) -> Result<Vec<String>, String> {
    let bearer = format!("Bearer {token}");
    let mut headers = vec![
        ("Content-Type", "application/json"),
        ("Authorization", bearer.as_str()),
    ];
    headers.extend(oauth::COPILOT_HEADERS);
    headers.push(("openai-intent", "chat-policy"));
    headers.push(("x-interaction-type", "chat-policy"));

    let mut enabled = Vec::new();
    for id in ids {
        let url = format!("{base_url}/models/{id}/policy");
        let outcome =
            send_with_rate_limit_retry(ctx, "POST", &url, &headers, r#"{"state":"enabled"}"#).await;
        if handle_enable_reply(outcome, ctx, id, &mut enabled)? {
            break;
        }
    }
    Ok(enabled)
}

fn handle_enable_reply(
    outcome: Result<Reply, SendError>,
    ctx: &LoginContext<'_>,
    id: &str,
    enabled: &mut Vec<String>,
) -> Result<bool, String> {
    match outcome {
        Ok(reply) if reply.status == 429 => {
            if ctx.signal.aborted() {
                let status = reply.status;
                let reason = reply.status_text();
                return Err(format!("{status} {reason}: {}", reply.text));
            }
            Ok(true)
        }
        Ok(reply) if reply.ok() => {
            enabled.push(id.to_owned());
            Ok(false)
        }
        Ok(_) => Ok(false),
        Err(error) if ctx.signal.aborted() => Err(error.message()),
        Err(_) => Ok(false),
    }
}
