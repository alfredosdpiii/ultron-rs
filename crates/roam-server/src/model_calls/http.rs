use super::service::ModelCallService;
use super::types::{ClassifyRequest, ImageGenRequest, ModelCallError, ModelCapability, ModelEndpointSpec};
use crate::http::router::AsyncRouteHandler;
use crate::http::{AdmittedHttpRequest, HttpRouter, RoamHttpResponse};
use crate::identity::http::authenticate_http_request;
use crate::identity::{IdentityStore, wall_now_ms};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

pub const MODEL_CALLS_MODELS_PATH: &str = "/_ultron-roam/model-calls/models";
pub const MODEL_CALLS_MODELS_TOGGLE_PATH: &str = "/_ultron-roam/model-calls/models/toggle";
pub const MODEL_CALLS_IMAGE_GEN_PATH: &str = "/_ultron-roam/model-calls/image-gen";
pub const MODEL_CALLS_CLASSIFY_PATH: &str = "/_ultron-roam/model-calls/classify";
pub const MODEL_CALLS_RECORDS_PATH: &str = "/_ultron-roam/model-calls/records";
pub const MODEL_CALLS_BLOBS_PATH: &str = "/_ultron-roam/model-calls/blobs";
pub const MODEL_CALLS_CANCEL_PATH: &str = "/_ultron-roam/model-calls/cancel";

type AsyncEndpointFn =
    fn(Arc<ModelCallService>, AdmittedHttpRequest) -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>>;

const ROUTE_TABLE: &[(&str, &str, AsyncEndpointFn)] = &[
    ("GET", MODEL_CALLS_MODELS_PATH, handle_list_models),
    ("POST", MODEL_CALLS_MODELS_PATH, handle_register_model),
    ("POST", MODEL_CALLS_MODELS_TOGGLE_PATH, handle_toggle_model),
    ("POST", MODEL_CALLS_IMAGE_GEN_PATH, handle_image_gen),
    ("POST", MODEL_CALLS_CLASSIFY_PATH, handle_classify),
    ("GET", MODEL_CALLS_RECORDS_PATH, handle_get_records),
    ("GET", MODEL_CALLS_BLOBS_PATH, handle_get_blob),
    ("POST", MODEL_CALLS_CANCEL_PATH, handle_cancel),
];

pub fn register_model_call_routes(router: &HttpRouter, identity: Arc<IdentityStore>, service: Arc<ModelCallService>) {
    let mut routes: BTreeMap<String, AsyncRouteHandler> = BTreeMap::new();
    for &(method, path, handler_fn) in ROUTE_TABLE {
        let id = Arc::clone(&identity);
        let svc = Arc::clone(&service);
        routes.insert(
            format!("{method} {path}"),
            Arc::new(move |req| {
                let id = Arc::clone(&id);
                let svc = Arc::clone(&svc);
                Box::pin(async move {
                    if let Err(err) = authenticate_http_request(&id, &req, wall_now_ms()) {
                        return err_json(401, "unauthorized", &err.to_string());
                    }
                    handler_fn(svc, req).await
                })
            }),
        );
    }
    drop(router.register_base_async_routes("pi.model-tools", routes));
}

fn handle_list_models(
    svc: Arc<ModelCallService>,
    req: AdmittedHttpRequest,
) -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>> {
    Box::pin(async move {
        let cap_raw = query_param(req.query.as_deref(), "capability");
        let capability = match cap_raw.as_deref() {
            None | Some("") => None,
            Some(v) => match ModelCapability::parse(v) {
                Some(c) => Some(c),
                None => return err_json(400, "invalid_request", &format!("unknown capability: {v}")),
            },
        };
        let include_disabled = query_param(req.query.as_deref(), "includeDisabled").as_deref() == Some("true");
        match svc.list_eligible_models(capability, include_disabled) {
            Ok(models) => RoamHttpResponse::ok_json(&json!({ "models": models })),
            Err(err) => model_err_response(&err),
        }
    })
}

fn handle_register_model(
    svc: Arc<ModelCallService>,
    req: AdmittedHttpRequest,
) -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>> {
    Box::pin(async move {
        let parsed: ModelEndpointSpec = match serde_json::from_slice(&req.body) {
            Ok(v) => v,
            Err(err) => return err_json(400, "invalid_request", &err.to_string()),
        };
        match svc.register_model(parsed) {
            Ok(model) => RoamHttpResponse::ok_json(&json!({ "model": model })),
            Err(err) => model_err_response(&err),
        }
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToggleModelBody {
    model_id: String,
    enabled: bool,
}

fn handle_toggle_model(
    svc: Arc<ModelCallService>,
    req: AdmittedHttpRequest,
) -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>> {
    Box::pin(async move {
        let parsed: ToggleModelBody = match serde_json::from_slice(&req.body) {
            Ok(v) => v,
            Err(err) => return err_json(400, "invalid_request", &err.to_string()),
        };
        match svc.set_model_enabled(&parsed.model_id, parsed.enabled) {
            Ok(model) => RoamHttpResponse::ok_json(&json!({ "model": model })),
            Err(err) => model_err_response(&err),
        }
    })
}

fn handle_image_gen(
    svc: Arc<ModelCallService>,
    req: AdmittedHttpRequest,
) -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>> {
    Box::pin(async move {
        let parsed: ImageGenRequest = match serde_json::from_slice(&req.body) {
            Ok(v) => v,
            Err(err) => return err_json(400, "invalid_request", &err.to_string()),
        };
        match svc.invoke_image_gen(parsed).await {
            Ok(record) => RoamHttpResponse::ok_json(&json!({ "record": record })),
            Err(err) => model_err_response(&err),
        }
    })
}

fn handle_classify(
    svc: Arc<ModelCallService>,
    req: AdmittedHttpRequest,
) -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>> {
    Box::pin(async move {
        let parsed: ClassifyRequest = match serde_json::from_slice(&req.body) {
            Ok(v) => v,
            Err(err) => return err_json(400, "invalid_request", &err.to_string()),
        };
        match svc.invoke_classify(parsed).await {
            Ok(record) => RoamHttpResponse::ok_json(&json!({ "record": record })),
            Err(err) => model_err_response(&err),
        }
    })
}

fn handle_get_records(
    svc: Arc<ModelCallService>,
    req: AdmittedHttpRequest,
) -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>> {
    Box::pin(async move {
        let call_id = query_param(req.query.as_deref(), "callId");
        let account_id = query_param(req.query.as_deref(), "accountId");
        if let Some(cid) = call_id {
            match svc.get_record(&cid, account_id.as_deref()) {
                Ok(record) => RoamHttpResponse::ok_json(&json!({ "record": record })),
                Err(err) => model_err_response(&err),
            }
        } else {
            match svc.list_records(account_id.as_deref()) {
                Ok(records) => RoamHttpResponse::ok_json(&json!({ "records": records })),
                Err(err) => model_err_response(&err),
            }
        }
    })
}

fn handle_get_blob(
    svc: Arc<ModelCallService>,
    req: AdmittedHttpRequest,
) -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>> {
    Box::pin(async move {
        let Some(sha256) = query_param(req.query.as_deref(), "sha256") else {
            return err_json(400, "invalid_request", "missing sha256 query parameter");
        };
        match svc.get_blob(&sha256) {
            Ok(Some(blob)) => RoamHttpResponse::new(200, blob.bytes)
                .with_header("Content-Type", blob.mime_type)
                .with_header("Cache-Control", "private, max-age=31536000, immutable")
                .with_header("X-Content-Type-Options", "nosniff"),
            Ok(None) => err_json(404, "blob_not_found", "image blob not found"),
            Err(err) => model_err_response(&err),
        }
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelBody {
    call_id: String,
    #[serde(default)]
    account_id: Option<String>,
}

fn handle_cancel(
    svc: Arc<ModelCallService>,
    req: AdmittedHttpRequest,
) -> Pin<Box<dyn Future<Output = RoamHttpResponse> + Send>> {
    Box::pin(async move {
        let parsed: CancelBody = match serde_json::from_slice(&req.body) {
            Ok(v) => v,
            Err(err) => return err_json(400, "invalid_request", &err.to_string()),
        };
        match svc.cancel(&parsed.call_id, parsed.account_id.as_deref()) {
            Ok(record) => RoamHttpResponse::ok_json(&json!({ "record": record })),
            Err(err) => model_err_response(&err),
        }
    })
}

fn query_param(query: Option<&str>, key: &str) -> Option<String> {
    let query = query?;
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=')?;
        if k == key {
            return Some(percent_decode(v));
        }
    }
    None
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn model_err_response(err: &ModelCallError) -> RoamHttpResponse {
    err_json(err.http_status(), err.code(), &err.to_string())
}

fn err_json(status: u16, code: &str, message: &str) -> RoamHttpResponse {
    let body = serde_json::to_vec(&json!({ "error": code, "message": message })).unwrap_or_else(|_| b"{}".to_vec());
    RoamHttpResponse::new(status, body)
        .with_header("Content-Type", "application/json; charset=utf-8")
        .with_header("Cache-Control", "no-store")
        .with_header("X-Content-Type-Options", "nosniff")
}
