//! OAuth for remote MCP servers (`packages/mcp/src/oauth`, adapted there from the MCP TypeScript
//! SDK, MIT; and `extensions/mcp/oauth.ts`): discovery of the protected resource and its
//! authorization server, dynamic client registration, the PKCE authorization code flow against a
//! loopback callback, refresh with rotating refresh tokens, and the per-server credential store in
//! `<agentDir>/mcp-auth.json`.
//!
//! Connections never start a browser flow on their own: they send the stored access token and,
//! after a 401, try the stored refresh token; when that is not possible they need sign-in, which
//! `/mcp login` runs.

pub mod callback;
pub mod flow;
pub mod signin;
pub mod store;

use std::fmt;
use ultron_encoding::Url;
use ultron_json::{JsonMap, JsonValue};

/// An OAuth failure, displayed as the TypeScript error's message.
#[derive(Debug, Clone, PartialEq)]
pub enum OAuthError {
    /// A network failure (`TypeError` from fetch).
    Network(String),
    /// An OAuth error response (`OAuthError`): `code` is the `error` field.
    OAuth { code: String, message: String },
    /// `OAuthIssuerMismatchError`, `OAuthInsecureEndpointError`, `OAuthRegistrationError`: the
    /// message.
    Refused(String),
    /// `McpOAuthAuthorizationRequiredError`: the user has to sign in.
    AuthorizationRequired,
    /// `McpSignInCancelledError`.
    Cancelled,
    Other(String),
}

impl fmt::Display for OAuthError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OAuthError::Network(message)
            | OAuthError::OAuth { message, .. }
            | OAuthError::Refused(message)
            | OAuthError::Other(message) => formatter.write_str(message),
            OAuthError::AuthorizationRequired => {
                formatter.write_str("MCP OAuth authorization requires user interaction")
            }
            OAuthError::Cancelled => formatter.write_str("Sign-in cancelled"),
        }
    }
}

impl From<String> for OAuthError {
    fn from(message: String) -> Self {
        OAuthError::Other(message)
    }
}

/// A server's `WWW-Authenticate` challenge (`OAuthChallenge`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Challenge {
    pub resource_metadata_url: Option<String>,
    pub scope: Option<String>,
    pub error: Option<String>,
    pub error_description: Option<String>,
}

/// One `name=value` or `name="value"` field of a challenge; an empty value counts as absent.
fn challenge_field(header: &str, name: &str) -> Option<String> {
    let lower = header.to_ascii_lowercase();
    let needle = format!("{}=", name.to_ascii_lowercase());
    let mut from = 0;
    while let Some(found) = lower[from..].find(&needle) {
        let offset = from + found;
        let boundary = offset == 0
            || matches!(
                header.as_bytes()[offset - 1],
                b',' | b' ' | b'\t' | b'\n' | b'\r'
            );
        from = offset + needle.len();
        if !boundary {
            continue;
        }
        let rest = &header[from..];
        let unquoted = || {
            rest.split(|ch: char| ch.is_whitespace() || ch == ',')
                .next()
                .unwrap_or("")
        };
        let value = match rest.strip_prefix('"') {
            Some(quoted) if quoted.contains('"') => quoted.split('"').next().unwrap_or(""),
            _ => unquoted(),
        };
        return (!value.is_empty()).then(|| value.to_string());
    }
    None
}

/// `parseWwwAuthenticate`: a Bearer (or DPoP) challenge's resource metadata URL, scope and error.
pub fn parse_www_authenticate(header: Option<&str>) -> Challenge {
    let Some(header) = header.filter(|text| !text.is_empty()) else {
        return Challenge::default();
    };
    let scheme = header
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if scheme != "bearer" && scheme != "dpop" {
        return Challenge::default();
    }
    Challenge {
        resource_metadata_url: challenge_field(header, "resource_metadata")
            .and_then(|raw| Url::parse(&raw).ok())
            .map(|url| url.to_string()),
        scope: challenge_field(header, "scope"),
        error: challenge_field(header, "error"),
        error_description: challenge_field(header, "error_description"),
    }
}

/// `null` and `""` count as absent: servers send them for fields they have no value for.
fn is_absent(value: Option<&JsonValue>) -> bool {
    matches!(value, None | Some(JsonValue::Null)) || value.and_then(JsonValue::as_str) == Some("")
}

fn required_string(value: Option<&JsonValue>, name: &str) -> Result<String, String> {
    value
        .and_then(JsonValue::as_str)
        .filter(|text| !text.is_empty())
        .map(String::from)
        .ok_or_else(|| format!("Invalid {name}"))
}

fn optional_string(value: Option<&JsonValue>, name: &str) -> Result<Option<JsonValue>, String> {
    if is_absent(value) {
        return Ok(None);
    }
    required_string(value, name).map(|text| Some(JsonValue::String(text)))
}

fn optional_strings(
    value: Option<&JsonValue>,
    name: &str,
) -> Result<Option<Vec<String>>, String> {
    match value {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::Array(items)) if items.iter().all(JsonValue::is_string) => Ok(Some(
            items
                .iter()
                .filter_map(JsonValue::as_str)
                .map(String::from)
                .collect(),
        )),
        Some(_) => Err(format!("Invalid {name}")),
    }
}

/// A URL that parses and is not `javascript:`, `data:` or `vbscript:`.
fn safe_url(value: Option<&JsonValue>, name: &str) -> Result<String, String> {
    let text = required_string(value, name)?;
    let url = Url::parse(&text).map_err(|_| format!("Invalid {name}"))?;
    if ["javascript", "data", "vbscript"].contains(&url.scheme()) {
        return Err(format!("Invalid {name}"));
    }
    Ok(text)
}

fn optional_url(value: Option<&JsonValue>, name: &str) -> Result<Option<JsonValue>, String> {
    if is_absent(value) {
        return Ok(None);
    }
    safe_url(value, name).map(|text| Some(JsonValue::String(text)))
}

fn require_object<'a>(value: &'a JsonValue, name: &str) -> Result<&'a JsonMap, String> {
    value.as_object().ok_or_else(|| format!("Invalid {name}"))
}

/// `compact({...input, key: value})`: a value replaces the key in place (or is appended); `None`
/// removes it.
fn set_optional(map: &mut JsonMap, key: &str, value: Option<JsonValue>) {
    match value {
        Some(value) => {
            map.insert(key.into(), value);
        }
        None => {
            map.remove(key);
        }
    }
}

fn string_array(items: Option<Vec<String>>) -> Option<JsonValue> {
    items.map(|list| JsonValue::Array(list.into_iter().map(JsonValue::String).collect()))
}

pub fn parse_resource_metadata(value: &JsonValue) -> Result<JsonValue, String> {
    let input = require_object(value, "OAuth protected resource metadata")?;
    let mut out = input.clone();
    let resource = safe_url(
        input.get("resource"),
        "OAuth protected resource metadata resource",
    )?;
    set_optional(&mut out, "resource", Some(JsonValue::String(resource)));

    let servers = optional_strings(input.get("authorization_servers"), "authorization_servers")?
        .map(|servers| {
            servers
                .iter()
                .map(|url| {
                    safe_url(
                        Some(&JsonValue::String(url.clone())),
                        "authorization server URL",
                    )
                })
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?;
    set_optional(&mut out, "authorization_servers", string_array(servers));

    let scopes = optional_strings(input.get("scopes_supported"), "scopes_supported")?;
    set_optional(&mut out, "scopes_supported", string_array(scopes));
    Ok(JsonValue::Object(out))
}

pub fn parse_auth_metadata(value: &JsonValue) -> Result<JsonValue, String> {
    let input = require_object(value, "authorization server metadata")?;
    let response_types = optional_strings(
        input.get("response_types_supported"),
        "response_types_supported",
    )?
    .ok_or("Invalid response_types_supported")?;

    let mut out = input.clone();
    for (key, label) in [
        ("issuer", "authorization server issuer"),
        ("authorization_endpoint", "authorization endpoint"),
        ("token_endpoint", "token endpoint"),
    ] {
        set_optional(&mut out, key, Some(JsonValue::String(safe_url(input.get(key), label)?)));
    }

    let registration = optional_url(input.get("registration_endpoint"), "registration endpoint")?;
    set_optional(&mut out, "registration_endpoint", registration);
    set_optional(&mut out, "response_types_supported", string_array(Some(response_types)));

    for key in [
        "scopes_supported",
        "grant_types_supported",
        "token_endpoint_auth_methods_supported",
        "code_challenge_methods_supported",
    ] {
        let items = optional_strings(input.get(key), key)?;
        set_optional(&mut out, key, string_array(items));
    }

    for key in [
        "client_id_metadata_document_supported",
        "authorization_response_iss_parameter_supported",
    ] {
        let flag = input.get(key).filter(|item| item.is_boolean()).cloned();
        set_optional(&mut out, key, flag);
    }

    Ok(JsonValue::Object(out))
}

/// `parseOAuthTokens`.
pub fn parse_tokens(value: &JsonValue) -> Result<JsonValue, String> {
    let input = require_object(value, "OAuth token response")?;
    let expires = if is_absent(input.get("expires_in")) {
        None
    } else {
        let raw = input.get("expires_in").unwrap_or(&JsonValue::Null);
        let num = jsrt::value::number(raw);
        if !num.is_finite() {
            return Err("Invalid expires_in".into());
        }
        Some(jsrt::json::number(num))
    };

    let mut out = JsonMap::new();
    out.insert(
        "access_token".into(),
        JsonValue::String(required_string(input.get("access_token"), "access_token")?),
    );
    out.insert(
        "token_type".into(),
        JsonValue::String(required_string(input.get("token_type"), "token_type")?),
    );
    set_optional(&mut out, "expires_in", expires);
    for key in ["scope", "refresh_token", "id_token"] {
        let item = optional_string(input.get(key), key)?;
        set_optional(&mut out, key, item);
    }
    Ok(JsonValue::Object(out))
}

pub fn parse_client_information(value: &JsonValue) -> Result<JsonValue, String> {
    let input = require_object(value, "OAuth client registration response")?;
    let mut out = input.clone();
    set_optional(
        &mut out,
        "client_id",
        Some(JsonValue::String(required_string(
            input.get("client_id"),
            "client_id",
        )?)),
    );
    let secret = optional_string(input.get("client_secret"), "client_secret")?;
    set_optional(&mut out, "client_secret", secret);
    for key in ["client_id_issued_at", "client_secret_expires_at"] {
        let number = input.get(key).filter(|item| item.is_number()).cloned();
        set_optional(&mut out, key, number);
    }
    let uris = optional_strings(input.get("redirect_uris"), "redirect_uris")?.unwrap_or_default();
    set_optional(&mut out, "redirect_uris", string_array(Some(uris)));
    Ok(JsonValue::Object(out))
}
