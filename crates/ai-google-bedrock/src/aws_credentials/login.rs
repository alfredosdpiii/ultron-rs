//! `aws login` sessions (`@aws-sdk/credential-provider-login`, reached from a profile's
//! `login_session`): the cached token
//! `<AWS_LOGIN_CACHE_DIRECTORY or ~/.aws/login/cache>/<sha256(login_session)>.json`, its
//! credentials while they last more than five minutes, else a Signin `CreateOAuth2Token`
//! refresh (a JSON POST to `/v1/token` carrying a DPoP proof), written back to the cache. A
//! failed refresh keeps a token that has not expired yet; the error texts and which failures
//! end the chain are upstream's.

use super::{
    CredentialError, Result, configured_endpoint, home_dir, js_string, parse_js_date, request,
};
use crate::aws::AwsCredentials;
use ai_types::http::HeaderMap;
use std::path::PathBuf;
use ultron_encoding::base64::atob;
use ultron_hash::sha256_hex;
use ultron_json::{JsonMap, JsonValue, parse, stringify_exact, stringify_pretty};

/// `LoginCredentialsFetcher.REFRESH_THRESHOLD`.
const REFRESH_THRESHOLD_MS: i64 = 5 * 60 * 1000;
/// The SDK's standard retry strategy: three attempts for a server error or throttling.
const MAX_ATTEMPTS: usize = 3;

/// `getTokenFilePath`.
pub fn login_token_path(login_session: &str, input: &super::ChainInput<'_>) -> PathBuf {
    let directory = input.var("AWS_LOGIN_CACHE_DIRECTORY").map_or_else(
        || home_dir(input.env).join(".aws").join("login").join("cache"),
        PathBuf::from,
    );
    directory.join(format!("{}.json", sha256_hex(login_session.as_bytes())))
}

/// The Signin endpoint of `region` (the client's endpoint rules, by partition).
pub fn signin_endpoint(region: &str) -> String {
    let suffix = [
        ("cn-", "signin.amazonaws.cn"),
        ("us-gov-", "signin.amazonaws-us-gov.com"),
        ("us-isob-", "signin.sc2shome.sgov.gov"),
        ("us-isof-", "signin.csphome.hci.ic.gov"),
        ("us-iso-", "signin.c2shome.ic.gov"),
        ("eu-isoe-", "signin.csphome.adc-e.uk"),
        ("eusc-", "signin.amazonaws-eusc.eu"),
    ]
    .iter()
    .find(|(prefix, _)| region.starts_with(prefix))
    .map_or("signin.aws.amazon.com", |(_, suffix)| suffix);
    format!("https://{region}.{suffix}")
}

/// A thrown error as `String(error)` prints it.
fn thrown(name: &str, message: &str) -> String {
    format!("{name}: {message}")
}

/// `loadToken`: the cached token, validated; every failure ends the chain.
fn load_token(path: &PathBuf) -> Result<JsonMap> {
    let shown = path.display().to_string();
    let fail = |inner: String| {
        CredentialError::stop(format!("Failed to load token from {shown}: {inner}"))
    };
    let text = std::fs::read_to_string(path).map_err(|err| {
        fail(thrown(
            "Error",
            &jsrt::fs::error_message(&err, "open", std::path::Path::new(&shown)),
        ))
    })?;
    let token = parse(&text).map_err(|err| fail(thrown("SyntaxError", &err.to_string())))?;
    let token = match token {
        JsonValue::Object(map) => map,
        JsonValue::Null => {
            return Err(fail(thrown(
                "TypeError",
                "Cannot read properties of null (reading 'accessToken')",
            )));
        }
        _ => JsonMap::new(),
    };
    let mut missing: Vec<&str> = ["accessToken", "clientId", "refreshToken", "dpopKey"]
        .into_iter()
        .filter(|key| !jsrt::value::truthy(token.get(key)))
        .collect();
    if !jsrt::value::truthy(
        token
            .get("accessToken")
            .and_then(|access| access.get("accountId")),
    ) {
        missing.push("accountId");
    }
    if !missing.is_empty() {
        return Err(fail(thrown(
            "CredentialsProviderError",
            &format!("Token validation failed, missing fields: {}", missing.join(", ")),
        )));
    }
    Ok(token)
}

fn expiry(token: &JsonMap) -> Option<i64> {
    token
        .get("accessToken")
        .and_then(|access| access.get("expiresAt"))
        .and_then(parse_js_date)
}

/// `toCredentials` (`expiration: new Date(token.expiresAt)`).
fn credentials(input: &super::ChainInput<'_>, token: &JsonMap) -> AwsCredentials {
    input.expiration.set(expiry(token));
    let field = |key: &str| {
        token
            .get("accessToken")
            .and_then(|access| access.get(key))
            .filter(|value| !value.is_null())
            .map(js_string)
    };
    AwsCredentials {
        access_key_id: field("accessKeyId").unwrap_or_default(),
        secret_access_key: field("secretAccessKey").unwrap_or_default(),
        session_token: field("sessionToken"),
    }
}

/// `fromLoginCredentials` for a profile with `login_session`.
pub(super) async fn from_login(
    input: &super::ChainInput<'_>,
    profile: &super::Section,
) -> Result<AwsCredentials> {
    let session = profile
        .get(&"login_session".to_string())
        .cloned()
        .unwrap_or_default();
    let path = login_token_path(&session, input);
    let token = load_token(&path)?;
    match expiry(&token) {
        Some(at) if at - input.now_ms <= REFRESH_THRESHOLD_MS => {
            refresh(input, profile, &path, token).await
        }
        _ => Ok(credentials(input, &token)),
    }
}

/// `refresh`: the token on disk if another process refreshed it, else a Signin refresh.
async fn refresh(
    input: &super::ChainInput<'_>,
    profile: &super::Section,
    path: &PathBuf,
    token: JsonMap,
) -> Result<AwsCredentials> {
    let now = input.now_ms;
    let disk = load_token(path).unwrap_or_else(|_| token.clone());
    let disk_expired = expiry(&disk).is_some_and(|at| at <= now);
    let token_valid = expiry(&token).is_some_and(|at| at > now);
    let fresh = if disk_expired && token_valid {
        token
    } else {
        disk
    };
    if expiry(&fresh).is_some_and(|at| at - now > REFRESH_THRESHOLD_MS) {
        return Ok(credentials(input, &fresh));
    }
    match create_token(input, profile, path, &fresh).await {
        Ok(creds) => Ok(creds),
        Err(Failure::AccessDenied { error, text }) => {
            let message = match error.as_str() {
                "TOKEN_EXPIRED" => "Your session has expired. Please reauthenticate.".to_string(),
                "USER_CREDENTIALS_CHANGED" => concat!(
                    "Unable to refresh credentials because of a change in your password. ",
                    "Please reauthenticate with your new password."
                )
                .into(),
                "INSUFFICIENT_PERMISSIONS" => concat!(
                    "Unable to refresh credentials due to insufficient permissions. ",
                    "You may be missing permission for the 'CreateOAuth2Token' action."
                )
                .into(),
                _ => format!(
                    "Failed to refresh token: {text}. Please re-authenticate using `aws login`"
                ),
            };
            Err(CredentialError::stop(message))
        }
        Err(Failure::Other(text)) => {
            if expiry(&fresh).is_some_and(|at| at > now) {
                return Ok(credentials(input, &fresh));
            }
            Err(CredentialError::next(format!(
                "Failed to refresh token: {text}. Please re-authenticate using aws login"
            )))
        }
    }
}

/// Why `CreateOAuth2Token` failed: an `AccessDeniedException` (its `error` code and
/// `String(error)`), or anything else as `String(error)`.
enum Failure {
    AccessDenied { error: String, text: String },
    Other(String),
}

fn build_refresh_body(fresh: &JsonMap) -> String {
    let mut body = JsonMap::new();
    let grant_type = JsonValue::from("refresh_token");
    for (key, value) in [
        ("clientId", fresh.get("clientId")),
        ("grantType", Some(&grant_type)),
        ("refreshToken", fresh.get("refreshToken")),
    ] {
        if let Some(value) = value.filter(|item| !item.is_null()) {
            body.insert(key.into(), value.clone());
        }
    }
    stringify_exact(&JsonValue::Object(body))
}

async fn send_token_request(
    input: &super::ChainInput<'_>,
    path: &PathBuf,
    url: &str,
    body: &str,
) -> std::result::Result<super::Reply, Failure> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        let proof = dpop(path, "POST", url, input.now_ms)
            .map_err(|err| Failure::Other(thrown(&err.name, &err.message)))?;
        let mut headers = HeaderMap::new();
        headers.insert("content-type".into(), "application/json".into());
        headers.insert("dpop".into(), proof);
        let reply = request(input, "POST", url.to_string(), headers, body.to_string(), None)
            .await
            .map_err(|err| Failure::Other(thrown("Error", &err)))?;
        let retryable = reply.status >= 500 || reply.status == 429;
        if !retryable || attempt >= MAX_ATTEMPTS {
            return Ok(reply);
        }
    }
}

fn parse_token_error(reply: &super::Reply, parsed: &JsonValue) -> Failure {
    let name = reply
        .headers
        .get("x-amzn-errortype")
        .map(|kind| kind.split(':').next().unwrap_or_default().to_string())
        .or_else(|| {
            parsed
                .get("__type")
                .and_then(JsonValue::as_str)
                .map(|kind| kind.rsplit('#').next().unwrap_or_default().to_string())
        })
        .or_else(|| {
            parsed
                .get("code")
                .and_then(JsonValue::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "UnknownError".into());
    let message = parsed
        .get("message")
        .or_else(|| parsed.get("Message"))
        .and_then(JsonValue::as_str)
        .unwrap_or("UnknownError")
        .to_string();
    let text = thrown(&name, &message);
    if name == "AccessDeniedException" {
        Failure::AccessDenied {
            error: parsed
                .get("error")
                .map_or_else(|| "undefined".into(), js_string),
            text,
        }
    } else {
        Failure::Other(text)
    }
}

fn validate_token_response(parsed: &JsonValue) -> std::result::Result<(), Failure> {
    let access = parsed.get("accessToken");
    let required_present = ["accessKeyId", "secretAccessKey", "sessionToken"]
        .iter()
        .all(|key| jsrt::value::truthy(access.and_then(|token| token.get(key))))
        && jsrt::value::truthy(parsed.get("refreshToken"));
    if required_present {
        Ok(())
    } else {
        Err(Failure::Other(thrown(
            "CredentialsProviderError",
            "Token refresh response missing required fields",
        )))
    }
}

fn build_updated_token(fresh: &JsonMap, parsed: &JsonValue, expires_at: String) -> JsonMap {
    let access = parsed.get("accessToken");
    let mut updated = fresh.clone();
    let mut access_token = match updated.get("accessToken") {
        Some(JsonValue::Object(map)) => map.clone(),
        _ => JsonMap::new(),
    };
    for key in ["accessKeyId", "secretAccessKey", "sessionToken"] {
        let value = access
            .and_then(|token| token.get(key))
            .cloned()
            .unwrap_or(JsonValue::Null);
        access_token.insert(key.into(), value);
    }
    access_token.insert("expiresAt".into(), JsonValue::from(expires_at));
    updated.insert("accessToken".into(), JsonValue::Object(access_token));
    updated.insert(
        "refreshToken".into(),
        parsed.get("refreshToken").cloned().unwrap_or(JsonValue::Null),
    );
    updated
}

fn write_cached_token(path: &PathBuf, updated: &JsonMap) -> std::result::Result<(), Failure> {
    if let Some(directory) = path.parent() {
        let _ = std::fs::create_dir_all(directory);
    }
    let text = stringify_pretty(&JsonValue::Object(updated.clone()));
    std::fs::write(path, text).map_err(|err| {
        Failure::Other(thrown("Error", &jsrt::fs::error_message(&err, "open", path)))
    })
}

/// `SigninClient.send(new CreateOAuth2TokenCommand(...))`, then the updated token saved.
async fn create_token(
    input: &super::ChainInput<'_>,
    profile: &super::Section,
    path: &PathBuf,
    fresh: &JsonMap,
) -> std::result::Result<AwsCredentials, Failure> {
    let region = profile
        .get(&"region".to_string())
        .cloned()
        .unwrap_or_else(|| input.region.to_string());
    let endpoint =
        configured_endpoint(input, "SIGNIN").unwrap_or_else(|| signin_endpoint(&region));
    let url = format!("{endpoint}/v1/token");
    let body = build_refresh_body(fresh);

    let reply = send_token_request(input, path, &url, &body).await?;
    let parsed = parse(&reply.body).unwrap_or(JsonValue::Null);
    if !(200..300).contains(&reply.status) {
        return Err(parse_token_error(&reply, &parsed));
    }
    validate_token_response(&parsed)?;

    let expires_in = parsed
        .get("expiresIn")
        .and_then(JsonValue::as_f64)
        .unwrap_or(900.0);
    let Some(expires_at) =
        jsrt::date::time_clip(input.now_ms as f64 + expires_in * 1000.0).map(jsrt::date::iso_string)
    else {
        return Err(Failure::Other(thrown("RangeError", "Invalid time value")));
    };

    let updated = build_updated_token(fresh, &parsed, expires_at);
    write_cached_token(path, &updated)?;
    Ok(credentials(input, &updated))
}

/// `generateDpop`: validates the cached token's P-256 `dpopKey` (SEC1 PEM); ES256 DPoP JWT
/// signing is not yet available in the pure-Rattle runtime.
fn dpop(path: &PathBuf, _method: &str, _endpoint: &str, _now_ms: i64) -> Result<String> {
    let token = load_token(path)?;
    let fail = |message: String| {
        CredentialError::stop(format!("Failed to generate Dpop proof: {message}"))
    };
    let pem = token.get("dpopKey").map_or_else(String::new, js_string);
    let _ = parse_sec1_pem(&pem).map_err(fail)?;
    Err(fail(
        "ES256 DPoP signing is not supported in this runtime yet".into(),
    ))
}

/// One DER element at the start of `der`: its tag, contents and the rest.
fn der(input: &[u8]) -> std::result::Result<(u8, &[u8], &[u8]), String> {
    let invalid = || "Invalid EC private key".to_string();
    let (&tag, rest) = input.split_first().ok_or_else(invalid)?;
    let (&first, rest) = rest.split_first().ok_or_else(invalid)?;
    let (length, rest) = if first < 0x80 {
        (first as usize, rest)
    } else {
        let count = (first & 0x7f) as usize;
        if count == 0 || count > 2 || rest.len() < count {
            return Err(invalid());
        }
        let length = rest[..count]
            .iter()
            .fold(0usize, |acc, byte| (acc << 8) | *byte as usize);
        (length, &rest[count..])
    };
    if rest.len() < length {
        return Err(invalid());
    }
    Ok((tag, &rest[..length], &rest[length..]))
}

const P256_OID: &[u8] = &[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];

fn invalid_ec_key() -> String {
    "Invalid EC private key".to_string()
}

fn decode_ec_pem_der(pem: &str) -> std::result::Result<Vec<u8>, String> {
    if !pem.contains("-----BEGIN EC PRIVATE KEY-----") {
        return Err(invalid_ec_key());
    }
    let body: String = pem
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("-----"))
        .collect();
    atob(&body).ok_or_else(invalid_ec_key)
}

fn parse_sec1_header(bytes: &[u8]) -> std::result::Result<(&[u8], &[u8]), String> {
    let (tag, contents, _) = der(bytes)?;
    if tag != 0x30 {
        return Err(invalid_ec_key());
    }
    let (version_tag, version, rest) = der(contents)?;
    if version_tag != 0x02 || version != [1] {
        return Err(invalid_ec_key());
    }
    let (scalar_tag, scalar, rest) = der(rest)?;
    if scalar_tag != 0x04 || scalar.len() != 32 {
        return Err(invalid_ec_key());
    }
    Ok((scalar, rest))
}

fn parse_sec1_public_point(inner: &[u8]) -> std::result::Result<Vec<u8>, String> {
    let (bits_tag, bits, _) = der(inner)?;
    if bits_tag != 0x03 || bits.len() != 66 || bits[0] != 0 || bits[1] != 0x04 {
        return Err(invalid_ec_key());
    }
    Ok(bits[1..].to_vec())
}

fn parse_sec1_optional_fields(mut contents: &[u8]) -> std::result::Result<Vec<u8>, String> {
    let mut public = None;
    while !contents.is_empty() {
        let (tag, inner, rest) = der(contents)?;
        contents = rest;
        match tag {
            0xa0 if inner == P256_OID => {}
            0xa0 => return Err("Unsupported curve: the DPoP key must be P-256".into()),
            0xa1 => public = Some(parse_sec1_public_point(inner)?),
            _ => return Err(invalid_ec_key()),
        }
    }
    public.ok_or_else(|| "The DPoP key has no public key".to_string())
}

/// The private scalar and uncompressed public point of a P-256 `EC PRIVATE KEY` (RFC 5915).
pub fn parse_sec1_pem(pem: &str) -> std::result::Result<(Vec<u8>, Vec<u8>), String> {
    let bytes = decode_ec_pem_der(pem)?;
    let (scalar, rest) = parse_sec1_header(&bytes)?;
    let public = parse_sec1_optional_fields(rest)?;
    Ok((scalar.to_vec(), public))
}
