use super::manager::TerminalManager;
use super::types::{
    DEFAULT_TERMINAL_COLS, DEFAULT_TERMINAL_ROWS, OpenTerminalRequest, TERMINALS_CLOSE_PATH,
    TERMINALS_COMPAT_CLOSE_PATH, TERMINALS_COMPAT_GRANT_PATH, TERMINALS_COMPAT_LIST_PATH, TERMINALS_COMPAT_READ_PATH,
    TERMINALS_COMPAT_RESIZE_PATH, TERMINALS_COMPAT_REVOKE_PATH, TERMINALS_COMPAT_TICKET_PATH,
    TERMINALS_COMPAT_WRITE_PATH, TERMINALS_COMPAT_WS_PATH, TERMINALS_GRANT_PATH, TERMINALS_LIST_PATH,
    TERMINALS_READ_PATH, TERMINALS_RESIZE_PATH, TERMINALS_REVOKE_PATH, TERMINALS_TICKET_PATH, TERMINALS_WRITE_PATH,
    TERMINALS_WS_PATH, TERMINALS_WS_SUBPROTOCOL, TerminalError, TerminalServerEvent,
};
use crate::http::router::write_response;
use crate::http::{AdmittedHttpRequest, HttpRouter, ParsedHttpRequest, RoamHttpResponse, RouteConflictError};
use crate::identity::{IdentityStore, extract_ws_subprotocol_token, wall_now_ms};
use crate::ws::validate_ws_upgrade_headers;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use websocket::{Message, MessageDecoder, accept_key, encode_message};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TicketBody {
    id: String,
    #[serde(default)]
    principal: Option<String>,
    #[serde(default = "default_true")]
    writable: bool,
    #[serde(default)]
    ttl_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WriteBody {
    id: String,
    data: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResizeBody {
    id: String,
    cols: u16,
    rows: u16,
    #[serde(default)]
    viewer_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrincipalTargetBody {
    id: String,
    principal: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CloseBody {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum TerminalClientFrame {
    Input { data: String },
    Resize { cols: u16, rows: u16 },
    Ping { client_ts_ms: u64 },
}

fn default_true() -> bool {
    true
}

pub fn is_terminal_ws_path(path: &str) -> bool {
    path == TERMINALS_WS_PATH || path == TERMINALS_COMPAT_WS_PATH
}

fn json_ok(status: u16, value: &Value) -> RoamHttpResponse {
    RoamHttpResponse::new(status, value.to_string().into_bytes())
        .with_header("Content-Type", "application/json; charset=utf-8")
}

fn json_err(status: u16, code: &str, message: &str) -> RoamHttpResponse {
    let body = json!({ "error": code, "message": message }).to_string().into_bytes();
    RoamHttpResponse::new(status, body).with_header("Content-Type", "application/json; charset=utf-8")
}

fn map_terminal_error(err: &TerminalError) -> RoamHttpResponse {
    json_err(err.status_code(), err.code(), &err.to_string())
}

fn extract_bearer(headers: &[(String, String)]) -> Option<String> {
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
        .map(ToOwned::to_owned)
}

fn authenticate_request(identity: &IdentityStore, req: &AdmittedHttpRequest) -> Result<String, RoamHttpResponse> {
    let Some(token) = extract_bearer(&req.headers) else {
        return Err(json_err(401, "unauthorized", "bearer token required"));
    };
    let auth = identity
        .authenticate_bearer(&token, None, wall_now_ms())
        .map_err(|_| json_err(401, "unauthorized", "invalid bearer token"))?;
    Ok(auth.person_id)
}

fn parse_body<T: for<'de> Deserialize<'de>>(body: &[u8]) -> Result<T, RoamHttpResponse> {
    serde_json::from_slice::<T>(body)
        .map_err(|err| json_err(400, "invalid_json", &format!("invalid request body: {err}")))
}

fn query_param(query: Option<&str>, name: &str) -> Option<String> {
    let q = query?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == name
        {
            return Some(percent_decode(v));
        }
    }
    None
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn register_mirrored<F>(
    router: &HttpRouter,
    method: &str,
    primary: &str,
    compat: &str,
    handler: F,
) -> Result<(), RouteConflictError>
where
    F: Fn(&AdmittedHttpRequest) -> RoamHttpResponse + Send + Sync + 'static,
{
    let shared: Arc<dyn Fn(&AdmittedHttpRequest) -> RoamHttpResponse + Send + Sync> = Arc::new(handler);
    router.register_route("pi.terminals", method, primary, Arc::clone(&shared))?;
    router.register_route("pi.terminals", method, compat, shared)?;
    Ok(())
}

pub fn register_terminal_routes(
    router: &HttpRouter,
    identity: Arc<IdentityStore>,
    manager: Arc<TerminalManager>,
) -> Result<(), RouteConflictError> {
    router.attach_terminals(Arc::clone(&manager));

    let (id_list, mgr_list) = (Arc::clone(&identity), Arc::clone(&manager));
    register_mirrored(
        router,
        "GET",
        TERMINALS_LIST_PATH,
        TERMINALS_COMPAT_LIST_PATH,
        move |req| {
            if let Err(resp) = authenticate_request(&id_list, req) {
                return resp;
            }
            json_ok(200, &json!({ "terminals": mgr_list.list() }))
        },
    )?;

    let (id_open, mgr_open) = (Arc::clone(&identity), Arc::clone(&manager));
    register_mirrored(
        router,
        "POST",
        TERMINALS_LIST_PATH,
        TERMINALS_COMPAT_LIST_PATH,
        move |req| {
            let principal = match authenticate_request(&id_open, req) {
                Ok(p) => p,
                Err(resp) => return resp,
            };
            let body: OpenTerminalRequest = match parse_body(&req.body) {
                Ok(b) => b,
                Err(resp) => return resp,
            };
            match mgr_open.open_terminal(body, &principal, wall_now_ms()) {
                Ok(handle) => json_ok(200, &json!({ "terminal": handle })),
                Err(err) => map_terminal_error(&err),
            }
        },
    )?;

    let (id_tkt, mgr_tkt) = (Arc::clone(&identity), Arc::clone(&manager));
    register_mirrored(
        router,
        "POST",
        TERMINALS_TICKET_PATH,
        TERMINALS_COMPAT_TICKET_PATH,
        move |req| {
            let principal = match authenticate_request(&id_tkt, req) {
                Ok(p) => p,
                Err(resp) => return resp,
            };
            let body: TicketBody = match parse_body(&req.body) {
                Ok(b) => b,
                Err(resp) => return resp,
            };
            let target_principal = body.principal.as_deref().unwrap_or(&principal);
            match mgr_tkt.issue_ticket(&body.id, target_principal, body.writable, wall_now_ms(), body.ttl_ms) {
                Ok(ticket) => json_ok(200, &json!({ "ticket": ticket })),
                Err(err) => map_terminal_error(&err),
            }
        },
    )?;

    let (id_read, mgr_read) = (Arc::clone(&identity), Arc::clone(&manager));
    register_mirrored(
        router,
        "GET",
        TERMINALS_READ_PATH,
        TERMINALS_COMPAT_READ_PATH,
        move |req| {
            if let Err(resp) = authenticate_request(&id_read, req) {
                return resp;
            }
            let Some(id) = query_param(req.query.as_deref(), "id") else {
                return json_err(400, "missing_id", "query parameter `id` is required");
            };
            let after_seq = query_param(req.query.as_deref(), "afterSeq")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let max_bytes = query_param(req.query.as_deref(), "maxBytes")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0);
            match mgr_read.read_scrollback(&id, after_seq, max_bytes) {
                Ok(replay) => json_ok(200, &json!(replay)),
                Err(err) => map_terminal_error(&err),
            }
        },
    )?;

    register_terminal_mutation_routes(router, identity, manager)
}

fn register_terminal_mutation_routes(
    router: &HttpRouter,
    identity: Arc<IdentityStore>,
    manager: Arc<TerminalManager>,
) -> Result<(), RouteConflictError> {
    let (id_wr, mgr_wr) = (Arc::clone(&identity), Arc::clone(&manager));
    register_mirrored(
        router,
        "POST",
        TERMINALS_WRITE_PATH,
        TERMINALS_COMPAT_WRITE_PATH,
        move |req| {
            let principal = match authenticate_request(&id_wr, req) {
                Ok(p) => p,
                Err(resp) => return resp,
            };
            let body: WriteBody = match parse_body(&req.body) {
                Ok(b) => b,
                Err(resp) => return resp,
            };
            match mgr_wr.write_input(&body.id, &principal, &body.data, wall_now_ms()) {
                Ok(written) => json_ok(200, &json!({ "id": body.id, "written": written })),
                Err(err) => map_terminal_error(&err),
            }
        },
    )?;

    let (id_rsz, mgr_rsz) = (Arc::clone(&identity), Arc::clone(&manager));
    register_mirrored(
        router,
        "POST",
        TERMINALS_RESIZE_PATH,
        TERMINALS_COMPAT_RESIZE_PATH,
        move |req| {
            let principal = match authenticate_request(&id_rsz, req) {
                Ok(p) => p,
                Err(resp) => return resp,
            };
            let body: ResizeBody = match parse_body(&req.body) {
                Ok(b) => b,
                Err(resp) => return resp,
            };
            match mgr_rsz.resize(
                &body.id,
                body.viewer_id.as_deref(),
                &principal,
                body.cols,
                body.rows,
                wall_now_ms(),
            ) {
                Ok((cols, rows)) => json_ok(200, &json!({ "id": body.id, "cols": cols, "rows": rows })),
                Err(err) => map_terminal_error(&err),
            }
        },
    )?;

    let (id_gr, mgr_gr) = (Arc::clone(&identity), Arc::clone(&manager));
    register_mirrored(
        router,
        "POST",
        TERMINALS_GRANT_PATH,
        TERMINALS_COMPAT_GRANT_PATH,
        move |req| {
            let principal = match authenticate_request(&id_gr, req) {
                Ok(p) => p,
                Err(resp) => return resp,
            };
            let body: PrincipalTargetBody = match parse_body(&req.body) {
                Ok(b) => b,
                Err(resp) => return resp,
            };
            match mgr_gr.grant_write(&body.id, &principal, &body.principal, wall_now_ms()) {
                Ok(handle) => json_ok(200, &json!({ "terminal": handle })),
                Err(err) => map_terminal_error(&err),
            }
        },
    )?;

    let (id_rev, mgr_rev) = (Arc::clone(&identity), Arc::clone(&manager));
    register_mirrored(
        router,
        "POST",
        TERMINALS_REVOKE_PATH,
        TERMINALS_COMPAT_REVOKE_PATH,
        move |req| {
            let principal = match authenticate_request(&id_rev, req) {
                Ok(p) => p,
                Err(resp) => return resp,
            };
            let body: PrincipalTargetBody = match parse_body(&req.body) {
                Ok(b) => b,
                Err(resp) => return resp,
            };
            match mgr_rev.revoke_viewer(&body.id, &principal, &body.principal, wall_now_ms()) {
                Ok(handle) => json_ok(200, &json!({ "terminal": handle })),
                Err(err) => map_terminal_error(&err),
            }
        },
    )?;

    let (id_cl, mgr_cl) = (Arc::clone(&identity), Arc::clone(&manager));
    register_mirrored(
        router,
        "POST",
        TERMINALS_CLOSE_PATH,
        TERMINALS_COMPAT_CLOSE_PATH,
        move |req| {
            let principal = match authenticate_request(&id_cl, req) {
                Ok(p) => p,
                Err(resp) => return resp,
            };
            let body: CloseBody = match parse_body(&req.body) {
                Ok(b) => b,
                Err(resp) => return resp,
            };
            match mgr_cl.close(&body.id, &principal, wall_now_ms()) {
                Ok(handle) => json_ok(200, &json!({ "terminal": handle })),
                Err(err) => map_terminal_error(&err),
            }
        },
    )
}

async fn send_ws_event(writer: &mut tokio::net::tcp::OwnedWriteHalf, event: &TerminalServerEvent) -> bool {
    let Ok(payload) = serde_json::to_string(event) else {
        return true;
    };
    let frame = encode_message(&Message::Text(payload), None);
    writer.write_all(&frame).await.is_ok()
}

fn validate_ws_bearer(req: &ParsedHttpRequest, router: &HttpRouter) -> Result<(), RoamHttpResponse> {
    let Some(identity) = router.identity() else {
        return Ok(());
    };
    let protocols = req.header_values("sec-websocket-protocol");
    let bearer = extract_ws_subprotocol_token(&protocols).or_else(|| extract_bearer(&req.headers));
    let Some(token) = bearer else {
        return Err(json_err(401, "unauthorized", "bearer token required"));
    };
    identity
        .authenticate_bearer(&token, None, wall_now_ms())
        .map(|_| ())
        .map_err(|_| json_err(401, "unauthorized", "invalid bearer token"))
}

/// Handles authenticated WebSocket attach on `/_pi-roam/terminals/ws` (and `/_p4/terminals/ws`).
pub async fn handle_terminal_ws_upgrade(
    mut stream: TcpStream,
    req: ParsedHttpRequest,
    router: &HttpRouter,
    manager: Arc<TerminalManager>,
) {
    let sec_key = match validate_ws_upgrade_headers(&req) {
        Ok(k) => k.to_owned(),
        Err(resp) => {
            write_response(&mut stream, &resp, true).await;
            return;
        }
    };
    if let Err(resp) = validate_ws_bearer(&req, router) {
        write_response(&mut stream, &resp, true).await;
        return;
    }
    let Some(terminal_id) = query_param(req.query.as_deref(), "id") else {
        write_response(&mut stream, &json_err(400, "missing_id", "query `id` required"), true).await;
        return;
    };
    let Some(ticket_id) = query_param(req.query.as_deref(), "ticket") else {
        write_response(
            &mut stream,
            &json_err(403, "terminal_invalid_ticket", "attach ticket required"),
            true,
        )
        .await;
        return;
    };
    let ticket = match manager.consume_ticket(&ticket_id, &terminal_id, wall_now_ms()) {
        Ok(t) => t,
        Err(err) => {
            write_response(&mut stream, &map_terminal_error(&err), true).await;
            return;
        }
    };
    let after_seq = query_param(req.query.as_deref(), "afterSeq")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let cols = query_param(req.query.as_deref(), "cols")
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(DEFAULT_TERMINAL_COLS);
    let rows = query_param(req.query.as_deref(), "rows")
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(DEFAULT_TERMINAL_ROWS);

    let (attachment, hello) = match manager.attach_viewer(
        &terminal_id,
        &ticket.principal,
        ticket.writable,
        (cols, rows),
        after_seq,
        wall_now_ms(),
    ) {
        Ok(pair) => pair,
        Err(err) => {
            write_response(&mut stream, &map_terminal_error(&err), true).await;
            return;
        }
    };

    if !complete_ws_handshake(&mut stream, &req, &sec_key).await {
        manager.detach_viewer(&terminal_id, &attachment.viewer_id, wall_now_ms());
        return;
    }
    run_terminal_ws_loop(stream, manager, attachment, hello).await;
}

async fn complete_ws_handshake(stream: &mut TcpStream, req: &ParsedHttpRequest, sec_key: &str) -> bool {
    let accept = accept_key(sec_key);
    let protocols = req.header_values("sec-websocket-protocol");
    let negotiated = protocols
        .iter()
        .flat_map(|h| h.split(','))
        .map(str::trim)
        .any(|p| p == TERMINALS_WS_SUBPROTOCOL);
    let response = if negotiated {
        format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: {TERMINALS_WS_SUBPROTOCOL}\r\n\r\n"
        )
    } else {
        format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        )
    };
    if stream.write_all(response.as_bytes()).await.is_err() {
        return false;
    }
    drop(stream.set_nodelay(true));
    true
}

async fn run_terminal_ws_loop(
    stream: TcpStream,
    manager: Arc<TerminalManager>,
    mut attachment: super::manager::ViewerAttachmentHandle,
    hello: TerminalServerEvent,
) {
    let (mut reader, mut writer) = stream.into_split();
    if !send_ws_event(&mut writer, &hello).await {
        manager.detach_viewer(&attachment.terminal_id, &attachment.viewer_id, wall_now_ms());
        return;
    }
    let mut read_buf = [0u8; 4096];
    let mut decoder = MessageDecoder::server(128 * 1024);

    loop {
        tokio::select! {
            changed = attachment.revoke_rx.changed() => {
                let reason = attachment
                    .revoke_rx
                    .borrow()
                    .clone()
                    .unwrap_or_else(|| "revoked".to_owned());
                let _ = send_ws_event(&mut writer, &TerminalServerEvent::Revoked {
                    terminal_id: attachment.terminal_id.clone(),
                    reason,
                }).await;
                let close_frame = encode_message(&Message::Close(Some(4003), "revoked".to_owned()), None);
                drop(writer.write_all(&close_frame).await);
                if changed.is_ok() || changed.is_err() {
                    break;
                }
            }
            ev = attachment.events_rx.recv() => match ev {
                Ok(event) => {
                    if !send_ws_event(&mut writer, &event).await {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            },
            read_res = reader.read(&mut read_buf) => match read_res {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if !handle_ws_incoming(&manager, &attachment, &mut decoder, &read_buf[..n], &mut writer).await {
                        break;
                    }
                }
            }
        }
    }
    manager.detach_viewer(&attachment.terminal_id, &attachment.viewer_id, wall_now_ms());
}

async fn handle_ws_incoming(
    manager: &TerminalManager,
    attachment: &super::manager::ViewerAttachmentHandle,
    decoder: &mut MessageDecoder,
    bytes: &[u8],
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
) -> bool {
    let Ok(msgs) = decoder.push(bytes) else {
        return false;
    };
    for msg in msgs {
        match msg {
            Message::Ping(data) => {
                let pong = encode_message(&Message::Pong(data), None);
                if writer.write_all(&pong).await.is_err() {
                    return false;
                }
            }
            Message::Close(_, _) => return false,
            Message::Text(text) => {
                if !handle_client_json_frame(manager, attachment, &text, writer).await {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

async fn handle_client_json_frame(
    manager: &TerminalManager,
    attachment: &super::manager::ViewerAttachmentHandle,
    text: &str,
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
) -> bool {
    let frame = match serde_json::from_str::<TerminalClientFrame>(text) {
        Ok(f) => f,
        Err(err) => {
            return send_ws_event(
                writer,
                &TerminalServerEvent::Error {
                    code: "invalid_frame".to_owned(),
                    message: err.to_string(),
                },
            )
            .await;
        }
    };
    match frame {
        TerminalClientFrame::Input { data } => {
            if !attachment.writable {
                return send_ws_event(
                    writer,
                    &TerminalServerEvent::Error {
                        code: "terminal_forbidden".to_owned(),
                        message: "read-only viewer cannot write input".to_owned(),
                    },
                )
                .await;
            }
            if let Err(err) = manager.write_input(&attachment.terminal_id, &attachment.principal, &data, wall_now_ms())
            {
                return send_ws_event(
                    writer,
                    &TerminalServerEvent::Error {
                        code: err.code().to_owned(),
                        message: err.to_string(),
                    },
                )
                .await;
            }
            true
        }
        TerminalClientFrame::Resize { cols, rows } => {
            if let Err(err) = manager.resize(
                &attachment.terminal_id,
                Some(&attachment.viewer_id),
                &attachment.principal,
                cols,
                rows,
                wall_now_ms(),
            ) {
                return send_ws_event(
                    writer,
                    &TerminalServerEvent::Error {
                        code: err.code().to_owned(),
                        message: err.to_string(),
                    },
                )
                .await;
            }
            true
        }
        TerminalClientFrame::Ping { client_ts_ms } => {
            send_ws_event(
                writer,
                &TerminalServerEvent::Pong {
                    client_ts_ms,
                    server_ts_ms: wall_now_ms(),
                },
            )
            .await
        }
    }
}
