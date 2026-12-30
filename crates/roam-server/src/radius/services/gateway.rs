//! Async HTTP/1.1 gateway client over `tokio::net::TcpStream` with correlated span timing.

use super::types::RadiusServiceError;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct GatewayHttpResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Value,
    pub total_ms: u64,
    pub gateway_rtt_ms: u64,
    pub overhead_ms: u64,
}

#[derive(Clone, Debug)]
pub struct ParsedHttpOrigin {
    pub host_port: String,
    pub base_path: String,
}

pub fn parse_http_origin(origin: &str) -> Result<ParsedHttpOrigin, RadiusServiceError> {
    let trimmed = origin.trim().trim_end_matches('/');
    let rest = trimmed.strip_prefix("http://").ok_or_else(|| {
        RadiusServiceError::GatewayHttp(format!("unsupported gateway scheme for local transport: {origin}"))
    })?;
    let (host_port, base_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if host_port.is_empty() {
        return Err(RadiusServiceError::GatewayHttp("empty gateway host".to_owned()));
    }
    Ok(ParsedHttpOrigin {
        host_port: host_port.to_owned(),
        base_path: base_path.to_owned(),
    })
}

pub async fn gateway_http_json(
    gateway_origin: &str,
    method: &str,
    path: &str,
    bearer_token: &str,
    session_id: &str,
    span_id: &str,
    body: Option<&Value>,
) -> Result<GatewayHttpResponse, RadiusServiceError> {
    let started = Instant::now();
    let parsed = parse_http_origin(gateway_origin)?;
    let full_path = if parsed.base_path.is_empty() {
        path.to_owned()
    } else {
        format!("{}{}", parsed.base_path, path)
    };
    let payload_bytes = match body {
        Some(val) => serde_json::to_vec(val)
            .map_err(|e| RadiusServiceError::InvalidRequest(format!("serialize gateway body failed: {e}")))?,
        None => Vec::new(),
    };

    let mut stream = TcpStream::connect(&parsed.host_port)
        .await
        .map_err(|e| RadiusServiceError::GatewayDisconnected(format!("connect {}: {e}", parsed.host_port)))?;

    let mut req = format!(
        "{method} {full_path} HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {bearer_token}\r\nX-Radius-Session-Id: {session_id}\r\nX-Radius-Span-Id: {span_id}\r\nConnection: close\r\n",
        host = parsed.host_port,
    );
    if !payload_bytes.is_empty() {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            payload_bytes.len()
        ));
    }
    req.push_str("\r\n");

    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| RadiusServiceError::GatewayDisconnected(format!("write request headers failed: {e}")))?;
    if !payload_bytes.is_empty() {
        stream
            .write_all(&payload_bytes)
            .await
            .map_err(|e| RadiusServiceError::GatewayDisconnected(format!("write request body failed: {e}")))?;
    }
    stream
        .flush()
        .await
        .map_err(|e| RadiusServiceError::GatewayDisconnected(format!("flush request failed: {e}")))?;

    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = stream
            .read(&mut chunk)
            .await
            .map_err(|e| RadiusServiceError::GatewayDisconnected(format!("read response failed: {e}")))?;
        if n == 0 {
            break;
        }
        if raw.len().saturating_add(n) > MAX_RESPONSE_BYTES {
            return Err(RadiusServiceError::GatewayHttp(
                "gateway response exceeded size limit".to_owned(),
            ));
        }
        raw.extend_from_slice(&chunk[..n]);
    }

    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let (status, headers, body_bytes) = parse_http_response(&raw)?;
    let parsed_body = if body_bytes.is_empty() {
        json!({})
    } else {
        serde_json::from_slice::<Value>(body_bytes)
            .map_err(|e| RadiusServiceError::GatewayHttp(format!("invalid gateway json response: {e}")))?
    };

    let gateway_rtt_ms = headers
        .get("x-radius-gateway-rtt-ms")
        .and_then(|v| v.parse::<u64>().ok())
        .or_else(|| parsed_body.get("gatewayRttMs").and_then(Value::as_u64))
        .unwrap_or(0);
    let overhead_ms = elapsed_ms.saturating_sub(gateway_rtt_ms);

    if status == 401 {
        let code = parsed_body.get("code").and_then(Value::as_str).unwrap_or("");
        let msg = parsed_body
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("unauthorized")
            .to_owned();
        return match code {
            "radius_credential_expired" => Err(RadiusServiceError::CredentialExpired(msg)),
            "radius_account_revoked" => Err(RadiusServiceError::AccountRevoked(msg)),
            _ => Err(RadiusServiceError::NotAuthorized(msg)),
        };
    }
    if status == 429 {
        let msg = parsed_body
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("quota exceeded")
            .to_owned();
        return Err(RadiusServiceError::QuotaExceeded(msg));
    }
    if status == 503 {
        let code = parsed_body.get("code").and_then(Value::as_str).unwrap_or("");
        let msg = parsed_body
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("service unavailable")
            .to_owned();
        return match code {
            "radius_provider_unavailable" => Err(RadiusServiceError::ProviderUnavailable(msg)),
            "radius_mcp_unavailable" => Err(RadiusServiceError::McpUnavailable(msg)),
            _ => Err(RadiusServiceError::GatewayDisconnected(msg)),
        };
    }
    if !(200..300).contains(&status) {
        let msg = parsed_body
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("gateway error");
        return Err(RadiusServiceError::GatewayHttp(format!("status {status}: {msg}")));
    }

    Ok(GatewayHttpResponse {
        status,
        headers,
        body: parsed_body,
        total_ms: elapsed_ms,
        gateway_rtt_ms,
        overhead_ms,
    })
}

type ParsedHttpResponse<'a> = (u16, BTreeMap<String, String>, &'a [u8]);

fn parse_http_response(raw: &[u8]) -> Result<ParsedHttpResponse<'_>, RadiusServiceError> {
    let header_end = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or_else(|| {
        RadiusServiceError::GatewayHttp("malformed http response: missing header separator".to_owned())
    })?;
    let head = std::str::from_utf8(&raw[..header_end])
        .map_err(|_| RadiusServiceError::GatewayHttp("non-utf8 http response headers".to_owned()))?;
    let mut lines = head.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| RadiusServiceError::GatewayHttp("missing http status line".to_owned()))?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| RadiusServiceError::GatewayHttp(format!("invalid status line: {status_line}")))?;

    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    let body_start = header_end + 4;
    let body = match headers.get("content-length").and_then(|v| v.parse::<usize>().ok()) {
        Some(len) => {
            let end = body_start.saturating_add(len).min(raw.len());
            &raw[body_start..end]
        }
        None => &raw[body_start..],
    };
    Ok((status, headers, body))
}
