//! Authenticated HTTP routes (`/ _pi-roam/workers/*` mirrored under `/_p4/workers/*`)
//! and local control-socket command handlers for session worker supervision.

use super::supervisor::{WorkerSupervisor, WorkerSupervisorError};
use crate::http::{AdmittedHttpRequest, BASE_PREFIX, HttpRouter, OLD_BASE_PREFIX, RoamHttpResponse};
use crate::identity::http::authenticate_http_request;
use crate::identity::{IdentityStore, wall_now_ms};
use crate::local::LocalAnswer;
use roam_core::SessionId;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

pub const WORKERS_STATUS_PATH: &str = "/_pi-roam/workers/status";
pub const WORKERS_ENSURE_PATH: &str = "/_pi-roam/workers/ensure";
pub const WORKERS_STOP_PATH: &str = "/_pi-roam/workers/stop";
pub const WORKERS_RETRY_PATH: &str = "/_pi-roam/workers/retry";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EnsureWorkerBody {
    session_id: String,
    #[serde(default = "default_gen_id")]
    gen_id: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StopWorkerBody {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default = "default_wait_secs")]
    wait_secs: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RetryWorkerBody {
    session_id: String,
    #[serde(default = "default_gen_id")]
    gen_id: u64,
}

const fn default_gen_id() -> u64 {
    1
}

const fn default_wait_secs() -> f64 {
    2.0
}

fn json_error(status: u16, code: &str, message: &str) -> RoamHttpResponse {
    let body = serde_json::to_vec(&json!({ "ok": false, "error": code, "message": message }))
        .unwrap_or_else(|_| b"{}".to_vec());
    RoamHttpResponse::new(status, body)
        .with_header("Content-Type", "application/json; charset=utf-8")
        .with_header("Cache-Control", "no-store")
        .with_header("X-Content-Type-Options", "nosniff")
}

fn map_supervisor_error(err: &WorkerSupervisorError) -> RoamHttpResponse {
    let status = match err {
        WorkerSupervisorError::ServerStopping => 503,
        WorkerSupervisorError::Exhausted { .. } | WorkerSupervisorError::Backoff { .. } => 409,
        WorkerSupervisorError::NotFound(_) => 404,
        WorkerSupervisorError::SpawnFailed(_) | WorkerSupervisorError::Internal(_) => 500,
    };
    json_error(status, err.code(), &err.to_string())
}

fn ok_json_value(val: &Value) -> RoamHttpResponse {
    RoamHttpResponse::ok_json(val)
        .with_header("Cache-Control", "no-store")
        .with_header("X-Content-Type-Options", "nosniff")
}

fn require_auth(identity: &IdentityStore, req: &AdmittedHttpRequest) -> Result<(), RoamHttpResponse> {
    authenticate_http_request(identity, req, wall_now_ms())
        .map(|_| ())
        .map_err(|_| json_error(401, "unauthorized", "valid sign-in session required"))
}

fn parse_session_id(raw: &str) -> Result<SessionId, RoamHttpResponse> {
    raw.parse::<SessionId>()
        .map_err(|err| json_error(400, "invalid_session_id", &err.to_string()))
}

fn register_mirrored_async(
    router: &HttpRouter,
    method: &str,
    primary_path: &str,
    handler: crate::http::router::AsyncRouteHandler,
) {
    let _ = router.register_async_route("pi.runner", method, primary_path, Arc::clone(&handler));
    if let Some(rest) = primary_path.strip_prefix(BASE_PREFIX) {
        let compat_path = format!("{OLD_BASE_PREFIX}{rest}");
        let _ = router.register_async_route("pi.runner", method, &compat_path, handler);
    }
}

/// Mounts authenticated `/_pi-roam/workers/*` and `/_p4/workers/*` routes on `router`.
pub fn mount_worker_routes(router: &HttpRouter, supervisor: Arc<WorkerSupervisor>, identity: Arc<IdentityStore>) {
    {
        let sup = Arc::clone(&supervisor);
        let id = Arc::clone(&identity);
        register_mirrored_async(
            router,
            "GET",
            WORKERS_STATUS_PATH,
            Arc::new(move |req| {
                let sup = Arc::clone(&sup);
                let id = Arc::clone(&id);
                Box::pin(async move {
                    if let Err(resp) = require_auth(&id, &req) {
                        return resp;
                    }
                    ok_json_value(&json!({ "ok": true, "workers": sup.status() }))
                })
            }),
        );
    }

    {
        let sup = Arc::clone(&supervisor);
        let id = Arc::clone(&identity);
        register_mirrored_async(
            router,
            "POST",
            WORKERS_ENSURE_PATH,
            Arc::new(move |req| {
                let sup = Arc::clone(&sup);
                let id = Arc::clone(&id);
                Box::pin(async move {
                    if let Err(resp) = require_auth(&id, &req) {
                        return resp;
                    }
                    let body: EnsureWorkerBody = match serde_json::from_slice(&req.body) {
                        Ok(b) => b,
                        Err(err) => return json_error(400, "invalid_body", &err.to_string()),
                    };
                    let sid = match parse_session_id(&body.session_id) {
                        Ok(s) => s,
                        Err(resp) => return resp,
                    };
                    match sup.ensure_worker(&sid, body.gen_id).await {
                        Ok(lease) => ok_json_value(&json!({ "ok": true, "lease": lease })),
                        Err(err) => map_supervisor_error(&err),
                    }
                })
            }),
        );
    }

    {
        let sup = Arc::clone(&supervisor);
        let id = Arc::clone(&identity);
        register_mirrored_async(
            router,
            "POST",
            WORKERS_STOP_PATH,
            Arc::new(move |req| {
                let sup = Arc::clone(&sup);
                let id = Arc::clone(&id);
                Box::pin(async move {
                    if let Err(resp) = require_auth(&id, &req) {
                        return resp;
                    }
                    let body: StopWorkerBody = if req.body.is_empty() {
                        StopWorkerBody {
                            session_id: None,
                            wait_secs: default_wait_secs(),
                        }
                    } else {
                        match serde_json::from_slice(&req.body) {
                            Ok(b) => b,
                            Err(err) => return json_error(400, "invalid_body", &err.to_string()),
                        }
                    };
                    let wait = Duration::from_secs_f64(body.wait_secs.clamp(0.1, 60.0));
                    if let Some(raw_sid) = body.session_id {
                        let sid = match parse_session_id(&raw_sid) {
                            Ok(s) => s,
                            Err(resp) => return resp,
                        };
                        match sup.stop_worker(&sid, wait).await {
                            Ok(entry) => ok_json_value(&json!({ "ok": true, "worker": entry })),
                            Err(err) => map_supervisor_error(&err),
                        }
                    } else {
                        let report = sup.stop_all(wait).await;
                        ok_json_value(&json!({ "ok": true, "report": report }))
                    }
                })
            }),
        );
    }

    {
        let sup = Arc::clone(&supervisor);
        let id = Arc::clone(&identity);
        register_mirrored_async(
            router,
            "POST",
            WORKERS_RETRY_PATH,
            Arc::new(move |req| {
                let sup = Arc::clone(&sup);
                let id = Arc::clone(&id);
                Box::pin(async move {
                    if let Err(resp) = require_auth(&id, &req) {
                        return resp;
                    }
                    let body: RetryWorkerBody = match serde_json::from_slice(&req.body) {
                        Ok(b) => b,
                        Err(err) => return json_error(400, "invalid_body", &err.to_string()),
                    };
                    let sid = match parse_session_id(&body.session_id) {
                        Ok(s) => s,
                        Err(resp) => return resp,
                    };
                    match sup.retry_worker(&sid, body.gen_id).await {
                        Ok(lease) => ok_json_value(&json!({ "ok": true, "lease": lease })),
                        Err(err) => map_supervisor_error(&err),
                    }
                })
            }),
        );
    }
}

/// Handles `workers.*` commands received over the authenticated local control Unix socket.
pub async fn handle_local_worker_command(
    supervisor: &Arc<WorkerSupervisor>,
    cmd: &str,
    args: Option<&Value>,
) -> LocalAnswer {
    match cmd {
        "workers.status" => LocalAnswer::Answer {
            value: json!({ "workers": supervisor.status() }),
        },
        "workers.ensure" => {
            let Some(raw_sid) = args.and_then(|v| v.get("sessionId")).and_then(Value::as_str) else {
                return LocalAnswer::Error {
                    code: "invalid_args".to_owned(),
                    message: "missing required `sessionId`".to_owned(),
                };
            };
            let gen_id = args.and_then(|v| v.get("genId")).and_then(Value::as_u64).unwrap_or(1);
            let Ok(sid) = raw_sid.parse::<SessionId>() else {
                return LocalAnswer::Error {
                    code: "invalid_session_id".to_owned(),
                    message: format!("invalid sessionId `{raw_sid}`"),
                };
            };
            match supervisor.ensure_worker(&sid, gen_id).await {
                Ok(lease) => LocalAnswer::Answer {
                    value: json!({ "lease": lease }),
                },
                Err(err) => LocalAnswer::Error {
                    code: err.code().to_owned(),
                    message: err.to_string(),
                },
            }
        }
        "workers.retry" => {
            let Some(raw_sid) = args.and_then(|v| v.get("sessionId")).and_then(Value::as_str) else {
                return LocalAnswer::Error {
                    code: "invalid_args".to_owned(),
                    message: "missing required `sessionId`".to_owned(),
                };
            };
            let gen_id = args.and_then(|v| v.get("genId")).and_then(Value::as_u64).unwrap_or(1);
            let Ok(sid) = raw_sid.parse::<SessionId>() else {
                return LocalAnswer::Error {
                    code: "invalid_session_id".to_owned(),
                    message: format!("invalid sessionId `{raw_sid}`"),
                };
            };
            match supervisor.retry_worker(&sid, gen_id).await {
                Ok(lease) => LocalAnswer::Answer {
                    value: json!({ "lease": lease }),
                },
                Err(err) => LocalAnswer::Error {
                    code: err.code().to_owned(),
                    message: err.to_string(),
                },
            }
        }
        "workers.stop" => {
            let wait_secs = args
                .and_then(|v| v.get("waitSecs"))
                .and_then(Value::as_f64)
                .unwrap_or(2.0)
                .clamp(0.1, 60.0);
            let wait = Duration::from_secs_f64(wait_secs);
            if let Some(raw_sid) = args.and_then(|v| v.get("sessionId")).and_then(Value::as_str) {
                let Ok(sid) = raw_sid.parse::<SessionId>() else {
                    return LocalAnswer::Error {
                        code: "invalid_session_id".to_owned(),
                        message: format!("invalid sessionId `{raw_sid}`"),
                    };
                };
                match supervisor.stop_worker(&sid, wait).await {
                    Ok(worker) => LocalAnswer::Answer {
                        value: json!({ "worker": worker }),
                    },
                    Err(err) => LocalAnswer::Error {
                        code: err.code().to_owned(),
                        message: err.to_string(),
                    },
                }
            } else {
                let report = supervisor.stop_all(wait).await;
                LocalAnswer::Answer {
                    value: json!({ "report": report }),
                }
            }
        }
        other => LocalAnswer::Error {
            code: "unknown_command".to_owned(),
            message: format!("unknown worker command `{other}`"),
        },
    }
}
