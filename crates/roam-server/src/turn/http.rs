//! Authenticated HTTP and WebSocket routes (`/_pi-roam/harness/*`, mirrored under `/_p4/harness/*`)
//! for `TurnDriver` and `ThingHarness`.

use super::driver::{ImageInput, StartTurnInput, ThingHarness};
use super::provider::HttpSseProvider;
use super::tools::{SessionAccessContext, ToolDispatcher};
use super::types::{QueuedInputKind, TurnDeadline, TurnError};
use crate::http::parser::ParsedHttpRequest;
use crate::http::router::{
    AdmittedHttpRequest, AsyncRouteHandler, BASE_PREFIX, HttpRouter, OLD_BASE_PREFIX, RoamHttpResponse, write_response,
};
use crate::identity::http::authenticate_http_request;
use crate::identity::{IdentityStore, extract_ws_subprotocol_token, wall_now_ms};
use crate::things_admin::ShareRole;
use crate::ws::validate_ws_upgrade_headers;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use websocket::{Message, MessageDecoder, accept_key, encode_message};

pub const HARNESS_STATE_PATH: &str = "/_pi-roam/harness/state";
pub const HARNESS_TURN_PATH: &str = "/_pi-roam/harness/turn";
pub const HARNESS_CANCEL_PATH: &str = "/_pi-roam/harness/cancel";
pub const HARNESS_QUEUE_PATH: &str = "/_pi-roam/harness/queue";
pub const HARNESS_COMPACT_PATH: &str = "/_pi-roam/harness/compact";
pub const HARNESS_RESTART_WORKER_PATH: &str = "/_pi-roam/harness/restart-worker";
pub const HARNESS_WS_PATH: &str = "/_pi-roam/harness/ws";
pub const HARNESS_WS_COMPAT_PATH: &str = "/_p4/harness/ws";
pub const HARNESS_WS_SUBPROTOCOL: &str = "pi.harness.v1";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartTurnBody {
    session_id: String,
    #[serde(default)]
    provider_url: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    account_id: Option<String>,
    #[serde(default)]
    use_selected_provider: bool,
    #[serde(default)]
    required_capabilities: Option<crate::providers::RequiredCapabilities>,
    prompt: String,
    #[serde(default)]
    deadline_ms: Option<u64>,
    #[serde(default)]
    tool_timeout_ms: Option<u64>,
    #[serde(default)]
    async_mode: bool,
    #[serde(default)]
    image: Option<ImageInput>,
}

struct TurnTarget {
    provider_url: String,
    model: String,
    resolved_account: Option<(String, String)>,
}

fn resolve_turn_target(
    harness: &ThingHarness,
    person_id: &str,
    body: &StartTurnBody,
) -> Result<TurnTarget, RoamHttpResponse> {
    let explicit_url = body.provider_url.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let use_registry = body.use_selected_provider || explicit_url.is_none() || body.account_id.is_some();
    if use_registry {
        let Some(registry) = harness.providers() else {
            return Err(json_error(
                409,
                "provider_no_selection",
                "provider registry is not attached to harness",
            ));
        };
        let req_caps = body.required_capabilities.unwrap_or_default();
        let resolved = registry
            .resolve_for_turn(
                person_id,
                body.account_id.as_deref(),
                body.model.as_deref(),
                req_caps,
                wall_now_ms(),
            )
            .map_err(|err| json_error(err.http_status(), err.code(), &err.to_string()))?;
        return Ok(TurnTarget {
            provider_url: resolved.endpoint_url,
            model: resolved.model_id.clone(),
            resolved_account: Some((resolved.account_id, resolved.model_id)),
        });
    }
    Ok(TurnTarget {
        provider_url: explicit_url.unwrap_or_default().to_owned(),
        model: body.model.clone().unwrap_or_else(default_model),
        resolved_account: None,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelBody {
    session_id: String,
    #[serde(default = "default_cancel_reason")]
    reason: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueueBody {
    session_id: String,
    kind: QueuedInputKind,
    text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CompactBody {
    session_id: String,
    summary: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RestartWorkerBody {
    session_id: String,
}

fn default_model() -> String {
    "fixture-stream-1".to_owned()
}

fn default_cancel_reason() -> String {
    "cancelled by operator".to_owned()
}

fn json_error(status: u16, code: &str, message: &str) -> RoamHttpResponse {
    let body = serde_json::to_vec(&json!({ "ok": false, "error": code, "message": message }))
        .unwrap_or_else(|_| b"{}".to_vec());
    RoamHttpResponse::new(status, body)
        .with_header("Content-Type", "application/json; charset=utf-8")
        .with_header("Cache-Control", "no-store")
        .with_header("X-Content-Type-Options", "nosniff")
}

fn ok_json_value(val: &Value) -> RoamHttpResponse {
    RoamHttpResponse::ok_json(val)
        .with_header("Cache-Control", "no-store")
        .with_header("X-Content-Type-Options", "nosniff")
}

fn map_turn_error(err: &TurnError) -> RoamHttpResponse {
    let status = match err {
        TurnError::AlreadyRunning { .. } => 409,
        TurnError::Cancelled => 409,
        TurnError::EpochFenced { .. } => 409,
        TurnError::InvalidRequest(_) => 400,
        TurnError::Unauthorized(_) => 403,
        TurnError::NotFound(_) => 404,
        TurnError::Storage(_) | TurnError::Provider(_) => 500,
    };
    json_error(status, err.code(), &err.to_string())
}

fn require_auth(identity: &IdentityStore, req: &AdmittedHttpRequest) -> Result<String, RoamHttpResponse> {
    authenticate_http_request(identity, req, wall_now_ms())
        .map(|s| s.person_id)
        .map_err(|_| json_error(401, "unauthorized", "valid sign-in session required"))
}

fn query_param(query: Option<&str>, key: &str) -> Option<String> {
    let q = query?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(v.to_owned());
        }
    }
    None
}

fn register_mirrored_async(router: &HttpRouter, method: &str, primary_path: &str, handler: AsyncRouteHandler) {
    let _ = router.register_async_route("pi.harness", method, primary_path, Arc::clone(&handler));
    if let Some(rest) = primary_path.strip_prefix(BASE_PREFIX) {
        let compat_path = format!("{OLD_BASE_PREFIX}{rest}");
        let _ = router.register_async_route("pi.harness", method, &compat_path, handler);
    }
}

/// Mounts authenticated `/_pi-roam/harness/*` and `/_p4/harness/*` HTTP routes on `router`.
pub fn mount_harness_routes(router: &HttpRouter, harness: Arc<ThingHarness>, identity: Arc<IdentityStore>) {
    {
        let h = Arc::clone(&harness);
        let id = Arc::clone(&identity);
        register_mirrored_async(
            router,
            "GET",
            HARNESS_STATE_PATH,
            Arc::new(move |req| {
                let h = Arc::clone(&h);
                let id = Arc::clone(&id);
                Box::pin(async move {
                    if let Err(resp) = require_auth(&id, &req) {
                        return resp;
                    }
                    let session_id =
                        query_param(req.query.as_deref(), "sessionId").unwrap_or_else(|| "default".to_owned());
                    match h.driver_for(&session_id) {
                        Ok(driver) => {
                            let snapshot = driver.snapshot();
                            let tools = driver.tools().definitions();
                            ok_json_value(&json!({
                                "ok": true,
                                "snapshot": snapshot,
                                "tools": tools,
                            }))
                        }
                        Err(err) => map_turn_error(&err),
                    }
                })
            }),
        );
    }

    {
        let h = Arc::clone(&harness);
        let id = Arc::clone(&identity);
        register_mirrored_async(
            router,
            "POST",
            HARNESS_TURN_PATH,
            Arc::new(move |req| {
                let h = Arc::clone(&h);
                let id = Arc::clone(&id);
                Box::pin(async move {
                    let person_id = match require_auth(&id, &req) {
                        Ok(pid) => pid,
                        Err(resp) => return resp,
                    };
                    let body: StartTurnBody = match serde_json::from_slice(&req.body) {
                        Ok(b) => b,
                        Err(err) => return json_error(400, "invalid_json", &err.to_string()),
                    };
                    let target = match resolve_turn_target(&h, &person_id, &body) {
                        Ok(t) => t,
                        Err(resp) => return resp,
                    };
                    let provider = match HttpSseProvider::parse(&target.provider_url) {
                        Ok(p) => p,
                        Err(err) => return map_turn_error(&err),
                    };
                    let driver = match h.driver_for(&body.session_id) {
                        Ok(d) => d,
                        Err(err) => return map_turn_error(&err),
                    };
                    let mut deadline = TurnDeadline::default();
                    if let Some(ms) = body.deadline_ms {
                        deadline.turn_timeout_ms = ms;
                    }
                    if let Some(ms) = body.tool_timeout_ms {
                        deadline.tool_timeout_ms = ms;
                    }
                    let input = StartTurnInput {
                        model: target.model,
                        prompt: body.prompt,
                        deadline,
                        access: SessionAccessContext {
                            person_id: person_id.clone(),
                            role: ShareRole::Admin,
                            work_lease_id: format!("work-{}", body.session_id),
                            epoch: driver.current_epoch(),
                            ..SessionAccessContext::default()
                        },
                        image: body.image,
                    };

                    if body.async_mode {
                        let drv = Arc::clone(&driver);
                        tokio::spawn(async move {
                            let _ = drv.run_turn(&provider, input).await;
                        });
                        return ok_json_value(&json!({
                            "ok": true,
                            "accepted": true,
                            "sessionId": body.session_id,
                            "workerEpoch": driver.current_epoch(),
                        }));
                    }

                    let before_usage = driver.snapshot().usage_total;
                    match driver.run_turn(&provider, input).await {
                        Ok(provenance) => {
                            let snapshot = driver.snapshot();
                            if let (Some(reg), Some((acct_id, model_id))) =
                                (h.providers(), target.resolved_account.as_ref())
                            {
                                let prompt_delta = snapshot
                                    .usage_total
                                    .input_tokens
                                    .saturating_sub(before_usage.input_tokens);
                                let completion_delta = snapshot
                                    .usage_total
                                    .output_tokens
                                    .saturating_sub(before_usage.output_tokens);
                                // Usage accounting is best-effort telemetry after a completed turn.
                                drop(reg.record_turn_usage(
                                    &person_id,
                                    acct_id,
                                    model_id,
                                    prompt_delta,
                                    completion_delta,
                                ));
                            }
                            ok_json_value(&json!({
                                "ok": true,
                                "provenance": provenance,
                                "snapshot": snapshot,
                            }))
                        }
                        Err(err) => map_turn_error(&err),
                    }
                })
            }),
        );
    }

    {
        let h = Arc::clone(&harness);
        let id = Arc::clone(&identity);
        register_mirrored_async(
            router,
            "POST",
            HARNESS_CANCEL_PATH,
            Arc::new(move |req| {
                let h = Arc::clone(&h);
                let id = Arc::clone(&id);
                Box::pin(async move {
                    if let Err(resp) = require_auth(&id, &req) {
                        return resp;
                    }
                    let body: CancelBody = match serde_json::from_slice(&req.body) {
                        Ok(b) => b,
                        Err(err) => return json_error(400, "invalid_json", &err.to_string()),
                    };
                    let driver = match h.driver_for(&body.session_id) {
                        Ok(d) => d,
                        Err(err) => return map_turn_error(&err),
                    };
                    match driver.cancel_active_turn(body.reason) {
                        Ok(cancelled_turn_id) => ok_json_value(&json!({
                            "ok": true,
                            "cancelledTurnId": cancelled_turn_id,
                            "snapshot": driver.snapshot(),
                        })),
                        Err(err) => map_turn_error(&err),
                    }
                })
            }),
        );
    }

    {
        let h = Arc::clone(&harness);
        let id = Arc::clone(&identity);
        register_mirrored_async(
            router,
            "POST",
            HARNESS_QUEUE_PATH,
            Arc::new(move |req| {
                let h = Arc::clone(&h);
                let id = Arc::clone(&id);
                Box::pin(async move {
                    if let Err(resp) = require_auth(&id, &req) {
                        return resp;
                    }
                    let body: QueueBody = match serde_json::from_slice(&req.body) {
                        Ok(b) => b,
                        Err(err) => return json_error(400, "invalid_json", &err.to_string()),
                    };
                    let driver = match h.driver_for(&body.session_id) {
                        Ok(d) => d,
                        Err(err) => return map_turn_error(&err),
                    };
                    match driver.enqueue_input(body.kind, body.text) {
                        Ok(item) => ok_json_value(&json!({
                            "ok": true,
                            "item": item,
                            "snapshot": driver.snapshot(),
                        })),
                        Err(err) => map_turn_error(&err),
                    }
                })
            }),
        );
    }

    {
        let h = Arc::clone(&harness);
        let id = Arc::clone(&identity);
        register_mirrored_async(
            router,
            "POST",
            HARNESS_COMPACT_PATH,
            Arc::new(move |req| {
                let h = Arc::clone(&h);
                let id = Arc::clone(&id);
                Box::pin(async move {
                    if let Err(resp) = require_auth(&id, &req) {
                        return resp;
                    }
                    let body: CompactBody = match serde_json::from_slice(&req.body) {
                        Ok(b) => b,
                        Err(err) => return json_error(400, "invalid_json", &err.to_string()),
                    };
                    let driver = match h.driver_for(&body.session_id) {
                        Ok(d) => d,
                        Err(err) => return map_turn_error(&err),
                    };
                    match driver.compact(body.summary) {
                        Ok(marker) => ok_json_value(&json!({
                            "ok": true,
                            "marker": marker,
                            "snapshot": driver.snapshot(),
                        })),
                        Err(err) => map_turn_error(&err),
                    }
                })
            }),
        );
    }

    {
        let h = Arc::clone(&harness);
        let id = Arc::clone(&identity);
        register_mirrored_async(
            router,
            "POST",
            HARNESS_RESTART_WORKER_PATH,
            Arc::new(move |req| {
                let h = Arc::clone(&h);
                let id = Arc::clone(&id);
                Box::pin(async move {
                    if let Err(resp) = require_auth(&id, &req) {
                        return resp;
                    }
                    let body: RestartWorkerBody = match serde_json::from_slice(&req.body) {
                        Ok(b) => b,
                        Err(err) => return json_error(400, "invalid_json", &err.to_string()),
                    };
                    let driver = match h.driver_for(&body.session_id) {
                        Ok(d) => d,
                        Err(err) => return map_turn_error(&err),
                    };
                    match driver.reopen_worker() {
                        Ok((worker_epoch, recovered, snapshot)) => ok_json_value(&json!({
                            "ok": true,
                            "workerEpoch": worker_epoch,
                            "recoveredAmbiguousCalls": recovered,
                            "snapshot": snapshot,
                        })),
                        Err(err) => map_turn_error(&err),
                    }
                })
            }),
        );
    }
}

/// Handles WebSocket upgrade on `/_pi-roam/harness/ws` (and `/_p4/harness/ws`), streaming
/// `HarnessStreamEvent` JSON text frames immediately as provider chunks and tool results arrive.
pub async fn handle_harness_ws_upgrade(
    mut stream: TcpStream,
    req: ParsedHttpRequest,
    router: &HttpRouter,
    harness: Arc<ThingHarness>,
) {
    let sec_key = match validate_ws_upgrade_headers(&req) {
        Ok(k) => k.to_owned(),
        Err(resp) => {
            write_response(&mut stream, &resp, true).await;
            return;
        }
    };

    let protocols = req.header_values("sec-websocket-protocol");
    let bearer = extract_ws_subprotocol_token(&protocols).or_else(|| {
        req.first_header("authorization")
            .and_then(|v| {
                let t = v.trim();
                t.strip_prefix("Bearer ").or_else(|| t.strip_prefix("bearer "))
            })
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    });

    if let Some(identity) = router.identity() {
        let Some(token) = bearer else {
            write_response(
                &mut stream,
                &json_error(401, "unauthorized", "bearer token required"),
                true,
            )
            .await;
            return;
        };
        if identity.authenticate_bearer(&token, None, wall_now_ms()).is_err() {
            write_response(
                &mut stream,
                &json_error(401, "unauthorized", "invalid bearer token"),
                true,
            )
            .await;
            return;
        }
    }

    let session_id = query_param(req.query.as_deref(), "sessionId").unwrap_or_else(|| "default".to_owned());
    let driver = match harness.driver_for(&session_id) {
        Ok(d) => d,
        Err(err) => {
            write_response(&mut stream, &map_turn_error(&err), true).await;
            return;
        }
    };

    let accept = accept_key(&sec_key);
    let negotiated = protocols
        .iter()
        .flat_map(|h| h.split(','))
        .map(str::trim)
        .any(|p| p == HARNESS_WS_SUBPROTOCOL);
    let response = if negotiated {
        format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: {HARNESS_WS_SUBPROTOCOL}\r\n\r\n"
        )
    } else {
        format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        )
    };
    if stream.write_all(response.as_bytes()).await.is_err() {
        return;
    }
    let _ = stream.set_nodelay(true);

    let mut rx = driver.subscribe();
    let (mut reader, mut writer) = stream.into_split();

    // Send initial snapshot frame immediately upon connect.
    if let Ok(init_json) = serde_json::to_string(&json!({
        "event": "snapshot",
        "snapshot": driver.snapshot(),
        "tools": driver.tools().definitions(),
    })) {
        let frame = encode_message(&Message::Text(init_json), None);
        if writer.write_all(&frame).await.is_err() {
            return;
        }
    }

    let mut read_buf = [0u8; 2048];
    let mut decoder = MessageDecoder::server(64 * 1024);

    loop {
        tokio::select! {
            ev = rx.recv() => match ev {
                Ok(event) => {
                    if let Ok(payload) = serde_json::to_string(&event) {
                        let frame = encode_message(&Message::Text(payload), None);
                        if writer.write_all(&frame).await.is_err() {
                            break;
                        }
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            },
            read_res = reader.read(&mut read_buf) => match read_res {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if let Ok(msgs) = decoder.push(&read_buf[..n]) {
                        for msg in msgs {
                            match msg {
                                Message::Ping(data) => {
                                    let pong = encode_message(&Message::Pong(data), None);
                                    if writer.write_all(&pong).await.is_err() {
                                        return;
                                    }
                                }
                                Message::Close(_, _) => return,
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
    }
}
