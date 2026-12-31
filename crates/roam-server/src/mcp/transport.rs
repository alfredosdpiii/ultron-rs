//! Stdio process containment and authenticated HTTP/SSE JSON-RPC 2.0 transports for MCP servers.

use super::types::{DEFAULT_SHUTDOWN_WAIT_MS, MCP_MAX_FRAME_BYTES, McpError, McpToolSpec, SAFE_STDIO_ENV_KEYS};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::watch;

pub fn build_filtered_stdio_env(
    env_allowlist: &[String],
    extra_env: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for key in SAFE_STDIO_ENV_KEYS {
        if let Ok(val) = std::env::var(key) {
            out.insert((*key).to_owned(), val);
        }
    }
    for key in env_allowlist {
        if let Ok(val) = std::env::var(key) {
            out.insert(key.clone(), val);
        }
    }
    for (k, v) in extra_env {
        out.insert(k.clone(), v.clone());
    }
    out
}

pub fn parse_jsonrpc_frame(server_id: &str, expected_id: u64, raw: &str) -> Result<Option<Value>, McpError> {
    if raw.len() > MCP_MAX_FRAME_BYTES {
        return Err(McpError::BadFrame {
            server_id: server_id.to_owned(),
            detail: format!("frame exceeded {MCP_MAX_FRAME_BYTES} byte limit"),
        });
    }
    let val: Value = serde_json::from_str(raw).map_err(|err| McpError::BadFrame {
        server_id: server_id.to_owned(),
        detail: format!("invalid json: {err}"),
    })?;
    let Some(obj) = val.as_object() else {
        return Err(McpError::BadFrame {
            server_id: server_id.to_owned(),
            detail: "json-rpc frame must be an object".to_owned(),
        });
    };
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(McpError::BadFrame {
            server_id: server_id.to_owned(),
            detail: "missing or invalid jsonrpc version".to_owned(),
        });
    }
    let Some(id_val) = obj.get("id") else {
        return Ok(None);
    };
    if id_val.as_u64() != Some(expected_id) {
        return Err(McpError::BadFrame {
            server_id: server_id.to_owned(),
            detail: format!("mismatched response id: expected {expected_id}, got {id_val}"),
        });
    }
    if let Some(err_obj) = obj.get("error") {
        let code = err_obj.get("code").and_then(Value::as_i64).unwrap_or(-32000);
        let message = err_obj
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("mcp rpc error")
            .to_owned();
        return Err(McpError::RpcError {
            server_id: server_id.to_owned(),
            code,
            message,
        });
    }
    obj.get("result").cloned().map(Some).ok_or_else(|| McpError::BadFrame {
        server_id: server_id.to_owned(),
        detail: "response missing both result and error".to_owned(),
    })
}

pub fn parse_tools_list_result(server_id: &str, result: &Value) -> Result<Vec<McpToolSpec>, McpError> {
    let Some(arr) = result.get("tools").and_then(Value::as_array) else {
        return Err(McpError::BadFrame {
            server_id: server_id.to_owned(),
            detail: "tools/list response missing tools array".to_owned(),
        });
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(parse_tool_spec_entry(server_id, item)?);
    }
    Ok(out)
}

fn parse_tool_spec_entry(server_id: &str, item: &Value) -> Result<McpToolSpec, McpError> {
    let Some(name) = item.get("name").and_then(Value::as_str).map(str::trim) else {
        return Err(McpError::BadFrame {
            server_id: server_id.to_owned(),
            detail: "tool entry missing string name".to_owned(),
        });
    };
    if name.is_empty() {
        return Err(McpError::BadFrame {
            server_id: server_id.to_owned(),
            detail: "tool entry name must not be empty".to_owned(),
        });
    }
    Ok(McpToolSpec {
        name: name.to_owned(),
        title: item.get("title").and_then(Value::as_str).map(ToOwned::to_owned),
        description: item
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        input_schema: item
            .get("inputSchema")
            .or_else(|| item.get("input_schema"))
            .cloned()
            .unwrap_or_else(|| json!({ "type": "object", "properties": {} })),
        output_schema: item.get("outputSchema").or_else(|| item.get("output_schema")).cloned(),
    })
}

pub struct StdioSpawnSpec<'a> {
    pub server_id: &'a str,
    pub command: &'a str,
    pub args: &'a [String],
    pub cwd: Option<&'a Path>,
    pub env_allowlist: &'a [String],
    pub extra_env: &'a BTreeMap<String, String>,
}

pub struct StdioMcpClient {
    server_id: String,
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    next_id: AtomicU64,
    pid: Option<u32>,
}

impl StdioMcpClient {
    pub async fn spawn(
        spec: StdioSpawnSpec<'_>,
        timeout: Duration,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> Result<Self, McpError> {
        let mut cmd = Command::new(spec.command);
        cmd.args(spec.args)
            .env_clear()
            .envs(build_filtered_stdio_env(spec.env_allowlist, spec.extra_env))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let Some(dir) = spec.cwd {
            cmd.current_dir(dir);
        }
        let mut child = cmd.spawn().map_err(|err| McpError::Transport {
            server_id: spec.server_id.to_owned(),
            detail: format!("spawn `{}` failed: {err}", spec.command),
        })?;
        let pid = child.id();
        let stdin = child.stdin.take().ok_or_else(|| McpError::Transport {
            server_id: spec.server_id.to_owned(),
            detail: "child stdin unavailable".to_owned(),
        })?;
        let stdout = child.stdout.take().ok_or_else(|| McpError::Transport {
            server_id: spec.server_id.to_owned(),
            detail: "child stdout unavailable".to_owned(),
        })?;
        let mut client = Self {
            server_id: spec.server_id.to_owned(),
            child,
            stdin: Some(stdin),
            stdout: BufReader::new(stdout),
            next_id: AtomicU64::new(1),
            pid,
        };
        let _ = client
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": { "name": "ultron-roam", "version": env!("CARGO_PKG_VERSION") }
                }),
                timeout,
                cancel_rx,
            )
            .await?;
        let _ = client.notify("notifications/initialized", json!({})).await;
        Ok(client)
    }

    pub fn child_pid(&self) -> Option<u32> {
        self.pid
    }

    async fn write_line(&mut self, value: &Value) -> Result<(), McpError> {
        let line = serde_json::to_string(value).map_err(|err| McpError::Transport {
            server_id: self.server_id.clone(),
            detail: format!("encode json-rpc failed: {err}"),
        })?;
        let Some(stdin) = self.stdin.as_mut() else {
            return Err(McpError::Transport {
                server_id: self.server_id.clone(),
                detail: "stdio stdin closed".to_owned(),
            });
        };
        stdin
            .write_all(format!("{line}\n").as_bytes())
            .await
            .map_err(|err| McpError::Transport {
                server_id: self.server_id.clone(),
                detail: format!("write failed: {err}"),
            })?;
        stdin.flush().await.map_err(|err| McpError::Transport {
            server_id: self.server_id.clone(),
            detail: format!("flush failed: {err}"),
        })
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<(), McpError> {
        self.write_line(&json!({ "jsonrpc": "2.0", "method": method, "params": params }))
            .await
    }

    async fn read_response(&mut self, expected_id: u64) -> Result<Value, McpError> {
        loop {
            let mut line = String::new();
            let n = self
                .stdout
                .read_line(&mut line)
                .await
                .map_err(|err| McpError::Transport {
                    server_id: self.server_id.clone(),
                    detail: format!("read stdout failed: {err}"),
                })?;
            if n == 0 {
                return Err(McpError::Transport {
                    server_id: self.server_id.clone(),
                    detail: "stdio child closed stdout before replying".to_owned(),
                });
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(result) = parse_jsonrpc_frame(&self.server_id, expected_id, trimmed)? {
                return Ok(result);
            }
        }
    }

    pub async fn request(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> Result<Value, McpError> {
        if *cancel_rx.borrow() {
            return Err(McpError::Cancelled {
                server_id: self.server_id.clone(),
            });
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.write_line(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await?;

        let server_id = self.server_id.clone();
        let timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
        tokio::select! {
            res = tokio::time::timeout(timeout, self.read_response(id)) => {
                match res {
                    Ok(inner) => inner,
                    Err(_) => Err(McpError::Timeout { server_id, timeout_ms }),
                }
            }
            changed = cancel_rx.changed() => {
                let _ = changed;
                Err(McpError::Cancelled { server_id })
            }
        }
    }

    pub async fn shutdown_bounded(&mut self, wait: Duration) {
        self.stdin.take();
        let grace = if wait.is_zero() {
            Duration::from_millis(DEFAULT_SHUTDOWN_WAIT_MS)
        } else {
            wait
        };
        if tokio::time::timeout(grace, self.child.wait()).await.is_err() {
            let _ = self.child.kill().await;
            let _ = tokio::time::timeout(grace, self.child.wait()).await;
        }
    }
}

pub struct ParsedHttpUrl {
    pub host_header: String,
    pub connect_addr: String,
    pub path_and_query: String,
}

pub fn parse_http_url(server_id: &str, raw: &str) -> Result<ParsedHttpUrl, McpError> {
    let rest = raw.strip_prefix("http://").ok_or_else(|| {
        McpError::InvalidConfig(format!(
            "mcp server `{server_id}` http transport requires http:// url (got `{raw}`)"
        ))
    })?;
    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return Err(McpError::InvalidConfig(format!(
            "mcp server `{server_id}` url missing host"
        )));
    }
    let connect_addr = if authority.contains(':') {
        authority.to_owned()
    } else {
        format!("{authority}:80")
    };
    Ok(ParsedHttpUrl {
        host_header: authority.to_owned(),
        connect_addr,
        path_and_query: path_and_query.to_owned(),
    })
}

fn next_chunk_size(server_id: &str, slice: &[u8]) -> Result<(usize, usize), McpError> {
    let Some(rel_crlf) = slice.windows(2).position(|w| w == b"\r\n") else {
        return Err(McpError::BadFrame {
            server_id: server_id.to_owned(),
            detail: "truncated chunked response header".to_owned(),
        });
    };
    let size_str = std::str::from_utf8(&slice[..rel_crlf])
        .map_err(|_| McpError::BadFrame {
            server_id: server_id.to_owned(),
            detail: "non-utf8 chunk size".to_owned(),
        })?
        .split(';')
        .next()
        .unwrap_or("")
        .trim();
    let size = usize::from_str_radix(size_str, 16).map_err(|_| McpError::BadFrame {
        server_id: server_id.to_owned(),
        detail: "invalid hex chunk size".to_owned(),
    })?;
    Ok((size, rel_crlf + 2))
}

fn decode_chunked_body(server_id: &str, raw: &[u8]) -> Result<Vec<u8>, McpError> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < raw.len() {
        let (size, header_len) = next_chunk_size(server_id, &raw[pos..])?;
        pos += header_len;
        if size == 0 {
            break;
        }
        if pos + size + 2 > raw.len() || out.len() + size > MCP_MAX_FRAME_BYTES {
            return Err(McpError::BadFrame {
                server_id: server_id.to_owned(),
                detail: "chunked body truncated or oversized".to_owned(),
            });
        }
        out.extend_from_slice(&raw[pos..pos + size]);
        pos += size + 2;
    }
    Ok(out)
}

fn extract_sse_payload(server_id: &str, body: &str) -> Result<String, McpError> {
    let mut data_lines = Vec::new();
    for line in body.lines() {
        if let Some(rest) = line.trim_end_matches('\r').strip_prefix("data:") {
            let chunk = rest.trim();
            if !chunk.is_empty() {
                data_lines.push(chunk);
            }
        }
    }
    if data_lines.is_empty() {
        return Err(McpError::BadFrame {
            server_id: server_id.to_owned(),
            detail: "sse stream contained no data event".to_owned(),
        });
    }
    Ok(data_lines.join("\n"))
}

pub struct HttpRpcEndpoint<'a> {
    pub server_id: &'a str,
    pub url: &'a str,
    pub headers: &'a BTreeMap<String, String>,
    pub bearer_token: Option<&'a str>,
    pub sse_enabled: bool,
}

impl HttpRpcEndpoint<'_> {
    fn encode_wire_request(&self, parsed: &ParsedHttpUrl, body_bytes: &[u8]) -> Vec<u8> {
        let accept = if self.sse_enabled {
            "application/json, text/event-stream"
        } else {
            "application/json"
        };
        let mut wire = format!(
            "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nAccept: {accept}\r\nConnection: close\r\nContent-Length: {}\r\n",
            parsed.path_and_query,
            parsed.host_header,
            body_bytes.len()
        );
        if let Some(token) = self.bearer_token {
            wire.push_str(&format!("Authorization: Bearer {token}\r\n"));
        }
        for (k, v) in self.headers {
            let is_reserved = k.eq_ignore_ascii_case("authorization")
                || k.eq_ignore_ascii_case("host")
                || k.eq_ignore_ascii_case("content-length");
            if !is_reserved {
                wire.push_str(&format!("{k}: {v}\r\n"));
            }
        }
        wire.push_str("\r\n");
        let mut buf = wire.into_bytes();
        buf.extend_from_slice(body_bytes);
        buf
    }

    pub async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> Result<Value, McpError> {
        if *cancel_rx.borrow() {
            return Err(McpError::Cancelled {
                server_id: self.server_id.to_owned(),
            });
        }
        let parsed = parse_http_url(self.server_id, self.url)?;
        let req_id: u64 = 1;
        let body_bytes = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": method,
            "params": params,
        }))
        .map_err(|err| McpError::Transport {
            server_id: self.server_id.to_owned(),
            detail: format!("encode http rpc failed: {err}"),
        })?;
        let wire = self.encode_wire_request(&parsed, &body_bytes);
        let raw = exchange_tcp_bytes(self.server_id, &parsed.connect_addr, &wire, timeout, cancel_rx).await?;
        parse_http_rpc_response(self.server_id, req_id, &raw)
    }
}

async fn tcp_roundtrip(server_id: &str, connect_addr: &str, payload: &[u8]) -> Result<Vec<u8>, McpError> {
    let mut stream = TcpStream::connect(connect_addr)
        .await
        .map_err(|err| McpError::Transport {
            server_id: server_id.to_owned(),
            detail: format!("connect {connect_addr} failed: {err}"),
        })?;
    stream.write_all(payload).await.map_err(|err| McpError::Transport {
        server_id: server_id.to_owned(),
        detail: format!("write request failed: {err}"),
    })?;
    stream.flush().await.map_err(|err| McpError::Transport {
        server_id: server_id.to_owned(),
        detail: format!("flush request failed: {err}"),
    })?;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = stream.read(&mut chunk).await.map_err(|err| McpError::Transport {
            server_id: server_id.to_owned(),
            detail: format!("read response failed: {err}"),
        })?;
        if n == 0 {
            return Ok(raw);
        }
        if raw.len() + n > MCP_MAX_FRAME_BYTES + 16_384 {
            return Err(McpError::BadFrame {
                server_id: server_id.to_owned(),
                detail: format!("http response exceeded {MCP_MAX_FRAME_BYTES} byte limit"),
            });
        }
        raw.extend_from_slice(&chunk[..n]);
    }
}

async fn exchange_tcp_bytes(
    server_id: &str,
    connect_addr: &str,
    payload: &[u8],
    timeout: Duration,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<Vec<u8>, McpError> {
    let timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX);
    tokio::select! {
        res = tokio::time::timeout(timeout, tcp_roundtrip(server_id, connect_addr, payload)) => {
            match res {
                Ok(inner) => inner,
                Err(_) => Err(McpError::Timeout { server_id: server_id.to_owned(), timeout_ms }),
            }
        }
        changed = cancel_rx.changed() => {
            let _ = changed;
            Err(McpError::Cancelled { server_id: server_id.to_owned() })
        }
    }
}

struct ParsedHttpHead {
    status: u16,
    is_sse: bool,
    is_chunked: bool,
}

fn parse_http_head(server_id: &str, head: &str) -> Result<ParsedHttpHead, McpError> {
    let mut lines = head.lines();
    let status_line = lines.next().unwrap_or("");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| McpError::BadFrame {
            server_id: server_id.to_owned(),
            detail: format!("malformed http status line: `{status_line}`"),
        })?;
    let mut is_sse = false;
    let mut is_chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_ascii_lowercase();
            is_sse |= key == "content-type" && val.contains("text/event-stream");
            is_chunked |= key == "transfer-encoding" && val.contains("chunked");
        }
    }
    Ok(ParsedHttpHead {
        status,
        is_sse,
        is_chunked,
    })
}

fn parse_http_rpc_response(server_id: &str, expected_id: u64, raw: &[u8]) -> Result<Value, McpError> {
    let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err(McpError::BadFrame {
            server_id: server_id.to_owned(),
            detail: "http response missing header terminator".to_owned(),
        });
    };
    let head_str = std::str::from_utf8(&raw[..split]).map_err(|_| McpError::BadFrame {
        server_id: server_id.to_owned(),
        detail: "non-utf8 http response headers".to_owned(),
    })?;
    let head = parse_http_head(server_id, head_str)?;
    let body_bytes = if head.is_chunked {
        decode_chunked_body(server_id, &raw[split + 4..])?
    } else {
        raw[split + 4..].to_vec()
    };
    let body_text = String::from_utf8(body_bytes).map_err(|_| McpError::BadFrame {
        server_id: server_id.to_owned(),
        detail: "non-utf8 http response body".to_owned(),
    })?;
    if head.status == 401 || head.status == 403 {
        return Err(McpError::OAuthUnauthorized {
            server_id: server_id.to_owned(),
            status: head.status,
            detail: body_text,
        });
    }
    if !(200..300).contains(&head.status) {
        return Err(McpError::Transport {
            server_id: server_id.to_owned(),
            detail: format!("http status {}: {body_text}", head.status),
        });
    }
    let json_text = if head.is_sse {
        extract_sse_payload(server_id, &body_text)?
    } else {
        body_text
    };
    parse_jsonrpc_frame(server_id, expected_id, json_text.trim())?.ok_or_else(|| McpError::BadFrame {
        server_id: server_id.to_owned(),
        detail: "http response did not include rpc id".to_owned(),
    })
}
