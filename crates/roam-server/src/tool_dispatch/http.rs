//! Authenticated `/_pi-roam/tools/*` HTTP routes mirrored under `/_p4/tools/*`.

use super::{
    BashToolInput, CodingToolsDispatcher, EditToolInput, ReadToolInput, ToolDispatchError, WriteToolInput,
    coding_tool_codemode_declarations, coding_tool_definitions,
};
use crate::http::router::{
    AdmittedHttpRequest, AsyncRouteHandler, BASE_PREFIX, HttpRouter, OLD_BASE_PREFIX, RoamHttpResponse,
};
use crate::identity::http::authenticate_http_request;
use crate::identity::{IdentityStore, wall_now_ms};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::watch;

pub const TOOLS_DECLARATIONS_PATH: &str = "/_pi-roam/tools/declarations";
pub const TOOLS_READ_PATH: &str = "/_pi-roam/tools/read";
pub const TOOLS_WRITE_PATH: &str = "/_pi-roam/tools/write";
pub const TOOLS_EDIT_PATH: &str = "/_pi-roam/tools/edit";
pub const TOOLS_BASH_PATH: &str = "/_pi-roam/tools/bash";
pub const TOOLS_CANCEL_PATH: &str = "/_pi-roam/tools/cancel";

static HTTP_CALL_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
struct ToolsHttpDeps {
    runtime: Arc<CodingToolsDispatcher>,
    identity: Arc<IdentityStore>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadHttpBody {
    session_id: String,
    #[serde(default)]
    grant_id: Option<String>,
    #[serde(flatten)]
    input: ReadToolInput,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WriteHttpBody {
    session_id: String,
    #[serde(default)]
    call_id: Option<String>,
    #[serde(default)]
    grant_id: Option<String>,
    #[serde(flatten)]
    input: WriteToolInput,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EditHttpBody {
    session_id: String,
    #[serde(default)]
    call_id: Option<String>,
    #[serde(default)]
    grant_id: Option<String>,
    #[serde(flatten)]
    input: EditToolInput,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BashHttpBody {
    session_id: String,
    #[serde(default)]
    call_id: Option<String>,
    #[serde(default)]
    grant_id: Option<String>,
    #[serde(flatten)]
    input: BashToolInput,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelHttpBody {
    #[serde(default)]
    call_id: Option<String>,
    #[serde(default)]
    session_id: Option<String>,
}

impl ToolsHttpDeps {
    fn require_auth(&self, req: &AdmittedHttpRequest) -> Result<(), RoamHttpResponse> {
        authenticate_http_request(&self.identity, req, wall_now_ms())
            .map(|_| ())
            .map_err(|_| {
                json_err(
                    401,
                    "unauthorized",
                    "valid Roam session cookie or bearer token required",
                )
            })
    }

    async fn declarations(self, req: AdmittedHttpRequest) -> RoamHttpResponse {
        if let Err(resp) = self.require_auth(&req) {
            return resp;
        }
        json_ok(&json!({
            "ok": true,
            "tools": coding_tool_definitions(),
            "codemode": coding_tool_codemode_declarations(),
            "limits": self.runtime.limits(),
        }))
    }

    async fn read(self, req: AdmittedHttpRequest) -> RoamHttpResponse {
        if let Err(resp) = self.require_auth(&req) {
            return resp;
        }
        let body: ReadHttpBody = match serde_json::from_slice(&req.body) {
            Ok(b) => b,
            Err(err) => return json_err(400, "invalid_request", &format!("invalid JSON body: {err}")),
        };
        match self
            .runtime
            .run_read(&body.session_id, body.grant_id.as_deref(), body.input)
            .await
        {
            Ok(card) => json_ok(&json!({ "ok": true, "card": card })),
            Err(err) => dispatch_err_response(&err),
        }
    }

    async fn write(self, req: AdmittedHttpRequest) -> RoamHttpResponse {
        if let Err(resp) = self.require_auth(&req) {
            return resp;
        }
        let body: WriteHttpBody = match serde_json::from_slice(&req.body) {
            Ok(b) => b,
            Err(err) => return json_err(400, "invalid_request", &format!("invalid JSON body: {err}")),
        };
        let call_id = body.call_id.unwrap_or_else(next_call_id);
        let (_tx, cancel_rx) = watch::channel(false);
        match self
            .runtime
            .run_write(
                &call_id,
                &body.session_id,
                body.grant_id.as_deref(),
                body.input,
                cancel_rx,
            )
            .await
        {
            Ok(card) => json_ok(&json!({ "ok": true, "callId": call_id, "card": card })),
            Err(err) => dispatch_err_response(&err),
        }
    }

    async fn edit(self, req: AdmittedHttpRequest) -> RoamHttpResponse {
        if let Err(resp) = self.require_auth(&req) {
            return resp;
        }
        let body: EditHttpBody = match serde_json::from_slice(&req.body) {
            Ok(b) => b,
            Err(err) => return json_err(400, "invalid_request", &format!("invalid JSON body: {err}")),
        };
        let call_id = body.call_id.unwrap_or_else(next_call_id);
        let (_tx, cancel_rx) = watch::channel(false);
        match self
            .runtime
            .run_edit(
                &call_id,
                &body.session_id,
                body.grant_id.as_deref(),
                body.input,
                cancel_rx,
            )
            .await
        {
            Ok(card) => json_ok(&json!({ "ok": true, "callId": call_id, "card": card })),
            Err(err) => dispatch_err_response(&err),
        }
    }

    async fn bash(self, req: AdmittedHttpRequest) -> RoamHttpResponse {
        if let Err(resp) = self.require_auth(&req) {
            return resp;
        }
        let body: BashHttpBody = match serde_json::from_slice(&req.body) {
            Ok(b) => b,
            Err(err) => return json_err(400, "invalid_request", &format!("invalid JSON body: {err}")),
        };
        let call_id = body.call_id.unwrap_or_else(next_call_id);
        let (_tx, cancel_rx) = watch::channel(false);
        match self
            .runtime
            .run_bash(
                &call_id,
                &body.session_id,
                body.grant_id.as_deref(),
                body.input,
                cancel_rx,
            )
            .await
        {
            Ok(card) => json_ok(&json!({ "ok": true, "callId": call_id, "card": card })),
            Err(err) => dispatch_err_response(&err),
        }
    }

    async fn cancel(self, req: AdmittedHttpRequest) -> RoamHttpResponse {
        if let Err(resp) = self.require_auth(&req) {
            return resp;
        }
        let body: CancelHttpBody = match serde_json::from_slice(&req.body) {
            Ok(b) => b,
            Err(err) => return json_err(400, "invalid_request", &format!("invalid JSON body: {err}")),
        };
        let cancelled = if let Some(call_id) = body.call_id.as_deref() {
            usize::from(self.runtime.cancel_call(call_id))
        } else if let Some(session_id) = body.session_id.as_deref() {
            self.runtime.cancel_session(session_id)
        } else {
            return json_err(400, "invalid_request", "cancel requires `callId` or `sessionId`");
        };
        json_ok(&json!({ "ok": true, "cancelled": cancelled }))
    }
}

/// Mounts authenticated `/_pi-roam/tools/*` routes mirrored under `/_p4/tools/*`.
pub fn mount_coding_tool_routes(
    router: &HttpRouter,
    runtime: Arc<CodingToolsDispatcher>,
    identity: Arc<IdentityStore>,
) {
    let deps = ToolsHttpDeps { runtime, identity };
    let d1 = deps.clone();
    register_mirrored_tool_route(
        router,
        "GET",
        TOOLS_DECLARATIONS_PATH,
        Arc::new(move |req| Box::pin(d1.clone().declarations(req))),
    );
    let d2 = deps.clone();
    register_mirrored_tool_route(
        router,
        "POST",
        TOOLS_READ_PATH,
        Arc::new(move |req| Box::pin(d2.clone().read(req))),
    );
    let d3 = deps.clone();
    register_mirrored_tool_route(
        router,
        "POST",
        TOOLS_WRITE_PATH,
        Arc::new(move |req| Box::pin(d3.clone().write(req))),
    );
    let d4 = deps.clone();
    register_mirrored_tool_route(
        router,
        "POST",
        TOOLS_EDIT_PATH,
        Arc::new(move |req| Box::pin(d4.clone().edit(req))),
    );
    let d5 = deps.clone();
    register_mirrored_tool_route(
        router,
        "POST",
        TOOLS_BASH_PATH,
        Arc::new(move |req| Box::pin(d5.clone().bash(req))),
    );
    register_mirrored_tool_route(
        router,
        "POST",
        TOOLS_CANCEL_PATH,
        Arc::new(move |req| Box::pin(deps.clone().cancel(req))),
    );
}

fn register_mirrored_tool_route(router: &HttpRouter, method: &str, primary_path: &str, handler: AsyncRouteHandler) {
    let _primary = router
        .register_async_route("pi.tools", method, primary_path, Arc::clone(&handler))
        .is_ok();
    if let Some(rest) = primary_path.strip_prefix(BASE_PREFIX) {
        let compat_path = format!("{OLD_BASE_PREFIX}{rest}");
        let _compat = router
            .register_async_route("pi.tools", method, &compat_path, handler)
            .is_ok();
    }
}

fn next_call_id() -> String {
    format!("tool-http-{}", HTTP_CALL_SEQ.fetch_add(1, Ordering::Relaxed))
}

fn json_ok(value: &Value) -> RoamHttpResponse {
    RoamHttpResponse::ok_json(value)
        .with_header("Cache-Control", "no-store")
        .with_header("X-Content-Type-Options", "nosniff")
}

fn json_status(status: u16, value: &Value) -> RoamHttpResponse {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    RoamHttpResponse::new(status, body)
        .with_header("Content-Type", "application/json; charset=utf-8")
        .with_header("Cache-Control", "no-store")
        .with_header("X-Content-Type-Options", "nosniff")
}

fn json_err(status: u16, code: &str, message: &str) -> RoamHttpResponse {
    json_status(status, &json!({ "ok": false, "code": code, "error": message }))
}

fn dispatch_err_response(err: &ToolDispatchError) -> RoamHttpResponse {
    json_status(
        err.http_status(),
        &json!({
            "ok": false,
            "code": err.code(),
            "error": err.to_string(),
            "detail": err,
        }),
    )
}
