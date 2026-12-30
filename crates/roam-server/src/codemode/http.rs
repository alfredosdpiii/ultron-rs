//! Authenticated HTTP routes (`/_pi-roam/harness/codemode/*`, mirrored under `/_p4/harness/codemode/*`).

use super::{RoamCodemodeRuntime, register_codemode_tools};
use crate::http::router::{
    AdmittedHttpRequest, AsyncRouteHandler, BASE_PREFIX, HttpRouter, OLD_BASE_PREFIX, RoamHttpResponse,
};
use crate::identity::http::authenticate_http_request;
use crate::identity::{IdentityStore, wall_now_ms};
use crate::things_admin::ShareRole;
use crate::turn::driver::ThingHarness;
use crate::turn::tools::SessionAccessContext;
use roam_codemode::{CodemodeLimits, describe_namespace, search_catalog};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

pub const CODEMODE_EXECUTE_PATH: &str = "/_pi-roam/harness/codemode/execute";
pub const CODEMODE_DISCOVER_PATH: &str = "/_pi-roam/harness/codemode/discover";
pub const CODEMODE_CATALOG_PATH: &str = "/_pi-roam/harness/codemode/catalog";
pub const CODEMODE_CANCEL_PATH: &str = "/_pi-roam/harness/codemode/cancel";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExecuteBody {
    session_id: String,
    #[serde(default)]
    turn_id: Option<String>,
    source: String,
    #[serde(default)]
    store_snapshot: BTreeMap<String, Value>,
    #[serde(default)]
    limits: Option<CodemodeLimits>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiscoverBody {
    session_id: String,
    #[serde(default)]
    namespace: Option<String>,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelBody {
    session_id: String,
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

fn query_param(query: Option<&str>, key: &str) -> Option<String> {
    let q = query?;
    for pair in q.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if k == key {
            return Some(v.to_owned());
        }
    }
    None
}

#[derive(Clone)]
struct CodemodeHttpDeps {
    harness: Arc<ThingHarness>,
    runtime: Arc<RoamCodemodeRuntime>,
    identity: Arc<IdentityStore>,
}

impl CodemodeHttpDeps {
    fn require_auth(&self, req: &AdmittedHttpRequest) -> Result<String, RoamHttpResponse> {
        authenticate_http_request(&self.identity, req, wall_now_ms())
            .map(|s| s.person_id)
            .map_err(|_| {
                json_error(
                    401,
                    "unauthorized",
                    "valid Roam session cookie or bearer token required",
                )
            })
    }

    fn driver_ready(&self, session_id: &str) -> Result<Arc<crate::turn::driver::TurnDriver>, RoamHttpResponse> {
        let driver = self
            .harness
            .driver_for(session_id)
            .map_err(|err| json_error(500, err.code(), &err.to_string()))?;
        register_codemode_tools(&driver, Arc::clone(&self.runtime))
            .map_err(|err| json_error(500, err.code(), &err.to_string()))?;
        Ok(driver)
    }

    async fn execute(self, req: AdmittedHttpRequest) -> RoamHttpResponse {
        let person_id = match self.require_auth(&req) {
            Ok(p) => p,
            Err(resp) => return resp,
        };
        let body: ExecuteBody = match serde_json::from_slice(&req.body) {
            Ok(b) => b,
            Err(err) => return json_error(400, "invalid_request", &format!("invalid JSON body: {err}")),
        };
        let driver = match self.driver_ready(&body.session_id) {
            Ok(d) => d,
            Err(resp) => return resp,
        };
        let access = SessionAccessContext {
            person_id,
            role: ShareRole::Editor,
            work_lease_id: format!("work-{}", body.session_id),
            epoch: driver.current_epoch(),
            ..SessionAccessContext::default()
        };
        let turn_id = body.turn_id.unwrap_or_else(|| "codemode-http".to_owned());
        let result = self
            .runtime
            .execute_for_driver(
                &driver,
                access,
                turn_id,
                body.source,
                body.store_snapshot,
                body.limits.unwrap_or_default(),
            )
            .await;
        ok_json(&json!({ "ok": result.ok, "result": result }))
    }

    async fn discover(self, req: AdmittedHttpRequest) -> RoamHttpResponse {
        if let Err(resp) = self.require_auth(&req) {
            return resp;
        }
        let body: DiscoverBody = match serde_json::from_slice(&req.body) {
            Ok(b) => b,
            Err(err) => return json_error(400, "invalid_request", &format!("invalid JSON body: {err}")),
        };
        let driver = match self.driver_ready(&body.session_id) {
            Ok(d) => d,
            Err(resp) => return resp,
        };
        let catalog = self.runtime.catalog_for(&driver);
        if let Some(q) = body.query.as_deref() {
            let search = search_catalog(&catalog, q, body.namespace.as_deref(), body.limit.unwrap_or(10));
            return ok_json(&json!({ "ok": true, "search": search }));
        }
        let ns = body.namespace.as_deref().unwrap_or("");
        ok_json(&json!({ "ok": true, "namespace": ns, "declarations": describe_namespace(&catalog, ns) }))
    }

    async fn catalog(self, req: AdmittedHttpRequest) -> RoamHttpResponse {
        if let Err(resp) = self.require_auth(&req) {
            return resp;
        }
        let session_id = query_param(req.query.as_deref(), "sessionId").unwrap_or_else(|| "default".to_owned());
        let driver = match self.driver_ready(&session_id) {
            Ok(d) => d,
            Err(resp) => return resp,
        };
        ok_json(&json!({ "ok": true, "catalog": self.runtime.catalog_for(&driver) }))
    }

    async fn cancel(self, req: AdmittedHttpRequest) -> RoamHttpResponse {
        if let Err(resp) = self.require_auth(&req) {
            return resp;
        }
        let body: CancelBody = match serde_json::from_slice(&req.body) {
            Ok(b) => b,
            Err(err) => return json_error(400, "invalid_request", &format!("invalid JSON body: {err}")),
        };
        ok_json(&json!({ "ok": true, "cancelled": self.runtime.cancel_session(&body.session_id) }))
    }
}

fn register_mirrored(router: &HttpRouter, method: &str, primary_path: &str, handler: AsyncRouteHandler) {
    let _primary = router
        .register_async_route("pi.harness", method, primary_path, Arc::clone(&handler))
        .is_ok();
    if let Some(rest) = primary_path.strip_prefix(BASE_PREFIX) {
        let compat_path = format!("{OLD_BASE_PREFIX}{rest}");
        let _compat = router
            .register_async_route("pi.harness", method, &compat_path, handler)
            .is_ok();
    }
}

/// Mounts authenticated `/_pi-roam/harness/codemode/*` and `/_p4/harness/codemode/*` HTTP routes.
pub fn mount_codemode_routes(
    router: &HttpRouter,
    harness: Arc<ThingHarness>,
    runtime: Arc<RoamCodemodeRuntime>,
    identity: Arc<IdentityStore>,
) {
    let deps = CodemodeHttpDeps {
        harness,
        runtime,
        identity,
    };
    let d1 = deps.clone();
    register_mirrored(
        router,
        "POST",
        CODEMODE_EXECUTE_PATH,
        Arc::new(move |req| Box::pin(d1.clone().execute(req))),
    );
    let d2 = deps.clone();
    register_mirrored(
        router,
        "POST",
        CODEMODE_DISCOVER_PATH,
        Arc::new(move |req| Box::pin(d2.clone().discover(req))),
    );
    let d3 = deps.clone();
    register_mirrored(
        router,
        "GET",
        CODEMODE_CATALOG_PATH,
        Arc::new(move |req| Box::pin(d3.clone().catalog(req))),
    );
    register_mirrored(
        router,
        "POST",
        CODEMODE_CANCEL_PATH,
        Arc::new(move |req| Box::pin(deps.clone().cancel(req))),
    );
}
