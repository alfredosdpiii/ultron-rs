//! Radius gateway OAuth (`auth/oauth/radius.ts`, `providers/radius-config.ts`): a browser login
//! with PKCE and a loopback callback server (or a pasted redirect URL), or a device-code login;
//! tokens come from the gateway's `/v1/oauth/token`.

use std::sync::Arc;

use ai_types::http::{AbortSignal, BoxFuture, HttpRequest, Transport, cancelled, is_aborted};
use ultron_async::channel::{OneshotReceiver, OneshotSender, oneshot_channel};
use ultron_async::{AsyncTcpListener, AsyncTcpStream};
use ultron_encoding::Url;
use ultron_hash::uuid_v4;
use ultron_json::{JsonMap, JsonValue, parse as parse_json};

use crate::auth::{
    AuthEvent, AuthInteraction, AuthPrompt, ModelAuth, OAuthAuth, OAuthCredential, SelectOption,
};
use crate::oauth_flow::{
    CANCEL_MESSAGE, Clock, ClockLoginEnv, Either, FetchError, Poll, TextResponse,
    api_key_model_auth, fetch_text, form_urlencode, generate_pkce, oauth_callback_host,
    oauth_error_html, oauth_success_html, poll_device_code_flow, read_http_head,
    resolve_bind_addr, select_two, start_browser_auth_prompt,
};

const CALLBACK_PORT: u16 = 1456;
const CALLBACK_PATH: &str = "/oauth/callback";
const CALLBACK_HOST: &str = "127.0.0.1";
const TOKEN_EXPIRY_SKEW_MS: f64 = 60_000.0;
const CLIENT_ID: &str = "pi-gateway";
const SCOPE: &str = "gateway offline_access";
const DEVICE_CODE_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// `createRadiusOAuth`.
pub struct RadiusOAuth {
    pub name: String,
    pub gateway: String,
    pub transport: Arc<dyn Transport>,
    pub clock: Clock,
    /// The loopback port the browser login's callback server listens on (`1456`, the registered
    /// redirect URI); `0` lets the OS pick a free port.
    pub callback_port: u16,
}

impl RadiusOAuth {
    pub fn new(name: &str, gateway: &str, transport: Arc<dyn Transport>, clock: Clock) -> Self {
        RadiusOAuth {
            name: name.into(),
            gateway: config::radius::normalize_radius_gateway_url(gateway),
            transport,
            clock,
            callback_port: CALLBACK_PORT,
        }
    }

    /// The same login with its callback server on `port` (`0`: any free port).
    pub fn with_callback_port(mut self, port: u16) -> Self {
        self.callback_port = port;
        self
    }

    fn url(&self, path: &str) -> String {
        Url::parse(&self.gateway)
            .and_then(|base| base.join(path))
            .map_or_else(|_| format!("{}{path}", self.gateway), |url| url.to_string())
    }
}

/// An OAuth error response (`OAuthResponseError`).
struct OAuthResponseError {
    oauth_error: Option<String>,
    message: String,
}

enum TokenError {
    Response(OAuthResponseError),
    Other(String),
}

impl TokenError {
    fn message(self) -> String {
        match self {
            Self::Response(err) => err.message,
            Self::Other(msg) => msg,
        }
    }
}

fn read_oauth_error(response: &TextResponse, message: &str) -> OAuthResponseError {
    let (oauth_error, description) = parse_error_fields(&response.text);
    let detail = match (&oauth_error, &description) {
        (Some(error), Some(desc)) if !error.is_empty() && !desc.is_empty() => {
            format!("{error}: {desc}")
        }
        (Some(error), _) if !error.is_empty() => error.clone(),
        (_, Some(desc)) if !desc.is_empty() => desc.clone(),
        _ => response.status.to_string(),
    };

    OAuthResponseError {
        oauth_error,
        message: format!("{message}: {detail}"),
    }
}

fn parse_error_fields(text: &str) -> (Option<String>, Option<String>) {
    if text.is_empty() {
        return (None, None);
    }
    let Ok(data) = parse_json(text) else {
        return (None, Some(text.to_string()));
    };
    let oauth_error = data
        .get("error")
        .and_then(JsonValue::as_str)
        .map(str::to_string);
    let description = data
        .get("error_description")
        .and_then(JsonValue::as_str)
        .map(str::to_string);
    (oauth_error, description)
}

fn parse_json_body(text: &str) -> Result<JsonValue, String> {
    parse_json(text).map_err(|_| {
        jsrt::json::parse(text)
            .err()
            .unwrap_or_else(|| "Invalid JSON".into())
    })
}

fn cancelled_or(error: FetchError, signal: Option<&AbortSignal>) -> String {
    if is_aborted(signal) {
        CANCEL_MESSAGE.into()
    } else {
        error.message()
    }
}

struct RadiusDeviceAuth {
    device_code: String,
    user_code: String,
    uri: String,
    interval: Option<f64>,
    expires_in: f64,
}

fn parse_device_auth(response: &TextResponse) -> Result<RadiusDeviceAuth, String> {
    if !response.ok() {
        return Err(
            read_oauth_error(response, "Radius OAuth device authorization failed").message,
        );
    }

    let data = parse_json_body(&response.text)?;
    let text = |key: &str| {
        data.get(key)
            .and_then(JsonValue::as_str)
            .filter(|raw| !raw.is_empty())
            .map(str::to_string)
    };
    let expires_in = data
        .get("expires_in")
        .and_then(JsonValue::as_f64)
        .filter(|number| *number != 0.0);

    let (Some(device_code), Some(user_code), Some(uri), Some(expires_in)) = (
        text("device_code"),
        text("user_code"),
        text("verification_uri"),
        expires_in,
    ) else {
        return Err("Radius OAuth device authorization response is missing required fields".into());
    };

    Ok(RadiusDeviceAuth {
        device_code,
        user_code,
        uri,
        interval: data.get("interval").and_then(JsonValue::as_f64),
        expires_in,
    })
}

fn map_device_poll_result(
    result: Result<OAuthCredential, TokenError>,
) -> Result<Poll<OAuthCredential>, String> {
    match result {
        Ok(credential) => Ok(Poll::Complete(credential)),
        Err(TokenError::Other(message)) => Err(message),
        Err(TokenError::Response(error)) => match error.oauth_error.as_deref() {
            Some("authorization_pending") => Ok(Poll::Pending),
            Some("slow_down") => Ok(Poll::SlowDown(None)),
            Some("expired_token") => Ok(Poll::Failed("Device authorization expired.".into())),
            Some("access_denied") => Ok(Poll::Failed("Device authorization was denied.".into())),
            _ => Err(error.message),
        },
    }
}

enum BrowserOutcome {
    Code(String),
    Denied,
    Manual(Result<String, String>),
    Aborted,
}

fn extract_browser_code(
    outcome: BrowserOutcome,
    state: &str,
    signal: Option<&AbortSignal>,
) -> Result<String, String> {
    let code = match outcome {
        BrowserOutcome::Code(code) => Some(code),
        BrowserOutcome::Denied | BrowserOutcome::Aborted => None,
        BrowserOutcome::Manual(_) if is_aborted(signal) => None,
        BrowserOutcome::Manual(input) => {
            let input = input?;
            let (code, parsed_state) = parse_authorization_input(&input);
            if parsed_state.as_ref().is_some_and(|parsed| *parsed != state) {
                return Err("OAuth state mismatch".into());
            }
            code
        }
    };

    code.ok_or_else(|| {
        if is_aborted(signal) {
            CANCEL_MESSAGE.into()
        } else {
            "OAuth callback did not complete.".into()
        }
    })
}

impl RadiusOAuth {
    async fn request_token(
        &self,
        fields: &[(&str, &str)],
        signal: Option<&AbortSignal>,
    ) -> Result<OAuthCredential, TokenError> {
        let request = HttpRequest {
            method: "POST".into(),
            url: self.url("/v1/oauth/token"),
            headers: [
                ("accept".to_string(), "application/json".to_string()),
                (
                    "content-type".to_string(),
                    "application/x-www-form-urlencoded".to_string(),
                ),
            ]
            .into_iter()
            .collect(),
            body: form_urlencode(fields),
        };

        let response = fetch_text(self.transport.as_ref(), request, signal, None)
            .await
            .map_err(|error| TokenError::Other(cancelled_or(error, signal)))?;
        if !response.ok() {
            return Err(TokenError::Response(read_oauth_error(
                &response,
                "Radius OAuth token request failed",
            )));
        }

        let data = parse_json_body(&response.text).map_err(TokenError::Other)?;
        let mut extra = JsonMap::new();
        if let Some(scope) = data.get("scope").filter(|val| !val.is_null()) {
            extra.insert("scope".into(), scope.clone());
        }

        let text = |key: &str| {
            data.get(key)
                .and_then(JsonValue::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let expires_in = data
            .get("expires_in")
            .and_then(JsonValue::as_f64)
            .unwrap_or(f64::NAN);

        Ok(OAuthCredential {
            access: text("access_token"),
            refresh: text("refresh_token"),
            expires: (self.clock)() as f64 + expires_in * 1000.0 - TOKEN_EXPIRY_SKEW_MS,
            extra,
        })
    }

    async fn login_with_device_code(
        &self,
        interaction: &dyn AuthInteraction,
    ) -> Result<OAuthCredential, String> {
        let signal_owned = interaction.signal();
        let signal = signal_owned.as_ref();
        let request = HttpRequest {
            method: "POST".into(),
            url: self.url("/v1/oauth/device"),
            headers: [
                ("accept".to_string(), "application/json".to_string()),
                (
                    "content-type".to_string(),
                    "application/x-www-form-urlencoded".to_string(),
                ),
            ]
            .into_iter()
            .collect(),
            body: form_urlencode(&[("client_id", CLIENT_ID), ("scope", SCOPE)]),
        };

        let response = fetch_text(self.transport.as_ref(), request, signal, None)
            .await
            .map_err(|error| cancelled_or(error, signal))?;
        let auth = parse_device_auth(&response)?;

        interaction.notify(AuthEvent::DeviceCode {
            user_code: auth.user_code,
            verification_uri: auth.uri,
            interval_seconds: auth.interval,
            expires_in_seconds: Some(auth.expires_in),
        });

        poll_device_code_flow(
            &ClockLoginEnv(self.clock),
            signal,
            auth.interval,
            Some(auth.expires_in),
            false,
            || self.poll_device_token(&auth.device_code, signal),
        )
        .await
    }

    async fn poll_device_token(
        &self,
        device_code: &str,
        signal: Option<&AbortSignal>,
    ) -> Result<Poll<OAuthCredential>, String> {
        let fields = [
            ("grant_type", DEVICE_CODE_GRANT_TYPE),
            ("client_id", CLIENT_ID),
            ("device_code", device_code),
        ];
        let result = self.request_token(&fields, signal).await;
        map_device_poll_result(result)
    }

    async fn load_discovery(&self, signal: Option<&AbortSignal>) -> Result<String, String> {
        let request = HttpRequest {
            method: "GET".into(),
            url: self.url("/v1/oauth"),
            headers: [("accept".to_string(), "application/json".to_string())]
                .into_iter()
                .collect(),
            body: String::new(),
        };

        let response = fetch_text(self.transport.as_ref(), request, signal, None)
            .await
            .map_err(|error| error.message())?;
        if !response.ok() {
            return Err(format!(
                "Could not load Radius OAuth config from {}: {} {}",
                self.gateway, response.status, response.text
            ));
        }

        let discovery = parse_json_body(&response.text)?;
        discovery
            .get("authorizationEndpoint")
            .and_then(JsonValue::as_str)
            .map(str::to_string)
            .ok_or_else(|| format!("Invalid Radius OAuth config from {}", self.gateway))
    }

    async fn login_with_browser(
        &self,
        endpoint: &str,
        interaction: &dyn AuthInteraction,
    ) -> Result<OAuthCredential, String> {
        let signal_owned = interaction.signal();
        let signal = signal_owned.as_ref();
        let (verifier, challenge) = generate_pkce();
        let state = uuid_v4();
        let server = CallbackServer::start(&state, self.callback_port);
        let redirect_uri = format!("http://{CALLBACK_HOST}:{}{CALLBACK_PATH}", server.port);
        let redirect_uri = redirect_uri.as_str();

        let mut authorize =
            Url::parse(endpoint).map_err(|_| format!("Invalid URL: {endpoint}"))?;
        authorize.set_query(Some(&form_urlencode(&[
            ("response_type", "code"),
            ("client_id", CLIENT_ID),
            ("redirect_uri", redirect_uri),
            ("scope", SCOPE),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("handoff", "url"),
            ("state", &state),
        ])));

        let instructions = concat!(
            "Continue in your browser. If the browser is on another machine, ",
            "paste the final redirect URL here.",
        );
        let (manual_abort, mut manual) = start_browser_auth_prompt(
            interaction,
            format!("Listening for OAuth callback on {redirect_uri}"),
            authorize.to_string(),
            instructions,
            redirect_uri.into(),
        );

        let mut receiver = server.receiver;
        let outcome = match select_two(
            select_two(&mut receiver, manual.as_mut()),
            cancelled(signal),
        )
        .await
        {
            Either::First(Either::First(Some(Some(code)))) => BrowserOutcome::Code(code),
            Either::First(Either::First(Some(None))) => BrowserOutcome::Denied,
            Either::First(Either::First(None)) => BrowserOutcome::Manual(manual.as_mut().await),
            Either::First(Either::Second(input)) => BrowserOutcome::Manual(input),
            Either::Second(()) => BrowserOutcome::Aborted,
        };

        manual_abort.abort();
        if let Some(stop) = server.stop {
            let _ = stop.send(());
        }

        let code = extract_browser_code(outcome, &state, signal)?;
        self.request_token(
            &[
                ("grant_type", "authorization_code"),
                ("client_id", CLIENT_ID),
                ("redirect_uri", redirect_uri),
                ("code", &code),
                ("code_verifier", &verifier),
            ],
            signal,
        )
        .await
        .map_err(TokenError::message)
    }
}

/// `parseAuthorizationInput`: a pasted redirect URL, its query string, or the bare code.
pub fn parse_authorization_input(input: &str) -> (Option<String>, Option<String>) {
    let value = input.trim();
    if value.is_empty() {
        return (None, None);
    }

    let query_value = |pairs: &[(String, String)], key: &str| {
        pairs
            .iter()
            .find(|(pair_key, _)| pair_key == key)
            .map(|(_, val)| val.clone())
    };

    if let Ok(url) = Url::parse(value) {
        let pairs = url.query_pairs();
        return (query_value(&pairs, "code"), query_value(&pairs, "state"));
    }

    if value.contains("code=") {
        let query = match value.find('?') {
            Some(index) => &value[index + 1..],
            None => value,
        };
        let pairs = Url::parse(&format!("http://x/?{query}"))
            .map_or_else(|_| Vec::new(), |url| url.query_pairs());
        return (query_value(&pairs, "code"), query_value(&pairs, "state"));
    }

    (Some(value.to_string()), None)
}

/// The loopback callback server: `receiver` yields the code, `None` when the provider denied, or
/// closes when the port could not be bound.
struct CallbackServer {
    receiver: OneshotReceiver<Option<String>>,
    stop: Option<OneshotSender<()>>,
    /// The port it listens on (the requested one when it could not bind).
    port: u16,
}

fn evaluate_callback_request(
    base: &str,
    target: &str,
    expected_state: &str,
) -> (u16, String, Option<Option<String>>) {
    let Ok(url) = Url::parse(base).and_then(|parsed_base| parsed_base.join(target)) else {
        return (404, oauth_error_html("Callback route not found.", None), None);
    };
    if url.path() != CALLBACK_PATH {
        return (404, oauth_error_html("Callback route not found.", None), None);
    }

    let param = |key: &str| {
        url.query_pairs()
            .into_iter()
            .find(|(pair_key, _)| pair_key == key)
            .map(|(_, val)| val)
    };
    if param("state").as_deref() != Some(expected_state) {
        return (400, oauth_error_html("OAuth state mismatch.", None), None);
    }
    if let Some(error) = param("error") {
        let message = param("error_description").unwrap_or(error);
        return (400, oauth_error_html(&message, None), Some(None));
    }
    if let Some(code) = param("code") {
        return (
            200,
            oauth_success_html("Signed in to Radius. You may now close this page."),
            Some(Some(code)),
        );
    }

    (400, oauth_error_html("Missing authorization code.", None), None)
}

async fn serve_callback_connection(
    socket: AsyncTcpStream,
    base: &str,
    expected_state: &str,
) -> Option<Option<String>> {
    let head = read_http_head(&socket).await;
    let target = head.split_whitespace().nth(1).unwrap_or("/");
    let (status, html, result) = evaluate_callback_request(base, target, expected_state);
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        _ => "Not Found",
    };

    let len = html.len();
    let response = format!(
        concat!(
            "HTTP/1.1 {} {}\r\n",
            "content-type: text/html; charset=utf-8\r\n",
            "content-length: {}\r\n",
            "connection: close\r\n\r\n{}",
        ),
        status, reason, len, html
    );
    let _ = socket.write_all(response.as_bytes()).await;
    let _ = socket.shutdown();
    result
}

impl CallbackServer {
    fn start(expected_state: &str, port: u16) -> Self {
        let (sender, receiver) = oneshot_channel();
        let host = oauth_callback_host();
        let listener = resolve_bind_addr(&host, port)
            .ok()
            .and_then(|addr| AsyncTcpListener::bind(addr).ok());
        let Some(listener) = listener else {
            drop(sender);
            return CallbackServer {
                receiver,
                stop: None,
                port,
            };
        };

        let bound_port = listener.local_addr().map_or(port, |addr| addr.port());
        let base = format!("http://{CALLBACK_HOST}:{bound_port}{CALLBACK_PATH}");
        let (stop, stopped) = oneshot_channel::<()>();
        let state = expected_state.to_string();

        drop(ultron_async::spawn(run_radius_callback_loop(
            listener,
            stopped,
            Some(sender),
            base,
            state,
        )));

        CallbackServer {
            receiver,
            stop: Some(stop),
            port: bound_port,
        }
    }
}

async fn run_radius_callback_loop(
    listener: AsyncTcpListener,
    mut stopped: OneshotReceiver<()>,
    mut sender: Option<OneshotSender<Option<String>>>,
    base: String,
    state: String,
) {
    loop {
        let accepted = match select_two(listener.accept(), &mut stopped).await {
            Either::First(accepted) => accepted,
            Either::Second(_) => return,
        };
        let Ok(socket) = accepted else {
            continue;
        };
        let Some(result) = serve_callback_connection(socket, &base, &state).await else {
            continue;
        };
        if let Some(tx) = sender.take() {
            let _ = tx.send(result);
        }
    }
}

impl RadiusOAuth {
    async fn prompt_and_login(
        &self,
        interaction: &dyn AuthInteraction,
    ) -> Result<OAuthCredential, String> {
        let device_label = concat!(
            "Sign in with device code ",
            "(when signing in from another device)",
        );
        let options = vec![
            SelectOption {
                id: "browser".into(),
                label: "Sign in with browser (recommended)".into(),
                description: None,
            },
            SelectOption {
                id: "device-code".into(),
                label: device_label.into(),
                description: None,
            },
        ];
        let prompt = AuthPrompt::Select {
            message: format!("Sign in to {}:", self.name),
            options,
        };
        let method = interaction.prompt(prompt, None).await?;

        match method.as_str() {
            "device-code" => self.login_with_device_code(interaction).await,
            "browser" => {
                let signal = interaction.signal();
                let endpoint = self.load_discovery(signal.as_ref()).await?;
                self.login_with_browser(&endpoint, interaction).await
            }
            other => Err(format!("Unknown {} sign-in method: {other}", self.name)),
        }
    }
}

impl OAuthAuth for RadiusOAuth {
    fn name(&self) -> &str {
        &self.name
    }

    fn login<'a>(
        &'a self,
        interaction: &'a dyn AuthInteraction,
    ) -> BoxFuture<'a, Result<OAuthCredential, String>> {
        Box::pin(self.prompt_and_login(interaction))
    }

    fn refresh<'a>(
        &'a self,
        credential: &'a OAuthCredential,
        signal: Option<AbortSignal>,
    ) -> BoxFuture<'a, Result<OAuthCredential, String>> {
        Box::pin(async move {
            self.request_token(
                &[
                    ("grant_type", "refresh_token"),
                    ("client_id", CLIENT_ID),
                    ("refresh_token", &credential.refresh),
                ],
                signal.as_ref(),
            )
            .await
            .map_err(TokenError::message)
        })
    }

    fn to_auth(&self, credential: &OAuthCredential) -> Result<ModelAuth, String> {
        api_key_model_auth(credential)
    }
}
