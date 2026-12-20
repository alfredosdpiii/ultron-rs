//! `compaction::compact` when the summarizer refuses a request as too long (Rust-only). The
//! summary goes to the lane's current model, and after a model switch that model may count the
//! same history as more tokens than its window holds. The history is then summarized in parts,
//! each part updating the summary of the parts before it.

use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use ai_types::{AssistantMessage, Model};
use compaction::{
    CompactOptions, CompactionPreparation, CompactionSettings, FileOperations, SummaryRequest,
    compact,
};
use ultron_json::{JsonDecode, JsonMap, JsonValue, parse, to_json_string};

/// What the Claude Code CLI answered a 1,073,472-token summary request on a 1,000,000-token model.
const TOO_LONG: &str = concat!(
    "Claude Code CLI error (400): Prompt is too long · the request is ~1073472 tokens ",
    "(limit 1000000) but this conversation is only ~461329 tokens",
);

fn block_on<T>(future: impl Future<Output = T>) -> T {
    let mut future = pin!(future);
    let mut ctx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut ctx) {
            return value;
        }
    }
}

fn test_model() -> Model {
    let raw = parse(
        r#"{
            "id": "sum-1",
            "name": "Summarizer",
            "api": "anthropic-messages",
            "provider": "anthropic",
            "baseUrl": "https://example.invalid",
            "reasoning": false,
            "input": ["text"],
            "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0},
            "contextWindow": 3000,
            "maxTokens": 6000
        }"#,
    )
    .expect("valid model json");
    Model::from_json(&raw).expect("decode model")
}

fn answer(stop: &str, text: &str, error: Option<&str>) -> AssistantMessage {
    let mut block = JsonMap::new();
    block.insert("type".into(), "text".into());
    block.insert("text".into(), text.into());

    let mut cost = JsonMap::new();
    cost.insert("input".into(), 0i64.into());
    cost.insert("output".into(), 0i64.into());
    cost.insert("cacheRead".into(), 0i64.into());
    cost.insert("cacheWrite".into(), 0i64.into());
    cost.insert("total".into(), 0i64.into());

    let mut usage = JsonMap::new();
    usage.insert("input".into(), 10i64.into());
    usage.insert("output".into(), 1i64.into());
    usage.insert("cacheRead".into(), 0i64.into());
    usage.insert("cacheWrite".into(), 0i64.into());
    usage.insert("totalTokens".into(), 11i64.into());
    usage.insert("cost".into(), JsonValue::Object(cost));

    let mut msg = JsonMap::new();
    msg.insert("role".into(), "assistant".into());
    msg.insert("content".into(), JsonValue::Array(vec![JsonValue::Object(block)]));
    msg.insert("api".into(), "anthropic-messages".into());
    msg.insert("provider".into(), "anthropic".into());
    msg.insert("model".into(), "sum-1".into());
    msg.insert("stopReason".into(), stop.into());
    if let Some(err) = error {
        msg.insert("errorMessage".into(), err.into());
    }
    msg.insert("timestamp".into(), 2i64.into());
    msg.insert("usage".into(), JsonValue::Object(usage));

    AssistantMessage::from_json(&JsonValue::Object(msg)).expect("decode assistant message")
}

/// `count` user messages `<name>-<idx>.`, each about 400 characters.
fn messages(name: &str, count: usize) -> Vec<JsonValue> {
    (0..count)
        .map(|idx| {
            let text = format!("{name}-{idx}. {}", "x".repeat(400));
            let mut block = JsonMap::new();
            block.insert("type".into(), "text".into());
            block.insert("text".into(), text.into());

            let mut msg = JsonMap::new();
            msg.insert("role".into(), "user".into());
            msg.insert("content".into(), JsonValue::Array(vec![JsonValue::Object(block)]));
            msg.insert("timestamp".into(), idx.into());
            JsonValue::Object(msg)
        })
        .collect()
}

fn preparation(history: Vec<JsonValue>, prefix: Vec<JsonValue>) -> CompactionPreparation {
    CompactionPreparation {
        first_kept_entry_id: "kept".into(),
        messages_to_summarize: history,
        is_split_turn: !prefix.is_empty(),
        turn_prefix_messages: prefix,
        tokens_before: 0,
        previous_summary: None,
        file_ops: FileOperations::default(),
        settings: CompactionSettings {
            enabled: true,
            reserve_tokens: 1000,
            keep_recent_tokens: 100,
        },
    }
}

/// A summarizer that refuses a request longer than `limit` characters as `refusal`, and answers
/// the n-th request it accepts `SUMMARY n`. `sent` records each request's text and whether it was
/// accepted.
fn summarizer<'a>(
    limit: usize,
    refusal: &'a str,
    sent: &'a mut Vec<(String, bool)>,
) -> impl FnMut(SummaryRequest) -> std::future::Ready<AssistantMessage> + 'a {
    move |request: SummaryRequest| {
        let text = to_json_string(&request.context);
        let accepted = text.len() <= limit;
        sent.push((text, accepted));
        let msg = if accepted {
            let accepted_count = sent.iter().filter(|(_, was_accepted)| *was_accepted).count();
            answer("stop", &format!("SUMMARY {accepted_count}"), None)
        } else {
            answer("error", "", Some(refusal))
        };
        std::future::ready(msg)
    }
}

fn run_compact(
    prep: &CompactionPreparation,
    limit: usize,
    refusal: &str,
) -> (Result<String, String>, Vec<(String, bool)>) {
    let model = test_model();
    let options = CompactOptions {
        model: &model,
        custom_instructions: None,
        thinking_level: None,
        session_id: Some("s"),
        now_ms: 1,
    };
    let mut sent = Vec::new();
    let result = block_on(compact(prep, &options, summarizer(limit, refusal, &mut sent)));
    (result.map(|res| res.summary), sent)
}

/// Each of `count` messages `<name>-<idx>.` is in exactly one accepted request.
fn assert_each_summarized_once(sent: &[(String, bool)], name: &str, count: usize) {
    for idx in 0..count {
        let marker = format!("{name}-{idx}.");
        let holders = sent
            .iter()
            .filter(|(text, accepted)| *accepted && text.contains(&marker))
            .count();
        assert_eq!(holders, 1, "{marker} is in {holders} accepted requests");
    }
}

#[test]
fn splits_oversized_history_in_parts() {
    let prep = preparation(messages("history", 8), Vec::new());
    let (summary, sent) = run_compact(&prep, 4_500, TOO_LONG);
    let accepted: Vec<&String> = sent
        .iter()
        .filter(|(_, was_accepted)| *was_accepted)
        .map(|(text, _)| text)
        .collect();

    assert!(!sent[0].1, "the whole history is refused first");
    assert!(accepted.len() >= 2, "{} accepted requests", accepted.len());
    assert_each_summarized_once(&sent, "history", 8);
    assert!(
        !accepted[0].contains("<previous-summary>"),
        "the first part starts the summary"
    );
    for (part_idx, text) in accepted.iter().enumerate().skip(1) {
        assert!(
            text.contains(&format!(
                "<previous-summary>\\nSUMMARY {part_idx}\\n</previous-summary>"
            )),
            "part {} updates the summary of the parts before it",
            part_idx + 1
        );
    }
    assert_eq!(summary, Ok(format!("SUMMARY {}", accepted.len())));
}

#[test]
fn splits_oversized_turn_prefix_in_parts() {
    let prep = preparation(messages("history", 2), messages("prefix", 8));
    let (summary, sent) = run_compact(&prep, 4_500, TOO_LONG);
    let accepted = sent.iter().filter(|(_, was_accepted)| *was_accepted).count();

    assert_each_summarized_once(&sent, "history", 2);
    assert_each_summarized_once(&sent, "prefix", 8);
    assert_eq!(
        summary,
        Ok(format!("SUMMARY {accepted}")),
        "the last part's answer holds the whole summary"
    );
}

#[test]
fn fails_on_single_long_or_other_error() {
    let prep = preparation(messages("history", 1), Vec::new());
    let (summary, sent) = run_compact(&prep, 100, TOO_LONG);
    assert_eq!(summary, Err(format!("Summarization failed: {TOO_LONG}")));
    assert_eq!(sent.len(), 1, "one message cannot be split");

    let prep = preparation(messages("history", 8), Vec::new());
    let (summary, sent) = run_compact(&prep, 100, "Overloaded");
    assert_eq!(summary, Err("Summarization failed: Overloaded".into()));
    assert_eq!(
        sent.len(),
        1,
        "an error that is not about length is not answered by splitting"
    );
}
