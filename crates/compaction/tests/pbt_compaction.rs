//! Seeded property tests for compaction cut-point selection, tool-call/result pairing safety,
//! oversized trailing tool results, and branch entry preparation.

use compaction::{
    CompactionSettings, calculate_context_tokens, estimate_tokens, find_cut_point,
    prepare_branch_entries, prepare_compaction, should_compact,
};
use ultron_json::{JsonMap, JsonValue};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^ (mixed >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() as usize) % bound
    }
}

fn msg_entry(idx: usize, parent: Option<&str>, message: JsonValue) -> JsonValue {
    let mut entry = JsonMap::new();
    entry.insert("type".into(), "message".into());
    entry.insert("id".into(), format!("e{idx}").into());
    entry.insert(
        "parentId".into(),
        parent.map_or(JsonValue::Null, JsonValue::from),
    );
    entry.insert("timestamp".into(), "2026-12-01T00:00:00Z".into());
    entry.insert("message".into(), message);
    JsonValue::Object(entry)
}

fn usage_obj(input: usize, output: i64, total: i64) -> JsonValue {
    let mut usage = JsonMap::new();
    usage.insert("input".into(), input.into());
    usage.insert("output".into(), output.into());
    usage.insert("cacheRead".into(), 0i64.into());
    usage.insert("cacheWrite".into(), 0i64.into());
    usage.insert("totalTokens".into(), total.into());
    JsonValue::Object(usage)
}

fn assistant_message(
    content: JsonValue,
    usage: JsonValue,
    stop_reason: &str,
    timestamp: i64,
) -> JsonValue {
    let mut msg = JsonMap::new();
    msg.insert("role".into(), "assistant".into());
    msg.insert("content".into(), content);
    msg.insert("api".into(), "anthropic-messages".into());
    msg.insert("provider".into(), "anthropic".into());
    msg.insert("model".into(), "claude-sonnet-4-5".into());
    msg.insert("usage".into(), usage);
    msg.insert("stopReason".into(), stop_reason.into());
    msg.insert("timestamp".into(), timestamp.into());
    JsonValue::Object(msg)
}

fn tool_call_block(call_id: &str) -> JsonValue {
    let mut args = JsonMap::new();
    args.insert("path".into(), "a.rs".into());

    let mut block = JsonMap::new();
    block.insert("type".into(), "toolCall".into());
    block.insert("id".into(), call_id.into());
    block.insert("name".into(), "read".into());
    block.insert("arguments".into(), JsonValue::Object(args));
    JsonValue::Object(block)
}

fn text_block(text: String) -> JsonValue {
    let mut block = JsonMap::new();
    block.insert("type".into(), "text".into());
    block.insert("text".into(), text.into());
    JsonValue::Object(block)
}

fn gen_conversation(rng: &mut Rng, turns: usize) -> Vec<JsonValue> {
    let mut entries = Vec::new();
    let mut idx = 0usize;
    let mut prev: Option<String> = None;

    for turn in 0..turns {
        let user_len = 20 + rng.below(400);
        let mut user_msg = JsonMap::new();
        user_msg.insert("role".into(), "user".into());
        user_msg.insert("content".into(), "u".repeat(user_len).into());
        user_msg.insert("timestamp".into(), (turn as i64).into());
        entries.push(msg_entry(idx, prev.as_deref(), JsonValue::Object(user_msg)));
        prev = Some(format!("e{idx}"));
        idx += 1;

        let tool_pairs = rng.below(3);
        for pair in 0..tool_pairs {
            let call_id = format!("tc-{turn}-{pair}");
            let call_msg = assistant_message(
                JsonValue::Array(vec![tool_call_block(&call_id)]),
                usage_obj(500 + rng.below(5000), 100, 600),
                "toolUse",
                (turn * 10 + pair) as i64,
            );
            entries.push(msg_entry(idx, prev.as_deref(), call_msg));
            prev = Some(format!("e{idx}"));
            idx += 1;

            let result_len = if rng.below(6) == 0 {
                4000 + rng.below(12000)
            } else {
                40 + rng.below(500)
            };
            let mut tool_res = JsonMap::new();
            tool_res.insert("role".into(), "toolResult".into());
            tool_res.insert("toolCallId".into(), call_id.into());
            tool_res.insert("toolName".into(), "read".into());
            tool_res.insert(
                "content".into(),
                JsonValue::Array(vec![text_block("r".repeat(result_len))]),
            );
            tool_res.insert("isError".into(), false.into());
            tool_res.insert("timestamp".into(), ((turn * 10 + pair + 1) as i64).into());
            entries.push(msg_entry(idx, prev.as_deref(), JsonValue::Object(tool_res)));
            prev = Some(format!("e{idx}"));
            idx += 1;
        }

        let reply_len = 30 + rng.below(600);
        let reply_msg = assistant_message(
            JsonValue::Array(vec![text_block("a".repeat(reply_len))]),
            usage_obj(1000 + rng.below(8000), 200, 1200),
            "stop",
            (turn * 10 + 9) as i64,
        );
        entries.push(msg_entry(idx, prev.as_deref(), reply_msg));
        prev = Some(format!("e{idx}"));
        idx += 1;
    }

    entries
}

fn user_content_msg(len: usize) -> JsonValue {
    let mut msg = JsonMap::new();
    msg.insert("role".into(), "user".into());
    msg.insert("content".into(), "a".repeat(len).into());
    JsonValue::Object(msg)
}

#[test]
fn cut_points_and_branch_pbt() {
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
                .and_then(|msg| msg.get("role"))
                .and_then(JsonValue::as_str);
            assert_ne!(
                role,
                Some("toolResult"),
                "seed {seed}: cut point landed directly on a toolResult, splitting tool_call/tool_result"
            );
        }
        if cut.is_split_turn {
            let turn_start = cut
                .turn_start_index
                .expect("split turn must name turn_start_index");
            assert!(
                turn_start < cut.first_kept_entry_index,
                "seed {seed}: turn_start_index ({turn_start}) >= first_kept ({})",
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
                entries.iter().any(|entry| {
                    entry.get("id").and_then(JsonValue::as_str)
                        == Some(prep.first_kept_entry_id.as_str())
                }),
                "seed {seed}: prepared first_kept_entry_id missing from entries"
            );
            assert!(
                !prep.messages_to_summarize.is_empty() || !prep.turn_prefix_messages.is_empty(),
                "seed {seed}: prepare_compaction returned nothing to summarize"
            );
        }

        let small = user_content_msg(20);
        let large = user_content_msg(2000);
        assert!(estimate_tokens(&large) >= estimate_tokens(&small));

        let mut sample_usage = JsonMap::new();
        sample_usage.insert("input".into(), 100i64.into());
        sample_usage.insert("output".into(), 50i64.into());
        sample_usage.insert("cacheRead".into(), 25i64.into());
        sample_usage.insert("cacheWrite".into(), 10i64.into());
        assert_eq!(calculate_context_tokens(&JsonValue::Object(sample_usage)), 185);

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
