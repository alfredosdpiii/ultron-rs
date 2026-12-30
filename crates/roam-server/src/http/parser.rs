//! Bounded HTTP/1.1 request parser preserving duplicate headers and WebSocket upgrade leftovers.

use std::fmt;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;

pub const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;
pub const MAX_HTTP_BODY_BYTES: usize = 1024 * 1024;
pub const HTTP_READ_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HttpParseError {
    Closed,
    Timeout,
    TooLarge,
    Malformed(String),
}

impl fmt::Display for HttpParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Closed => f.write_str("connection closed before HTTP headers completed"),
            Self::Timeout => f.write_str("timed out reading HTTP request"),
            Self::TooLarge => f.write_str("HTTP request exceeded size limit"),
            Self::Malformed(msg) => write!(f, "malformed HTTP request: {msg}"),
        }
    }
}

impl std::error::Error for HttpParseError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedHttpRequest {
    pub method: String,
    pub raw_target: String,
    pub path: String,
    pub query: Option<String>,
    pub version: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub leftover: Vec<u8>,
}

impl ParsedHttpRequest {
    pub fn header_values(&self, name: &str) -> Vec<String> {
        let lower = name.to_ascii_lowercase();
        self.headers
            .iter()
            .filter(|(k, _)| k == &lower)
            .map(|(_, v)| v.clone())
            .collect()
    }

    pub fn first_header(&self, name: &str) -> Option<&str> {
        let lower = name.to_ascii_lowercase();
        self.headers.iter().find(|(k, _)| k == &lower).map(|(_, v)| v.as_str())
    }

    pub fn has_upgrade_websocket(&self) -> bool {
        self.first_header("upgrade")
            .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
    }
}

pub async fn read_http_request(stream: &mut TcpStream) -> Result<ParsedHttpRequest, HttpParseError> {
    let (head_str, mut trailing) = read_http_head(stream).await?;
    let mut parsed = parse_http_head(&head_str)?;

    if parsed.has_upgrade_websocket() {
        parsed.leftover = trailing;
        return Ok(parsed);
    }

    let content_length = parse_content_length(&parsed)?;
    if content_length == 0 {
        parsed.leftover = trailing;
        return Ok(parsed);
    }
    if content_length > MAX_HTTP_BODY_BYTES {
        return Err(HttpParseError::TooLarge);
    }

    if trailing.len() < content_length {
        let mut needed = vec![0u8; content_length - trailing.len()];
        match tokio::time::timeout(HTTP_READ_TIMEOUT, stream.read_exact(&mut needed)).await {
            Ok(Ok(_)) => trailing.extend_from_slice(&needed),
            Ok(Err(_)) => return Err(HttpParseError::Closed),
            Err(_) => return Err(HttpParseError::Timeout),
        }
    }
    let rest = trailing.split_off(content_length);
    parsed.body = trailing;
    parsed.leftover = rest;
    Ok(parsed)
}

async fn read_http_head(stream: &mut TcpStream) -> Result<(String, Vec<u8>), HttpParseError> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = std::str::from_utf8(&buf[..pos])
                .map_err(|_| HttpParseError::Malformed("non-UTF-8 HTTP head".to_owned()))?
                .to_owned();
            return Ok((head, buf[pos + 4..].to_vec()));
        }
        if buf.len() >= MAX_HTTP_HEADER_BYTES {
            return Err(HttpParseError::TooLarge);
        }
        let read_res = tokio::time::timeout(HTTP_READ_TIMEOUT, stream.read(&mut chunk))
            .await
            .map_err(|_| HttpParseError::Timeout)?;
        let n = read_res.map_err(|_| HttpParseError::Closed)?;
        if n == 0 {
            return Err(HttpParseError::Closed);
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

pub fn parse_http_head(head: &str) -> Result<ParsedHttpRequest, HttpParseError> {
    let mut lines = head.split("\r\n");
    let first = lines
        .next()
        .ok_or_else(|| HttpParseError::Malformed("empty request".to_owned()))?;
    let (method, raw_target, version) = parse_request_line(first)?;
    let (path, query) = split_target(raw_target);
    let headers = parse_headers(lines)?;

    Ok(ParsedHttpRequest {
        method: method.to_owned(),
        raw_target: raw_target.to_owned(),
        path: path.to_owned(),
        query: query.map(str::to_owned),
        version: version.to_owned(),
        headers,
        body: Vec::new(),
        leftover: Vec::new(),
    })
}

fn parse_request_line(line: &str) -> Result<(&str, &str, &str), HttpParseError> {
    let mut parts = line.split(' ');
    let method = parts
        .next()
        .filter(|m| !m.is_empty() && m.bytes().all(|b| b.is_ascii_uppercase()))
        .ok_or_else(|| HttpParseError::Malformed("invalid HTTP method".to_owned()))?;
    let target = parts
        .next()
        .filter(|t| t.starts_with('/'))
        .ok_or_else(|| HttpParseError::Malformed("invalid HTTP target".to_owned()))?;
    let version = parts
        .next()
        .filter(|v| *v == "HTTP/1.1" || *v == "HTTP/1.0")
        .ok_or_else(|| HttpParseError::Malformed("unsupported HTTP version".to_owned()))?;
    if parts.next().is_some() {
        return Err(HttpParseError::Malformed("unexpected trailing tokens".to_owned()));
    }
    Ok((method, target, version))
}

fn split_target(target: &str) -> (&str, Option<&str>) {
    match target.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (target, None),
    }
}

fn parse_headers<'a>(lines: impl Iterator<Item = &'a str>) -> Result<Vec<(String, String)>, HttpParseError> {
    let mut headers = Vec::new();
    for line in lines {
        let Some((raw_name, raw_value)) = line.split_once(':') else {
            return Err(HttpParseError::Malformed("header line missing colon".to_owned()));
        };
        let name = raw_name.trim().to_ascii_lowercase();
        if name.is_empty() || name.bytes().any(|b| b <= 0x20 || b == 0x7f) {
            return Err(HttpParseError::Malformed("invalid header name".to_owned()));
        }
        let value = raw_value.trim().to_owned();
        if value.bytes().any(|b| b == b'\r' || b == b'\n') {
            return Err(HttpParseError::Malformed("invalid header value".to_owned()));
        }
        headers.push((name, value));
    }
    Ok(headers)
}

fn parse_content_length(req: &ParsedHttpRequest) -> Result<usize, HttpParseError> {
    let values = req.header_values("content-length");
    if values.is_empty() {
        return Ok(0);
    }
    if values.len() > 1 {
        return Err(HttpParseError::Malformed("duplicate Content-Length header".to_owned()));
    }
    values[0]
        .parse::<usize>()
        .map_err(|_| HttpParseError::Malformed("invalid Content-Length".to_owned()))
}
