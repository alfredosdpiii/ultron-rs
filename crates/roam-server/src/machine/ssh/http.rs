//! Authenticated HTTP routes for SSH machine configuration, alias parsing, host-key approval,
//! connection lifecycle, and remote stat/bootstrap status under `/_pi-roam/ssh/*` and `/_p4/ssh/*`.

use super::manager::SshMachineManager;
use super::types::{SshError, SshHost, SshKeyRef};
use crate::http::router::{AdmittedHttpRequest, AsyncRouteHandler, HttpRouter, RoamHttpResponse, RouteConflictError};
use crate::identity::http::authenticate_http_request;
use crate::identity::{IdentityStore, wall_now_ms};
use crate::machine::protocol::{LeaseGrant, MachineLeaseId, MachineRequest, MachineResponse};
use roam_core::access::Audience;
use roam_core::id::MachineId;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

pub const SSH_ALIASES_PATH: &str = "/_pi-roam/ssh/aliases";
pub const SSH_HOSTS_PATH: &str = "/_pi-roam/ssh/hosts";
pub const SSH_PROBE_PATH: &str = "/_pi-roam/ssh/probe";
pub const SSH_APPROVE_PATH: &str = "/_pi-roam/ssh/approve";
pub const SSH_CONNECT_PATH: &str = "/_pi-roam/ssh/connect";
pub const SSH_DISCONNECT_PATH: &str = "/_pi-roam/ssh/disconnect";
pub const SSH_RECONNECT_PATH: &str = "/_pi-roam/ssh/reconnect";
pub const SSH_STAT_PATH: &str = "/_pi-roam/ssh/stat";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ParseAliasesBody {
    config_text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostIdBody {
    host_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApproveHostKeyBody {
    host_id: String,
    fingerprint: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DisconnectBody {
    host_id: String,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatBody {
    host_id: String,
    path: String,
    #[serde(default)]
    expected_epoch: Option<u64>,
    #[serde(default)]
    ticks: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfigureHostBody {
    id: String,
    #[serde(default)]
    alias: Option<String>,
    user: String,
    host: String,
    #[serde(default = "default_ssh_port")]
    port: u16,
    #[serde(default)]
    jump_host: Option<String>,
    #[serde(default)]
    key_ref: Option<SshKeyRef>,
}

fn default_ssh_port() -> u16 {
    22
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

fn map_ssh_error(err: SshError) -> RoamHttpResponse {
    let (status, code) = match &err {
        SshError::HostNotFound { .. } => (404, "host_not_found"),
        SshError::InvalidConfig { .. } | SshError::JumpHostInvalid { .. } => (400, "invalid_config"),
        SshError::UnapprovedHostKey { .. } => (403, "unapproved_host_key"),
        SshError::HostKeyMismatch { .. } => (409, "host_key_mismatch"),
        SshError::Disconnected { .. } => (503, "ssh_disconnected"),
        SshError::EncryptedKeyNeedsPassphrase { .. } => (400, "encrypted_key_needs_passphrase"),
        SshError::AuthDenied { .. } => (403, "auth_denied"),
        SshError::MissingRemoteBinary { .. } => (502, "missing_remote_binary"),
        SshError::IncompatibleDaemonVersion { .. } => (426, "incompatible_daemon_version"),
        SshError::BootstrapInterrupted { .. } => (502, "bootstrap_interrupted"),
        SshError::StaleReconnectEpoch { .. } => (409, "stale_reconnect_epoch"),
        SshError::WorkRuleDenied { .. } | SshError::ProtectedPath { .. } => (403, "work_rule_denied"),
        SshError::Transport { .. } => (503, "transport_error"),
        SshError::Machine { .. } => (400, "machine_error"),
    };
    json_error(status, code, &err.to_string())
}

fn parse_body<T: for<'de> Deserialize<'de>>(req: &AdmittedHttpRequest) -> Result<T, RoamHttpResponse> {
    serde_json::from_slice(&req.body).map_err(|err| json_error(400, "invalid_json", &err.to_string()))
}

fn parse_machine_id(raw: &str) -> Result<MachineId, RoamHttpResponse> {
    MachineId::try_from(raw).map_err(|err| json_error(400, "invalid_host_id", &err.to_string()))
}

fn async_route<F, Fut>(identity: &Arc<IdentityStore>, manager: &Arc<SshMachineManager>, handler: F) -> AsyncRouteHandler
where
    F: Fn(Arc<IdentityStore>, Arc<SshMachineManager>, AdmittedHttpRequest) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = RoamHttpResponse> + Send + 'static,
{
    let id = Arc::clone(identity);
    let mgr = Arc::clone(manager);
    Arc::new(move |req| -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>> {
        Box::pin(handler(Arc::clone(&id), Arc::clone(&mgr), req))
    })
}

/// Registers `/_pi-roam/ssh/*` routes (and automatic `/_p4/ssh/*` mirrors) on `router`.
pub fn register_ssh_routes(
    router: &HttpRouter,
    identity: Arc<IdentityStore>,
    manager: Arc<SshMachineManager>,
) -> Result<(), RouteConflictError> {
    let mut routes: BTreeMap<String, AsyncRouteHandler> = BTreeMap::new();
    routes.insert(
        format!("POST {SSH_ALIASES_PATH}"),
        async_route(&identity, &manager, handle_parse_aliases),
    );
    routes.insert(
        format!("GET {SSH_HOSTS_PATH}"),
        async_route(&identity, &manager, handle_list_hosts),
    );
    routes.insert(
        format!("POST {SSH_HOSTS_PATH}"),
        async_route(&identity, &manager, handle_configure_host),
    );
    routes.insert(
        format!("POST {SSH_PROBE_PATH}"),
        async_route(&identity, &manager, handle_probe_host),
    );
    routes.insert(
        format!("POST {SSH_APPROVE_PATH}"),
        async_route(&identity, &manager, handle_approve_host),
    );
    routes.insert(
        format!("POST {SSH_CONNECT_PATH}"),
        async_route(&identity, &manager, handle_connect_host),
    );
    routes.insert(
        format!("POST {SSH_DISCONNECT_PATH}"),
        async_route(&identity, &manager, handle_disconnect_host),
    );
    routes.insert(
        format!("POST {SSH_RECONNECT_PATH}"),
        async_route(&identity, &manager, handle_reconnect_host),
    );
    routes.insert(
        format!("POST {SSH_STAT_PATH}"),
        async_route(&identity, &manager, handle_stat_host),
    );
    router.register_base_async_routes("pi.ssh", routes)
}

async fn handle_parse_aliases(
    identity: Arc<IdentityStore>,
    manager: Arc<SshMachineManager>,
    req: AdmittedHttpRequest,
) -> RoamHttpResponse {
    if let Err(err) = authenticate_http_request(&identity, &req, wall_now_ms()) {
        return json_error(401, "unauthorized", &err.to_string());
    }
    let body: ParseAliasesBody = match parse_body(&req) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let aliases = manager.parse_owner_aliases(&body.config_text);
    json_response(200, &json!({ "aliases": aliases }))
}

async fn handle_list_hosts(
    identity: Arc<IdentityStore>,
    manager: Arc<SshMachineManager>,
    req: AdmittedHttpRequest,
) -> RoamHttpResponse {
    if let Err(err) = authenticate_http_request(&identity, &req, wall_now_ms()) {
        return json_error(401, "unauthorized", &err.to_string());
    }
    let hosts = manager.list_hosts();
    json_response(200, &json!({ "hosts": hosts }))
}

async fn handle_configure_host(
    identity: Arc<IdentityStore>,
    manager: Arc<SshMachineManager>,
    req: AdmittedHttpRequest,
) -> RoamHttpResponse {
    if let Err(err) = authenticate_http_request(&identity, &req, wall_now_ms()) {
        return json_error(401, "unauthorized", &err.to_string());
    }
    let body: ConfigureHostBody = match parse_body(&req) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let id = match parse_machine_id(&body.id) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let mut host = SshHost::new(id, body.user, body.host, body.port);
    host.alias = body.alias;
    host.jump_host = body.jump_host;
    host.key_ref = body.key_ref;
    if let Err(err) = super::config::build_ssh_command_args(&host) {
        return map_ssh_error(err);
    }
    if let Ok(existing) = manager.get_host(&host.id) {
        return json_response(200, &json!({ "host": existing, "configured": true }));
    }
    json_response(200, &json!({ "host": host, "configured": false }))
}

async fn handle_probe_host(
    identity: Arc<IdentityStore>,
    manager: Arc<SshMachineManager>,
    req: AdmittedHttpRequest,
) -> RoamHttpResponse {
    if let Err(err) = authenticate_http_request(&identity, &req, wall_now_ms()) {
        return json_error(401, "unauthorized", &err.to_string());
    }
    let body: HostIdBody = match parse_body(&req) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let id = match parse_machine_id(&body.host_id) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    match manager.probe_host(&id) {
        Ok(probe) => json_response(200, &json!({ "probe": probe })),
        Err(err) => map_ssh_error(err),
    }
}

async fn handle_approve_host(
    identity: Arc<IdentityStore>,
    manager: Arc<SshMachineManager>,
    req: AdmittedHttpRequest,
) -> RoamHttpResponse {
    let now = wall_now_ms();
    let session = match authenticate_http_request(&identity, &req, now) {
        Ok(s) => s,
        Err(err) => return json_error(401, "unauthorized", &err.to_string()),
    };
    let body: ApproveHostKeyBody = match parse_body(&req) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let id = match parse_machine_id(&body.host_id) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    match manager.approve_host_key(&id, &body.fingerprint, &session.person_id, now) {
        Ok(host) => json_response(200, &json!({ "host": host })),
        Err(err) => map_ssh_error(err),
    }
}

async fn handle_connect_host(
    identity: Arc<IdentityStore>,
    manager: Arc<SshMachineManager>,
    req: AdmittedHttpRequest,
) -> RoamHttpResponse {
    if let Err(err) = authenticate_http_request(&identity, &req, wall_now_ms()) {
        return json_error(401, "unauthorized", &err.to_string());
    }
    let body: HostIdBody = match parse_body(&req) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let id = match parse_machine_id(&body.host_id) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    match manager.connect(&id).await {
        Ok(boot) => json_response(200, &json!({ "bootstrap": boot })),
        Err(err) => map_ssh_error(err),
    }
}

async fn handle_disconnect_host(
    identity: Arc<IdentityStore>,
    manager: Arc<SshMachineManager>,
    req: AdmittedHttpRequest,
) -> RoamHttpResponse {
    if let Err(err) = authenticate_http_request(&identity, &req, wall_now_ms()) {
        return json_error(401, "unauthorized", &err.to_string());
    }
    let body: DisconnectBody = match parse_body(&req) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let id = match parse_machine_id(&body.host_id) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let reason = body.reason.as_deref().unwrap_or("operator disconnected");
    match manager.disconnect(&id, reason) {
        Ok(host) => json_response(200, &json!({ "host": host })),
        Err(err) => map_ssh_error(err),
    }
}

async fn handle_reconnect_host(
    identity: Arc<IdentityStore>,
    manager: Arc<SshMachineManager>,
    req: AdmittedHttpRequest,
) -> RoamHttpResponse {
    if let Err(err) = authenticate_http_request(&identity, &req, wall_now_ms()) {
        return json_error(401, "unauthorized", &err.to_string());
    }
    let body: HostIdBody = match parse_body(&req) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let id = match parse_machine_id(&body.host_id) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    match manager.reconnect(&id).await {
        Ok(boot) => json_response(200, &json!({ "bootstrap": boot })),
        Err(err) => map_ssh_error(err),
    }
}

async fn handle_stat_host(
    identity: Arc<IdentityStore>,
    manager: Arc<SshMachineManager>,
    req: AdmittedHttpRequest,
) -> RoamHttpResponse {
    let session = match authenticate_http_request(&identity, &req, wall_now_ms()) {
        Ok(s) => s,
        Err(err) => return json_error(401, "unauthorized", &err.to_string()),
    };
    let body: StatBody = match parse_body(&req) {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let id = match parse_machine_id(&body.host_id) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let grant = LeaseGrant {
        lease_id: MachineLeaseId(format!("http-{}", session.person_id)),
        audience: Audience::People,
        ticks: body.ticks.unwrap_or_else(|| vec!["read".to_owned(), "use".to_owned()]),
    };
    let stat_req = MachineRequest::Stat {
        lease_id: grant.lease_id.clone(),
        path: body.path,
    };
    match manager
        .execute_machine_op(&id, body.expected_epoch, &grant, stat_req)
        .await
    {
        Ok(MachineResponse::Stat { entry }) => {
            let host = manager.get_host(&id).ok();
            json_response(200, &json!({ "entry": entry, "host": host }))
        }
        Ok(other) => json_error(500, "unexpected_response", &format!("{other:?}")),
        Err(err) => map_ssh_error(err),
    }
}
