//! `auth.json` (`auth-storage.ts`): a JSON object of provider id to credential,
//! `api_key` or `oauth`, locked with `proper-lockfile`'s `auth.json.lock`
//! directory and written with mode 0600. No network refresh happens here.

use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ultron_json::{JsonMap, JsonValue};

use crate::json::parse;
use crate::lock::{LockGuard, Options, Retry, SYNC, Until, acquire, lock_path_for};

pub type AuthData = JsonMap;

/// The async TypeScript lock (`withLockAsync`): stale after 30 s, retried for
/// up to 30 s.
const AUTH_LOCK: Options = Options {
    stale: Duration::from_secs(30),
    retry: Retry {
        until: Until::Tries(1500),
        ..SYNC.retry
    },
    update: None,
};

/// `auth.json` held under its lock (`FileAuthStorageBackend.withLockAsync`):
/// the parent (0700) and an empty `{}` file (0600) are created when missing;
/// dropping it releases the lock.
pub struct LockedAuthFile {
    path: PathBuf,
    _lock: LockGuard,
}

impl LockedAuthFile {
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(dir) = path.parent().filter(|parent| !parent.exists()) {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .map_err(|err| err.to_string())?;
        }
        crate::paths::create_private_if_missing(path, "{}").map_err(|err| err.to_string())?;
        let lock = acquire(&lock_path_for(path), AUTH_LOCK).map_err(|err| err.to_string())?;
        Ok(LockedAuthFile {
            path: path.to_path_buf(),
            _lock: lock,
        })
    }

    pub fn read(&self) -> Result<String, String> {
        fs::read_to_string(&self.path).map_err(|err| err.to_string())
    }

    /// Replace the file's text (mode 0600, atomically).
    pub fn write(&self, text: &str) -> Result<(), String> {
        crate::paths::write_private(&self.path, text).map_err(|err| err.to_string())
    }
}

/// Run `func` on the file's text under the lock; `Some(next)` is written
/// before the lock is released.
pub(crate) fn with_locked_file<T>(
    path: &Path,
    func: impl FnOnce(&str) -> Result<(T, Option<String>), String>,
) -> Result<T, String> {
    let file = LockedAuthFile::open(path)?;
    let (result, next) = func(&file.read()?)?;
    if let Some(next) = next {
        file.write(&next)?;
    }
    Ok(result)
}

pub(crate) fn parse_data(content: &str) -> Result<AuthData, String> {
    if content.is_empty() {
        return Ok(AuthData::new());
    }
    match parse(content).map_err(|err| err.to_string())? {
        JsonValue::Object(map) => Ok(map),
        other => Err(format!("Invalid auth.json: expected an object, found {other}")),
    }
}

pub struct AuthStorage {
    path: PathBuf,
    data: AuthData,
}

impl AuthStorage {
    pub fn create(path: impl Into<PathBuf>) -> Self {
        let mut storage = AuthStorage {
            path: path.into(),
            data: AuthData::new(),
        };
        let _ = storage.reload();
        storage
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Re-read the file; a malformed file leaves the previous data in place.
    pub fn reload(&mut self) -> Result<(), String> {
        let data = with_locked_file(&self.path, |current| Ok((parse_data(current)?, None)))?;
        self.data = data;
        Ok(())
    }

    /// The stored credential, with an `api_key` template (`$VAR`, `${VAR}`)
    /// resolved against its `env` and the process environment.
    pub fn read(&mut self, provider: &str) -> Result<Option<JsonValue>, String> {
        self.reload()?;
        let Some(credential) = self.data.get(provider).cloned() else {
            return Ok(None);
        };
        resolve_stored_api_key(credential, &|name| std::env::var(name).ok())
    }

    /// Provider ids and credential types, in file order.
    pub fn list(&mut self) -> Result<Vec<(String, JsonValue)>, String> {
        self.reload()?;
        Ok(self
            .data
            .iter()
            .map(|(id, cred)| (id.clone(), cred.get("type").cloned().unwrap_or(JsonValue::Null)))
            .collect())
    }

    /// Replace one provider's credential with `updater(current)` under the
    /// lock; `None` leaves the file untouched and returns the current entry.
    pub fn modify(
        &mut self,
        provider: &str,
        updater: impl FnOnce(Option<&JsonValue>) -> Option<JsonValue>,
    ) -> Result<Option<JsonValue>, String> {
        let (result, data) = with_locked_file(&self.path, |content| {
            let mut data = parse_data(content)?;
            let Some(next) = updater(data.get(provider)) else {
                let current = data.get(provider).cloned();
                return Ok(((current, data), None));
            };
            data.insert(provider.to_string(), next.clone());
            let text = jsrt::json::stringify_pretty(&JsonValue::Object(data.clone()));
            Ok(((Some(next), data), Some(text)))
        })?;
        self.data = data;
        Ok(result)
    }

    pub fn delete(&mut self, provider: &str) -> Result<(), String> {
        let data = with_locked_file(&self.path, |content| {
            let mut data = parse_data(content)?;
            data.remove(provider);
            let text = jsrt::json::stringify_pretty(&JsonValue::Object(data.clone()));
            Ok((data, Some(text)))
        })?;
        self.data = data;
        Ok(())
    }
}

/// `AuthStorage.read`'s key resolution: an `api_key` credential's `key`
/// template (`$VAR`, `${VAR}`) resolved against its own `env`, then
/// `process_env`, or its `!command` run; a key naming an unset variable, or
/// whose command fails, is removed. Other credentials are returned as given.
pub fn resolve_stored_api_key(
    mut credential: JsonValue,
    process_env: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<JsonValue>, String> {
    if credential.get("type").and_then(JsonValue::as_str) != Some("api_key") {
        return Ok(Some(credential));
    }
    let Some(key) = credential.get("key").and_then(JsonValue::as_str).map(str::to_string) else {
        return Ok(Some(credential));
    };
    let env = credential
        .get("env")
        .and_then(JsonValue::as_object)
        .cloned()
        .unwrap_or_default();

    let lookup = |name: &str| {
        env.get(name)
            .and_then(JsonValue::as_str)
            .filter(|val| !val.is_empty())
            .map(str::to_string)
            .or_else(|| process_env(name))
    };

    let resolved = resolve_config_value(&key, &lookup)?;
    let object = credential
        .as_object_mut()
        .expect("api_key credential is an object");
    match resolved {
        Some(value) => object.insert("key".into(), value.into()),
        None => object.remove("key"),
    };
    Ok(Some(credential))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TemplatePart {
    Literal(String),
    Env(String),
}

fn env_name_len(text: &str) -> usize {
    let mut chars = text.char_indices();
    match chars.next() {
        Some((_, ch)) if ch.is_ascii_alphabetic() || ch == '_' => {}
        _ => return 0,
    }
    chars
        .find(|(_, ch)| !(ch.is_ascii_alphanumeric() || *ch == '_'))
        .map_or(text.len(), |(idx, _)| idx)
}

fn push_literal(parts: &mut Vec<TemplatePart>, value: &str) {
    if value.is_empty() {
        return;
    }
    if let Some(TemplatePart::Literal(previous)) = parts.last_mut() {
        previous.push_str(value);
    } else {
        parts.push(TemplatePart::Literal(value.to_string()));
    }
}

fn parse_braced<'a>(
    rest: &'a str,
    dollar: usize,
    after: &'a str,
    braced: &'a str,
    parts: &mut Vec<TemplatePart>,
) -> &'a str {
    let Some(end) = braced.find('}') else {
        push_literal(parts, "$");
        return after;
    };
    let name = &braced[..end];
    if !name.is_empty() && env_name_len(name) == name.len() {
        parts.push(TemplatePart::Env(name.to_string()));
    } else {
        push_literal(parts, &rest[dollar..dollar + end + 3]);
    }
    &braced[end + 1..]
}

/// `parseConfigValueTemplate`: `$NAME`, `${NAME}`, `$$` and `$!` escapes;
/// anything else stays literal.
fn parse_template(config: &str) -> Vec<TemplatePart> {
    let mut parts = Vec::new();
    let mut rest = config;
    while let Some(dollar) = rest.find('$') {
        push_literal(&mut parts, &rest[..dollar]);
        let after = &rest[dollar + 1..];
        if after.starts_with('$') || after.starts_with('!') {
            push_literal(&mut parts, &after[..1]);
            rest = &after[1..];
        } else if let Some(braced) = after.strip_prefix('{') {
            rest = parse_braced(rest, dollar, after, braced, &mut parts);
        } else {
            let len = env_name_len(after);
            if len > 0 {
                parts.push(TemplatePart::Env(after[..len].to_string()));
            } else {
                push_literal(&mut parts, "$");
            }
            rest = &after[len..];
        }
    }
    push_literal(&mut parts, rest);
    parts
}

/// How long a `!command` value may run (`execSync`'s `timeout: 10000`).
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
const COMMAND_CACHE_TTL: Duration = Duration::from_secs(300);
const COMMAND_FAILURE_TTL: Duration = Duration::from_secs(30);
const MAX_COMMAND_CACHE: usize = 256;

struct CachedCommand {
    value: Option<String>,
    expires: std::time::Instant,
}

static COMMAND_CACHE: std::sync::Mutex<Option<std::collections::HashMap<String, CachedCommand>>> =
    std::sync::Mutex::new(None);

/// `executeWithDefaultShell`: `/bin/sh -c <command>` with `envs` added to the
/// environment, stdin and stderr ignored, for at most ten seconds.
fn command_output(command: &str, envs: &[(String, String)]) -> Option<String> {
    use proc_shim::command::{Command, Stdio};
    let bound = signals::child::Bound {
        timeout: Some(COMMAND_TIMEOUT),
        ..Default::default()
    };
    let out = signals::child::run(
        Command::new("/bin/sh")
            .arg("-c")
            .arg(command)
            .envs(envs.iter().map(|(key, val)| (key, val)))
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
        None,
        bound,
    )
    .ok()?;
    if !out.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// `executeCommand`: a `!command` value (without its `!`), cached until TTL.
pub fn command_value(command: &str) -> Option<String> {
    let key = format!("!{command}");
    let now = std::time::Instant::now();
    if let Some(cached) = jsrt::sync::lock(&COMMAND_CACHE)
        .as_ref()
        .and_then(|cache| cache.get(&key))
        .filter(|entry| entry.expires > now)
    {
        return cached.value.clone();
    }
    let value = command_output(command, &[]);
    let ttl = if value.is_some() {
        COMMAND_CACHE_TTL
    } else {
        COMMAND_FAILURE_TTL
    };
    let mut guard = jsrt::sync::lock(&COMMAND_CACHE);
    let cache = guard.get_or_insert_with(Default::default);
    cache.retain(|_, entry| entry.expires > now);
    if cache.len() >= MAX_COMMAND_CACHE {
        cache.clear();
    }
    cache.insert(
        key,
        CachedCommand {
            value: value.clone(),
            expires: now + ttl,
        },
    );
    value
}

/// `clearConfigValueCache`: forget every cached `!command` result.
pub fn clear_command_cache() {
    *jsrt::sync::lock(&COMMAND_CACHE) = None;
}

/// `resolveConfigValue`: a `!command`'s trimmed output (cached), or the
/// template with its variables filled.
pub fn resolve_config_value(
    config: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<String>, String> {
    match config.strip_prefix('!') {
        Some(command) => Ok(command_value(command)),
        None => Ok(fill_template(config, env)),
    }
}

fn fill_template(config: &str, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let mut out = String::new();
    for part in parse_template(config) {
        match part {
            TemplatePart::Literal(lit) => out.push_str(&lit),
            TemplatePart::Env(name) => out.push_str(&env(&name).filter(|val| !val.is_empty())?),
        }
    }
    Some(out)
}

/// `!command` values run a shell command; everything else is a template.
pub fn is_command(config: &str) -> bool {
    config.starts_with('!')
}

/// `getConfigValueEnvVarNames`: the variables a template names, first
/// occurrence first.
pub fn env_names(config: &str) -> Vec<String> {
    if is_command(config) {
        return Vec::new();
    }
    let mut names: Vec<String> = Vec::new();
    for part in parse_template(config) {
        if let TemplatePart::Env(name) = part
            && !names.contains(&name)
        {
            names.push(name);
        }
    }
    names
}

/// `resolveConfigValueUncached`: `!command` output (run with `envs`), or the
/// template with its variables filled from `lookup`.
pub fn resolve_uncached(
    config: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
    envs: &[(String, String)],
) -> Option<String> {
    match config.strip_prefix('!') {
        Some(command) => command_output(command, envs),
        None => fill_template(config, lookup),
    }
}

/// `resolveConfigValueOrThrow`, with its messages.
pub fn resolve_or_err(
    config: &str,
    description: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
    envs: &[(String, String)],
) -> Result<String, String> {
    if let Some(value) = resolve_uncached(config, lookup, envs) {
        return Ok(value);
    }
    if let Some(command) = config.strip_prefix('!') {
        return Err(format!("Failed to resolve {description} from shell command: {command}"));
    }
    let missing: Vec<String> = env_names(config)
        .into_iter()
        .filter(|name| lookup(name).is_none_or(|val| val.is_empty()))
        .collect();
    Err(match missing.as_slice() {
        [] => format!("Failed to resolve {description}"),
        [one] => format!("Failed to resolve {description} from environment variable: {one}"),
        many => format!(
            "Failed to resolve {description} from environment variables: {}",
            many.join(", ")
        ),
    })
}

/// `resolveHeadersOrThrow`: every header resolved, in order; `None` when empty.
pub fn resolve_headers_or_err(
    headers: &[(String, String)],
    description: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
    envs: &[(String, String)],
) -> Result<Option<Vec<(String, String)>>, String> {
    let mut out = Vec::new();
    for (key, value) in headers {
        let resolved =
            resolve_or_err(value, &format!("{description} header \"{key}\""), lookup, envs)?;
        out.push((key.clone(), resolved));
    }
    Ok((!out.is_empty()).then_some(out))
}

fn is_valid_credential(credential: &JsonValue) -> bool {
    let Some(cred) = credential.as_object() else {
        return false;
    };
    match cred.get("type").and_then(JsonValue::as_str) {
        Some("api_key") => {
            cred.get("key").is_none_or(JsonValue::is_string)
                && cred.get("env").is_none_or(|env| {
                    env.as_object()
                        .is_some_and(|map| map.values().all(JsonValue::is_string))
                })
        }
        Some("oauth") => {
            cred.get("access").is_some_and(JsonValue::is_string)
                && cred.get("refresh").is_some_and(JsonValue::is_string)
                && cred
                    .get("expires")
                    .and_then(JsonValue::as_f64)
                    .is_some_and(f64::is_finite)
        }
        _ => false,
    }
}

/// `ReadOnlyAuthStorage`'s validation: every entry an `api_key` or a complete
/// `oauth` credential.
pub fn validate_auth_file(content: &str) -> Result<AuthData, String> {
    let parsed = parse(content).map_err(|err| format!("Failed to read auth.json: {err}"))?;
    let JsonValue::Object(data) = parsed else {
        return Err("Invalid auth.json: expected an object".into());
    };
    for (provider, credential) in &data {
        if !is_valid_credential(credential) {
            return Err(format!("Invalid auth.json credential for provider \"{provider}\""));
        }
    }
    Ok(data)
}

/// Read and parse all stored credentials from `auth.json` once; `None` when
/// missing or malformed.
pub fn read_stored_credentials(path: &Path) -> Option<AuthData> {
    let content = fs::read_to_string(path).ok()?;
    match parse(&content).ok()? {
        JsonValue::Object(map) => Some(map),
        _ => None,
    }
}

/// `readStoredCredential`: the raw entry, or `None` when missing or malformed.
pub fn read_stored_credential(path: &Path, provider: &str) -> Option<JsonValue> {
    read_stored_credentials(path)?.get(provider).cloned()
}

fn authority(url: &str) -> Option<(String, String)> {
    let (scheme, rest) = jsrt::string::trim(url).split_once("://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let host_port = rest[..end]
        .rsplit_once('@')
        .map_or(&rest[..end], |(_, host)| host);
    (!scheme.is_empty() && !host_port.is_empty())
        .then(|| (scheme.to_ascii_lowercase(), host_port.to_ascii_lowercase()))
}

/// `scheme://host[:port]` of `url`, the part a stored key is bound to.
pub fn url_origin(url: &str) -> Option<String> {
    authority(url).map(|(scheme, host_port)| format!("{scheme}://{host_port}"))
}

/// `url` without its `user:pass@`, for messages.
pub fn display_url(url: &str) -> String {
    match jsrt::string::trim(url).split_once("://") {
        Some((scheme, rest)) => {
            let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            match rest[..end].rsplit_once('@') {
                Some((_, host)) => format!("{scheme}://{host}{}", &rest[end..]),
                None => url.to_string(),
            }
        }
        None => url.to_string(),
    }
}

/// A service a credential may be sent to: https, or plain http to this machine
/// only (`localhost`, `127.0.0.0/8`, `[::1]`).
pub fn secure_url(url: &str) -> Result<(), String> {
    let (scheme, host_port) =
        authority(url).ok_or_else(|| format!("{} is not a URL", display_url(url)))?;
    let host = match host_port.strip_prefix('[') {
        Some(ipv6) => ipv6.split(']').next().unwrap_or_default().to_string(),
        None => host_port
            .rsplit_once(':')
            .map_or(host_port.as_str(), |(host, _)| host)
            .to_string(),
    };
    let loopback = host == "localhost"
        || host == "::1"
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback());
    match scheme.as_str() {
        "https" => Ok(()),
        "http" if loopback => Ok(()),
        _ => Err(format!(
            "{} is not https: a credential goes over plain http only to this machine",
            display_url(url)
        )),
    }
}

/// A service's credential: its environment variable (and any alias variables
/// checked after it) and its `auth.json` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServiceKey {
    pub entry: &'static str,
    pub env: &'static str,
    pub env_aliases: &'static [&'static str],
}

impl ServiceKey {
    const fn define(
        entry: &'static str,
        env: &'static str,
        env_aliases: &'static [&'static str],
    ) -> Self {
        Self {
            entry,
            env,
            env_aliases,
        }
    }
}

/// SubQ's Decisions API (Snap).
pub const SUBQ_KEY: ServiceKey =
    ServiceKey::define("judge:subq", "SUBQUADRATIC_API_KEY", &["SUBQ_API_KEY"]);
/// TypeSafe's Jev.
pub const TYPESAFE_KEY: ServiceKey =
    ServiceKey::define("judge:typesafe", "TYPESAFE_API_KEY", &[]);
/// A d1 server.
pub const D1_KEY: ServiceKey =
    ServiceKey::define("judge:d1", "ULTRON_D1_KEY", &[]);
/// The password of `graph.neo4j.user`.
pub const NEO4J_PASSWORD: ServiceKey =
    ServiceKey::define("graph:neo4j", "NEO4J_PASSWORD", &[]);

/// Where a service's credential comes from now (never the credential itself).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyOrigin {
    Env,
    /// In `auth.json`, bound to this origin.
    Stored(String),
    Unset,
}

fn given(value: Option<String>) -> Option<String> {
    value.filter(|val| !jsrt::string::trim(val).is_empty())
}

fn stored(key: &ServiceKey, auth_path: &Path) -> Option<(String, Option<String>)> {
    let entry = AuthStorage::create(auth_path).read(key.entry).ok()??;
    let value = given(entry.get("key").and_then(JsonValue::as_str).map(str::to_string))
        .filter(|_| entry.get("type").and_then(JsonValue::as_str) == Some("api_key"))?;
    let origin = entry
        .get("origin")
        .and_then(JsonValue::as_str)
        .map(str::to_string);
    Some((value, origin))
}

fn env_value(key: &ServiceKey, var: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    std::iter::once(key.env)
        .chain(key.env_aliases.iter().copied())
        .find_map(|name| given(var(name)))
}

/// Where `key` comes from now: its environment variable (or alias), else its
/// `auth.json` entry.
pub fn key_origin(
    key: &ServiceKey,
    var: &dyn Fn(&str) -> Option<String>,
    auth_path: &Path,
) -> KeyOrigin {
    if env_value(key, var).is_some() {
        return KeyOrigin::Env;
    }
    match stored(key, auth_path) {
        Some((_, origin)) => KeyOrigin::Stored(origin.unwrap_or_default()),
        None => KeyOrigin::Unset,
    }
}

/// `key` for a request to `url`, read now: its environment variable (or alias),
/// else its `auth.json` entry when saved for `url`'s origin.
pub fn service_key(
    key: &ServiceKey,
    var: &dyn Fn(&str) -> Option<String>,
    auth_path: &Path,
    url: &str,
) -> Result<Option<String>, String> {
    let from_env = env_value(key, var);
    let from_store = match from_env {
        Some(_) => None,
        None => stored(key, auth_path),
    };
    if from_env.is_none() && from_store.is_none() {
        return Ok(None);
    }
    secure_url(url)?;
    if let Some(value) = from_env {
        return Ok(Some(value));
    }
    let (value, origin) = from_store.expect("checked above");
    let target = url_origin(url);
    if origin.is_none() || origin != target {
        return Err(format!(
            "the {} credential in auth.json was saved for {}, not {} \
             (save it again for this server with `ultron setup`, or set {})",
            key.entry,
            origin.as_deref().unwrap_or("no server"),
            target.as_deref().unwrap_or(url),
            key.env
        ));
    }
    Ok(Some(value))
}

/// An environment's lookup, shared across threads.
pub type Vars = std::sync::Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// A service's credential for the URL a request goes to ([`service_key`]).
pub type ServiceKeySource =
    std::sync::Arc<dyn Fn(&str) -> Result<Option<String>, String> + Send + Sync>;

/// [`service_key`] of `key` with the environment `var` and `auth_path`.
pub fn service_key_source(
    key: ServiceKey,
    var: Vars,
    auth_path: PathBuf,
) -> ServiceKeySource {
    std::sync::Arc::new(move |url: &str| service_key(&key, &*var, &auth_path, url))
}

/// Save `value` as `key`'s `auth.json` credential, bound to `url`'s origin.
pub fn save_service_key(
    auth_path: &Path,
    key: &ServiceKey,
    value: &str,
    url: &str,
) -> Result<(), String> {
    let origin = url_origin(url).ok_or_else(|| format!("{} is not a URL", display_url(url)))?;
    let mut entry = JsonMap::new();
    entry.insert("type".into(), JsonValue::from("api_key"));
    entry.insert("key".into(), JsonValue::from(jsrt::string::trim(value)));
    entry.insert("origin".into(), JsonValue::from(origin));
    AuthStorage::create(auth_path)
        .modify(key.entry, |_| Some(JsonValue::Object(entry)))
        .map(|_| ())
}
