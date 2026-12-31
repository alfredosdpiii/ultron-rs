use super::index::DocIndex;
use super::types::DocError;
use crate::http::{AdmittedHttpRequest, HttpRouter, RoamHttpResponse, RouteHandler};
use crate::identity::http::authenticate_http_request;
use crate::identity::{IdentityStore, wall_now_ms};
use crate::prompt_sources::{PromptAssembler, PromptAssemblyRequest};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;

pub const PROMPT_ASSEMBLE_PATH: &str = "/_ultron-roam/prompt/assemble";
pub const PROMPT_TEMPLATE_EXPAND_PATH: &str = "/_ultron-roam/prompt/template/expand";
pub const PROMPT_SOURCES_PATH: &str = "/_ultron-roam/prompt/sources";
pub const DOCS_LIST_PATH: &str = "/_ultron-roam/docs/list";
pub const DOCS_READ_PATH: &str = "/_ultron-roam/docs/read";
pub const DOCS_OUTLINE_PATH: &str = "/_ultron-roam/docs/outline";
pub const DOCS_SECTION_PATH: &str = "/_ultron-roam/docs/section";

#[derive(Clone)]
pub struct PromptDocsService {
    prompt: Arc<PromptAssembler>,
    docs: Arc<DocIndex>,
}

impl Default for PromptDocsService {
    fn default() -> Self {
        Self::new(Arc::new(PromptAssembler::default()), Arc::new(DocIndex::default()))
    }
}

impl PromptDocsService {
    pub fn new(prompt: Arc<PromptAssembler>, docs: Arc<DocIndex>) -> Self {
        Self { prompt, docs }
    }

    pub fn prompt(&self) -> &Arc<PromptAssembler> {
        &self.prompt
    }

    pub fn docs(&self) -> &Arc<DocIndex> {
        &self.docs
    }
}

type EndpointFn = fn(&PromptDocsService, &AdmittedHttpRequest) -> RoamHttpResponse;

const PROMPT_ROUTE_TABLE: &[(&str, &str, EndpointFn)] = &[
    ("POST", PROMPT_ASSEMBLE_PATH, handle_prompt_assemble),
    ("POST", PROMPT_TEMPLATE_EXPAND_PATH, handle_template_expand),
    ("GET", PROMPT_SOURCES_PATH, handle_prompt_sources),
];

const DOCS_ROUTE_TABLE: &[(&str, &str, EndpointFn)] = &[
    ("GET", DOCS_LIST_PATH, handle_docs_list),
    ("GET", DOCS_READ_PATH, handle_docs_read),
    ("GET", DOCS_OUTLINE_PATH, handle_docs_outline),
    ("GET", DOCS_SECTION_PATH, handle_docs_section),
];

pub fn register_prompt_docs_routes(router: &HttpRouter, identity: Arc<IdentityStore>, service: Arc<PromptDocsService>) {
    mount_authed_table(router, "pi.prompt", PROMPT_ROUTE_TABLE, &identity, &service);
    mount_authed_table(router, "pi.docs", DOCS_ROUTE_TABLE, &identity, &service);
}

fn mount_authed_table(
    router: &HttpRouter,
    plugin_id: &str,
    table: &[(&str, &str, EndpointFn)],
    identity: &Arc<IdentityStore>,
    service: &Arc<PromptDocsService>,
) {
    let mut routes: BTreeMap<String, RouteHandler> = BTreeMap::new();
    for &(method, path, handler_fn) in table {
        let id = Arc::clone(identity);
        let svc = Arc::clone(service);
        routes.insert(
            format!("{method} {path}"),
            Arc::new(move |req| {
                if let Err(err) = authenticate_http_request(&id, req, wall_now_ms()) {
                    return err_json(401, "unauthorized", &err.to_string());
                }
                handler_fn(&svc, req)
            }),
        );
    }
    drop(router.register_base_routes(plugin_id, routes));
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExpandTemplateBody {
    request: PromptAssemblyRequest,
    input: String,
}

fn handle_prompt_assemble(service: &PromptDocsService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let parsed: PromptAssemblyRequest = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(err) => return err_json(400, "invalid_request", &err.to_string()),
    };
    ok_json(&service.prompt().assemble(&parsed))
}

fn handle_template_expand(service: &PromptDocsService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let parsed: ExpandTemplateBody = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(err) => return err_json(400, "invalid_request", &err.to_string()),
    };
    ok_json(&service.prompt().expand_template(&parsed.request, &parsed.input))
}

fn handle_prompt_sources(service: &PromptDocsService, _req: &AdmittedHttpRequest) -> RoamHttpResponse {
    ok_json(&json!({
        "cache": service.prompt().cache_stats(),
        "docsMaxBytes": service.docs().max_doc_bytes(),
    }))
}

fn handle_docs_list(service: &PromptDocsService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let params = parse_query(req.query.as_deref());
    let prefix = params.get("prefix").map(String::as_str).filter(|s| !s.is_empty());
    let include_inactive = params
        .get("includeInactive")
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    ok_json(&json!({ "docs": service.docs().list(prefix, include_inactive) }))
}

fn handle_docs_read(service: &PromptDocsService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let params = parse_query(req.query.as_deref());
    let Some(doc_id) = params.get("doc").filter(|s| !s.is_empty()) else {
        return err_json(400, "missing_doc", "query parameter `doc` is required");
    };
    let max_bytes = params.get("maxBytes").and_then(|v| v.parse::<usize>().ok());
    match service.docs().read(doc_id, max_bytes) {
        Ok(res) => ok_json(&res),
        Err(err) => map_doc_error(&err),
    }
}

fn handle_docs_outline(service: &PromptDocsService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let params = parse_query(req.query.as_deref());
    let Some(doc_id) = params.get("doc").filter(|s| !s.is_empty()) else {
        return err_json(400, "missing_doc", "query parameter `doc` is required");
    };
    match service.docs().outline(doc_id) {
        Ok(res) => ok_json(&res),
        Err(err) => map_doc_error(&err),
    }
}

fn handle_docs_section(service: &PromptDocsService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let params = parse_query(req.query.as_deref());
    let Some(doc_id) = params.get("doc").filter(|s| !s.is_empty()) else {
        return err_json(400, "missing_doc", "query parameter `doc` is required");
    };
    let Some(section) = params.get("section").filter(|s| !s.is_empty()) else {
        return err_json(400, "missing_section", "query parameter `section` is required");
    };
    match service.docs().section(doc_id, section) {
        Ok(res) => ok_json(&res),
        Err(err) => map_doc_error(&err),
    }
}

fn map_doc_error(err: &DocError) -> RoamHttpResponse {
    let (status, reason) = match err {
        DocError::InvalidTopicPath { .. } => (400, "Bad Request"),
        DocError::NotFound { .. } | DocError::MissingHeading { .. } => (404, "Not Found"),
        DocError::ExcessiveSize { .. } => (413, "Payload Too Large"),
        DocError::NonUtf8 { .. } | DocError::Unreadable { .. } => (422, "Unprocessable Entity"),
    };
    let body = serde_json::to_vec(err).unwrap_or_else(|_| b"{}".to_vec());
    build_json_response(status, reason, body)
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
        _ => "Error",
    };
    let body = serde_json::to_vec(&json!({ "error": code, "message": message })).unwrap_or_else(|_| b"{}".to_vec());
    build_json_response(status, reason, body)
}
