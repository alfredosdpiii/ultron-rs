//! Google application default credentials as `@google/genai`'s Vertex client resolves them through
//! `google-auth-library` (10.6.2, `GoogleAuth` with the `cloud-platform` scope).

mod certificate;
mod external;

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Duration;

use ai_types::env::{ProviderEnv, provider_env_value};
use ai_types::http::{HeaderMap, HttpRequest, HttpResponse, OPERATION_TIMED_OUT, Transport};
use ultron_encoding::{Url, encode_url};
use ultron_json::{JsonMap, JsonNumber, JsonValue, parse as parse_json, stringify};

use crate::oauth_flow::{Either, form_urlencode, select_two};

pub use external::{AwsCredentials, aws_subject_token, self_signed_jwt};

const SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const AUTH_USER_AGENT: &str = "google-api-nodejs-client/10.6.2";
const JWT_BEARER: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";
const DEFAULT_UNIVERSE: &str = "googleapis.com";
const METADATA_HOST: &str = "http://169.254.169.254";
const METADATA_SECONDARY_HOST: &str = "http://metadata.google.internal.";
const NO_ADC_FOUND: &str = concat!(
    "Could not load the default credentials. Browse to ",
    "https://cloud.google.com/docs/authentication/getting-started for more information.",
);
const KEY_TYPE_ERROR: &str = "key must be a string, a buffer or an object";
const BAD_KEY: &str = "error:1E08010C:DECODER routines::unsupported";
const STATUS_RETRIES: u32 = 3;

const AUTH_RETRY: Retry = Retry {
    no_response_retries: 2,
    status_retries: STATUS_RETRIES,
    timeout: None,
};

const NO_RETRY: Retry = Retry {
    no_response_retries: 0,
    status_retries: 0,
    timeout: None,
};

/// The headers `GoogleAuth.getRequestHeaders` adds to a Vertex request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthHeaders {
    pub authorization: String,
    pub user_project: Option<String>,
}

/// A failure with upstream's message; `status` is the HTTP status of the failing request, if any.
#[derive(Clone, Debug, PartialEq)]
struct Fail {
    name: &'static str,
    message: String,
    status: Option<u16>,
    data: Option<Box<JsonValue>>,
}

impl Fail {
    fn new(message: impl Into<String>) -> Self {
        Fail {
            name: "Error",
            message: message.into(),
            status: None,
            data: None,
        }
    }

    fn typed(name: &'static str, message: impl Into<String>) -> Self {
        Fail {
            name,
            ..Fail::new(message)
        }
    }
}

#[derive(Clone, Debug)]
enum Credential {
    User {
        client_id: String,
        client_secret: String,
        refresh_token: String,
        universe: String,
        quota: Option<String>,
    },
    ServiceAccount {
        email: String,
        key: String,
        key_id: Option<String>,
        universe: String,
        quota: Option<String>,
    },
    Impersonated {
        source: Box<Credential>,
        target: String,
        delegates: JsonValue,
        universe: String,
        quota: Option<String>,
    },
    Compute {
        quota: Option<String>,
    },
    External(Box<external::External>),
    ExternalUser(Box<external::ExternalUser>),
    KeyFile {
        path: PathBuf,
        scoped: bool,
    },
}

impl Credential {
    fn set_quota(&mut self, value: String) {
        match self {
            Self::User { quota, .. }
            | Self::ServiceAccount { quota, .. }
            | Self::Impersonated { quota, .. }
            | Self::Compute { quota } => *quota = Some(value),
            Self::External(external) => external.quota = Some(value),
            Self::ExternalUser(user) => user.quota = Some(value),
            Self::KeyFile { .. } => {}
        }
    }

    fn quota(&self) -> Option<String> {
        match self {
            Self::User { quota, .. }
            | Self::ServiceAccount { quota, .. }
            | Self::Impersonated { quota, .. }
            | Self::Compute { quota } => quota.clone(),
            Self::External(external) => external.quota.clone(),
            Self::ExternalUser(user) => user.quota.clone(),
            Self::KeyFile { .. } => None,
        }
    }

    fn universe(&self) -> String {
        match self {
            Self::User { universe, .. }
            | Self::ServiceAccount { universe, .. }
            | Self::Impersonated { universe, .. } => universe.clone(),
            Self::External(external) => external.universe.clone(),
            Self::ExternalUser(user) => user.universe.clone(),
            Self::Compute { .. } | Self::KeyFile { .. } => DEFAULT_UNIVERSE.into(),
        }
    }

    fn rewords_refresh_failures(&self) -> bool {
        !matches!(self, Self::External(_) | Self::ExternalUser(_))
    }
}

/// `GoogleAuth({ keyFilename: GOOGLE_APPLICATION_CREDENTIALS, scopes: [cloud-platform] }).getRequestHeaders()`.
pub async fn request_headers(
    env: Option<&ProviderEnv>,
    transport: &dyn Transport,
) -> Result<AuthHeaders, String> {
    let credential = match provider_env_value("GOOGLE_APPLICATION_CREDENTIALS", env) {
        Some(path) => key_file_credential(&path),
        None => application_default(env, transport).await,
    }
    .map_err(|fail| fail.message)?;

    let token = match &credential {
        Credential::ServiceAccount {
            email,
            key,
            key_id,
            universe,
            ..
        } if universe != DEFAULT_UNIVERSE => {
            let iat = jsrt::date::now_ms().div_euclid(1000);
            self_signed_jwt(email, key, key_id.as_deref(), iat).map_err(Fail::new)
        }
        _ => access_token(&credential, env, transport).await,
    };

    let token = token.map_err(|mut fail| {
        if credential.rewords_refresh_failures() && matches!(fail.status, Some(403 | 404)) {
            fail.message = format!("Could not refresh access token: {}", fail.message);
        }
        fail.message
    })?;

    Ok(AuthHeaders {
        authorization: format!("Bearer {token}"),
        user_project: credential.quota(),
    })
}

fn optional_string(json: &JsonValue, key: &str) -> Option<String> {
    jsrt::value::truthy(json.get(key)).then(|| jsrt::value::string(json.get(key)))
}

enum Branch {
    Known,
    Jwt,
}

fn universe_of(json: &JsonValue) -> String {
    optional_string(json, "universe_domain").unwrap_or_else(|| DEFAULT_UNIVERSE.into())
}

fn missing_field(field: &str) -> Fail {
    Fail::new(format!(
        "The incoming JSON object does not contain a {field} field"
    ))
}

fn authorized_user_from_json(json: &JsonValue) -> Result<Credential, Fail> {
    for field in ["client_id", "client_secret", "refresh_token"] {
        if !jsrt::value::truthy(json.get(field)) {
            return Err(missing_field(field));
        }
    }
    Ok(Credential::User {
        client_id: jsrt::value::string(json.get("client_id")),
        client_secret: jsrt::value::string(json.get("client_secret")),
        refresh_token: jsrt::value::string(json.get("refresh_token")),
        universe: universe_of(json),
        quota: optional_string(json, "quota_project_id"),
    })
}

fn service_account_from_json(json: &JsonValue) -> Result<Credential, Fail> {
    if !jsrt::value::truthy(Some(json)) {
        return Err(Fail::new(
            "Must pass in a JSON object containing the service account auth settings.",
        ));
    }
    for field in ["client_email", "private_key"] {
        if !jsrt::value::truthy(json.get(field)) {
            return Err(missing_field(field));
        }
    }
    Ok(Credential::ServiceAccount {
        email: jsrt::value::string(json.get("client_email")),
        key: jsrt::value::string(json.get("private_key")),
        key_id: optional_string(json, "private_key_id"),
        universe: universe_of(json),
        quota: optional_string(json, "quota_project_id"),
    })
}

/// `GoogleAuth.fromJSON`.
fn from_json(json: &JsonValue) -> Result<Credential, (Fail, Branch)> {
    let kind = match json {
        JsonValue::Null => {
            return Err((
                Fail::typed(
                    "TypeError",
                    "Cannot read properties of null (reading 'type')",
                ),
                Branch::Known,
            ));
        }
        JsonValue::Object(map) => map.get("type").and_then(JsonValue::as_str).unwrap_or_default(),
        _ => "",
    };

    match kind {
        "authorized_user" => authorized_user_from_json(json).map_err(|fail| (fail, Branch::Known)),
        "impersonated_service_account" => {
            impersonated(json).map_err(|fail| (fail, Branch::Known))
        }
        "external_account" => external::External::from_json(json)
            .map(|client| Credential::External(Box::new(client)))
            .map_err(|fail| (fail, Branch::Known)),
        "external_account_authorized_user" => Ok(Credential::ExternalUser(Box::new(
            external::ExternalUser::from_json(json),
        ))),
        _ => service_account_from_json(json).map_err(|fail| (fail, Branch::Jwt)),
    }
}

/// `GoogleAuth.fromImpersonatedJSON`.
fn impersonated(json: &JsonValue) -> Result<Credential, Fail> {
    let Some(source_json) = json
        .get("source_credentials")
        .filter(|val| jsrt::value::truthy(Some(val)))
    else {
        return Err(Fail::new(
            "The incoming JSON object does not contain a source_credentials field",
        ));
    };
    if !jsrt::value::truthy(json.get("service_account_impersonation_url")) {
        return Err(Fail::new(
            "The incoming JSON object does not contain a service_account_impersonation_url field",
        ));
    }

    let source = from_json(source_json).map_err(|(fail, _)| fail)?;
    let url = jsrt::value::string(json.get("service_account_impersonation_url"));
    if url.encode_utf16().count() > 256 {
        return Err(Fail::typed(
            "RangeError",
            format!("Target principal is too long: {url}"),
        ));
    }

    let target = ["generateAccessToken", "generateIdToken"]
        .iter()
        .find_map(|method| {
            let head = url.strip_suffix(method)?.strip_suffix(':')?;
            let name = head.rsplit('/').next().unwrap_or(head);
            (!name.is_empty()).then(|| name.to_string())
        });
    let Some(target) = target else {
        return Err(Fail::typed(
            "RangeError",
            format!("Cannot extract target principal from {url}"),
        ));
    };

    let universe = resolve_impersonated_universe(json, &source)?;

    Ok(Credential::Impersonated {
        source: Box::new(source),
        target,
        delegates: json
            .get("delegates")
            .filter(|val| !val.is_null())
            .cloned()
            .unwrap_or_else(|| JsonValue::Array(Vec::new())),
        universe,
        quota: optional_string(json, "quota_project_id"),
    })
}

fn resolve_impersonated_universe(json: &JsonValue, source: &Credential) -> Result<String, Fail> {
    let Some(explicit) = external::camel_option(json, "universe_domain")
        .filter(|val| jsrt::value::truthy(Some(val)))
    else {
        return Ok(source.universe());
    };
    let explicit = jsrt::value::string(Some(explicit));
    let source_universe = source.universe();
    if explicit != source_universe {
        return Err(Fail::typed(
            "RangeError",
            format!(
                concat!(
                    "Universe domain {} in source credentials ",
                    "does not match {} universe domain set for ",
                    "impersonated credentials.",
                ),
                source_universe, explicit
            ),
        ));
    }
    Ok(explicit)
}

fn absolute(path: &str) -> PathBuf {
    let path = Path::new(path);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    }
}

/// The `keyFilename` path, falling back to a key-file `JWT` when the JSON is not a usable
/// credential.
fn key_file_credential(key_file: &str) -> Result<Credential, Fail> {
    let path = absolute(key_file);
    let raw = std::fs::read(&path)
        .map_err(|error| Fail::new(jsrt::fs::error_message(&error, "open", &path)))?;
    let text = String::from_utf8_lossy(&raw);
    let fallback = |scoped| Credential::KeyFile {
        path: path.clone(),
        scoped,
    };

    if jsrt::json::parse(&text).is_err() {
        return Ok(fallback(false));
    }
    let json = parse_json(&text).unwrap_or(JsonValue::Null);
    match from_json(&json) {
        Ok(credential) => Ok(credential),
        Err((_, Branch::Jwt)) => Ok(fallback(true)),
        Err((_, Branch::Known)) => Ok(fallback(false)),
    }
}

/// Node's `fs.realpathSync`: the first component that cannot be `lstat`ed names the error.
fn realpath(path: &Path) -> Result<PathBuf, std::io::Error> {
    let mut prefix = PathBuf::new();
    for component in path.components() {
        prefix.push(component);
        if let Err(error) = std::fs::symlink_metadata(&prefix) {
            return Err(std::io::Error::new(
                error.kind(),
                jsrt::fs::error_message(&error, "lstat", &prefix),
            ));
        }
    }
    std::fs::canonicalize(path)
}

/// Resolves `file_path` via `realpath`, verifies it is a regular file, and returns UTF-8 lossy
/// text.
fn read_checked_file(file_path: &str) -> Result<String, Fail> {
    let not_a_file = |shown: &str, inner: &str| {
        Fail::new(format!(
            "The file at {shown} does not exist, or it is not a file. {inner}"
        ))
    };
    let real = realpath(&absolute(file_path))
        .map_err(|error| not_a_file(file_path, &error.to_string()))?;
    let shown = real.display().to_string();

    match std::fs::symlink_metadata(&real) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Err(not_a_file(&shown, "")),
        Err(error) => {
            return Err(not_a_file(
                &shown,
                &jsrt::fs::error_message(&error, "lstat", &real),
            ));
        }
    }

    let bytes = std::fs::read(&real)
        .map_err(|error| Fail::new(jsrt::fs::error_message(&error, "open", &real)))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// `_getApplicationCredentialsFromFilePath`: the ADC chain's file reader, throwing on failure.
fn file_path_credential(file_path: &str) -> Result<Credential, Fail> {
    if file_path.is_empty() {
        return Err(Fail::new("The file path is invalid."));
    }
    let text = read_checked_file(file_path)?;
    if let Some(message) = jsrt::json::parse(&text).err() {
        return Err(Fail::typed("SyntaxError", message));
    }
    let json = parse_json(&text).unwrap_or(JsonValue::Null);
    from_json(&json).map_err(|(fail, _)| fail)
}

/// `getApplicationDefaultAsync`.
async fn application_default(
    env: Option<&ProviderEnv>,
    transport: &dyn Transport,
) -> Result<Credential, Fail> {
    let mut credential =
        if let Some(path) = provider_env_value("google_application_credentials", env) {
            file_path_credential(&path)?
        } else if let Some(path) = provider_env_value("HOME", env)
            .map(|home| Path::new(&home).join(".config/gcloud/application_default_credentials.json"))
            .filter(|path| path.exists())
        {
            file_path_credential(&path.display().to_string())?
        } else if gcp_residency(env) || metadata_available(env, transport).await? {
            Credential::Compute { quota: None }
        } else {
            return Err(Fail::new(NO_ADC_FOUND));
        };

    if let Some(quota) = provider_env_value("GOOGLE_CLOUD_QUOTA_PROJECT", env) {
        credential.set_quota(quota);
    }
    Ok(credential)
}

/// gcp-metadata's `detectGCPResidency`: serverless runtime, Google BIOS, or GCE MAC address.
fn gcp_residency(env: Option<&ProviderEnv>) -> bool {
    if ["CLOUD_RUN_JOB", "FUNCTION_NAME", "K_SERVICE"]
        .iter()
        .any(|name| provider_env_value(name, env).is_some())
    {
        return true;
    }
    if cfg!(target_os = "linux")
        && Path::new("/sys/class/dmi/id/bios_date").exists()
        && std::fs::read_to_string("/sys/class/dmi/id/bios_vendor")
            .is_ok_and(|vendor| vendor.contains("Google"))
    {
        return true;
    }
    std::fs::read_dir("/sys/class/net").is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            std::fs::read_to_string(entry.path().join("address"))
                .is_ok_and(|mac| mac.trim().starts_with("42:01"))
        })
    })
}

fn metadata_base(env: Option<&ProviderEnv>, host: Option<&str>) -> String {
    let host = host
        .map(str::to_string)
        .or_else(|| provider_env_value("GCE_METADATA_IP", env))
        .or_else(|| provider_env_value("GCE_METADATA_HOST", env))
        .unwrap_or_else(|| METADATA_HOST.to_string());
    let host = if host.starts_with("http://") || host.starts_with("https://") {
        host
    } else {
        format!("http://{host}")
    };
    Url::parse(&host)
        .and_then(|url| url.join("/computeMetadata/v1"))
        .map_or_else(|_| format!("{host}/computeMetadata/v1"), |url| url.to_string())
}

fn metadata_timeout(env: Option<&ProviderEnv>) -> Option<Duration> {
    (!gcp_residency(env)).then_some(Duration::from_millis(3000))
}

fn metadata_request(url: String) -> HttpRequest {
    HttpRequest {
        method: "GET".into(),
        url,
        headers: [("metadata-flavor".to_string(), "Google".to_string())].into(),
        body: String::new(),
    }
}

/// `metadataAccessor`: requires `Metadata-Flavor: Google`.
async fn metadata_get(
    transport: &dyn Transport,
    url: String,
    no_response_retries: u32,
    timeout: Option<Duration>,
) -> Result<JsonValue, Fail> {
    let policy = Retry {
        no_response_retries,
        status_retries: STATUS_RETRIES,
        timeout,
    };
    let response = gaxios(transport, metadata_request(url), &policy, ResponseType::Text).await?;

    match response.headers.get("metadata-flavor").map(String::as_str) {
        Some("Google") => {}
        other => {
            let received = other.map_or_else(|| "no header".to_string(), |val| format!("'{val}'"));
            return Err(Fail::typed(
                "RangeError",
                format!(
                    concat!(
                        "Invalid response from metadata service: incorrect ",
                        "Metadata-Flavor header. Expected 'Google', got {}",
                    ),
                    received
                ),
            ));
        }
    }

    Ok(match &response.data {
        JsonValue::String(text) => parse_json(text).unwrap_or_else(|_| response.data.clone()),
        other => other.clone(),
    })
}

fn metadata_detection_override(env: Option<&ProviderEnv>) -> Result<Option<bool>, Fail> {
    let Some(value) = provider_env_value("METADATA_SERVER_DETECTION", env) else {
        return Ok(None);
    };
    match value.trim().to_lowercase().as_str() {
        "assume-present" => Ok(Some(true)),
        "none" => Ok(Some(false)),
        "bios-only" => Ok(Some(gcp_residency(env))),
        "ping-only" => Ok(None),
        other => Err(Fail::typed(
            "RangeError",
            format!(
                concat!(
                    "Unknown `METADATA_SERVER_DETECTION` env variable. ",
                    "Got `{}`, but it should be `assume-present`, ",
                    "`none`, `bios-only`, `ping-only`, or unset",
                ),
                other
            ),
        )),
    }
}

/// gcp-metadata's `isAvailable`.
async fn metadata_available(
    env: Option<&ProviderEnv>,
    transport: &dyn Transport,
) -> Result<bool, Fail> {
    if let Some(decision) = metadata_detection_override(env)? {
        return Ok(decision);
    }

    let retries = provider_env_value("DETECT_GCP_RETRIES", env)
        .and_then(|raw| raw.parse().ok())
        .unwrap_or(0);
    let timeout = metadata_timeout(env);
    let primary = metadata_get(
        transport,
        format!("{}/instance", metadata_base(env, None)),
        retries,
        timeout,
    );
    let explicit_host = provider_env_value("GCE_METADATA_IP", env).is_some()
        || provider_env_value("GCE_METADATA_HOST", env).is_some();
    if explicit_host {
        return Ok(primary.await.is_ok());
    }

    let secondary = metadata_get(
        transport,
        format!(
            "{}/instance",
            metadata_base(env, Some(METADATA_SECONDARY_HOST))
        ),
        retries,
        timeout,
    );
    let (primary, secondary) = (Box::pin(primary), Box::pin(secondary));
    Ok(match futures_select(primary, secondary).await {
        (Ok(_), _) => true,
        (Err(_), other) => other.await.is_ok(),
    })
}

async fn futures_select<'a, T>(
    mut first: Pin<Box<dyn Future<Output = T> + Send + 'a>>,
    mut second: Pin<Box<dyn Future<Output = T> + Send + 'a>>,
) -> (T, Pin<Box<dyn Future<Output = T> + Send + 'a>>) {
    match select_two(&mut first, &mut second).await {
        Either::First(value) => (value, second),
        Either::Second(value) => (value, first),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResponseType {
    Json,
    Text,
    Unknown,
}

struct Retry {
    no_response_retries: u32,
    status_retries: u32,
    timeout: Option<Duration>,
}

struct Response {
    headers: HeaderMap,
    data: JsonValue,
}

async fn read_text(response: &mut HttpResponse) -> Result<String, String> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.body.next_chunk().await? {
        bytes.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn response_data(kind: ResponseType, content_type: Option<&str>, text: String) -> JsonValue {
    let parsed = |raw: String| parse_json(&raw).unwrap_or(JsonValue::String(raw));
    match kind {
        ResponseType::Json => parsed(text),
        ResponseType::Text => JsonValue::String(text),
        ResponseType::Unknown => match content_type.map(str::to_lowercase) {
            Some(ct) if ct.contains("application/json") => parsed(text),
            _ => JsonValue::String(text),
        },
    }
}

/// `GaxiosError.extractAPIErrorFromResponse`.
fn api_error_message(status: u16, data: &JsonValue) -> String {
    let mut message = format!("Request failed with status code {status}");
    if let JsonValue::String(text) = data {
        message = text.clone();
    }

    let Some(error) = data
        .get("error")
        .filter(|err| jsrt::value::truthy(Some(err)))
    else {
        return message;
    };

    match error {
        JsonValue::String(text) => text.clone(),
        JsonValue::Object(object) => extract_object_error(object).unwrap_or(message),
        _ => message,
    }
}

fn extract_object_error(object: &JsonMap) -> Option<String> {
    if let Some(JsonValue::Array(errors)) = object.get("errors") {
        let joined = errors
            .iter()
            .filter_map(|item| item.get("message").and_then(JsonValue::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        if !joined.is_empty() {
            return Some(joined);
        }
    }
    object
        .get("message")
        .and_then(JsonValue::as_str)
        .map(str::to_string)
}

/// `getNextRetryDelay` with gaxios' defaults: 100 ms, then `(2^n - 1) / 2` seconds.
fn retry_delay(attempt: u32) -> Duration {
    let base = if attempt == 0 { 100.0 } else { 0.0 };
    Duration::from_millis((base + (2f64.powi(attempt as i32) - 1.0) / 2.0 * 1000.0) as u64)
}

enum GaxiosStep {
    Done(Result<Response, Fail>),
    Retry,
}

async fn gaxios_attempt(
    transport: &dyn Transport,
    request: HttpRequest,
    policy: &Retry,
    kind: ResponseType,
    attempt: u32,
) -> GaxiosStep {
    let sent = send_with_timeout(transport, request, policy.timeout).await;
    let mut response = match sent {
        Ok(response) => response,
        Err(_) if attempt < policy.no_response_retries => return GaxiosStep::Retry,
        Err(message) => return GaxiosStep::Done(Err(transport_failure(message))),
    };

    let content_type = response.headers.get("content-type").cloned();
    let text = match read_text(&mut response).await {
        Ok(text) => text,
        Err(error) => return GaxiosStep::Done(Err(Fail::new(error))),
    };
    let data = response_data(kind, content_type.as_deref(), text);
    if (200..300).contains(&response.status) {
        return GaxiosStep::Done(Ok(Response {
            headers: response.headers,
            data,
        }));
    }

    if is_retryable_status(response.status) && attempt < policy.status_retries {
        return GaxiosStep::Retry;
    }
    GaxiosStep::Done(Err(http_status_failure(response.status, data)))
}

/// `Gaxios.request` with a retry config.
async fn gaxios(
    transport: &dyn Transport,
    request: HttpRequest,
    policy: &Retry,
    kind: ResponseType,
) -> Result<Response, Fail> {
    let mut attempt = 0;
    loop {
        match gaxios_attempt(transport, request.clone(), policy, kind, attempt).await {
            GaxiosStep::Done(result) => return result,
            GaxiosStep::Retry => {
                ultron_async::sleep(retry_delay(attempt)).await;
                attempt += 1;
            }
        }
    }
}

async fn send_with_timeout(
    transport: &dyn Transport,
    request: HttpRequest,
    timeout: Option<Duration>,
) -> Result<HttpResponse, String> {
    match timeout {
        Some(limit) => match ultron_async::timeout(limit, transport.send(request)).await {
            Ok(sent) => sent,
            Err(_) => Err(OPERATION_TIMED_OUT.into()),
        },
        None => transport.send(request).await,
    }
}

fn is_retryable_status(status: u16) -> bool {
    matches!(status, 100..=199 | 408 | 429 | 500..=599)
}

fn transport_failure(message: String) -> Fail {
    let text = if message.contains("timeout") {
        message
    } else {
        "fetch failed".to_string()
    };
    Fail::new(text)
}

fn http_status_failure(status: u16, data: JsonValue) -> Fail {
    Fail {
        name: "Error",
        message: api_error_message(status, &data),
        status: Some(status),
        data: Some(Box::new(data)),
    }
}

fn form_request(body: &[(&str, &str)], json_response: bool) -> HttpRequest {
    let mut headers: HeaderMap = [
        ("user-agent".to_string(), AUTH_USER_AGENT.to_string()),
        (
            "content-type".to_string(),
            "application/x-www-form-urlencoded;charset=UTF-8".to_string(),
        ),
    ]
    .into();
    if json_response {
        headers.insert("accept".into(), "application/json".into());
    }
    HttpRequest {
        method: "POST".into(),
        url: TOKEN_URL.into(),
        headers,
        body: form_urlencode(body),
    }
}

fn token_field(data: &JsonValue, key: &str) -> String {
    jsrt::value::string(data.get(key))
}

/// `UserRefreshClient.refreshTokenNoCache`.
async fn refresh_user(
    transport: &dyn Transport,
    client_id: &str,
    client_secret: &str,
    refresh_token: &str,
) -> Result<String, Fail> {
    let request = form_request(
        &[
            ("refresh_token", refresh_token),
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("grant_type", "refresh_token"),
        ],
        false,
    );
    match gaxios(transport, request, &AUTH_RETRY, ResponseType::Unknown).await {
        Ok(response) => Ok(token_field(&response.data, "access_token")),
        Err(mut fail) => {
            let reauth = fail.data.as_ref().is_some_and(|data| {
                data.get("error_description").is_some_and(|desc| {
                    jsrt::value::string(Some(desc))
                        .to_lowercase()
                        .contains("reauth")
                })
            });
            if fail.message == "invalid_grant" && reauth {
                fail.message = stringify(fail.data.as_deref().unwrap_or(&JsonValue::Null));
            }
            Err(fail)
        }
    }
}

/// The RS256 JWT `gtoken` signs for the JWT bearer grant.
pub fn service_account_assertion(
    email: &str,
    pem: &str,
    iat_seconds: i64,
) -> Result<String, String> {
    let header = encode_url(br#"{"alg":"RS256"}"#);
    let mut payload_map = JsonMap::new();
    payload_map.insert("iss".into(), JsonValue::String(email.into()));
    payload_map.insert("scope".into(), JsonValue::String(SCOPE.into()));
    payload_map.insert("aud".into(), JsonValue::String(TOKEN_URL.into()));
    payload_map.insert(
        "exp".into(),
        JsonValue::Number(JsonNumber::Int(iat_seconds + 3600)),
    );
    payload_map.insert("iat".into(), JsonValue::Number(JsonNumber::Int(iat_seconds)));

    let payload = encode_url(stringify(&JsonValue::Object(payload_map)).as_bytes());
    let input = format!("{header}.{payload}");
    let signature = sign_rs256(pem, input.as_bytes())?;
    Ok(format!("{input}.{}", encode_url(&signature)))
}

fn sign_rs256(pem: &str, message: &[u8]) -> Result<Vec<u8>, String> {
    tls_crypto_shim::sign_rs256_pem(pem, message).map_err(|_| BAD_KEY.to_string())
}

/// `JWT.refreshTokenNoCache` through `gtoken`.
async fn service_account_token(
    transport: &dyn Transport,
    email: &str,
    key: &str,
) -> Result<String, Fail> {
    let iat = jsrt::date::now_ms().div_euclid(1000);
    let assertion = service_account_assertion(email, key, iat).map_err(Fail::new)?;
    let request = form_request(&[("grant_type", JWT_BEARER), ("assertion", &assertion)], true);

    match gaxios(transport, request, &AUTH_RETRY, ResponseType::Json).await {
        Ok(response) => Ok(token_field(&response.data, "access_token")),
        Err(mut fail) => {
            if let Some(data) = &fail.data
                && jsrt::value::truthy(data.get("error"))
            {
                fail.message = format!(
                    "{}: {}",
                    jsrt::value::string(data.get("error")),
                    jsrt::value::string(data.get("error_description"))
                );
            }
            Err(fail)
        }
    }
}

/// `Compute.refreshTokenNoCache`.
async fn compute_token(env: Option<&ProviderEnv>, transport: &dyn Transport) -> Result<String, Fail> {
    let url = format!(
        "{}/instance/service-accounts/default/token?{}",
        metadata_base(env, None),
        form_urlencode(&[("scopes", SCOPE)])
    );
    match metadata_get(transport, url, 3, metadata_timeout(env)).await {
        Ok(data) => Ok(token_field(&data, "access_token")),
        Err(fail) if fail.name == "Error" => Err(wrap_compute_token_error(fail)),
        Err(fail) => Err(fail),
    }
}

fn wrap_compute_token_error(mut fail: Fail) -> Fail {
    fail.message = format!("Could not refresh access token: {}", fail.message);
    let prefix = match fail.status {
        Some(403) => Some(concat!(
            "A Forbidden error was returned while attempting to retrieve an access token ",
            "for the Compute Engine built-in service account. This may be because the ",
            "Compute Engine instance does not have the correct permission scopes specified: ",
        )),
        Some(404) => Some(concat!(
            "A Not Found error was returned while attempting to retrieve an accesstoken ",
            "for the Compute Engine built-in service account. This may be because the ",
            "Compute Engine instance does not have any permission scopes specified: ",
        )),
        _ => None,
    };
    if let Some(prefix) = prefix {
        fail.message = format!("{prefix}{}", fail.message);
    }
    fail
}

/// `Impersonated.refreshToken`.
async fn impersonated_token(
    env: Option<&ProviderEnv>,
    transport: &dyn Transport,
    source: &Credential,
    target: &str,
    delegates: &JsonValue,
    universe: &str,
) -> Result<String, Fail> {
    let attempt = async {
        let source_token = Box::pin(access_token(source, env, transport)).await?;
        let mut headers: HeaderMap = [
            ("user-agent".to_string(), AUTH_USER_AGENT.to_string()),
            ("content-type".to_string(), "application/json".to_string()),
            ("authorization".to_string(), format!("Bearer {source_token}")),
        ]
        .into();
        if let Some(quota) = source.quota() {
            headers.insert("x-goog-user-project".into(), quota);
        }

        let mut body = JsonMap::new();
        body.insert("delegates".into(), delegates.clone());
        body.insert(
            "scope".into(),
            JsonValue::Array(vec![JsonValue::String(SCOPE.into())]),
        );
        body.insert("lifetime".into(), JsonValue::String("3600s".into()));

        let endpoint = format!(
            concat!(
                "https://iamcredentials.{}/v1/projects/-/",
                "serviceAccounts/{}:generateAccessToken",
            ),
            universe, target
        );
        let request = HttpRequest {
            method: "POST".into(),
            url: endpoint,
            headers,
            body: stringify(&JsonValue::Object(body)),
        };
        let response = gaxios(transport, request, &AUTH_RETRY, ResponseType::Unknown).await?;
        Ok(token_field(&response.data, "accessToken"))
    };

    attempt.await.map_err(|mut fail: Fail| {
        let error = fail.data.as_ref().and_then(|data| data.get("error"));
        let status = error
            .and_then(|err| err.get("status"))
            .filter(|val| jsrt::value::truthy(Some(val)));
        let message = error
            .and_then(|err| err.get("message"))
            .filter(|val| jsrt::value::truthy(Some(val)));
        fail.message = match (status, message) {
            (Some(status), Some(message)) => format!(
                "{}: unable to impersonate: {}",
                jsrt::value::string(Some(status)),
                jsrt::value::string(Some(message))
            ),
            _ => format!("unable to impersonate: {}: {}", fail.name, fail.message),
        };
        fail
    })
}

fn access_token<'a>(
    credential: &'a Credential,
    env: Option<&'a ProviderEnv>,
    transport: &'a dyn Transport,
) -> ai_types::http::BoxFuture<'a, Result<String, Fail>> {
    Box::pin(async move {
        match credential {
            Credential::User {
                client_id,
                client_secret,
                refresh_token,
                ..
            } => refresh_user(transport, client_id, client_secret, refresh_token).await,
            Credential::ServiceAccount { email, key, .. } => {
                service_account_token(transport, email, key).await
            }
            Credential::Compute { .. } => compute_token(env, transport).await,
            Credential::Impersonated {
                source,
                target,
                delegates,
                universe,
                ..
            } => impersonated_token(env, transport, source, target, delegates, universe).await,
            Credential::External(client) => client.access_token(env, transport).await,
            Credential::ExternalUser(user) => user.access_token(transport).await,
            Credential::KeyFile { path, scoped } => Err(key_file_jwt_error(path, *scoped)),
        }
    })
}

fn key_file_jwt_error(path: &Path, scoped: bool) -> Fail {
    if !scoped {
        return Fail::typed("TypeError", KEY_TYPE_ERROR);
    }
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    Fail::new(match extension {
        "json" => "private_key and client_email are required.",
        "der" | "crt" | "pem" => BAD_KEY,
        "p12" | "pfx" => concat!(
            "*.p12 certificates are not supported after v6.1.2. Consider utilizing ",
            "*.json format or converting *.p12 to *.pem using the OpenSSL CLI.",
        ),
        _ => concat!(
            "Unknown certificate type. Type is determined based on file extension. ",
            "Current supported extensions are *.json, and *.pem.",
        ),
    })
}
