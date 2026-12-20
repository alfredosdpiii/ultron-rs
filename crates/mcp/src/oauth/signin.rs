//! Sign-in and the connections' auth (`extensions/mcp/oauth.ts`): `/mcp login` runs the
//! authorization code flow against a loopback callback (or a redirect URL the user pastes); a
//! connection's [`OAuthAuth`] sends the stored access token, refreshes it when it is about to
//! expire or after a 401, and otherwise reports that sign-in is needed.

use super::callback::{Callback, CallbackServer, PageRenderer};
use super::flow::{Fetcher, FlowOptions, FlowResult, Provider, authorize, step_up_scope};
use super::store::ServerStore;
use super::{Challenge, OAuthError, parse_www_authenticate};
use crate::CancelToken;
use crate::http::{AuthProvider, Unauthorized, http_failure};
use crate::jsonrpc::Error;
use ai_types::net::ProxyEnv;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;
use ultron_encoding::Url;
use ultron_json::JsonValue;

const CALLBACK_HOST: &str = "127.0.0.1";
const CALLBACK_PATH: &str = "/callback";
/// Redirect URI for refreshes when none is stored; refreshing never redirects the user.
const FALLBACK_REDIRECT_URL: &str = "http://127.0.0.1/callback";
/// Access tokens this close to expiry are refreshed before they are sent.
const REFRESH_SKEW_MS: i64 = 30_000;
/// Bounds each request of a refresh.
const REFRESH_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// `APP_NAME`: the client name of dynamic client registrations.
pub const APP_NAME: &str = "ultron";

/// `McpOAuthSettings` (the server's `oauth` config, the client secret already resolved).
#[derive(Clone, Debug, Default)]
pub struct OAuthSettings {
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub callback_port: Option<u16>,
    pub callback_url: Option<String>,
    pub scope: Option<String>,
    pub client_name: Option<String>,
    pub auth_server_metadata_url: Option<String>,
    /// The proxies the sign-in's and refreshes' requests go through (the connection's: the run's
    /// environment).
    pub proxy: Option<ProxyEnv>,
}

/// Where the loopback callback listens and the redirect URI it serves.
struct CallbackSettings {
    host: String,
    redirect_host: String,
    port: Option<u16>,
    path: String,
    /// The exact redirect URI, when the port is fixed.
    fixed_redirect_url: Option<String>,
}

fn format_url_with_port(url: &Url, port: u16) -> String {
    let host = url.host_str().unwrap_or(CALLBACK_HOST);
    format!("{}://{host}:{port}{}", url.scheme(), url.path())
}

fn callback_settings(settings: &OAuthSettings) -> CallbackSettings {
    let configured = settings.callback_url.clone();
    let url = configured
        .as_deref()
        .and_then(|raw| Url::parse(raw).ok())
        .unwrap_or_else(|| {
            Url::parse(&format!("http://{CALLBACK_HOST}{CALLBACK_PATH}")).expect("valid URL")
        });

    let address = url
        .host_str()
        .unwrap_or(CALLBACK_HOST)
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();

    let explicit_port = url.port();
    let port = explicit_port.or(settings.callback_port);
    let fixed_redirect_url = match (explicit_port, port) {
        (Some(_), _) => configured,
        (None, Some(port)) => Some(format_url_with_port(&url, port)),
        _ => None,
    };

    CallbackSettings {
        host: if address == "localhost" || address == CALLBACK_HOST {
            ai_auth::oauth_flow::oauth_callback_host()
        } else {
            address.clone()
        },
        redirect_host: address,
        port,
        path: url.path().to_string(),
        fixed_redirect_url,
    }
}

/// Scopes of all lists, each once.
fn merge_scopes(scopes: &[Option<&str>]) -> Option<String> {
    let mut merged: Vec<&str> = Vec::new();
    for scope in scopes.iter().flatten().flat_map(|text| text.split_whitespace()) {
        if !merged.contains(&scope) {
            merged.push(scope);
        }
    }
    (!merged.is_empty()).then(|| merged.join(" "))
}

fn registered_redirect_urls(client: Option<&JsonValue>) -> Vec<String> {
    client
        .and_then(|obj| obj.get("redirect_uris"))
        .and_then(JsonValue::as_array)
        .map_or_else(Default::default, |uris| {
            uris.iter()
                .filter_map(JsonValue::as_str)
                .map(String::from)
                .collect()
        })
}

fn build_provider<'a>(
    server_url: &str,
    store: &'a ServerStore,
    settings: &OAuthSettings,
    redirect_url: &str,
    on_redirect: Box<dyn Fn(&str) + 'a>,
) -> Provider<'a> {
    Provider::new(
        server_url,
        redirect_url,
        settings.client_name.as_deref().unwrap_or(APP_NAME),
        settings.client_id.as_deref(),
        settings.client_secret.as_deref(),
        store,
        on_redirect,
    )
}

/// How a sign-in reaches the user (`McpSignInPrompt`).
pub trait SignInPrompt: Sync {
    /// Show the authorization URL to the user and open it in a browser.
    fn show_authorization_url(&self, url: &str);
    /// Ask for the redirect URL from the browser's address bar, for when the browser cannot reach
    /// the loopback callback. Cancelled once the callback arrives; `None` or blank when the user
    /// cancels.
    fn prompt_for_redirect_url(&self, cancel: &CancelToken) -> Option<String>;
}

fn response_from_redirect_url(
    input: &str,
    state: &str,
) -> Result<(String, Option<String>), OAuthError> {
    let url = Url::parse(input.trim()).map_err(|_| {
        OAuthError::Other("Expected the full redirect URL from the browser address bar".into())
    })?;
    let query: HashMap<String, String> = url.query_pairs().into_iter().collect();
    if let Some(error) = query.get("error") {
        return Err(OAuthError::Other(
            query.get("error_description").unwrap_or(error).clone(),
        ));
    }
    if query.get("state").map(String::as_str) != Some(state) {
        return Err(OAuthError::Other(
            "The redirect URL belongs to a different sign-in".into(),
        ));
    }
    let code = query
        .get("code")
        .filter(|text| !text.is_empty())
        .ok_or_else(|| {
            OAuthError::Other("The redirect URL does not contain an authorization code".into())
        })?;
    Ok((code.clone(), query.get("iss").cloned()))
}

/// The browser's callback or a pasted redirect URL, whichever comes first.
fn wait_for_response(
    callback: &CallbackServer,
    state: &str,
    prompt: &dyn SignInPrompt,
) -> Result<(String, Option<String>), OAuthError> {
    let from_browser = callback.wait_for_callback(state)?;
    let cancel = CancelToken::new();
    let (tx, rx) = mpsc::channel::<Result<(String, Option<String>), OAuthError>>();

    std::thread::scope(|scope| {
        let browser_tx = tx.clone();
        let browser = scope.spawn(move || {
            let outcome = from_browser.recv();
            drop(browser_tx.send(outcome.map(|Callback { code, iss, .. }| (code, iss))));
        });

        let user_cancel = cancel.clone();
        let user = scope.spawn(move || {
            let answer = prompt.prompt_for_redirect_url(&user_cancel);
            if user_cancel.is_cancelled() {
                return;
            }
            let outcome = match answer.filter(|text| !text.trim().is_empty()) {
                None => Err(OAuthError::Cancelled),
                Some(answer) => response_from_redirect_url(&answer, state),
            };
            drop(tx.send(outcome));
        });

        let first = rx
            .recv()
            .unwrap_or_else(|_| Err(OAuthError::Other("OAuth callback server closed".into())));
        cancel.cancel(None);
        callback.close();
        drop(user.join());
        drop(browser.join());
        first
    })
}

/// Listens on `port`, or on a free port when it is taken and not `required`.
fn listen_for_callback(
    settings: &CallbackSettings,
    port: Option<u16>,
    required: bool,
) -> Result<CallbackServer, OAuthError> {
    let render: PageRenderer = Arc::new(|page| match page {
        None => ai_auth::oauth_flow::oauth_success_html(
            "Signed in to the MCP server. You may now close this page.",
        ),
        Some((message, details)) => ai_auth::oauth_flow::oauth_error_html(message, details),
    });
    let listen = |bind_port: u16| {
        CallbackServer::listen(
            &settings.host,
            &settings.redirect_host,
            bind_port,
            &settings.path,
            render.clone(),
        )
    };
    match listen(port.unwrap_or(0)) {
        Ok(server) => Ok(server),
        Err(error) if required || port.is_none() => Err(error),
        Err(_) => listen(0),
    }
}

fn reset_sign_in_state(
    store: &ServerStore,
    stored: &Option<JsonValue>,
    settings: &OAuthSettings,
    registered: &[String],
    redirect_url: &str,
) -> Result<(), OAuthError> {
    let Some(JsonValue::Object(_)) = stored else {
        return Ok(());
    };
    store.update(|current| {
        let Some(JsonValue::Object(mut next)) = current else {
            return None;
        };
        next.remove("oauthState");
        if settings.client_id.is_none() && !registered.iter().any(|item| item == redirect_url) {
            next.remove("clientInformation");
            next.remove("tokens");
            next.remove("tokensExpireAt");
        }
        Some(JsonValue::Object(next))
    })
}

fn sign_in_scope(
    stored: Option<&JsonValue>,
    settings: &OAuthSettings,
    challenge: Option<&Challenge>,
    step_up: bool,
) -> Option<String> {
    let granted = stored
        .and_then(|obj| obj.get("tokens"))
        .and_then(|tokens| tokens.get("scope"))
        .and_then(JsonValue::as_str);
    let challenged = challenge.and_then(|item| item.scope.as_deref());
    if step_up {
        merge_scopes(&[
            settings.scope.as_deref(),
            step_up_scope(granted, challenged).as_deref(),
        ])
    } else {
        merge_scopes(&[settings.scope.as_deref(), challenged])
    }
}

struct SignInRequest<'a> {
    server_url: &'a str,
    store: &'a ServerStore,
    stored: Option<&'a JsonValue>,
    settings: &'a OAuthSettings,
    challenge: Option<&'a Challenge>,
    step_up: bool,
    redirect_url: &'a str,
}

fn run_sign_in_flow(
    req: &SignInRequest<'_>,
    callback: &CallbackServer,
    prompt: &dyn SignInPrompt,
) -> Result<(), OAuthError> {
    let authorization_url: Mutex<Option<String>> = Mutex::new(None);
    let provider = build_provider(
        req.server_url,
        req.store,
        req.settings,
        req.redirect_url,
        Box::new(|url: &str| {
            *jsrt::sync::lock(&authorization_url) = Some(url.to_string());
        }),
    );
    let flow = FlowOptions {
        server_url: req.server_url.to_string(),
        resource_metadata_url: req
            .challenge
            .and_then(|item| item.resource_metadata_url.clone()),
        auth_metadata_url: req.settings.auth_server_metadata_url.clone(),
        scope: sign_in_scope(req.stored, req.settings, req.challenge, req.step_up),
        skip_refresh: req.step_up,
        fetch: Fetcher {
            timeout: None,
            proxy: req.settings.proxy.clone(),
        },
        ..FlowOptions::default()
    };
    if authorize(&provider, &flow)? == FlowResult::Authorized {
        return Ok(());
    }

    let url = jsrt::sync::lock(&authorization_url)
        .clone()
        .ok_or_else(|| OAuthError::Other("OAuth flow did not produce an authorization URL".into()))?;
    let state = provider.state()?;
    prompt.show_authorization_url(&url);
    let (code, iss) = wait_for_response(callback, &state, prompt)?;
    authorize(
        &provider,
        &FlowOptions {
            authorization_code: Some(code),
            iss,
            skip_refresh: false,
            ..flow
        },
    )
    .map(drop)
}

/// `signInMcpServer`: the stored refresh token when it still works, else the browser flow. Tokens
/// go to `store`.
pub fn sign_in(
    server_url: &str,
    store: &ServerStore,
    settings: &OAuthSettings,
    challenge: Option<&Challenge>,
    prompt: &dyn SignInPrompt,
) -> Result<(), OAuthError> {
    let stored = store.load()?;
    let step_up = challenge.and_then(|item| item.error.as_deref()) == Some("insufficient_scope");
    let callback_options = callback_settings(settings);
    let registered =
        registered_redirect_urls(stored.as_ref().and_then(|obj| obj.get("clientInformation")));
    let preferred_port = callback_options.port.or_else(|| {
        registered
            .first()
            .and_then(|raw| Url::parse(raw).ok())
            .and_then(|url| url.port())
    });

    let callback = listen_for_callback(
        &callback_options,
        preferred_port,
        callback_options.port.is_some(),
    )?;
    let redirect_url = callback_options
        .fixed_redirect_url
        .unwrap_or_else(|| callback.redirect_url.clone());
    let req = SignInRequest {
        server_url,
        store,
        stored: stored.as_ref(),
        settings,
        challenge,
        step_up,
        redirect_url: &redirect_url,
    };
    let result = reset_sign_in_state(store, &stored, settings, &registered, &redirect_url)
        .and_then(|()| run_sign_in_flow(&req, &callback, prompt));
    callback.close();
    result
}

/// An OAuth failure as the transport's error: sign-in needed is
/// `McpOAuthAuthorizationRequiredError`.
fn transport_error(error: OAuthError) -> Error {
    match error {
        OAuthError::AuthorizationRequired => http_failure(
            crate::jsonrpc::HttpErrorKind::OAuthAuthorizationRequired,
            401,
            OAuthError::AuthorizationRequired.to_string(),
            "",
        ),
        OAuthError::Network(message) => {
            http_failure(crate::jsonrpc::HttpErrorKind::Network, 0, message, "")
        }
        other => Error::Other(other.to_string()),
    }
}

/// The auth of a connection to an OAuth server (`createMcpAuthProvider`): the stored access token,
/// refreshed when it is about to expire or after a 401 (once per stale token across this process
/// and, through the store's refresh lock, across processes); a 403 asking for more scope, or a
/// refresh that is not possible, needs sign-in.
pub struct OAuthAuth {
    server_url: String,
    store: ServerStore,
    /// Read only when a refresh is needed, so a secret that fails to resolve fails the refresh,
    /// not the connection.
    settings: Box<dyn Fn() -> Result<OAuthSettings, String> + Send + Sync>,
    challenge: Arc<Mutex<Option<Challenge>>>,
}

impl OAuthAuth {
    pub fn new(
        server_url: &str,
        store: ServerStore,
        settings: Box<dyn Fn() -> Result<OAuthSettings, String> + Send + Sync>,
        challenge: Arc<Mutex<Option<Challenge>>>,
    ) -> Self {
        Self {
            server_url: server_url.to_string(),
            store,
            settings,
            challenge,
        }
    }

    fn run_refresh(
        &self,
        stale: Option<&str>,
        challenge: Option<&Challenge>,
    ) -> Result<(), OAuthError> {
        let state = self.store.load()?;
        let current = state
            .as_ref()
            .and_then(|obj| obj.get("tokens"))
            .and_then(|tokens| tokens.get("access_token"))
            .and_then(JsonValue::as_str);
        if current != stale {
            return Ok(());
        }
        if state
            .as_ref()
            .and_then(|obj| obj.get("tokens"))
            .and_then(|tokens| tokens.get("refresh_token"))
            .and_then(JsonValue::as_str)
            .is_none()
        {
            return Err(OAuthError::AuthorizationRequired);
        }

        let settings = (self.settings)().map_err(OAuthError::Other)?;
        let redirect_url = callback_settings(&settings)
            .fixed_redirect_url
            .or_else(|| {
                registered_redirect_urls(
                    state.as_ref().and_then(|obj| obj.get("clientInformation")),
                )
                .into_iter()
                .next()
            })
            .unwrap_or_else(|| FALLBACK_REDIRECT_URL.into());

        let provider = build_provider(
            &self.server_url,
            &self.store,
            &settings,
            &redirect_url,
            Box::new(|_| {}),
        );
        let options = FlowOptions {
            server_url: self.server_url.clone(),
            resource_metadata_url: challenge.and_then(|item| item.resource_metadata_url.clone()),
            auth_metadata_url: settings.auth_server_metadata_url.clone(),
            scope: challenge.and_then(|item| item.scope.clone()),
            fetch: Fetcher {
                timeout: Some(REFRESH_REQUEST_TIMEOUT),
                proxy: settings.proxy.clone(),
            },
            ..FlowOptions::default()
        };
        if authorize(&provider, &options)? == FlowResult::Redirect {
            return Err(OAuthError::AuthorizationRequired);
        }
        Ok(())
    }

    /// Replace `stale`, the access token that expired or was rejected.
    fn refresh(&self, stale: Option<&str>, challenge: Option<&Challenge>) -> Result<(), OAuthError> {
        self.store
            .with_refresh_lock(|| self.run_refresh(stale, challenge))
    }
}

fn access_token_of(state: &Option<JsonValue>) -> Option<String> {
    state
        .as_ref()
        .and_then(|obj| obj.get("tokens"))
        .and_then(|tokens| tokens.get("access_token"))
        .and_then(JsonValue::as_str)
        .map(String::from)
}

fn is_token_expired(state: &Option<JsonValue>) -> bool {
    state
        .as_ref()
        .and_then(|obj| obj.get("tokensExpireAt"))
        .and_then(JsonValue::as_i64)
        .is_some_and(|at| at - REFRESH_SKEW_MS <= jsrt::date::now_ms())
}

fn has_refresh_token(state: &Option<JsonValue>) -> bool {
    state
        .as_ref()
        .and_then(|obj| obj.get("tokens"))
        .and_then(|tokens| tokens.get("refresh_token"))
        .and_then(JsonValue::as_str)
        .is_some()
}

impl AuthProvider for OAuthAuth {
    fn token(&self) -> Result<Option<String>, Error> {
        let state = self.store.load().map_err(transport_error)?;
        let token = access_token_of(&state);

        if !is_token_expired(&state) || !has_refresh_token(&state) {
            return Ok(token);
        }

        drop(self.refresh(token.as_deref(), None));
        Ok(access_token_of(&self.store.load().map_err(transport_error)?))
    }

    fn on_unauthorized(&self, context: &Unauthorized) -> Result<(), Error> {
        let challenge = parse_www_authenticate(context.challenge.as_deref());
        *jsrt::sync::lock(&self.challenge) = Some(challenge.clone());
        if challenge.error.as_deref() == Some("insufficient_scope") {
            return Err(transport_error(OAuthError::AuthorizationRequired));
        }
        self.refresh(context.token.as_deref(), Some(&challenge))
            .map_err(transport_error)
    }

    fn refreshes(&self) -> bool {
        true
    }
}

/// The auth of a server with `auth.provider`: the provider's current key, read for every request.
pub struct TokenAuth {
    pub provider: String,
    pub token: crate::connection::ProviderToken,
}

impl AuthProvider for TokenAuth {
    fn token(&self) -> Result<Option<String>, Error> {
        Ok((self.token)(&self.provider))
    }
}
