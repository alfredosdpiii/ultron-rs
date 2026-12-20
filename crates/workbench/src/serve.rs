use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ultron_json::{
    JsonDecode, JsonEncode, JsonMap, JsonValue, from_json_str, impl_json_struct, json_object,
    to_json_string,
};

use crate::model::{Error, GraphPatch, OverlayEntry};
use crate::projections::ProjectionKind;

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
const SOCKET_TIMEOUT: Duration = Duration::from_secs(30);
const WATCH_STEP: Duration = Duration::from_millis(500);
const WATCH_POLL_INTERVAL: Duration = Duration::from_secs(5);
const WATCH_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);

#[derive(Clone, Debug)]
pub struct ServeConfig {
    pub bind_addr: String,
    pub default_repo: PathBuf,
    pub agent_dir: PathBuf,
    pub dist_dir: PathBuf,
}

struct ServerState {
    default_repo: PathBuf,
    agent_dir: PathBuf,
    dist_dir: PathBuf,
    shutdown: AtomicBool,
    watch_generation: AtomicU64,
}

pub struct RunningServer {
    addr: SocketAddr,
    state: Arc<ServerState>,
    accept_thread: Option<JoinHandle<()>>,
}

impl RunningServer {
    #[must_use]
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn shutdown(mut self) {
        self.state.shutdown.store(true, Ordering::Release);
        let wake_ip = match self.addr.ip() {
            IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
            other => other,
        };
        let _ = TcpStream::connect_timeout(
            &SocketAddr::new(wake_ip, self.addr.port()),
            Duration::from_millis(500),
        );
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
    }
}

pub fn start_server(config: ServeConfig) -> Result<RunningServer, Error> {
    let listener = TcpListener::bind(&config.bind_addr)
        .map_err(|err| Error(format!("failed to bind {}: {err}", config.bind_addr)))?;
    let addr = listener.local_addr()?;
    let state = Arc::new(ServerState {
        default_repo: config.default_repo,
        agent_dir: config.agent_dir,
        dist_dir: config.dist_dir,
        shutdown: AtomicBool::new(false),
        watch_generation: AtomicU64::new(0),
    });
    let accept_thread = spawn_accept_loop(listener, Arc::clone(&state))?;
    Ok(RunningServer {
        addr,
        state,
        accept_thread: Some(accept_thread),
    })
}

fn spawn_accept_loop(
    listener: TcpListener,
    state: Arc<ServerState>,
) -> Result<JoinHandle<()>, Error> {
    thread::Builder::new()
        .name("workbench-http-accept".to_string())
        .spawn(move || run_accept_loop(listener, state))
        .map_err(|err| Error(format!("failed to spawn accept thread: {err}")))
}

fn run_accept_loop(listener: TcpListener, state: Arc<ServerState>) {
    for incoming in listener.incoming() {
        if state.shutdown.load(Ordering::Acquire) {
            break;
        }
        let Ok(stream) = incoming else {
            if state.shutdown.load(Ordering::Acquire) {
                break;
            }
            continue;
        };
        let conn_state = Arc::clone(&state);
        let _ = thread::spawn(move || handle_connection(stream, &conn_state));
    }
}

pub fn serve(config: ServeConfig) -> Result<(), Error> {
    let mut server = start_server(config)?;
    if let Some(handle) = server.accept_thread.take() {
        let _ = handle.join();
    }
    Ok(())
}

struct HttpRequest {
    method: String,
    path: String,
    query: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

enum ParseError {
    BadRequest(&'static str),
    HeaderTooLarge,
    PayloadTooLarge,
    Io,
}

fn read_header_block(reader: &mut BufReader<&mut TcpStream>) -> Result<String, ParseError> {
    let mut raw_headers = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).map_err(|_| ParseError::Io)?;
        if n == 0 {
            return Err(ParseError::Io);
        }
        raw_headers.extend_from_slice(line.as_bytes());
        if raw_headers.len() > MAX_HEADER_BYTES {
            return Err(ParseError::HeaderTooLarge);
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
    }
    String::from_utf8(raw_headers).map_err(|_| ParseError::BadRequest("invalid utf-8 headers"))
}

fn parse_request_line(request_line: &str) -> Result<(String, String, String), ParseError> {
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or(ParseError::BadRequest("missing method"))?
        .to_string();
    let target = parts.next().ok_or(ParseError::BadRequest("missing target"))?;
    let _version = parts
        .next()
        .ok_or(ParseError::BadRequest("missing http version"))?;
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.to_string(), String::new()),
    };
    Ok((method, path, query))
}

fn parse_headers<'a>(lines: impl Iterator<Item = &'a str>) -> HashMap<String, String> {
    let mut headers = HashMap::new();
    for header_line in lines {
        if let Some((name, val)) = header_line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), val.trim().to_string());
        }
    }
    headers
}

fn read_http_request(stream: &mut TcpStream) -> Result<HttpRequest, ParseError> {
    let mut reader = BufReader::new(stream);
    let header_text = read_header_block(&mut reader)?;
    let mut lines = header_text.lines();
    let request_line = lines.next().ok_or(ParseError::BadRequest("empty request"))?;
    let (method, path, query) = parse_request_line(request_line)?;
    let headers = parse_headers(lines);

    let content_length = match headers.get("content-length") {
        Some(raw) => raw
            .parse::<usize>()
            .map_err(|_| ParseError::BadRequest("invalid content-length"))?,
        None => 0,
    };
    if content_length > MAX_BODY_BYTES {
        return Err(ParseError::PayloadTooLarge);
    }

    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body).map_err(|_| ParseError::Io)?;
    }
    Ok(HttpRequest {
        method,
        path,
        query,
        headers,
        body,
    })
}

fn handle_connection(mut stream: TcpStream, state: &ServerState) {
    let _ = stream.set_read_timeout(Some(SOCKET_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SOCKET_TIMEOUT));

    let req = match read_http_request(&mut stream) {
        Ok(req) => req,
        Err(ParseError::BadRequest(msg)) => {
            let _ = write_json(&mut stream, 400, "Bad Request", &error_json(msg));
            return;
        }
        Err(ParseError::HeaderTooLarge) => {
            let _ = write_json(
                &mut stream,
                431,
                "Request Header Fields Too Large",
                &error_json("headers exceed 64 KiB"),
            );
            return;
        }
        Err(ParseError::PayloadTooLarge) => {
            let _ = write_json(
                &mut stream,
                413,
                "Payload Too Large",
                &error_json("body exceeds 2 MiB"),
            );
            return;
        }
        Err(ParseError::Io) => return,
    };

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/health") => {
            let default_repo = state.default_repo.to_string_lossy().into_owned();
            let payload = json_object!(
                "ok" => true,
                "mode" => "http",
                "default_repo" => default_repo,
            );
            let _ = write_json(&mut stream, 200, "OK", &payload);
        }
        ("POST", "/api/rpc") => handle_rpc(&req, state, &mut stream),
        ("GET", "/api/asset") => handle_asset(&req, state, &mut stream),
        ("GET", "/api/watch") => handle_watch(&req, state, &mut stream),
        ("GET", _) => handle_static(&req, state, &mut stream),
        _ => {
            let _ = write_json(
                &mut stream,
                405,
                "Method Not Allowed",
                &error_json("method not allowed"),
            );
        }
    }
}

struct RpcRequest {
    method: String,
    params: Option<JsonValue>,
}

impl_json_struct!(RpcRequest {
    required method: "method",
    default params: "params" = None,
});

struct RpcError {
    status: u16,
    reason: &'static str,
    message: String,
}

impl RpcError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: 400,
            reason: "Bad Request",
            message: message.into(),
        }
    }

    fn forbidden(message: impl Into<String>) -> Self {
        Self {
            status: 403,
            reason: "Forbidden",
            message: message.into(),
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self {
            status: 500,
            reason: "Internal Server Error",
            message: message.into(),
        }
    }
}

fn handle_rpc(req: &HttpRequest, state: &ServerState, stream: &mut TcpStream) {
    let is_json = req
        .headers
        .get("content-type")
        .is_some_and(|ct| ct.to_ascii_lowercase().contains("application/json"));
    if !is_json {
        let _ = write_json(
            stream,
            415,
            "Unsupported Media Type",
            &error_json("Content-Type must be application/json"),
        );
        return;
    }

    let body_text = match std::str::from_utf8(&req.body) {
        Ok(text) => text,
        Err(err) => {
            let _ = write_json(stream, 400, "Bad Request", &error_json(err.to_string()));
            return;
        }
    };
    let rpc: RpcRequest = match from_json_str(body_text) {
        Ok(parsed) => parsed,
        Err(err) => {
            let _ = write_json(stream, 400, "Bad Request", &error_json(err.to_string()));
            return;
        }
    };

    let params = rpc.params.unwrap_or_else(|| JsonValue::Object(JsonMap::new()));
    match dispatch_rpc(&rpc.method, &params, state) {
        Ok(value) => {
            let _ = write_json(stream, 200, "OK", &value);
        }
        Err(err) => {
            let _ = write_json(stream, err.status, err.reason, &error_json(err.message));
        }
    }
}

fn dispatch_rpc(method: &str, params: &JsonValue, state: &ServerState) -> Result<JsonValue, RpcError> {
    let repo = resolve_repo(opt_str(params, "repoPath"), &state.default_repo);
    match method {
        "get_default_repo" => Ok(JsonValue::String(
            state.default_repo.to_string_lossy().into_owned(),
        )),
        "load_snapshot" => rpc_load_snapshot(&repo, &state.agent_dir),
        "load_revision_diff" => rpc_load_revision_diff(&repo, &state.agent_dir, params),
        "load_review_session"
        | "load_review_story_detail"
        | "load_review_file_diff"
        | "save_review_progress"
        | "ask_review_question" => dispatch_review_rpc(
            method,
            &RpcContext {
                repo: &repo,
                agent_dir: &state.agent_dir,
                params,
            },
        ),
        "draft_ael_spec" => to_json_value(
            crate::draft_and_save_ael(&repo, &state.agent_dir)
                .map_err(|e| RpcError::internal(e.to_string()))?,
        ),
        "run_ael_check" => rpc_run_ael_check(&repo, &state.agent_dir, params),
        "run_ael_lock" => to_json_value(
            crate::run_ael_lock(&repo, &state.agent_dir)
                .map_err(|e| RpcError::internal(e.to_string()))?,
        ),
        "get_ael_file_contract" => to_json_value(crate::get_ael_file_contract(
            &repo,
            req_str(params, "relPath")?,
        )),
        "load_projection_comparison" => rpc_load_projection_comparison(&repo, &state.agent_dir, params),
        "pin_boundary" => rpc_pin_boundary(&repo, &state.agent_dir, params),
        "read_source_file" => Ok(JsonValue::String(read_confined_source_file(
            &repo,
            req_str(params, "relPath")?,
        )?)),
        "read_asset_data_url" => rpc_read_asset_data_url(params, state),
        "trigger_capture" => to_json_value(
            trigger_capture_sync(&repo, &state.agent_dir)
                .map_err(|e| RpcError::internal(e.to_string()))?,
        ),
        other => Err(RpcError::bad_request(format!("unknown method `{other}`"))),
    }
}

fn rpc_load_snapshot(repo: &Path, agent_dir: &Path) -> Result<JsonValue, RpcError> {
    let snap = crate::scan_repo_with_options(
        repo,
        agent_dir,
        crate::ScanOptions {
            write_spec_if_missing: true,
            auto_init_ael: true,
            accept_spec_changes: false,
        },
    )
    .map_err(|err| RpcError::internal(err.to_string()))?;
    to_json_value(snap)
}

struct RpcContext<'a> {
    repo: &'a Path,
    agent_dir: &'a Path,
    params: &'a JsonValue,
}

struct SaveReviewProgressRpcParams {
    progress_key: String,
    scope_key: String,
    base_sha: String,
    head_sha: String,
    item_kind: String,
    item_id: String,
    reviewed: bool,
    note: Option<String>,
}

impl_json_struct!(SaveReviewProgressRpcParams {
    required progress_key: "progressKey",
    required scope_key: "scopeKey",
    required base_sha: "baseSha",
    required head_sha: "headSha",
    required item_kind: "itemKind",
    required item_id: "itemId",
    required reviewed: "reviewed",
    default note: "note" = None,
});

fn parse_review_scope_params(
    params: &JsonValue,
) -> Result<crate::review::ReviewScopeRequest, RpcError> {
    let kind = match opt_str(params, "scopeKind") {
        Some(raw) => Some(
            crate::review::ReviewScopeKind::from_str_opt(raw)
                .ok_or_else(|| RpcError::bad_request(format!("unknown review scopeKind `{raw}`")))?,
        ),
        None => None,
    };
    Ok(crate::review::ReviewScopeRequest {
        kind,
        base_rev: opt_str(params, "baseRev").map(str::to_string),
        head_rev: opt_str(params, "headRev").map(str::to_string),
    })
}

fn dispatch_review_rpc(method: &str, ctx: &RpcContext<'_>) -> Result<JsonValue, RpcError> {
    if method == "save_review_progress" {
        return rpc_save_review_progress(ctx);
    }
    let req = parse_review_scope_params(ctx.params)?;
    match method {
        "load_review_session" => to_json_value(
            crate::load_review_session(ctx.repo, ctx.agent_dir, req)
                .map_err(|err| RpcError::internal(err.to_string()))?,
        ),
        "load_review_story_detail" => to_json_value(
            crate::load_review_story_detail(
                ctx.repo,
                ctx.agent_dir,
                req,
                req_str(ctx.params, "storyId")?,
            )
            .map_err(|err| RpcError::bad_request(err.to_string()))?,
        ),
        "load_review_file_diff" => to_json_value(
            crate::load_review_file_diff(
                ctx.repo,
                ctx.agent_dir,
                req,
                req_str(ctx.params, "relPath")?,
            )
            .map_err(|err| RpcError::forbidden(err.to_string()))?,
        ),
        "ask_review_question" => to_json_value(
            crate::ask_review_question(
                ctx.repo,
                ctx.agent_dir,
                req,
                opt_str(ctx.params, "storyId"),
                opt_str(ctx.params, "filePath"),
                req_str(ctx.params, "question")?,
            )
            .map_err(|err| RpcError::internal(err.to_string()))?,
        ),
        other => Err(RpcError::bad_request(format!("unknown review method `{other}`"))),
    }
}

fn rpc_save_review_progress(ctx: &RpcContext<'_>) -> Result<JsonValue, RpcError> {
    let parsed = SaveReviewProgressRpcParams::from_json(ctx.params)
        .map_err(|err| RpcError::bad_request(err.to_string()))?;
    let item_kind = crate::review::ReviewProgressItemKind::from_str_opt(&parsed.item_kind)
        .ok_or_else(|| RpcError::bad_request(format!("unknown itemKind `{}`", parsed.item_kind)))?;
    let req = crate::review::SaveReviewProgressRequest {
        progress_key: parsed.progress_key,
        scope_key: parsed.scope_key,
        base_sha: parsed.base_sha,
        head_sha: parsed.head_sha,
        item_kind,
        item_id: parsed.item_id,
        reviewed: parsed.reviewed,
        note: parsed.note,
    };
    to_json_value(
        crate::save_review_progress(ctx.repo, ctx.agent_dir, req)
            .map_err(|err| RpcError::internal(err.to_string()))?,
    )
}

fn rpc_load_revision_diff(
    repo: &Path,
    agent_dir: &Path,
    params: &JsonValue,
) -> Result<JsonValue, RpcError> {
    let base_rev = req_str(params, "baseRev")?;
    let head_rev = req_str(params, "headRev")?;
    let diff = crate::diff_revisions(repo, agent_dir, base_rev, head_rev)
        .map_err(|err| RpcError::internal(err.to_string()))?;
    to_json_value(diff)
}

fn rpc_run_ael_check(
    repo: &Path,
    agent_dir: &Path,
    params: &JsonValue,
) -> Result<JsonValue, RpcError> {
    let accept = params
        .get("acceptSpecChanges")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    let snap = crate::run_ael_check(repo, agent_dir, accept)
        .map_err(|err| RpcError::internal(err.to_string()))?;
    to_json_value(snap)
}

fn rpc_load_projection_comparison(
    repo: &Path,
    agent_dir: &Path,
    params: &JsonValue,
) -> Result<JsonValue, RpcError> {
    let base_rev = req_str(params, "baseRev")?;
    let head_rev = req_str(params, "headRev")?;
    if let Some(raw_kind) = opt_str(params, "kind") {
        let parsed = ProjectionKind::from_str_opt(raw_kind)
            .ok_or_else(|| RpcError::bad_request(format!("unknown projection kind `{raw_kind}`")))?;
        let single = crate::compare_projection(repo, agent_dir, base_rev, head_rev, parsed)
            .map_err(|err| RpcError::internal(err.to_string()))?;
        return to_json_value(vec![single]);
    }
    let delta = crate::diff_revisions(repo, agent_dir, base_rev, head_rev)
        .map_err(|err| RpcError::internal(err.to_string()))?;
    to_json_value(delta.projections)
}

fn rpc_read_asset_data_url(params: &JsonValue, state: &ServerState) -> Result<JsonValue, RpcError> {
    let asset_path = req_str(params, "assetPath")?;
    let _ = resolve_confined_asset(asset_path, state)?;
    Ok(JsonValue::String(format!(
        "/api/asset?path={}",
        percent_encode(asset_path)
    )))
}

fn rpc_pin_boundary(
    repo: &Path,
    agent_dir: &Path,
    params: &JsonValue,
) -> Result<JsonValue, RpcError> {
    let source_id = req_str(params, "sourceId")?;
    let target_id = req_str(params, "targetId")?;
    let forbid = params
        .get("forbid")
        .and_then(JsonValue::as_bool)
        .ok_or_else(|| RpcError::bad_request("missing boolean `forbid`"))?;
    let snap = crate::pin_boundary_rule(repo, agent_dir, source_id, target_id, forbid)
        .map_err(|err| RpcError::internal(err.to_string()))?;
    to_json_value(snap)
}

fn read_confined_source_file(repo: &Path, rel_path: &str) -> Result<String, RpcError> {
    if rel_path.contains('\0') {
        return Err(RpcError::forbidden("invalid path"));
    }
    let canon_repo = std::fs::canonicalize(repo)
        .map_err(|err| RpcError::internal(format!("repo root invalid: {err}")))?;
    let target = repo.join(rel_path);
    let canonical = std::fs::canonicalize(&target).map_err(|err| {
        if rel_path.contains("..") {
            RpcError::forbidden("path traversal denied")
        } else {
            RpcError::bad_request(format!("{}: {err}", target.display()))
        }
    })?;
    if !canonical.starts_with(&canon_repo) {
        return Err(RpcError::forbidden("path outside repository root"));
    }
    std::fs::read_to_string(&canonical)
        .map_err(|err| RpcError::internal(format!("{}: {err}", canonical.display())))
}

fn resolve_confined_asset(
    raw_path: &str,
    state: &ServerState,
) -> Result<(PathBuf, &'static str), RpcError> {
    if raw_path.contains('\0') {
        return Err(RpcError::forbidden("invalid asset path"));
    }
    let path = PathBuf::from(raw_path);
    let mime =
        image_mime_for_path(&path).ok_or_else(|| RpcError::forbidden("asset path must be an image"))?;
    let canonical = std::fs::canonicalize(&path)
        .map_err(|err| RpcError::forbidden(format!("asset inaccessible: {err}")))?;

    let overlays_root = state.agent_dir.join("knowledge").join("overlays");
    let under_overlays =
        std::fs::canonicalize(&overlays_root).is_ok_and(|root| canonical.starts_with(&root));
    let under_repo =
        std::fs::canonicalize(&state.default_repo).is_ok_and(|root| canonical.starts_with(&root));

    if !under_overlays && !under_repo {
        return Err(RpcError::forbidden("asset outside allowed roots"));
    }
    Ok((canonical, mime))
}

fn trigger_capture_sync(repo: &Path, agent_dir: &Path) -> Result<Vec<OverlayEntry>, Error> {
    let candidate_in_repo = repo.join("apps/workbench/capture/flashwright-capture.mjs");
    let bundled_script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../apps/workbench/capture/flashwright-capture.mjs");
    let script_opt = if candidate_in_repo.exists() {
        Some(candidate_in_repo)
    } else if bundled_script.exists() {
        Some(bundled_script)
    } else {
        None
    };
    crate::capture_overlays(repo, agent_dir, script_opt.as_deref())
}

fn handle_asset(req: &HttpRequest, state: &ServerState, stream: &mut TcpStream) {
    let Some(encoded_path) = query_param(&req.query, "path") else {
        let _ = write_json(
            stream,
            400,
            "Bad Request",
            &error_json("missing path parameter"),
        );
        return;
    };
    let decoded = percent_decode(encoded_path);
    let (canonical, mime) = match resolve_confined_asset(&decoded, state) {
        Ok(res) => res,
        Err(err) => {
            let _ = write_json(stream, err.status, err.reason, &error_json(err.message));
            return;
        }
    };
    match std::fs::read(&canonical) {
        Ok(bytes) => {
            let _ = write_response(
                stream,
                200,
                "OK",
                mime,
                &[("Cache-Control", "max-age=60")],
                &bytes,
            );
        }
        Err(err) => {
            let _ = write_json(stream, 404, "Not Found", &error_json(err.to_string()));
        }
    }
}

fn emit_watch_patch(repo: &Path, agent_dir: &Path, generation: u64, stream: &mut TcpStream) -> bool {
    let Ok(snapshot) = crate::scan_repo(repo, agent_dir, false) else {
        return true;
    };
    let patch = GraphPatch {
        changed_paths: vec![format!("watch-gen-{generation}")],
        snapshot,
    };
    let serialized = to_json_string(&patch);
    let frame = format!("data: {serialized}\n\n");
    stream.write_all(frame.as_bytes()).is_ok() && stream.flush().is_ok()
}

fn handle_watch(req: &HttpRequest, state: &ServerState, stream: &mut TcpStream) {
    let repo_param = query_param(&req.query, "repo").map(percent_decode);
    let repo = resolve_repo(repo_param.as_deref(), &state.default_repo);
    let generation = state.watch_generation.fetch_add(1, Ordering::Relaxed) + 1;

    let _ = stream.set_read_timeout(None);
    let _ = stream.set_write_timeout(Some(SOCKET_TIMEOUT));

    let preamble = concat!(
        "HTTP/1.1 200 OK\r\n",
        "Content-Type: text/event-stream\r\n",
        "Cache-Control: no-cache\r\n",
        "Connection: close\r\n\r\n",
        ": connected\n\n",
    );
    if stream.write_all(preamble.as_bytes()).is_err() || stream.flush().is_err() {
        return;
    }

    let mut last_fp = crate::workspace_fingerprint(&repo);
    let mut last_poll = Instant::now();
    let mut last_keepalive = Instant::now();

    while !state.shutdown.load(Ordering::Acquire) {
        thread::sleep(WATCH_STEP);
        if state.shutdown.load(Ordering::Acquire) {
            break;
        }
        if last_poll.elapsed() >= WATCH_POLL_INTERVAL {
            last_poll = Instant::now();
            let keep_watching = poll_watch_update(
                &repo,
                &state.agent_dir,
                generation,
                &mut last_fp,
                &mut last_keepalive,
                stream,
            );
            if !keep_watching {
                break;
            }
        }
        if last_keepalive.elapsed() >= WATCH_KEEPALIVE_INTERVAL {
            last_keepalive = Instant::now();
            if stream.write_all(b": keepalive\n\n").is_err() || stream.flush().is_err() {
                break;
            }
        }
    }
}

fn poll_watch_update(
    repo: &Path,
    agent_dir: &Path,
    generation: u64,
    last_fp: &mut String,
    last_keepalive: &mut Instant,
    stream: &mut TcpStream,
) -> bool {
    let next_fp = crate::workspace_fingerprint(repo);
    if next_fp == *last_fp {
        return true;
    }
    *last_fp = next_fp;
    if !emit_watch_patch(repo, agent_dir, generation, stream) {
        return false;
    }
    *last_keepalive = Instant::now();
    true
}

fn resolve_static_target(decoded: &str, canon_dist: &Path) -> Result<Option<PathBuf>, RpcError> {
    let rel = if decoded == "/" || decoded.is_empty() {
        "index.html"
    } else {
        decoded.trim_start_matches('/')
    };
    let candidate = canon_dist.join(rel);
    if let Ok(canonical) = std::fs::canonicalize(&candidate) {
        if !canonical.starts_with(canon_dist) {
            return Err(RpcError::forbidden("path outside dist"));
        }
        if canonical.is_file() {
            return Ok(Some(canonical));
        }
    }
    if decoded.starts_with("/api/") || Path::new(rel).extension().is_some() {
        return Ok(None);
    }
    let fallback = canon_dist.join("index.html");
    let Ok(canonical) = std::fs::canonicalize(&fallback) else {
        return Ok(None);
    };
    if canonical.starts_with(canon_dist) && canonical.is_file() {
        return Ok(Some(canonical));
    }
    Ok(None)
}

fn handle_static(req: &HttpRequest, state: &ServerState, stream: &mut TcpStream) {
    let decoded = percent_decode(&req.path);
    if req.path.contains("..")
        || req.path.contains('\0')
        || decoded.contains("..")
        || decoded.contains('\0')
    {
        let _ = write_json(stream, 403, "Forbidden", &error_json("invalid path"));
        return;
    }
    let Ok(canon_dist) = std::fs::canonicalize(&state.dist_dir) else {
        let _ = write_json(
            stream,
            500,
            "Internal Server Error",
            &error_json("dist directory unavailable"),
        );
        return;
    };
    match resolve_static_target(&decoded, &canon_dist) {
        Ok(Some(path)) => serve_static_file(&path, stream),
        Ok(None) => {
            let _ = write_json(stream, 404, "Not Found", &error_json("not found"));
        }
        Err(err) => {
            let _ = write_json(stream, err.status, err.reason, &error_json(err.message));
        }
    }
}

fn serve_static_file(path: &Path, stream: &mut TcpStream) {
    match std::fs::read(path) {
        Ok(bytes) => {
            let mime = static_mime_for_path(path);
            let _ = write_response(stream, 200, "OK", mime, &[], &bytes);
        }
        Err(_) => {
            let _ = write_json(stream, 404, "Not Found", &error_json("not found"));
        }
    }
}

fn error_json(message: impl Into<String>) -> JsonValue {
    let msg = message.into();
    json_object!("error" => msg)
}

fn write_json(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    value: &JsonValue,
) -> std::io::Result<()> {
    let body = to_json_string(value);
    write_response(stream, status, reason, "application/json", &[], body.as_bytes())
}

fn write_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> std::io::Result<()> {
    let mut head = format!(
        concat!(
            "HTTP/1.1 {status} {reason}\r\n",
            "Content-Type: {content_type}\r\n",
            "Content-Length: {len}\r\n",
            "Connection: close\r\n",
        ),
        status = status,
        reason = reason,
        content_type = content_type,
        len = body.len(),
    );
    for (k, v) in extra_headers {
        head.push_str(k);
        head.push_str(": ");
        head.push_str(v);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn resolve_repo(repo_path: Option<&str>, fallback: &Path) -> PathBuf {
    repo_path
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
        .map_or_else(|| fallback.to_path_buf(), PathBuf::from)
}

fn opt_str<'a>(params: &'a JsonValue, key: &str) -> Option<&'a str> {
    params
        .get(key)
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
}

fn req_str<'a>(params: &'a JsonValue, key: &str) -> Result<&'a str, RpcError> {
    params
        .get(key)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| RpcError::bad_request(format!("missing string `{key}`")))
}

fn to_json_value<T: JsonEncode>(val: T) -> Result<JsonValue, RpcError> {
    Ok(val.to_json())
}

fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(v);
        }
    }
    None
}

fn image_mime_for_path(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "svg" => Some("image/svg+xml"),
        _ => None,
    }
}

fn static_mime_for_path(path: &Path) -> &'static str {
    let ext = path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("json") => "application/json",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(hex_digit(byte >> 4));
            out.push(hex_digit(byte & 0x0f));
        }
    }
    out
}

fn hex_digit(nibble: u8) -> char {
    match nibble {
        0..=9 => char::from(b'0' + nibble),
        _ => char::from(b'A' + (nibble - 10)),
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'%'
            && idx + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[idx + 1..idx + 3])
            && let Ok(val) = u8::from_str_radix(hex_str, 16)
        {
            out.push(val);
            idx += 3;
            continue;
        }
        out.push(bytes[idx]);
        idx += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
