//! Seeded property tests for compaction cut-point selection, tool-call/result pairing safety,
//! oversized trailing tool results, and branch entry preparation.

use compaction::{
    CompactionSettings, calculate_context_tokens, estimate_tokens, find_cut_point, prepare_branch_entries,
    prepare_compaction, should_compact,
};
use serde_json::{Value, json};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() as usize) % bound
    }
}

fn msg_entry(idx: usize, parent: Option<&str>, message: Value) -> Value {
    json!({
        "type": "message",
        "id": format!("e{idx}"),
        "parentId": parent,
        "timestamp": "2026-12-01T00:00:00Z",
        "message": message
    })
}

fn gen_conversation(rng: &mut Rng, turns: usize) -> Vec<Value> {
    let mut entries = Vec::new();
    let mut idx = 0usize;
    let mut prev: Option<String> = None;

    for t in 0..turns {
        let user_len = 20 + rng.below(400);
        let u = json!({"role": "user", "content": "u".repeat(user_len), "timestamp": t as i64});
        entries.push(msg_entry(idx, prev.as_deref(), u));
        prev = Some(format!("e{idx}"));
        idx += 1;

        let tool_pairs = rng.below(3);
        for p in 0..tool_pairs {
            let call_id = format!("tc-{t}-{p}");
            let a = json!({
                "role": "assistant",
                "content": [{"type": "toolCall", "id": call_id, "name": "read", "arguments": {"path": "a.rs"}}],
                "api": "anthropic-messages",
                "provider": "anthropic",
                "model": "claude-sonnet-4-5",
                "usage": {"input": 500 + rng.below(5000), "output": 100, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 600},
                "stopReason": "toolUse",
                "timestamp": (t * 10 + p) as i64
            });
            entries.push(msg_entry(idx, prev.as_deref(), a));
            prev = Some(format!("e{idx}"));
            idx += 1;

            let result_len = if rng.below(6) == 0 {
                4000 + rng.below(12000)
            } else {
                40 + rng.below(500)
            };
            let tr = json!({
                "role": "toolResult",
                "toolCallId": call_id,
                "toolName": "read",
                "content": [{"type": "text", "text": "r".repeat(result_len)}],
                "isError": false,
                "timestamp": (t * 10 + p + 1) as i64
            });
            entries.push(msg_entry(idx, prev.as_deref(), tr));
            prev = Some(format!("e{idx}"));
            idx += 1;
        }

        let reply_len = 30 + rng.below(600);
        let a = json!({
            "role": "assistant",
            "content": [{"type": "text", "text": "a".repeat(reply_len)}],
            "api": "anthropic-messages",
            "provider": "anthropic",
            "model": "claude-sonnet-4-5",
            "usage": {"input": 1000 + rng.below(8000), "output": 200, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 1200},
            "stopReason": "stop",
            "timestamp": (t * 10 + 9) as i64
        });
        entries.push(msg_entry(idx, prev.as_deref(), a));
        prev = Some(format!("e{idx}"));
        idx += 1;
    }
    entries
}

#[test]
fn pbt_compaction_cut_points_and_branch_summary() {
    for seed in 0..160_u64 {
        let mut rng = Rng::new(seed);
        let turns = 1 + rng.below(10);
        let entries = gen_conversation(&mut rng, turns);
        let keep_recent = 50 + (rng.below(4000) as u64);

        let cut = find_cut_point(&entries, 0, entries.len(), keep_recent);
        assert!(
            cut.first_kept_entry_index <= entries.len(),
            "seed {seed}: cut index out of range"
        );
        if cut.first_kept_entry_index < entries.len() {
            let role = entries[cut.first_kept_entry_index]
                .get("message")
                .and_then(|m| m.get("role"))
                .and_then(Value::as_str);
            assert_ne!(
                role,
                Some("toolResult"),
                "seed {seed}: cut point landed directly on a toolResult, splitting tool_call/tool_result"
            );
        }
        if cut.is_split_turn {
            let ts = cut.turn_start_index.expect("split turn must name turn_start_index");
            assert!(
                ts < cut.first_kept_entry_index,
                "seed {seed}: turn_start_index ({ts}) >= first_kept ({})",
                cut.first_kept_entry_index
            );
        }

        let settings = CompactionSettings {
            enabled: true,
            reserve_tokens: 500 + (rng.below(2000) as u64),
            keep_recent_tokens: keep_recent,
        };
        if let Some(prep) = prepare_compaction(&entries, settings) {
            assert!(
                entries
                    .iter()
                    .any(|e| e.get("id").and_then(Value::as_str) == Some(prep.first_kept_entry_id.as_str())),
                "seed {seed}: prepared first_kept_entry_id missing from entries"
            );
            assert!(
                !prep.messages_to_summarize.is_empty() || !prep.turn_prefix_messages.is_empty(),
                "seed {seed}: prepare_compaction returned nothing to summarize"
            );
        }

        // Token estimation monotonicity on text length & should_compact threshold.
        let small = json!({"role": "user", "content": "a".repeat(20)});
        let large = json!({"role": "user", "content": "a".repeat(2000)});
        assert!(estimate_tokens(&large) >= estimate_tokens(&small));
        assert!(
            calculate_context_tokens(&json!({"input": 100, "output": 50, "cacheRead": 25, "cacheWrite": 10})) == 185
        );
        assert!(!should_compact(
            100,
            10_000,
            &CompactionSettings {
                enabled: false,
                ..settings
            }
        ));

        let budget = 100 + (rng.below(3000) as i64);
        let branch_prep = prepare_branch_entries(&entries, budget);
        assert!(branch_prep.total_tokens <= (budget as u64) + 50_000);
    }
}
