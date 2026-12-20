//! `mcp.json` server configuration (`core/mcp-servers.ts`, `extensions/mcp/config.ts`).
//!
//! Servers come from `<agentDir>/mcp.json` and, for trusted projects, `<cwd>/.pi/mcp.json`;
//! project entries replace global ones with the same name. Entries stay JSON objects so unknown
//! fields survive. In Ultron MCP tools are never model tools: the kernel's `mcp` namespace reaches
//! them, and of `exposure` only `hidden` has an effect.

use std::path::{Path, PathBuf};
use ultron_encoding::Url;
use ultron_json::{JsonMap, JsonValue};

const EXPOSURES: [&str; 4] = ["codemode", "deferred", "direct", "hidden"];
const LIFECYCLES: [&str; 4] = ["lazy", "eager", "keep-alive", "lazy-keep-alive"];
const LOOPBACK_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "[::1]"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Global,
    Project,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Global => "global",
            Scope::Project => "project",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ServerEntry {
    pub name: String,
    /// The validated server object (`command` = stdio, `url` = streamable HTTP).
    pub config: JsonMap,
    pub source: String,
    pub scope: Scope,
}

impl ServerEntry {
    pub fn enabled(&self) -> bool {
        self.config.get("enabled") != Some(&JsonValue::Bool(false))
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LoadedConfig {
    pub servers: Vec<ServerEntry>,
    pub errors: Vec<String>,
}

/// Namespace of a server's tools: `mcp__<server>` with `-` replaced by `_`.
pub fn mcp_namespace(server: &str) -> String {
    format!("mcp__{}", server.replace('-', "_"))
}

fn is_string_record(value: &JsonValue) -> bool {
    value
        .as_object()
        .is_some_and(|map| map.values().all(JsonValue::is_string))
}

fn is_exposure(value: &JsonValue) -> bool {
    value.as_str().is_some_and(|name| EXPOSURES.contains(&name))
}

fn resolve_alias(value: &JsonValue) -> JsonValue {
    if value.as_str() == Some("codemode-deferred") {
        JsonValue::from("codemode")
    } else {
        value.clone()
    }
}

/// `new URL(value)` when it parses (`URL.canParse`).
fn parse_url(value: &JsonValue) -> Option<Url> {
    value.as_str().and_then(|raw| Url::parse(raw).ok())
}

fn hostname(url: &Url) -> String {
    url.host_str().unwrap_or_default().to_string()
}

fn is_loopback(url: &Url) -> bool {
    LOOPBACK_HOSTS.contains(&hostname(url).as_str())
}

/// Whether a redirect URI can be served by the loopback callback server.
pub fn is_loopback_redirect_uri(value: &str) -> bool {
    Url::parse(value).is_ok_and(|url| {
        url.scheme() == "http"
            && is_loopback(&url)
            && url.query().is_none_or(str::is_empty)
            && url.fragment().is_none_or(str::is_empty)
    })
}

fn validate_oauth_callback(oauth: &JsonMap) -> Option<String> {
    let port = oauth.get("callbackPort");
    if let Some(port) = port
        && !port
            .as_f64()
            .is_some_and(|num| num.fract() == 0.0 && (1.0..=65535.0).contains(&num))
    {
        return Some("oauth.callbackPort must be a port number".into());
    }

    let callback = oauth.get("callbackUrl")?;
    let Some(url) = callback
        .as_str()
        .filter(|raw| is_loopback_redirect_uri(raw))
        .and_then(|raw| Url::parse(raw).ok())
    else {
        return Some(
            concat!(
                "oauth.callbackUrl must be an http URI on localhost, ",
                "127.0.0.1, or [::1] without query or fragment",
            )
            .into(),
        );
    };

    if let (Some(url_port), Some(port)) = (url.port(), port.and_then(JsonValue::as_f64))
        && f64::from(url_port) != port
    {
        return Some("oauth.callbackUrl and oauth.callbackPort name different ports".into());
    }
    None
}

fn validate_oauth_metadata_url(oauth: &JsonMap) -> Option<String> {
    let metadata = oauth.get("authServerMetadataUrl")?;
    let valid = parse_url(metadata)
        .is_some_and(|url| url.scheme() == "https" || (url.scheme() == "http" && is_loopback(&url)));
    (!valid).then(|| {
        "oauth.authServerMetadataUrl must be an https URL, or http on localhost, 127.0.0.1, or [::1]"
            .into()
    })
}

fn validate_oauth(value: Option<&JsonValue>) -> Option<String> {
    let oauth = match value? {
        JsonValue::Object(map) => map,
        _ => return Some("oauth must be an object".into()),
    };

    for key in ["clientId", "clientSecret", "scope"] {
        if oauth.get(key).is_some_and(|item| !item.is_string()) {
            return Some(format!("oauth.{key} must be a string"));
        }
    }
    if let Some(error) = validate_oauth_callback(oauth) {
        return Some(error);
    }
    if oauth
        .get("clientName")
        .is_some_and(|item| item.as_str().is_none_or(|text| text.trim().is_empty()))
    {
        return Some("oauth.clientName must be a non-empty string".into());
    }
    validate_oauth_metadata_url(oauth)
}

fn apply_adapter_bearer(value: &mut JsonMap) {
    let non_empty = |map: &JsonMap, key: &str| {
        map.get(key)
            .and_then(JsonValue::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    };
    let bearer = non_empty(value, "bearerToken")
        .or_else(|| non_empty(value, "bearerTokenEnv").map(|env_name| format!("${{{env_name}}}")));

    if let Some(bearer) = bearer
        && value.get("url").is_some_and(JsonValue::is_string)
    {
        let mut headers = value
            .get("headers")
            .and_then(JsonValue::as_object)
            .cloned()
            .unwrap_or_default();
        let has_authorization = headers
            .keys()
            .any(|header| header.eq_ignore_ascii_case("authorization"));
        if !has_authorization && !bearer.starts_with('!') {
            headers.insert("Authorization".into(), JsonValue::from(format!("Bearer {bearer}")));
            value.insert("headers".into(), JsonValue::Object(headers));
        }
    }

    value.remove("bearerToken");
    value.remove("bearerTokenEnv");
}

/// One server entry as pi-mcp-adapter wrote it, translated to the validated shape. `defaults` are
/// the adapter's top-level `settings`.
pub fn normalize_adapter_server_config(raw: &JsonValue, defaults: &JsonValue) -> JsonValue {
    let Some(raw) = raw.as_object() else {
        return raw.clone();
    };
    let mut value = raw.clone();
    if value.get("disabled") == Some(&JsonValue::Bool(true)) && !value.contains_key("enabled") {
        value.insert("enabled".into(), JsonValue::Bool(false));
    }
    value.remove("disabled");

    let timeout_ms = value
        .get("requestTimeoutMs")
        .or_else(|| defaults.get("requestTimeoutMs"))
        .and_then(JsonValue::as_f64);
    if !value.contains_key("timeout")
        && let Some(millis) = timeout_ms.filter(|millis| *millis > 0.0)
    {
        value.insert("timeout".into(), jsrt::json::number(millis / 1000.0));
    }
    value.remove("requestTimeoutMs");

    if value.get("auth").is_some_and(JsonValue::is_string) {
        value.remove("auth");
    }
    apply_adapter_bearer(&mut value);
    JsonValue::Object(value)
}

/// `*` matches any characters; everything else is literal.
fn pattern_matches(pattern: &str, name: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    let (first, rest) = (parts[0], &parts[1..]);
    let Some(mut remaining) = name.strip_prefix(first) else {
        return false;
    };
    for (index, part) in rest.iter().enumerate() {
        if index == rest.len() - 1 {
            return remaining.ends_with(part);
        }
        match remaining.find(part) {
            Some(offset) => remaining = &remaining[offset + part.len()..],
            None => return false,
        }
    }
    remaining.is_empty()
}

/// Exposure of one tool: its `toolExposure` entry (exact name first, then the first matching
/// pattern), else the server's `exposure`, else `codemode`.
pub fn tool_exposure(config: &JsonMap, tool: &str) -> String {
    let overrides = config.get("toolExposure").and_then(JsonValue::as_object);
    if let Some(overrides) = overrides {
        if let Some(exact) = overrides.get(tool).and_then(JsonValue::as_str) {
            return exact.into();
        }
        for (pattern, exposure) in overrides {
            if pattern.contains('*') && pattern_matches(pattern, tool) {
                return exposure.as_str().unwrap_or_default().into();
            }
        }
    }
    config
        .get("exposure")
        .and_then(JsonValue::as_str)
        .unwrap_or("codemode")
        .into()
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn quoted_list(list: &[&str]) -> String {
    list.iter()
        .map(|item| format!("\"{item}\""))
        .collect::<Vec<_>>()
        .join(", ")
}

fn validate_common_server_fields(name: &str, value: &JsonMap) -> Result<(), String> {
    let exposures = quoted_list(&EXPOSURES);
    if value
        .get("lifecycle")
        .is_some_and(|item| !item.as_str().is_some_and(|lifecycle| LIFECYCLES.contains(&lifecycle)))
    {
        return Err(format!(
            "server \"{name}\": lifecycle must be one of {}",
            quoted_list(&LIFECYCLES)
        ));
    }
    if value.get("exposure").is_some_and(|item| !is_exposure(item)) {
        return Err(format!("server \"{name}\": exposure must be one of {exposures}"));
    }
    if let Some(tools) = value.get("toolExposure") {
        let Some(tools) = tools.as_object() else {
            return Err(format!(
                "server \"{name}\": toolExposure must map tool names to exposures"
            ));
        };
        if let Some((tool, _)) = tools.iter().find(|(_, item)| !is_exposure(item)) {
            return Err(format!(
                "server \"{name}\": toolExposure \"{tool}\" must be one of {exposures}"
            ));
        }
    }
    if value.get("enabled").is_some_and(|item| !item.is_boolean()) {
        return Err(format!("server \"{name}\": enabled must be a boolean"));
    }
    if value.get("description").is_some_and(|item| !item.is_string()) {
        return Err(format!("server \"{name}\": description must be a string"));
    }
    if value
        .get("timeout")
        .is_some_and(|item| !item.as_f64().is_some_and(|seconds| seconds > 0.0))
    {
        return Err(format!(
            "server \"{name}\": timeout must be a positive number of seconds"
        ));
    }
    Ok(())
}

fn validate_http_server(name: &str, value: &JsonMap) -> Result<(), String> {
    let Some(url) = value
        .get("url")
        .and_then(parse_url)
        .filter(|parsed| parsed.scheme() == "http" || parsed.scheme() == "https")
    else {
        return Err(format!("server \"{name}\": url must be an http or https URL"));
    };
    if value.get("headers").is_some_and(|item| !is_string_record(item)) {
        return Err(format!("server \"{name}\": headers must map names to strings"));
    }
    if let Some(error) = validate_oauth(value.get("oauth")) {
        return Err(format!("server \"{name}\": {error}"));
    }
    if let Some(auth) = value.get("auth") {
        let valid_provider = auth
            .get("provider")
            .and_then(JsonValue::as_str)
            .is_some_and(|provider| !provider.is_empty());
        if !valid_provider || !auth.is_object() {
            return Err(format!("server \"{name}\": auth.provider must be a provider name"));
        }
        if url.scheme() != "https" && !is_loopback(&url) {
            return Err(format!(
                "server \"{name}\": auth requires an https URL, or http on localhost, 127.0.0.1, or [::1]"
            ));
        }
    }
    Ok(())
}

fn validate_stdio_server(name: &str, value: &JsonMap) -> Result<(), String> {
    if value
        .get("args")
        .is_some_and(|item| !item.as_array().is_some_and(|args| args.iter().all(JsonValue::is_string)))
    {
        return Err(format!("server \"{name}\": args must be an array of strings"));
    }
    if value.get("env").is_some_and(|item| !is_string_record(item)) {
        return Err(format!("server \"{name}\": env must map names to strings"));
    }
    if value.get("cwd").is_some_and(|item| !item.is_string()) {
        return Err(format!("server \"{name}\": cwd must be a string"));
    }
    if value.get("inheritEnv").is_some_and(|item| !item.is_boolean()) {
        return Err(format!("server \"{name}\": inheritEnv must be a boolean"));
    }
    Ok(())
}

fn resolve_exposure_aliases(value: &mut JsonMap) {
    if let Some(exposure) = value.get("exposure").map(resolve_alias) {
        value.insert("exposure".into(), exposure);
    }
    if let Some(JsonValue::Object(tools)) = value.get_mut("toolExposure") {
        for (_, entry) in tools.iter_mut() {
            *entry = resolve_alias(entry);
        }
    }
}

fn validate_server_transport(name: &str, value: &JsonMap) -> Result<(), String> {
    let kind = value.get("type").and_then(JsonValue::as_str);
    let has_type = value.contains_key("type");
    if kind == Some("sse") {
        return Err(format!(
            "server \"{name}\": legacy SSE transport is not supported; use the streamable HTTP URL"
        ));
    }
    if value.get("url").is_some_and(JsonValue::is_string)
        && (!has_type || matches!(kind, Some("http" | "streamable-http")))
    {
        return validate_http_server(name, value);
    }
    if value.get("command").is_some_and(JsonValue::is_string)
        && (!has_type || kind == Some("stdio"))
    {
        return validate_stdio_server(name, value);
    }
    Err(format!(
        "server \"{name}\" needs either \"command\" (stdio) or \"url\" (streamable HTTP)"
    ))
}

/// Validates one `mcpServers` entry; returns the entry with exposure aliases resolved, or the
/// error message.
pub fn validate_server_config(name: &str, raw: &JsonValue) -> Result<JsonMap, String> {
    if !valid_name(name) {
        return Err(format!(
            "invalid server name \"{name}\" (use letters, digits, \"_\" and \"-\")"
        ));
    }
    let Some(raw) = raw.as_object() else {
        return Err(format!("server \"{name}\" must be an object"));
    };

    let mut value = raw.clone();
    resolve_exposure_aliases(&mut value);
    validate_common_server_fields(name, &value)?;
    validate_server_transport(name, &value)?;
    Ok(value)
}

fn insert_server_entry(
    shown: &str,
    scope: Scope,
    name: &str,
    raw: &JsonValue,
    defaults: &JsonValue,
    loaded: &mut LoadedConfig,
) {
    let normalized = normalize_adapter_server_config(raw, defaults);
    let config = match validate_server_config(name, &normalized) {
        Ok(config) => config,
        Err(error) => {
            loaded.errors.push(format!("{shown}: {error}"));
            return;
        }
    };

    let namespace = mcp_namespace(name);
    if let Some(clash) = loaded
        .servers
        .iter()
        .find(|server| server.name != name && mcp_namespace(&server.name) == namespace)
    {
        loaded.errors.push(format!(
            "{shown}: server \"{name}\" conflicts with \"{}\"",
            clash.name
        ));
        return;
    }

    if scope == Scope::Project && config.contains_key("url") && config.contains_key("auth") {
        loaded.errors.push(format!(
            "{shown}: server \"{name}\": auth is only allowed in the global mcp.json"
        ));
        return;
    }

    let entry = ServerEntry {
        name: name.to_string(),
        config,
        source: shown.to_string(),
        scope,
    };
    match loaded.servers.iter_mut().find(|server| server.name == name) {
        Some(existing) => *existing = entry,
        None => loaded.servers.push(entry),
    }
}

fn read_config_file(path: &Path, scope: Scope, loaded: &mut LoadedConfig) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    let shown = path.display().to_string();
    let parsed = match ultron_json::parse(&text) {
        Ok(parsed) => parsed,
        Err(error) => {
            loaded.errors.push(format!("{shown}: {error}"));
            return;
        }
    };

    let servers = parsed.get("mcpServers");
    if !parsed.is_object() || servers.is_some_and(|item| !item.is_object()) {
        loaded.errors.push(format!(
            "{shown}: expected an object with an \"mcpServers\" object"
        ));
        return;
    }
    if parsed
        .get("autoEnableCodemode")
        .is_some_and(|value| !value.is_boolean())
    {
        loaded
            .errors
            .push(format!("{shown}: autoEnableCodemode must be a boolean"));
    }

    let defaults = parsed
        .get("settings")
        .filter(|item| item.is_object())
        .cloned()
        .unwrap_or_else(|| JsonValue::Object(JsonMap::new()));
    for (name, raw) in servers.and_then(JsonValue::as_object).into_iter().flatten() {
        insert_server_entry(&shown, scope, name, raw, &defaults, loaded);
    }
}

/// A project's MCP server configuration, `.pi/mcp.json` (the global one is
/// [`config::paths::AgentPaths::mcp`]).
pub fn project_path(cwd: &Path) -> PathBuf {
    cwd.join(config::paths::CONFIG_DIR_NAME).join("mcp.json")
}

/// Global and (when trusted) project configuration. Disabled servers are included with
/// `enabled: false`.
pub fn load_config(agent_dir: &Path, cwd: &Path, project_trusted: bool) -> LoadedConfig {
    let mut loaded = LoadedConfig::default();
    read_config_file(
        &config::paths::AgentPaths::new(agent_dir).mcp(),
        Scope::Global,
        &mut loaded,
    );
    if project_trusted {
        read_config_file(&project_path(cwd), Scope::Project, &mut loaded);
    }
    loaded
}
