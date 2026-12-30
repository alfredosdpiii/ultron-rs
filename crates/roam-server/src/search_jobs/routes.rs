use super::service::{
    ContextReadRequest, ContextSearchRequest, GlobalSearchRequest, SearchJobsService, SearchServiceError,
};
use crate::http::{AdmittedHttpRequest, HttpRouter, RoamHttpResponse, RouteHandler};
use crate::identity::http::authenticate_http_request;
use crate::identity::{AuthSession, wall_now_ms};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;

pub const SEARCH_QUERY_PATH: &str = "/_pi-roam/search/query";
pub const SEARCH_STATUS_PATH: &str = "/_pi-roam/search/status";
pub const SEARCH_REPAIR_PATH: &str = "/_pi-roam/search/repair";
pub const SEARCH_REBUILD_PATH: &str = "/_pi-roam/search/rebuild";
pub const CONTEXT_SEARCH_PATH: &str = "/_pi-roam/context/search";
pub const CONTEXT_READ_PATH: &str = "/_pi-roam/context/read";

type EndpointFn =
    fn(&SearchJobsService, AuthSession, &AdmittedHttpRequest) -> Result<RoamHttpResponse, SearchServiceError>;

const SEARCH_ROUTES: &[(&str, &str, EndpointFn)] = &[
    ("GET", SEARCH_QUERY_PATH, ep_search_query_get),
    ("POST", SEARCH_QUERY_PATH, ep_search_query_post),
    ("GET", SEARCH_STATUS_PATH, ep_search_status),
    ("POST", SEARCH_REPAIR_PATH, ep_search_repair),
    ("POST", SEARCH_REBUILD_PATH, ep_search_rebuild),
];

const CONTEXT_ROUTES: &[(&str, &str, EndpointFn)] = &[
    ("POST", CONTEXT_SEARCH_PATH, ep_context_search),
    ("POST", CONTEXT_READ_PATH, ep_context_read),
];

/// Registers authenticated `/_pi-roam/search/*` and `/_pi-roam/context/*` routes, automatically
/// mirrored under `/_p4/search/*` and `/_p4/context/*` via `HttpRouter::register_base_routes`.
pub fn register_search_context_routes(router: &HttpRouter, service: Arc<SearchJobsService>) {
    mount_table(router, "pi.search", SEARCH_ROUTES, &service);
    mount_table(router, "pi.context", CONTEXT_ROUTES, &service);
}

fn mount_table(
    router: &HttpRouter,
    plugin_id: &str,
    table: &[(&str, &str, EndpointFn)],
    service: &Arc<SearchJobsService>,
) {
    let mut routes: BTreeMap<String, RouteHandler> = BTreeMap::new();
    for &(method, path, handler_fn) in table {
        let svc = Arc::clone(service);
        routes.insert(
            format!("{method} {path}"),
            Arc::new(move |req| {
                let auth = match authenticate_http_request(svc.sessions().identity(), req, wall_now_ms()) {
                    Ok(a) => a,
                    Err(err) => return err_json(401, "unauthorized", &err.to_string()),
                };
                match handler_fn(&svc, auth, req) {
                    Ok(resp) => resp,
                    Err(err) => map_service_err(&err),
                }
            }),
        );
    }
    drop(router.register_base_routes(plugin_id, routes));
}

fn ep_search_query_get(
    service: &SearchJobsService,
    auth: AuthSession,
    req: &AdmittedHttpRequest,
) -> Result<RoamHttpResponse, SearchServiceError> {
    let params = parse_query(req.query.as_deref());
    let query = params
        .get("q")
        .or_else(|| params.get("query"))
        .cloned()
        .unwrap_or_default();
    let parsed = GlobalSearchRequest {
        query,
        session_id: params.get("sessionId").cloned().filter(|s| !s.is_empty()),
        branch_id: params.get("branchId").cloned().filter(|s| !s.is_empty()),
        include_orphaned_branches: params
            .get("includeOrphanedBranches")
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true")),
        before_seq: params.get("beforeSeq").and_then(|v| v.parse::<u64>().ok()),
        limit: params.get("limit").and_then(|v| v.parse::<usize>().ok()),
        cursor: params.get("cursor").cloned().filter(|s| !s.is_empty()),
    };
    let page = service.global_search(&auth, &parsed)?;
    Ok(ok_json(&page))
}

fn ep_search_query_post(
    service: &SearchJobsService,
    auth: AuthSession,
    req: &AdmittedHttpRequest,
) -> Result<RoamHttpResponse, SearchServiceError> {
    let parsed: GlobalSearchRequest =
        serde_json::from_slice(&req.body).map_err(|err| SearchServiceError::InvalidRequest(err.to_string()))?;
    let page = service.global_search(&auth, &parsed)?;
    Ok(ok_json(&page))
}

fn ep_search_status(
    service: &SearchJobsService,
    auth: AuthSession,
    _req: &AdmittedHttpRequest,
) -> Result<RoamHttpResponse, SearchServiceError> {
    let status = service.status(&auth)?;
    Ok(ok_json(&status))
}

fn ep_search_repair(
    service: &SearchJobsService,
    _auth: AuthSession,
    _req: &AdmittedHttpRequest,
) -> Result<RoamHttpResponse, SearchServiceError> {
    let report = service.sync_now()?;
    Ok(ok_json(&report))
}

fn ep_search_rebuild(
    service: &SearchJobsService,
    _auth: AuthSession,
    _req: &AdmittedHttpRequest,
) -> Result<RoamHttpResponse, SearchServiceError> {
    let report = service.rebuild_now()?;
    Ok(ok_json(&report))
}

fn ep_context_search(
    service: &SearchJobsService,
    auth: AuthSession,
    req: &AdmittedHttpRequest,
) -> Result<RoamHttpResponse, SearchServiceError> {
    let parsed: ContextSearchRequest =
        serde_json::from_slice(&req.body).map_err(|err| SearchServiceError::InvalidRequest(err.to_string()))?;
    let session_id = parsed
        .session_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| SearchServiceError::InvalidRequest("`sessionId` is required".to_owned()))?;
    let res = service.context_search_history(session_id, &auth, &parsed)?;
    Ok(ok_json(&res))
}

fn ep_context_read(
    service: &SearchJobsService,
    auth: AuthSession,
    req: &AdmittedHttpRequest,
) -> Result<RoamHttpResponse, SearchServiceError> {
    let parsed: ContextReadRequest =
        serde_json::from_slice(&req.body).map_err(|err| SearchServiceError::InvalidRequest(err.to_string()))?;
    let session_id = parsed
        .session_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| SearchServiceError::InvalidRequest("`sessionId` is required".to_owned()))?;
    let res = service.context_read_message(session_id, &auth, &parsed)?;
    Ok(ok_json(&res))
}

fn map_service_err(err: &SearchServiceError) -> RoamHttpResponse {
    match err {
        SearchServiceError::InvalidRequest(msg) => err_json(400, "invalid_request", msg),
        SearchServiceError::Forbidden(msg) => err_json(403, "forbidden", msg),
        SearchServiceError::NotFound(msg) => err_json(404, "not_found", msg),
        SearchServiceError::Index(e) => err_json(500, "index_error", &e.to_string()),
        SearchServiceError::Session(e) => err_json(500, "session_error", &e.to_string()),
    }
}

fn parse_query(raw: Option<&str>) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Some(qs) = raw else {
        return map;
    };
    for pair in qs.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (decode_uri_part(k), decode_uri_part(v)),
            None => (decode_uri_part(pair), String::new()),
        };
        map.insert(k, v);
    }
    map
}

fn decode_uri_part(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (from_hex_digit(bytes[i + 1]), from_hex_digit(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn from_hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn build_json_response(status: u16, reason: &'static str, body: Vec<u8>) -> RoamHttpResponse {
    RoamHttpResponse {
        status,
        reason,
        headers: vec![
            ("Content-Type".to_owned(), "application/json".to_owned()),
            ("Cache-Control".to_owned(), "no-store".to_owned()),
        ],
        body,
    }
}

fn ok_json<T: serde::Serialize>(value: &T) -> RoamHttpResponse {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    build_json_response(200, "OK", body)
}

fn err_json(status: u16, code: &str, message: &str) -> RoamHttpResponse {
    let reason = match status {
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Internal Server Error",
    };
    let body = serde_json::to_vec(&json!({ "error": code, "message": message })).unwrap_or_else(|_| b"{}".to_vec());
    build_json_response(status, reason, body)
}
