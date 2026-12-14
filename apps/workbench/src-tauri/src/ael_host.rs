use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::{AppState, resolve_repo, run_blocking};

const MAX_API_PATH_LEN: usize = 4096;
const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;
const DEFAULT_MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(8);
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(40);
const READY_PROBE_TIMEOUT: Duration = Duration::from_secs(1);
#[cfg(unix)]
const SHUTDOWN_GRACE_PERIOD: Duration = Duration::from_millis(500);
#[cfg(unix)]
const SHUTDOWN_POLL_INTERVAL: Duration = Duration::from_millis(15);

const SINGLE_SEGMENT_ENDPOINTS: [&str; 10] = [
    "graph",
    "map",
    "check",
    "scan",
    "git",
    "revisions",
    "diff",
    "contract",
    "source",
    "context",
];
const KEYED_ENDPOINTS: [&str; 2] = ["context", "history"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AelApiPath(String);

impl AelApiPath {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AelHttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

enum HttpBodyFraming {
    Chunked,
    ContentLength(usize),
    CloseDelimited,
}

#[derive(Clone, Debug)]
pub struct AelHostConfig {
    pub ael_bin: PathBuf,
    pub startup_timeout: Duration,
    pub request_timeout: Duration,
    pub poll_interval: Duration,
    pub max_response_bytes: usize,
}

impl AelHostConfig {
    pub fn from_env() -> Self {
        Self {
            ael_bin: resolve_ael_server_bin(std::env::var_os("ULTRON_AEL_BIN").as_deref()),
            startup_timeout: DEFAULT_STARTUP_TIMEOUT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            poll_interval: DEFAULT_POLL_INTERVAL,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
        }
    }
}

struct ManagedAelServer {
    port: u16,
    child: Child,
    runtime_dir: PathBuf,
}

fn create_private_runtime_dir(port: u16) -> Result<PathBuf, String> {
    let dir_name = format!("ultron-ael-rt-{}-{port}", std::process::id());
    let mut candidates = Vec::new();
    if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR")
        && !xdg.is_empty()
    {
        candidates.push(PathBuf::from(xdg).join(&dir_name));
    }
    candidates.push(std::env::temp_dir().join(&dir_name));
    #[cfg(unix)]
    candidates.push(PathBuf::from("/tmp").join(&dir_name));

    let mut last_err = None;
    for path in candidates {
        match fs::create_dir_all(&path) {
            Ok(()) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if let Err(err) = fs::set_permissions(&path, fs::Permissions::from_mode(0o700)) {
                        eprintln!("ael_host: failed to set 0700 permissions on {}: {err}", path.display());
                    }
                }
                return Ok(path);
            }
            Err(err) => last_err = Some(err),
        }
    }
    Err(format!(
        "failed to create private AEL runtime dir: {}",
        last_err.map_or_else(|| "no candidate path".to_string(), |err| err.to_string())
    ))
}

fn remove_private_runtime_dir(path: &Path) {
    if let Err(err) = fs::remove_dir_all(path)
        && err.kind() != ErrorKind::NotFound
    {
        eprintln!("ael_host: failed to remove runtime dir {}: {err}", path.display());
    }
}

#[cfg(unix)]
fn signal_process_group(pgid: u32, signal: &str) {
    let target = format!("-{pgid}");
    if let Err(err) = Command::new("kill")
        .args([signal, "--", &target])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        eprintln!("ael_host: failed to send {signal} to process group {pgid}: {err}");
    }
}

impl ManagedAelServer {
    fn shutdown(&mut self) {
        let pid = self.child.id();
        let already_exited = matches!(self.child.try_wait(), Ok(Some(_)));

        #[cfg(unix)]
        {
            signal_process_group(pid, "-TERM");
            if !already_exited {
                let deadline = Instant::now() + SHUTDOWN_GRACE_PERIOD;
                while Instant::now() < deadline {
                    if matches!(self.child.try_wait(), Ok(Some(_))) {
                        break;
                    }
                    std::thread::sleep(SHUTDOWN_POLL_INTERVAL);
                }
            }
            signal_process_group(pid, "-KILL");
        }

        if !already_exited && !matches!(self.child.try_wait(), Ok(Some(_))) {
            if let Err(err) = self.child.kill()
                && err.kind() != ErrorKind::InvalidInput
            {
                eprintln!("ael_host: failed to kill child process {pid}: {err}");
            }
            if let Err(err) = self.child.wait() {
                eprintln!("ael_host: failed to reap child process {pid}: {err}");
            }
        }
        remove_private_runtime_dir(&self.runtime_dir);
    }
}

impl Drop for ManagedAelServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub struct AelHostManager {
    config: AelHostConfig,
    servers: Mutex<HashMap<PathBuf, ManagedAelServer>>,
}

impl AelHostManager {
    pub fn from_env() -> Self {
        Self::with_config(AelHostConfig::from_env())
    }

    pub fn with_config(config: AelHostConfig) -> Self {
        Self {
            config,
            servers: Mutex::new(HashMap::new()),
        }
    }

    pub fn get_json(&self, path: &str, repo_path: &Path) -> Result<serde_json::Value, String> {
        let validated_path = validate_ael_api_path(path)?;
        let canonical_repo = validate_ael_repo(repo_path)?;
        let port = self.ensure_server(&canonical_repo)?;
        let response = http_get_loopback(
            port,
            &validated_path,
            self.config.request_timeout,
            self.config.max_response_bytes,
        )?;
        if response.status != 200 {
            return Err(format_http_error(response.status, &response.body));
        }
        serde_json::from_slice(&response.body).map_err(|err| format!("invalid AEL JSON response: {err}"))
    }

    pub fn shutdown_all(&self) {
        let mut drained = {
            let mut guard = self.servers.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *guard)
        };
        for (_, mut server) in drained.drain() {
            server.shutdown();
        }
    }

    fn ensure_server(&self, canonical_repo: &Path) -> Result<u16, String> {
        let mut guard = self.servers.lock().unwrap_or_else(|poisoned| poisoned.into_inner());

        if let Some(existing) = guard.get_mut(canonical_repo) {
            if matches!(existing.child.try_wait(), Ok(None)) {
                return Ok(existing.port);
            }
            guard.remove(canonical_repo);
        }

        let listener = TcpListener::bind(("127.0.0.1", 0))
            .map_err(|err| format!("failed to allocate loopback port for ael: {err}"))?;
        let port = listener
            .local_addr()
            .map_err(|err| format!("failed to read loopback port for ael: {err}"))?
            .port();
        drop(listener);

        let runtime_dir = create_private_runtime_dir(port)?;
        let mut command = Command::new(&self.config.ael_bin);
        command
            .arg("serve")
            .arg("--no-daemon")
            .arg("--api-only")
            .arg("--host")
            .arg("127.0.0.1")
            .arg("--port")
            .arg(port.to_string())
            .arg("--root")
            .arg(canonical_repo)
            .env("XDG_RUNTIME_DIR", &runtime_dir)
            .current_dir(canonical_repo)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let child = match command.spawn() {
            Ok(child) => child,
            Err(err) => {
                remove_private_runtime_dir(&runtime_dir);
                return Err(format!("failed to spawn `{}`: {err}", self.config.ael_bin.display()));
            }
        };

        let mut server = ManagedAelServer {
            port,
            child,
            runtime_dir,
        };
        wait_for_server_ready(&mut server, &self.config)?;
        guard.insert(canonical_repo.to_path_buf(), server);
        Ok(port)
    }
}

impl Drop for AelHostManager {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}

#[tauri::command]
pub async fn ael_workbench_get(
    state: tauri::State<'_, AppState>,
    path: String,
    repo_path: Option<String>,
) -> Result<serde_json::Value, String> {
    let repo = resolve_repo(repo_path, &state.default_repo);
    let manager = Arc::clone(&state.ael_host);
    run_blocking(move || manager.get_json(&path, &repo)).await
}

pub fn resolve_ael_server_bin(raw: Option<&OsStr>) -> PathBuf {
    match raw {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => PathBuf::from("ael"),
    }
}

pub fn validate_ael_api_path(raw: &str) -> Result<AelApiPath, String> {
    if raw.is_empty() || raw.len() > MAX_API_PATH_LEN {
        return Err("AEL API path must be non-empty and within length limits".to_string());
    }
    if !raw.starts_with('/') || raw.starts_with("//") {
        return Err("AEL API path must be a relative path starting with a single `/`".to_string());
    }
    if raw
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace() || ch == '\\' || ch == '#')
    {
        return Err("AEL API path contains forbidden characters".to_string());
    }

    let (route_path, query_opt) = match raw.split_once('?') {
        Some((route, query)) => (route, Some(query)),
        None => (raw, None),
    };
    validate_ael_route_path(route_path, query_opt.is_some())?;
    if let Some(query) = query_opt {
        validate_query_string(query)?;
    }

    Ok(AelApiPath(raw.to_string()))
}

fn validate_ael_route_path(route_path: &str, has_query: bool) -> Result<(), String> {
    if route_path.contains("//") {
        return Err("AEL API path must not contain empty path segments".to_string());
    }
    if route_path.split('/').any(|seg| seg == ".." || seg == ".") {
        return Err("AEL API path must not contain relative path segments".to_string());
    }

    if route_path == "/api/workspaces" {
        if has_query {
            return Err("`/api/workspaces` does not accept query parameters".to_string());
        }
        return Ok(());
    }

    let rest = route_path
        .strip_prefix("/api/w/self/")
        .ok_or_else(|| format!("unsupported AEL API route `{route_path}`"))?;
    let segments: Vec<&str> = rest.split('/').collect();
    match segments.as_slice() {
        [endpoint] if SINGLE_SEGMENT_ENDPOINTS.contains(endpoint) => Ok(()),
        [endpoint, key] if KEYED_ENDPOINTS.contains(endpoint) => validate_key_segment(key),
        _ => Err(format!("unsupported AEL API endpoint `{route_path}`")),
    }
}

fn decode_percent_byte(bytes: &[u8], idx: usize) -> Result<u8, String> {
    let hi = bytes
        .get(idx + 1)
        .and_then(|b| char::from(*b).to_digit(16))
        .ok_or_else(|| "invalid percent-encoding in AEL API path".to_string())?;
    let lo = bytes
        .get(idx + 2)
        .and_then(|b| char::from(*b).to_digit(16))
        .ok_or_else(|| "invalid percent-encoding in AEL API path".to_string())?;
    Ok(((hi << 4) | lo) as u8)
}

fn validate_key_segment(key: &str) -> Result<(), String> {
    if key.is_empty() {
        return Err("AEL API key segment must not be empty".to_string());
    }
    let bytes = key.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        let byte = bytes[idx];
        if byte == b'%' {
            let val = decode_percent_byte(bytes, idx)?;
            if val < 0x20 || val == 0x7f || val == b'/' || val == b'\\' || val == b'#' {
                return Err("forbidden percent-encoded character in AEL key segment".to_string());
            }
            decoded.push(val);
            idx += 3;
            continue;
        }
        if !(byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b':' | b'~')) {
            return Err("unsupported character in AEL key segment".to_string());
        }
        decoded.push(byte);
        idx += 1;
    }

    let decoded_str = String::from_utf8_lossy(&decoded);
    if decoded_str == "." || decoded_str == ".." || decoded_str.contains("..") {
        return Err("traversal sequence is not allowed in AEL key segment".to_string());
    }
    Ok(())
}

fn validate_query_string(query: &str) -> Result<(), String> {
    if query.is_empty() {
        return Err("AEL API query string must not be empty when `?` is present".to_string());
    }
    let bytes = query.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() {
        let byte = bytes[idx];
        if byte == b'%' {
            let val = decode_percent_byte(bytes, idx)?;
            if val < 0x20 || val == 0x7f {
                return Err("encoded control character is not allowed in AEL query string".to_string());
            }
            idx += 3;
            continue;
        }
        let allowed = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_'
                    | b'.'
                    | b'~'
                    | b'='
                    | b'&'
                    | b'+'
                    | b'/'
                    | b':'
                    | b','
                    | b';'
                    | b'@'
                    | b'!'
                    | b'$'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
            );
        if !allowed {
            return Err("unsupported character in AEL API query string".to_string());
        }
        idx += 1;
    }
    Ok(())
}

fn validate_ael_repo(repo_path: &Path) -> Result<PathBuf, String> {
    let canonical = fs::canonicalize(repo_path)
        .map_err(|err| format!("repository path not accessible ({}): {err}", repo_path.display()))?;
    let meta = fs::metadata(&canonical)
        .map_err(|err| format!("failed to inspect repository path ({}): {err}", canonical.display()))?;
    if !meta.is_dir() {
        return Err(format!("repository path is not a directory: {}", canonical.display()));
    }
    if !canonical.join(".ael").is_dir() {
        return Err("no .ael directory in repository".to_string());
    }
    Ok(canonical)
}

fn wait_for_server_ready(server: &mut ManagedAelServer, config: &AelHostConfig) -> Result<(), String> {
    let probe_path = validate_ael_api_path("/api/workspaces")?;
    let deadline = Instant::now() + config.startup_timeout;
    let mut last_error = String::from("no response yet");

    loop {
        if let Some(status) = server
            .child
            .try_wait()
            .map_err(|err| format!("failed to poll ael server process: {err}"))?
        {
            return Err(format!("ael server exited before becoming ready ({status})"));
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(format!(
                "timed out waiting for ael loopback server on 127.0.0.1:{} ({last_error})",
                server.port
            ));
        }

        let probe_timeout = remaining.min(READY_PROBE_TIMEOUT);
        match http_get_loopback(server.port, &probe_path, probe_timeout, config.max_response_bytes) {
            Ok(resp) if resp.status == 200 => return Ok(()),
            Ok(resp) => {
                last_error = format!("HTTP {}", resp.status);
            }
            Err(err) => {
                last_error = err;
            }
        }

        let sleep_for = config
            .poll_interval
            .min(deadline.saturating_duration_since(Instant::now()));
        if !sleep_for.is_zero() {
            std::thread::sleep(sleep_for);
        }
    }
}

fn http_get_loopback(
    port: u16,
    path: &AelApiPath,
    timeout: Duration,
    max_response_bytes: usize,
) -> Result<AelHttpResponse, String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let deadline = Instant::now() + timeout;
    let mut stream = TcpStream::connect_timeout(&addr, timeout)
        .map_err(|err| format!("failed to connect to ael server on {addr}: {err}"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|err| format!("failed to set write timeout: {err}"))?;

    let request = format!(
        "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n",
        path.as_str()
    );
    stream
        .write_all(request.as_bytes())
        .and_then(|()| stream.flush())
        .map_err(|err| format!("failed to send HTTP request to ael server: {err}"))?;

    let max_raw = max_response_bytes.saturating_add(MAX_HTTP_HEADER_BYTES);
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("timed out reading HTTP response from ael server".to_string());
        }
        stream
            .set_read_timeout(Some(remaining))
            .map_err(|err| format!("failed to set read timeout: {err}"))?;

        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if raw.len().saturating_add(n) > max_raw {
                    return Err("AEL HTTP response exceeded maximum allowed size".to_string());
                }
                raw.extend_from_slice(&buf[..n]);
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                return Err("timed out reading HTTP response from ael server".to_string());
            }
            Err(err) => {
                return Err(format!("failed reading HTTP response from ael server: {err}"));
            }
        }
    }

    parse_http_response(&raw)
}

pub fn parse_http_response(raw: &[u8]) -> Result<AelHttpResponse, String> {
    let header_end = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| "incomplete HTTP response headers".to_string())?;
    let header_str =
        std::str::from_utf8(&raw[..header_end]).map_err(|_| "HTTP response headers are not valid UTF-8".to_string())?;
    let mut lines = header_str.split("\r\n");

    let status_line = lines.next().ok_or_else(|| "missing HTTP status line".to_string())?;
    let status = parse_http_status_line(status_line)?;
    let framing = parse_http_body_framing(lines)?;
    let body_bytes = &raw[header_end + 4..];

    let body = match framing {
        HttpBodyFraming::Chunked => decode_chunked_body(body_bytes)?,
        HttpBodyFraming::ContentLength(expected_len) => {
            if body_bytes.len() < expected_len {
                return Err(format!(
                    "truncated HTTP body: expected {expected_len} bytes, got {}",
                    body_bytes.len()
                ));
            }
            body_bytes[..expected_len].to_vec()
        }
        HttpBodyFraming::CloseDelimited => body_bytes.to_vec(),
    };

    Ok(AelHttpResponse { status, body })
}

fn parse_http_status_line(status_line: &str) -> Result<u16, String> {
    let mut parts = status_line.split_ascii_whitespace();
    let version = parts.next().ok_or_else(|| "missing HTTP version".to_string())?;
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(format!("unsupported HTTP version `{version}`"));
    }
    let status_str = parts.next().ok_or_else(|| "missing HTTP status code".to_string())?;
    if status_str.len() != 3 || !status_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("invalid HTTP status code `{status_str}`"));
    }
    let status: u16 = status_str
        .parse()
        .map_err(|_| format!("invalid HTTP status code `{status_str}`"))?;
    if !(100..=599).contains(&status) {
        return Err(format!("HTTP status code out of range: {status}"));
    }
    Ok(status)
}

fn parse_http_body_framing<'a>(lines: impl Iterator<Item = &'a str>) -> Result<HttpBodyFraming, String> {
    let mut is_chunked = false;
    let mut content_length: Option<usize> = None;

    for line in lines.filter(|line| !line.is_empty()) {
        let (raw_name, raw_value) = line
            .split_once(':')
            .ok_or_else(|| format!("malformed HTTP header line `{line}`"))?;
        let name = raw_name.trim();
        let value = raw_value.trim();

        if name.eq_ignore_ascii_case("transfer-encoding") {
            is_chunked |= value
                .split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("chunked"));
            continue;
        }
        if !name.eq_ignore_ascii_case("content-length") {
            continue;
        }
        let parsed = value
            .parse::<usize>()
            .map_err(|_| format!("invalid Content-Length header `{value}`"))?;
        if content_length.is_some_and(|existing| existing != parsed) {
            return Err("conflicting Content-Length headers in HTTP response".to_string());
        }
        content_length = Some(parsed);
    }

    Ok(match (is_chunked, content_length) {
        (true, _) => HttpBodyFraming::Chunked,
        (false, Some(len)) => HttpBodyFraming::ContentLength(len),
        (false, None) => HttpBodyFraming::CloseDelimited,
    })
}

fn parse_chunk_size_line(input: &[u8], pos: usize) -> Result<(usize, usize), String> {
    let rel_crlf = input[pos..]
        .windows(2)
        .position(|window| window == b"\r\n")
        .ok_or_else(|| "malformed chunked response: missing chunk size CRLF".to_string())?;
    let size_line = std::str::from_utf8(&input[pos..pos + rel_crlf])
        .map_err(|_| "malformed chunked response: non-UTF-8 chunk size".to_string())?;
    let size_hex = size_line.split(';').next().unwrap_or("").trim();
    if size_hex.is_empty() || !size_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("malformed chunked response: invalid chunk size `{size_hex}`"));
    }
    let chunk_size = usize::from_str_radix(size_hex, 16).map_err(|_| format!("chunk size overflow `{size_hex}`"))?;
    Ok((chunk_size, pos + rel_crlf + 2))
}

fn consume_chunk_trailers(input: &[u8], mut trailer_pos: usize) -> Result<(), String> {
    loop {
        if input.get(trailer_pos..trailer_pos + 2) == Some(b"\r\n") {
            return Ok(());
        }
        let next_crlf = input[trailer_pos..]
            .windows(2)
            .position(|window| window == b"\r\n")
            .ok_or_else(|| "malformed chunked response: unterminated final chunk".to_string())?;
        trailer_pos += next_crlf + 2;
    }
}

fn decode_chunked_body(input: &[u8]) -> Result<Vec<u8>, String> {
    let mut decoded = Vec::new();
    let mut pos = 0;

    loop {
        let (chunk_size, next_pos) = parse_chunk_size_line(input, pos)?;
        pos = next_pos;

        if chunk_size == 0 {
            consume_chunk_trailers(input, pos)?;
            return Ok(decoded);
        }

        let data_end = pos
            .checked_add(chunk_size)
            .ok_or_else(|| "chunked response offset overflow".to_string())?;
        let crlf_end = data_end
            .checked_add(2)
            .ok_or_else(|| "chunked response offset overflow".to_string())?;
        if crlf_end > input.len() {
            return Err("truncated chunked HTTP response body".to_string());
        }
        if &input[data_end..crlf_end] != b"\r\n" {
            return Err("malformed chunked response: missing CRLF after chunk payload".to_string());
        }
        decoded.extend_from_slice(&input[pos..data_end]);
        pos = crlf_end;
    }
}

fn format_http_error(status: u16, body: &[u8]) -> String {
    if let Ok(json) = serde_json::from_slice::<serde_json::Value>(body) {
        let message = json
            .get("error")
            .and_then(|err| err.get("message").and_then(|v| v.as_str()).or_else(|| err.as_str()))
            .or_else(|| json.get("message").and_then(|v| v.as_str()));
        if let Some(msg) = message.map(str::trim).filter(|m| !m.is_empty()) {
            return format!("AEL HTTP {status}: {msg}");
        }
    }

    let raw = String::from_utf8_lossy(body);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        format!("AEL HTTP {status}")
    } else {
        let snippet: String = trimmed.chars().take(300).collect();
        format!("AEL HTTP {status}: {snippet}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    impl AelHostManager {
        fn running_servers(&self) -> Vec<(u32, u16)> {
            let guard = self.servers.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.values().map(|server| (server.child.id(), server.port)).collect()
        }
    }

    struct TempDirGuard {
        root: PathBuf,
    }

    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!("ultron-ael-host-{label}-{}-{seq}", std::process::id()));
            fs::create_dir_all(&root).expect("create temp dir");
            Self { root }
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            if let Err(err) = fs::remove_dir_all(&self.root)
                && err.kind() != ErrorKind::NotFound
            {
                eprintln!("ael_host: test cleanup failed for {}: {err}", self.root.display());
            }
        }
    }

    #[test]
    fn validate_path_accepts_allowed_routes_and_queries() {
        let valid = [
            "/api/workspaces",
            "/api/w/self/graph",
            "/api/w/self/map",
            "/api/w/self/check",
            "/api/w/self/scan",
            "/api/w/self/git",
            "/api/w/self/revisions",
            "/api/w/self/diff",
            "/api/w/self/diff?base=HEAD~1&head=HEAD",
            "/api/w/self/diff?range=main..HEAD",
            "/api/w/self/contract?path=src/app.tsx",
            "/api/w/self/source?path=src/app.tsx&start=1&end=50",
            "/api/w/self/context",
            "/api/w/self/context?key=requirement.clinical_visit",
            "/api/w/self/context/requirement.clinical_visit",
            "/api/w/self/context/symbol.mod::fn_name",
            "/api/w/self/context/symbol.mod%3A%3Afn_name?depth=2",
            "/api/w/self/history/requirement.clinical_visit?limit=20",
        ];

        for candidate in valid {
            let parsed = validate_ael_api_path(candidate)
                .unwrap_or_else(|err| panic!("expected `{candidate}` to be valid, got error: {err}"));
            assert_eq!(parsed.as_str(), candidate);
        }
    }

    #[test]
    fn validate_path_rejects_traversal_injection_control_chars_and_arbitrary_routes() {
        let invalid = [
            "",
            "api/workspaces",
            "http://127.0.0.1:5273/api/workspaces",
            "https://evil.example/api/w/self/graph",
            "//127.0.0.1/api/workspaces",
            "/api//w/self/graph",
            "/api/w/self//graph",
            "/api/workspaces?extra=1",
            "/api/workspaces/extra",
            "/api/workspaces#frag",
            "/api/w/self/graph#frag",
            "/api/w/self/graph?a=1#frag",
            "/api/w/self/graph?",
            "/api/w/self/../workspaces",
            "/api/w/self/context/..",
            "/api/w/self/context/.",
            "/api/w/self/context/%2e%2e",
            "/api/w/self/history/%2E%2E",
            "/api/w/self/context/a..b",
            "/api/w/self/context/a%2Fb",
            "/api/w/self/context/a%5Cb",
            "/api/w/self/context/",
            "/api/w/self/history",
            "/api/w/self/history/",
            "/api/w/self/context/a/b",
            "/api/w/other/graph",
            "/api/admin",
            "/api/w/self/unknown",
            "/api/w/self/graph\\x",
            "/api/w/self/graph?p=a\\b",
            "/api/w/self/graph\r\nHost: evil",
            "/api/w/self/graph\n",
            "/api/w/self/graph\0",
            "/api/w/self/graph HTTP/1.1",
            "/api/w/self/graph?x=%0d%0a",
            "/api/w/self/graph?x=%2",
            "/api/w/self/graph?x=%ZZ",
            "/api/w/self/graph?x=<script>",
        ];

        for candidate in invalid {
            assert!(
                validate_ael_api_path(candidate).is_err(),
                "expected `{candidate:?}` to be rejected"
            );
        }
    }

    #[test]
    fn resolve_ael_server_bin_uses_override_or_default() {
        assert_eq!(resolve_ael_server_bin(None), PathBuf::from("ael"));
        assert_eq!(resolve_ael_server_bin(Some(OsStr::new(""))), PathBuf::from("ael"));
        assert_eq!(
            resolve_ael_server_bin(Some(OsStr::new("/custom/bin/ael"))),
            PathBuf::from("/custom/bin/ael")
        );
    }

    #[test]
    fn missing_dot_ael_returns_error_without_spawning() {
        let tmp = TempDirGuard::new("missing-ael");
        let repo = tmp.root.join("repo-without-ael");
        fs::create_dir_all(&repo).expect("create repo dir");

        let marker = tmp.root.join("spawned.marker");
        let decoy_bin = tmp.root.join("fake-ael.sh");
        fs::write(&decoy_bin, format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()))
            .expect("write decoy binary");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&decoy_bin, fs::Permissions::from_mode(0o755)).expect("chmod decoy");
        }

        let manager = AelHostManager::with_config(AelHostConfig {
            ael_bin: decoy_bin,
            startup_timeout: Duration::from_secs(2),
            request_timeout: Duration::from_secs(2),
            poll_interval: Duration::from_millis(20),
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
        });

        let err = manager
            .get_json("/api/workspaces", &repo)
            .expect_err("repo without .ael must error");
        assert_eq!(err, "no .ael directory in repository");
        assert!(!marker.exists(), "ael binary must not be spawned when .ael is absent");
        assert!(manager.running_servers().is_empty());
    }

    #[test]
    fn parses_content_length_http_response() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 23\r\n\r\n{\"workspaces\":[\"self\"]}trailing";
        let resp = parse_http_response(raw).expect("parse content-length response");
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, br#"{"workspaces":["self"]}"#);

        let truncated = b"HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\n{\"short\":true}";
        assert!(parse_http_response(truncated).is_err(), "truncated body must fail");

        let conflicting = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 6\r\n\r\n123456";
        assert!(
            parse_http_response(conflicting).is_err(),
            "conflicting Content-Length headers must fail"
        );
    }

    #[test]
    fn parses_chunked_http_response_with_extensions_and_trailers() {
        let raw = concat!(
            "HTTP/1.1 200 OK\r\n",
            "Transfer-Encoding: gzip, chunked\r\n",
            "Content-Type: application/json\r\n",
            "\r\n",
            "B;ext=ignored\r\n",
            "{\"ok\":true,\r\n",
            "a\r\n",
            "\"count\":7}\r\n",
            "0\r\n",
            "X-Trailer: done\r\n",
            "\r\n"
        );
        let resp = parse_http_response(raw.as_bytes()).expect("parse chunked response");
        assert_eq!(resp.status, 200);
        let parsed: serde_json::Value = serde_json::from_slice(&resp.body).expect("valid json");
        assert_eq!(parsed, serde_json::json!({"ok": true, "count": 7}));

        let bad_chunk = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhi";
        assert!(parse_http_response(bad_chunk).is_err(), "truncated chunk must fail");
    }

    #[test]
    fn loopback_http_client_handles_chunked_content_length_and_error_status() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind test listener");
        let port = listener.local_addr().expect("listener addr").port();

        let server_thread = std::thread::spawn(move || {
            for idx in 0..3 {
                let (mut stream, _) = listener.accept().expect("accept client");
                let mut req_buf = [0u8; 1024];
                let read_bytes = stream.read(&mut req_buf).expect("read request");
                assert!(read_bytes > 0, "expected non-empty HTTP request");
                let reply = match idx {
                    0 => {
                        let body = r#"{"mode":"cl"}"#;
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len())
                    }
                    1 => {
                        let p1 = r#"{"mode":"#;
                        let p2 = r#""chunked"}"#;
                        format!(
                            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{p1}\r\n{:X}\r\n{p2}\r\n0\r\n\r\n",
                            p1.len(),
                            p2.len()
                        )
                    }
                    _ => {
                        let body = r#"{"error":{"code":"not_found","message":"missing key"}}"#;
                        format!("HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\n\r\n{body}", body.len())
                    }
                };
                stream.write_all(reply.as_bytes()).expect("write reply");
            }
        });

        let path = validate_ael_api_path("/api/workspaces").expect("valid path");
        let r0 = http_get_loopback(port, &path, Duration::from_secs(5), DEFAULT_MAX_RESPONSE_BYTES)
            .expect("content-length request");
        assert_eq!(r0.status, 200);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&r0.body).expect("json"),
            serde_json::json!({"mode": "cl"})
        );

        let r1 = http_get_loopback(port, &path, Duration::from_secs(5), DEFAULT_MAX_RESPONSE_BYTES)
            .expect("chunked request");
        assert_eq!(r1.status, 200);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&r1.body).expect("json"),
            serde_json::json!({"mode": "chunked"})
        );

        let r2 =
            http_get_loopback(port, &path, Duration::from_secs(5), DEFAULT_MAX_RESPONSE_BYTES).expect("404 request");
        assert_eq!(r2.status, 404);
        assert_eq!(format_http_error(r2.status, &r2.body), "AEL HTTP 404: missing key");

        server_thread.join().expect("join server thread");
    }

    #[test]
    fn stateful_fuzz_path_validator_and_http_parser_50_seeds_10k_ops() {
        let tokens = [
            "/",
            "//",
            "/api/",
            "/api/workspaces",
            "/api/w/self/",
            "graph",
            "context",
            "history",
            "admin",
            "..",
            ".",
            "%2e%2e",
            "%2f",
            "%3A",
            "?",
            "k=v&a=1",
            "#",
            "\\",
            "\r\n",
            " ",
            "requirement.id",
        ];

        for seed in 0..50u64 {
            let mut rng = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let mut next = || {
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (rng >> 33) as usize
            };

            for op in 0..200usize {
                let len = 1 + (next() % 5);
                let candidate: String = (0..len).map(|_| tokens[next() % tokens.len()]).collect();
                if let Ok(valid) = validate_ael_api_path(&candidate) {
                    let s = valid.as_str();
                    assert!(
                        s.starts_with('/') && !s.starts_with("//"),
                        "seed={seed} op={op} s={s:?}"
                    );
                    assert!(!s.contains('\\') && !s.contains('#'), "seed={seed} op={op} s={s:?}");
                    assert!(
                        !s.chars().any(|c| c.is_control() || c.is_whitespace()),
                        "seed={seed} op={op} s={s:?}"
                    );
                    let route = s.split_once('?').map_or(s, |(r, _)| r);
                    assert!(
                        !route.split('/').any(|seg| seg == ".." || seg == "."),
                        "seed={seed} op={op} route={route:?}"
                    );
                }

                let body_len = next() % 48;
                let payload: Vec<u8> = (0..body_len).map(|i| b'a' + ((next() + i) % 26) as u8).collect();
                let split = if body_len > 1 { next() % body_len } else { 0 };
                let mut framed = Vec::from(&b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n"[..]);
                if split > 0 {
                    framed.extend_from_slice(format!("{split:x}\r\n").as_bytes());
                    framed.extend_from_slice(&payload[..split]);
                    framed.extend_from_slice(b"\r\n");
                }
                if body_len > split {
                    let rem = body_len - split;
                    framed.extend_from_slice(format!("{rem:X}\r\n").as_bytes());
                    framed.extend_from_slice(&payload[split..]);
                    framed.extend_from_slice(b"\r\n");
                }
                framed.extend_from_slice(b"0\r\n\r\n");

                let parsed = parse_http_response(&framed).expect("valid chunked frame must parse");
                assert_eq!(parsed.status, 200);
                assert_eq!(parsed.body, payload, "seed={seed} op={op} chunked round-trip mismatch");

                let cut = next() % framed.len();
                drop(parse_http_response(&framed[..cut]));
            }
        }
    }

    #[test]
    fn integration_real_dental_repo_serves_json_and_cleans_up_child_pid() {
        let repo = Path::new("/home/bryan/Projects/img-dental-dashboard");
        if !repo.join(".ael").is_dir() {
            eprintln!("skipping real dental integration test: {} missing .ael", repo.display());
            return;
        }

        let config = AelHostConfig::from_env();
        let ael_available = Command::new(&config.ael_bin)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|st| st.success());
        if !ael_available {
            eprintln!(
                "skipping real dental integration test: `{}` binary unavailable",
                config.ael_bin.display()
            );
            return;
        }

        let manager = AelHostManager::with_config(config);

        let workspaces = manager
            .get_json("/api/workspaces", repo)
            .expect("GET /api/workspaces must succeed against real dental repo");
        let ws_list = workspaces
            .get("workspaces")
            .and_then(|v| v.as_array())
            .expect("workspaces must be a JSON array");
        assert!(
            ws_list.iter().any(|v| v.as_str() == Some("self")),
            "workspaces must include `self`: {workspaces}"
        );

        let graph = manager
            .get_json("/api/w/self/graph", repo)
            .expect("GET /api/w/self/graph must succeed against real dental repo");
        let graph_obj = graph.as_object().expect("graph response must be a JSON object");
        assert!(!graph_obj.is_empty(), "graph response must be non-empty JSON");
        let matches = graph
            .get("matches")
            .and_then(|v| v.as_array())
            .expect("graph must contain matches array");
        assert!(!matches.is_empty(), "dental graph matches must be non-empty");

        let servers = manager.running_servers();
        assert_eq!(servers.len(), 1, "expected exactly one cached ael server process");
        let (pid, port) = servers[0];

        manager.shutdown_all();
        assert!(
            manager.running_servers().is_empty(),
            "manager map must be empty after shutdown_all"
        );
        assert!(
            TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_millis(200)).is_err(),
            "ael loopback port {port} must be closed after shutdown_all"
        );

        #[cfg(target_os = "linux")]
        {
            let proc_dir = PathBuf::from(format!("/proc/{pid}"));
            assert!(
                !proc_dir.exists(),
                "spawned ael child pid {pid} must be terminated and reaped after shutdown_all"
            );
        }

        let (drop_pid, drop_port) = {
            let drop_manager = AelHostManager::from_env();
            let ws = drop_manager
                .get_json("/api/workspaces", repo)
                .expect("second manager must serve /api/workspaces");
            assert!(ws.get("workspaces").is_some());
            let running = drop_manager.running_servers();
            assert_eq!(running.len(), 1);
            running[0]
        };
        assert!(
            TcpStream::connect_timeout(
                &SocketAddr::from(([127, 0, 0, 1], drop_port)),
                Duration::from_millis(200)
            )
            .is_err(),
            "ael loopback port {drop_port} must be closed after Drop"
        );
        #[cfg(target_os = "linux")]
        {
            let proc_dir = PathBuf::from(format!("/proc/{drop_pid}"));
            assert!(
                !proc_dir.exists(),
                "spawned ael child pid {drop_pid} must be terminated and reaped on Drop"
            );
        }
        #[cfg(all(unix, not(target_os = "linux")))]
        {
            let alive = Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|st| st.success());
            assert!(!alive, "spawned ael child pid {pid} must be dead after shutdown_all");
        }
    }
}
