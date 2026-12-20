//! Discovery and the authorization flow (`oauth/discovery.ts`, `oauth/flow.ts`,
//! `oauth/provider.ts`): protected resource and authorization server metadata (with issuer
//! validation), dynamic client registration, PKCE S256, code exchange and refresh, and the
//! stateful provider over a per-server state store.

use super::store::ServerStore;
use super::OAuthError;
use super::parse_auth_metadata;
use super::parse_client_information;
use super::parse_resource_metadata;
use super::parse_tokens;
use crate::client::LATEST_PROTOCOL_VERSION;
use crate::net::HttpClient;
use ai_types::net::ProxyEnv;
use std::time::Duration;
use ultron_encoding::Url;
use ultron_http::Method;
use ultron_json::{JsonMap, JsonValue};

/// A blocking HTTP response: status and body text.
pub struct Fetched {
    pub status: u16,
    pub body: String,
}

/// How OAuth requests are sent: the default client, or one bounded by a timeout (refreshes).
#[derive(Clone, Default)]
pub struct Fetcher {
    pub timeout: Option<Duration>,
    /// The run's proxies (`None`: this process's environment).
    pub proxy: Option<ProxyEnv>,
}

impl Fetcher {
    fn client(&self) -> Result<HttpClient, OAuthError> {
        HttpClient::new(self.proxy.as_ref(), self.timeout)
            .map_err(|error| OAuthError::Network(format!("fetch failed: {error}")))
    }

    pub fn send(
        &self,
        method: Method,
        url: &str,
        headers: &[(&str, String)],
        body: Option<String>,
    ) -> Result<Fetched, OAuthError> {
        let header_pairs: Vec<(String, String)> = headers
            .iter()
            .map(|(name, value)| ((*name).to_string(), value.clone()))
            .collect();
        let response = self
            .client()?
            .send(method, url, &header_pairs, body.map(String::into_bytes), None)
            .map_err(|error| OAuthError::Network(format!("fetch failed: {error}")))?;
        let status = response.status();
        let text = response
            .text()
            .map_err(|error| OAuthError::Network(format!("fetch failed: {error}")))?;
        Ok(Fetched { status, body: text })
    }

    fn metadata(&self, url: &str, version: &str) -> Result<Fetched, OAuthError> {
        self.send(
            Method::Get,
            url,
            &[
                ("Accept", "application/json".into()),
                ("MCP-Protocol-Version", version.into()),
            ],
            None,
        )
    }
}

fn is_ok(status: u16) -> bool {
    (200..300).contains(&status)
}

/// 4xx and 502 mean "not here", so discovery tries the next candidate URL.
fn discovery_miss(status: u16) -> bool {
    (400..500).contains(&status) || status == 502
}

/// The path for `/.well-known/<kind><path>`; empty for the root path.
fn path_suffix(path: &str) -> &str {
    path.strip_suffix('/').unwrap_or(path)
}

fn origin(url: &Url) -> String {
    url.origin()
}

fn parse_url(text: &str) -> Result<Url, OAuthError> {
    Url::parse(text).map_err(|_| OAuthError::Other(format!("Invalid URL: {text}")))
}

/// `response.json()`: a body that is not JSON fails.
fn json_body(fetched: &Fetched) -> Result<JsonValue, OAuthError> {
    ultron_json::parse(&fetched.body).map_err(|error| OAuthError::Other(error.to_string()))
}

pub fn discover_resource_metadata(
    server_url: &str,
    resource_metadata_url: Option<&str>,
    fetch: &Fetcher,
) -> Result<JsonValue, OAuthError> {
    let server = parse_url(server_url)?;
    let url = match resource_metadata_url {
        Some(url) => url.to_string(),
        None => format!(
            "{}/.well-known/oauth-protected-resource{}",
            origin(&server),
            path_suffix(server.path())
        ),
    };
    let mut response = fetch.metadata(&url, LATEST_PROTOCOL_VERSION)?;
    if resource_metadata_url.is_none() && server.path() != "/" && discovery_miss(response.status) {
        response = fetch.metadata(
            &format!("{}/.well-known/oauth-protected-resource", origin(&server)),
            LATEST_PROTOCOL_VERSION,
        )?;
    }
    if !is_ok(response.status) {
        return Err(OAuthError::Other(format!(
            "HTTP {} loading OAuth protected resource metadata",
            response.status
        )));
    }
    parse_resource_metadata(&json_body(&response)?).map_err(OAuthError::Other)
}

/// `buildAuthorizationServerDiscoveryUrls`.
pub fn auth_discovery_urls(issuer_url: &str) -> Result<Vec<String>, OAuthError> {
    let issuer = parse_url(issuer_url)?;
    let path = path_suffix(issuer.path());
    let server_origin = origin(&issuer);
    let mut urls = vec![
        format!("{server_origin}/.well-known/oauth-authorization-server{path}"),
        format!("{server_origin}/.well-known/openid-configuration{path}"),
    ];
    if !path.is_empty() {
        urls.push(format!("{server_origin}{path}/.well-known/openid-configuration"));
    }
    Ok(urls)
}

/// `discoverAuthorizationServerMetadata`: the first candidate that answers; its issuer must be
/// the server's.
pub fn discover_auth_metadata(
    issuer_url: &str,
    fetch: &Fetcher,
    skip_issuer_validation: bool,
) -> Result<Option<JsonValue>, OAuthError> {
    for url in auth_discovery_urls(issuer_url)? {
        let response = fetch.metadata(&url, LATEST_PROTOCOL_VERSION)?;
        if !is_ok(response.status) {
            if discovery_miss(response.status) {
                continue;
            }
            let shown = Url::parse(&url).map_or(url.clone(), |parsed| parsed.to_string());
            return Err(OAuthError::Other(format!(
                "HTTP {} loading authorization server metadata from {shown}",
                response.status
            )));
        }
        let metadata = parse_auth_metadata(&json_body(&response)?).map_err(OAuthError::Other)?;
        if !skip_issuer_validation {
            let trim = |text: &str| text.strip_suffix('/').unwrap_or(text).to_string();
            let issuer = metadata
                .get("issuer")
                .and_then(JsonValue::as_str)
                .unwrap_or_default();
            if trim(issuer) != trim(issuer_url) {
                return Err(issuer_mismatch(issuer_url, Some(issuer)));
            }
        }
        return Ok(Some(metadata));
    }
    Ok(None)
}

/// `OAuthIssuerMismatchError`.
pub fn issuer_mismatch(expected: &str, received: Option<&str>) -> OAuthError {
    let received = received.map_or_else(
        || "none".to_string(),
        |text| JsonValue::String(text.into()).to_string(),
    );
    OAuthError::Refused(format!(
        "OAuth issuer mismatch: expected {}, received {received}",
        JsonValue::String(expected.into())
    ))
}

/// What discovery found (`OAuthServerInfo`, saved as `OAuthDiscoveryState`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ServerInfo {
    pub authorization_server_url: String,
    pub metadata: Option<JsonValue>,
    pub resource_metadata: Option<JsonValue>,
}

impl ServerInfo {
    /// The discovery state as stored: `{authorizationServerUrl, authorizationServerMetadata?,
    /// resourceMetadata?}`.
    fn state(&self, resource_metadata_url: Option<&str>) -> JsonValue {
        let mut state = JsonMap::new();
        state.insert(
            "authorizationServerUrl".into(),
            JsonValue::String(self.authorization_server_url.clone()),
        );
        if let Some(metadata) = &self.metadata {
            state.insert("authorizationServerMetadata".into(), metadata.clone());
        }
        if let Some(resource) = &self.resource_metadata {
            state.insert("resourceMetadata".into(), resource.clone());
        }
        if let Some(url) = resource_metadata_url {
            state.insert("resourceMetadataUrl".into(), JsonValue::String(url.into()));
        }
        JsonValue::Object(state)
    }
}

fn fetch_explicit_auth_server_info(
    url: &str,
    fetch: &Fetcher,
    resource_metadata: Option<JsonValue>,
) -> Result<ServerInfo, OAuthError> {
    let response = fetch.metadata(url, LATEST_PROTOCOL_VERSION)?;
    if !is_ok(response.status) {
        return Err(OAuthError::Other(format!(
            "HTTP {} loading authorization server metadata from {url}",
            response.status
        )));
    }
    let metadata = parse_auth_metadata(&json_body(&response)?).map_err(OAuthError::Other)?;
    let issuer = metadata
        .get("issuer")
        .and_then(JsonValue::as_str)
        .unwrap_or_default()
        .into();
    Ok(ServerInfo {
        authorization_server_url: issuer,
        metadata: Some(metadata),
        resource_metadata,
    })
}

pub fn discover_oauth_server_info(
    server_url: &str,
    resource_metadata_url: Option<&str>,
    authorization_server_metadata_url: Option<&str>,
    fetch: &Fetcher,
    skip_issuer_validation: bool,
) -> Result<ServerInfo, OAuthError> {
    let resource_metadata =
        match discover_resource_metadata(server_url, resource_metadata_url, fetch) {
            Ok(metadata) => Some(metadata),
            Err(OAuthError::Network(message)) => return Err(OAuthError::Network(message)),
            Err(_) => None,
        };
    if let Some(url) = authorization_server_metadata_url {
        return fetch_explicit_auth_server_info(url, fetch, resource_metadata);
    }

    let auth_url = match resource_metadata
        .as_ref()
        .and_then(|meta| meta.get("authorization_servers"))
        .and_then(|list| list.get_index(0))
        .and_then(JsonValue::as_str)
    {
        Some(url) => url.to_string(),
        None => format!("{}/", origin(&parse_url(server_url)?)),
    };
    Ok(ServerInfo {
        metadata: discover_auth_metadata(&auth_url, fetch, skip_issuer_validation)?,
        authorization_server_url: auth_url,
        resource_metadata,
    })
}

/// `selectResource`: the protected resource for the server URL, which must be at or above it.
pub fn select_resource(
    server_url: &str,
    metadata: Option<&JsonValue>,
) -> Result<Option<String>, OAuthError> {
    let Some(metadata) = metadata else {
        return Ok(None);
    };
    let resource = metadata
        .get("resource")
        .and_then(JsonValue::as_str)
        .unwrap_or_default();
    let mut requested = parse_url(server_url)?;
    requested.set_fragment(None);
    let configured = parse_url(resource)?;
    let mismatch = || {
        OAuthError::Other(format!(
            "Protected resource {resource} does not match MCP server {requested}"
        ))
    };
    if origin(&requested) != origin(&configured) {
        return Err(mismatch());
    }
    let with_slash = |path: &str| {
        if path.ends_with('/') {
            path.to_string()
        } else {
            format!("{path}/")
        }
    };
    if !with_slash(requested.path()).starts_with(&with_slash(configured.path())) {
        return Err(mismatch());
    }
    Ok(Some(resource.to_string()))
}

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1")
}

/// Credentials go to https endpoints only, except on loopback.
pub fn secure_endpoint(value: &str) -> Result<Url, OAuthError> {
    let url = parse_url(value)?;
    if url.scheme() != "https" && !is_loopback_host(url.host_str().unwrap_or_default()) {
        return Err(OAuthError::Refused(format!(
            "Refusing to send OAuth credentials to non-HTTPS endpoint {url}"
        )));
    }
    Ok(url)
}

/// The default stateful provider for one exact MCP server URL.
pub struct Provider<'a> {
    pub redirect_url: String,
    pub client_metadata: JsonMap,
    server_url: String,
    configured_client: Option<JsonValue>,
    store: &'a ServerStore,
    on_redirect: Box<dyn Fn(&str) + 'a>,
    now: fn() -> i64,
}

/// `String(new URL(value))`.
pub fn normalized_url(value: &str) -> String {
    Url::parse(value).map_or_else(|_| value.to_string(), |url| url.to_string())
}

impl<'a> Provider<'a> {
    pub fn new(
        server_url: &str,
        redirect_url: &str,
        client_name: &str,
        client_id: Option<&str>,
        client_secret: Option<&str>,
        store: &'a ServerStore,
        on_redirect: Box<dyn Fn(&str) + 'a>,
    ) -> Self {
        let mut client_metadata = JsonMap::new();
        client_metadata.insert("client_name".into(), JsonValue::from(client_name));
        client_metadata.insert(
            "redirect_uris".into(),
            JsonValue::Array(vec![JsonValue::from(redirect_url)]),
        );
        client_metadata.insert(
            "grant_types".into(),
            JsonValue::Array(vec![
                JsonValue::from("authorization_code"),
                JsonValue::from("refresh_token"),
            ]),
        );
        client_metadata.insert(
            "response_types".into(),
            JsonValue::Array(vec![JsonValue::from("code")]),
        );
        let auth_method = if client_secret.is_some() {
            "client_secret_post"
        } else {
            "none"
        };
        client_metadata.insert(
            "token_endpoint_auth_method".into(),
            JsonValue::from(auth_method),
        );

        let configured_client = client_id.map(|id| {
            let mut client = JsonMap::new();
            client.insert("client_id".into(), JsonValue::from(id));
            if let Some(secret) = client_secret {
                client.insert("client_secret".into(), JsonValue::from(secret));
            }
            JsonValue::Object(client)
        });

        Self {
            redirect_url: redirect_url.to_string(),
            client_metadata,
            server_url: normalized_url(server_url),
            configured_client,
            store,
            on_redirect,
            now: jsrt::date::now_ms,
        }
    }

    /// Stored state for another server URL is ignored, so credentials never leak across servers.
    fn of_this_server(&self, state: Option<JsonValue>) -> JsonMap {
        match state {
            Some(JsonValue::Object(map))
                if map.get("serverUrl").and_then(JsonValue::as_str) == Some(&self.server_url) =>
            {
                map
            }
            _ => {
                let mut fresh = JsonMap::new();
                fresh.insert("serverUrl".into(), JsonValue::String(self.server_url.clone()));
                fresh
            }
        }
    }

    fn load(&self) -> Result<JsonMap, OAuthError> {
        Ok(self.of_this_server(self.store.load()?))
    }

    /// One read-modify-write under the file lock: another process's write in between is kept.
    fn update(&self, change: impl FnOnce(&mut JsonMap)) -> Result<(), OAuthError> {
        self.store.update(|state| {
            let mut state = self.of_this_server(state);
            change(&mut state);
            Some(JsonValue::Object(state))
        })
    }

    pub fn state(&self) -> Result<String, OAuthError> {
        if let Some(existing) = self
            .load()?
            .get("oauthState")
            .and_then(JsonValue::as_str)
            .filter(|text| !text.is_empty())
        {
            return Ok(existing.to_string());
        }
        let mut bytes = [0u8; 32];
        ultron_hash::fill_random(&mut bytes);
        let state = ultron_hash::hex(&bytes);
        self.update(|map| {
            map.insert("oauthState".into(), JsonValue::from(state.as_str()));
        })?;
        Ok(state)
    }

    pub fn client_information(&self) -> Result<Option<JsonValue>, OAuthError> {
        if let Some(client) = &self.configured_client {
            return Ok(Some(client.clone()));
        }
        Ok(self.load()?.get("clientInformation").cloned())
    }

    fn save_client_information(&self, information: &JsonValue) -> Result<(), OAuthError> {
        if self.configured_client.is_some() {
            return Ok(());
        }
        self.update(|map| {
            map.insert("clientInformation".into(), information.clone());
        })
    }

    pub fn tokens(&self) -> Result<Option<JsonValue>, OAuthError> {
        Ok(self.load()?.get("tokens").cloned())
    }

    fn save_tokens(&self, tokens: &JsonValue) -> Result<(), OAuthError> {
        let expires_at = tokens
            .get("expires_in")
            .and_then(JsonValue::as_f64)
            .map(|seconds| (self.now)() + (seconds * 1000.0) as i64);
        self.update(|map| {
            map.insert("tokens".into(), tokens.clone());
            match expires_at {
                Some(timestamp) => {
                    map.insert("tokensExpireAt".into(), JsonValue::from(timestamp));
                }
                None => {
                    map.remove("tokensExpireAt");
                }
            }
        })
    }

    fn save_code_verifier(&self, verifier: &str) -> Result<(), OAuthError> {
        self.update(|map| {
            map.insert("codeVerifier".into(), JsonValue::from(verifier));
        })
    }

    fn code_verifier(&self) -> Result<String, OAuthError> {
        self.load()?
            .get("codeVerifier")
            .and_then(JsonValue::as_str)
            .filter(|text| !text.is_empty())
            .map(String::from)
            .ok_or_else(|| OAuthError::Other("No OAuth PKCE code verifier is stored".into()))
    }

    /// `invalidateCredentials`.
    pub fn invalidate(&self, kind: &str) -> Result<(), OAuthError> {
        self.update(|map| {
            if matches!(kind, "all" | "client") {
                map.remove("clientInformation");
            }
            if matches!(kind, "all" | "tokens") {
                map.remove("tokens");
                map.remove("tokensExpireAt");
            }
            if matches!(kind, "all" | "verifier") {
                map.remove("codeVerifier");
            }
            if matches!(kind, "all" | "discovery") {
                map.remove("discovery");
            }
            if kind == "all" {
                map.remove("oauthState");
            }
        })
    }

    fn discovery_state(&self) -> Result<Option<JsonValue>, OAuthError> {
        Ok(self.load()?.get("discovery").cloned())
    }

    fn save_discovery_state(&self, discovery: JsonValue) -> Result<(), OAuthError> {
        self.update(|map| {
            map.insert("discovery".into(), discovery);
        })
    }
}

/// `OAuthFlowOptions`.
#[derive(Clone, Default)]
pub struct FlowOptions {
    pub server_url: String,
    pub authorization_code: Option<String>,
    pub iss: Option<String>,
    pub scope: Option<String>,
    pub resource_metadata_url: Option<String>,
    pub auth_metadata_url: Option<String>,
    pub skip_issuer_validation: bool,
    pub skip_refresh: bool,
    pub fetch: Fetcher,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlowResult {
    Authorized,
    Redirect,
}

fn hinted_client_auth_method(information: &JsonValue, supported: &[String]) -> Option<&'static str> {
    let hinted = information
        .get("token_endpoint_auth_method")
        .and_then(JsonValue::as_str)?;
    let method = ["client_secret_basic", "client_secret_post", "none"]
        .into_iter()
        .find(|candidate| *candidate == hinted)?;
    (supported.is_empty() || supported.iter().any(|item| item == method)).then_some(method)
}

fn select_client_auth_method(information: &JsonValue, supported: &[String]) -> &'static str {
    if let Some(method) = hinted_client_auth_method(information, supported) {
        return method;
    }
    let secret = information
        .get("client_secret")
        .and_then(JsonValue::as_str)
        .is_some_and(|text| !text.is_empty());
    let has = |method: &str| supported.iter().any(|item| item == method);
    if supported.is_empty() {
        return if secret { "client_secret_basic" } else { "none" };
    }
    if secret && has("client_secret_basic") {
        return "client_secret_basic";
    }
    if secret && has("client_secret_post") {
        return "client_secret_post";
    }
    if has("none") {
        return "none";
    }
    if secret { "client_secret_post" } else { "none" }
}

fn string_list(value: Option<&JsonValue>) -> Vec<String> {
    value
        .and_then(JsonValue::as_array)
        .map_or_else(Default::default, |items| {
            items
                .iter()
                .filter_map(JsonValue::as_str)
                .map(String::from)
                .collect()
        })
}

fn set_param(params: &mut Vec<(String, String)>, key: &str, value: &str) {
    match params.iter_mut().find(|(name, _)| name == key) {
        Some(entry) => entry.1 = value.to_string(),
        None => params.push((key.into(), value.into())),
    }
}

fn apply_client_auth(
    client: &JsonValue,
    supported: &[String],
    headers: &mut Vec<(&'static str, String)>,
    params: &mut Vec<(String, String)>,
) -> Result<(), OAuthError> {
    let client_id = client
        .get("client_id")
        .and_then(JsonValue::as_str)
        .unwrap_or_default();
    match select_client_auth_method(client, supported) {
        "client_secret_basic" => {
            let secret = client
                .get("client_secret")
                .and_then(JsonValue::as_str)
                .unwrap_or_default();
            if secret.is_empty() {
                let msg = "client_secret_basic requires a client secret";
                return Err(OAuthError::Other(msg.into()));
            }
            let encoded = jsrt::base64::encode(format!("{client_id}:{secret}"));
            headers.push(("Authorization", format!("Basic {encoded}")));
        }
        method => {
            set_param(params, "client_id", client_id);
            if method == "client_secret_post"
                && let Some(secret) = client
                    .get("client_secret")
                    .and_then(JsonValue::as_str)
                    .filter(|text| !text.is_empty())
            {
                set_param(params, "client_secret", secret);
            }
        }
    }
    Ok(())
}

fn parse_token_endpoint_response(response: &Fetched) -> Result<JsonValue, OAuthError> {
    let value = ultron_json::parse(&response.body).ok();
    if let Some(error) = value
        .as_ref()
        .and_then(|obj| obj.get("error"))
        .and_then(JsonValue::as_str)
    {
        let message = value
            .as_ref()
            .and_then(|obj| obj.get("error_description"))
            .and_then(JsonValue::as_str)
            .filter(|desc| !desc.is_empty())
            .unwrap_or(error);
        return Err(OAuthError::OAuth {
            code: error.into(),
            message: message.into(),
        });
    }
    if !is_ok(response.status) {
        return Err(OAuthError::OAuth {
            code: "server_error".into(),
            message: format!("HTTP {}: {}", response.status, response.body),
        });
    }
    parse_tokens(&value.unwrap_or(JsonValue::Null)).map_err(OAuthError::Other)
}

/// A token endpoint request (`tokenRequest`): OAuth errors are read from the body before the
/// status.
fn token_request(
    authorization_server_url: &str,
    metadata: Option<&JsonValue>,
    client: &JsonValue,
    resource: Option<&str>,
    mut params: Vec<(String, String)>,
    fetch: &Fetcher,
) -> Result<JsonValue, OAuthError> {
    let endpoint = match metadata
        .and_then(|meta| meta.get("token_endpoint"))
        .and_then(JsonValue::as_str)
    {
        Some(endpoint) => endpoint.to_string(),
        None => parse_url(authorization_server_url)?
            .join("/token")
            .map_err(|error| OAuthError::Other(error.to_string()))?
            .to_string(),
    };
    let url = secure_endpoint(&endpoint)?;
    if let Some(resource) = resource {
        set_param(&mut params, "resource", resource);
    }

    let mut headers = vec![
        ("Accept", "application/json".to_string()),
        (
            "content-type",
            "application/x-www-form-urlencoded".to_string(),
        ),
    ];
    let supported = metadata
        .map_or_else(Default::default, |meta| string_list(meta.get("token_endpoint_auth_methods_supported")));
    apply_client_auth(client, &supported, &mut headers, &mut params)?;

    let pairs: Vec<(&str, &str)> = params
        .iter()
        .map(|(key, val)| (key.as_str(), val.as_str()))
        .collect();
    let body = ai_auth::oauth_flow::form_urlencode(&pairs);
    let url_string = url.to_string();
    let response = fetch.send(Method::Post, &url_string, &headers, Some(body))?;
    parse_token_endpoint_response(&response)
}

/// `registerClient`: dynamic client registration.
fn register_client(
    authorization_server_url: &str,
    metadata: Option<&JsonValue>,
    client_metadata: &JsonMap,
    scope: Option<&str>,
    fetch: &Fetcher,
) -> Result<JsonValue, OAuthError> {
    let endpoint = metadata
        .and_then(|meta| meta.get("registration_endpoint"))
        .and_then(JsonValue::as_str);
    if metadata.is_some() && endpoint.is_none() {
        return Err(OAuthError::Other(
            "Authorization server does not support dynamic client registration".into(),
        ));
    }
    let url = match endpoint {
        Some(endpoint) => endpoint.to_string(),
        None => parse_url(authorization_server_url)?
            .join("/register")
            .map_err(|error| OAuthError::Other(error.to_string()))?
            .to_string(),
    };

    let mut body = client_metadata.clone();
    if let Some(scope) = scope.filter(|text| !text.is_empty()) {
        body.insert("scope".into(), JsonValue::from(scope));
    }
    let response = fetch.send(
        Method::Post,
        &url,
        &[
            ("Accept", "application/json".into()),
            ("content-type", "application/json".into()),
        ],
        Some(JsonValue::Object(body).to_string()),
    )?;
    if !is_ok(response.status) {
        return Err(OAuthError::Refused(format!(
            "OAuth dynamic client registration failed with status {}: {}",
            response.status, response.body
        )));
    }
    parse_client_information(&json_body(&response)?).map_err(OAuthError::Other)
}

fn validate_authorization_metadata(metadata: &JsonValue) -> Result<(), OAuthError> {
    if !string_list(metadata.get("response_types_supported"))
        .iter()
        .any(|kind| kind == "code")
    {
        return Err(OAuthError::Other(
            "Authorization server does not support authorization codes".into(),
        ));
    }
    if metadata
        .get("code_challenge_methods_supported")
        .is_some_and(JsonValue::is_array)
        && !string_list(metadata.get("code_challenge_methods_supported"))
            .iter()
            .any(|method| method == "S256")
    {
        return Err(OAuthError::Other(
            "Authorization server does not support PKCE S256".into(),
        ));
    }
    Ok(())
}

fn auth_endpoint_url(issuer_url: &str, metadata: Option<&JsonValue>) -> Result<Url, OAuthError> {
    match metadata
        .and_then(|meta| meta.get("authorization_endpoint"))
        .and_then(JsonValue::as_str)
    {
        Some(endpoint) => parse_url(endpoint),
        None => parse_url(issuer_url)?
            .join("/authorize")
            .map_err(|error| OAuthError::Other(error.to_string())),
    }
}

fn apply_optional_auth_params(
    pairs: &mut Vec<(String, String)>,
    state: Option<&str>,
    scope: Option<&str>,
    resource: Option<&str>,
) {
    if let Some(state) = state.filter(|text| !text.is_empty()) {
        set_param(pairs, "state", state);
    }
    if let Some(scope) = scope.filter(|text| !text.is_empty()) {
        set_param(pairs, "scope", scope);
        if scope.split_whitespace().any(|word| word == "offline_access") {
            set_param(pairs, "prompt", "consent");
        }
    }
    if let Some(resource) = resource {
        set_param(pairs, "resource", resource);
    }
}

/// `startAuthorization`: the authorization URL (PKCE S256) and the code verifier.
fn start_authorization(
    authorization_server_url: &str,
    metadata: Option<&JsonValue>,
    client: &JsonValue,
    redirect_url: &str,
    scope: Option<&str>,
    state: Option<&str>,
    resource: Option<&str>,
) -> Result<(String, String), OAuthError> {
    if let Some(metadata) = metadata {
        validate_authorization_metadata(metadata)?;
    }
    let mut url = auth_endpoint_url(authorization_server_url, metadata)?;
    let (verifier, challenge) = ai_auth::oauth_flow::generate_pkce();
    let mut pairs: Vec<(String, String)> = url.query_pairs();

    set_param(&mut pairs, "response_type", "code");
    set_param(
        &mut pairs,
        "client_id",
        client
            .get("client_id")
            .and_then(JsonValue::as_str)
            .unwrap_or_default(),
    );
    set_param(&mut pairs, "code_challenge", &challenge);
    set_param(&mut pairs, "code_challenge_method", "S256");
    set_param(&mut pairs, "redirect_uri", redirect_url);
    apply_optional_auth_params(&mut pairs, state, scope, resource);

    let encoded_query = ultron_encoding::encode_query_pairs(&pairs);
    url.set_query(Some(&encoded_query));
    Ok((url.to_string(), verifier))
}

/// `withScope`: a response without `scope` grants the requested one.
fn with_scope(mut tokens: JsonValue, scope: Option<&str>) -> JsonValue {
    if tokens.get("scope").is_none()
        && let Some(scope) = scope.filter(|text| !text.is_empty())
        && let Some(map) = tokens.as_object_mut()
    {
        map.insert("scope".into(), JsonValue::from(scope));
    }
    tokens
}

/// `stepUpScope`: the challenged scopes plus the ones granted so far.
pub fn step_up_scope(granted: Option<&str>, challenged: Option<&str>) -> Option<String> {
    let challenged = challenged.filter(|text| !text.is_empty())?;
    let mut scopes: Vec<&str> = Vec::new();
    for scope in granted
        .into_iter()
        .chain([challenged])
        .flat_map(str::split_whitespace)
    {
        if !scopes.contains(&scope) {
            scopes.push(scope);
        }
    }
    Some(scopes.join(" "))
}

fn discover_or_cached_server(
    provider: &Provider<'_>,
    options: &FlowOptions,
) -> Result<ServerInfo, OAuthError> {
    let metadata_url = options
        .auth_metadata_url
        .as_deref()
        .map(secure_endpoint)
        .transpose()?
        .map(|url| url.to_string());
    let cached = if metadata_url.is_some() {
        None
    } else {
        provider.discovery_state()?
    };

    let discovered = match cached
        .as_ref()
        .and_then(|obj| obj.get("authorizationServerUrl"))
        .and_then(JsonValue::as_str)
    {
        Some(url) => {
            let cached = cached.as_ref().unwrap_or(&JsonValue::Null);
            let metadata = match cached.get("authorizationServerMetadata") {
                Some(meta) => Some(meta.clone()),
                None => discover_auth_metadata(url, &options.fetch, options.skip_issuer_validation)?,
            };
            ServerInfo {
                authorization_server_url: url.to_string(),
                metadata,
                resource_metadata: cached.get("resourceMetadata").cloned(),
            }
        }
        None => discover_oauth_server_info(
            &options.server_url,
            options.resource_metadata_url.as_deref(),
            metadata_url.as_deref(),
            &options.fetch,
            options.skip_issuer_validation,
        )?,
    };
    if metadata_url.is_none() {
        provider.save_discovery_state(discovered.state(options.resource_metadata_url.as_deref()))?;
    }
    Ok(discovered)
}

fn resolve_or_register_client(
    provider: &Provider<'_>,
    options: &FlowOptions,
    discovered: &ServerInfo,
    scope: Option<&str>,
) -> Result<JsonValue, OAuthError> {
    if let Some(client) = provider.client_information()? {
        return Ok(client);
    }
    if options.authorization_code.is_some() {
        return Err(OAuthError::Other(
            "OAuth client information is missing during code exchange".into(),
        ));
    }
    let client = register_client(
        &discovered.authorization_server_url,
        discovered.metadata.as_ref(),
        &provider.client_metadata,
        scope,
        &options.fetch,
    )?;
    provider.save_client_information(&client)?;
    Ok(client)
}

fn exchange_authorization_code(
    provider: &Provider<'_>,
    options: &FlowOptions,
    discovered: &ServerInfo,
    client: &JsonValue,
    resource: Option<&str>,
    scope: Option<&str>,
    code: &str,
) -> Result<FlowResult, OAuthError> {
    let metadata = discovered.metadata.as_ref();
    if let Some(metadata) = metadata
        && (options.iss.is_some()
            || metadata
                .get("authorization_response_iss_parameter_supported")
                .and_then(JsonValue::as_bool)
                == Some(true))
    {
        let issuer = metadata
            .get("issuer")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        if options.iss.as_deref() != Some(issuer) {
            return Err(issuer_mismatch(issuer, options.iss.as_deref()));
        }
    }

    let verifier = provider.code_verifier()?;
    let tokens = token_request(
        &discovered.authorization_server_url,
        metadata,
        client,
        resource,
        vec![
            ("grant_type".into(), "authorization_code".into()),
            ("code".into(), code.to_string()),
            ("code_verifier".into(), verifier),
            ("redirect_uri".into(), provider.redirect_url.clone()),
        ],
        &options.fetch,
    )?;
    provider.save_tokens(&with_scope(tokens, scope))?;
    Ok(FlowResult::Authorized)
}

fn merge_refreshed_tokens(refresh_token: &str, tokens: JsonValue) -> JsonValue {
    let mut merged = JsonMap::new();
    merged.insert("refresh_token".into(), JsonValue::from(refresh_token));
    if let JsonValue::Object(tokens) = tokens {
        for (key, val) in tokens {
            merged.insert(key, val);
        }
    }
    JsonValue::Object(merged)
}

fn try_refresh_tokens(
    provider: &Provider<'_>,
    options: &FlowOptions,
    discovered: &ServerInfo,
    client: &JsonValue,
    resource: Option<&str>,
) -> Result<bool, OAuthError> {
    let existing = if options.skip_refresh {
        None
    } else {
        provider.tokens()?
    };
    let Some(refresh_token) = existing
        .as_ref()
        .and_then(|obj| obj.get("refresh_token"))
        .and_then(JsonValue::as_str)
    else {
        return Ok(false);
    };

    let refreshed = token_request(
        &discovered.authorization_server_url,
        discovered.metadata.as_ref(),
        client,
        resource,
        vec![
            ("grant_type".into(), "refresh_token".into()),
            ("refresh_token".into(), refresh_token.into()),
        ],
        &options.fetch,
    );
    match refreshed {
        Ok(tokens) => {
            let merged = merge_refreshed_tokens(refresh_token, tokens);
            let granted = existing
                .as_ref()
                .and_then(|obj| obj.get("scope"))
                .and_then(JsonValue::as_str);
            provider.save_tokens(&with_scope(merged, granted))?;
            Ok(true)
        }
        Err(error @ OAuthError::Refused(_)) => Err(error),
        Err(OAuthError::OAuth { code, message }) if code != "server_error" => {
            Err(OAuthError::OAuth { code, message })
        }
        Err(_) => Ok(false),
    }
}

fn run_flow(provider: &Provider<'_>, options: &FlowOptions) -> Result<FlowResult, OAuthError> {
    let discovered = discover_or_cached_server(provider, options)?;
    let metadata = discovered.metadata.as_ref();
    let resource = select_resource(&options.server_url, discovered.resource_metadata.as_ref())?;
    let resource_scopes = discovered
        .resource_metadata
        .as_ref()
        .map(|meta| string_list(meta.get("scopes_supported")).join(" "));
    let scope = [
        options.scope.clone(),
        resource_scopes,
        provider
            .client_metadata
            .get("scope")
            .and_then(JsonValue::as_str)
            .map(String::from),
    ]
    .into_iter()
    .flatten()
    .find(|text| !text.is_empty());

    let client = resolve_or_register_client(provider, options, &discovered, scope.as_deref())?;
    if let Some(code) = &options.authorization_code {
        return exchange_authorization_code(
            provider,
            options,
            &discovered,
            &client,
            resource.as_deref(),
            scope.as_deref(),
            code,
        );
    }
    if try_refresh_tokens(provider, options, &discovered, &client, resource.as_deref())? {
        return Ok(FlowResult::Authorized);
    }

    let state = provider.state()?;
    let (url, verifier) = start_authorization(
        &discovered.authorization_server_url,
        metadata,
        &client,
        &provider.redirect_url,
        scope.as_deref(),
        Some(&state),
        resource.as_deref(),
    )?;
    provider.save_code_verifier(&verifier)?;
    (provider.on_redirect)(&url);
    Ok(FlowResult::Redirect)
}

/// `authorizeMcp`: the flow, retried once without the client (`invalid_client`) or the tokens
/// (`invalid_grant`).
pub fn authorize(provider: &Provider<'_>, options: &FlowOptions) -> Result<FlowResult, OAuthError> {
    match run_flow(provider, options) {
        Err(OAuthError::OAuth { code, .. })
            if code == "invalid_client" || code == "unauthorized_client" =>
        {
            provider.invalidate("all")?;
            run_flow(provider, options)
        }
        Err(OAuthError::OAuth { code, .. }) if code == "invalid_grant" => {
            provider.invalidate("tokens")?;
            run_flow(provider, options)
        }
        other => other,
    }
}
