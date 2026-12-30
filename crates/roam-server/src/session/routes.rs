//! Authenticated HTTP routes (`/_pi-roam/sessions/*`, mirrored under `/_p4/sessions/*`).

use super::manager::SessionWorkspaceManager;
use super::types::{
    CreateSessionInput, ForkSessionInput, MoveSessionInput, SessionAccessAction, SessionDefaults, SessionRecord,
    SessionWorkspaceError, SubmitPromptInput, UpdateSessionSettingsInput,
};
use crate::http::router::{
    AdmittedHttpRequest, AsyncRouteHandler, BASE_PREFIX, HttpRouter, OLD_BASE_PREFIX, RoamHttpResponse, RouteHandler,
};
use crate::identity::http::authenticate_http_request;
use crate::identity::{AuthSession, wall_now_ms};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;

pub const SESSIONS_BASE_PATH: &str = "/_pi-roam/sessions";
pub const SESSIONS_DEFAULTS_PATH: &str = "/_pi-roam/sessions/defaults";
pub const SESSIONS_ITEM_PATH: &str = "/_pi-roam/sessions/:id";
pub const SESSIONS_HISTORY_PATH: &str = "/_pi-roam/sessions/:id/history";
pub const SESSIONS_RESUME_PATH: &str = "/_pi-roam/sessions/:id/resume";
pub const SESSIONS_FORK_PATH: &str = "/_pi-roam/sessions/:id/fork";
pub const SESSIONS_SUBMIT_PATH: &str = "/_pi-roam/sessions/:id/submit";
pub const SESSIONS_QUEUE_PATH: &str = "/_pi-roam/sessions/:id/queue";
pub const SESSIONS_CANCEL_PATH: &str = "/_pi-roam/sessions/:id/cancel";
pub const SESSIONS_SETTINGS_PATH: &str = "/_pi-roam/sessions/:id/settings";
pub const SESSIONS_RENAME_PATH: &str = "/_pi-roam/sessions/:id/rename";
pub const SESSIONS_ARCHIVE_PATH: &str = "/_pi-roam/sessions/:id/archive";
pub const SESSIONS_RESTORE_PATH: &str = "/_pi-roam/sessions/:id/restore";
pub const SESSIONS_MOVE_PATH: &str = "/_pi-roam/sessions/:id/move";
pub const SESSIONS_REMOVE_PATH: &str = "/_pi-roam/sessions/:id/remove";
pub const SESSIONS_HOLDS_PATH: &str = "/_pi-roam/sessions/:id/holds";
pub const SESSIONS_APPLY_PATH: &str = "/_pi-roam/sessions/:id/apply";
pub const SESSIONS_ACCESS_PATH: &str = "/_pi-roam/sessions/:id/access";

type SyncHandlerFn =
    fn(&SessionWorkspaceManager, AuthSession, AdmittedHttpRequest) -> Result<RoamHttpResponse, SessionWorkspaceError>;

const SYNC_ROUTES: &[(&str, &str, SyncHandlerFn)] = &[
    ("GET", SESSIONS_BASE_PATH, ep_list),
    ("POST", SESSIONS_BASE_PATH, ep_create),
    ("GET", SESSIONS_DEFAULTS_PATH, ep_get_defaults),
    ("PUT", SESSIONS_DEFAULTS_PATH, ep_set_defaults),
    ("GET", SESSIONS_ITEM_PATH, ep_get),
    ("GET", SESSIONS_HISTORY_PATH, ep_history),
    ("POST", SESSIONS_RESUME_PATH, ep_resume),
    ("POST", SESSIONS_FORK_PATH, ep_fork),
    ("GET", SESSIONS_QUEUE_PATH, ep_queue),
    ("POST", SESSIONS_CANCEL_PATH, ep_cancel),
    ("POST", SESSIONS_SETTINGS_PATH, ep_settings),
    ("POST", SESSIONS_RENAME_PATH, ep_rename),
    ("POST", SESSIONS_ARCHIVE_PATH, ep_archive),
    ("POST", SESSIONS_RESTORE_PATH, ep_restore),
    ("POST", SESSIONS_MOVE_PATH, ep_move),
    ("POST", SESSIONS_HOLDS_PATH, ep_holds),
    ("POST", SESSIONS_APPLY_PATH, ep_apply),
    ("GET", SESSIONS_ACCESS_PATH, ep_access),
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RenameBody {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelBody {
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HoldBody {
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    hold_id: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    label: Option<String>,
}

pub fn register_session_routes(router: &HttpRouter, manager: Arc<SessionWorkspaceManager>) {
    let mut sync_routes: BTreeMap<String, RouteHandler> = BTreeMap::new();
    for &(method, path, handler_fn) in SYNC_ROUTES {
        let mgr = Arc::clone(&manager);
        sync_routes.insert(
            format!("{method} {path}"),
            Arc::new(move |req| {
                let auth = match authenticate_http_request(mgr.identity(), req, wall_now_ms()) {
                    Ok(a) => a,
                    Err(err) => return auth_err(&err),
                };
                match handler_fn(&mgr, auth, req.clone()) {
                    Ok(resp) => resp,
                    Err(err) => map_err(&err),
                }
            }),
        );
    }
    drop(router.register_base_routes("pi.sessions", sync_routes));
    register_async_pair(router, "POST", SESSIONS_SUBMIT_PATH, Arc::clone(&manager), submit_async);
    register_async_pair(router, "POST", SESSIONS_REMOVE_PATH, manager, remove_async);
}

fn register_async_pair<F, Fut>(
    router: &HttpRouter,
    method: &str,
    path: &str,
    manager: Arc<SessionWorkspaceManager>,
    f: F,
) where
    F: Fn(Arc<SessionWorkspaceManager>, AdmittedHttpRequest) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = RoamHttpResponse> + Send + 'static,
{
    let handler: AsyncRouteHandler = Arc::new(move |req| {
        let m = Arc::clone(&manager);
        Box::pin(f(m, req))
    });
    drop(router.register_async_route("pi.sessions", method, path, Arc::clone(&handler)));
    if let Some(suffix) = path.strip_prefix(BASE_PREFIX) {
        drop(router.register_async_route("pi.sessions", method, &format!("{OLD_BASE_PREFIX}{suffix}"), handler));
    }
}

fn ep_list(
    mgr: &SessionWorkspaceManager,
    auth: AuthSession,
    _req: AdmittedHttpRequest,
) -> Result<RoamHttpResponse, SessionWorkspaceError> {
    let sessions = mgr.list_sessions(&auth)?;
    Ok(RoamHttpResponse::ok_json(&json!({ "sessions": sessions })))
}

fn ep_create(
    mgr: &SessionWorkspaceManager,
    auth: AuthSession,
    req: AdmittedHttpRequest,
) -> Result<RoamHttpResponse, SessionWorkspaceError> {
    let body: CreateSessionInput = parse_body(&req)?;
    let session = mgr.create_session(&auth, body)?;
    Ok(json_status(201, &json!({ "session": session })))
}

fn ep_get_defaults(
    mgr: &SessionWorkspaceManager,
    _auth: AuthSession,
    req: AdmittedHttpRequest,
) -> Result<RoamHttpResponse, SessionWorkspaceError> {
    let scope = query_param(req.query.as_deref(), "scope").unwrap_or_else(|| "global".to_owned());
    serialize_ok(mgr.resolve_defaults(&scope))
}

fn ep_set_defaults(
    mgr: &SessionWorkspaceManager,
    auth: AuthSession,
    req: AdmittedHttpRequest,
) -> Result<RoamHttpResponse, SessionWorkspaceError> {
    let body: SessionDefaults = parse_body(&req)?;
    serialize_ok(mgr.set_defaults(&auth, body))
}

fn ep_get(
    mgr: &SessionWorkspaceManager,
    auth: AuthSession,
    req: AdmittedHttpRequest,
) -> Result<RoamHttpResponse, SessionWorkspaceError> {
    let id = session_id_from_path(&req.path)?;
    let limit = query_param(req.query.as_deref(), "limit").and_then(|s| s.parse::<usize>().ok());
    serialize_ok(mgr.get_conversation_view(&id, &auth, limit))
}

fn ep_history(
    mgr: &SessionWorkspaceManager,
    auth: AuthSession,
    req: AdmittedHttpRequest,
) -> Result<RoamHttpResponse, SessionWorkspaceError> {
    let id = session_id_from_path(&req.path)?;
    let before = query_param(req.query.as_deref(), "before").and_then(|s| s.parse::<u64>().ok());
    let limit = query_param(req.query.as_deref(), "limit").and_then(|s| s.parse::<usize>().ok());
    let branch = query_param(req.query.as_deref(), "branch");
    serialize_ok(mgr.paged_history(&id, &auth, branch.as_deref(), before, limit))
}

fn ep_resume(
    mgr: &SessionWorkspaceManager,
    auth: AuthSession,
    req: AdmittedHttpRequest,
) -> Result<RoamHttpResponse, SessionWorkspaceError> {
    let id = session_id_from_path(&req.path)?;
    serialize_ok(mgr.resume_session(&id, &auth))
}

fn ep_fork(
    mgr: &SessionWorkspaceManager,
    auth: AuthSession,
    req: AdmittedHttpRequest,
) -> Result<RoamHttpResponse, SessionWorkspaceError> {
    let id = session_id_from_path(&req.path)?;
    let body: ForkSessionInput = if req.body.is_empty() {
        ForkSessionInput::default()
    } else {
        parse_body(&req)?
    };
    let forked = mgr.fork_session(&id, &auth, body)?;
    Ok(json_status(201, &json!({ "session": forked })))
}

fn ep_queue(
    mgr: &SessionWorkspaceManager,
    auth: AuthSession,
    req: AdmittedHttpRequest,
) -> Result<RoamHttpResponse, SessionWorkspaceError> {
    let id = session_id_from_path(&req.path)?;
    let view = mgr.get_conversation_view(&id, &auth, Some(1))?;
    Ok(RoamHttpResponse::ok_json(
        &json!({ "sessionId": id, "queue": view.queue }),
    ))
}

fn ep_cancel(
    mgr: &SessionWorkspaceManager,
    auth: AuthSession,
    req: AdmittedHttpRequest,
) -> Result<RoamHttpResponse, SessionWorkspaceError> {
    let id = session_id_from_path(&req.path)?;
    let reason = if req.body.is_empty() {
        "user_cancel".to_owned()
    } else {
        parse_body::<CancelBody>(&req)?
            .reason
            .unwrap_or_else(|| "user_cancel".to_owned())
    };
    let turn_id = mgr.cancel_turn(&id, &auth, &reason)?;
    Ok(RoamHttpResponse::ok_json(
        &json!({ "sessionId": id, "cancelledTurnId": turn_id }),
    ))
}

fn ep_settings(
    mgr: &SessionWorkspaceManager,
    auth: AuthSession,
    req: AdmittedHttpRequest,
) -> Result<RoamHttpResponse, SessionWorkspaceError> {
    let id = session_id_from_path(&req.path)?;
    let body: UpdateSessionSettingsInput = parse_body(&req)?;
    wrap_session(mgr.update_settings(&id, &auth, body))
}

fn ep_rename(
    mgr: &SessionWorkspaceManager,
    auth: AuthSession,
    req: AdmittedHttpRequest,
) -> Result<RoamHttpResponse, SessionWorkspaceError> {
    let id = session_id_from_path(&req.path)?;
    let body: RenameBody = parse_body(&req)?;
    wrap_session(mgr.rename_session(&id, &auth, &body.name))
}

fn ep_archive(
    mgr: &SessionWorkspaceManager,
    auth: AuthSession,
    req: AdmittedHttpRequest,
) -> Result<RoamHttpResponse, SessionWorkspaceError> {
    let id = session_id_from_path(&req.path)?;
    wrap_session(mgr.archive_session(&id, &auth))
}

fn ep_restore(
    mgr: &SessionWorkspaceManager,
    auth: AuthSession,
    req: AdmittedHttpRequest,
) -> Result<RoamHttpResponse, SessionWorkspaceError> {
    let id = session_id_from_path(&req.path)?;
    wrap_session(mgr.restore_session(&id, &auth))
}

fn ep_move(
    mgr: &SessionWorkspaceManager,
    auth: AuthSession,
    req: AdmittedHttpRequest,
) -> Result<RoamHttpResponse, SessionWorkspaceError> {
    let id = session_id_from_path(&req.path)?;
    let body: MoveSessionInput = parse_body(&req)?;
    wrap_session(mgr.move_session(&id, &auth, body))
}

fn ep_holds(
    mgr: &SessionWorkspaceManager,
    auth: AuthSession,
    req: AdmittedHttpRequest,
) -> Result<RoamHttpResponse, SessionWorkspaceError> {
    let id = session_id_from_path(&req.path)?;
    let body: HoldBody = parse_body(&req)?;
    if body.action.as_deref() == Some("release") {
        let hold_id = body
            .hold_id
            .as_deref()
            .ok_or_else(|| SessionWorkspaceError::InvalidInput("holdId required for release".to_owned()))?;
        let released = mgr.release_hold(hold_id)?;
        return Ok(RoamHttpResponse::ok_json(
            &json!({ "released": released, "holdId": hold_id }),
        ));
    }
    let kind = body.kind.as_deref().unwrap_or("agent");
    let label = body.label.as_deref().unwrap_or("lease");
    let hold = mgr.acquire_hold(&id, &auth, kind, label)?;
    Ok(json_status(201, &json!({ "hold": hold })))
}

fn ep_apply(
    mgr: &SessionWorkspaceManager,
    auth: AuthSession,
    req: AdmittedHttpRequest,
) -> Result<RoamHttpResponse, SessionWorkspaceError> {
    let id = session_id_from_path(&req.path)?;
    serialize_ok(mgr.apply_plugin_change(&id, &auth))
}

fn ep_access(
    mgr: &SessionWorkspaceManager,
    auth: AuthSession,
    req: AdmittedHttpRequest,
) -> Result<RoamHttpResponse, SessionWorkspaceError> {
    let id = session_id_from_path(&req.path)?;
    let action = match query_param(req.query.as_deref(), "action").as_deref() {
        Some("subscribe") => SessionAccessAction::Subscribe,
        Some("submit") => SessionAccessAction::Submit,
        Some("apply") => SessionAccessAction::Apply,
        Some("remove") => SessionAccessAction::Remove,
        _ => SessionAccessAction::View,
    };
    serialize_ok(mgr.check_access(&id, &auth, action))
}

async fn submit_async(mgr: Arc<SessionWorkspaceManager>, req: AdmittedHttpRequest) -> RoamHttpResponse {
    let auth = match authenticate_http_request(mgr.identity(), &req, wall_now_ms()) {
        Ok(a) => a,
        Err(err) => return auth_err(&err),
    };
    let id = match session_id_from_path(&req.path) {
        Ok(id) => id,
        Err(err) => return map_err(&err),
    };
    let body: SubmitPromptInput = match parse_body(&req) {
        Ok(b) => b,
        Err(err) => return map_err(&err),
    };
    match serialize_ok(mgr.submit_prompt(&id, &auth, body).await) {
        Ok(resp) => resp,
        Err(err) => map_err(&err),
    }
}

async fn remove_async(mgr: Arc<SessionWorkspaceManager>, req: AdmittedHttpRequest) -> RoamHttpResponse {
    let auth = match authenticate_http_request(mgr.identity(), &req, wall_now_ms()) {
        Ok(a) => a,
        Err(err) => return auth_err(&err),
    };
    let id = match session_id_from_path(&req.path) {
        Ok(id) => id,
        Err(err) => return map_err(&err),
    };
    match serialize_ok(mgr.remove_session(&id, &auth).await) {
        Ok(resp) => resp,
        Err(err) => map_err(&err),
    }
}

fn parse_body<T: DeserializeOwned>(req: &AdmittedHttpRequest) -> Result<T, SessionWorkspaceError> {
    serde_json::from_slice(&req.body)
        .map_err(|err| SessionWorkspaceError::InvalidInput(format!("invalid request body: {err}")))
}

fn session_id_from_path(path: &str) -> Result<String, SessionWorkspaceError> {
    let rest = path
        .strip_prefix("/_pi-roam/sessions/")
        .or_else(|| path.strip_prefix("/_p4/sessions/"))
        .unwrap_or("");
    let seg = rest.split('/').next().unwrap_or("").trim();
    if seg.is_empty() {
        Err(SessionWorkspaceError::InvalidInput(
            "session id missing in path".to_owned(),
        ))
    } else {
        Ok(seg.to_owned())
    }
}

fn query_param(query: Option<&str>, key: &str) -> Option<String> {
    query?.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key && !v.is_empty()).then(|| v.to_owned())
    })
}

fn serialize_ok<T: serde::Serialize>(
    res: Result<T, SessionWorkspaceError>,
) -> Result<RoamHttpResponse, SessionWorkspaceError> {
    let val = res?;
    let json_val =
        serde_json::to_value(&val).map_err(|err| SessionWorkspaceError::Internal(format!("encode response: {err}")))?;
    Ok(RoamHttpResponse::ok_json(&json_val))
}

fn wrap_session(res: Result<SessionRecord, SessionWorkspaceError>) -> Result<RoamHttpResponse, SessionWorkspaceError> {
    res.map(|session| RoamHttpResponse::ok_json(&json!({ "session": session })))
}

fn json_status(status: u16, value: &serde_json::Value) -> RoamHttpResponse {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    RoamHttpResponse::new(status, body).with_header("Content-Type", "application/json; charset=utf-8")
}

fn auth_err(err: &crate::identity::IdentityError) -> RoamHttpResponse {
    json_status(401, &json!({ "error": "unauthorized", "message": err.to_string() }))
}

fn map_err(err: &SessionWorkspaceError) -> RoamHttpResponse {
    json_status(
        err.http_status(),
        &json!({ "error": err.code(), "message": err.to_string() }),
    )
}
