//! Authenticated HTTP routes for inter-agent messaging under
//! `/_pi-roam/agent-network/*` mirrored under `/_p4/agent-network/*`.

use super::manager::AgentBrokerManager;
use super::types::{
    AgentBrokerError, LeaveNetworkRequest, RegisterSessionRequest, ReplyMessageRequest, SendMessageRequest,
    StopAgentRequest, UpdateInboxRequest,
};
use crate::http::router::{
    AdmittedHttpRequest, AsyncRouteHandler, BASE_PREFIX, HttpRouter, OLD_BASE_PREFIX, RoamHttpResponse,
};
use crate::identity::http::authenticate_http_request;
use crate::identity::{IdentityStore, wall_now_ms};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::sync::Arc;

pub const AGENT_NETWORK_REGISTER_PATH: &str = "/_pi-roam/agent-network/register";
pub const AGENT_NETWORK_LEAVE_PATH: &str = "/_pi-roam/agent-network/leave";
pub const AGENT_NETWORK_PEERS_PATH: &str = "/_pi-roam/agent-network/peers";
pub const AGENT_NETWORK_INBOX_PATH: &str = "/_pi-roam/agent-network/inbox";
pub const AGENT_NETWORK_MESSAGE_PATH: &str = "/_pi-roam/agent-network/message";
pub const AGENT_NETWORK_ASK_PATH: &str = "/_pi-roam/agent-network/ask";
pub const AGENT_NETWORK_REPLY_PATH: &str = "/_pi-roam/agent-network/reply";
pub const AGENT_NETWORK_STOP_PATH: &str = "/_pi-roam/agent-network/stop";
pub const AGENT_NETWORK_MESSAGES_PATH: &str = "/_pi-roam/agent-network/messages";
pub const AGENT_NETWORK_STATUS_PATH: &str = "/_pi-roam/agent-network/status";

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

fn map_error(err: &AgentBrokerError) -> RoamHttpResponse {
    json_error(err.http_status(), err.code(), &err.to_string())
}

fn require_auth(req: &AdmittedHttpRequest, identity: &Arc<IdentityStore>) -> Result<String, RoamHttpResponse> {
    authenticate_http_request(identity, req, wall_now_ms())
        .map(|auth| auth.person_id)
        .map_err(|err| json_error(401, "unauthorized", &err.to_string()))
}

fn parse_body<T: DeserializeOwned>(req: &AdmittedHttpRequest) -> Result<T, RoamHttpResponse> {
    serde_json::from_slice(&req.body).map_err(|err| json_error(400, "invalid_json", &err.to_string()))
}

fn query_param(query: Option<&str>, key: &str) -> Option<String> {
    query?.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key && !v.is_empty()).then(|| v.to_owned())
    })
}

fn register_mirrored(router: &HttpRouter, method: &str, primary_path: &str, handler: AsyncRouteHandler) {
    let _primary = router.register_async_route("pi.agent-to-agent", method, primary_path, Arc::clone(&handler));
    if let Some(suffix) = primary_path.strip_prefix(BASE_PREFIX) {
        let compat_path = format!("{OLD_BASE_PREFIX}{suffix}");
        let _compat = router.register_async_route("pi.agent-to-agent", method, &compat_path, handler);
    }
}

fn wrap<F, Fut>(mgr: &Arc<AgentBrokerManager>, id: &Arc<IdentityStore>, f: F) -> AsyncRouteHandler
where
    F: Fn(AdmittedHttpRequest, Arc<AgentBrokerManager>, Arc<IdentityStore>) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = RoamHttpResponse> + Send + 'static,
{
    let mgr = Arc::clone(mgr);
    let id = Arc::clone(id);
    Arc::new(move |req| Box::pin(f(req, Arc::clone(&mgr), Arc::clone(&id))))
}

async fn handle_register(
    req: AdmittedHttpRequest,
    mgr: Arc<AgentBrokerManager>,
    id: Arc<IdentityStore>,
) -> RoamHttpResponse {
    if let Err(resp) = require_auth(&req, &id) {
        return resp;
    }
    let body: RegisterSessionRequest = match parse_body(&req) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    match mgr.register_session(body) {
        Ok(session) => ok_json(&json!({ "ok": true, "session": session })),
        Err(err) => map_error(&err),
    }
}

async fn handle_leave(
    req: AdmittedHttpRequest,
    mgr: Arc<AgentBrokerManager>,
    id: Arc<IdentityStore>,
) -> RoamHttpResponse {
    if let Err(resp) = require_auth(&req, &id) {
        return resp;
    }
    let body: LeaveNetworkRequest = match parse_body(&req) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    match mgr.leave_network(&body.session_id, &body.network_id) {
        Ok(blocked) => ok_json(&json!({ "ok": true, "blockedMessages": blocked })),
        Err(err) => map_error(&err),
    }
}

async fn handle_peers(
    req: AdmittedHttpRequest,
    mgr: Arc<AgentBrokerManager>,
    id: Arc<IdentityStore>,
) -> RoamHttpResponse {
    if let Err(resp) = require_auth(&req, &id) {
        return resp;
    }
    let Some(session_id) = query_param(req.query.as_deref(), "sessionId") else {
        return json_error(400, "invalid_request", "sessionId query parameter is required");
    };
    match mgr.list_peers(&session_id) {
        Ok(peers) => ok_json(&json!({ "ok": true, "result": peers })),
        Err(err) => map_error(&err),
    }
}

async fn handle_inbox(
    req: AdmittedHttpRequest,
    mgr: Arc<AgentBrokerManager>,
    id: Arc<IdentityStore>,
) -> RoamHttpResponse {
    if let Err(resp) = require_auth(&req, &id) {
        return resp;
    }
    let body: UpdateInboxRequest = match parse_body(&req) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    match mgr.set_inbox(body).await {
        Ok((inbox, released)) => ok_json(&json!({ "ok": true, "inbox": inbox, "releasedMessages": released })),
        Err(err) => map_error(&err),
    }
}

async fn handle_message(
    req: AdmittedHttpRequest,
    mgr: Arc<AgentBrokerManager>,
    id: Arc<IdentityStore>,
) -> RoamHttpResponse {
    if let Err(resp) = require_auth(&req, &id) {
        return resp;
    }
    let body: SendMessageRequest = match parse_body(&req) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    match mgr.send_message(body).await {
        Ok(message) => ok_json(&json!({ "ok": true, "message": message })),
        Err(err) => map_error(&err),
    }
}

async fn handle_ask(
    req: AdmittedHttpRequest,
    mgr: Arc<AgentBrokerManager>,
    id: Arc<IdentityStore>,
) -> RoamHttpResponse {
    if let Err(resp) = require_auth(&req, &id) {
        return resp;
    }
    let body: SendMessageRequest = match parse_body(&req) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    match mgr.ask(body).await {
        Ok(message) => ok_json(&json!({ "ok": true, "message": message })),
        Err(err) => map_error(&err),
    }
}

async fn handle_reply(
    req: AdmittedHttpRequest,
    mgr: Arc<AgentBrokerManager>,
    id: Arc<IdentityStore>,
) -> RoamHttpResponse {
    if let Err(resp) = require_auth(&req, &id) {
        return resp;
    }
    let body: ReplyMessageRequest = match parse_body(&req) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    match mgr.reply(body).await {
        Ok(message) => ok_json(&json!({ "ok": true, "message": message })),
        Err(err) => map_error(&err),
    }
}

async fn handle_stop(
    req: AdmittedHttpRequest,
    mgr: Arc<AgentBrokerManager>,
    id: Arc<IdentityStore>,
) -> RoamHttpResponse {
    if let Err(resp) = require_auth(&req, &id) {
        return resp;
    }
    let body: StopAgentRequest = match parse_body(&req) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    match mgr.stop_agent(body).await {
        Ok(result) => ok_json(&json!({ "ok": true, "result": result })),
        Err(err) => map_error(&err),
    }
}

async fn handle_messages(
    req: AdmittedHttpRequest,
    mgr: Arc<AgentBrokerManager>,
    id: Arc<IdentityStore>,
) -> RoamHttpResponse {
    if let Err(resp) = require_auth(&req, &id) {
        return resp;
    }
    let session_id = query_param(req.query.as_deref(), "sessionId");
    match mgr.list_messages(session_id.as_deref()) {
        Ok(messages) => ok_json(&json!({ "ok": true, "messages": messages })),
        Err(err) => map_error(&err),
    }
}

async fn handle_status(
    req: AdmittedHttpRequest,
    mgr: Arc<AgentBrokerManager>,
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

pub fn register_agent_network_routes(
    router: &HttpRouter,
    manager: Arc<AgentBrokerManager>,
    identity: Arc<IdentityStore>,
) {
    register_mirrored(
        router,
        "POST",
        AGENT_NETWORK_REGISTER_PATH,
        wrap(&manager, &identity, handle_register),
    );
    register_mirrored(
        router,
        "POST",
        AGENT_NETWORK_LEAVE_PATH,
        wrap(&manager, &identity, handle_leave),
    );
    register_mirrored(
        router,
        "GET",
        AGENT_NETWORK_PEERS_PATH,
        wrap(&manager, &identity, handle_peers),
    );
    register_mirrored(
        router,
        "POST",
        AGENT_NETWORK_INBOX_PATH,
        wrap(&manager, &identity, handle_inbox),
    );
    register_mirrored(
        router,
        "POST",
        AGENT_NETWORK_MESSAGE_PATH,
        wrap(&manager, &identity, handle_message),
    );
    register_mirrored(
        router,
        "POST",
        AGENT_NETWORK_ASK_PATH,
        wrap(&manager, &identity, handle_ask),
    );
    register_mirrored(
        router,
        "POST",
        AGENT_NETWORK_REPLY_PATH,
        wrap(&manager, &identity, handle_reply),
    );
    register_mirrored(
        router,
        "POST",
        AGENT_NETWORK_STOP_PATH,
        wrap(&manager, &identity, handle_stop),
    );
    register_mirrored(
        router,
        "GET",
        AGENT_NETWORK_MESSAGES_PATH,
        wrap(&manager, &identity, handle_messages),
    );
    register_mirrored(
        router,
        "GET",
        AGENT_NETWORK_STATUS_PATH,
        wrap(&manager, &identity, handle_status),
    );
}
