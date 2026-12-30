use roam_core::ports::session_storage::{SessionStoragePort, StoragePortError};
use roam_server::things_admin::ShareRole;
use roam_server::turn::{
    FnToolHandler, ProviderChunk, QueuedInputKind, ScriptedProvider, SessionAccessContext, StartTurnInput,
    ToolCallRequest, ToolDefinition, ToolDispatcher, TurnDeadline, TurnDriver, TurnPart, TurnUsage,
};
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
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

    fn range(&mut self, max: u64) -> u64 {
        self.next() % max
    }
}

#[tokio::test]
async fn turn_driver_stateful_fuzzer_64_seeds_16k_ops() {
    const SEEDS: u64 = 64;
    const OPS_PER_SEED: usize = 260; // 64 * 260 = 16,640 >= 16,000 ops
    let mut total_ops = 0usize;

    for seed in 1..=SEEDS {
        let mut rng = XorShift64(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xA5A5_5A5A);
        let driver = TurnDriver::open_in_memory(format!("fuzz-sess-{seed}"), ".").expect("driver");

        let effect_counts: Arc<std::sync::Mutex<HashMap<String, u64>>> =
            Arc::new(std::sync::Mutex::new(HashMap::new()));
        let counts_ref = Arc::clone(&effect_counts);

        driver
            .tools()
            .register(
                ToolDefinition {
                    name: "fuzz__effect".to_owned(),
                    namespace: "thingTools".to_owned(),
                    description: "fuzzed external effect".to_owned(),
                    input_schema: json!({
                        "type": "object",
                        "required": ["val"],
                        "properties": { "val": { "type": "integer" } },
                        "additionalProperties": false
                    }),
                    required_role: ShareRole::Editor,
                    has_external_side_effect: true,
                    default_timeout_ms: 500,
                },
                Arc::new(FnToolHandler::new(move |req, _cancel| {
                    let counts = Arc::clone(&counts_ref);
                    Box::pin(async move {
                        if let Ok(mut map) = counts.lock() {
                            *map.entry(req.call_id.clone()).or_insert(0) += 1;
                        }
                        Ok(json!({ "ok": true, "callId": req.call_id }))
                    })
                })),
            )
            .expect("register fuzz tool");

        let mut call_seq = 0u64;
        let mut known_calls: Vec<String> = Vec::new();
        let mut stale_handles = Vec::new();
        let op_counter = AtomicU64::new(0);

        for _ in 0..OPS_PER_SEED {
            total_ops += 1;
            let op_idx = op_counter.fetch_add(1, Ordering::Relaxed);
            match rng.range(8) {
                0 | 1 => {
                    // Stream a turn with a mix of text, tool call, usage, and stop.
                    call_seq += 1;
                    let cid = format!("s{seed}-c{call_seq}");
                    known_calls.push(cid.clone());
                    let valid_args = rng.range(4) != 0;
                    let args = if valid_args {
                        json!({ "val": op_idx })
                    } else {
                        json!({ "bad": "schema" })
                    };
                    let provider = ScriptedProvider::new(
                        "fuzz://provider",
                        vec![
                            ProviderChunk::TextDelta {
                                text: format!("t{op_idx}"),
                            },
                            ProviderChunk::ToolCall {
                                call_id: cid,
                                tool_name: "fuzz__effect".to_owned(),
                                arguments: args,
                            },
                            ProviderChunk::Usage {
                                usage: TurnUsage {
                                    input_tokens: 5,
                                    output_tokens: 3,
                                    cache_read_tokens: 0,
                                    cache_write_tokens: 0,
                                },
                            },
                            ProviderChunk::Stop {
                                reason: "end_turn".to_owned(),
                            },
                        ],
                    );
                    let mut access = SessionAccessContext::default();
                    if rng.range(5) == 0 {
                        access.role = ShareRole::Viewer; // Triggers live reauth denial
                    }
                    let _ = driver
                        .run_turn(
                            &provider,
                            StartTurnInput {
                                model: "fuzz-model".to_owned(),
                                prompt: format!("p{op_idx}"),
                                deadline: TurnDeadline::default(),
                                access,
                                image: None,
                            },
                        )
                        .await;
                }
                2 => {
                    // Re-dispatch an already-known `call_id` (must deduplicate with zero duplicate effects).
                    if !known_calls.is_empty() {
                        let pick = usize::try_from(rng.range(known_calls.len() as u64)).unwrap_or(0);
                        let cid = known_calls[pick].clone();
                        let (_tx, cancel_rx) = watch::channel(false);
                        let _ = driver
                            .tools()
                            .dispatch(
                                &driver.storage(),
                                ToolCallRequest {
                                    call_id: cid,
                                    turn_id: "replay".to_owned(),
                                    session_id: format!("fuzz-sess-{seed}"),
                                    tool_name: "fuzz__effect".to_owned(),
                                    arguments: json!({ "val": 1 }),
                                    caller_access: SessionAccessContext::default(),
                                    deadline_ms: None,
                                },
                                cancel_rx,
                            )
                            .await;
                    }
                }
                3 => {
                    // Enqueue steering or follow-up input.
                    let kind = if rng.range(2) == 0 {
                        QueuedInputKind::Steering
                    } else {
                        QueuedInputKind::FollowUp
                    };
                    let _ = driver.enqueue_input(kind, format!("q{op_idx}"));
                }
                4 => {
                    // Compact boundary.
                    let _ = driver.compact(format!("compact-{op_idx}"));
                }
                5 => {
                    // Worker restart + epoch rotation; save old handle to verify `InvEpochFencedAppend`.
                    let old = driver.storage();
                    let _ = driver.reopen_worker().expect("reopen_worker");
                    stale_handles.push(old);
                }
                6 => {
                    // Attempt stale epoch write on a superseded handle -> MUST fail with `Closed`.
                    if let Some(old) = stale_handles.last() {
                        let res = old.append_message("main", json!({ "role": "user", "content": "stale" }));
                        assert_eq!(
                            res,
                            Err(StoragePortError::Closed),
                            "seed={seed}: stale epoch append succeeded!"
                        );
                    }
                }
                _ => {
                    // Cancel active turn (no-op when idle, safe always).
                    let _ = driver.cancel_active_turn("fuzz cancel");
                }
            }

            // Assert `InvNoDuplicateExternalEffect` after every op.
            if let Ok(map) = effect_counts.lock() {
                for (cid, &cnt) in map.iter() {
                    assert!(
                        cnt <= 1,
                        "seed={seed}: InvNoDuplicateExternalEffect violated for {cid}: count={cnt}"
                    );
                }
            }
        }

        // Assert `InvOneTerminalResultPerCall` across the full replayed snapshot.
        let snap = driver.snapshot();
        let mut terminal_counts: HashMap<String, usize> = HashMap::new();
        for part in &snap.parts {
            if let TurnPart::ToolResult { call_id, outcome, .. } = part {
                let _ = outcome.status_label();
                *terminal_counts.entry(call_id.clone()).or_insert(0) += 1;
            }
        }
        for (cid, count) in terminal_counts {
            assert_eq!(
                count, 1,
                "seed={seed}: InvOneTerminalResultPerCall violated for {cid}: count={count}"
            );
        }
    }

    assert!(total_ops >= 16_000, "expected >= 16,000 fuzz ops, ran {total_ops}");
    println!("[fuzz] turn_driver_stateful_fuzzer passed: {SEEDS} seeds, {total_ops} ops, 0 invariant violations");
}
