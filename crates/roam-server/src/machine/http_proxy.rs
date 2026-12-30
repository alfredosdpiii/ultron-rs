use super::protocol::{DEFAULT_HTTP_TIMEOUT_MS, DEFAULT_MAX_HTTP_BYTES, HttpProxyResponse, MachineError};
use std::collections::BTreeMap;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub struct HttpProxyParams<'a> {
    pub method: &'a str,
    pub url: &'a str,
    pub headers: &'a BTreeMap<String, String>,
    pub body: Option<&'a str>,
    pub max_response_bytes: Option<usize>,
    pub timeout_ms: Option<u64>,
}

struct ParsedHttpUrl {
    host: String,
    port: u16,
    path_and_query: String,
}

fn parse_http_url(url: &str) -> Result<ParsedHttpUrl, MachineError> {
    let Some(rest) = url.strip_prefix("http://") else {
        return Err(MachineError::InvalidRequest {
            message: format!("http_proxy only supports http:// URLs, got: {url}"),
        });
    };
    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_owned()),
        None => (rest, "/".to_owned()),
    };
    if authority.is_empty() {
        return Err(MachineError::InvalidRequest {
            message: "http_proxy URL missing host".to_owned(),
        });
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() => {
            let parsed = p.parse::<u16>().map_err(|_| MachineError::InvalidRequest {
                message: format!("invalid port in URL: {url}"),
            })?;
            (h.to_owned(), parsed)
        }
        _ => (authority.to_owned(), 80),
    };
    Ok(ParsedHttpUrl {
        host,
        port,
        path_and_query,
    })
}

/// Bounded streaming HTTP/1.1 proxy over local TCP (`Connection: close`) gated by `Work`.
pub async fn execute_http_proxy(params: HttpProxyParams<'_>) -> Result<HttpProxyResponse, MachineError> {
    let parsed = parse_http_url(params.url)?;
    let timeout = Duration::from_millis(params.timeout_ms.unwrap_or(DEFAULT_HTTP_TIMEOUT_MS));
    let max_bytes = params.max_response_bytes.unwrap_or(DEFAULT_MAX_HTTP_BYTES);

    tokio::time::timeout(timeout, run_http_exchange(&parsed, &params, max_bytes))
        .await
        .map_err(|_| MachineError::Timeout {
            message: format!("http_proxy timed out after {} ms", timeout.as_millis()),
        })?
}

async fn run_http_exchange(
    parsed: &ParsedHttpUrl,
    params: &HttpProxyParams<'_>,
    max_bytes: usize,
) -> Result<HttpProxyResponse, MachineError> {
    let addr = format!("{}:{}", parsed.host, parsed.port);
    let mut stream = TcpStream::connect(&addr).await.map_err(|err| MachineError::Io {
        message: format!("http_proxy connect {addr} failed: {err}"),
    })?;

    let req_bytes = build_http_request(parsed, params);
    stream.write_all(&req_bytes).await.map_err(|err| MachineError::Io {
        message: format!("http_proxy write failed: {err}"),
    })?;

    let mut raw = Vec::new();
    let cap = max_bytes.saturating_add(64 * 1024);
    let mut chunk = [0u8; 8192];
    loop {
        let n = stream.read(&mut chunk).await.map_err(|err| MachineError::Io {
            message: format!("http_proxy read failed: {err}"),
        })?;
        if n == 0 {
            break;
        }
        let remaining = cap.saturating_sub(raw.len());
        if remaining == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..n.min(remaining)]);
    }

    parse_http_response(&raw, max_bytes)
}

fn build_http_request(parsed: &ParsedHttpUrl, params: &HttpProxyParams<'_>) -> Vec<u8> {
    let body = params.body.unwrap_or("");
    let mut out = format!(
        "{} {} HTTP/1.1\r\nHost: {}:{}\r\nConnection: close\r\n",
        params.method, parsed.path_and_query, parsed.host, parsed.port
    );
    if !body.is_empty() {
        out.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    for (k, v) in params.headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    out.push_str(body);
    out.into_bytes()
}

fn parse_http_response(raw: &[u8], max_body_bytes: usize) -> Result<HttpProxyResponse, MachineError> {
    let Some(split_pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err(MachineError::Protocol {
            message: "malformed HTTP response: missing header terminator".to_owned(),
        });
    };
    let head = String::from_utf8_lossy(&raw[..split_pos]);
    let body_slice = &raw[split_pos + 4..];
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| MachineError::Protocol {
            message: format!("malformed HTTP status line: {status_line}"),
        })?;

    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }

    let truncated = body_slice.len() > max_body_bytes;
    let bounded = &body_slice[..body_slice.len().min(max_body_bytes)];
    Ok(HttpProxyResponse {
        status,
        headers,
        body: String::from_utf8_lossy(bounded).into_owned(),
        truncated,
    })
}
