//! Authenticated HTTP routes for MCP server discovery, configuration, refresh,
//! tool invocation, and live credential/config revocation under `/_pi-roam/mcp/*` and `/_p4/mcp/*`.

use super::manager::McpManager;
use super::types::{McpError, McpServerConfig, McpToolCallRequest};
use crate::http::router::{AdmittedHttpRequest, AsyncRouteHandler, HttpRouter, RoamHttpResponse, RouteConflictError};
use crate::identity::http::authenticate_http_request;
use crate::identity::{IdentityStore, wall_now_ms};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

pub const MCP_SERVERS_PATH: &str = "/_pi-roam/mcp/servers";
pub const MCP_REMOVE_PATH: &str = "/_pi-roam/mcp/remove";
pub const MCP_TOOLS_PATH: &str = "/_pi-roam/mcp/tools";
pub const MCP_REFRESH_PATH: &str = "/_pi-roam/mcp/refresh";
pub const MCP_CALL_PATH: &str = "/_pi-roam/mcp/call";
pub const MCP_REVOKE_PATH: &str = "/_pi-roam/mcp/revoke";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfigureServerBody {
    config: McpServerConfig,
    #[serde(default = "default_true")]
    trusted: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServerIdBody {
    server_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RevokeBody {
    #[serde(default)]
    credential_id: Option<String>,
    #[serde(default)]
    server_id: Option<String>,
}

fn json_response(status: u16, body: &Value) -> RoamHttpResponse {
    let bytes = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    RoamHttpResponse::new(status, bytes)
        .with_header("Content-Type", "application/json; charset=utf-8")
        .with_header("Cache-Control", "no-store")
        .with_header("X-Content-Type-Options", "nosniff")
}

fn json_error(status: u16, code: &str, message: &str) -> RoamHttpResponse {
    json_response(status, &json!({ "error": code, "message": message }))
}

fn map_mcp_error(err: McpError) -> RoamHttpResponse {
    json_error(err.http_status(), err.code_str(), &err.to_string())
}

fn parse_body<T: for<'de> Deserialize<'de>>(req: &AdmittedHttpRequest) -> Result<T, RoamHttpResponse> {
    serde_json::from_slice(&req.body).map_err(|err| json_error(400, "invalid_json", &err.to_string()))
}

fn async_route<F, Fut>(identity: &Arc<IdentityStore>, manager: &Arc<McpManager>, handler: F) -> AsyncRouteHandler
where
    F: Fn(Arc<IdentityStore>, Arc<McpManager>, AdmittedHttpRequest) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = RoamHttpResponse> + Send + 'static,
{
    let id = Arc::clone(identity);
    let mgr = Arc::clone(manager);
    Arc::new(move |req| -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>> {
        Box::pin(handler(Arc::clone(&id), Arc::clone(&mgr), req))
    })
}

/// Registers `/_pi-roam/mcp/*` routes (and automatic `/_p4/mcp/*` mirrors) on `router`.
pub fn register_mcp_routes(
    router: &HttpRouter,
    identity: Arc<IdentityStore>,
    manager: Arc<McpManager>,
) -> Result<(), RouteConflictError> {
    let mut routes: BTreeMap<String, AsyncRouteHandler> = BTreeMap::new();
    routes.insert(
        format!("GET {MCP_SERVERS_PATH}"),
        async_route(&identity, &manager, handle_list_servers),
    );
    routes.insert(
        format!("POST {MCP_SERVERS_PATH}"),
        async_route(&identity, &manager, handle_configure_server),
    );
    routes.insert(
        format!("POST {MCP_REMOVE_PATH}"),
        async_route(&identity, &manager, handle_remove_server),
    );
    routes.insert(
        format!("GET {MCP_TOOLS_PATH}"),
        async_route(&identity, &manager, handle_list_tools),
    );
    routes.insert(
        format!("POST {MCP_REFRESH_PATH}"),
        async_route(&identity, &manager, handle_refresh_server),
    );
    routes.insert(
        format!("POST {MCP_CALL_PATH}"),
        async_route(&identity, &manager, handle_call_tool),
    );
    routes.insert(
        format!("POST {MCP_REVOKE_PATH}"),
        async_route(&identity, &manager, handle_revoke),
    );
    router.register_base_async_routes("pi.mcp", routes)
}

async fn handle_list_servers(
    identity: Arc<IdentityStore>,
    manager: Arc<McpManager>,
    req: AdmittedHttpRequest,
) -> RoamHttpResponse {
    if let Err(err) = authenticate_http_request(&identity, &req, wall_now_ms()) {
        return json_error(401, "unauthorized", &err.to_string());
    }
    json_response(
        200,
        &json!({
            "configEpoch": manager.config_epoch(),
            "servers": manager.list_servers(),
        }),
    )
}

async fn handle_configure_server(
    identity: Arc<IdentityStore>,
    manager: Arc<McpManager>,
    req: AdmittedHttpRequest,
) -> RoamHttpResponse {
    if let Err(err) = authenticate_http_request(&identity, &req, wall_now_ms()) {
        return json_error(401, "unauthorized", &err.to_string());
    }
    let body: ConfigureServerBody = match parse_body(&req) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    match manager.upsert_configured_thing(body.config, body.trusted).await {
        Ok(epoch) => json_response(200, &json!({ "configEpoch": epoch })),
        Err(err) => map_mcp_error(err),
    }
}

async fn handle_remove_server(
    identity: Arc<IdentityStore>,
    manager: Arc<McpManager>,
    req: AdmittedHttpRequest,
) -> RoamHttpResponse {
    if let Err(err) = authenticate_http_request(&identity, &req, wall_now_ms()) {
        return json_error(401, "unauthorized", &err.to_string());
    }
    let body: ServerIdBody = match parse_body(&req) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    match manager.remove_configured_thing(&body.server_id).await {
        Ok(removed) => json_response(
            200,
            &json!({ "removed": removed, "configEpoch": manager.config_epoch() }),
        ),
        Err(err) => map_mcp_error(err),
    }
}

async fn handle_list_tools(
    identity: Arc<IdentityStore>,
    manager: Arc<McpManager>,
    req: AdmittedHttpRequest,
) -> RoamHttpResponse {
    let now_ms = wall_now_ms();
    if let Err(err) = authenticate_http_request(&identity, &req, now_ms) {
        return json_error(401, "unauthorized", &err.to_string());
    }
    let tools = manager.discover_tools_warm(now_ms);
    json_response(
        200,
        &json!({
            "configEpoch": manager.config_epoch(),
            "tools": tools,
        }),
    )
}

async fn handle_refresh_server(
    identity: Arc<IdentityStore>,
    manager: Arc<McpManager>,
    req: AdmittedHttpRequest,
) -> RoamHttpResponse {
    let now_ms = wall_now_ms();
    if let Err(err) = authenticate_http_request(&identity, &req, now_ms) {
        return json_error(401, "unauthorized", &err.to_string());
    }
    let body: ServerIdBody = match parse_body(&req) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    match manager.refresh_server(&body.server_id, now_ms).await {
        Ok(report) => json_response(200, &json!({ "report": report })),
        Err(err) => map_mcp_error(err),
    }
}

async fn handle_call_tool(
    identity: Arc<IdentityStore>,
    manager: Arc<McpManager>,
    req: AdmittedHttpRequest,
) -> RoamHttpResponse {
    let now_ms = wall_now_ms();
    if let Err(err) = authenticate_http_request(&identity, &req, now_ms) {
        return json_error(401, "unauthorized", &err.to_string());
    }
    let body: McpToolCallRequest = match parse_body(&req) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    match manager.call_tool(body, now_ms).await {
        Ok(result) => json_response(200, &json!({ "result": result })),
        Err(err) => map_mcp_error(err),
    }
}

async fn handle_revoke(
    identity: Arc<IdentityStore>,
    manager: Arc<McpManager>,
    req: AdmittedHttpRequest,
) -> RoamHttpResponse {
    if let Err(err) = authenticate_http_request(&identity, &req, wall_now_ms()) {
        return json_error(401, "unauthorized", &err.to_string());
    }
    let body: RevokeBody = match parse_body(&req) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let mut revoked_servers = 0usize;
    if let Some(cred_id) = body.credential_id.as_deref() {
        match manager.revoke_credential(cred_id).await {
            Ok(n) => revoked_servers += n,
            Err(err) => return map_mcp_error(err),
        }
    }
    if let Some(server_id) = body.server_id.as_deref() {
        manager.shutdown_server(server_id).await;
    }
    json_response(
        200,
        &json!({
            "revokedServers": revoked_servers,
            "configEpoch": manager.config_epoch(),
        }),
    )
}
