use roam_codemode::{
    CodemodeErrorKind, CodemodeExecutionRequest, CodemodeHostBridge, CodemodeLimits, CodemodeToolCallReply,
    CodemodeToolSpec, InMemoryHostBridge, QuickJsWasmEngine,
};
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::watch;

struct XorShift64(u64);

impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

#[tokio::test]
async fn stateful_fuzzer_64_seeds_16k_ops() {
    let engine = QuickJsWasmEngine::new().expect("engine");
    let mut bridge = InMemoryHostBridge::new();
    bridge.register(
        CodemodeToolSpec {
            name: "fuzz__echo".to_owned(),
            namespace: "fuzz".to_owned(),
            description: "Fuzzer echo tool".to_owned(),
            input_schema: None,
            output_schema: None,
        },
        |input| CodemodeToolCallReply::ok(json!({ "arg": input.argument, "id": input.call_id })),
    );
    let bridge: Arc<dyn CodemodeHostBridge> = Arc::new(bridge);

    let total_seeds = 64u64;
    let ops_per_seed = 256u64;
    let mut total_ops = 0u64;
    let mut wasm_runs = 0u64;

    for seed in 1..=total_seeds {
        let mut rng = XorShift64(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut dispatched_ids: HashSet<String> = HashSet::new();

        for step in 0..ops_per_seed {
            total_ops += 1;
            let op = rng.next() % 8;

            if step % 32 == 0 {
                wasm_runs += 1;
                let (source, limits, pre_cancel) = match op {
                    0 => (
                        "return await api('fuzz').echo({ v: 1 });".to_owned(),
                        CodemodeLimits::default(),
                        false,
                    ),
                    1 => (
                        "return await tools.fuzz__echo(null);".to_owned(),
                        CodemodeLimits::default(),
                        false,
                    ),
                    2 => ("function ( {".to_owned(), CodemodeLimits::default(), false),
                    3 => (
                        "let s = 0; for (let i = 0; i < 1e7; i++) s += i; return s;".to_owned(),
                        CodemodeLimits {
                            max_fuel: 1_500_000,
                            ..CodemodeLimits::default()
                        },
                        false,
                    ),
                    4 => (
                        "const a = []; while (true) a.push('z'.repeat(128 * 1024));".to_owned(),
                        CodemodeLimits {
                            max_heap_bytes: 1024 * 1024,
                            max_memory_bytes: 4 * 1024 * 1024,
                            ..CodemodeLimits::default()
                        },
                        false,
                    ),
                    5 => (
                        "return await tools.fuzz__echo({ n: 2 });".to_owned(),
                        CodemodeLimits::default(),
                        true,
                    ),
                    6 => (
                        format!("globalThis.s = {seed}; return typeof globalThis.prevSeed === 'undefined';"),
                        CodemodeLimits::default(),
                        false,
                    ),
                    _ => (
                        "store('k', 9); return load('k');".to_owned(),
                        CodemodeLimits::default(),
                        false,
                    ),
                };

                let (_tx, rx) = watch::channel(pre_cancel);
                let res = engine
                    .execute(
                        CodemodeExecutionRequest {
                            session_id: format!("fuzz-s{seed}"),
                            turn_id: format!("op-{step}"),
                            source,
                            store_snapshot: BTreeMap::new(),
                            limits: limits.clone(),
                        },
                        Arc::clone(&bridge),
                        rx,
                    )
                    .await;

                assert!(res.fuel_consumed <= limits.max_fuel);
                for call in &res.calls {
                    assert!(
                        dispatched_ids.insert(call.call_id.clone()),
                        "duplicate call_id {}",
                        call.call_id
                    );
                }
                if pre_cancel {
                    assert!(!res.ok);
                    assert_eq!(res.calls.len(), 0, "post-cancel tool call must not execute");
                }
                if op == 3 {
                    assert_eq!(
                        res.error.as_ref().map(|e| e.kind),
                        Some(CodemodeErrorKind::FuelExhausted)
                    );
                }
                if op == 4 {
                    assert_eq!(
                        res.error.as_ref().map(|e| e.kind),
                        Some(CodemodeErrorKind::MemoryLimitExceeded)
                    );
                }
            } else {
                let candidate = format!("fuzz__tool_{op}_{}", rng.next() % 100);
                let id = roam_codemode::to_codemode_identifier(&candidate);
                assert!(!id.is_empty());
                let _ = roam_codemode::comparable_name(&candidate);
                let _ = roam_codemode::parse_codemode_source(&format!("return {};", rng.next() % 1000));
            }
        }
    }

    assert_eq!(total_ops, 16_384);
    assert_eq!(wasm_runs, 512);
    eprintln!("codemode_fuzzer: seeds={total_seeds} total_ops={total_ops} wasm_isolates={wasm_runs} PASS");
}

#[tokio::test]
async fn perf_benchmark_cold_boot_plus_100_api_round_trips() {
    let engine = QuickJsWasmEngine::new().expect("engine");
    let mut bridge = InMemoryHostBridge::new();
    bridge.register(
        CodemodeToolSpec {
            name: "bench__ping".to_owned(),
            namespace: "bench".to_owned(),
            description: "Minimal ping tool for round-trip benchmark".to_owned(),
            input_schema: None,
            output_schema: None,
        },
        |input| CodemodeToolCallReply::ok(json!({ "ok": true, "n": input.argument })),
    );
    let bridge: Arc<dyn CodemodeHostBridge> = Arc::new(bridge);

    let script = r#"
        const b = api("bench");
        let last = null;
        for (let i = 0; i < 100; i++) {
            last = await b.ping({ i });
        }
        return last;
    "#;

    for _ in 0..2 {
        let (_tx, rx) = watch::channel(false);
        let res = engine
            .execute(
                CodemodeExecutionRequest {
                    session_id: "bench-warm".to_owned(),
                    turn_id: "w".to_owned(),
                    source: script.to_owned(),
                    store_snapshot: BTreeMap::new(),
                    limits: CodemodeLimits::default(),
                },
                Arc::clone(&bridge),
                rx,
            )
            .await;
        assert!(res.ok, "warmup failed: {:?}", res.error);
        assert_eq!(res.calls.len(), 100);
    }

    let mut samples_ms = Vec::with_capacity(20);
    for run in 0..20 {
        let (_tx, rx) = watch::channel(false);
        let t0 = Instant::now();
        let res = engine
            .execute(
                CodemodeExecutionRequest {
                    session_id: format!("bench-{run}"),
                    turn_id: format!("t-{run}"),
                    source: script.to_owned(),
                    store_snapshot: BTreeMap::new(),
                    limits: CodemodeLimits::default(),
                },
                Arc::clone(&bridge),
                rx,
            )
            .await;
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert!(res.ok, "bench run {run} failed: {:?}", res.error);
        assert_eq!(res.calls.len(), 100);
        samples_ms.push(elapsed_ms);
    }

    samples_ms.sort_by(f64::total_cmp);
    let p50 = samples_ms[samples_ms.len() / 2];
    let p95_idx = ((samples_ms.len() as f64) * 0.95).ceil() as usize - 1;
    let p95 = samples_ms[p95_idx.min(samples_ms.len() - 1)];
    eprintln!("codemode_perf_bench: runs=20 cold_boot_plus_100_api_calls p50={p50:.2}ms p95={p95:.2}ms cap=75.00ms");
    assert!(p95 <= 75.0, "codemode p95 {p95:.2}ms exceeded 75.0ms cap");
}
