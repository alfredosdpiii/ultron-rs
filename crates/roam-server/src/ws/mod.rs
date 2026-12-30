//! `/chord` WebSocket upgrade handoff into `ChordReactor` with bearer subprotocol auth
//! (`pi.token.<token>`, never echoed) and `SignInLinks` record-then-check revocation.

use crate::http::parser::ParsedHttpRequest;
use crate::http::router::{HttpRouter, RoamHttpResponse, write_response};
use crate::identity::{extract_ws_subprotocol_token, wall_now_ms};
use crate::origin::host_link_key;
use roam_core::ports::security::AdmittedOrigin;
use roam_data::link::{CHORD_SUBPROTOCOL, upgrade_admitted_ws_stream_with_protocol};
use std::sync::Arc;
use tokio::net::TcpStream;

struct ResolvedWsAuth {
    sign_in_id: Option<String>,
    from_store: bool,
}

pub fn validate_ws_upgrade_headers(req: &ParsedHttpRequest) -> Result<&str, RoamHttpResponse> {
    if req.method != "GET" {
        return Err(RoamHttpResponse::error(405, "method not allowed"));
    }
    if !req.has_upgrade_websocket() {
        return Err(RoamHttpResponse::error(426, "WebSocket upgrade required").with_header("Upgrade", "websocket"));
    }
    let version_ok = req
        .first_header("sec-websocket-version")
        .is_some_and(|v| v.trim() == "13");
    let key = req
        .first_header("sec-websocket-key")
        .map(str::trim)
        .filter(|v| !v.is_empty());
    match (version_ok, key) {
        (true, Some(sec_key)) => Ok(sec_key),
        _ => Err(RoamHttpResponse::error(400, "invalid WebSocket upgrade headers")),
    }
}

fn resolve_ws_auth(
    req: &ParsedHttpRequest,
    fallback_sign_in_id: Option<String>,
    router: &HttpRouter,
) -> Result<ResolvedWsAuth, RoamHttpResponse> {
    let protocols = req.header_values("sec-websocket-protocol");
    let token = extract_ws_subprotocol_token(&protocols).or_else(|| {
        req.first_header("authorization")
            .and_then(|v| {
                let t = v.trim();
                t.strip_prefix("Bearer ").or_else(|| t.strip_prefix("bearer "))
            })
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    });

    if let Some(raw_token) = token {
        let Some(identity) = router.identity() else {
            return Err(RoamHttpResponse::error(500, "identity store unavailable"));
        };
        let session = identity
            .authenticate_bearer(&raw_token, None, wall_now_ms())
            .map_err(|_| RoamHttpResponse::error(401, "unauthorized WebSocket token"))?;
        return Ok(ResolvedWsAuth {
            sign_in_id: Some(session.sign_in_id),
            from_store: true,
        });
    }
    if router.require_ws_auth() {
        return Err(RoamHttpResponse::error(401, "authentication token required"));
    }
    Ok(ResolvedWsAuth {
        sign_in_id: fallback_sign_in_id,
        from_store: false,
    })
}

pub async fn handle_chord_upgrade(
    mut stream: TcpStream,
    req: ParsedHttpRequest,
    admitted: AdmittedOrigin,
    is_loopback_host: bool,
    fallback_sign_in_id: Option<String>,
    router: &HttpRouter,
) {
    let sec_key = match validate_ws_upgrade_headers(&req) {
        Ok(key) => key.to_owned(),
        Err(resp) => {
            write_response(&mut stream, &resp, true).await;
            return;
        }
    };

    let auth = match resolve_ws_auth(&req, fallback_sign_in_id, router) {
        Ok(auth) => auth,
        Err(resp) => {
            write_response(&mut stream, &resp, true).await;
            return;
        }
    };

    // Only negotiate `pi.chord.v6`; never echo `pi.token.<token>` in `Sec-WebSocket-Protocol`.
    let negotiated_protocol = req
        .header_values("sec-websocket-protocol")
        .into_iter()
        .flat_map(|v| v.split(',').map(|s| s.trim().to_owned()).collect::<Vec<_>>())
        .find(|p| p == CHORD_SUBPROTOCOL);
    let Ok(link) = upgrade_admitted_ws_stream_with_protocol(
        stream,
        &sec_key,
        negotiated_protocol.as_deref(),
        req.leftover,
        router.ws_config(),
    )
    .await
    else {
        return;
    };

    let sender = link.sender();
    let close_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || sender.close());
    let links = router.host_policy().links();
    let host_token = links.record(host_link_key(&admitted.host), Arc::clone(&close_cb));
    let sign_in_token = auth
        .sign_in_id
        .as_deref()
        .map(|sid| links.record(sid, Arc::clone(&close_cb)));

    // Record-then-check against revoke-then-close leaves no race window.
    let policy_ok =
        router
            .host_policy()
            .is_still_admitted(&admitted.host, is_loopback_host, auth.sign_in_id.as_deref());
    let store_ok = if auth.from_store {
        match (router.identity(), auth.sign_in_id.as_deref()) {
            (Some(identity), Some(sid)) => identity.is_sign_in_active(sid, wall_now_ms()).unwrap_or(false),
            _ => false,
        }
    } else {
        true
    };
    if policy_ok && store_ok {
        drop(router.chord_reactor().spawn_session(link).await);
    } else {
        close_cb();
    }

    links.remove(&host_token);
    if let Some(tok) = &sign_in_token {
        links.remove(tok);
    }
}
