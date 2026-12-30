//! Live `/chord` interop server and loopback 100-subscriber fanout benchmark harness.

use super::{ChordSyncClient, ChordWsServer, ClientEvent};
use crate::link::WsConfig;
use crate::reactor::{CallInvocation, CallReply, ChordReactor, ContractDeclaration, ReactorConfig};
use crate::view::RetentionPolicy;
use roam_core::wire::{PartLimits, WireAddress};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// Canonical `demo.room` remote contract matching `@earendil-works/chord` (`d5c6ac06`) for live TS interop.
pub fn demo_room_contract() -> ContractDeclaration {
    let doc_schema = json!({
        "additionalProperties": false,
        "properties": {
            "body": { "type": "string" },
            "rev": { "type": "integer" }
        },
        "required": ["body", "rev"],
        "type": "object"
    });
    let result_schema = json!({
        "additionalProperties": false,
        "properties": {
            "ok": { "type": "boolean" },
            "rev": { "type": "integer" }
        },
        "required": ["ok", "rev"],
        "type": "object"
    });
    ContractDeclaration::remote("demo.room", 1, json!([]))
        .with_state("doc", doc_schema.clone(), json!({"rev": 0, "body": "initial"}))
        .with_method("setDoc", doc_schema, result_schema)
        .with_tick("read", vec!["doc".into()])
        .with_tick("write", vec!["setDoc".into()])
        .with_grantable(["doc", "setDoc"])
}

fn build_demo_reactor(retention: usize, in_flight_window: usize, compression: bool) -> (ChordReactor, String) {
    let mut cfg = ReactorConfig::standard();
    cfg.retention_policy = RetentionPolicy::with_limits(retention.max(1), 4 * 1024 * 1024);
    cfg.in_flight_window = in_flight_window.max(1);
    cfg.max_queue_frames = retention.max(2);
    cfg.compression = compression;

    let reactor = ChordReactor::new(cfg);
    let contract = demo_room_contract();
    let fp = contract.fingerprint();
    reactor.register_contract(contract);

    let reactor_ref = reactor.clone();
    reactor.register_method(
        "demo.room",
        "setDoc",
        Arc::new(move |inv: CallInvocation| {
            let r = reactor_ref.clone();
            Box::pin(async move {
                let args = inv.args.unwrap_or_else(|| json!({}));
                let rev = args.get("rev").and_then(Value::as_i64).unwrap_or(0);
                let body = args.get("body").and_then(Value::as_str).unwrap_or("").to_owned();
                r.set_member_value("demo.room", "doc", json!({"rev": rev, "body": body}));
                CallReply::Value(Some(json!({"ok": true, "rev": rev})))
            })
        }),
    );
    (reactor, fp)
}

async fn wait_stdin_eof() {
    let (eof_tx, eof_rx) = tokio::sync::oneshot::channel::<()>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 64];
        let mut stdin = std::io::stdin().lock();
        while let Ok(n) = stdin.read(&mut buf) {
            if n == 0 {
                break;
            }
        }
        let _ = eof_tx.send(()); // runtime may already be shutting down
    });
    let _ = eof_rx.await; // exit cleanly on EOF or channel drop
}

/// Serve the `demo.room` contract over loopback `/chord` WebSocket until stdin reaches EOF.
pub fn serve_chord_demo(
    port: u16,
    retention: usize,
    in_flight_window: usize,
    compression: bool,
) -> Result<Value, String> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|err| err.to_string())?;
    rt.block_on(async {
        let (reactor, fp) = build_demo_reactor(retention, in_flight_window, compression);
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
        let server = ChordWsServer::bind(bind_addr, reactor.clone(), WsConfig::chord())
            .await
            .map_err(|err| err.to_string())?;
        println!(
            "{}",
            json!({
                "ready": true,
                "url": server.ws_url(),
                "contract": "demo.room",
                "version": 1,
                "fingerprint": fp,
                "retention": retention,
                "compression": compression,
            })
        );
        drop(std::io::stdout().flush());

        wait_stdin_eof().await;
        let stats = reactor.stats();
        server.shutdown().await;
        Ok(json!({
            "shutdown": true,
            "snapshots_sent": stats.snapshots_sent,
            "deltas_sent": stats.deltas_sent,
            "resnapshots_sent": stats.resnapshots_sent,
            "calls_executed": stats.calls_executed,
            "compressed_parts_sent": stats.compressed_parts_sent,
        }))
    })
}

/// Configuration for [`bench_chord_fanout`].
#[derive(Clone, Copy, Debug)]
pub struct BenchFanoutConfig {
    pub subscribers: usize,
    pub writes: usize,
    pub hz: u64,
    pub payload_bytes: usize,
}

/// Measure commit-to-last-visible delta latency across loopback `/chord` WS subscribers.
pub fn bench_chord_fanout(cfg: BenchFanoutConfig) -> Result<Value, String> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|err| err.to_string())?;
    let bounded = BenchFanoutConfig {
        subscribers: cfg.subscribers.max(1),
        writes: cfg.writes.max(1),
        hz: cfg.hz.max(1),
        payload_bytes: cfg.payload_bytes,
    };
    rt.block_on(run_bench_async(bounded))
}

struct BenchBarriers {
    counts: Arc<Vec<AtomicUsize>>,
    notifies: Arc<Vec<Notify>>,
}

impl BenchBarriers {
    fn new(writes: usize) -> Self {
        Self {
            counts: Arc::new((0..writes).map(|_| AtomicUsize::new(0)).collect()),
            notifies: Arc::new((0..writes).map(|_| Notify::new()).collect()),
        }
    }
}

async fn run_bench_async(cfg: BenchFanoutConfig) -> Result<Value, String> {
    let (reactor, fp) = build_demo_reactor(64, 4, true);
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let server = ChordWsServer::bind(bind_addr, reactor.clone(), WsConfig::chord())
        .await
        .map_err(|err| err.to_string())?;
    let barriers = BenchBarriers::new(cfg.writes);
    let tasks = spawn_bench_subscribers(server.local_addr(), &fp, cfg, &barriers).await?;
    let samples_ms = pace_bench_writes(&reactor, cfg, &barriers).await?;
    let stats = reactor.stats();
    server.shutdown().await;
    for t in tasks {
        drop(t.await);
    }
    Ok(summarize_bench(cfg, &samples_ms, stats))
}

async fn spawn_bench_subscribers(
    addr: SocketAddr,
    fp: &str,
    cfg: BenchFanoutConfig,
    barriers: &BenchBarriers,
) -> Result<Vec<tokio::task::JoinHandle<()>>, String> {
    let mut tasks = Vec::with_capacity(cfg.subscribers);
    for idx in 0..cfg.subscribers {
        let client = connect_bench_subscriber(addr, idx, fp).await?;
        let counts = barriers.counts.clone();
        let notes = barriers.notifies.clone();
        tasks.push(tokio::spawn(async move {
            drive_bench_subscriber(client, cfg.subscribers, cfg.writes, counts, notes).await;
        }));
    }
    Ok(tasks)
}

async fn pace_bench_writes(
    reactor: &ChordReactor,
    cfg: BenchFanoutConfig,
    barriers: &BenchBarriers,
) -> Result<Vec<f64>, String> {
    let period = Duration::from_secs_f64(1.0 / (cfg.hz as f64));
    let filler = "x".repeat(cfg.payload_bytes.saturating_sub(28));
    let mut samples_ms = Vec::with_capacity(cfg.writes);
    let mut next_tick = Instant::now();
    for seq in 1..=cfg.writes {
        if let Some(wait) = next_tick.checked_duration_since(Instant::now()) {
            tokio::time::sleep(wait).await;
        }
        next_tick += period;
        let t0 = Instant::now();
        reactor.set_member_value(
            "demo.room",
            "doc",
            json!({"rev": seq as i64, "body": format!("{seq:06}:{filler}")}),
        );
        wait_all_seen(&barriers.counts[seq - 1], &barriers.notifies[seq - 1], cfg.subscribers).await?;
        samples_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    Ok(samples_ms)
}

fn summarize_bench(cfg: BenchFanoutConfig, samples_ms: &[f64], stats: crate::reactor::ReactorStats) -> Value {
    let mut sorted = samples_ms.to_vec();
    sorted.sort_by(f64::total_cmp);
    json!({
        "subscribers": cfg.subscribers,
        "writes": cfg.writes,
        "hz": cfg.hz,
        "payload_bytes": cfg.payload_bytes,
        "p50_ms": pct(&sorted, 0.50),
        "p95_ms": pct(&sorted, 0.95),
        "p99_ms": pct(&sorted, 0.99),
        "max_ms": sorted.last().copied().unwrap_or(0.0),
        "deltas_sent": stats.deltas_sent,
        "resnapshots_sent": stats.resnapshots_sent,
        "samples_count": samples_ms.len(),
    })
}

async fn connect_bench_subscriber(addr: SocketAddr, idx: usize, fp: &str) -> Result<ChordSyncClient, String> {
    let inc = format!("01950000-0000-7000-8000-{idx:012x}");
    let mut client = ChordSyncClient::connect_ws(addr, &WsConfig::chord(), inc, true, PartLimits::default())
        .await
        .map_err(|err| err.to_string())?;
    client
        .send_hold(
            1,
            "demo.room",
            1,
            fp,
            &json!({}),
            WireAddress {
                kind: "server".into(),
                params: json!({}),
            },
        )
        .await
        .map_err(|err| err.to_string())?;
    match client.next_event().await.map_err(|err| err.to_string())? {
        Some(ClientEvent::Bound { hold: 1, .. }) => Ok(client),
        other => Err(format!("subscriber {idx}: expected initial Bound, got {other:?}")),
    }
}

async fn drive_bench_subscriber(
    mut client: ChordSyncClient,
    subscribers: usize,
    writes: usize,
    counts: Arc<Vec<AtomicUsize>>,
    notifies: Arc<Vec<Notify>>,
) {
    let mut highest_seen = 0usize;
    while let Ok(Some(ev)) = client.next_event().await {
        let rev = match ev {
            ClientEvent::State { members, .. } | ClientEvent::Bound { members, .. } => members
                .get(&0)
                .and_then(|v| v.get("rev"))
                .and_then(Value::as_u64)
                .unwrap_or(0)
                as usize,
            _ => continue,
        };
        let target = rev.min(writes);
        while highest_seen < target {
            highest_seen += 1;
            let idx = highest_seen - 1;
            if counts[idx].fetch_add(1, Ordering::AcqRel) + 1 == subscribers {
                notifies[idx].notify_waiters();
            }
        }
        if highest_seen >= writes {
            break;
        }
    }
}

async fn wait_all_seen(counter: &AtomicUsize, notify: &Notify, subscribers: usize) -> Result<(), String> {
    let deadline = tokio::time::sleep(Duration::from_secs(10));
    tokio::pin!(deadline);
    loop {
        if counter.load(Ordering::Acquire) >= subscribers {
            return Ok(());
        }
        tokio::select! {
            biased;
            () = notify.notified() => {}
            () = &mut deadline => {
                return Err(format!(
                    "timeout waiting for subscribers: {}/{}",
                    counter.load(Ordering::Acquire),
                    subscribers
                ));
            }
        }
    }
}

fn pct(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((sorted.len() as f64) * p).ceil().max(1.0) as usize;
    let idx = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[idx]
}
