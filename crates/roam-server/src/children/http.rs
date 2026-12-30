//! Authenticated HTTP routes for scoped child delegation under
//! `/_pi-roam/children/*` mirrored under `/_p4/children/*`.

use super::manager::ChildDelegationManager;
use super::types::{ChildDelegationError, StartChildRequest};
use crate::http::router::{
    AdmittedHttpRequest, AsyncRouteHandler, BASE_PREFIX, HttpRouter, OLD_BASE_PREFIX, RoamHttpResponse,
};
use crate::identity::http::authenticate_http_request;
use crate::identity::{IdentityStore, wall_now_ms};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

pub const CHILDREN_START_PATH: &str = "/_pi-roam/children/start";
pub const CHILDREN_LIST_PATH: &str = "/_pi-roam/children/list";
pub const CHILDREN_PROGRESS_PATH: &str = "/_pi-roam/children/progress";
pub const CHILDREN_PROGRESS_BY_ID_PATH: &str = "/_pi-roam/children/:id/progress";
pub const CHILDREN_COLLECT_PATH: &str = "/_pi-roam/children/collect";
pub const CHILDREN_CANCEL_PATH: &str = "/_pi-roam/children/cancel";
pub const CHILDREN_CANCEL_PARENT_PATH: &str = "/_pi-roam/children/cancel-parent";
pub const CHILDREN_RECONCILE_PATH: &str = "/_pi-roam/children/reconcile";
pub const CHILDREN_STATUS_PATH: &str = "/_pi-roam/children/status";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CollectBody {
    child_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelChildBody {
    child_id: String,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelParentBody {
    parent_session_id: String,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReconcileBody {
    parent_session_id: String,
    lease_epoch: u64,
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

fn map_error(err: &ChildDelegationError) -> RoamHttpResponse {
    json_error(err.http_status(), err.code(), &err.to_string())
}

fn require_auth(req: &AdmittedHttpRequest, identity: &Arc<IdentityStore>) -> Result<String, RoamHttpResponse> {
    authenticate_http_request(identity, req, wall_now_ms())
        .map(|auth| auth.person_id)
        .map_err(|err| json_error(401, "unauthorized", &err.to_string()))
}

fn query_param(query: Option<&str>, key: &str) -> Option<String> {
    query?.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key && !v.is_empty()).then(|| v.to_owned())
    })
}

fn extract_child_id(req: &AdmittedHttpRequest) -> Option<String> {
    if let Some(id) = query_param(req.query.as_deref(), "childId") {
        return Some(id);
    }
    let parts: Vec<&str> = req.path.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() >= 4 && parts.last() == Some(&"progress") {
        let candidate = parts[parts.len() - 2];
        if candidate != "children" {
            return Some(candidate.to_owned());
        }
    }
    None
}

fn register_mirrored(router: &HttpRouter, method: &str, primary_path: &str, handler: AsyncRouteHandler) {
    let _primary = router.register_async_route("pi.subagents", method, primary_path, Arc::clone(&handler));
    if let Some(suffix) = primary_path.strip_prefix(BASE_PREFIX) {
        let compat_path = format!("{OLD_BASE_PREFIX}{suffix}");
        let _compat = router.register_async_route("pi.subagents", method, &compat_path, handler);
    }
}

fn wrap<F, Fut>(mgr: &Arc<ChildDelegationManager>, id: &Arc<IdentityStore>, f: F) -> AsyncRouteHandler
where
    F: Fn(AdmittedHttpRequest, Arc<ChildDelegationManager>, Arc<IdentityStore>) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = RoamHttpResponse> + Send + 'static,
{
    let mgr = Arc::clone(mgr);
    let id = Arc::clone(id);
    Arc::new(move |req| Box::pin(f(req, Arc::clone(&mgr), Arc::clone(&id))))
}

async fn handle_start(
    req: AdmittedHttpRequest,
    mgr: Arc<ChildDelegationManager>,
    id: Arc<IdentityStore>,
) -> RoamHttpResponse {
    if let Err(resp) = require_auth(&req, &id) {
        return resp;
    }
    let body: StartChildRequest = match serde_json::from_slice(&req.body) {
        Ok(b) => b,
        Err(err) => return json_error(400, "invalid_json", &err.to_string()),
    };
    match mgr.start_child(body) {
        Ok(child) => ok_json(&json!({ "ok": true, "child": child })),
        Err(err) => map_error(&err),
    }
}

async fn handle_list(
    req: AdmittedHttpRequest,
    mgr: Arc<ChildDelegationManager>,
    id: Arc<IdentityStore>,
) -> RoamHttpResponse {
    if let Err(resp) = require_auth(&req, &id) {
        return resp;
    }
    let parent_id = query_param(req.query.as_deref(), "parentSessionId");
    match mgr.list_children(parent_id.as_deref()) {
        Ok(children) => ok_json(&json!({ "ok": true, "children": children })),
        Err(err) => map_error(&err),
    }
}

async fn handle_progress(
    req: AdmittedHttpRequest,
    mgr: Arc<ChildDelegationManager>,
    id: Arc<IdentityStore>,
) -> RoamHttpResponse {
    if let Err(resp) = require_auth(&req, &id) {
        return resp;
    }
    let Some(child_id) = extract_child_id(&req) else {
        return json_error(400, "missing_child_id", "childId is required");
    };
    match mgr.progress(&child_id) {
        Ok(progress) => ok_json(&json!({ "ok": true, "progress": progress })),
        Err(err) => map_error(&err),
    }
}

async fn handle_collect(
    req: AdmittedHttpRequest,
    mgr: Arc<ChildDelegationManager>,
    id: Arc<IdentityStore>,
) -> RoamHttpResponse {
    if let Err(resp) = require_auth(&req, &id) {
        return resp;
    }
    let body: CollectBody = match serde_json::from_slice(&req.body) {
        Ok(b) => b,
        Err(err) => return json_error(400, "invalid_json", &err.to_string()),
    };
    match mgr.collect(&body.child_id) {
        Ok(result) => ok_json(&json!({ "ok": true, "collect": result })),
        Err(err) => map_error(&err),
    }
}

async fn handle_cancel(
    req: AdmittedHttpRequest,
    mgr: Arc<ChildDelegationManager>,
    id: Arc<IdentityStore>,
) -> RoamHttpResponse {
    if let Err(resp) = require_auth(&req, &id) {
        return resp;
    }
    let body: CancelChildBody = match serde_json::from_slice(&req.body) {
        Ok(b) => b,
        Err(err) => return json_error(400, "invalid_json", &err.to_string()),
    };
    match mgr.cancel_child(&body.child_id, body.reason) {
        Ok(cancelled) => ok_json(&json!({ "ok": true, "cancel": cancelled })),
        Err(err) => map_error(&err),
    }
}

async fn handle_cancel_parent(
    req: AdmittedHttpRequest,
    mgr: Arc<ChildDelegationManager>,
    id: Arc<IdentityStore>,
) -> RoamHttpResponse {
    if let Err(resp) = require_auth(&req, &id) {
        return resp;
    }
    let body: CancelParentBody = match serde_json::from_slice(&req.body) {
        Ok(b) => b,
        Err(err) => return json_error(400, "invalid_json", &err.to_string()),
    };
    match mgr.cancel_parent(&body.parent_session_id, body.reason) {
        Ok(cancelled) => ok_json(&json!({ "ok": true, "cancelParent": cancelled })),
        Err(err) => map_error(&err),
    }
}

async fn handle_reconcile(
    req: AdmittedHttpRequest,
    mgr: Arc<ChildDelegationManager>,
    id: Arc<IdentityStore>,
) -> RoamHttpResponse {
    if let Err(resp) = require_auth(&req, &id) {
        return resp;
    }
    let body: ReconcileBody = match serde_json::from_slice(&req.body) {
        Ok(b) => b,
        Err(err) => return json_error(400, "invalid_json", &err.to_string()),
    };
    match mgr.reconcile_parent_restart(&body.parent_session_id, body.lease_epoch) {
        Ok(report) => ok_json(&json!({ "ok": true, "reconcile": report })),
        Err(err) => map_error(&err),
    }
}

async fn handle_status(
    req: AdmittedHttpRequest,
    mgr: Arc<ChildDelegationManager>,
    id: Arc<IdentityStore>,
) -> RoamHttpResponse {
    if let Err(resp) = require_auth(&req, &id) {
        return resp;
    }
    match mgr.status() {
        Ok(status) => ok_json(&json!({ "ok": true, "status": status })),
        Err(err) => map_error(&err),
    }
}

/// Mounts `/_pi-roam/children/*` and `/_p4/children/*` routes on `router`.
pub fn register_children_routes(
    router: &HttpRouter,
    manager: Arc<ChildDelegationManager>,
    identity: Arc<IdentityStore>,
) {
    register_mirrored(
        router,
        "POST",
        CHILDREN_START_PATH,
        wrap(&manager, &identity, handle_start),
    );
    register_mirrored(
        router,
        "GET",
        CHILDREN_LIST_PATH,
        wrap(&manager, &identity, handle_list),
    );
    let progress = wrap(&manager, &identity, handle_progress);
    register_mirrored(router, "GET", CHILDREN_PROGRESS_PATH, Arc::clone(&progress));
    register_mirrored(router, "GET", CHILDREN_PROGRESS_BY_ID_PATH, progress);
    register_mirrored(
        router,
        "POST",
        CHILDREN_COLLECT_PATH,
        wrap(&manager, &identity, handle_collect),
    );
    register_mirrored(
        router,
        "POST",
        CHILDREN_CANCEL_PATH,
        wrap(&manager, &identity, handle_cancel),
    );
    register_mirrored(
        router,
        "POST",
        CHILDREN_CANCEL_PARENT_PATH,
        wrap(&manager, &identity, handle_cancel_parent),
    );
    register_mirrored(
        router,
        "POST",
        CHILDREN_RECONCILE_PATH,
        wrap(&manager, &identity, handle_reconcile),
    );
    register_mirrored(
        router,
        "GET",
        CHILDREN_STATUS_PATH,
        wrap(&manager, &identity, handle_status),
    );
}
