//! Authenticated HTTP routes (`/_ultron-roam/radius/*`
//! and local control socket command dispatch (`radius.*`).

use crate::forward::types::ForwardVisibility;
use crate::http::router::{
    AdmittedHttpRequest, AsyncRouteHandler, HttpRouter, RoamHttpResponse, RouteConflictError, RouteHandler,
};
use crate::identity::{IdentityStore, wall_now_ms};
use crate::local::LocalAnswer;
use crate::radius::RadiusService;
use crate::radius::account::{CallbackCompletion, RadiusError, RemotePrincipal, ShareMode};
use crate::radius::services::{
    GatewayMcpCallRequest, GatewayModelCallRequest, RadiusServiceError, RemoteAccessPolicy, RemoteFileOp,
    SessionExecutionContext,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

pub const RADIUS_STATUS_PATH: &str = "/_ultron-roam/radius/status";
pub const RADIUS_LOGIN_START_PATH: &str = "/_ultron-roam/radius/login/start";
pub const RADIUS_LOGIN_CALLBACK_PATH: &str = "/_ultron-roam/radius/login/callback";
pub const RADIUS_INSTALLATION_PATH: &str = "/_ultron-roam/radius/installation";
pub const RADIUS_ADDRESSES_PATH: &str = "/_ultron-roam/radius/addresses";
pub const RADIUS_INVITE_ADMIT_PATH: &str = "/_ultron-roam/radius/invites/admit";
pub const RADIUS_INVITE_REVOKE_PATH: &str = "/_ultron-roam/radius/invites/revoke";
pub const RADIUS_RELAY_CONNECT_PATH: &str = "/_ultron-roam/radius/relay/connect";
pub const RADIUS_RELAY_DISCONNECT_PATH: &str = "/_ultron-roam/radius/relay/disconnect";
pub const RADIUS_LOGOUT_PATH: &str = "/_ultron-roam/radius/logout";
pub const RADIUS_REMOTE_AUTHORIZE_PATH: &str = "/_ultron-roam/radius/remote/authorize";
pub const RADIUS_SERVICES_CATALOG_PATH: &str = "/_ultron-roam/radius/services/catalog";
pub const RADIUS_SERVICES_BILLING_PATH: &str = "/_ultron-roam/radius/services/billing";
pub const RADIUS_SERVICES_POLICY_PATH: &str = "/_ultron-roam/radius/services/policy";
pub const RADIUS_SERVICES_MACHINE_SELECT_PATH: &str = "/_ultron-roam/radius/services/machine/select";
pub const RADIUS_SERVICES_MACHINE_ALLOCATE_PATH: &str = "/_ultron-roam/radius/services/machine/allocate";
pub const RADIUS_SERVICES_MACHINE_ATTACH_PATH: &str = "/_ultron-roam/radius/services/machine/attach";
pub const RADIUS_SERVICES_MACHINE_SUSPEND_PATH: &str = "/_ultron-roam/radius/services/machine/suspend";
pub const RADIUS_SERVICES_MACHINE_DELETE_PATH: &str = "/_ultron-roam/radius/services/machine/delete";
pub const RADIUS_SERVICES_FILES_OP_PATH: &str = "/_ultron-roam/radius/services/files/op";
pub const RADIUS_SERVICES_MODELS_CALL_PATH: &str = "/_ultron-roam/radius/services/models/call";
pub const RADIUS_SERVICES_MCP_CALL_PATH: &str = "/_ultron-roam/radius/services/mcp/call";
pub const RADIUS_SERVICES_TERMINALS_RECONNECT_PATH: &str = "/_ultron-roam/radius/services/terminals/reconnect";
pub const RADIUS_SERVICES_FORWARDS_OPEN_PATH: &str = "/_ultron-roam/radius/services/forwards/open";
pub const RADIUS_SERVICES_FORWARDS_WITHDRAW_PATH: &str = "/_ultron-roam/radius/services/forwards/withdraw";
pub const RADIUS_SERVICES_TEARDOWN_PATH: &str = "/_ultron-roam/radius/services/teardown";

type RadiusRouteFn = fn(&Arc<RadiusService>, &AdmittedHttpRequest) -> Result<Value, RadiusError>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartLoginBody {
    #[serde(default)]
    gateway_url: Option<String>,
    device_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SelectInstallationBody {
    installation_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetAddressesBody {
    addresses: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegisterInviteBody {
    invite_id: String,
    token: String,
    installation_id: String,
    share_mode: ShareMode,
    expires_at_ms: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdmitInviteBody {
    token: String,
    installation_id: String,
    principal: RemotePrincipal,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RevokeInviteBody {
    token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteAuthorizeBody {
    installation_id: String,
    address: String,
    principal: RemotePrincipal,
}

const ROUTE_TABLE: &[(&str, &str, RadiusRouteFn)] = &[
    ("GET", RADIUS_STATUS_PATH, http_status),
    ("POST", RADIUS_LOGIN_START_PATH, http_login_start),
    ("POST", RADIUS_LOGIN_CALLBACK_PATH, http_login_callback),
    ("POST", RADIUS_INSTALLATION_PATH, http_select_installation),
    ("GET", RADIUS_ADDRESSES_PATH, http_get_addresses),
    ("POST", RADIUS_ADDRESSES_PATH, http_set_addresses),
    ("POST", RADIUS_INVITE_ADMIT_PATH, http_admit_invite),
    ("POST", RADIUS_INVITE_REVOKE_PATH, http_revoke_invite),
    ("POST", RADIUS_RELAY_CONNECT_PATH, http_relay_connect),
    ("POST", RADIUS_RELAY_DISCONNECT_PATH, http_relay_disconnect),
    ("POST", RADIUS_LOGOUT_PATH, http_logout),
    ("POST", RADIUS_REMOTE_AUTHORIZE_PATH, http_remote_authorize),
];

pub fn register_radius_routes(
    router: &HttpRouter,
    identity: Arc<IdentityStore>,
    service: Arc<RadiusService>,
) -> Result<(), RouteConflictError> {
    let mut routes: BTreeMap<String, RouteHandler> = BTreeMap::new();
    for &(method, path, handler) in ROUTE_TABLE {
        let id = Arc::clone(&identity);
        let svc = Arc::clone(&service);
        routes.insert(
            format!("{method} {path}"),
            Arc::new(move |req| with_auth(&id, req, |r| handler(&svc, r))),
        );
    }
    for &(method, path, handler) in SERVICE_ROUTE_TABLE {
        let id = Arc::clone(&identity);
        let svc = Arc::clone(&service);
        routes.insert(
            format!("{method} {path}"),
            Arc::new(move |req| with_service_auth(&id, req, |r| handler(&svc, r))),
        );
    }
    router.register_base_routes("pi.radius", routes)?;
    let mut async_routes: BTreeMap<String, AsyncRouteHandler> = BTreeMap::new();
    for &(method, path, handler) in ASYNC_SERVICE_ROUTE_TABLE {
        let id = Arc::clone(&identity);
        let svc = Arc::clone(&service);
        async_routes.insert(
            format!("{method} {path}"),
            Arc::new(move |req| {
                let id = Arc::clone(&id);
                let svc = Arc::clone(&svc);
                Box::pin(async move {
                    let bearer = req
                        .headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                        .and_then(|(_, v)| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")));
                    let Some(token) = bearer else {
                        return json_error(401, "unauthorized", "missing Bearer token");
                    };
                    if id.authenticate_bearer(token.trim(), None, wall_now_ms()).is_err() {
                        return json_error(401, "unauthorized", "invalid or expired session token");
                    }
                    match handler(svc, req).await {
                        Ok(payload) => {
                            RoamHttpResponse::ok_json(&payload).with_header("Referrer-Policy", "no-referrer")
                        }
                        Err(err) => json_error(err.status_code(), err.code(), &err.to_string()),
                    }
                })
            }),
        );
    }
    router.register_base_async_routes("pi.radius", async_routes)
}

fn http_status(svc: &Arc<RadiusService>, _req: &AdmittedHttpRequest) -> Result<Value, RadiusError> {
    Ok(svc.status_payload())
}

fn http_login_start(svc: &Arc<RadiusService>, req: &AdmittedHttpRequest) -> Result<Value, RadiusError> {
    let body: StartLoginBody = parse_json_body(req)?;
    Ok(json!(svc.start_login(
        body.gateway_url.as_deref(),
        &body.device_id,
        wall_now_ms()
    )?))
}

fn http_login_callback(svc: &Arc<RadiusService>, req: &AdmittedHttpRequest) -> Result<Value, RadiusError> {
    let body: CallbackCompletion = parse_json_body(req)?;
    let state = svc.complete_callback(body, wall_now_ms())?;
    Ok(json!({ "ok": true, "state": state }))
}

fn http_select_installation(svc: &Arc<RadiusService>, req: &AdmittedHttpRequest) -> Result<Value, RadiusError> {
    let body: SelectInstallationBody = parse_json_body(req)?;
    let state = svc.select_installation(&body.installation_id)?;
    Ok(json!({ "ok": true, "state": state }))
}

fn http_get_addresses(svc: &Arc<RadiusService>, _req: &AdmittedHttpRequest) -> Result<Value, RadiusError> {
    Ok(json!({ "addresses": svc.allowed_addresses() }))
}

fn http_set_addresses(svc: &Arc<RadiusService>, req: &AdmittedHttpRequest) -> Result<Value, RadiusError> {
    let body: SetAddressesBody = parse_json_body(req)?;
    let addresses = svc.set_allowed_addresses(body.addresses)?;
    Ok(json!({ "ok": true, "addresses": addresses }))
}

fn http_admit_invite(svc: &Arc<RadiusService>, req: &AdmittedHttpRequest) -> Result<Value, RadiusError> {
    let body: AdmitInviteBody = parse_json_body(req)?;
    let admitted = svc.admit_invite(&body.token, &body.installation_id, &body.principal, wall_now_ms())?;
    Ok(json!({ "ok": true, "identity": admitted }))
}

fn http_revoke_invite(svc: &Arc<RadiusService>, req: &AdmittedHttpRequest) -> Result<Value, RadiusError> {
    let body: RevokeInviteBody = parse_json_body(req)?;
    let existed = svc.revoke_invite(&body.token);
    Ok(json!({ "ok": true, "revoked": true, "existed": existed }))
}

fn http_relay_connect(svc: &Arc<RadiusService>, _req: &AdmittedHttpRequest) -> Result<Value, RadiusError> {
    let _handle = svc.connect_relay()?;
    Ok(json!({ "ok": true, "state": svc.state() }))
}

fn http_relay_disconnect(svc: &Arc<RadiusService>, _req: &AdmittedHttpRequest) -> Result<Value, RadiusError> {
    Ok(json!({ "ok": true, "state": svc.disconnect_relay() }))
}

fn http_logout(svc: &Arc<RadiusService>, _req: &AdmittedHttpRequest) -> Result<Value, RadiusError> {
    Ok(json!(svc.logout()))
}

fn http_remote_authorize(svc: &Arc<RadiusService>, req: &AdmittedHttpRequest) -> Result<Value, RadiusError> {
    let body: RemoteAuthorizeBody = parse_json_body(req)?;
    let admitted = svc.authorize_remote_request(&body.installation_id, &body.address, &body.principal)?;
    Ok(json!({ "ok": true, "identity": admitted }))
}

fn with_auth<F>(identity: &IdentityStore, req: &AdmittedHttpRequest, handler: F) -> RoamHttpResponse
where
    F: FnOnce(&AdmittedHttpRequest) -> Result<Value, RadiusError>,
{
    let bearer = req
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
        .and_then(|(_, v)| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")));
    let Some(token) = bearer else {
        return json_error(401, "unauthorized", "missing Bearer token");
    };
    if identity.authenticate_bearer(token.trim(), None, wall_now_ms()).is_err() {
        return json_error(401, "unauthorized", "invalid or expired session token");
    }
    match handler(req) {
        Ok(payload) => RoamHttpResponse::ok_json(&payload).with_header("Referrer-Policy", "no-referrer"),
        Err(err) => json_error(err.status_code(), err.code(), &err.to_string()),
    }
}

fn parse_json_body<T: for<'de> Deserialize<'de>>(req: &AdmittedHttpRequest) -> Result<T, RadiusError> {
    serde_json::from_slice(&req.body).map_err(|err| RadiusError::InvalidState(format!("invalid JSON body: {err}")))
}

fn json_error(status: u16, code: &str, message: &str) -> RoamHttpResponse {
    let body = serde_json::to_vec(&json!({ "ok": false, "code": code, "error": message }))
        .unwrap_or_else(|_| b"{\"ok\":false}".to_vec());
    RoamHttpResponse::new(status, body)
        .with_header("Content-Type", "application/json; charset=utf-8")
        .with_header("Referrer-Policy", "no-referrer")
}

pub fn dispatch_radius_local_command(service: &Arc<RadiusService>, name: &str, args: Option<&Value>) -> LocalAnswer {
    let result = match name {
        "radius.status" => Ok(service.status_payload()),
        "radius.login.start" => handle_local_login_start(service, args),
        "radius.login.callback" => handle_local_login_callback(service, args),
        "radius.installation.select" => handle_local_select_installation(service, args),
        "radius.addresses.set" => handle_local_set_addresses(service, args),
        "radius.invite.create" => handle_local_create_invite(service, args),
        "radius.invite.admit" => handle_local_admit_invite(service, args),
        "radius.invite.revoke" => handle_local_revoke_invite(service, args),
        "radius.relay.connect" => service
            .connect_relay()
            .map(|_| json!({ "ok": true, "state": service.state() })),
        "radius.relay.disconnect" => Ok(json!({ "ok": true, "state": service.disconnect_relay() })),
        "radius.logout" => Ok(json!(service.logout())),
        "radius.services.catalog" => service
            .services()
            .catalog(wall_now_ms())
            .map(|c| json!(c))
            .map_err(RadiusError::from),
        "radius.services.billing" => service
            .services()
            .billing_visibility(wall_now_ms())
            .map(|(q, b)| json!({ "quota": q, "billing": b }))
            .map_err(RadiusError::from),
        "radius.services.reap" => service
            .services()
            .reap_orphan_leases(wall_now_ms())
            .map(|n| json!({ "ok": true, "reaped": n }))
            .map_err(RadiusError::from),
        other => Err(RadiusError::InvalidState(format!("unknown radius command: {other}"))),
    };
    match result {
        Ok(value) => LocalAnswer::Answer { value },
        Err(err) => LocalAnswer::Error {
            code: err.code().to_owned(),
            message: err.to_string(),
        },
    }
}

fn handle_local_login_start(service: &RadiusService, args: Option<&Value>) -> Result<Value, RadiusError> {
    let gateway_url = args.and_then(|v| v.get("gatewayUrl")).and_then(Value::as_str);
    let device_id = args
        .and_then(|v| v.get("deviceId"))
        .and_then(Value::as_str)
        .unwrap_or("roam-local-device");
    Ok(json!(service.start_login(gateway_url, device_id, wall_now_ms())?))
}

fn handle_local_login_callback(service: &RadiusService, args: Option<&Value>) -> Result<Value, RadiusError> {
    let raw = args.ok_or_else(|| RadiusError::InvalidState("missing callback args".to_owned()))?;
    let body: CallbackCompletion = serde_json::from_value(raw.clone())
        .map_err(|e| RadiusError::InvalidState(format!("invalid callback args: {e}")))?;
    let state = service.complete_callback(body, wall_now_ms())?;
    Ok(json!({ "ok": true, "state": state }))
}

fn handle_local_select_installation(service: &RadiusService, args: Option<&Value>) -> Result<Value, RadiusError> {
    let id = args
        .and_then(|v| v.get("installationId"))
        .and_then(Value::as_str)
        .ok_or_else(|| RadiusError::InvalidState("missing installationId".to_owned()))?;
    let state = service.select_installation(id)?;
    Ok(json!({ "ok": true, "state": state }))
}

fn handle_local_set_addresses(service: &RadiusService, args: Option<&Value>) -> Result<Value, RadiusError> {
    let raw = args.ok_or_else(|| RadiusError::InvalidState("missing addresses args".to_owned()))?;
    let body: SetAddressesBody = serde_json::from_value(raw.clone())
        .map_err(|e| RadiusError::InvalidState(format!("invalid addresses args: {e}")))?;
    let addresses = service.set_allowed_addresses(body.addresses)?;
    Ok(json!({ "ok": true, "addresses": addresses }))
}

fn handle_local_create_invite(service: &RadiusService, args: Option<&Value>) -> Result<Value, RadiusError> {
    let raw = args.ok_or_else(|| RadiusError::InvalidState("missing invite args".to_owned()))?;
    let body: RegisterInviteBody = serde_json::from_value(raw.clone())
        .map_err(|e| RadiusError::InvalidState(format!("invalid invite args: {e}")))?;
    let invite = service.register_invite(
        body.invite_id,
        body.token,
        body.installation_id,
        body.share_mode,
        body.expires_at_ms,
    )?;
    Ok(json!({ "ok": true, "invite": invite }))
}

fn handle_local_admit_invite(service: &RadiusService, args: Option<&Value>) -> Result<Value, RadiusError> {
    let raw = args.ok_or_else(|| RadiusError::InvalidState("missing admit args".to_owned()))?;
    let body: AdmitInviteBody = serde_json::from_value(raw.clone())
        .map_err(|e| RadiusError::InvalidState(format!("invalid admit args: {e}")))?;
    let admitted = service.admit_invite(&body.token, &body.installation_id, &body.principal, wall_now_ms())?;
    Ok(json!({ "ok": true, "identity": admitted }))
}

fn handle_local_revoke_invite(service: &RadiusService, args: Option<&Value>) -> Result<Value, RadiusError> {
    let token = args
        .and_then(|v| v.get("token"))
        .and_then(Value::as_str)
        .ok_or_else(|| RadiusError::InvalidState("missing token".to_owned()))?;
    let existed = service.revoke_invite(token);
    Ok(json!({ "ok": true, "revoked": true, "existed": existed }))
}

type RadiusServiceRouteFn = fn(&Arc<RadiusService>, &AdmittedHttpRequest) -> Result<Value, RadiusServiceError>;

type ServiceFuture = std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value, RadiusServiceError>> + Send>>;
type RadiusAsyncServiceRouteFn = fn(Arc<RadiusService>, AdmittedHttpRequest) -> ServiceFuture;

const SERVICE_ROUTE_TABLE: &[(&str, &str, RadiusServiceRouteFn)] = &[
    ("GET", RADIUS_SERVICES_CATALOG_PATH, http_services_catalog),
    ("GET", RADIUS_SERVICES_BILLING_PATH, http_services_billing),
    ("POST", RADIUS_SERVICES_POLICY_PATH, http_services_policy),
    (
        "POST",
        RADIUS_SERVICES_MACHINE_SELECT_PATH,
        http_services_machine_select,
    ),
    (
        "POST",
        RADIUS_SERVICES_MACHINE_ALLOCATE_PATH,
        http_services_machine_allocate,
    ),
    (
        "POST",
        RADIUS_SERVICES_MACHINE_ATTACH_PATH,
        http_services_machine_attach,
    ),
    (
        "POST",
        RADIUS_SERVICES_MACHINE_SUSPEND_PATH,
        http_services_machine_suspend,
    ),
    (
        "POST",
        RADIUS_SERVICES_MACHINE_DELETE_PATH,
        http_services_machine_delete,
    ),
    (
        "POST",
        RADIUS_SERVICES_FORWARDS_WITHDRAW_PATH,
        http_services_forwards_withdraw,
    ),
    ("POST", RADIUS_SERVICES_TEARDOWN_PATH, http_services_teardown),
];

const ASYNC_SERVICE_ROUTE_TABLE: &[(&str, &str, RadiusAsyncServiceRouteFn)] = &[
    ("POST", RADIUS_SERVICES_FILES_OP_PATH, http_services_files_op),
    ("POST", RADIUS_SERVICES_MODELS_CALL_PATH, http_services_models_call),
    ("POST", RADIUS_SERVICES_MCP_CALL_PATH, http_services_mcp_call),
    (
        "POST",
        RADIUS_SERVICES_TERMINALS_RECONNECT_PATH,
        http_services_terminals_reconnect,
    ),
    ("POST", RADIUS_SERVICES_FORWARDS_OPEN_PATH, http_services_forwards_open),
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServicePolicyBody {
    #[serde(default)]
    policy: Option<RemoteAccessPolicy>,
    #[serde(default)]
    requests_limit: Option<u64>,
    #[serde(default)]
    tokens_limit: Option<u64>,
    #[serde(default)]
    cost_cap_micros: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MachineActionBody {
    context: SessionExecutionContext,
    machine_id: String,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileOpBody {
    context: SessionExecutionContext,
    #[serde(default)]
    machine_id: Option<String>,
    op: RemoteFileOp,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelCallBody {
    context: SessionExecutionContext,
    request: GatewayModelCallRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct McpCallBody {
    context: SessionExecutionContext,
    request: GatewayMcpCallRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TerminalReconnectBody {
    context: SessionExecutionContext,
    #[serde(default)]
    terminal_id: Option<String>,
    #[serde(default)]
    machine_id: Option<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ForwardOpenBody {
    context: SessionExecutionContext,
    #[serde(default)]
    machine_id: Option<String>,
    #[serde(default = "default_loopback_host")]
    target_host: String,
    target_port: u16,
    #[serde(default = "default_private_visibility")]
    visibility: ForwardVisibility,
    #[serde(default)]
    public_exposure_confirmed: bool,
    #[serde(default)]
    name: Option<String>,
}

fn default_loopback_host() -> String {
    "127.0.0.1".to_owned()
}

fn default_private_visibility() -> ForwardVisibility {
    ForwardVisibility::Private
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ForwardWithdrawBody {
    context: SessionExecutionContext,
    forward_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TeardownBody {
    reason: String,
}

fn with_service_auth<F>(identity: &IdentityStore, req: &AdmittedHttpRequest, handler: F) -> RoamHttpResponse
where
    F: FnOnce(&AdmittedHttpRequest) -> Result<Value, RadiusServiceError>,
{
    let bearer = req
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
        .and_then(|(_, v)| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")));
    let Some(token) = bearer else {
        return json_error(401, "unauthorized", "missing Bearer token");
    };
    if identity.authenticate_bearer(token.trim(), None, wall_now_ms()).is_err() {
        return json_error(401, "unauthorized", "invalid or expired session token");
    }
    match handler(req) {
        Ok(payload) => RoamHttpResponse::ok_json(&payload).with_header("Referrer-Policy", "no-referrer"),
        Err(err) => json_error(err.status_code(), err.code(), &err.to_string()),
    }
}

fn parse_service_json<T: for<'de> Deserialize<'de>>(req: &AdmittedHttpRequest) -> Result<T, RadiusServiceError> {
    serde_json::from_slice(&req.body)
        .map_err(|err| RadiusServiceError::InvalidRequest(format!("invalid JSON body: {err}")))
}

fn http_services_catalog(svc: &Arc<RadiusService>, _req: &AdmittedHttpRequest) -> Result<Value, RadiusServiceError> {
    Ok(json!(svc.services().catalog(wall_now_ms())?))
}

fn http_services_billing(svc: &Arc<RadiusService>, _req: &AdmittedHttpRequest) -> Result<Value, RadiusServiceError> {
    let (quota, billing) = svc.services().billing_visibility(wall_now_ms())?;
    Ok(json!({ "quota": quota, "billing": billing }))
}

fn http_services_policy(svc: &Arc<RadiusService>, req: &AdmittedHttpRequest) -> Result<Value, RadiusServiceError> {
    let body: ServicePolicyBody = parse_service_json(req)?;
    if let Some(policy) = body.policy {
        svc.services().set_policy(policy)?;
    }
    if body.requests_limit.is_some() || body.tokens_limit.is_some() || body.cost_cap_micros.is_some() {
        let (cur, _) = svc.services().billing_visibility(wall_now_ms())?;
        svc.services().set_quota_limits(
            body.requests_limit.unwrap_or(cur.requests_limit),
            body.tokens_limit.unwrap_or(cur.tokens_limit),
            body.cost_cap_micros.unwrap_or(cur.cost_cap_micros),
        )?;
    }
    let (quota, billing) = svc.services().billing_visibility(wall_now_ms())?;
    Ok(json!({ "ok": true, "policy": svc.services().policy()?, "quota": quota, "billing": billing }))
}

fn http_services_machine_select(
    svc: &Arc<RadiusService>,
    req: &AdmittedHttpRequest,
) -> Result<Value, RadiusServiceError> {
    let body: MachineActionBody = parse_service_json(req)?;
    let rec = svc
        .services()
        .select_machine(&body.context, &body.machine_id, wall_now_ms())?;
    Ok(json!({ "ok": true, "machine": rec }))
}

fn http_services_machine_allocate(
    svc: &Arc<RadiusService>,
    req: &AdmittedHttpRequest,
) -> Result<Value, RadiusServiceError> {
    let body: MachineActionBody = parse_service_json(req)?;
    let rec = svc
        .services()
        .allocate_machine(&body.context, &body.machine_id, body.name.as_deref(), wall_now_ms())?;
    Ok(json!({ "ok": true, "machine": rec }))
}

fn http_services_machine_attach(
    svc: &Arc<RadiusService>,
    req: &AdmittedHttpRequest,
) -> Result<Value, RadiusServiceError> {
    let body: MachineActionBody = parse_service_json(req)?;
    let rec = svc
        .services()
        .attach_machine(&body.context, &body.machine_id, wall_now_ms())?;
    Ok(json!({ "ok": true, "machine": rec }))
}

fn http_services_machine_suspend(
    svc: &Arc<RadiusService>,
    req: &AdmittedHttpRequest,
) -> Result<Value, RadiusServiceError> {
    let body: MachineActionBody = parse_service_json(req)?;
    let rec = svc
        .services()
        .suspend_machine(&body.context, &body.machine_id, wall_now_ms())?;
    Ok(json!({ "ok": true, "machine": rec }))
}

fn http_services_machine_delete(
    svc: &Arc<RadiusService>,
    req: &AdmittedHttpRequest,
) -> Result<Value, RadiusServiceError> {
    let body: MachineActionBody = parse_service_json(req)?;
    let rec = svc
        .services()
        .delete_machine(&body.context, &body.machine_id, wall_now_ms())?;
    Ok(json!({ "ok": true, "machine": rec }))
}

fn http_services_files_op(svc: Arc<RadiusService>, req: AdmittedHttpRequest) -> ServiceFuture {
    Box::pin(async move {
        let body: FileOpBody = parse_service_json(&req)?;
        let res = svc
            .services()
            .remote_file_op(&body.context, body.machine_id.as_deref(), &body.op, wall_now_ms())
            .await?;
        Ok(json!({ "ok": true, "result": res }))
    })
}

fn http_services_models_call(svc: Arc<RadiusService>, req: AdmittedHttpRequest) -> ServiceFuture {
    Box::pin(async move {
        let body: ModelCallBody = parse_service_json(&req)?;
        let res = svc
            .services()
            .call_model(&body.context, &body.request, wall_now_ms())
            .await?;
        Ok(json!({ "ok": true, "result": res }))
    })
}

fn http_services_mcp_call(svc: Arc<RadiusService>, req: AdmittedHttpRequest) -> ServiceFuture {
    Box::pin(async move {
        let body: McpCallBody = parse_service_json(&req)?;
        let res = svc
            .services()
            .call_mcp_tool(&body.context, &body.request, wall_now_ms())
            .await?;
        Ok(json!({ "ok": true, "result": res }))
    })
}

fn http_services_terminals_reconnect(svc: Arc<RadiusService>, req: AdmittedHttpRequest) -> ServiceFuture {
    Box::pin(async move {
        let body: TerminalReconnectBody = parse_service_json(&req)?;
        let res = svc
            .services()
            .reconnect_terminal(
                &body.context,
                body.terminal_id.as_deref(),
                body.machine_id.as_deref(),
                body.command.as_deref(),
                body.cwd.as_deref(),
                wall_now_ms(),
            )
            .await?;
        Ok(json!({ "ok": true, "terminal": res }))
    })
}

fn http_services_forwards_open(svc: Arc<RadiusService>, req: AdmittedHttpRequest) -> ServiceFuture {
    Box::pin(async move {
        let body: ForwardOpenBody = parse_service_json(&req)?;
        let res = svc
            .services()
            .open_forward(
                &body.context,
                body.machine_id.as_deref(),
                &body.target_host,
                body.target_port,
                body.visibility,
                body.public_exposure_confirmed,
                body.name,
                wall_now_ms(),
            )
            .await?;
        Ok(json!({ "ok": true, "forward": res }))
    })
}

fn http_services_forwards_withdraw(
    svc: &Arc<RadiusService>,
    req: &AdmittedHttpRequest,
) -> Result<Value, RadiusServiceError> {
    let body: ForwardWithdrawBody = parse_service_json(req)?;
    let rec = svc
        .services()
        .withdraw_forward(&body.context, &body.forward_id, wall_now_ms())?;
    Ok(json!({ "ok": true, "forward": rec }))
}

fn http_services_teardown(svc: &Arc<RadiusService>, req: &AdmittedHttpRequest) -> Result<Value, RadiusServiceError> {
    let body: TeardownBody = parse_service_json(req)?;
    let now = wall_now_ms();
    let report = match body.reason.as_str() {
        "expire" => svc.services().on_credential_expired(now),
        "revoke" => svc.services().on_account_revoked(now),
        "disconnect" => svc.services().on_gateway_disconnected(now),
        "reap_orphans" => {
            let reaped = svc.services().reap_orphan_leases(now)?;
            return Ok(json!({ "ok": true, "reaped": reaped }));
        }
        other => {
            return Err(RadiusServiceError::InvalidRequest(format!(
                "unknown teardown reason `{other}`"
            )));
        }
    };
    Ok(json!({ "ok": true, "teardown": report }))
}
