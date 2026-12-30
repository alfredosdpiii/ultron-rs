//! Authenticated HTTP routes (`/_pi-roam/providers/*`, mirrored under `/_p4/providers/*`)
//! for provider kinds, redacted accounts, 1000+ model catalog, selection, single-flight refresh,
//! revocation, and `models.json` ownership.

use super::catalog::CatalogQuery;
use super::models_json::ModelsJsonFile;
use super::registry::{ProviderRegistry, RegisterApiKeyParams, RegisterEnvParams, RegisterOAuthParams};
use super::types::{ProviderError, ProviderKind};
use crate::http::router::{
    AdmittedHttpRequest, AsyncRouteHandler, BASE_PREFIX, HttpRouter, OLD_BASE_PREFIX, RoamHttpResponse,
};
use crate::identity::http::authenticate_http_request;
use crate::identity::{IdentityStore, wall_now_ms};
use serde::Deserialize;
use serde_json::{Value, json};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

pub const PROVIDERS_KINDS_PATH: &str = "/_pi-roam/providers/kinds";
pub const PROVIDERS_SNAPSHOT_PATH: &str = "/_pi-roam/providers/snapshot";
pub const PROVIDERS_WORKER_VIEW_PATH: &str = "/_pi-roam/providers/worker-view";
pub const PROVIDERS_CATALOG_PATH: &str = "/_pi-roam/providers/catalog";
pub const PROVIDERS_ACCOUNT_API_KEY_PATH: &str = "/_pi-roam/providers/accounts/api-key";
pub const PROVIDERS_ACCOUNT_OAUTH_PATH: &str = "/_pi-roam/providers/accounts/oauth";
pub const PROVIDERS_ACCOUNT_ENV_PATH: &str = "/_pi-roam/providers/accounts/env";
pub const PROVIDERS_ACCOUNT_ENDPOINT_PATH: &str = "/_pi-roam/providers/accounts/endpoint";
pub const PROVIDERS_ACCOUNT_REFRESH_PATH: &str = "/_pi-roam/providers/accounts/refresh";
pub const PROVIDERS_ACCOUNT_REVOKE_PATH: &str = "/_pi-roam/providers/accounts/revoke";
pub const PROVIDERS_SELECT_PATH: &str = "/_pi-roam/providers/select";
pub const PROVIDERS_MODELS_JSON_PATH: &str = "/_pi-roam/providers/models-json";
pub const PROVIDERS_MODELS_JSON_RELOAD_PATH: &str = "/_pi-roam/providers/models-json/reload";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiKeyBody {
    account_id: String,
    provider_kind: ProviderKind,
    label: String,
    api_key: String,
    #[serde(default)]
    endpoint_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OAuthBody {
    account_id: String,
    provider_kind: ProviderKind,
    label: String,
    grant_id: String,
    access_token: String,
    #[serde(default)]
    expires_at_ms: Option<u64>,
    #[serde(default)]
    endpoint_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EnvBody {
    account_id: String,
    provider_kind: ProviderKind,
    label: String,
    env_var: String,
    #[serde(default)]
    endpoint_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EndpointBody {
    account_id: String,
    endpoint_url: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RefreshBody {
    account_id: String,
    #[serde(default)]
    expected_epoch: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RevokeBody {
    account_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SelectBody {
    account_id: String,
    model_id: String,
}

#[derive(Clone)]
struct ProviderHttpCtx {
    identity: Arc<IdentityStore>,
    providers: Arc<ProviderRegistry>,
}

impl ProviderHttpCtx {
    fn auth(&self, req: &AdmittedHttpRequest) -> Result<String, RoamHttpResponse> {
        authenticate_http_request(&self.identity, req, wall_now_ms())
            .map(|s| s.person_id)
            .map_err(|_| json_error(401, "unauthorized", "valid sign-in session required"))
    }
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

fn map_err(err: &ProviderError) -> RoamHttpResponse {
    json_error(err.http_status(), err.code(), &err.to_string())
}

fn parse_body<T: for<'de> Deserialize<'de>>(req: &AdmittedHttpRequest) -> Result<T, RoamHttpResponse> {
    serde_json::from_slice(&req.body).map_err(|e| json_error(400, "invalid_json", &e.to_string()))
}

fn parse_catalog_query(raw: Option<&str>) -> CatalogQuery {
    let mut out = CatalogQuery::default();
    let Some(q) = raw else {
        return out;
    };
    for pair in q.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        match k {
            "q" => out.q = Some(percent_decode_simple(v)),
            "provider" => {
                out.provider_kind = serde_json::from_value(Value::String(v.to_owned())).ok();
            }
            "limit" => out.limit = v.parse::<usize>().ok(),
            "offset" => out.offset = v.parse::<usize>().ok(),
            "seedCount" => out.seed_count = v.parse::<usize>().ok(),
            _ => {}
        }
    }
    out
}

fn percent_decode_simple(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(b) = u8::from_str_radix(hex, 16)
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

type CtxHandler = fn(ProviderHttpCtx, AdmittedHttpRequest) -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>>;

fn mount_route(router: &HttpRouter, ctx: &ProviderHttpCtx, method: &str, primary: &str, f: CtxHandler) {
    let shared = ctx.clone();
    let handler: AsyncRouteHandler = Arc::new(move |req| f(shared.clone(), req));
    // Static paths in this module are unique and never conflict with other plugins.
    drop(router.register_async_route("pi.providers", method, primary, Arc::clone(&handler)));
    if let Some(rest) = primary.strip_prefix(BASE_PREFIX) {
        let compat = format!("{OLD_BASE_PREFIX}{rest}");
        drop(router.register_async_route("pi.providers", method, &compat, handler));
    }
}

/// Mounts all `/_pi-roam/providers/*` (and `/_p4/providers/*`) routes on `router`.
pub fn register_provider_routes(router: &HttpRouter, identity: Arc<IdentityStore>, providers: Arc<ProviderRegistry>) {
    let ctx = ProviderHttpCtx { identity, providers };
    let routes: &[(&str, &str, CtxHandler)] = &[
        ("GET", PROVIDERS_KINDS_PATH, handle_kinds),
        ("GET", PROVIDERS_SNAPSHOT_PATH, handle_snapshot),
        ("GET", PROVIDERS_WORKER_VIEW_PATH, handle_worker_view),
        ("GET", PROVIDERS_CATALOG_PATH, handle_catalog),
        ("POST", PROVIDERS_ACCOUNT_API_KEY_PATH, handle_api_key),
        ("POST", PROVIDERS_ACCOUNT_OAUTH_PATH, handle_oauth),
        ("POST", PROVIDERS_ACCOUNT_ENV_PATH, handle_env),
        ("POST", PROVIDERS_ACCOUNT_ENDPOINT_PATH, handle_endpoint),
        ("POST", PROVIDERS_ACCOUNT_REFRESH_PATH, handle_refresh),
        ("POST", PROVIDERS_ACCOUNT_REVOKE_PATH, handle_revoke),
        ("POST", PROVIDERS_SELECT_PATH, handle_select),
        ("GET", PROVIDERS_MODELS_JSON_PATH, handle_models_json_get),
        ("POST", PROVIDERS_MODELS_JSON_PATH, handle_models_json_post),
        ("POST", PROVIDERS_MODELS_JSON_RELOAD_PATH, handle_models_json_reload),
    ];
    for &(method, path, handler) in routes {
        mount_route(router, &ctx, method, path, handler);
    }
}

fn handle_kinds(
    ctx: ProviderHttpCtx,
    req: AdmittedHttpRequest,
) -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>> {
    Box::pin(async move {
        if let Err(resp) = ctx.auth(&req) {
            return resp;
        }
        let kinds: Vec<_> = ProviderKind::all().iter().map(|k| k.descriptor()).collect();
        ok_json(&json!({ "ok": true, "kinds": kinds }))
    })
}

fn handle_snapshot(
    ctx: ProviderHttpCtx,
    req: AdmittedHttpRequest,
) -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>> {
    Box::pin(async move {
        let person_id = match ctx.auth(&req) {
            Ok(p) => p,
            Err(resp) => return resp,
        };
        match ctx.providers.snapshot(&person_id) {
            Ok(snap) => ok_json(&json!({ "ok": true, "snapshot": snap })),
            Err(err) => map_err(&err),
        }
    })
}

fn handle_worker_view(
    ctx: ProviderHttpCtx,
    req: AdmittedHttpRequest,
) -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>> {
    Box::pin(async move {
        let person_id = match ctx.auth(&req) {
            Ok(p) => p,
            Err(resp) => return resp,
        };
        match ctx.providers.worker_view(&person_id) {
            Ok(view) => ok_json(&json!({ "ok": true, "view": view })),
            Err(err) => map_err(&err),
        }
    })
}

fn handle_catalog(
    ctx: ProviderHttpCtx,
    req: AdmittedHttpRequest,
) -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>> {
    Box::pin(async move {
        if let Err(resp) = ctx.auth(&req) {
            return resp;
        }
        let query = parse_catalog_query(req.query.as_deref());
        match ctx.providers.catalog(&query) {
            Ok(page) => ok_json(&json!({ "ok": true, "catalog": page })),
            Err(err) => map_err(&err),
        }
    })
}

fn handle_api_key(
    ctx: ProviderHttpCtx,
    req: AdmittedHttpRequest,
) -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>> {
    Box::pin(async move {
        let person_id = match ctx.auth(&req) {
            Ok(p) => p,
            Err(resp) => return resp,
        };
        let body: ApiKeyBody = match parse_body(&req) {
            Ok(b) => b,
            Err(resp) => return resp,
        };
        let params = RegisterApiKeyParams {
            person_id,
            account_id: body.account_id,
            provider_kind: body.provider_kind,
            label: body.label,
            api_key: body.api_key,
            endpoint_url: body.endpoint_url,
        };
        match ctx.providers.register_api_key_account(params) {
            Ok(acct) => ok_json(&json!({ "ok": true, "account": acct })),
            Err(err) => map_err(&err),
        }
    })
}

fn handle_oauth(
    ctx: ProviderHttpCtx,
    req: AdmittedHttpRequest,
) -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>> {
    Box::pin(async move {
        let person_id = match ctx.auth(&req) {
            Ok(p) => p,
            Err(resp) => return resp,
        };
        let body: OAuthBody = match parse_body(&req) {
            Ok(b) => b,
            Err(resp) => return resp,
        };
        let params = RegisterOAuthParams {
            person_id,
            account_id: body.account_id,
            provider_kind: body.provider_kind,
            label: body.label,
            grant_id: body.grant_id,
            access_token: body.access_token,
            expires_at_ms: body.expires_at_ms,
            endpoint_url: body.endpoint_url,
        };
        match ctx.providers.register_oauth_account(params) {
            Ok(acct) => ok_json(&json!({ "ok": true, "account": acct })),
            Err(err) => map_err(&err),
        }
    })
}

fn handle_env(
    ctx: ProviderHttpCtx,
    req: AdmittedHttpRequest,
) -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>> {
    Box::pin(async move {
        let person_id = match ctx.auth(&req) {
            Ok(p) => p,
            Err(resp) => return resp,
        };
        let body: EnvBody = match parse_body(&req) {
            Ok(b) => b,
            Err(resp) => return resp,
        };
        let params = RegisterEnvParams {
            person_id,
            account_id: body.account_id,
            provider_kind: body.provider_kind,
            label: body.label,
            env_var: body.env_var,
            endpoint_url: body.endpoint_url,
        };
        match ctx.providers.register_env_account(params) {
            Ok(acct) => ok_json(&json!({ "ok": true, "account": acct })),
            Err(err) => map_err(&err),
        }
    })
}

fn handle_endpoint(
    ctx: ProviderHttpCtx,
    req: AdmittedHttpRequest,
) -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>> {
    Box::pin(async move {
        let person_id = match ctx.auth(&req) {
            Ok(p) => p,
            Err(resp) => return resp,
        };
        let body: EndpointBody = match parse_body(&req) {
            Ok(b) => b,
            Err(resp) => return resp,
        };
        match ctx
            .providers
            .update_custom_endpoint(&person_id, &body.account_id, &body.endpoint_url)
        {
            Ok(acct) => ok_json(&json!({ "ok": true, "account": acct })),
            Err(err) => map_err(&err),
        }
    })
}

fn handle_refresh(
    ctx: ProviderHttpCtx,
    req: AdmittedHttpRequest,
) -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>> {
    Box::pin(async move {
        let person_id = match ctx.auth(&req) {
            Ok(p) => p,
            Err(resp) => return resp,
        };
        let body: RefreshBody = match parse_body(&req) {
            Ok(b) => b,
            Err(resp) => return resp,
        };
        match ctx
            .providers
            .refresh_oauth_account(&person_id, &body.account_id, body.expected_epoch)
            .await
        {
            Ok(out) => ok_json(&json!({
                "ok": true,
                "newEpoch": out.new_epoch,
                "expiresAtMs": out.expires_at_ms,
                "coalesced": out.coalesced,
            })),
            Err(err) => map_err(&err),
        }
    })
}

fn handle_revoke(
    ctx: ProviderHttpCtx,
    req: AdmittedHttpRequest,
) -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>> {
    Box::pin(async move {
        let person_id = match ctx.auth(&req) {
            Ok(p) => p,
            Err(resp) => return resp,
        };
        let body: RevokeBody = match parse_body(&req) {
            Ok(b) => b,
            Err(resp) => return resp,
        };
        match ctx.providers.revoke_account(&person_id, &body.account_id) {
            Ok(acct) => ok_json(&json!({ "ok": true, "account": acct })),
            Err(err) => map_err(&err),
        }
    })
}

fn handle_select(
    ctx: ProviderHttpCtx,
    req: AdmittedHttpRequest,
) -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>> {
    Box::pin(async move {
        let person_id = match ctx.auth(&req) {
            Ok(p) => p,
            Err(resp) => return resp,
        };
        let body: SelectBody = match parse_body(&req) {
            Ok(b) => b,
            Err(resp) => return resp,
        };
        match ctx.providers.select_model(&person_id, &body.account_id, &body.model_id) {
            Ok(selected) => ok_json(&json!({ "ok": true, "selected": selected })),
            Err(err) => map_err(&err),
        }
    })
}

fn handle_models_json_get(
    ctx: ProviderHttpCtx,
    req: AdmittedHttpRequest,
) -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>> {
    Box::pin(async move {
        if let Err(resp) = ctx.auth(&req) {
            return resp;
        }
        match ctx.providers.models_json_store().snapshot() {
            Ok(snap) => ok_json(&json!({ "ok": true, "modelsJson": snap })),
            Err(err) => map_err(&err),
        }
    })
}

fn handle_models_json_post(
    ctx: ProviderHttpCtx,
    req: AdmittedHttpRequest,
) -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>> {
    Box::pin(async move {
        if let Err(resp) = ctx.auth(&req) {
            return resp;
        }
        let file: ModelsJsonFile = match parse_body(&req) {
            Ok(f) => f,
            Err(resp) => return resp,
        };
        match ctx.providers.write_models_json(file) {
            Ok(snap) => ok_json(&json!({ "ok": true, "modelsJson": snap })),
            Err(err) => map_err(&err),
        }
    })
}

fn handle_models_json_reload(
    ctx: ProviderHttpCtx,
    req: AdmittedHttpRequest,
) -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>> {
    Box::pin(async move {
        if let Err(resp) = ctx.auth(&req) {
            return resp;
        }
        match ctx.providers.reload_models_json() {
            Ok((snap, changed)) => ok_json(&json!({ "ok": true, "changed": changed, "modelsJson": snap })),
            Err(err) => map_err(&err),
        }
    })
}
