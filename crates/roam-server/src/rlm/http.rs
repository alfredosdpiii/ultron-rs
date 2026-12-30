//! Authenticated HTTP routes for scoped Python RLM under `/_pi-roam/harness/rlm/*` (mirrored under `/_p4/harness/rlm/*`).

use super::gate::RlmCapabilityPolicy;
use super::{RlmError, RlmExecuteRequest, ScopedRlmManager};
use crate::http::router::{
    AdmittedHttpRequest, AsyncRouteHandler, BASE_PREFIX, HttpRouter, OLD_BASE_PREFIX, RoamHttpResponse,
};
use crate::identity::http::authenticate_http_request;
use crate::identity::{IdentityStore, wall_now_ms};
use crate::things_admin::ShareRole;
use crate::turn::SessionAccessContext;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

pub const HARNESS_RLM_EXECUTE_PATH: &str = "/_pi-roam/harness/rlm/execute";
pub const HARNESS_RLM_CANCEL_PATH: &str = "/_pi-roam/harness/rlm/cancel";
pub const HARNESS_RLM_RESTART_PATH: &str = "/_pi-roam/harness/rlm/restart";
pub const HARNESS_RLM_STATUS_PATH: &str = "/_pi-roam/harness/rlm/status";
pub const HARNESS_RLM_HANDLES_PATH: &str = "/_pi-roam/harness/rlm/handles";
pub const HARNESS_RLM_HANDLE_BY_ID_PATH: &str = "/_pi-roam/harness/rlm/handles/:id";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExecuteBody {
    session_id: String,
    #[serde(default)]
    epoch: Option<u64>,
    code: String,
    #[serde(default)]
    deadline_ms: Option<u64>,
    #[serde(default)]
    policy: Option<RlmCapabilityPolicy>,
    #[serde(default)]
    role: Option<ShareRole>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionActionBody {
    session_id: String,
    #[serde(default)]
    reason: Option<String>,
}

fn json_error(status: u16, code: &str, message: &str) -> RoamHttpResponse {
    let body = serde_json::to_vec(&json!({ "ok": false, "error": code, "message": message }))
        .unwrap_or_else(|_| b"{}".to_vec());
    RoamHttpResponse::new(status, body)
        .with_header("Content-Type", "application/json; charset=utf-8")
        .with_header("Cache-Control", "no-store")
        .with_header("X-Content-Type-Options", "nosniff")
}

fn ok_json(val: &Value) -> RoamHttpResponse {
    RoamHttpResponse::ok_json(val)
        .with_header("Cache-Control", "no-store")
        .with_header("X-Content-Type-Options", "nosniff")
}

fn map_rlm_error(err: &RlmError) -> RoamHttpResponse {
    json_error(err.http_status(), err.code(), &err.to_string())
}

fn require_auth(req: &AdmittedHttpRequest, identity: Option<&Arc<IdentityStore>>) -> Result<String, RoamHttpResponse> {
    let Some(store) = identity else {
        return Ok("local-owner".to_owned());
    };
    authenticate_http_request(store, req, wall_now_ms())
        .map(|auth| auth.person_id)
        .map_err(|err| json_error(401, "unauthorized", &err.to_string()))
}

fn query_param(query: Option<&str>, key: &str) -> Option<String> {
    query?.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key && !v.is_empty()).then(|| v.to_owned())
    })
}

fn extract_handle_id(req: &AdmittedHttpRequest) -> Option<String> {
    if let Some(id) = query_param(req.query.as_deref(), "id") {
        return Some(id);
    }
    let last = req.path.rsplit('/').next()?;
    (!last.is_empty() && last != "handles").then(|| last.to_owned())
}

fn register_mirrored(router: &HttpRouter, method: &str, primary_path: &str, handler: AsyncRouteHandler) {
    let _ = router.register_async_route("pi.harness.rlm", method, primary_path, Arc::clone(&handler));
    if let Some(suffix) = primary_path.strip_prefix(BASE_PREFIX) {
        let compat_path = format!("{OLD_BASE_PREFIX}{suffix}");
        let _ = router.register_async_route("pi.harness.rlm", method, &compat_path, handler);
    }
}

async fn handle_execute(
    req: AdmittedHttpRequest,
    mgr: Arc<ScopedRlmManager>,
    id: Option<Arc<IdentityStore>>,
) -> RoamHttpResponse {
    let person_id = match require_auth(&req, id.as_ref()) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let body: ExecuteBody = match serde_json::from_slice(&req.body) {
        Ok(b) => b,
        Err(err) => return json_error(400, "invalid_json", &err.to_string()),
    };
    let epoch = body.epoch.unwrap_or(1);
    let access = SessionAccessContext {
        person_id,
        role: body.role.unwrap_or(ShareRole::Editor),
        epoch,
        ..SessionAccessContext::default()
    };
    let exec_req = RlmExecuteRequest {
        session_id: body.session_id,
        epoch,
        code: body.code,
        deadline_ms: body.deadline_ms,
        access,
        policy: body.policy,
    };
    match mgr.execute(exec_req).await {
        Ok(res) => ok_json(&json!({ "ok": true, "result": res })),
        Err(err) => map_rlm_error(&err),
    }
}

async fn handle_cancel(
    req: AdmittedHttpRequest,
    mgr: Arc<ScopedRlmManager>,
    id: Option<Arc<IdentityStore>>,
) -> RoamHttpResponse {
    if let Err(resp) = require_auth(&req, id.as_ref()) {
        return resp;
    }
    let body: SessionActionBody = match serde_json::from_slice(&req.body) {
        Ok(b) => b,
        Err(err) => return json_error(400, "invalid_json", &err.to_string()),
    };
    let reason = body.reason.as_deref().unwrap_or("cancelled by operator");
    match mgr.cancel(&body.session_id, reason) {
        Ok(report) => ok_json(&json!({ "ok": true, "cancel": report })),
        Err(err) => map_rlm_error(&err),
    }
}

async fn handle_restart(
    req: AdmittedHttpRequest,
    mgr: Arc<ScopedRlmManager>,
    id: Option<Arc<IdentityStore>>,
) -> RoamHttpResponse {
    if let Err(resp) = require_auth(&req, id.as_ref()) {
        return resp;
    }
    let body: SessionActionBody = match serde_json::from_slice(&req.body) {
        Ok(b) => b,
        Err(err) => return json_error(400, "invalid_json", &err.to_string()),
    };
    match mgr.restart(&body.session_id) {
        Ok(report) => ok_json(&json!({ "ok": true, "restart": report })),
        Err(err) => map_rlm_error(&err),
    }
}

async fn handle_status(
    req: AdmittedHttpRequest,
    mgr: Arc<ScopedRlmManager>,
    id: Option<Arc<IdentityStore>>,
) -> RoamHttpResponse {
    if let Err(resp) = require_auth(&req, id.as_ref()) {
        return resp;
    }
    let session_id = query_param(req.query.as_deref(), "sessionId").unwrap_or_else(|| "default".to_owned());
    ok_json(&json!({ "ok": true, "status": mgr.status(&session_id) }))
}

async fn handle_resolve(
    req: AdmittedHttpRequest,
    mgr: Arc<ScopedRlmManager>,
    id: Option<Arc<IdentityStore>>,
) -> RoamHttpResponse {
    if let Err(resp) = require_auth(&req, id.as_ref()) {
        return resp;
    }
    let Some(session_id) = query_param(req.query.as_deref(), "sessionId") else {
        return json_error(400, "invalid_request", "sessionId query parameter is required");
    };
    let epoch = query_param(req.query.as_deref(), "epoch")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(1);
    let Some(handle_id) = extract_handle_id(&req) else {
        return json_error(400, "invalid_request", "handle id is required");
    };
    match mgr.resolve_handle(&session_id, epoch, &handle_id) {
        Ok(entry) => ok_json(&json!({ "ok": true, "handle": entry })),
        Err(err) => map_rlm_error(&err),
    }
}

fn wrap_handler<F, Fut>(mgr: &Arc<ScopedRlmManager>, id: &Option<Arc<IdentityStore>>, f: F) -> AsyncRouteHandler
where
    F: Fn(AdmittedHttpRequest, Arc<ScopedRlmManager>, Option<Arc<IdentityStore>>) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = RoamHttpResponse> + Send + 'static,
{
    let mgr = Arc::clone(mgr);
    let id = id.clone();
    Arc::new(move |req| Box::pin(f(req, Arc::clone(&mgr), id.clone())))
}

/// Mounts `/_pi-roam/harness/rlm/*` and `/_p4/harness/rlm/*` routes on `router`.
pub fn mount_rlm_routes(router: &HttpRouter, manager: Arc<ScopedRlmManager>, identity: Option<Arc<IdentityStore>>) {
    register_mirrored(
        router,
        "POST",
        HARNESS_RLM_EXECUTE_PATH,
        wrap_handler(&manager, &identity, handle_execute),
    );
    register_mirrored(
        router,
        "POST",
        HARNESS_RLM_CANCEL_PATH,
        wrap_handler(&manager, &identity, handle_cancel),
    );
    register_mirrored(
        router,
        "POST",
        HARNESS_RLM_RESTART_PATH,
        wrap_handler(&manager, &identity, handle_restart),
    );
    register_mirrored(
        router,
        "GET",
        HARNESS_RLM_STATUS_PATH,
        wrap_handler(&manager, &identity, handle_status),
    );
    let handles = wrap_handler(&manager, &identity, handle_resolve);
    register_mirrored(router, "GET", HARNESS_RLM_HANDLES_PATH, Arc::clone(&handles));
    register_mirrored(router, "GET", HARNESS_RLM_HANDLE_BY_ID_PATH, handles);
}
