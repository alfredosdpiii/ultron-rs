//! Loopback reverse-proxy admission benchmark (`roam-server-bench admission`):
//! 1,000 admitted HTTP + `/chord` WebSocket handshakes with client-clock latency percentiles.

use crate::http::router::HttpRouter;
use crate::origin::{HostPolicy, SharedHostPolicy, SignInLinks};
use roam_core::wire::{ChordFrame, ChordMessage, HelloPayload, PROTOCOL_VERSION, decode_frame, encode_frame};
use roam_data::link::WsConfig;
use roam_data::reactor::{ChordReactor, DEFAULT_INCARNATION, ReactorConfig};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use websocket::{ClientHandshake, Message, MessageDecoder, encode_message};

pub const DEFAULT_ADMISSION_HANDSHAKES: usize = 1_000;
pub const DEFAULT_ADMISSION_P95_CAP_MS: f64 = 75.0;
const BENCH_PUBLIC_HOST: &str = "bench.roam.test";
const BENCH_ORIGIN: &str = "https://bench.roam.test";

#[derive(Clone, Debug)]
pub struct AdmissionBenchConfig {
    pub handshakes: usize,
    pub cap_p95_ms: f64,
}

impl AdmissionBenchConfig {
    pub const fn standard() -> Self {
        Self {
            handshakes: DEFAULT_ADMISSION_HANDSHAKES,
            cap_p95_ms: DEFAULT_ADMISSION_P95_CAP_MS,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AdmissionBenchReport {
    pub handshakes: usize,
    pub http_ok: usize,
    pub ws_ok: usize,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub min_ms: f64,
    pub max_ms: f64,
    pub gate_p95_cap_ms: f64,
    pub gate_pass: bool,
}

pub async fn run_admission_bench(config: AdmissionBenchConfig) -> Result<AdmissionBenchReport, String> {
    let (proxy_addr, shutdown_tx) = spawn_bench_topology().await?;
    let (samples_ms, http_ok, ws_ok) = execute_handshakes(proxy_addr, config.handshakes).await?;
    // Receiver may already have exited; shutdown is idempotent.
    let _ = shutdown_tx.send(true);
    Ok(summarize_report(samples_ms, config, http_ok, ws_ok))
}

async fn execute_handshakes(proxy_addr: SocketAddr, count: usize) -> Result<(Vec<f64>, usize, usize), String> {
    let mut samples_ms = Vec::with_capacity(count);
    let mut http_ok = 0usize;
    let mut ws_ok = 0usize;

    for idx in 0..count {
        let start = Instant::now();
        if idx % 2 == 0 {
            let path = match (idx / 2) % 3 {
                0 => "/",
                1 => "/manifest.webmanifest",
                _ => "/sw.js",
            };
            run_http_handshake(proxy_addr, path).await?;
            http_ok += 1;
        } else {
            run_chord_ws_handshake(proxy_addr).await?;
            ws_ok += 1;
        }
        samples_ms.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    Ok((samples_ms, http_ok, ws_ok))
}

fn summarize_report(
    mut samples_ms: Vec<f64>,
    config: AdmissionBenchConfig,
    http_ok: usize,
    ws_ok: usize,
) -> AdmissionBenchReport {
    samples_ms.sort_by(f64::total_cmp);
    let p95_ms = percentile_pct(&samples_ms, 95);
    AdmissionBenchReport {
        handshakes: config.handshakes,
        http_ok,
        ws_ok,
        p50_ms: percentile_pct(&samples_ms, 50),
        p95_ms,
        p99_ms: percentile_pct(&samples_ms, 99),
        min_ms: samples_ms.first().copied().unwrap_or(0.0),
        max_ms: samples_ms.last().copied().unwrap_or(0.0),
        gate_p95_cap_ms: config.cap_p95_ms,
        gate_pass: http_ok + ws_ok == config.handshakes && p95_ms <= config.cap_p95_ms,
    }
}

async fn spawn_bench_topology() -> Result<(SocketAddr, watch::Sender<bool>), String> {
    let mut policy = HostPolicy::new();
    policy
        .add_public_host(BENCH_PUBLIC_HOST)
        .map_err(|err| err.to_string())?;
    let shared = SharedHostPolicy::new(policy, Arc::new(SignInLinks::new()));
    let reactor = ChordReactor::new(ReactorConfig::standard());
    let router = Arc::new(HttpRouter::new(shared, reactor, WsConfig::chord()));

    let backend_listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|err| format!("bind backend failed: {err}"))?;
    let backend_addr = backend_listener
        .local_addr()
        .map_err(|err| format!("backend local_addr failed: {err}"))?;

    let proxy_listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|err| format!("bind proxy failed: {err}"))?;
    let proxy_addr = proxy_listener
        .local_addr()
        .map_err(|err| format!("proxy local_addr failed: {err}"))?;

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    spawn_backend_loop(backend_listener, backend_addr, router, shutdown_rx.clone());
    spawn_tcp_proxy_loop(proxy_listener, backend_addr, shutdown_rx);
    Ok((proxy_addr, shutdown_tx))
}

fn spawn_backend_loop(
    listener: TcpListener,
    bound_addr: SocketAddr,
    router: Arc<HttpRouter>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                accepted = listener.accept() => {
                    if let Ok((stream, peer)) = accepted {
                        let local = stream.local_addr().unwrap_or(bound_addr);
                        tokio::spawn(Arc::clone(&router).handle_connection(stream, peer, local));
                    } else {
                        break;
                    }
                }
            }
        }
    });
}

fn spawn_tcp_proxy_loop(listener: TcpListener, backend_addr: SocketAddr, mut shutdown_rx: watch::Receiver<bool>) {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                accepted = listener.accept() => {
                    if let Ok((mut client, _)) = accepted {
                        tokio::spawn(async move {
                            drop(client.set_nodelay(true));
                            if let Ok(mut upstream) = TcpStream::connect(backend_addr).await {
                                drop(upstream.set_nodelay(true));
                                drop(tokio::io::copy_bidirectional(&mut client, &mut upstream).await);
                            }
                        });
                    } else {
                        break;
                    }
                }
            }
        }
    });
}

async fn run_http_handshake(proxy_addr: SocketAddr, path: &str) -> Result<(), String> {
    let mut stream = TcpStream::connect(proxy_addr)
        .await
        .map_err(|err| format!("http connect failed: {err}"))?;
    drop(stream.set_nodelay(true));
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {BENCH_PUBLIC_HOST}\r\nX-Forwarded-For: 203.0.113.10\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|err| format!("http write failed: {err}"))?;
    let mut resp = Vec::with_capacity(512);
    stream
        .read_to_end(&mut resp)
        .await
        .map_err(|err| format!("http read failed: {err}"))?;
    if !resp.starts_with(b"HTTP/1.1 200 OK\r\n") {
        return Err(format!("unexpected HTTP response for {path}"));
    }
    Ok(())
}

async fn run_chord_ws_handshake(proxy_addr: SocketAddr) -> Result<(), String> {
    let mut stream = TcpStream::connect(proxy_addr)
        .await
        .map_err(|err| format!("ws connect failed: {err}"))?;
    drop(stream.set_nodelay(true));

    let handshake = ClientHandshake::new(None);
    let mut req = format!("GET /chord HTTP/1.1\r\nHost: {BENCH_PUBLIC_HOST}\r\nOrigin: {BENCH_ORIGIN}\r\n");
    for (name, value) in handshake.request_headers() {
        req.push_str(&format!("{name}: {value}\r\n"));
    }
    req.push_str("\r\n");
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|err| format!("ws write failed: {err}"))?;

    let (head, leftover) = read_http_head_bytes(&mut stream).await?;
    validate_ws_101(&head, &handshake)?;
    exchange_chord_hello(&mut stream, leftover).await
}

async fn read_http_head_bytes(stream: &mut TcpStream) -> Result<(String, Vec<u8>), String> {
    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 1024];
    loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = std::str::from_utf8(&buf[..pos])
                .map_err(|err| format!("invalid ws response utf8: {err}"))?
                .to_owned();
            return Ok((head, buf[pos + 4..].to_vec()));
        }
        let n = stream
            .read(&mut chunk)
            .await
            .map_err(|err| format!("ws head read failed: {err}"))?;
        if n == 0 {
            return Err("ws closed before 101 head".to_owned());
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

fn validate_ws_101(head: &str, handshake: &ClientHandshake) -> Result<(), String> {
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let lookup = |name: &str| headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone());
    if !handshake.accepted(status, &lookup) {
        return Err(format!("ws upgrade rejected with status {status}"));
    }
    Ok(())
}

async fn exchange_chord_hello(stream: &mut TcpStream, leftover: Vec<u8>) -> Result<(), String> {
    let hello = ChordFrame::new(ChordMessage::Hello(HelloPayload {
        protocol: u64::from(PROTOCOL_VERSION),
        incarnation: DEFAULT_INCARNATION.to_owned(),
        calls: Some(64),
    }));
    let payload = encode_frame(&hello).map_err(|err| format!("encode hello failed: {err}"))?;
    let wire = encode_message(&Message::Binary(payload), Some([0x12, 0x34, 0x56, 0x78]));
    stream
        .write_all(&wire)
        .await
        .map_err(|err| format!("ws send hello failed: {err}"))?;

    let mut decoder = MessageDecoder::client(1024 * 1024);
    if !leftover.is_empty() && check_welcome(&mut decoder, &leftover)? {
        return Ok(());
    }
    let mut buf = [0u8; 2048];
    loop {
        let n = stream
            .read(&mut buf)
            .await
            .map_err(|err| format!("ws read welcome failed: {err}"))?;
        if n == 0 {
            return Err("ws closed before Chord Welcome".to_owned());
        }
        if check_welcome(&mut decoder, &buf[..n])? {
            return Ok(());
        }
    }
}

fn check_welcome(decoder: &mut MessageDecoder, chunk: &[u8]) -> Result<bool, String> {
    let messages = decoder.push(chunk).map_err(|err| format!("ws decode failed: {err}"))?;
    for msg in messages {
        if let Message::Binary(bytes) = msg {
            let frame = decode_frame(&bytes).map_err(|err| format!("chord decode failed: {err}"))?;
            if matches!(frame.message, ChordMessage::Hello(_)) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn percentile_pct(sorted: &[f64], pct: usize) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let last = sorted.len().saturating_sub(1);
    let idx = last.saturating_mul(pct).div_ceil(100);
    sorted[idx.min(last)]
}
