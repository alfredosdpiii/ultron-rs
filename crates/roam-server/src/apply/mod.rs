//! Server apply engine, diff classification, supervisor base restart control, and HTTP control routes.

pub mod diff;
pub mod pipeline;
pub mod types;

pub use diff::{
    ApplyDiff, ApplySnapshot, PluginFileTree, classify_apply_diff, is_restart_required_path, scan_base_watch_dir,
    scan_plugin_tree,
};
pub use pipeline::{ApplyEngine, BASE_WATCH_DIR_ENV};
pub use types::{
    ApplyAuthority, ApplyDiagnostics, ApplyError, ApplyOutcome, GenerationEvent, InFlightGuard, PluginDiagnostic,
    SupervisorControl, SupervisorRestartRecord,
};

use crate::http::{AdmittedHttpRequest, HttpRouter, RoamHttpResponse};
use serde_json::json;
use std::sync::Arc;

pub fn mount_control_routes(router: &HttpRouter, engine: Arc<ApplyEngine>) {
    register_status_route(router, Arc::clone(&engine));
    register_generation_route(router, Arc::clone(&engine));
    register_apply_route(router, Arc::clone(&engine));
    register_restart_route(router, engine);
}

fn ok_serialized<T: serde::Serialize>(val: &T) -> RoamHttpResponse {
    match serde_json::to_value(val) {
        Ok(json_val) => RoamHttpResponse::ok_json(&json_val),
        Err(err) => RoamHttpResponse::error(500, &format!("json serialize failed: {err}")),
    }
}

fn register_status_route(router: &HttpRouter, engine: Arc<ApplyEngine>) {
    let _ = router.register_async_route(
        "pi.control",
        "GET",
        "/_ultron-roam/control/status",
        Arc::new(move |_req| {
            let e = Arc::clone(&engine);
            Box::pin(async move { ok_serialized(&e.diagnostics()) })
        }),
    );
}

fn register_generation_route(router: &HttpRouter, engine: Arc<ApplyEngine>) {
    let _ = router.register_async_route(
        "pi.control",
        "GET",
        "/_ultron-roam/control/generation",
        Arc::new(move |_req| {
            let e = Arc::clone(&engine);
            Box::pin(async move { ok_serialized(&e.current_event()) })
        }),
    );
}

fn register_apply_route(router: &HttpRouter, engine: Arc<ApplyEngine>) {
    let _ = router.register_async_route(
        "pi.control",
        "POST",
        "/_ultron-roam/control/apply",
        Arc::new(move |req| {
            let e = Arc::clone(&engine);
            Box::pin(async move { handle_http_apply(&e, &req).await })
        }),
    );
}

fn register_restart_route(router: &HttpRouter, engine: Arc<ApplyEngine>) {
    let _ = router.register_async_route(
        "pi.control",
        "POST",
        "/_ultron-roam/control/restart",
        Arc::new(move |req| {
            let e = Arc::clone(&engine);
            Box::pin(async move { handle_http_restart(&e, &req) })
        }),
    );
}

fn parse_http_authority(req: &AdmittedHttpRequest) -> ApplyAuthority {
    let role = req
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("x-roam-role"))
        .map_or_else(|| "owner".to_owned(), |(_, v)| v.to_ascii_lowercase());
    match role.as_str() {
        "member" => ApplyAuthority::Member {
            person_id: "member".to_owned(),
        },
        "owner_lost" => ApplyAuthority::OwnerLost {
            person_id: "owner".to_owned(),
        },
        "agent_denied" => ApplyAuthority::AgentWork {
            workspace: "work".to_owned(),
            allow_apply: false,
            allow_new: false,
        },
        "agent" => ApplyAuthority::AgentWork {
            workspace: "work".to_owned(),
            allow_apply: true,
            allow_new: true,
        },
        _ => ApplyAuthority::Owner {
            person_id: "owner".to_owned(),
        },
    }
}

fn apply_error_response(err: &ApplyError) -> RoamHttpResponse {
    let status = match err {
        ApplyError::OwnerRequired(_) | ApplyError::OwnerLost(_) | ApplyError::WorkPolicyDenied(_) => 403,
        ApplyError::ProtectedPlugin(_) | ApplyError::ValidationFailed(_) => 422,
        ApplyError::MigrationRace(_) | ApplyError::QuiesceTimeout(_) => 409,
        ApplyError::SupervisorUnavailable(_) | ApplyError::Internal(_) => 500,
    };
    let body = serde_json::to_vec(&json!({
        "ok": false,
        "code": err.code_str(),
        "error": err.to_string(),
    }))
    .unwrap_or_else(|_| br#"{"ok":false}"#.to_vec());
    RoamHttpResponse::new(status, body)
        .with_header("content-type", "application/json; charset=utf-8")
        .with_header("cache-control", "no-store")
}

async fn handle_http_apply(engine: &ApplyEngine, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let authority = parse_http_authority(req);
    match engine.apply_from_disk(&authority).await {
        Ok(outcome) => ok_serialized(&outcome),
        Err(err) => apply_error_response(&err),
    }
}

fn handle_http_restart(engine: &ApplyEngine, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let authority = parse_http_authority(req);
    match engine.request_restart(&authority, None) {
        Ok(record) => ok_serialized(&record),
        Err(err) => apply_error_response(&err),
    }
}
