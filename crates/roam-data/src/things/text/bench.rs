//! Performance benchmark for PR-13 collaborative text engine: 100 KiB doc, 1,000 concurrent ops, 200 anchors + fold.

use super::{
    AnchorRange, ChangeSet, SqliteTextStore, TextAnchor, TextClient, TextEditArgs, TextEdited, ThingTextOptions,
    ThingTextOwner, mark_of,
};
use serde::Serialize;
use std::fmt::Write as _;
use std::time::Instant;

#[derive(Clone, Debug)]
pub struct TextBenchConfig {
    pub rounds: usize,
    pub ops_per_client_per_round: usize,
    pub anchors: usize,
    pub iterations: usize,
    pub cap_ms: Option<f64>,
}

impl Default for TextBenchConfig {
    fn default() -> Self {
        Self {
            rounds: 50,
            ops_per_client_per_round: 10,
            anchors: 200,
            iterations: 15,
            cap_ms: Some(20.0),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct TextBenchReport {
    pub doc_bytes: usize,
    pub ops: usize,
    pub anchors: usize,
    pub live_resolved: usize,
    pub iterations: usize,
    pub min_ms: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
    pub gate_p95_cap_ms: Option<f64>,
    pub gate_pass: bool,
}

fn to_str_err<E: std::fmt::Display>(err: E) -> String {
    err.to_string()
}

fn percentile(sorted: &[f64], pct: f64) -> f64 {
    let last = sorted.len().saturating_sub(1);
    let idx = ((last as f64) * pct).round() as usize;
    sorted.get(idx.min(last)).copied().unwrap_or(0.0)
}

fn apply_client_insert(client: &mut TextClient, pos_seed: usize, ch: &str) -> Result<(), String> {
    let len = client.text().utf16_len();
    let pos = pos_seed % len.max(1);
    let change =
        ChangeSet::from_single(pos, pos, ch, len).ok_or_else(|| format!("invalid change at {pos} (len={len})"))?;
    client.edit(&change);
    Ok(())
}

fn flush_client_batch(owner: &ThingTextOwner, mark: &str, client: &mut TextClient) -> Result<(), String> {
    let batch = client
        .send()
        .ok_or_else(|| format!("client {mark} produced no outgoing batch"))?;
    let seq = batch.seq;
    let applied = owner
        .edit(
            mark,
            &TextEditArgs {
                lineage: batch.lineage,
                client: batch.client,
                seq,
                mutations: batch.mutations,
            },
        )
        .map_err(to_str_err)?;
    if applied != TextEdited::Applied {
        return Err(format!("owner edit for {mark} seq={seq} returned {applied:?}"));
    }
    client.answered(seq);
    Ok(())
}

struct BenchHarness {
    owner: ThingTextOwner,
    mark_a: String,
    mark_b: String,
    client_a: TextClient,
    client_b: TextClient,
}

impl BenchHarness {
    fn open(initial: &str) -> Result<Self, String> {
        let store = SqliteTextStore::open_in_memory().map_err(to_str_err)?;
        let owner = ThingTextOwner::new(store, "perf-100k", "", ThingTextOptions::default());
        owner.start(initial).map_err(to_str_err)?;
        let mark_a = mark_of("person:perf-a");
        let mark_b = mark_of("person:perf-b");
        let client_a = TextClient::new(&owner.open(&mark_a, None).map_err(to_str_err)?).map_err(to_str_err)?;
        let client_b = TextClient::new(&owner.open(&mark_b, None).map_err(to_str_err)?).map_err(to_str_err)?;
        let mut harness = Self {
            owner,
            mark_a,
            mark_b,
            client_a,
            client_b,
        };
        harness.sync_clients()?;
        Ok(harness)
    }

    fn sync_clients(&mut self) -> Result<(), String> {
        let log = self.owner.log().map_err(to_str_err)?;
        let _ = self.client_a.receive(&log);
        let _ = self.client_b.receive(&log);
        Ok(())
    }

    fn place_anchors(&self, count: usize) -> Result<Vec<TextAnchor>, String> {
        let doc_u16 = self.client_a.text().utf16_len();
        let stride = doc_u16 / (count + 5).max(1);
        (0..count)
            .map(|i| {
                let from = i * stride + 2;
                self.client_a
                    .anchor(from, from + 10)
                    .ok_or_else(|| format!("anchor {i} out of bounds ({from}..{}, len={doc_u16})", from + 10))
            })
            .collect()
    }

    fn run_round(&mut self, round: usize, ops_per_client: usize) -> Result<(), String> {
        for k in 0..ops_per_client {
            let step = round * ops_per_client + k;
            apply_client_insert(&mut self.client_a, step * 97, "a")?;
            apply_client_insert(&mut self.client_b, step * 193, "b")?;
        }
        flush_client_batch(&self.owner, &self.mark_a, &mut self.client_a)?;
        flush_client_batch(&self.owner, &self.mark_b, &mut self.client_b)?;
        self.sync_clients()
    }

    fn run_iteration(initial: &str, cfg: &TextBenchConfig) -> Result<(f64, usize), String> {
        let mut harness = Self::open(initial)?;
        let anchors = harness.place_anchors(cfg.anchors)?;

        let started = Instant::now();
        for round in 0..cfg.rounds {
            harness.run_round(round, cfg.ops_per_client_per_round)?;
        }
        let _ = harness.owner.force_fold().map_err(to_str_err)?;
        harness.sync_clients()?;

        let live_resolved = anchors
            .iter()
            .filter(|anchor| matches!(harness.client_a.range_of(anchor), AnchorRange::Range { .. }))
            .count();
        let elapsed_ms = started.elapsed().as_secs_f64() * 1_000.0;

        if harness.client_a.text().as_string() != harness.client_b.text().as_string() {
            return Err("client text divergence after concurrent ops and fold".to_owned());
        }
        if live_resolved != cfg.anchors {
            return Err(format!(
                "expected {} live anchors resolved, got {live_resolved}",
                cfg.anchors
            ));
        }
        Ok((elapsed_ms, live_resolved))
    }
}

/// Applies + folds concurrent text ops with live anchors on a 100 KiB document; enforces `p95 <= cap_ms` when set.
pub fn run_text_bench(cfg: TextBenchConfig) -> Result<TextBenchReport, String> {
    if cfg.iterations == 0 {
        return Err("iterations must be >= 1".to_owned());
    }
    let mut initial = String::with_capacity(105_000);
    for i in 0..2_000 {
        writeln!(initial, "line-{i:04}: 0123456789abcdefghijklmnopqrstuvwxyz____").map_err(to_str_err)?;
    }

    if cfg.iterations > 1 {
        let _ = BenchHarness::run_iteration(&initial, &cfg)?;
    }

    let mut samples_ms = Vec::with_capacity(cfg.iterations);
    let mut live_resolved = 0usize;
    for _ in 0..cfg.iterations {
        let (elapsed_ms, resolved) = BenchHarness::run_iteration(&initial, &cfg)?;
        samples_ms.push(elapsed_ms);
        live_resolved = resolved;
    }

    samples_ms.sort_by(f64::total_cmp);
    let p95_ms = percentile(&samples_ms, 0.95);
    let gate_pass = cfg.cap_ms.is_none_or(|cap| p95_ms <= cap);
    if !gate_pass {
        let cap = cfg.cap_ms.unwrap_or(0.0);
        return Err(format!("text-bench p95={p95_ms:.3}ms exceeded {cap:.3}ms budget"));
    }

    Ok(TextBenchReport {
        doc_bytes: initial.len(),
        ops: cfg.rounds * cfg.ops_per_client_per_round * 2,
        anchors: cfg.anchors,
        live_resolved,
        iterations: cfg.iterations,
        min_ms: samples_ms.first().copied().unwrap_or(0.0),
        p50_ms: percentile(&samples_ms, 0.50),
        p95_ms,
        p99_ms: percentile(&samples_ms, 0.99),
        max_ms: samples_ms.last().copied().unwrap_or(0.0),
        gate_p95_cap_ms: cfg.cap_ms,
        gate_pass,
    })
}
