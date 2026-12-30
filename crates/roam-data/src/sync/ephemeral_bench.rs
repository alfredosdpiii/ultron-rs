//! Loopback `/chord` WebSocket benchmark for PR-10: 1000 presence updates + 10 MiB binary attachment across 20 links.

use super::{ChordSyncClient, ChordWsServer, ClientEvent};
use crate::attachments::{AllowAllAuthorizer, AttachmentLimits, AttachmentStore, sha256_hex};
use crate::link::WsConfig;
use crate::reactor::{
    ChordReactor, EPHEMERAL_CONTRACT_NAME, EPHEMERAL_DEFAULT_SCOPE, ReactorConfig, register_ephemeral_contract,
};
use crate::view::RetentionPolicy;
use roam_core::wire::{PartLimits, WireAddress};
use serde_json::{Value, json};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static BENCH_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

const METHOD_ATTACHMENT_BEGIN: u64 = 1;
const METHOD_ATTACHMENT_CHUNK: u64 = 2;
const METHOD_ATTACHMENT_FINALIZE: u64 = 4;
const METHOD_ATTACHMENT_READ_RANGE: u64 = 6;
const METHOD_PRESENCE_UPSERT: u64 = 9;

/// Configuration for `roam-durable-cli ephemeral-bench`.
#[derive(Clone, Copy, Debug)]
pub struct BenchEphemeralConfig {
    pub links: usize,
    pub presence_updates: usize,
    pub attachment_bytes: usize,
    pub chunk_bytes: usize,
}

impl Default for BenchEphemeralConfig {
    fn default() -> Self {
        Self {
            links: 20,
            presence_updates: 1_000,
            attachment_bytes: 10 * 1024 * 1024,
            chunk_bytes: 256 * 1024,
        }
    }
}

/// Run the live loopback `/chord` WebSocket ephemeral presence + binary attachment benchmark.
pub fn bench_chord_ephemeral(cfg: BenchEphemeralConfig) -> Result<Value, String> {
    let root = make_bench_dir()?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|err| err.to_string())?;
    let result = rt.block_on(execute_bench(cfg, &root));
    drop(std::fs::remove_dir_all(&root));
    result
}

fn setup_bench_reactor(cfg: BenchEphemeralConfig, root: &Path) -> Result<(ChordReactor, String), String> {
    let chunk_bytes = cfg.chunk_bytes.clamp(1024, 1024 * 1024);
    let max_bytes = (cfg.attachment_bytes as u64).max(1024 * 1024) + 1024 * 1024;
    let store = AttachmentStore::open(
        root,
        AttachmentLimits {
            max_bytes,
            max_chunk_bytes: chunk_bytes,
            max_concurrent_uploads: 16,
        },
        Arc::new(AllowAllAuthorizer),
    )
    .map_err(|err| err.to_string())?;

    let mut rcfg = ReactorConfig::standard();
    rcfg.retention_policy = RetentionPolicy::with_limits(64, 16 * 1024 * 1024);
    rcfg.in_flight_window = 4;
    rcfg.max_queue_frames = 128;
    rcfg.compression = false;

    let reactor = ChordReactor::new(rcfg);
    let (contract, _svc) = register_ephemeral_contract(&reactor, EPHEMERAL_DEFAULT_SCOPE, Some(store));
    Ok((reactor, contract.fingerprint()))
}

async fn execute_bench(cfg: BenchEphemeralConfig, root: &Path) -> Result<Value, String> {
    let (reactor, fp) = setup_bench_reactor(cfg, root)?;
    let server = ChordWsServer::bind(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        reactor.clone(),
        WsConfig::chord(),
    )
    .await
    .map_err(|err| err.to_string())?;

    let mut clients = connect_clients(server.local_addr(), cfg.links.max(2), &fp).await?;
    let mut publisher = clients.remove(0);

    let (samples_ms, mut call_id) = measure_presence_fanout(&mut publisher, &mut clients, cfg.presence_updates).await?;
    let attach = run_attachment_roundtrip(&mut publisher, &mut call_id, cfg).await?;

    for mut c in clients {
        c.close();
    }
    publisher.close();
    server.shutdown().await;

    Ok(summarize_ephemeral_bench(cfg, samples_ms, attach, reactor.stats()))
}

fn summarize_ephemeral_bench(
    cfg: BenchEphemeralConfig,
    mut samples_ms: Vec<f64>,
    attach: AttachmentBenchResult,
    stats: crate::reactor::ReactorStats,
) -> Value {
    samples_ms.sort_by(f64::total_cmp);
    json!({
        "links": cfg.links.max(2),
        "presence_updates": cfg.presence_updates,
        "presence_p50_ms": percentile_ms(&samples_ms, 0.50),
        "presence_p95_ms": percentile_ms(&samples_ms, 0.95),
        "presence_p99_ms": percentile_ms(&samples_ms, 0.99),
        "presence_max_ms": samples_ms.last().copied().unwrap_or(0.0),
        "attachment_bytes": cfg.attachment_bytes,
        "chunk_bytes": cfg.chunk_bytes.clamp(1024, 1024 * 1024),
        "attachment_sha256": attach.sha256,
        "attachment_verified": attach.verified,
        "upload_ms": attach.upload_ms,
        "upload_mib_per_sec": attach.upload_mib_per_sec,
        "download_ms": attach.download_ms,
        "download_mib_per_sec": attach.download_mib_per_sec,
        "deltas_sent": stats.deltas_sent,
        "snapshots_sent": stats.snapshots_sent,
        "presence_updates_applied": stats.presence_updates,
    })
}

async fn connect_clients(addr: SocketAddr, links: usize, fp: &str) -> Result<Vec<ChordSyncClient>, String> {
    let mut clients = Vec::with_capacity(links);
    for idx in 0..links {
        let inc = format!("01950000-0000-7000-8000-{:012x}", idx + 1);
        let mut client = ChordSyncClient::connect_ws(addr, &WsConfig::chord(), inc, false, PartLimits::default())
            .await
            .map_err(|err| format!("connect client {idx}: {err}"))?;
        client
            .send_hold(
                1,
                EPHEMERAL_CONTRACT_NAME,
                1,
                fp,
                &json!([]),
                WireAddress {
                    kind: "local".to_owned(),
                    params: json!({}),
                },
            )
            .await
            .map_err(|err| format!("hold client {idx}: {err}"))?;
        let ev = tokio::time::timeout(Duration::from_secs(5), client.next_event())
            .await
            .map_err(|_| format!("timeout waiting for bound on client {idx}"))?
            .map_err(|err| format!("bound client {idx}: {err}"))?;
        if !matches!(ev, Some(ClientEvent::Bound { hold: 1, .. })) {
            return Err(format!("expected Bound on client {idx}, got {ev:?}"));
        }
        clients.push(client);
    }
    Ok(clients)
}

async fn measure_presence_fanout(
    publisher: &mut ChordSyncClient,
    observers: &mut [ChordSyncClient],
    updates: usize,
) -> Result<(Vec<f64>, u64), String> {
    let mut samples_ms = Vec::with_capacity(updates);
    let mut call_id = 1u64;
    for seq in 1..=updates {
        let target = seq as u64;
        let t0 = Instant::now();
        publisher
            .send_call(
                call_id,
                1,
                METHOD_PRESENCE_UPSERT,
                Some(&json!({
                    "scope": EPHEMERAL_DEFAULT_SCOPE,
                    "cursor_id": "bench-cursor",
                    "ttl_ms": 30_000,
                    "payload": { "seq": target, "x": target % 1024, "y": (target * 7) % 768 },
                })),
            )
            .await
            .map_err(|err| format!("presence_upsert {seq}: {err}"))?;

        wait_call_and_presence(publisher, call_id, target).await?;
        for obs in observers.iter_mut() {
            wait_presence_seq(obs, target).await?;
        }
        samples_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        call_id += 1;
    }
    Ok((samples_ms, call_id))
}

async fn wait_call_and_presence(client: &mut ChordSyncClient, call_id: u64, target_seq: u64) -> Result<(), String> {
    let mut got_result = false;
    let mut got_state = has_cursor_seq(client.replica_value(1, 0), target_seq);
    while !(got_result && got_state) {
        let ev = tokio::time::timeout(Duration::from_secs(5), client.next_event())
            .await
            .map_err(|_| format!("timeout waiting for publisher call {call_id} / seq {target_seq}"))?
            .map_err(|err| err.to_string())?
            .ok_or_else(|| "publisher link closed".to_owned())?;
        match ev {
            ClientEvent::Result { call, .. } if call == call_id => got_result = true,
            ClientEvent::State { members, .. } | ClientEvent::Bound { members, .. } => {
                if has_cursor_seq(members.get(&0), target_seq) {
                    got_state = true;
                }
            }
            ClientEvent::Error { call, error } if call == call_id => {
                return Err(format!("presence_upsert failed: {error:?}"));
            }
            _ => {}
        }
    }
    Ok(())
}

async fn wait_presence_seq(client: &mut ChordSyncClient, target_seq: u64) -> Result<(), String> {
    if has_cursor_seq(client.replica_value(1, 0), target_seq) {
        return Ok(());
    }
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(5), client.next_event())
            .await
            .map_err(|_| format!("timeout waiting for presence seq {target_seq}"))?
            .map_err(|err| err.to_string())?
            .ok_or_else(|| "observer link closed".to_owned())?;
        if let ClientEvent::State { members, .. } | ClientEvent::Bound { members, .. } = ev
            && has_cursor_seq(members.get(&0), target_seq)
        {
            return Ok(());
        }
    }
}

fn has_cursor_seq(val: Option<&Value>, target_seq: u64) -> bool {
    let Some(map) = val.and_then(Value::as_object) else {
        return false;
    };
    map.values()
        .any(|frame| frame.pointer("/payload/seq").and_then(Value::as_u64) == Some(target_seq))
}

struct AttachmentBenchResult {
    sha256: String,
    verified: bool,
    upload_ms: f64,
    upload_mib_per_sec: f64,
    download_ms: f64,
    download_mib_per_sec: f64,
}

async fn run_attachment_roundtrip(
    client: &mut ChordSyncClient,
    call_id: &mut u64,
    cfg: BenchEphemeralConfig,
) -> Result<AttachmentBenchResult, String> {
    let chunk_bytes = cfg.chunk_bytes.clamp(1024, 1024 * 1024);
    let payload: Vec<u8> = (0..cfg.attachment_bytes)
        .map(|idx| ((idx.wrapping_mul(31).wrapping_add(17)) & 0xff) as u8)
        .collect();
    let expected_sha = sha256_hex(&payload);

    let up_t0 = Instant::now();
    let id = upload_attachment_chunks(client, call_id, &payload, &expected_sha, chunk_bytes).await?;
    let upload_ms = up_t0.elapsed().as_secs_f64() * 1000.0;

    let dl_t0 = Instant::now();
    let downloaded = download_attachment_chunks(client, call_id, &id, cfg).await?;
    let download_ms = dl_t0.elapsed().as_secs_f64() * 1000.0;

    let mib = (cfg.attachment_bytes as f64) / (1024.0 * 1024.0);
    Ok(AttachmentBenchResult {
        verified: downloaded == payload && id == expected_sha,
        sha256: expected_sha,
        upload_ms,
        upload_mib_per_sec: mib / (upload_ms.max(0.001) / 1000.0),
        download_ms,
        download_mib_per_sec: mib / (download_ms.max(0.001) / 1000.0),
    })
}

async fn upload_attachment_chunks(
    client: &mut ChordSyncClient,
    call_id: &mut u64,
    payload: &[u8],
    expected_sha: &str,
    chunk_bytes: usize,
) -> Result<String, String> {
    let begin_val = rpc_json(
        client,
        call_id,
        METHOD_ATTACHMENT_BEGIN,
        json!({
            "scope": EPHEMERAL_DEFAULT_SCOPE,
            "content_type": "application/octet-stream",
            "expected_sha256": expected_sha,
            "declared_size": payload.len() as u64,
            "now_ms": 1,
        }),
    )
    .await?;
    let upload_id = begin_val
        .get("upload_id")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing upload_id".to_owned())?
        .to_owned();

    for chunk in payload.chunks(chunk_bytes) {
        let cid = *call_id;
        *call_id += 1;
        client
            .send_call_with_segments(
                cid,
                1,
                METHOD_ATTACHMENT_CHUNK,
                Some(&json!({ "upload_id": upload_id })),
                vec![chunk.to_vec()],
            )
            .await
            .map_err(|err| err.to_string())?;
        let _ = wait_rpc_result(client, cid).await?;
    }

    let fin_val = rpc_json(
        client,
        call_id,
        METHOD_ATTACHMENT_FINALIZE,
        json!({ "upload_id": upload_id }),
    )
    .await?;
    fin_val
        .get("id")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| "missing finalized id".to_owned())
}

async fn download_attachment_chunks(
    client: &mut ChordSyncClient,
    call_id: &mut u64,
    id: &str,
    cfg: BenchEphemeralConfig,
) -> Result<Vec<u8>, String> {
    let step = cfg.chunk_bytes.clamp(1024, 1024 * 1024);
    let mut out = Vec::with_capacity(cfg.attachment_bytes);
    let mut off = 0usize;
    while off < cfg.attachment_bytes {
        let end = (off + step).min(cfg.attachment_bytes);
        let cid = *call_id;
        *call_id += 1;
        let args = json!({
            "scope": EPHEMERAL_DEFAULT_SCOPE,
            "id": id,
            "start": off as u64,
            "end": end as u64,
        });
        client
            .send_call(cid, 1, METHOD_ATTACHMENT_READ_RANGE, Some(&args))
            .await
            .map_err(|err| err.to_string())?;
        for seg in wait_rpc_segments(client, cid).await? {
            out.extend_from_slice(&seg);
        }
        off = end;
    }
    Ok(out)
}

async fn rpc_json(client: &mut ChordSyncClient, call_id: &mut u64, method: u64, args: Value) -> Result<Value, String> {
    let cid = *call_id;
    *call_id += 1;
    client
        .send_call(cid, 1, method, Some(&args))
        .await
        .map_err(|err| err.to_string())?;
    wait_rpc_result(client, cid).await
}

async fn wait_rpc_result(client: &mut ChordSyncClient, call_id: u64) -> Result<Value, String> {
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(10), client.next_event())
            .await
            .map_err(|_| format!("timeout waiting for rpc call {call_id}"))?
            .map_err(|err| err.to_string())?
            .ok_or_else(|| "link closed waiting for rpc".to_owned())?;
        match ev {
            ClientEvent::Result { call, value } if call == call_id => return Ok(value.unwrap_or(Value::Null)),
            ClientEvent::Error { call, error } if call == call_id => {
                return Err(format!("rpc {call_id} failed: {error:?}"));
            }
            _ => {}
        }
    }
}

async fn wait_rpc_segments(client: &mut ChordSyncClient, call_id: u64) -> Result<Vec<Vec<u8>>, String> {
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(10), client.next_event())
            .await
            .map_err(|_| format!("timeout waiting for binary rpc call {call_id}"))?
            .map_err(|err| err.to_string())?
            .ok_or_else(|| "link closed waiting for binary rpc".to_owned())?;
        match ev {
            ClientEvent::ResultSegments { call, segments, .. } if call == call_id => return Ok(segments),
            ClientEvent::Error { call, error } if call == call_id => {
                return Err(format!("binary rpc {call_id} failed: {error:?}"));
            }
            _ => {}
        }
    }
}

fn make_bench_dir() -> Result<PathBuf, String> {
    let base = std::env::var_os("CARGO_TARGET_TMPDIR")
        .or_else(|| std::env::var_os("XDG_RUNTIME_DIR"))
        .map_or_else(
            || std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            PathBuf::from,
        );
    let dir = base.join(format!(
        ".roam-ephemeral-bench-{}-{}",
        std::process::id(),
        BENCH_DIR_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).map_err(|err| err.to_string())?;
    Ok(dir)
}

fn percentile_ms(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64) * p).ceil().max(1.0) as usize - 1;
    sorted[idx.min(sorted.len() - 1)]
}
