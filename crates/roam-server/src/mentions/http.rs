//! Authenticated HTTP routes for `/_pi-roam/mentions/*` (mirrored under `/_p4/mentions/*`).

use super::expand::{ExpandLimits, SendMentionContext, resolve_mentions_at_send};
use super::registry::{
    DEFAULT_LOOKUP_LIMIT, MentionLookupQuery, MentionRegistry, RegisterCandidateInput, TargetStatus,
};
use super::token::{MentionKind, MentionRef};
use crate::http::{AdmittedHttpRequest, HttpRouter, RoamHttpResponse, RouteHandler};
use crate::machine::file_stream::FileStreamScope;
use crate::machine::protocol::MachineLeaseId;
use crate::transfers::{HEADER_MACHINE_ID, HEADER_SIGN_IN, HEADER_WORK_LEASE, TransferService};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;

pub const MENTIONS_LOOKUP_PATH: &str = "/_pi-roam/mentions/lookup";
pub const MENTIONS_SOURCES_PATH: &str = "/_pi-roam/mentions/sources";
pub const MENTIONS_RESOLVE_PATH: &str = "/_pi-roam/mentions/resolve";
pub const MENTIONS_REGISTER_SOURCE_PATH: &str = "/_pi-roam/mentions/sources/register";
pub const MENTIONS_REVOKE_TARGET_PATH: &str = "/_pi-roam/mentions/targets/revoke";

#[derive(Clone)]
pub struct MentionService {
    registry: MentionRegistry,
    transfers: Arc<TransferService>,
}

impl MentionService {
    pub fn new(transfers: Arc<TransferService>) -> Self {
        let registry = MentionRegistry::new(Arc::clone(&transfers));
        Self { registry, transfers }
    }

    pub fn registry(&self) -> &MentionRegistry {
        &self.registry
    }

    pub fn transfers(&self) -> &Arc<TransferService> {
        &self.transfers
    }
}

pub fn register_mention_routes(router: &HttpRouter, service: Arc<MentionService>) {
    let mut routes: BTreeMap<String, RouteHandler> = BTreeMap::new();

    let s = Arc::clone(&service);
    routes.insert(
        format!("GET {MENTIONS_LOOKUP_PATH}"),
        Arc::new(move |req| handle_lookup(&s, req)),
    );
    let s = Arc::clone(&service);
    routes.insert(
        format!("GET {MENTIONS_SOURCES_PATH}"),
        Arc::new(move |req| handle_sources(&s, req)),
    );
    let s = Arc::clone(&service);
    routes.insert(
        format!("POST {MENTIONS_RESOLVE_PATH}"),
        Arc::new(move |req| handle_resolve(&s, req)),
    );
    let s = Arc::clone(&service);
    routes.insert(
        format!("POST {MENTIONS_REGISTER_SOURCE_PATH}"),
        Arc::new(move |req| handle_register_source(&s, req)),
    );
    let s = Arc::clone(&service);
    routes.insert(
        format!("POST {MENTIONS_REVOKE_TARGET_PATH}"),
        Arc::new(move |req| handle_revoke_target(&s, req)),
    );

    drop(router.register_base_routes("pi.mentions", routes));
}

fn handle_lookup(service: &MentionService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let params = parse_query(req.query.as_deref());
    let scope = match extract_scope(req, &params) {
        Ok(s) => s,
        Err(msg) => return error_json(403, "forbidden", &msg),
    };

    let kind_filter = match params.get("kind").filter(|k| !k.is_empty()) {
        Some(raw) => match MentionKind::parse_wire(raw) {
            Ok(k) => Some(k),
            Err(err) => return error_json(400, "invalid_kind", &err.to_string()),
        },
        None => None,
    };

    let query = MentionLookupQuery {
        query: params.get("q").cloned().unwrap_or_default(),
        kind_filter,
        offset: params.get("offset").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0),
        limit: params
            .get("limit")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(DEFAULT_LOOKUP_LIMIT),
        request_seq: params.get("seq").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0),
    };

    let page = service.registry().lookup(&query, Some(&scope));
    json_ok(&page)
}

fn handle_sources(service: &MentionService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let params = parse_query(req.query.as_deref());
    if let Err(msg) = extract_scope(req, &params) {
        return error_json(403, "forbidden", &msg);
    }
    json_ok(&json!({
        "sources": service.registry().list_sources(),
        "activeCandidates": service.registry().active_candidate_count(),
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResolveRequest {
    draft: String,
    #[serde(default)]
    mentions: Vec<MentionRef>,
    #[serde(default)]
    limits: Option<ExpandLimits>,
}

fn handle_resolve(service: &MentionService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let params = parse_query(req.query.as_deref());
    let scope = match extract_scope(req, &params) {
        Ok(s) => s,
        Err(msg) => return error_json(403, "forbidden", &msg),
    };
    let parsed: ResolveRequest = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(err) => return error_json(400, "invalid_json", &format!("invalid resolve body: {err}")),
    };
    let send_ctx = SendMentionContext {
        file_scope: Some(scope),
        limits: parsed.limits.unwrap_or_default(),
    };
    let outcome = resolve_mentions_at_send(
        service.registry(),
        service.transfers(),
        &parsed.draft,
        &parsed.mentions,
        &send_ctx,
    );
    json_ok(&outcome)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegisterSourceRequest {
    #[serde(default)]
    plugin_kind: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    plugin_id: Option<String>,
    #[serde(default)]
    candidates: Vec<RegisterCandidateInput>,
}

fn handle_register_source(service: &MentionService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let params = parse_query(req.query.as_deref());
    if let Err(msg) = extract_scope(req, &params) {
        return error_json(403, "forbidden", &msg);
    }
    let parsed: RegisterSourceRequest = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(err) => return error_json(400, "invalid_json", &format!("invalid register body: {err}")),
    };
    if let Some(plugin_kind) = parsed.plugin_kind {
        let title = parsed.title.as_deref().unwrap_or(&plugin_kind);
        let plugin_id = parsed.plugin_id.as_deref().unwrap_or("plugin.custom");
        if let Err(err) = service
            .registry()
            .register_plugin_source(&plugin_kind, title, plugin_id)
        {
            return error_json(400, "invalid_kind", &err.to_string());
        }
    }
    let mut registered = 0usize;
    for item in parsed.candidates {
        if let Err(err) = service.registry().upsert_candidate(item) {
            return error_json(400, "invalid_candidate", &err.to_string());
        }
        registered += 1;
    }
    json_ok(&json!({
        "registered": registered,
        "activeCandidates": service.registry().active_candidate_count(),
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RevokeTargetRequest {
    kind: MentionKind,
    target_id: String,
    #[serde(default)]
    deleted: bool,
    #[serde(default)]
    reason: Option<String>,
}

fn handle_revoke_target(service: &MentionService, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let params = parse_query(req.query.as_deref());
    if let Err(msg) = extract_scope(req, &params) {
        return error_json(403, "forbidden", &msg);
    }
    let parsed: RevokeTargetRequest = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(err) => return error_json(400, "invalid_json", &format!("invalid revoke body: {err}")),
    };
    let status = if parsed.deleted {
        TargetStatus::Deleted
    } else {
        TargetStatus::Revoked
    };
    let changed = service
        .registry()
        .revoke_target(&parsed.kind, &parsed.target_id, status, parsed.reason);
    json_ok(&json!({ "revoked": changed }))
}

fn extract_scope(req: &AdmittedHttpRequest, params: &BTreeMap<String, String>) -> Result<FileStreamScope, String> {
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
        _ => Err("missing machine_id, sign_in_id, or work_lease_id scope".to_owned()),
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

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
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
                    out.push(bytes[i]);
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

fn json_response(status: u16, reason: &'static str, body: Vec<u8>) -> RoamHttpResponse {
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

fn json_ok<T: serde::Serialize>(value: &T) -> RoamHttpResponse {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    json_response(200, "OK", body)
}

fn error_json(status: u16, code: &str, message: &str) -> RoamHttpResponse {
    let reason = match status {
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Error",
    };
    let body = serde_json::to_vec(&json!({ "error": code, "message": message })).unwrap_or_else(|_| b"{}".to_vec());
    json_response(status, reason, body)
}
