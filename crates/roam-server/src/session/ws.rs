//! WebSocket subscription handler for `/_pi-roam/sessions/:id/ws` and `/_p4/sessions/:id/ws`.

use super::manager::SessionWorkspaceManager;
use super::types::{SESSION_WS_SUBPROTOCOL, SessionAccessAction, SessionRecord, SessionWsEvent};
use crate::http::parser::ParsedHttpRequest;
use crate::http::router::{HttpRouter, RoamHttpResponse, write_response};
use crate::identity::{AuthSession, extract_ws_subprotocol_token, wall_now_ms};
use crate::ws::validate_ws_upgrade_headers;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::broadcast;
use websocket::{Message, MessageDecoder, accept_key, encode_message};

const WS_PROTO_HDR: &str = "sec-websocket-protocol";

pub fn extract_session_ws_id(path: &str) -> Option<&str> {
    let rest = path
        .strip_prefix("/_pi-roam/sessions/")
        .or_else(|| path.strip_prefix("/_p4/sessions/"))?;
    let id = rest.strip_suffix("/ws")?;
    (!id.is_empty() && !id.contains('/')).then_some(id)
}

pub async fn handle_session_ws_upgrade(
    mut stream: TcpStream,
    req: ParsedHttpRequest,
    router: &HttpRouter,
    manager: Arc<SessionWorkspaceManager>,
) {
    let open_ts_ms = wall_now_ms();
    let prep = match prepare_ws_upgrade(&req, router, &manager) {
        Ok(p) => p,
        Err(resp) => {
            write_response(&mut stream, &resp, true).await;
            return;
        }
    };
    let limit = query_param(req.query.as_deref(), "limit").and_then(|s| s.parse::<usize>().ok());
    let after_part_seq = query_param(req.query.as_deref(), "afterPartSeq")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let mut conn = SessionWsConnection::new(stream, manager, prep);
    conn.run(open_ts_ms, limit, after_part_seq).await;
}

pub struct SessionWsConnection {
    stream: TcpStream,
    manager: Arc<SessionWorkspaceManager>,
    prep: PreparedWs,
    decoder: MessageDecoder,
}

impl SessionWsConnection {
    fn new(stream: TcpStream, manager: Arc<SessionWorkspaceManager>, prep: PreparedWs) -> Self {
        Self {
            stream,
            manager,
            prep,
            decoder: MessageDecoder::server(64 * 1024),
        }
    }

    pub async fn run(&mut self, open_ts_ms: u64, limit: Option<usize>, after_part_seq: u64) {
        let ready = self.handshake_and_first_page(open_ts_ms, limit, after_part_seq).await;
        if ready {
            self.pump().await;
        }
        self.manager
            .unregister_subscriber(&self.prep.session_id, self.prep.sub_id);
    }

    async fn handshake_and_first_page(&mut self, open_ts_ms: u64, limit: Option<usize>, after_part_seq: u64) -> bool {
        if send_ws_handshake(&mut self.stream, &self.prep.sec_key, &self.prep.protocols)
            .await
            .is_err()
        {
            return false;
        }
        if let Some(first_ev) = self
            .manager
            .build_first_page_event(&self.prep.session, open_ts_ms, limit)
            && send_ws_json(&mut self.stream, &first_ev).await.is_err()
        {
            return false;
        }
        for part in self
            .manager
            .replay_active_stream_parts(&self.prep.session_id, after_part_seq)
        {
            if send_ws_json(&mut self.stream, &part).await.is_err() {
                return false;
            }
        }
        true
    }

    async fn pump(&mut self) {
        let mut buf = [0u8; 4096];
        loop {
            let keep_going = tokio::select! {
                ev = self.prep.rx.recv() => self.on_event(ev).await,
                rd = self.stream.read(&mut buf) => self.on_bytes(rd, &buf).await,
            };
            if !keep_going {
                break;
            }
        }
    }

    async fn on_event(&mut self, ev: Result<SessionWsEvent, broadcast::error::RecvError>) -> bool {
        let Ok(event) = ev else {
            return false;
        };
        if send_ws_json(&mut self.stream, &event).await.is_err() {
            return false;
        }
        !self.is_terminal_event(&event)
    }

    fn is_terminal_event(&self, event: &SessionWsEvent) -> bool {
        match event {
            SessionWsEvent::SessionRemoved { .. } => true,
            SessionWsEvent::AccessRevoked { .. } => !self
                .manager
                .check_access(&self.prep.session_id, &self.prep.auth, SessionAccessAction::Subscribe)
                .is_ok_and(|d| d.allowed),
            _ => false,
        }
    }

    async fn on_bytes(&mut self, rd: Result<usize, std::io::Error>, buf: &[u8]) -> bool {
        let Ok(n) = rd else {
            return false;
        };
        if n == 0 {
            return false;
        }
        if let Ok(msgs) = self.decoder.push(&buf[..n]) {
            for msg in msgs {
                match msg {
                    Message::Close(_, _) => return false,
                    Message::Ping(payload) => {
                        if self
                            .stream
                            .write_all(&encode_message(&Message::Pong(payload), None))
                            .await
                            .is_err()
                        {
                            return false;
                        }
                    }
                    _ => {}
                }
            }
        }
        true
    }
}

struct PreparedWs {
    sec_key: String,
    protocols: Vec<String>,
    session_id: String,
    auth: AuthSession,
    sub_id: u64,
    rx: broadcast::Receiver<SessionWsEvent>,
    session: SessionRecord,
}

fn prepare_ws_upgrade(
    req: &ParsedHttpRequest,
    router: &HttpRouter,
    manager: &SessionWorkspaceManager,
) -> Result<PreparedWs, RoamHttpResponse> {
    let sec_key = validate_ws_upgrade_headers(req)?.to_owned();
    let session_id = extract_session_ws_id(&req.path)
        .map(str::to_owned)
        .ok_or_else(|| json_err(400, "invalid_session_ws", "invalid session ws path"))?;
    let auth = authenticate_ws_caller(router, req)?;
    let (sub_id, rx, session) = manager
        .register_subscriber(&session_id, &auth)
        .map_err(|err| json_err(err.http_status(), err.code(), &err.to_string()))?;
    Ok(PreparedWs {
        sec_key,
        protocols: req.header_values(WS_PROTO_HDR),
        session_id,
        auth,
        sub_id,
        rx,
        session,
    })
}

fn authenticate_ws_caller(router: &HttpRouter, req: &ParsedHttpRequest) -> Result<AuthSession, RoamHttpResponse> {
    let identity = router
        .identity()
        .ok_or_else(|| json_err(500, "identity_unconfigured", "identity store unavailable"))?;
    let protocols = req.header_values(WS_PROTO_HDR);
    let token = extract_ws_subprotocol_token(&protocols)
        .or_else(|| extract_bearer_header(req))
        .or_else(|| query_param(req.query.as_deref(), "token"))
        .ok_or_else(|| json_err(401, "unauthorized", "bearer token required"))?;
    identity
        .authenticate_bearer(&token, None, wall_now_ms())
        .map_err(|_| json_err(401, "unauthorized", "invalid bearer token"))
}

fn extract_bearer_header(req: &ParsedHttpRequest) -> Option<String> {
    let raw = req.first_header("authorization")?.trim();
    raw.strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

async fn send_ws_handshake(stream: &mut TcpStream, sec_key: &str, protocols: &[String]) -> Result<(), std::io::Error> {
    let accept = accept_key(sec_key);
    let negotiated = protocols
        .iter()
        .flat_map(|h| h.split(','))
        .map(str::trim)
        .any(|p| p == SESSION_WS_SUBPROTOCOL);
    let proto_line = if negotiated {
        format!("Sec-WebSocket-Protocol: {SESSION_WS_SUBPROTOCOL}\r\n")
    } else {
        String::new()
    };
    let resp = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n{proto_line}\r\n"
    );
    stream.write_all(resp.as_bytes()).await?;
    drop(stream.set_nodelay(true));
    Ok(())
}

async fn send_ws_json(stream: &mut TcpStream, event: &SessionWsEvent) -> Result<(), std::io::Error> {
    let text = serde_json::to_string(event).unwrap_or_else(|_| Value::Null.to_string());
    stream.write_all(&encode_message(&Message::Text(text), None)).await
}

fn query_param(query: Option<&str>, key: &str) -> Option<String> {
    query?.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key && !v.is_empty()).then(|| v.to_owned())
    })
}

fn json_err(status: u16, code: &str, message: &str) -> RoamHttpResponse {
    let body = serde_json::to_vec(&json!({ "error": code, "message": message })).unwrap_or_else(|_| b"{}".to_vec());
    RoamHttpResponse::new(status, body).with_header("Content-Type", "application/json; charset=utf-8")
}
