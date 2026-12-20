//! Provider auth (`auth/types.ts`, `auth/resolve.ts`, `auth/helpers.ts`,
//! `auth/credential-store.ts`, `auth/context.ts`): credentials, login interaction, the `auth.json`
//! credential store, built-in provider handlers, `resolve_provider_auth` with locked OAuth
//! refresh, and `merge_headers`.

mod providers;

pub use providers::{
    BuiltinOAuth, CloudflareAuth, CloudflareAuthKind, EnvApiKeyAuth, builtin_api_key_auth,
    builtin_provider_auth_with_clock,
};

use std::collections::VecDeque;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ai_types::http::{
    AbortSignal, BoxFuture, OPERATION_ABORTED, OPERATION_TIMED_OUT, cancelled, is_aborted,
};
use ai_types::options::ProviderHeaders;
use ai_types::types::OrderedMap;
use jsrt::date::now_ms;
use ultron_async::channel::{OneshotSender, oneshot_channel};
use ultron_json::{JsonMap, JsonNumber, JsonValue};

use crate::oauth_flow::{Either, select_two};

/// Provider-scoped config values (Vertex project/location, Cloudflare account/gateway ids, ...),
/// in insertion order.
pub type CredentialEnv = OrderedMap<String, String>;

const MIN_OAUTH_VALIDITY_MS: f64 = 5.0 * 60.0 * 1000.0;
const OAUTH_REFRESH_TIMEOUT: Duration = Duration::from_secs(15);

/// Request auth for one model request (`ModelAuth`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelAuth {
    pub api_key: Option<String>,
    pub headers: Option<ProviderHeaders>,
    pub base_url: Option<String>,
}

impl ModelAuth {
    pub fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        if let Some(api_key) = &self.api_key {
            map.insert("apiKey".into(), JsonValue::String(api_key.clone()));
        }
        if let Some(headers) = &self.headers {
            map.insert("headers".into(), encode_headers(headers));
        }
        if let Some(base_url) = &self.base_url {
            map.insert("baseUrl".into(), JsonValue::String(base_url.clone()));
        }
        JsonValue::Object(map)
    }
}

fn encode_headers(headers: &ProviderHeaders) -> JsonValue {
    let mut header_map = JsonMap::new();
    for (name, value) in headers {
        let encoded = match value {
            Some(text) => JsonValue::String(text.clone()),
            None => JsonValue::Null,
        };
        header_map.insert(name.clone(), encoded);
    }
    JsonValue::Object(header_map)
}

/// Stored api-key credential; `env` holds provider-scoped config.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ApiKeyCredential {
    pub key: Option<String>,
    pub env: Option<CredentialEnv>,
}

impl ApiKeyCredential {
    pub fn from_json(value: &JsonValue) -> Option<Self> {
        let map = value.as_object()?;
        let key = match map.get("key") {
            None | Some(JsonValue::Null) => None,
            Some(JsonValue::String(text)) => Some(text.clone()),
            Some(_) => return None,
        };
        let env = match map.get("env") {
            None | Some(JsonValue::Null) => None,
            Some(JsonValue::Object(entries)) => {
                let mut env_map = CredentialEnv::new();
                for (name, entry) in entries {
                    env_map.insert(name.clone(), entry.as_str()?.to_owned());
                }
                Some(env_map)
            }
            Some(_) => return None,
        };
        Some(ApiKeyCredential { key, env })
    }

    pub fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("type".into(), JsonValue::String("api_key".into()));
        if let Some(key) = &self.key {
            map.insert("key".into(), JsonValue::String(key.clone()));
        }
        if let Some(env) = &self.env {
            let mut env_map = JsonMap::new();
            for (name, value) in env {
                env_map.insert(name.clone(), JsonValue::String(value.clone()));
            }
            map.insert("env".into(), JsonValue::Object(env_map));
        }
        JsonValue::Object(map)
    }
}

/// OAuth token data; provider-specific fields (`accountId`, `enterpriseUrl`, `availableModelIds`,
/// `scope`, ...) ride along in `extra`.
#[derive(Clone, Debug, PartialEq)]
pub struct OAuthCredential {
    pub refresh: String,
    pub access: String,
    pub expires: f64,
    pub extra: JsonMap,
}

impl OAuthCredential {
    /// Reads the `auth.json` entry shape (with or without `"type"`); `None` when a required field
    /// is missing or mistyped.
    pub fn from_json(value: &JsonValue) -> Option<Self> {
        let map = value.as_object()?;
        let mut extra = map.clone();
        for key in ["type", "refresh", "access", "expires"] {
            extra.remove(key);
        }
        Some(OAuthCredential {
            refresh: map.get("refresh")?.as_str()?.to_owned(),
            access: map.get("access")?.as_str()?.to_owned(),
            expires: map.get("expires")?.as_f64()?,
            extra,
        })
    }

    /// The `auth.json` entry: `{"type":"oauth", refresh, access, expires, ...extra}`, integral
    /// numbers normalized as integers.
    pub fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("type".into(), JsonValue::String("oauth".into()));
        map.insert("refresh".into(), JsonValue::String(self.refresh.clone()));
        map.insert("access".into(), JsonValue::String(self.access.clone()));
        let expires = JsonNumber::from_f64(self.expires)
            .map_or(JsonValue::Null, JsonValue::Number);
        map.insert("expires".into(), expires);
        for (key, value) in &self.extra {
            map.insert(key.clone(), value.clone());
        }
        jsrt::json::normalize_numbers(JsonValue::Object(map))
    }
}

/// One type-tagged credential per provider: the shape of `auth.json` entries.
#[derive(Clone, Debug, PartialEq)]
pub enum Credential {
    ApiKey(ApiKeyCredential),
    OAuth(OAuthCredential),
}

impl Credential {
    /// Reads an `auth.json` entry; `None` for an unknown type or a malformed entry.
    pub fn from_json(value: &JsonValue) -> Option<Self> {
        match value.get("type")?.as_str()? {
            "api_key" => ApiKeyCredential::from_json(value).map(Self::ApiKey),
            "oauth" => OAuthCredential::from_json(value).map(Self::OAuth),
            _ => None,
        }
    }

    pub fn to_json(&self) -> JsonValue {
        match self {
            Self::ApiKey(credential) => jsrt::json::normalize_numbers(credential.to_json()),
            Self::OAuth(credential) => credential.to_json(),
        }
    }

    pub fn kind(&self) -> AuthType {
        match self {
            Self::ApiKey(_) => AuthType::ApiKey,
            Self::OAuth(_) => AuthType::OAuth,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthType {
    ApiKey,
    OAuth,
}

impl AuthType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ApiKey => "api_key",
            Self::OAuth => "oauth",
        }
    }

    pub fn from_json(value: &JsonValue) -> Option<Self> {
        match value.as_str()? {
            "api_key" => Some(Self::ApiKey),
            "oauth" => Some(Self::OAuth),
            _ => None,
        }
    }
}

/// A stored credential's provider and type (`CredentialInfo`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialInfo {
    pub provider_id: String,
    pub kind: AuthType,
}

/// Resolved auth with provider env and a status label (`AuthResult`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AuthResult {
    pub auth: ModelAuth,
    pub env: Option<CredentialEnv>,
    pub source: Option<String>,
}

impl AuthResult {
    pub fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("auth".into(), self.auth.to_json());
        if let Some(env) = &self.env {
            let mut env_map = JsonMap::new();
            for (name, value) in env {
                env_map.insert(name.clone(), JsonValue::String(value.clone()));
            }
            map.insert("env".into(), JsonValue::Object(env_map));
        }
        if let Some(source) = &self.source {
            map.insert("source".into(), JsonValue::String(source.clone()));
        }
        JsonValue::Object(map)
    }
}

/// `checkAuth`'s answer: the source and the credential type that would be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthCheck {
    pub source: Option<String>,
    pub kind: AuthType,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelsErrorCode {
    ModelSource,
    ModelValidation,
    Provider,
    Stream,
    Auth,
    OAuth,
}

impl ModelsErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ModelSource => "model_source",
            Self::ModelValidation => "model_validation",
            Self::Provider => "provider",
            Self::Stream => "stream",
            Self::Auth => "auth",
            Self::OAuth => "oauth",
        }
    }
}

/// `ModelsError`: the message carries the cause (`withCauseDetail`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelsError {
    pub code: ModelsErrorCode,
    pub message: String,
}

impl ModelsError {
    pub fn new(code: ModelsErrorCode, message: impl Into<String>) -> Self {
        ModelsError {
            code,
            message: message.into(),
        }
    }

    /// `new ModelsError(code, message, { cause })`: the cause text is appended unless blank or
    /// already contained.
    pub fn with_cause(code: ModelsErrorCode, message: impl Into<String>, cause: &str) -> Self {
        let mut message = message.into();
        let detail = cause.trim();
        if !detail.is_empty() && !message.contains(detail) {
            message = format!("{message}: {detail}");
        }
        ModelsError { code, message }
    }
}

impl std::fmt::Display for ModelsError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ModelsError {}

/// Why auth resolution failed: the caller's signal aborted (`AbortError`), or a `ModelsError`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthError {
    Aborted,
    Models(ModelsError),
}

impl AuthError {
    pub fn models(code: ModelsErrorCode, message: impl Into<String>, cause: Option<&str>) -> Self {
        Self::Models(match cause {
            Some(cause) => ModelsError::with_cause(code, message, cause),
            None => ModelsError::new(code, message),
        })
    }

    pub fn message(&self) -> String {
        match self {
            Self::Aborted => OPERATION_ABORTED.into(),
            Self::Models(error) => error.message.clone(),
        }
    }
}

impl From<ModelsError> for AuthError {
    fn from(error: ModelsError) -> Self {
        Self::Models(error)
    }
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for AuthError {}

/// A login prompt (`AuthPrompt`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthPrompt {
    Text {
        message: String,
        placeholder: Option<String>,
    },
    Secret {
        message: String,
        placeholder: Option<String>,
    },
    Select {
        message: String,
        options: Vec<SelectOption>,
    },
    ManualCode {
        message: String,
        placeholder: Option<String>,
    },
}

impl AuthPrompt {
    pub fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        match self {
            Self::Text {
                message,
                placeholder,
            } => {
                map.insert("type".into(), JsonValue::String("text".into()));
                map.insert("message".into(), JsonValue::String(message.clone()));
                if let Some(placeholder) = placeholder {
                    map.insert("placeholder".into(), JsonValue::String(placeholder.clone()));
                }
            }
            Self::Secret {
                message,
                placeholder,
            } => {
                map.insert("type".into(), JsonValue::String("secret".into()));
                map.insert("message".into(), JsonValue::String(message.clone()));
                if let Some(placeholder) = placeholder {
                    map.insert("placeholder".into(), JsonValue::String(placeholder.clone()));
                }
            }
            Self::Select { message, options } => {
                map.insert("type".into(), JsonValue::String("select".into()));
                map.insert("message".into(), JsonValue::String(message.clone()));
                let items = options.iter().map(SelectOption::to_json).collect();
                map.insert("options".into(), JsonValue::Array(items));
            }
            Self::ManualCode {
                message,
                placeholder,
            } => {
                map.insert("type".into(), JsonValue::String("manual_code".into()));
                map.insert("message".into(), JsonValue::String(message.clone()));
                if let Some(placeholder) = placeholder {
                    map.insert("placeholder".into(), JsonValue::String(placeholder.clone()));
                }
            }
        }
        JsonValue::Object(map)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectOption {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
}

impl SelectOption {
    pub fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("id".into(), JsonValue::String(self.id.clone()));
        map.insert("label".into(), JsonValue::String(self.label.clone()));
        if let Some(description) = &self.description {
            map.insert("description".into(), JsonValue::String(description.clone()));
        }
        JsonValue::Object(map)
    }
}

/// A login notification (`AuthEvent`).
#[derive(Clone, Debug, PartialEq)]
pub enum AuthEvent {
    Info {
        message: String,
    },
    AuthUrl {
        url: String,
        instructions: Option<String>,
    },
    DeviceCode {
        user_code: String,
        verification_uri: String,
        interval_seconds: Option<f64>,
        expires_in_seconds: Option<f64>,
    },
    Progress {
        message: String,
    },
}

impl AuthEvent {
    /// The event as TypeScript passes it to `notify`, integral numbers normalized as integers.
    pub fn to_json(&self) -> JsonValue {
        let map = match self {
            Self::Info { message } => event_text_map("info", message),
            Self::Progress { message } => event_text_map("progress", message),
            Self::AuthUrl { url, instructions } => {
                event_auth_url_map(url, instructions.as_deref())
            }
            Self::DeviceCode {
                user_code,
                verification_uri,
                interval_seconds,
                expires_in_seconds,
            } => event_device_code_map(
                user_code,
                verification_uri,
                *interval_seconds,
                *expires_in_seconds,
            ),
        };
        jsrt::json::normalize_numbers(JsonValue::Object(map))
    }
}

fn event_text_map(kind: &str, message: &str) -> JsonMap {
    let mut map = JsonMap::new();
    map.insert("type".into(), JsonValue::String(kind.into()));
    map.insert("message".into(), JsonValue::String(message.into()));
    map
}

fn event_auth_url_map(url: &str, instructions: Option<&str>) -> JsonMap {
    let mut map = JsonMap::new();
    map.insert("type".into(), JsonValue::String("auth_url".into()));
    map.insert("url".into(), JsonValue::String(url.into()));
    if let Some(instructions) = instructions {
        map.insert("instructions".into(), JsonValue::String(instructions.into()));
    }
    map
}

fn event_device_code_map(
    user_code: &str,
    verification_uri: &str,
    interval_seconds: Option<f64>,
    expires_in_seconds: Option<f64>,
) -> JsonMap {
    let mut map = JsonMap::new();
    map.insert("type".into(), JsonValue::String("device_code".into()));
    map.insert("userCode".into(), JsonValue::String(user_code.into()));
    map.insert(
        "verificationUri".into(),
        JsonValue::String(verification_uri.into()),
    );
    if let Some(interval) = interval_seconds.and_then(JsonNumber::from_f64) {
        map.insert("intervalSeconds".into(), JsonValue::Number(interval));
    }
    if let Some(expires) = expires_in_seconds.and_then(JsonNumber::from_f64) {
        map.insert("expiresInSeconds".into(), JsonValue::Number(expires));
    }
    map
}

/// Login callbacks (`AuthInteraction`).
pub trait AuthInteraction: Send + Sync {
    fn prompt<'a>(
        &'a self,
        prompt: AuthPrompt,
        cancel: Option<AbortSignal>,
    ) -> BoxFuture<'a, Result<String, String>>;
    fn notify(&self, event: AuthEvent);
    fn signal(&self) -> Option<AbortSignal> {
        None
    }
}

/// Environment access for auth resolution (`AuthContext`), plus the clock OAuth expiry is judged
/// by (`Date.now()`).
pub trait AuthContext: Send + Sync {
    /// A set, non-blank variable.
    fn env(&self, name: &str) -> Option<String>;
    /// Whether a file exists; a leading `~` is the home directory.
    fn file_exists(&self, path: &str) -> bool;
    fn now_ms(&self) -> f64 {
        now_ms() as f64
    }
}

/// `overlayEnvAuthContext`: request env values first.
struct OverlayContext<'a> {
    base: &'a dyn AuthContext,
    env: &'a CredentialEnv,
}

impl AuthContext for OverlayContext<'_> {
    fn env(&self, name: &str) -> Option<String> {
        self.env
            .get(&name.to_string())
            .filter(|val| !val.is_empty())
            .cloned()
            .or_else(|| self.base.env(name))
    }

    fn file_exists(&self, path: &str) -> bool {
        self.base.file_exists(path)
    }

    fn now_ms(&self) -> f64 {
        self.base.now_ms()
    }
}

/// Api-key auth: a stored key/provider env plus ambient sources (`ApiKeyAuth`).
pub trait ApiKeyAuth: Send + Sync {
    fn name(&self) -> &str;

    /// Interactive setup; `None` for ambient-only providers.
    fn login<'a>(
        &'a self,
        _interaction: &'a dyn AuthInteraction,
    ) -> Option<BoxFuture<'a, Result<ApiKeyCredential, String>>> {
        None
    }

    /// Side-effect-free availability check; `None` when the provider has none.
    fn check<'a>(
        &'a self,
        _ctx: &'a dyn AuthContext,
        _credential: Option<&'a ApiKeyCredential>,
    ) -> Option<BoxFuture<'a, Result<Option<AuthCheck>, String>>> {
        None
    }

    /// Resolve from the credential and/or ambient sources; `None` is "not configured".
    fn resolve<'a>(
        &'a self,
        ctx: &'a dyn AuthContext,
        credential: Option<&'a ApiKeyCredential>,
    ) -> BoxFuture<'a, Result<Option<AuthResult>, String>>;
}

/// OAuth auth (`OAuthAuth`): `login` and `refresh` produce a credential, `to_auth` derives request
/// auth from it.
pub trait OAuthAuth: Send + Sync {
    fn name(&self) -> &str;
    fn is_subscription(&self) -> bool {
        false
    }
    fn login_label(&self) -> Option<&str> {
        None
    }
    fn login<'a>(
        &'a self,
        interaction: &'a dyn AuthInteraction,
    ) -> BoxFuture<'a, Result<OAuthCredential, String>>;
    fn refresh<'a>(
        &'a self,
        credential: &'a OAuthCredential,
        signal: Option<AbortSignal>,
    ) -> BoxFuture<'a, Result<OAuthCredential, String>>;
    fn to_auth(&self, credential: &OAuthCredential) -> Result<ModelAuth, String>;
}

/// A provider's auth methods; at least one is present.
#[derive(Clone, Default)]
pub struct ProviderAuth {
    pub api_key: Option<Arc<dyn ApiKeyAuth>>,
    pub oauth: Option<Arc<dyn OAuthAuth>>,
}

/// `provider.filterModels(models, credential)`, which only GitHub Copilot has.
pub fn filter_models<'m, M>(
    provider: &str,
    models: &'m [M],
    id: impl Fn(&M) -> &str,
    credential: impl FnOnce() -> Option<Credential>,
) -> Vec<&'m M> {
    if provider != "github-copilot" {
        return models.iter().collect();
    }

    let credential = credential();
    let available = match credential.as_ref() {
        Some(Credential::OAuth(oauth)) => oauth
            .extra
            .get("availableModelIds")
            .and_then(JsonValue::as_array)
            .and_then(|ids| ids.iter().map(JsonValue::as_str).collect::<Option<Vec<&str>>>()),
        _ => None,
    };

    match available {
        Some(ids) => models
            .iter()
            .filter(|model| ids.contains(&id(model)))
            .collect(),
        None => models.iter().collect(),
    }
}

/// The write callback of [`CredentialStore::modify`]: sees the current credential, returns the new
/// one or `None` to leave it unchanged.
pub type ModifyFn<'a> = Box<
    dyn FnOnce(Option<Credential>) -> BoxFuture<'a, Result<Option<Credential>, AuthError>>
        + Send
        + 'a,
>;

/// A failed `modify`: the callback's own error, the signal, or the store itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreError {
    Callback(AuthError),
    Aborted,
    Store(String),
}

/// App-owned credential storage keyed by provider id (`CredentialStore`).
pub trait CredentialStore: Send + Sync {
    fn read<'a>(
        &'a self,
        provider_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Credential>, String>>;
    fn list(&self) -> BoxFuture<'_, Result<Vec<CredentialInfo>, String>>;
    fn modify<'a>(
        &'a self,
        provider_id: &'a str,
        func: ModifyFn<'a>,
        signal: Option<&'a AbortSignal>,
    ) -> BoxFuture<'a, Result<Option<Credential>, StoreError>>;
    fn delete<'a>(&'a self, provider_id: &'a str) -> BoxFuture<'a, Result<(), String>>;
}

/// Runs `work` unless `signal` aborts first; checks `signal` first so a queued write whose signal
/// fired never starts.
async fn unless_aborted<T>(
    signal: Option<&AbortSignal>,
    work: impl Future<Output = Result<T, StoreError>>,
) -> Result<T, StoreError> {
    if is_aborted(signal) {
        return Err(StoreError::Aborted);
    }
    match select_two(cancelled(signal), work).await {
        Either::First(()) => Err(StoreError::Aborted),
        Either::Second(result) => result,
    }
}

struct AsyncLockState {
    locked: bool,
    waiters: VecDeque<OneshotSender<()>>,
}

struct AsyncLock {
    state: Arc<Mutex<AsyncLockState>>,
}

struct AsyncLockGuard {
    state: Arc<Mutex<AsyncLockState>>,
}

impl Drop for AsyncLockGuard {
    fn drop(&mut self) {
        let mut state = self.state.lock().expect("async lock state poisoned");
        while let Some(waiter) = state.waiters.pop_front() {
            if waiter.send(()).is_ok() {
                return;
            }
        }
        state.locked = false;
    }
}

impl AsyncLock {
    fn new() -> Self {
        AsyncLock {
            state: Arc::new(Mutex::new(AsyncLockState {
                locked: false,
                waiters: VecDeque::new(),
            })),
        }
    }

    async fn lock(&self) -> AsyncLockGuard {
        let receiver = {
            let mut state = self.state.lock().expect("async lock state poisoned");
            if !state.locked {
                state.locked = true;
                None
            } else {
                let (sender, receiver) = oneshot_channel();
                state.waiters.push_back(sender);
                Some(receiver)
            }
        };

        if let Some(receiver) = receiver {
            let _ = receiver.await;
        }
        AsyncLockGuard {
            state: Arc::clone(&self.state),
        }
    }
}

/// `auth.json` as a credential store, sharing the TypeScript product's file format and
/// `proper-lockfile` lock.
pub struct FileCredentialStore {
    path: PathBuf,
    local: AsyncLock,
}

impl FileCredentialStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        FileCredentialStore {
            path: path.into(),
            local: AsyncLock::new(),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn storage(&self) -> config::auth::AuthStorage {
        config::auth::AuthStorage::create(self.path.clone())
    }

    async fn open_locked_file(
        &self,
        signal: Option<&AbortSignal>,
    ) -> Result<(AsyncLockGuard, config::auth::LockedAuthFile), StoreError> {
        unless_aborted(signal, async {
            let local = self.local.lock().await;
            let path = self.path.clone();
            let file = ultron_async::spawn_blocking(move || config::auth::LockedAuthFile::open(&path))
                .await
                .ok_or_else(|| StoreError::Store("blocking task cancelled".into()))?
                .map_err(StoreError::Store)?;
            Ok((local, file))
        })
        .await
    }
}

fn parse_credential(value: &JsonValue, provider_id: &str) -> Result<Credential, String> {
    Credential::from_json(value)
        .ok_or_else(|| format!("Invalid auth.json credential for provider \"{provider_id}\""))
}

fn read_auth_map(file: &config::auth::LockedAuthFile) -> Result<JsonMap, StoreError> {
    let text = file.read().map_err(StoreError::Store)?;
    if text.trim().is_empty() {
        Ok(JsonMap::new())
    } else {
        config::auth::validate_auth_file(&text).map_err(StoreError::Store)
    }
}

fn persist_modified_credential(
    file: &config::auth::LockedAuthFile,
    data: &mut JsonMap,
    provider_id: &str,
    next: Credential,
) -> Result<Credential, StoreError> {
    data.insert(provider_id.to_string(), next.to_json());
    file.write(&jsrt::json::stringify_pretty(&JsonValue::Object(
        data.clone(),
    )))
    .map_err(StoreError::Store)?;
    Ok(next)
}

impl CredentialStore for FileCredentialStore {
    fn read<'a>(
        &'a self,
        provider_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Credential>, String>> {
        Box::pin(async move {
            let path = self.path.clone();
            let id = provider_id.to_string();
            let value = ultron_async::spawn_blocking(move || {
                config::auth::AuthStorage::create(path).read(&id)
            })
            .await
            .ok_or_else(|| "blocking task cancelled".to_string())??;
            value
                .as_ref()
                .map(|val| parse_credential(val, provider_id))
                .transpose()
        })
    }

    fn list(&self) -> BoxFuture<'_, Result<Vec<CredentialInfo>, String>> {
        Box::pin(async move {
            let mut storage = self.storage();
            let entries = storage.list()?;
            entries
                .into_iter()
                .map(|(provider_id, kind_val)| {
                    let kind = AuthType::from_json(&kind_val).ok_or_else(|| {
                        format!("Invalid auth.json credential for provider \"{provider_id}\"")
                    })?;
                    Ok(CredentialInfo { provider_id, kind })
                })
                .collect()
        })
    }

    fn modify<'a>(
        &'a self,
        provider_id: &'a str,
        func: ModifyFn<'a>,
        signal: Option<&'a AbortSignal>,
    ) -> BoxFuture<'a, Result<Option<Credential>, StoreError>> {
        Box::pin(async move {
            let (_local, file) = self.open_locked_file(signal).await?;
            let mut data = read_auth_map(&file)?;
            let current = data
                .get(provider_id)
                .map(|val| parse_credential(val, provider_id))
                .transpose()
                .map_err(StoreError::Store)?;

            let next = match func(current.clone()).await {
                Err(_) if is_aborted(signal) => return Err(StoreError::Aborted),
                next => next.map_err(StoreError::Callback)?,
            };

            let result = match next {
                Some(next) => {
                    Some(persist_modified_credential(&file, &mut data, provider_id, next)?)
                }
                None => current,
            };
            drop(file);
            if is_aborted(signal) {
                return Err(StoreError::Aborted);
            }
            Ok(result)
        })
    }

    fn delete<'a>(&'a self, provider_id: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let _local = self.local.lock().await;
            self.storage().delete(provider_id)
        })
    }
}

/// `AuthResolutionOverrides`.
#[derive(Clone, Debug, Default)]
pub struct AuthOverrides {
    pub api_key: Option<String>,
    pub env: Option<CredentialEnv>,
    /// Require this much remaining OAuth validity; five minutes by default.
    pub min_oauth_validity_ms: Option<f64>,
    pub signal: Option<AbortSignal>,
}

/// `resolveProviderAuth`: an explicit key wins; otherwise a stored credential owns the provider
/// (refreshing OAuth that expires within the validity window, once, under the store's lock);
/// ambient sources apply only when nothing is stored.
pub async fn resolve_provider_auth(
    provider_id: &str,
    auth: &ProviderAuth,
    credentials: &dyn CredentialStore,
    ctx: &dyn AuthContext,
    overrides: &AuthOverrides,
) -> Result<Option<AuthResult>, AuthError> {
    let signal = overrides.signal.clone().unwrap_or_default();
    if signal.aborted() {
        return Err(AuthError::Aborted);
    }

    let overlay;
    let request_ctx: &dyn AuthContext = match &overrides.env {
        Some(env) => {
            overlay = OverlayContext { base: ctx, env };
            &overlay
        }
        None => ctx,
    };

    if let (Some(key), Some(api_key)) = (&overrides.api_key, &auth.api_key) {
        let credential = ApiKeyCredential {
            key: Some(key.clone()),
            env: overrides.env.clone(),
        };
        return resolve_api_key(request_ctx, api_key.as_ref(), provider_id, Some(&credential)).await;
    }

    let stored = credentials.read(provider_id).await.map_err(|error| {
        AuthError::models(
            ModelsErrorCode::Auth,
            format!("Credential store read failed for {provider_id}"),
            Some(&error),
        )
    })?;
    if signal.aborted() {
        return Err(AuthError::Aborted);
    }

    resolve_stored_credential(
        provider_id,
        auth,
        stored,
        credentials,
        ctx,
        request_ctx,
        overrides,
        &signal,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper forwarding auth resolution context"
)]
async fn resolve_stored_credential(
    provider_id: &str,
    auth: &ProviderAuth,
    stored: Option<Credential>,
    credentials: &dyn CredentialStore,
    ctx: &dyn AuthContext,
    request_ctx: &dyn AuthContext,
    overrides: &AuthOverrides,
    signal: &AbortSignal,
) -> Result<Option<AuthResult>, AuthError> {
    match (stored, &auth.oauth, &auth.api_key) {
        (Some(Credential::OAuth(stored)), Some(oauth), _) => {
            resolve_stored_oauth(
                provider_id,
                oauth.as_ref(),
                stored,
                credentials,
                ctx,
                overrides,
                signal,
            )
            .await
        }
        (Some(Credential::ApiKey(mut stored)), _, Some(api_key)) => {
            if let Some(env) = &overrides.env {
                let target = stored.env.get_or_insert_default();
                for (name, val) in env {
                    target.insert(name.clone(), val.clone());
                }
            }
            resolve_api_key(request_ctx, api_key.as_ref(), provider_id, Some(&stored)).await
        }
        (Some(_), ..) => Ok(None),
        (None, _, Some(api_key)) => {
            resolve_api_key(request_ctx, api_key.as_ref(), provider_id, None).await
        }
        (None, _, None) => Ok(None),
    }
}

async fn resolve_api_key(
    ctx: &dyn AuthContext,
    api_key: &dyn ApiKeyAuth,
    provider_id: &str,
    credential: Option<&ApiKeyCredential>,
) -> Result<Option<AuthResult>, AuthError> {
    api_key.resolve(ctx, credential).await.map_err(|error| {
        AuthError::models(
            ModelsErrorCode::Auth,
            format!("API key auth failed for provider {provider_id}"),
            Some(&error),
        )
    })
}

async fn refresh_oauth_under_lock(
    provider_id: &str,
    oauth: &dyn OAuthAuth,
    current: Option<Credential>,
    now_ms: f64,
    minimum: f64,
    signal: AbortSignal,
) -> Result<Option<Credential>, AuthError> {
    let Some(Credential::OAuth(current)) = current else {
        return Ok(None);
    };
    if now_ms + minimum < current.expires {
        return Ok(None);
    }

    let result = ultron_async::timeout(
        OAUTH_REFRESH_TIMEOUT,
        oauth.refresh(&current, Some(signal)),
    )
    .await
    .unwrap_or_else(|_| Err(OPERATION_TIMED_OUT.into()));

    result.map(|next| Some(Credential::OAuth(next))).map_err(|err| {
        AuthError::models(
            ModelsErrorCode::OAuth,
            format!("OAuth refresh failed for {provider_id}"),
            Some(&err),
        )
    })
}

/// Double-checked OAuth refresh: an expiring token takes the store lock, is re-checked under it,
/// refreshed once, and persisted before the lock is released.
async fn resolve_stored_oauth(
    provider_id: &str,
    oauth: &dyn OAuthAuth,
    stored: OAuthCredential,
    credentials: &dyn CredentialStore,
    ctx: &dyn AuthContext,
    overrides: &AuthOverrides,
    signal: &AbortSignal,
) -> Result<Option<AuthResult>, AuthError> {
    let override_min = overrides.min_oauth_validity_ms.unwrap_or(0.0);
    let minimum = MIN_OAUTH_VALIDITY_MS.max(override_min);
    let expires_soon = move |cred: &OAuthCredential| ctx.now_ms() + minimum >= cred.expires;
    let mut credential = stored;

    if expires_soon(&credential) {
        let refresh_signal = signal.clone();
        let refresh: ModifyFn<'_> = Box::new(move |current| {
            let now = ctx.now_ms();
            Box::pin(refresh_oauth_under_lock(
                provider_id,
                oauth,
                current,
                now,
                minimum,
                refresh_signal,
            ))
        });

        let post = match credentials.modify(provider_id, refresh, Some(signal)).await {
            Ok(post) => post,
            Err(StoreError::Callback(error)) => return Err(error),
            Err(StoreError::Aborted) => return Err(AuthError::Aborted),
            Err(StoreError::Store(err)) => {
                return Err(AuthError::models(
                    ModelsErrorCode::Auth,
                    format!("Credential store modify failed for {provider_id}"),
                    Some(&err),
                ));
            }
        };

        let Some(Credential::OAuth(post)) = post else {
            return Ok(None);
        };
        credential = post;

        if overrides.min_oauth_validity_ms.is_some() && expires_soon(&credential) {
            return Err(AuthError::models(
                ModelsErrorCode::OAuth,
                format!("OAuth refresh returned a token that expires too soon for {provider_id}"),
                None,
            ));
        }
    }

    let auth = oauth.to_auth(&credential).map_err(|error| {
        AuthError::models(
            ModelsErrorCode::OAuth,
            format!("OAuth auth derivation failed for {provider_id}"),
            Some(&error),
        )
    })?;

    Ok(Some(AuthResult {
        auth,
        env: None,
        source: Some("OAuth".into()),
    }))
}

/// `mergeHeaders`: names compare case-insensitively; the override's spelling wins.
pub fn merge_headers(
    base: Option<&ProviderHeaders>,
    override_headers: Option<&ProviderHeaders>,
) -> Option<ProviderHeaders> {
    if base.is_none() && override_headers.is_none() {
        return None;
    }
    let mut merged = base.cloned().unwrap_or_default();
    for (name, value) in override_headers.into_iter().flatten() {
        let existing_keys: Vec<String> = merged
            .iter()
            .filter(|(existing, _)| existing.eq_ignore_ascii_case(name))
            .map(|(existing, _)| existing.clone())
            .collect();
        for existing in existing_keys {
            merged.shift_remove(&existing);
        }
        merged.insert(name.clone(), value.clone());
    }
    Some(merged)
}
