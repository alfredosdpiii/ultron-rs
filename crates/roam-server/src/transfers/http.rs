//! HTTP route adapters for scoped machine file browsing, previews, downloads, streamed uploads,
//! and live directory watch events.

use super::upload::{ConflictPolicy, UploadManager, UploadStartRequest};
use super::watch::{DirectoryWatchHub, DirectoryWatchNotice};
use crate::http::{AdmittedHttpRequest, BASE_PREFIX, HttpRouter, OLD_BASE_PREFIX, RoamHttpResponse, RouteHandler};
use crate::machine::file_stream::{
    DEFAULT_PREVIEW_BYTES, DEFAULT_STREAM_CHUNK_BYTES, DEFAULT_WINDOW_LIMIT, FileStreamContext, FileStreamError,
    FileStreamScope, ListWindowQuery, UNTRUSTED_PREVIEW_CSP, WorkGrantChecker, WorkGrantRegistry, list_window,
    lookup_mentions, read_preview, read_range_chunked,
};
use crate::machine::protocol::MachineLeaseId;
use roam_core::access::Audience;
use roam_core::machine::ProtectedPaths;
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub const FILES_LIST_PATH: &str = "/_pi-roam/files/list";
pub const FILES_MENTIONS_PATH: &str = "/_pi-roam/files/mentions";
pub const FILES_PREVIEW_PATH: &str = "/_pi-roam/files/preview";
pub const FILES_DOWNLOAD_PATH: &str = "/_pi-roam/files/download";
pub const FILES_RAW_PATH: &str = "/_pi-roam/files/raw";
pub const FILES_EVENTS_PATH: &str = "/_pi-roam/files/events";
pub const FILES_UPLOAD_START_PATH: &str = "/_pi-roam/files/uploads/start";
pub const FILES_UPLOAD_CHUNK_PATH: &str = "/_pi-roam/files/uploads/chunk";
pub const FILES_UPLOAD_FINISH_PATH: &str = "/_pi-roam/files/uploads/finish";
pub const FILES_UPLOAD_CANCEL_PATH: &str = "/_pi-roam/files/uploads/cancel";
pub const FILES_GRANT_ISSUE_PATH: &str = "/_pi-roam/files/grants/issue";
pub const FILES_GRANT_REVOKE_PATH: &str = "/_pi-roam/files/grants/revoke";

pub const HEADER_MACHINE_ID: &str = "x-roam-machine-id";
pub const HEADER_SIGN_IN: &str = "x-roam-sign-in";
pub const HEADER_WORK_LEASE: &str = "x-roam-work-lease";

#[derive(Clone)]
pub struct TransferService {
    root_dir: PathBuf,
    protected: ProtectedPaths,
    machine_id: String,
    grants: WorkGrantRegistry,
    uploads: UploadManager,
    watch: DirectoryWatchHub,
    lease_seq: Arc<AtomicU64>,
}

impl TransferService {
    pub fn new(root_dir: PathBuf, protected: ProtectedPaths, machine_id: impl Into<String>) -> Self {
        Self {
            root_dir,
            protected,
            machine_id: machine_id.into(),
            grants: WorkGrantRegistry::new(),
            uploads: UploadManager::new(),
            watch: DirectoryWatchHub::new(),
            lease_seq: Arc::new(AtomicU64::new(1)),
        }
    }

    pub fn from_server_dirs(data_dir: &Path, state_dir: &Path) -> Self {
        let files_root = std::env::var_os("ROAM_FILES_ROOT")
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .unwrap_or_else(|| {
                data_dir
                    .parent()
                    .map_or_else(|| data_dir.to_path_buf(), Path::to_path_buf)
            });
        let machine_id = std::env::var("ROAM_MACHINE_ID").unwrap_or_else(|_| "this-device".to_owned());
        let protected = ProtectedPaths::new(data_dir.to_path_buf(), state_dir.to_path_buf());
        Self::new(files_root, protected, machine_id)
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub fn protected(&self) -> &ProtectedPaths {
        &self.protected
    }

    pub fn machine_id(&self) -> &str {
        &self.machine_id
    }

    pub fn grants(&self) -> &WorkGrantRegistry {
        &self.grants
    }

    pub fn uploads(&self) -> &UploadManager {
        &self.uploads
    }

    pub fn watch(&self) -> &DirectoryWatchHub {
        &self.watch
    }

    pub fn context<'a>(&'a self, scope: &'a FileStreamScope) -> FileStreamContext<'a> {
        FileStreamContext {
            root: &self.root_dir,
            protected: &self.protected,
            checker: &self.grants,
            scope,
        }
    }

    pub fn revoke_lease(&self, lease_id: &MachineLeaseId) -> (bool, usize) {
        let revoked = self.grants.revoke_lease(lease_id);
        let aborted = self.uploads.abort_for_lease(lease_id);
        (revoked, aborted)
    }

    pub fn next_lease_id(&self) -> MachineLeaseId {
        let seq = self.lease_seq.fetch_add(1, Ordering::SeqCst);
        let mut bytes = [0u8; 8];
        if getrandom::fill(&mut bytes).is_err() {
            bytes = seq.to_le_bytes();
        }
        MachineLeaseId(format!("wl-{seq}-{}", super::upload::format_sha256_hex(&bytes)))
    }
}

pub fn register_transfer_routes(router: &HttpRouter, service: Arc<TransferService>) {
    let mut routes: BTreeMap<String, RouteHandler> = BTreeMap::new();
    let s = Arc::clone(&service);
    routes.insert(
        format!("GET {FILES_LIST_PATH}"),
        Arc::new(move |req| handle_list(&s, req)),
    );
    let s = Arc::clone(&service);
    routes.insert(
        format!("GET {FILES_MENTIONS_PATH}"),
        Arc::new(move |req| handle_mentions(&s, req)),
    );
    let s = Arc::clone(&service);
    routes.insert(
        format!("GET {FILES_PREVIEW_PATH}"),
        Arc::new(move |req| handle_preview(&s, req)),
    );
    let s = Arc::clone(&service);
    routes.insert(
        format!("GET {FILES_DOWNLOAD_PATH}"),
        Arc::new(move |req| handle_download(&s, req, true)),
    );
    let s = Arc::clone(&service);
    routes.insert(
        format!("GET {FILES_RAW_PATH}"),
        Arc::new(move |req| handle_download(&s, req, false)),
    );
    let s = Arc::clone(&service);
    routes.insert(
        format!("POST {FILES_UPLOAD_START_PATH}"),
        Arc::new(move |req| handle_upload_start(&s, req)),
    );
    let s = Arc::clone(&service);
    routes.insert(
        format!("POST {FILES_UPLOAD_CHUNK_PATH}"),
        Arc::new(move |req| handle_upload_chunk(&s, req)),
    );
    let s = Arc::clone(&service);
    routes.insert(
        format!("POST {FILES_UPLOAD_FINISH_PATH}"),
        Arc::new(move |req| handle_upload_finish(&s, req)),
    );
    let s = Arc::clone(&service);
    routes.insert(
        format!("POST {FILES_UPLOAD_CANCEL_PATH}"),
        Arc::new(move |req| handle_upload_cancel(&s, req)),
    );
    let s = Arc::clone(&service);
    routes.insert(
        format!("POST {FILES_GRANT_ISSUE_PATH}"),
        Arc::new(move |req| handle_grant_issue(&s, req)),
    );
    let s = Arc::clone(&service);
    routes.insert(
        format!("POST {FILES_GRANT_REVOKE_PATH}"),
        Arc::new(move |req| handle_grant_revoke(&s, req)),
    );
    // Built-in routes never conflict on fresh router initialization.
    drop(router.register_base_routes("pi.files", routes));

    let s = Arc::clone(&service);
    let events_handler: crate::http::router::AsyncRouteHandler = Arc::new(move |req: AdmittedHttpRequest| {
        let svc = Arc::clone(&s);
        Box::pin(async move { handle_events(&svc, &req).await })
    });
    drop(router.register_async_route("pi.files", "GET", FILES_EVENTS_PATH, Arc::clone(&events_handler)));
    if let Some(suffix) = FILES_EVENTS_PATH.strip_prefix(BASE_PREFIX) {
        let legacy = format!("{OLD_BASE_PREFIX}{suffix}");
        drop(router.register_async_route("pi.files", "GET", &legacy, events_handler));
    }
}

fn handle_list(service: &TransferService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let params = parse_query(req.query.as_deref());
    let scope = match extract_scope(req, &params) {
        Ok(s) => s,
        Err(err) => return error_response(&err),
    };
    let dir = params.get("dir").map_or("", String::as_str);
    let offset = parse_usize(&params, "offset", 0);
    let limit = parse_usize(&params, "limit", DEFAULT_WINDOW_LIMIT);
    let filter = params.get("filter").map(String::as_str);
    let include_hidden = params
        .get("hidden")
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let ctx = service.context(&scope);
    let query = ListWindowQuery {
        rel_dir: dir,
        offset,
        limit,
        filter,
        include_hidden,
    };
    match list_window(&ctx, &query) {
        Ok(window) => json_ok(&window),
        Err(err) => error_response(&err),
    }
}

fn handle_mentions(service: &TransferService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let params = parse_query(req.query.as_deref());
    let scope = match extract_scope(req, &params) {
        Ok(s) => s,
        Err(err) => return error_response(&err),
    };
    let q = params.get("q").map_or("", String::as_str);
    let limit = parse_usize(&params, "limit", 25);
    let ctx = service.context(&scope);
    match lookup_mentions(&ctx, q, limit) {
        Ok(items) => RoamHttpResponse::ok_json(&json!({
            "machineId": scope.machine_id,
            "items": items,
        })),
        Err(err) => error_response(&err),
    }
}

fn handle_preview(service: &TransferService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let params = parse_query(req.query.as_deref());
    let scope = match extract_scope(req, &params) {
        Ok(s) => s,
        Err(err) => return error_response(&err),
    };
    let path = params.get("path").map_or("", String::as_str);
    let offset = parse_u64(&params, "offset", 0);
    let limit = parse_usize(&params, "limit", DEFAULT_PREVIEW_BYTES);
    let ctx = service.context(&scope);
    match read_preview(&ctx, path, offset, Some(limit)) {
        Ok(preview) => json_ok(&preview)
            .with_header("Content-Security-Policy", UNTRUSTED_PREVIEW_CSP)
            .with_header("X-Content-Type-Options", "nosniff"),
        Err(err) => error_response(&err),
    }
}

fn handle_download(service: &TransferService, req: &AdmittedHttpRequest, as_attachment: bool) -> RoamHttpResponse {
    let params = parse_query(req.query.as_deref());
    let scope = match extract_scope(req, &params) {
        Ok(s) => s,
        Err(err) => return error_response(&err),
    };
    let path = params.get("path").map_or("", String::as_str);
    let range_hdr = first_header(req, "range");
    let ctx = service.context(&scope);
    let mut body = Vec::new();
    let summary = match read_range_chunked(&ctx, path, range_hdr, DEFAULT_STREAM_CHUNK_BYTES, |chunk| {
        body.extend_from_slice(chunk);
        Ok(())
    }) {
        Ok(summary) => summary,
        Err(err) => return error_response(&err),
    };
    let status = if summary.range.is_some() { 206 } else { 200 };
    let mut resp = RoamHttpResponse::new(status, body)
        .with_header("Content-Type", summary.mime)
        .with_header("Accept-Ranges", "bytes")
        .with_header("Cache-Control", "no-store")
        .with_header("Content-Security-Policy", UNTRUSTED_PREVIEW_CSP)
        .with_header("X-Content-Type-Options", "nosniff");
    if as_attachment {
        let safe_name = sanitize_header_filename(&summary.file_name);
        resp = resp.with_header("Content-Disposition", format!("attachment; filename=\"{safe_name}\""));
    }
    if let Some(range) = summary.range {
        resp = resp.with_header("Content-Range", range.content_range_header(summary.total_bytes));
    }
    resp
}

fn handle_upload_start(service: &TransferService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let params = parse_query(req.query.as_deref());
    let scope = match extract_scope(req, &params) {
        Ok(s) => s,
        Err(err) => return error_response(&err),
    };
    let start_req: UploadStartRequest = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(err) => {
            return error_response(&FileStreamError::BadRequest {
                message: format!("invalid upload start JSON: {err}"),
            });
        }
    };
    let ctx = service.context(&scope);
    match service.uploads.start(&ctx, &start_req) {
        Ok(progress) => json_status(201, &progress),
        Err(err) => error_response(&err),
    }
}

fn handle_upload_chunk(service: &TransferService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let params = parse_query(req.query.as_deref());
    let scope = match extract_scope(req, &params) {
        Ok(s) => s,
        Err(err) => return error_response(&err),
    };
    let Some(upload_id) = params.get("uploadId").filter(|s| !s.is_empty()) else {
        return error_response(&FileStreamError::BadRequest {
            message: "missing uploadId".to_owned(),
        });
    };
    let offset = parse_u64(&params, "offset", 0);
    let ctx = service.context(&scope);
    match service.uploads.append_chunk(&ctx, upload_id, offset, &req.body) {
        Ok(progress) => json_ok(&progress),
        Err(err) => error_response(&err),
    }
}

fn handle_upload_finish(service: &TransferService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let params = parse_query(req.query.as_deref());
    let scope = match extract_scope(req, &params) {
        Ok(s) => s,
        Err(err) => return error_response(&err),
    };
    let Some(upload_id) = params.get("uploadId").filter(|s| !s.is_empty()) else {
        return error_response(&FileStreamError::BadRequest {
            message: "missing uploadId".to_owned(),
        });
    };
    let ctx = service.context(&scope);
    match service.uploads.finish(&ctx, upload_id) {
        Ok(result) => {
            service.watch.publish(DirectoryWatchNotice {
                machine_id: result.machine_id.clone(),
                dir: result.dir.clone(),
                path: result.path.clone(),
                name: result.name.clone(),
                kind: "upload_finalized".to_owned(),
                size: result.size,
                sha256: Some(result.sha256.clone()),
            });
            json_ok(&result)
        }
        Err(err) => error_response(&err),
    }
}

fn handle_upload_cancel(service: &TransferService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let params = parse_query(req.query.as_deref());
    let scope = match extract_scope(req, &params) {
        Ok(s) => s,
        Err(err) => return error_response(&err),
    };
    let Some(upload_id) = params.get("uploadId").filter(|s| !s.is_empty()) else {
        return error_response(&FileStreamError::BadRequest {
            message: "missing uploadId".to_owned(),
        });
    };
    let ctx = service.context(&scope);
    match service.uploads.cancel(&ctx, upload_id) {
        Ok(cancelled) => RoamHttpResponse::ok_json(&json!({ "cancelled": cancelled, "uploadId": upload_id })),
        Err(err) => error_response(&err),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GrantIssueBody {
    #[serde(default)]
    sign_in_id: Option<String>,
    #[serde(default)]
    work_lease_id: Option<String>,
    #[serde(default)]
    audience: Option<String>,
    #[serde(default)]
    ticks: Option<Vec<String>>,
}

fn handle_grant_issue(service: &TransferService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    if !(req.peer.ip().is_loopback() && req.local.ip().is_loopback()) {
        return error_response(&FileStreamError::Forbidden {
            message: "grant issue requires loopback authority".to_owned(),
        });
    }
    let body: GrantIssueBody = if req.body.is_empty() {
        GrantIssueBody {
            sign_in_id: None,
            work_lease_id: None,
            audience: None,
            ticks: None,
        }
    } else {
        match serde_json::from_slice(&req.body) {
            Ok(v) => v,
            Err(err) => {
                return error_response(&FileStreamError::BadRequest {
                    message: format!("invalid grant request: {err}"),
                });
            }
        }
    };
    let sign_in_id = body.sign_in_id.unwrap_or_else(|| "local-owner".to_owned());
    let lease_id = body
        .work_lease_id
        .map_or_else(|| service.next_lease_id(), MachineLeaseId);
    let audience = match body.audience.as_deref() {
        Some("agent" | "agents") => Audience::Agents,
        _ => Audience::People,
    };
    let ticks = body.ticks.unwrap_or_else(|| match audience {
        Audience::Agents => vec!["work".to_owned()],
        Audience::People => vec!["use".to_owned()],
    });
    if let Err(err) = service.grants.issue(
        service.machine_id.clone(),
        sign_in_id.clone(),
        lease_id.clone(),
        audience,
        ticks,
    ) {
        return error_response(&err);
    }
    RoamHttpResponse::ok_json(&json!({
        "machineId": service.machine_id,
        "signInId": sign_in_id,
        "workLeaseId": lease_id.0,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GrantRevokeBody {
    work_lease_id: String,
}

fn handle_grant_revoke(service: &TransferService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let body: GrantRevokeBody = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(err) => {
            return error_response(&FileStreamError::BadRequest {
                message: format!("invalid revoke request: {err}"),
            });
        }
    };
    let (revoked, aborted) = service.revoke_lease(&MachineLeaseId(body.work_lease_id));
    RoamHttpResponse::ok_json(&json!({
        "revoked": revoked,
        "abortedUploads": aborted,
    }))
}

async fn wait_for_watch_events(
    watch: &DirectoryWatchHub,
    since: u64,
    dir_filter: Option<&str>,
    wait_ms: u64,
) -> Vec<super::watch::DirectoryWatchEvent> {
    let mut rx = watch.subscribe();
    let normalized = dir_filter.map(|d| d.trim().trim_matches('/').to_owned());
    let deadline = tokio::time::Instant::now() + Duration::from_millis(wait_ms);
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Ok(ev)) if ev.seq > since && normalized.as_deref().is_none_or(|d| ev.dir == d) => {
                return vec![ev];
            }
            Ok(Ok(_)) => {}
            Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {
                return watch.events_since(since, dir_filter);
            }
            Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) | Err(_) => break,
        }
    }
    Vec::new()
}

async fn handle_events(service: &TransferService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let params = parse_query(req.query.as_deref());
    let scope = match extract_scope(req, &params) {
        Ok(s) => s,
        Err(err) => return error_response(&err),
    };
    if let Err(err) = service.grants.check_read(&scope) {
        return error_response(&err);
    }
    let since = parse_u64(&params, "since", 0);
    let dir_filter = params.get("dir").map(String::as_str);
    let wait_ms = parse_u64(&params, "waitMs", 0).min(5000);
    let immediate = service.watch.events_since(since, dir_filter);
    let events = if !immediate.is_empty() || wait_ms == 0 {
        immediate
    } else {
        wait_for_watch_events(&service.watch, since, dir_filter, wait_ms).await
    };
    if let Err(err) = service.grants.check_read(&scope) {
        return error_response(&err);
    }
    RoamHttpResponse::ok_json(&json!({
        "machineId": scope.machine_id,
        "latestSeq": service.watch.latest_seq(),
        "events": events,
    }))
}

fn extract_scope(
    req: &AdmittedHttpRequest,
    params: &BTreeMap<String, String>,
) -> Result<FileStreamScope, FileStreamError> {
    let machine_id = first_header(req, HEADER_MACHINE_ID)
        .map(str::to_owned)
        .or_else(|| params.get("machineId").cloned())
        .filter(|s| !s.is_empty());
    let sign_in_id = first_header(req, HEADER_SIGN_IN)
        .map(str::to_owned)
        .or_else(|| params.get("signInId").cloned())
        .filter(|s| !s.is_empty());
    let work_lease_id = first_header(req, HEADER_WORK_LEASE)
        .map(str::to_owned)
        .or_else(|| params.get("workLeaseId").cloned())
        .filter(|s| !s.is_empty());
    match (machine_id, sign_in_id, work_lease_id) {
        (Some(machine_id), Some(sign_in_id), Some(work_lease_id)) => Ok(FileStreamScope {
            machine_id,
            sign_in_id,
            work_lease_id: MachineLeaseId(work_lease_id),
        }),
        _ => Err(FileStreamError::Forbidden {
            message: "missing machine_id, sign_in_id, or work_lease_id scope".to_owned(),
        }),
    }
}

fn first_header<'a>(req: &'a AdmittedHttpRequest, lower_name: &str) -> Option<&'a str> {
    req.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(lower_name))
        .map(|(_, v)| v.as_str())
}

fn parse_query(raw: Option<&str>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(q) = raw else {
        return out;
    };
    for pair in q.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        out.insert(percent_decode(k), percent_decode(v));
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_usize(params: &BTreeMap<String, String>, key: &str, default: usize) -> usize {
    params.get(key).and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn parse_u64(params: &BTreeMap<String, String>, key: &str, default: u64) -> u64 {
    params.get(key).and_then(|v| v.parse().ok()).unwrap_or(default)
}

pub(crate) fn sanitize_header_filename(name: &str) -> String {
    name.chars()
        .filter(|&c| c >= ' ' && c != '"' && c != '\\' && c != '\r' && c != '\n')
        .collect()
}

fn json_ok<T: serde::Serialize>(value: &T) -> RoamHttpResponse {
    json_status(200, value)
}

fn json_status<T: serde::Serialize>(status: u16, value: &T) -> RoamHttpResponse {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"null".to_vec());
    RoamHttpResponse::new(status, body)
        .with_header("Content-Type", "application/json; charset=utf-8")
        .with_header("Cache-Control", "no-store")
        .with_header("X-Content-Type-Options", "nosniff")
}

fn error_response(err: &FileStreamError) -> RoamHttpResponse {
    let status = err.http_status();
    let body = serde_json::to_vec(&json!({
        "error": err,
        "message": err.to_string(),
    }))
    .unwrap_or_else(|_| b"{\"message\":\"error\"}".to_vec());
    let mut resp = RoamHttpResponse::new(status, body)
        .with_header("Content-Type", "application/json; charset=utf-8")
        .with_header("Cache-Control", "no-store")
        .with_header("Content-Security-Policy", UNTRUSTED_PREVIEW_CSP)
        .with_header("X-Content-Type-Options", "nosniff");
    if let FileStreamError::RangeNotSatisfiable { total_bytes } = err {
        resp = resp.with_header("Content-Range", format!("bytes */{total_bytes}"));
    }
    resp
}

pub fn default_conflict_policy() -> ConflictPolicy {
    ConflictPolicy::Fail
}
