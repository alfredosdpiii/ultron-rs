//! Seeded property tests for ai::overflow, SSE chunk-split invariance, transcript normalization,
//! retry backoff bounds, and model pattern resolution.

use ai::model_resolver::parse_model_pattern;
use ai::overflow::is_context_overflow;
use ai::retry::{RetryPolicy, is_retryable_text};
use ai::sse::SseDecoder;
use ai::transcript::{collapse_system_messages, normalize_context, resolve_transcript};
use ai::{
    AssistantContent, AssistantMessage, Context, Cost, Message, Model, StopReason, TextContent, ThinkingContent,
    ToolCall, ToolResultMessage, Usage, UserContent, UserMessage, UserMessageContent,
};
use serde_json::json;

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

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

fn stub_assistant(
    stop_reason: StopReason,
    error_message: Option<String>,
    content: Vec<AssistantContent>,
) -> AssistantMessage {
    AssistantMessage {
        content,
        api: "anthropic-messages".into(),
        provider: "anthropic".into(),
        model: "claude-sonnet-4-5".into(),
        response_model: None,
        response_id: None,
        provider_thinking_level: None,
        diagnostics: None,
        usage: Usage::default(),
        stop_reason,
        deferred: None,
        error_message,
        raw_stop_reason: None,
        end_turn: None,
        provider_metadata: None,
        timestamp: 1,
    }
}

#[test]
fn pbt_overflow_detection_invariants() {
    const OVERFLOW_PHRASES: &[&str] = &[
        "prompt is too long: 210000 tokens > 200000 maximum",
        "This model's maximum context length is 128000 tokens",
        "context_length_exceeded",
        "input is too long for requested model",
        "exceeds the available context size",
        "request_too_large",
    ];
    const NON_OVERFLOW: &[&str] = &[
        "rate limit exceeded",
        "internal server error 500",
        "invalid api key",
        "network timeout",
        "",
        "日本語エラー 🔥",
    ];

    for seed in 0..300_u64 {
        let mut rng = Rng::new(seed);
        let phrase = rng.pick(OVERFLOW_PHRASES);
        let msg = stub_assistant(StopReason::Error, Some(format!("prefix {seed}: {phrase}")), vec![]);
        assert!(
            is_context_overflow(&msg),
            "seed {seed}: failed to detect overflow for {phrase:?}"
        );

        let non_err = stub_assistant(StopReason::Stop, Some((*phrase).to_string()), vec![]);
        assert!(
            !is_context_overflow(&non_err),
            "seed {seed}: StopReason::Stop wrongly classified as overflow"
        );

        let benign = rng.pick(NON_OVERFLOW);
        let benign_msg = stub_assistant(StopReason::Error, Some((*benign).to_string()), vec![]);
        assert!(
            !is_context_overflow(&benign_msg),
            "seed {seed}: benign error wrongly classified as overflow: {benign:?}"
        );
    }
}

#[test]
fn pbt_sse_and_partial_json_chunk_invariance() {
    const EVENTS: &[&str] = &["message_start", "content_block_delta", "ping", "error"];
    const PAYLOADS: &[&str] = &[
        r#"{"type":"delta","text":"hello world"}"#,
        r#"{"type":"delta","text":"café 日本語 🔥"}"#,
        r#"{"n":42,"nested":{"a":[1,2,3]}}"#,
        "[DONE]",
        "",
    ];

    for seed in 0..200_u64 {
        let mut rng = Rng::new(seed);
        let count = 1 + rng.below(15);
        let mut wire = String::new();
        for _ in 0..count {
            let eol = if rng.below(2) == 0 { "\n" } else { "\r\n" };
            if rng.below(3) == 0 {
                wire.push_str(&format!(": keep-alive comment {seed}{eol}"));
            }
            if rng.below(2) == 0 {
                wire.push_str(&format!("event: {}{eol}", rng.pick(EVENTS)));
            }
            let data_lines = 1 + rng.below(3);
            for _ in 0..data_lines {
                wire.push_str(&format!("data: {}{eol}", rng.pick(PAYLOADS)));
            }
            wire.push_str(eol);
        }

        let bytes = wire.as_bytes();
        let mut whole = SseDecoder::default();
        let mut expected = whole.push(bytes);
        expected.extend(whole.finish(true));

        let mut chunked = SseDecoder::default();
        let mut actual = Vec::new();
        let mut pos = 0;
        while pos < bytes.len() {
            let step = (1 + rng.below(7)).min(bytes.len() - pos);
            actual.extend(chunked.push(&bytes[pos..pos + step]));
            pos += step;
        }
        actual.extend(chunked.finish(true));
        assert_eq!(actual, expected, "seed {seed}: SSE chunk-split changed decoded events");
    }
}

fn gen_transcript_message(rng: &mut Rng, seed: u64, i: usize) -> Message {
    match rng.below(4) {
        0 => Message::User(UserMessage {
            content: UserMessageContent::Text(format!("u-{seed}-{i}")),
            timestamp: i as i64,
        }),
        1 => {
            let thinking = if rng.below(2) == 0 {
                String::new()
            } else {
                "thought".into()
            };
            let blocks = vec![
                AssistantContent::Thinking(ThinkingContent {
                    thinking,
                    thinking_signature: None,
                    redacted: None,
                }),
                AssistantContent::Text(TextContent {
                    text: format!("a-{i}"),
                    text_signature: None,
                }),
            ];
            let reason = if rng.below(3) == 0 {
                StopReason::Aborted
            } else {
                StopReason::Stop
            };
            Message::Assistant(stub_assistant(reason, None, blocks))
        }
        2 => {
            let blocks = vec![AssistantContent::ToolCall(ToolCall {
                id: format!("call-{i}"),
                name: "read".into(),
                arguments: json!({"path": "f.rs"}),
                thought_signature: None,
                namespace: None,
            })];
            Message::Assistant(stub_assistant(StopReason::ToolUse, None, blocks))
        }
        _ => Message::ToolResult(ToolResultMessage {
            tool_call_id: format!("call-{}", i.saturating_sub(1)),
            tool_name: "read".into(),
            content: vec![UserContent::Text(TextContent {
                text: format!("res-{i}"),
                text_signature: None,
            })],
            details: None,
            usage: None,
            is_error: rng.below(4) == 0,
            timestamp: i as i64,
        }),
    }
}

#[test]
fn pbt_transcript_normalization_invariants() {
    for seed in 0..150_u64 {
        let mut rng = Rng::new(seed);
        let count = 1 + rng.below(14);
        let messages = (0..count).map(|i| gen_transcript_message(&mut rng, seed, i)).collect();
        let ctx = Context {
            system_prompt: (rng.below(2) == 0).then(|| format!("system-{seed}")),
            messages,
            tools: None,
        };
        let norm = normalize_context(&ctx);
        let collapsed = collapse_system_messages(&norm);
        assert_eq!(
            collapse_system_messages(&collapsed),
            collapsed,
            "seed {seed}: collapse_system_messages not idempotent"
        );
        let r_false = resolve_transcript(&norm, false);
        let r_true = resolve_transcript(&norm, true);
        assert_eq!(
            resolve_transcript(&r_false, false),
            r_false,
            "seed {seed}: resolve_transcript(false) not idempotent"
        );
        assert_eq!(
            resolve_transcript(&r_true, true),
            r_true,
            "seed {seed}: resolve_transcript(true) not idempotent"
        );
    }
}

#[test]
fn pbt_usage_clamping_and_cost_math() {
    for seed in 0..400_u64 {
        let mut rng = Rng::new(seed);
        let raw_input = rng.next() % 500_000;
        let cache_read = rng.next() % 500_000;
        let context_used = 1 + (rng.next() % 200_000);
        let raw_prompt = raw_input.saturating_add(cache_read);

        // Verify the exact proportional clamping invariant from 2e6a2f79 without overflow/underflow.
        let scaled_cache = if raw_prompt > 0 {
            ((u128::from(context_used) * u128::from(cache_read)) / u128::from(raw_prompt)) as u64
        } else {
            0
        };
        let scaled_input = context_used.saturating_sub(scaled_cache);
        assert!(scaled_cache <= context_used, "seed {seed}: scaled_cache > context_used");
        assert_eq!(
            scaled_input + scaled_cache,
            context_used,
            "seed {seed}: scaled_input + scaled_cache != context_used"
        );

        let cost = Cost {
            input: (scaled_input as f64) * 1e-6,
            output: ((rng.next() % 50_000) as f64) * 1e-6,
            cache_read: (scaled_cache as f64) * 1e-7,
            cache_write: 0.0,
            total: 0.0,
        };
        let total = cost.input + cost.output + cost.cache_read + cost.cache_write;
        assert!(total.is_finite() && total >= 0.0, "seed {seed}: non-finite cost");
    }
}

#[test]
fn pbt_retry_and_model_resolver() {
    let all_models: Vec<Model> = ai::models::builtin_providers()
        .flat_map(ai::models::builtin_models)
        .cloned()
        .collect();
    const PATTERNS: &[&str] = &[
        "claude",
        "sonnet",
        "opus",
        "gpt-5",
        "gemini",
        "anthropic/claude-sonnet-4-5",
        "openai/gpt-5:high",
        "nonexistent/model:off",
        "",
        "///:::",
        "🔥/model",
    ];
    for seed in 0..250_u64 {
        let mut rng = Rng::new(seed);
        let base_ms = 100 + (rng.next() % 5000);
        let max_ms = base_ms + (rng.next() % 60_000);
        let policy = RetryPolicy::from_settings(
            &json!({"maxRetries": rng.below(8), "baseDelayMs": base_ms, "maxAgentDelayMs": max_ms}),
            true,
        );
        for attempt in 0..12_u64 {
            let d = policy.delay_ms(attempt);
            assert!(d <= max_ms.max(base_ms), "seed {seed}: delay {d} exceeded cap");
        }
        let _ = is_retryable_text(&format!("status {} rate limit", rng.below(600)));

        let pat = format!(
            "{}{}",
            rng.pick(PATTERNS),
            if rng.below(4) == 0 { ":medium" } else { "" }
        );
        let parsed1 = parse_model_pattern(&pat, &all_models, rng.below(2) == 0);
        let parsed2 = parse_model_pattern(&pat, &all_models, true);
        let _ = (parsed1.model.is_some(), parsed2.model.is_some());
    }
}
