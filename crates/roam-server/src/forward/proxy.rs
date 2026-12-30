//! Isolated HTTP streaming and WebSocket upgrade proxy with immediate revocation abort.

use super::headers::{
    ForwardOriginContext, sanitize_downstream_response_headers, sanitize_upstream_request_headers,
    sanitize_upstream_target,
};
use super::manager::PortForwardManager;
use super::types::ForwardError;
use crate::http::parser::{HttpParseError, ParsedHttpRequest, read_http_request};
use crate::http::router::{RoamHttpResponse, write_response};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

const MAX_UPSTREAM_HEADER_BYTES: usize = 32 * 1024;
const STREAM_CHUNK_BYTES: usize = 64 * 1024;

struct ActiveConnEntry {
    forward_id: String,
    owner_id: String,
    subject_id: Option<String>,
    grant_epoch: u64,
    abort_tx: watch::Sender<bool>,
}

/// Tracks active streaming HTTP and WebSocket connections so revoking a grant,
/// withdrawing a forward, removing an owner, or shutting down aborts live traffic immediately.
#[derive(Default)]
pub struct ActiveConnectionRegistry {
    next_id: AtomicU64,
    entries: Mutex<BTreeMap<u64, ActiveConnEntry>>,
}

pub struct ActiveConnGuard {
    id: u64,
    registry: Arc<ActiveConnectionRegistry>,
    pub abort_rx: watch::Receiver<bool>,
}

impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.registry.entries.lock() {
            guard.remove(&self.id);
        }
    }
}

impl ActiveConnectionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        self: &Arc<Self>,
        forward_id: &str,
        owner_id: &str,
        subject_id: Option<String>,
        grant_epoch: u64,
    ) -> ActiveConnGuard {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (abort_tx, abort_rx) = watch::channel(false);
        if let Ok(mut guard) = self.entries.lock() {
            guard.insert(
                id,
                ActiveConnEntry {
                    forward_id: forward_id.to_owned(),
                    owner_id: owner_id.to_owned(),
                    subject_id,
                    grant_epoch,
                    abort_tx,
                },
            );
        }
        ActiveConnGuard {
            id,
            registry: Arc::clone(self),
            abort_rx,
        }
    }

    pub fn abort_forward(&self, forward_id: &str) -> usize {
        self.abort_matching(|e| e.forward_id == forward_id)
    }

    pub fn abort_forward_subject(&self, forward_id: &str, subject_id: &str) -> usize {
        self.abort_matching(|e| e.forward_id == forward_id && e.subject_id.as_deref() == Some(subject_id))
    }

    pub fn abort_forward_stale_epoch(&self, forward_id: &str, current_epoch: u64) -> usize {
        self.abort_matching(|e| e.forward_id == forward_id && e.grant_epoch < current_epoch)
    }

    pub fn abort_owner(&self, owner_id: &str) -> usize {
        self.abort_matching(|e| e.owner_id == owner_id)
    }

    pub fn abort_all(&self) -> usize {
        self.abort_matching(|_| true)
    }

    pub fn active_count(&self) -> usize {
        self.entries.lock().map_or(0, |g| g.len())
    }

    fn abort_matching(&self, predicate: impl Fn(&ActiveConnEntry) -> bool) -> usize {
        let Ok(guard) = self.entries.lock() else {
            return 0;
        };
        let mut count = 0usize;
        for entry in guard.values() {
            if predicate(entry) {
                entry.abort_tx.send_replace(true);
                count += 1;
            }
        }
        count
    }
}

struct ParsedUpstreamHead {
    status_line: String,
    status_code: u16,
    headers: Vec<(String, String)>,
    trailing: Vec<u8>,
}

async fn read_upstream_head(
    upstream: &mut TcpStream,
    abort_rx: &mut watch::Receiver<bool>,
) -> Result<ParsedUpstreamHead, ForwardError> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = tokio::select! {
            biased;
            _ = abort_rx.changed() => {
                return Err(ForwardError::ForwardWithdrawn { forward_id: "revoked".to_owned() });
            }
            res = upstream.read(&mut tmp) => {
                res.map_err(|err| ForwardError::ProxyFailed { reason: err.to_string() })?
            }
        };
        if n == 0 {
            return Err(ForwardError::ProxyFailed {
                reason: "upstream closed before sending HTTP response headers".to_owned(),
            });
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > MAX_UPSTREAM_HEADER_BYTES {
            return Err(ForwardError::ProxyFailed {
                reason: "upstream response headers exceeded limit".to_owned(),
            });
        }
    };

    let head_str = std::str::from_utf8(&buf[..header_end]).map_err(|_| ForwardError::ProxyFailed {
        reason: "upstream response headers were not valid UTF-8".to_owned(),
    })?;
    let mut lines = head_str.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| ForwardError::ProxyFailed {
            reason: "empty upstream status line".to_owned(),
        })?
        .to_owned();
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| ForwardError::ProxyFailed {
            reason: format!("invalid upstream status line `{status_line}`"),
        })?;
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect();
    let trailing = buf[header_end + 4..].to_vec();
    Ok(ParsedUpstreamHead {
        status_line,
        status_code,
        headers,
        trailing,
    })
}

fn format_upstream_request(
    req: &ParsedHttpRequest,
    upstream_path: &str,
    sanitized_headers: &[(String, String)],
) -> Vec<u8> {
    let target = sanitize_upstream_target(upstream_path, req.query.as_deref());
    let mut out = Vec::with_capacity(512 + req.body.len());
    out.extend_from_slice(format!("{} {} HTTP/1.1\r\n", req.method, target).as_bytes());
    for (k, v) in sanitized_headers {
        out.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(&req.body);
    out
}

fn format_downstream_head(status_line: &str, headers: &[(String, String)], trailing: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(512 + trailing.len());
    out.extend_from_slice(status_line.as_bytes());
    out.extend_from_slice(b"\r\n");
    for (k, v) in headers {
        out.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(trailing);
    out
}

async fn pump_traffic(
    client: &mut TcpStream,
    upstream: &mut TcpStream,
    ws_switched: bool,
    is_head: bool,
    client_leftover: &[u8],
    abort_rx: &mut watch::Receiver<bool>,
) {
    if ws_switched {
        if !client_leftover.is_empty() && upstream.write_all(client_leftover).await.is_err() {
            return;
        }
        tokio::select! {
            biased;
            _ = abort_rx.changed() => {
                drop(client.shutdown().await);
                drop(upstream.shutdown().await);
            }
            _ = tokio::io::copy_bidirectional(client, upstream) => {}
        }
        return;
    }
    if is_head {
        return;
    }
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    loop {
        let n = tokio::select! {
            biased;
            _ = abort_rx.changed() => {
                drop(client.shutdown().await);
                drop(upstream.shutdown().await);
                return;
            }
            res = upstream.read(&mut buf) => match res {
                Ok(n) => n,
                Err(_) => return,
            }
        };
        if n == 0 || client.write_all(&buf[..n]).await.is_err() {
            return;
        }
    }
}

pub fn forward_error_response(err: &ForwardError) -> RoamHttpResponse {
    RoamHttpResponse::error(err.http_status(), &err.to_string())
        .with_header("Cache-Control", "no-store")
        .with_header("Cross-Origin-Opener-Policy", "same-origin")
        .with_header("Cross-Origin-Resource-Policy", "same-origin")
}

/// Proxies one HTTP or WebSocket request through an active `PortForward`.
pub async fn proxy_forward_connection(
    mut client: TcpStream,
    req: ParsedHttpRequest,
    manager: Arc<PortForwardManager>,
    forward_id: &str,
    upstream_path: &str,
    proxy_prefix: Option<&str>,
) {
    let is_head = req.method.eq_ignore_ascii_case("HEAD");
    let admitted = match manager.admit_proxy_request(forward_id, &req) {
        Ok(admitted) => admitted,
        Err(err) => {
            write_response(&mut client, &forward_error_response(&err), !is_head).await;
            return;
        }
    };

    let mut conn_guard = manager.connections().register(
        &admitted.forward.id,
        &admitted.forward.owner_id,
        admitted.subject_id.clone(),
        admitted.forward.grant_epoch,
    );

    // Record-then-check against revoke-then-close leaves zero race window.
    if !manager.is_still_admitted(
        &admitted.forward.id,
        admitted.forward.grant_epoch,
        admitted.subject_id.as_deref(),
    ) {
        drop(client.shutdown().await);
        return;
    }

    let mut upstream = match admitted.carrier.connect_upstream(&admitted.upstream_addr).await {
        Ok(stream) => stream,
        Err(err) => {
            write_response(&mut client, &forward_error_response(&err), !is_head).await;
            return;
        }
    };

    let is_ws = req.has_upgrade_websocket();
    {
        let req_headers = sanitize_upstream_request_headers(
            &req.headers,
            &admitted.forward.target_host,
            admitted.forward.target_port,
            is_ws,
        );
        let wire_req = format_upstream_request(&req, upstream_path, &req_headers);
        if upstream.write_all(&wire_req).await.is_err() {
            let err = ForwardError::UpstreamUnavailable {
                reason: "failed writing request to upstream".to_owned(),
            };
            write_response(&mut client, &forward_error_response(&err), !is_head).await;
            return;
        }
    }

    let head = match read_upstream_head(&mut upstream, &mut conn_guard.abort_rx).await {
        Ok(head) => head,
        Err(err) => {
            if !*conn_guard.abort_rx.borrow() {
                write_response(&mut client, &forward_error_response(&err), !is_head).await;
            }
            return;
        }
    };

    let ws_switched = is_ws && head.status_code == 101;
    {
        let public_origin = admitted.forward.private_url();
        let ctx = ForwardOriginContext {
            upstream_host: &admitted.forward.target_host,
            upstream_port: admitted.forward.target_port,
            forward_public_origin: &public_origin,
            proxy_prefix,
        };
        let resp_headers = sanitize_downstream_response_headers(&head.headers, ctx, ws_switched);
        let wire_head = format_downstream_head(&head.status_line, &resp_headers, &head.trailing);
        if client.write_all(&wire_head).await.is_err() {
            return;
        }
    }

    pump_traffic(
        &mut client,
        &mut upstream,
        ws_switched,
        is_head,
        &req.leftover,
        &mut conn_guard.abort_rx,
    )
    .await;
}

/// Runs the isolated per-forward listener loop until `stop_rx` signals withdrawal or shutdown.
pub fn spawn_forward_listener(
    std_listener: std::net::TcpListener,
    forward_id: String,
    manager: Arc<PortForwardManager>,
    mut stop_rx: watch::Receiver<bool>,
) -> Result<(), ForwardError> {
    let listener = TcpListener::from_std(std_listener).map_err(|err| ForwardError::CarrierUnavailable {
        carrier_id: "listener".to_owned(),
        reason: format!("tokio TcpListener::from_std failed: {err}"),
    })?;
    tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                biased;
                _ = stop_rx.changed() => break,
                res = listener.accept() => res,
            };
            let Ok((mut stream, _peer)) = accepted else {
                break;
            };
            drop(stream.set_nodelay(true));
            let mgr = Arc::clone(&manager);
            let fid = forward_id.clone();
            tokio::spawn(async move {
                match read_http_request(&mut stream).await {
                    Ok(req) => {
                        let path = req.path.clone();
                        proxy_forward_connection(stream, req, mgr, &fid, &path, None).await;
                    }
                    Err(HttpParseError::Closed | HttpParseError::Timeout) => {}
                    Err(HttpParseError::TooLarge) => {
                        write_response(&mut stream, &RoamHttpResponse::error(431, "request too large"), true).await;
                    }
                    Err(HttpParseError::Malformed(msg)) => {
                        write_response(&mut stream, &RoamHttpResponse::error(400, &msg), true).await;
                    }
                }
            });
        }
    });
    Ok(())
}
