//! Token-only HTTP auth routes wired under `/_pi-roam/` (and mirrored under `/_p4/`).
//! Zero cookies: `Set-Cookie` is never emitted on any auth endpoint.

use crate::http::router::{
    AdmittedHttpRequest, HttpRouter, RoamHttpResponse, RouteConflictError, RouteHandler, SIGNED_IN_PATH,
};
use crate::identity::invite::InviteScope;
use crate::identity::store::{AuthSession, IdentityError, IdentityStore, PersonRole};
use crate::identity::{URL_TOKEN_PARAM, wall_now_ms};
use crate::origin::SharedHostPolicy;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

pub const REDEEM_PATH: &str = "/_pi-roam/redeem";
pub const SIGN_OUT_PATH: &str = "/_pi-roam/sign-out";
pub const INVITES_PATH: &str = "/_pi-roam/invites";
pub const PEOPLE_UPDATE_PATH: &str = "/_pi-roam/people/update";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RedeemRequest {
    token: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SignOutRequest {
    #[serde(default)]
    sign_in_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MintInviteRequest {
    #[serde(default)]
    granted_scope: Option<String>,
    #[serde(default)]
    max_uses: Option<u32>,
    #[serde(default)]
    ttl_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdatePersonRequest {
    person_id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    role: Option<String>,
}

/// Extracts a bearer token from `Authorization: Bearer <token>`.
pub fn extract_bearer_header(headers: &[(String, String)]) -> Option<String> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
        .and_then(|(_, v)| {
            let trimmed = v.trim();
            trimmed
                .strip_prefix("Bearer ")
                .or_else(|| trimmed.strip_prefix("bearer "))
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Extracts `pi-roam-token` from a raw query string (without leading `?`).
pub fn extract_url_token_query(query: Option<&str>) -> Option<String> {
    let q = query?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == URL_TOKEN_PARAM
            && !v.is_empty()
        {
            return Some(v.to_owned());
        }
    }
    None
}

/// Authenticates an HTTP request via `Authorization: Bearer` or `?pi-roam-token=`.
pub fn authenticate_http_request(
    store: &IdentityStore,
    req: &AdmittedHttpRequest,
    now_ms: u64,
) -> Result<AuthSession, IdentityError> {
    if let Some(bearer) = extract_bearer_header(&req.headers) {
        return store.authenticate_bearer(&bearer, None, now_ms);
    }
    if let Some(url_tok) = extract_url_token_query(req.query.as_deref()) {
        return store.authenticate_url_token(&url_tok, now_ms);
    }
    Err(IdentityError::InvalidToken)
}

/// Registers `/_pi-roam/{signed-in,redeem,sign-out,invites,people/update}` and their `/_p4/` mirrors.
pub fn register_identity_routes(
    router: &HttpRouter,
    store: Arc<IdentityStore>,
    host_policy: SharedHostPolicy,
) -> Result<(), RouteConflictError> {
    let mut routes: BTreeMap<String, RouteHandler> = BTreeMap::new();

    let s_signed_in = Arc::clone(&store);
    routes.insert(
        format!("GET {SIGNED_IN_PATH}"),
        Arc::new(move |req| handle_signed_in(&s_signed_in, req)),
    );

    routes.insert(format!("GET {REDEEM_PATH}"), Arc::new(handle_redeem_page));

    let s_redeem = Arc::clone(&store);
    let p_redeem = host_policy.clone();
    routes.insert(
        format!("POST {REDEEM_PATH}"),
        Arc::new(move |req| handle_redeem_post(&s_redeem, &p_redeem, req)),
    );

    let s_sign_out = Arc::clone(&store);
    let p_sign_out = host_policy;
    routes.insert(
        format!("POST {SIGN_OUT_PATH}"),
        Arc::new(move |req| handle_sign_out(&s_sign_out, &p_sign_out, req)),
    );

    let s_invites = Arc::clone(&store);
    routes.insert(
        format!("POST {INVITES_PATH}"),
        Arc::new(move |req| handle_mint_invite(&s_invites, req)),
    );

    let s_people = Arc::clone(&store);
    routes.insert(
        format!("POST {PEOPLE_UPDATE_PATH}"),
        Arc::new(move |req| handle_update_person(&s_people, req)),
    );

    router.register_base_routes("pi.sign-in", routes)
}

fn handle_signed_in(store: &IdentityStore, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let now_ms = wall_now_ms();
    match authenticate_http_request(store, req, now_ms) {
        Ok(session) => RoamHttpResponse::ok_json(&json!({
            "signInId": session.sign_in_id,
            "personId": session.person_id,
            "personName": session.person_name,
            "role": session.role.as_str(),
            "expiresAtMs": session.expires_at_ms,
        }))
        .with_header("Referrer-Policy", "no-referrer"),
        Err(_) => RoamHttpResponse::ok_json(&Value::Null).with_header("Referrer-Policy", "no-referrer"),
    }
}

fn handle_redeem_post(
    store: &IdentityStore,
    host_policy: &SharedHostPolicy,
    req: &AdmittedHttpRequest,
) -> RoamHttpResponse {
    let parsed: RedeemRequest = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(_) => return error_json(400, "invalid JSON redeem payload"),
    };
    let label = parsed
        .label
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            req.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
                .map(|(_, v)| v.as_str())
        })
        .unwrap_or("browser");
    let now_ms = wall_now_ms();
    let result = match parsed.kind.as_deref() {
        Some("owner") => store.redeem_owner_link(&parsed.token, label, now_ms),
        Some("invite") => store.redeem_invite(&parsed.token, parsed.name.as_deref(), label, now_ms, Some(host_policy)),
        _ => store.redeem_any(&parsed.token, parsed.name.as_deref(), label, now_ms, Some(host_policy)),
    };
    match result {
        Ok(issued) => RoamHttpResponse::ok_json(&json!({
            "token": issued.token,
            "signInId": issued.session.sign_in_id,
            "personId": issued.session.person_id,
            "personName": issued.session.person_name,
            "role": issued.session.role.as_str(),
            "expiresAtMs": issued.session.expires_at_ms,
            "redirect": "/",
        }))
        .with_header("Referrer-Policy", "no-referrer"),
        Err(IdentityError::InviteAlreadySpent) => error_json(409, "invite or link already redeemed"),
        Err(IdentityError::Expired) => error_json(410, "invite or link expired"),
        Err(IdentityError::InviteNotFound | IdentityError::InvalidToken) => error_json(401, "invalid token"),
        Err(err) => error_json(500, &err.to_string()),
    }
}

fn handle_sign_out(
    store: &IdentityStore,
    host_policy: &SharedHostPolicy,
    req: &AdmittedHttpRequest,
) -> RoamHttpResponse {
    let now_ms = wall_now_ms();
    let session = match authenticate_http_request(store, req, now_ms) {
        Ok(s) => s,
        Err(_) => return error_json(401, "authentication required"),
    };
    let target_sign_in_id = if req.body.is_empty() {
        session.sign_in_id
    } else {
        match serde_json::from_slice::<SignOutRequest>(&req.body) {
            Ok(parsed) => match parsed.sign_in_id {
                Some(target) if target != session.sign_in_id => {
                    if session.role != PersonRole::Owner {
                        return error_json(403, "only an owner may revoke another sign-in");
                    }
                    target
                }
                _ => session.sign_in_id,
            },
            Err(_) => session.sign_in_id,
        }
    };
    match store.revoke_sign_in(&target_sign_in_id, now_ms, Some(host_policy)) {
        Ok(_closed) => RoamHttpResponse::new(204, Vec::new())
            .with_header("Cache-Control", "no-store")
            .with_header("Referrer-Policy", "no-referrer")
            .with_header("X-Content-Type-Options", "nosniff"),
        Err(err) => error_json(500, &err.to_string()),
    }
}

fn parse_mint_invite_body(body: &[u8]) -> Result<(InviteScope, u32, Option<u64>), &'static str> {
    let parsed: MintInviteRequest = if body.is_empty() {
        MintInviteRequest {
            granted_scope: None,
            max_uses: None,
            ttl_ms: None,
        }
    } else {
        serde_json::from_slice(body).map_err(|_| "invalid JSON invite payload")?
    };
    let scope = match parsed.granted_scope.as_deref() {
        Some(raw) => InviteScope::parse(raw).ok_or("invalid grantedScope (expected owner, member, or viewer)")?,
        None => InviteScope::Member,
    };
    Ok((scope, parsed.max_uses.unwrap_or(1), parsed.ttl_ms))
}

fn handle_mint_invite(store: &IdentityStore, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let now_ms = wall_now_ms();
    let session = match authenticate_http_request(store, req, now_ms) {
        Ok(s) => s,
        Err(_) => return error_json(401, "authentication required"),
    };
    let (scope, max_uses, ttl_ms) = match parse_mint_invite_body(&req.body) {
        Ok(v) => v,
        Err(msg) => return error_json(400, msg),
    };
    match store.mint_invite(&session, scope, max_uses, ttl_ms, now_ms) {
        Ok(minted) => {
            let url = format!("{}{REDEEM_PATH}#token={}", req.admitted.origin, minted.token);
            RoamHttpResponse::ok_json(&json!({
                "inviteId": minted.invite_id,
                "token": minted.token,
                "url": url,
                "grantedScope": minted.granted_scope.as_str(),
                "maxUses": minted.max_uses,
                "expiresAtMs": minted.expires_at_ms,
            }))
            .with_header("Referrer-Policy", "no-referrer")
        }
        Err(IdentityError::AccessDenied(msg)) => error_json(403, &msg),
        Err(IdentityError::InvalidInput(msg)) => error_json(400, &msg),
        Err(err) => error_json(500, &err.to_string()),
    }
}

fn handle_update_person(store: &IdentityStore, req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let now_ms = wall_now_ms();
    let session = match authenticate_http_request(store, req, now_ms) {
        Ok(s) => s,
        Err(_) => return error_json(401, "authentication required"),
    };
    if session.role != PersonRole::Owner {
        return error_json(403, "only an owner may update people");
    }
    let parsed: UpdatePersonRequest = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(_) => return error_json(400, "invalid JSON person update payload"),
    };
    if let Some(ref name) = parsed.name
        && let Err(err) = store.rename_person(&parsed.person_id, name, now_ms)
    {
        return error_json(400, &err.to_string());
    }
    if let Some(ref role_str) = parsed.role {
        let Some(role) = PersonRole::parse(role_str) else {
            return error_json(400, "invalid role");
        };
        if let Err(err) = store.set_person_role(&parsed.person_id, role, now_ms) {
            return error_json(400, &err.to_string());
        }
    }
    match store.get_person(&parsed.person_id) {
        Ok(person) => RoamHttpResponse::ok_json(&json!({
            "personId": person.person_id,
            "name": person.name,
            "role": person.role.as_str(),
            "updatedAtMs": person.updated_at_ms,
        }))
        .with_header("Referrer-Policy", "no-referrer"),
        Err(IdentityError::PersonNotFound) => error_json(404, "person not found"),
        Err(err) => error_json(500, &err.to_string()),
    }
}

fn handle_redeem_page(req: &AdmittedHttpRequest) -> RoamHttpResponse {
    let post_path = if req.path.starts_with("/_p4/") {
        "/_p4/redeem"
    } else {
        REDEEM_PATH
    };
    let html = format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="referrer" content="no-referrer">
<title>Pi Roam Sign-In</title>
</head>
<body>
<main id="status">Signing in...</main>
<script>
(async function() {{
  const statusEl = document.getElementById('status');
  function extractToken() {{
    const h = new URLSearchParams(window.location.hash.slice(1)).get('token');
    if (h) return h;
    const q = new URLSearchParams(window.location.search);
    return q.get('token') || q.get('pi-roam-token') || '';
  }}
  const token = extractToken();
  // Immediately scrub any token from URL bar and browser history.
  window.history.replaceState(null, '', '/');
  if (!token) {{
    statusEl.textContent = 'Missing token';
    window.__roamAuthState = {{ ok: false, error: 'missing_token' }};
    return;
  }}
  const t0 = performance.now();
  const res = await fetch({post_path:?}, {{
    method: 'POST',
    headers: {{ 'Content-Type': 'application/json' }},
    credentials: 'omit',
    referrerPolicy: 'no-referrer',
    body: JSON.stringify({{ token }})
  }});
  if (!res.ok) {{
    statusEl.textContent = 'Sign-in refused (' + res.status + ')';
    window.__roamAuthState = {{ ok: false, status: res.status }};
    return;
  }}
  const data = await res.json();
  window.localStorage.setItem('pi.roam.token', data.token);
  window.localStorage.setItem('pi.roam.signInId', data.signInId);
  window.localStorage.setItem('pi.roam.role', data.role);
  const wsProto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
  const ws = new WebSocket(wsProto + '//' + window.location.host + '/chord', ['pi.chord.v6', 'pi.token.' + data.token]);
  window.__roamWs = ws;
  window.__roamAuthState = {{
    ok: true,
    signInId: data.signInId,
    personId: data.personId,
    role: data.role,
    wsOpen: false,
    wsClosed: false,
    wsProtocol: '',
    redeemStartMs: t0,
    wsOpenMs: null
  }};
  ws.addEventListener('open', () => {{
    window.__roamAuthState.wsOpen = true;
    window.__roamAuthState.wsProtocol = ws.protocol;
    window.__roamAuthState.wsOpenMs = performance.now() - t0;
    statusEl.textContent = 'Signed in as ' + data.personName + ' (' + data.role + ')';
  }});
  ws.addEventListener('close', () => {{
    window.__roamAuthState.wsOpen = false;
    window.__roamAuthState.wsClosed = true;
    statusEl.textContent = 'Disconnected';
  }});
}})();
</script>
</body>
</html>"#
    );
    RoamHttpResponse::new(200, html.into_bytes())
        .with_header("Content-Type", "text/html; charset=utf-8")
        .with_header("Cache-Control", "no-store")
        .with_header("Referrer-Policy", "no-referrer")
        .with_header("X-Content-Type-Options", "nosniff")
}

fn error_json(status: u16, message: &str) -> RoamHttpResponse {
    let body = serde_json::to_vec(&json!({ "error": message })).unwrap_or_else(|_| b"{}".to_vec());
    RoamHttpResponse::new(status, body)
        .with_header("Content-Type", "application/json; charset=utf-8")
        .with_header("Cache-Control", "no-store")
        .with_header("Referrer-Policy", "no-referrer")
        .with_header("X-Content-Type-Options", "nosniff")
}
