//! HTTP routes for external OAuth sign-in attempts and static, sandboxed callback return page.

use crate::http::router::{AdmittedHttpRequest, AsyncRouteHandler, HttpRouter, RoamHttpResponse, RouteConflictError};
use crate::identity::http::authenticate_http_request;
use crate::identity::{IdentityStore, PersonRole, wall_now_ms};
use crate::oauth::redirect::parse_strict_query;
use crate::oauth::registry::{CallbackOutcome, OAuthReturnRegistry, StartAttemptParams};
use crate::oauth::{RoamOAuthError, scrub_oauth_code};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

pub const OAUTH_CALLBACK_PATH: &str = "/_ultron-roam/oauth/callback";
pub const OAUTH_ATTEMPTS_PATH: &str = "/_ultron-roam/oauth/attempts";
pub const OAUTH_ATTEMPT_STATUS_PATH: &str = "/_ultron-roam/oauth/attempts/status";
pub const OAUTH_ATTEMPT_CANCEL_PATH: &str = "/_ultron-roam/oauth/attempts/cancel";

const OAUTH_PAGE_STYLE: &str = "body{font-family:system-ui,-apple-system,sans-serif;background:#0e1116;color:#e6edf3;display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0}main{max-width:420px;padding:28px;border:1px solid #30363d;border-radius:12px;background:#161b22}h1{font-size:1.15rem;margin:0 0 8px}p{font-size:.95rem;line-height:1.45;color:#9da7b3;margin:0}";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReturnPageOutcome {
    Received,
    Denied,
    Replay,
    Expired,
    Failed,
}

/// Static HTML return page: zero scripts, zero external resources, never echoes `code`, `state`, or secrets.
pub fn return_page_html(outcome: ReturnPageOutcome) -> String {
    let (heading, message) = match outcome {
        ReturnPageOutcome::Received => (
            "Almost done",
            "Pi received the reply. You can close this tab and go back to Pi to finish signing in.",
        ),
        ReturnPageOutcome::Denied => (
            "Sign-in was not granted",
            "The provider declined the sign-in request. No credential was stored. Go back to Pi to try again.",
        ),
        ReturnPageOutcome::Replay => (
            "Sign-in link already used",
            "This sign-in callback has already been processed or cancelled. No credential was stored.",
        ),
        ReturnPageOutcome::Expired => (
            "Sign-in attempt expired",
            "This sign-in attempt timed out before finishing. Go back to Pi and start a new sign-in.",
        ),
        ReturnPageOutcome::Failed => (
            "Signing in did not finish",
            "Pi could not finish signing in. Go back to Pi and try again.",
        ),
    };
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Signing in</title><style>{OAUTH_PAGE_STYLE}</style></head><body><main><h1>{heading}</h1><p>{message}</p></main></body></html>"
    )
}

fn callback_csp_header() -> &'static str {
    static CSP: OnceLock<String> = OnceLock::new();
    CSP.get_or_init(|| {
        let digest = Sha256::digest(OAUTH_PAGE_STYLE.as_bytes());
        let hash = STANDARD.encode(digest);
        format!("default-src 'none'; style-src 'sha256-{hash}'; frame-ancestors 'none'; sandbox")
    })
}

fn callback_html_response(status: u16, outcome: ReturnPageOutcome) -> RoamHttpResponse {
    RoamHttpResponse::new(status, return_page_html(outcome).into_bytes())
        .with_header("Content-Type", "text/html; charset=utf-8")
        .with_header("Cache-Control", "no-store")
        .with_header("Referrer-Policy", "no-referrer")
        .with_header("X-Content-Type-Options", "nosniff")
        .with_header("Content-Security-Policy", callback_csp_header())
}

fn oauth_error_json(status: u16, message: &str) -> RoamHttpResponse {
    let body = serde_json::to_vec(&json!({ "error": scrub_oauth_code(message) }))
        .unwrap_or_else(|_| b"{\"error\":\"internal error\"}".to_vec());
    RoamHttpResponse::new(status, body)
        .with_header("Content-Type", "application/json; charset=utf-8")
        .with_header("Cache-Control", "no-store")
        .with_header("Referrer-Policy", "no-referrer")
        .with_header("X-Content-Type-Options", "nosniff")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartAttemptBody {
    provider_id: String,
    #[serde(default)]
    redirect_uri: Option<String>,
    #[serde(default)]
    ttl_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelAttemptBody {
    attempt_id: String,
}

struct OAuthHttpState {
    registry: Arc<OAuthReturnRegistry>,
    identity: Arc<IdentityStore>,
}

impl OAuthHttpState {
    async fn handle_callback(&self, req: AdmittedHttpRequest) -> RoamHttpResponse {
        // A `HEAD` request must never claim or consume a pending OAuth return.
        if req.method != "GET" {
            return callback_html_response(400, ReturnPageOutcome::Failed);
        }
        let outcome = self
            .registry
            .receive_callback(&req.admitted.origin, &req.path, req.query.as_deref(), wall_now_ms())
            .await;
        match outcome {
            CallbackOutcome::Completed(_) => callback_html_response(200, ReturnPageOutcome::Received),
            CallbackOutcome::Denied(_) => callback_html_response(200, ReturnPageOutcome::Denied),
            CallbackOutcome::Replay { status, .. } => callback_html_response(status, ReturnPageOutcome::Replay),
            CallbackOutcome::Expired { .. } => callback_html_response(410, ReturnPageOutcome::Expired),
            CallbackOutcome::Invalid(_) => callback_html_response(400, ReturnPageOutcome::Failed),
        }
    }

    fn handle_start(&self, req: AdmittedHttpRequest) -> RoamHttpResponse {
        let now_ms = wall_now_ms();
        let session = match authenticate_http_request(&self.identity, &req, now_ms) {
            Ok(s) => s,
            Err(_) => return oauth_error_json(401, "authentication required"),
        };
        let parsed: StartAttemptBody = match serde_json::from_slice(&req.body) {
            Ok(body) => body,
            Err(_) => return oauth_error_json(400, "invalid JSON attempt request"),
        };
        let redirect_uri = parsed
            .redirect_uri
            .unwrap_or_else(|| format!("{}{OAUTH_CALLBACK_PATH}", req.admitted.origin));
        let params = StartAttemptParams {
            person_id: session.person_id,
            provider_id: parsed.provider_id,
            sign_in_id: session.sign_in_id,
            redirect_uri,
            admitted_origin: req.admitted.origin,
            ttl_ms: parsed.ttl_ms,
            now_ms,
        };
        match self.registry.start_attempt(params) {
            Ok(started) => RoamHttpResponse::ok_json(&json!({
                "attemptId": started.attempt_id,
                "providerId": started.provider_id,
                "authorizeUrl": started.authorize_url,
                "redirectUri": started.redirect_uri,
                "expiresAtMs": started.expires_at_ms,
                "pkceChallenge": started.pkce_challenge,
            }))
            .with_header("Referrer-Policy", "no-referrer"),
            Err(err) => map_oauth_error(err),
        }
    }

    fn handle_status(&self, req: AdmittedHttpRequest) -> RoamHttpResponse {
        let now_ms = wall_now_ms();
        let session = match authenticate_http_request(&self.identity, &req, now_ms) {
            Ok(s) => s,
            Err(_) => return oauth_error_json(401, "authentication required"),
        };
        let query = match parse_strict_query(req.query.as_deref()) {
            Ok(q) => q,
            Err(err) => return map_oauth_error(err),
        };
        let Some(attempt_id) = query.get("attemptId").or_else(|| query.get("attempt_id")) else {
            return oauth_error_json(400, "missing attemptId query parameter");
        };
        match self.registry.get_attempt(
            attempt_id,
            &session.person_id,
            session.role == PersonRole::Owner,
            now_ms,
        ) {
            Ok(snap) => RoamHttpResponse::ok_json(&json!(snap)).with_header("Referrer-Policy", "no-referrer"),
            Err(err) => map_oauth_error(err),
        }
    }

    fn handle_cancel(&self, req: AdmittedHttpRequest) -> RoamHttpResponse {
        let now_ms = wall_now_ms();
        let session = match authenticate_http_request(&self.identity, &req, now_ms) {
            Ok(s) => s,
            Err(_) => return oauth_error_json(401, "authentication required"),
        };
        let parsed: CancelAttemptBody = match serde_json::from_slice(&req.body) {
            Ok(body) => body,
            Err(_) => return oauth_error_json(400, "invalid JSON cancel request"),
        };
        match self.registry.cancel_attempt(
            &parsed.attempt_id,
            &session.person_id,
            session.role == PersonRole::Owner,
            now_ms,
        ) {
            Ok(snap) => RoamHttpResponse::ok_json(&json!(snap)).with_header("Referrer-Policy", "no-referrer"),
            Err(err) => map_oauth_error(err),
        }
    }
}

/// Registers `/_ultron-roam/oauth/{callback,attempts,attempts/status,attempts/cancel}`.
pub fn register_oauth_routes(
    router: &HttpRouter,
    registry: Arc<OAuthReturnRegistry>,
    identity: Arc<IdentityStore>,
) -> Result<(), RouteConflictError> {
    let state = Arc::new(OAuthHttpState { registry, identity });
    let mut async_routes: BTreeMap<String, AsyncRouteHandler> = BTreeMap::new();

    let s = Arc::clone(&state);
    async_routes.insert(
        format!("GET {OAUTH_CALLBACK_PATH}"),
        Arc::new(move |req| {
            let s = Arc::clone(&s);
            Box::pin(async move { s.handle_callback(req).await })
        }),
    );
    let s = Arc::clone(&state);
    async_routes.insert(
        format!("POST {OAUTH_ATTEMPTS_PATH}"),
        Arc::new(move |req| {
            let s = Arc::clone(&s);
            Box::pin(async move { s.handle_start(req) })
        }),
    );
    let s = Arc::clone(&state);
    async_routes.insert(
        format!("GET {OAUTH_ATTEMPT_STATUS_PATH}"),
        Arc::new(move |req| {
            let s = Arc::clone(&s);
            Box::pin(async move { s.handle_status(req) })
        }),
    );
    async_routes.insert(
        format!("POST {OAUTH_ATTEMPT_CANCEL_PATH}"),
        Arc::new(move |req| {
            let s = Arc::clone(&state);
            Box::pin(async move { s.handle_cancel(req) })
        }),
    );

    router.register_base_async_routes("pi.auth", async_routes)
}

fn map_oauth_error(err: RoamOAuthError) -> RoamHttpResponse {
    let status = match &err {
        RoamOAuthError::InvalidRequest(_)
        | RoamOAuthError::UnknownProvider(_)
        | RoamOAuthError::RedirectNotAllowed(_) => 400,
        RoamOAuthError::OriginMismatch { .. } | RoamOAuthError::Forbidden(_) | RoamOAuthError::SignInRevoked(_) => 403,
        RoamOAuthError::AttemptNotFound(_) => 404,
        RoamOAuthError::AlreadyTerminal { .. } | RoamOAuthError::CallbackPortConflict { .. } => 409,
        RoamOAuthError::Expired(_) => 410,
        RoamOAuthError::ExchangeFailed(_)
        | RoamOAuthError::VaultFailed(_)
        | RoamOAuthError::CryptoFailed(_)
        | RoamOAuthError::Internal(_) => 500,
    };
    oauth_error_json(status, &err.to_string())
}
