//! Authorization code exchange client (`TokenExchanger`) with strict timeouts,
//! bounded response reading, PKCE verifier transmission, and secret zeroization.

use crate::oauth::redirect::percent_encode;
use crate::oauth::{RoamOAuthError, scrub_oauth_code};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use zeroize::Zeroize;

const DEFAULT_EXCHANGE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_TOKEN_RESPONSE_BYTES: usize = 64 * 1024;

#[derive(Clone)]
pub struct TokenExchangeRequest {
    pub token_url: String,
    pub client_id: String,
    pub code: String,
    pub redirect_uri: String,
    pub pkce_verifier: Option<String>,
    pub provider_id: String,
    pub person_id: String,
    pub attempt_id: String,
}

impl Drop for TokenExchangeRequest {
    fn drop(&mut self) {
        self.code.zeroize();
        if let Some(v) = self.pkce_verifier.as_mut() {
            v.zeroize();
        }
    }
}

impl std::fmt::Debug for TokenExchangeRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenExchangeRequest")
            .field("token_url", &self.token_url)
            .field("client_id", &self.client_id)
            .field("code", &"[REDACTED]")
            .field("pkce_verifier", &self.pkce_verifier.as_ref().map(|_| "[REDACTED]"))
            .field("provider_id", &self.provider_id)
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ExchangedCredential {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default = "default_token_type")]
    pub token_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in: Option<u64>,
    pub provider_id: String,
}

impl Drop for ExchangedCredential {
    fn drop(&mut self) {
        self.access_token.zeroize();
        if let Some(rt) = self.refresh_token.as_mut() {
            rt.zeroize();
        }
    }
}

fn default_token_type() -> String {
    "Bearer".to_owned()
}

impl std::fmt::Debug for ExchangedCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExchangedCredential")
            .field("provider_id", &self.provider_id)
            .field("token_type", &self.token_type)
            .field("scope", &self.scope)
            .field("access_token", &"[REDACTED]")
            .field("refresh_token", &self.refresh_token.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

pub trait TokenExchanger: Send + Sync {
    fn exchange<'a>(
        &'a self,
        req: &'a TokenExchangeRequest,
    ) -> Pin<Box<dyn Future<Output = Result<ExchangedCredential, RoamOAuthError>> + Send + 'a>>;
}

/// Minimal HTTP/1.1 OAuth2 token endpoint client (supports local OAuth fixtures and HTTP endpoints).
#[derive(Clone, Debug)]
pub struct HttpTokenExchanger {
    timeout: Duration,
}

impl Default for HttpTokenExchanger {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_EXCHANGE_TIMEOUT,
        }
    }
}

impl HttpTokenExchanger {
    pub fn with_timeout(timeout: Duration) -> Self {
        Self { timeout }
    }
}

impl TokenExchanger for HttpTokenExchanger {
    fn exchange<'a>(
        &'a self,
        req: &'a TokenExchangeRequest,
    ) -> Pin<Box<dyn Future<Output = Result<ExchangedCredential, RoamOAuthError>> + Send + 'a>> {
        Box::pin(async move {
            let (host_port, host_header, path) = parse_http_endpoint(&req.token_url)?;
            let mut form = format!(
                "grant_type=authorization_code&code={}&redirect_uri={}&client_id={}",
                percent_encode(&req.code),
                percent_encode(&req.redirect_uri),
                percent_encode(&req.client_id),
            );
            if let Some(verifier) = &req.pkce_verifier {
                form.push_str("&code_verifier=");
                form.push_str(&percent_encode(verifier));
            }
            let raw_req = format!(
                "POST {path} HTTP/1.1\r\nHost: {host_header}\r\nContent-Type: application/x-www-form-urlencoded\r\nAccept: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{form}",
                form.len()
            );

            let resp_bytes = tokio::time::timeout(self.timeout, async {
                let mut stream = TcpStream::connect(&host_port)
                    .await
                    .map_err(|err| RoamOAuthError::ExchangeFailed(format!("token endpoint connect failed: {err}")))?;
                stream
                    .write_all(raw_req.as_bytes())
                    .await
                    .map_err(|err| RoamOAuthError::ExchangeFailed(format!("token endpoint write failed: {err}")))?;
                let mut buf = Vec::new();
                let mut limited = stream.take((MAX_TOKEN_RESPONSE_BYTES + 1) as u64);
                limited
                    .read_to_end(&mut buf)
                    .await
                    .map_err(|err| RoamOAuthError::ExchangeFailed(format!("token endpoint read failed: {err}")))?;
                if buf.len() > MAX_TOKEN_RESPONSE_BYTES {
                    return Err(RoamOAuthError::ExchangeFailed(
                        "token endpoint response too large".to_owned(),
                    ));
                }
                Ok::<Vec<u8>, RoamOAuthError>(buf)
            })
            .await
            .map_err(|_| RoamOAuthError::ExchangeFailed("token endpoint timed out".to_owned()))??;

            parse_token_response(&resp_bytes, &req.provider_id)
        })
    }
}

fn parse_http_endpoint(url: &str) -> Result<(String, String, String), RoamOAuthError> {
    let rest = url.strip_prefix("http://").ok_or_else(|| {
        RoamOAuthError::ExchangeFailed("HttpTokenExchanger requires an http:// token endpoint".to_owned())
    })?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return Err(RoamOAuthError::ExchangeFailed("empty token endpoint host".to_owned()));
    }
    let host_port = if authority.contains(':') {
        authority.to_owned()
    } else {
        format!("{authority}:80")
    };
    Ok((host_port, authority.to_owned(), path.to_owned()))
}

fn parse_token_response(raw: &[u8], provider_id: &str) -> Result<ExchangedCredential, RoamOAuthError> {
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| RoamOAuthError::ExchangeFailed("malformed HTTP response from token endpoint".to_owned()))?;
    let head = std::str::from_utf8(&raw[..sep])
        .map_err(|_| RoamOAuthError::ExchangeFailed("non-UTF-8 token response headers".to_owned()))?;
    let status_line = head.lines().next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let body = &raw[sep + 4..];

    let parsed: Value = serde_json::from_slice(body).map_err(|err| {
        RoamOAuthError::ExchangeFailed(format!(
            "token endpoint HTTP {status_code} returned invalid JSON: {}",
            scrub_oauth_code(&err.to_string())
        ))
    })?;

    if !(200..300).contains(&status_code) {
        let provider_err = parsed
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("token_exchange_rejected");
        return Err(RoamOAuthError::ExchangeFailed(format!(
            "provider returned HTTP {status_code} ({})",
            scrub_oauth_code(provider_err)
        )));
    }

    let access_token = parsed
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| RoamOAuthError::ExchangeFailed("token response missing access_token".to_owned()))?
        .to_owned();
    let refresh_token = parsed
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let token_type = parsed
        .get("token_type")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("Bearer")
        .to_owned();
    let scope = parsed.get("scope").and_then(Value::as_str).map(str::to_owned);
    let expires_in = parsed.get("expires_in").and_then(Value::as_u64);

    Ok(ExchangedCredential {
        access_token,
        refresh_token,
        token_type,
        scope,
        expires_in,
        provider_id: provider_id.to_owned(),
    })
}
