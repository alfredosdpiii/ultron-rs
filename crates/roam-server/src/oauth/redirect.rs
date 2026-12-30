//! Redirect URI allowlist bound to `HostPolicy` and strict RFC 6749 query parsing.

use crate::oauth::RoamOAuthError;
use crate::origin::{NormalizedAuthority, SharedHostPolicy};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum RedirectAccepts {
    Any,
    Loopback {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    Exact {
        uri: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedRedirectUri {
    pub raw: String,
    pub scheme: String,
    pub origin: String,
    pub host: String,
    pub port: Option<u16>,
    pub path: String,
    pub is_loopback: bool,
}

impl ParsedRedirectUri {
    pub fn parse(raw: &str) -> Result<Self, RoamOAuthError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.contains('#') || trimmed.contains('?') {
            return Err(RoamOAuthError::RedirectNotAllowed(
                "redirect URI must not be empty or contain query/fragment".to_owned(),
            ));
        }
        let Some((scheme_raw, rest)) = trimmed.split_once("://") else {
            return Err(RoamOAuthError::RedirectNotAllowed(
                "redirect URI missing scheme".to_owned(),
            ));
        };
        let scheme = scheme_raw.to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            return Err(RoamOAuthError::RedirectNotAllowed(format!(
                "unsupported redirect scheme `{scheme}`"
            )));
        }
        let (authority, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/"),
        };
        if authority.is_empty() || authority.contains('@') {
            return Err(RoamOAuthError::RedirectNotAllowed(
                "redirect URI authority is empty or contains userinfo".to_owned(),
            ));
        }
        let parsed_auth = NormalizedAuthority::parse_http_host(authority)
            .ok_or_else(|| RoamOAuthError::RedirectNotAllowed(format!("malformed redirect authority `{authority}`")))?;
        if scheme == "http" && !parsed_auth.is_loopback {
            return Err(RoamOAuthError::RedirectNotAllowed(
                "non-loopback redirect URI must use https".to_owned(),
            ));
        }
        let origin = format!("{scheme}://{authority}");
        Ok(Self {
            raw: trimmed.to_owned(),
            scheme,
            origin,
            host: parsed_auth.host,
            port: parsed_auth.port,
            path: path.to_owned(),
            is_loopback: parsed_auth.is_loopback,
        })
    }
}

/// Allowlist governing which redirect URIs an external sign-in attempt may register.
#[derive(Clone, Debug)]
pub struct RedirectAllowlist {
    allowed_paths: BTreeSet<String>,
    extra_exact_uris: BTreeSet<String>,
}

impl Default for RedirectAllowlist {
    fn default() -> Self {
        let mut allowed_paths = BTreeSet::new();
        allowed_paths.insert(crate::oauth::OAUTH_CALLBACK_PATH.to_owned());
        allowed_paths.insert("/_p4/oauth/callback".to_owned());
        Self {
            allowed_paths,
            extra_exact_uris: BTreeSet::new(),
        }
    }
}

impl RedirectAllowlist {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn allow_exact_uri(&mut self, uri: impl Into<String>) {
        self.extra_exact_uris.insert(uri.into());
    }

    pub fn allow_path(&mut self, path: impl Into<String>) {
        self.allowed_paths.insert(path.into());
    }

    pub fn validate(
        &self,
        raw_uri: &str,
        accepts: &RedirectAccepts,
        admitted_origin: &str,
        host_policy: &SharedHostPolicy,
    ) -> Result<ParsedRedirectUri, RoamOAuthError> {
        let parsed = ParsedRedirectUri::parse(raw_uri)?;
        let expected_origin = ParsedRedirectUri::parse(&format!("{admitted_origin}/"))
            .map_err(|_| RoamOAuthError::RedirectNotAllowed("invalid admitted origin".to_owned()))?;
        if !parsed.origin.eq_ignore_ascii_case(&expected_origin.origin) {
            return Err(RoamOAuthError::OriginMismatch {
                expected: expected_origin.origin,
                actual: parsed.origin,
            });
        }
        check_host_policy(&parsed, host_policy)?;
        if !self.allowed_paths.contains(&parsed.path) && !self.extra_exact_uris.contains(&parsed.raw) {
            return Err(RoamOAuthError::RedirectNotAllowed(format!(
                "redirect path `{}` is not in allowlist",
                parsed.path
            )));
        }
        check_provider_accepts(&parsed, accepts)?;
        Ok(parsed)
    }
}

fn check_host_policy(parsed: &ParsedRedirectUri, host_policy: &SharedHostPolicy) -> Result<(), RoamOAuthError> {
    if parsed.is_loopback {
        return Ok(());
    }
    let canonical = match parsed.port {
        Some(port) => format!("{}:{port}", parsed.host),
        None => parsed.host.clone(),
    };
    if host_policy.is_still_admitted(&canonical, false, None)
        || host_policy.is_still_admitted(&parsed.host, false, None)
    {
        return Ok(());
    }
    Err(RoamOAuthError::RedirectNotAllowed(format!(
        "redirect host `{canonical}` is not admitted by HostPolicy"
    )))
}

fn check_provider_accepts(parsed: &ParsedRedirectUri, accepts: &RedirectAccepts) -> Result<(), RoamOAuthError> {
    match accepts {
        RedirectAccepts::Exact { uri } if parsed.raw != *uri => Err(RoamOAuthError::RedirectNotAllowed(
            "redirect URI does not match provider exact URI".to_owned(),
        )),
        RedirectAccepts::Loopback { .. } if !parsed.is_loopback || parsed.port.is_none() => Err(
            RoamOAuthError::RedirectNotAllowed("provider requires loopback redirect URI with explicit port".to_owned()),
        ),
        RedirectAccepts::Loopback { path: Some(req_path) } if parsed.path != *req_path => Err(
            RoamOAuthError::RedirectNotAllowed(format!("provider requires callback path `{req_path}`")),
        ),
        RedirectAccepts::Any if !parsed.is_loopback && parsed.scheme != "https" => Err(
            RoamOAuthError::RedirectNotAllowed("provider requires loopback or https redirect URI".to_owned()),
        ),
        _ => Ok(()),
    }
}

/// Validated OAuth callback query parameters (either `code` or `error`, never both or neither).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedCallbackParams {
    pub state: String,
    pub code: Option<String>,
    pub error: Option<String>,
}

/// Parses and validates an OAuth callback query string per RFC 6749 §4.1.2.
pub fn validate_callback_query(query: Option<&str>) -> Result<ValidatedCallbackParams, RoamOAuthError> {
    let params = parse_strict_query(query)?;
    let state = params
        .get("state")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| RoamOAuthError::InvalidRequest("missing state parameter".to_owned()))?
        .clone();
    let code = params.get("code").cloned();
    let error = params.get("error").cloned();
    let iss_empty = params.get("iss").is_some_and(String::is_empty);
    if code.as_deref() == Some("") || iss_empty || code.is_some() == error.is_some() {
        return Err(RoamOAuthError::InvalidRequest(
            "callback must carry exactly one non-empty code or error".to_owned(),
        ));
    }
    validate_error_fields(
        error.as_deref(),
        params.get("error_description").map(String::as_str),
        params.get("error_uri").map(String::as_str),
    )?;
    Ok(ValidatedCallbackParams { state, code, error })
}

fn validate_error_fields(error: Option<&str>, desc: Option<&str>, uri: Option<&str>) -> Result<(), RoamOAuthError> {
    let Some(err_val) = error else {
        if desc.is_some() || uri.is_some() {
            return Err(RoamOAuthError::InvalidRequest(
                "error_description/error_uri not allowed without error".to_owned(),
            ));
        }
        return Ok(());
    };
    let all_valid = is_valid_oauth_error_text(err_val)
        && desc.is_none_or(is_valid_oauth_error_text)
        && uri.is_none_or(is_valid_oauth_error_text);
    if !all_valid {
        return Err(RoamOAuthError::InvalidRequest(
            "invalid RFC 6749 error parameter".to_owned(),
        ));
    }
    Ok(())
}

/// RFC 6749 §4.1.2.1: printable ASCII (`0x20..=0x7E`) excluding `"` and `\`.
pub fn is_valid_oauth_error_text(value: &str) -> bool {
    if value.trim().is_empty() {
        return false;
    }
    value
        .bytes()
        .all(|b| (0x20..=0x7E).contains(&b) && b != b'"' && b != b'\\')
}

/// Parses a URL query string strictly, rejecting duplicate parameter keys or malformed percent-encoding.
pub fn parse_strict_query(query: Option<&str>) -> Result<BTreeMap<String, String>, RoamOAuthError> {
    let mut params = BTreeMap::new();
    let Some(raw) = query else {
        return Ok(params);
    };
    if raw.is_empty() {
        return Ok(params);
    }
    for pair in raw.split('&') {
        if pair.is_empty() {
            return Err(RoamOAuthError::InvalidRequest("empty query segment".to_owned()));
        }
        let (k_raw, v_raw) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_decode(k_raw)?;
        let val = percent_decode(v_raw)?;
        if params.insert(key, val).is_some() {
            return Err(RoamOAuthError::InvalidRequest("duplicate query parameter".to_owned()));
        }
    }
    Ok(params)
}

pub fn percent_decode(input: &str) -> Result<String, RoamOAuthError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        match bytes[idx] {
            b'+' => {
                out.push(b' ');
                idx += 1;
            }
            b'%' => {
                if idx + 2 >= bytes.len() {
                    return Err(RoamOAuthError::InvalidRequest("truncated percent escape".to_owned()));
                }
                let hi = hex_nibble(bytes[idx + 1])?;
                let lo = hex_nibble(bytes[idx + 2])?;
                out.push((hi << 4) | lo);
                idx += 3;
            }
            b => {
                out.push(b);
                idx += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| RoamOAuthError::InvalidRequest("invalid UTF-8 in query".to_owned()))
}

pub fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            out.push('%');
            out.push(HEX_UPPER[usize::from(b >> 4)]);
            out.push(HEX_UPPER[usize::from(b & 0x0F)]);
        }
    }
    out
}

const HEX_UPPER: [char; 16] = [
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'A', 'B', 'C', 'D', 'E', 'F',
];

fn hex_nibble(b: u8) -> Result<u8, RoamOAuthError> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(RoamOAuthError::InvalidRequest("invalid hex escape".to_owned())),
    }
}
