//! Authenticated HTTP routes for scoped port forwards under `/_pi-roam/ports/*`
//! mirrored under `/_p4/ports/*`, plus raw-stream proxy dispatch for `/_pi-roam/ports/proxy/<id>/*`.

use super::manager::PortForwardManager;
use super::proxy::proxy_forward_connection;
use super::types::{ForwardError, ForwardVisibility, OpenForwardRequest, PortForward};
use crate::http::parser::ParsedHttpRequest;
use crate::http::router::{
    AdmittedHttpRequest, BASE_PREFIX, HttpRouter, OLD_BASE_PREFIX, RoamHttpResponse, RouteConflictError, RouteHandler,
    base_routes,
};
use crate::identity::http::authenticate_http_request;
use crate::identity::{IdentityStore, wall_now_ms};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::net::TcpStream;

pub const PORTS_LIST_PATH: &str = "/_pi-roam/ports/list";
pub const PORTS_OPEN_PATH: &str = "/_pi-roam/ports/open";
pub const PORTS_WITHDRAW_PATH: &str = "/_pi-roam/ports/withdraw";
pub const PORTS_VISIBILITY_PATH: &str = "/_pi-roam/ports/visibility";
pub const PORTS_GRANT_PATH: &str = "/_pi-roam/ports/grant";
pub const PORTS_REVOKE_PATH: &str = "/_pi-roam/ports/revoke";
pub const PORTS_CARRIERS_PATH: &str = "/_pi-roam/ports/carriers";
pub const PORTS_PROXY_PREFIX: &str = "/_pi-roam/ports/proxy/";
pub const PORTS_PROXY_COMPAT_PREFIX: &str = "/_p4/ports/proxy/";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenBody {
    #[serde(default)]
    machine_id: Option<String>,
    #[serde(default)]
    target_host: Option<String>,
    target_port: u16,
    #[serde(default)]
    preferred_public_addr: Option<String>,
    #[serde(default)]
    visibility: Option<ForwardVisibility>,
    #[serde(default)]
    public_exposure_confirmed: bool,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    carrier_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ForwardIdBody {
    forward_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VisibilityBody {
    forward_id: String,
    visibility: ForwardVisibility,
    #[serde(default)]
    public_exposure_confirmed: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GrantBody {
    forward_id: String,
    subject_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RevokeBody {
    forward_id: String,
    #[serde(default)]
    subject_id: Option<String>,
}

fn json_response(status: u16, body: &Value) -> RoamHttpResponse {
    let bytes = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    RoamHttpResponse::new(status, bytes)
        .with_header("Content-Type", "application/json; charset=utf-8")
        .with_header("Cache-Control", "no-store")
        .with_header("X-Content-Type-Options", "nosniff")
}

fn forward_result_response(res: Result<PortForward, ForwardError>) -> RoamHttpResponse {
    match res {
        Ok(fwd) => json_response(200, &json!({ "forward": fwd })),
        Err(err) => json_response(
            err.http_status(),
            &json!({ "error": err.code(), "message": err.to_string() }),
        ),
    }
}

fn authed_get<F>(identity: &Arc<IdentityStore>, manager: &Arc<PortForwardManager>, handler: F) -> RouteHandler
where
    F: Fn(&Arc<PortForwardManager>, &AdmittedHttpRequest) -> Value + Send + Sync + 'static,
{
    let id = Arc::clone(identity);
    let mgr = Arc::clone(manager);
    Arc::new(
        move |req: &AdmittedHttpRequest| match authenticate_http_request(&id, req, wall_now_ms()) {
            Ok(_) => json_response(200, &handler(&mgr, req)),
            Err(err) => json_response(401, &json!({ "error": "unauthorized", "message": err.to_string() })),
        },
    )
}

fn authed_post_forward<T, F>(
    identity: &Arc<IdentityStore>,
    manager: &Arc<PortForwardManager>,
    handler: F,
) -> RouteHandler
where
    T: for<'de> Deserialize<'de>,
    F: Fn(&str, &Arc<PortForwardManager>, T) -> Result<PortForward, ForwardError> + Send + Sync + 'static,
{
    let id = Arc::clone(identity);
    let mgr = Arc::clone(manager);
    Arc::new(move |req: &AdmittedHttpRequest| {
        let session = match authenticate_http_request(&id, req, wall_now_ms()) {
            Ok(session) => session,
            Err(err) => {
                return json_response(401, &json!({ "error": "unauthorized", "message": err.to_string() }));
            }
        };
        let body: T = match serde_json::from_slice(&req.body) {
            Ok(b) => b,
            Err(err) => {
                return json_response(400, &json!({ "error": "invalid_json", "message": err.to_string() }));
            }
        };
        forward_result_response(handler(&session.person_id, &mgr, body))
    })
}

/// Extracts `(forward_id, upstream_path, proxy_prefix)` from `/_pi-roam/ports/proxy/<id>[/...]`
/// or `/_p4/ports/proxy/<id>[/...]`.
pub fn parse_port_proxy_path(path: &str) -> Option<(String, String, String)> {
    let (base, rest) = if let Some(rest) = path.strip_prefix(PORTS_PROXY_PREFIX) {
        (format!("{BASE_PREFIX}/ports/proxy"), rest)
    } else {
        let rest = path.strip_prefix(PORTS_PROXY_COMPAT_PREFIX)?;
        (format!("{OLD_BASE_PREFIX}/ports/proxy"), rest)
    };
    let (forward_id, suffix) = match rest.split_once('/') {
        Some((fid, tail)) => (fid, format!("/{tail}")),
        None => (rest, "/".to_owned()),
    };
    if forward_id.is_empty() {
        return None;
    }
    Some((forward_id.to_owned(), suffix, format!("{base}/{forward_id}")))
}

/// Handles a raw TCP stream routed to `/_pi-roam/ports/proxy/<id>/*` or `/_p4/ports/proxy/<id>/*`.
pub async fn handle_port_proxy_stream(
    stream: TcpStream,
    req: ParsedHttpRequest,
    manager: Arc<PortForwardManager>,
    forward_id: &str,
    upstream_path: &str,
    proxy_prefix: &str,
) {
    proxy_forward_connection(stream, req, manager, forward_id, upstream_path, Some(proxy_prefix)).await;
}

pub fn register_port_routes(
    router: &HttpRouter,
    identity: Arc<IdentityStore>,
    manager: Arc<PortForwardManager>,
) -> Result<(), RouteConflictError> {
    let mut routes: BTreeMap<String, RouteHandler> = BTreeMap::new();
    routes.insert(
        format!("GET {PORTS_LIST_PATH}"),
        authed_get(&identity, &manager, |mgr, req| {
            let machine = req.query.as_deref().and_then(|q| {
                q.split('&')
                    .filter_map(|p| p.split_once('='))
                    .find(|(k, _)| *k == "machineId")
                    .map(|(_, v)| v)
            });
            let include_withdrawn = req
                .query
                .as_deref()
                .is_some_and(|q| q.contains("includeWithdrawn=true"));
            json!({ "forwards": mgr.list_forwards(machine, include_withdrawn) })
        }),
    );
    routes.insert(
        format!("GET {PORTS_CARRIERS_PATH}"),
        authed_get(
            &identity,
            &manager,
            |mgr, _| json!({ "carriers": mgr.carriers().list() }),
        ),
    );
    routes.insert(
        format!("POST {PORTS_OPEN_PATH}"),
        authed_post_forward::<OpenBody, _>(&identity, &manager, |person_id, mgr, body| {
            mgr.open_forward(OpenForwardRequest {
                owner_id: person_id.to_owned(),
                machine_id: body.machine_id.unwrap_or_else(|| "local".to_owned()),
                target_host: body.target_host.unwrap_or_else(|| "127.0.0.1".to_owned()),
                target_port: body.target_port,
                preferred_public_addr: body.preferred_public_addr,
                visibility: body.visibility.unwrap_or(ForwardVisibility::Private),
                public_exposure_confirmed: body.public_exposure_confirmed,
                name: body.name,
                carrier_id: body.carrier_id,
            })
        }),
    );
    routes.insert(
        format!("POST {PORTS_WITHDRAW_PATH}"),
        authed_post_forward::<ForwardIdBody, _>(&identity, &manager, |_, mgr, body| {
            mgr.withdraw_forward(&body.forward_id)
        }),
    );
    routes.insert(
        format!("POST {PORTS_VISIBILITY_PATH}"),
        authed_post_forward::<VisibilityBody, _>(&identity, &manager, |_, mgr, body| {
            mgr.set_visibility(&body.forward_id, body.visibility, body.public_exposure_confirmed)
        }),
    );
    routes.insert(
        format!("POST {PORTS_GRANT_PATH}"),
        authed_post_forward::<GrantBody, _>(&identity, &manager, |_, mgr, body| {
            mgr.grant_access(&body.forward_id, &body.subject_id)
        }),
    );
    routes.insert(
        format!("POST {PORTS_REVOKE_PATH}"),
        authed_post_forward::<RevokeBody, _>(&identity, &manager, |_, mgr, body| {
            mgr.revoke_grant(&body.forward_id, body.subject_id.as_deref())
        }),
    );

    for (key, handler) in base_routes(routes) {
        if let Some((method, path)) = key.split_once(' ') {
            router.register_route("pi.ports", method, path, handler)?;
        }
    }
    Ok(())
}
