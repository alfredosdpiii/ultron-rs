//! `compaction::convert_for_summary` omits recalled long-term memory and active refinements
//! so they are never summarized back into session history.

use compaction::{convert_for_summary, serialize_conversation};
use protocol::custom_types::{RECALLED_MEMORY, REFINEMENTS};
use session_journal::context::convert_to_llm;
use ultron_json::{JsonMap, JsonValue};

fn custom_message(custom_type: &str, content: &str, display: Option<bool>, timestamp: i64) -> JsonValue {
    let mut map = JsonMap::new();
    map.insert("role".into(), "custom".into());
    map.insert("customType".into(), custom_type.into());
    if let Some(show) = display {
        map.insert("display".into(), show.into());
    }
    map.insert("content".into(), content.into());
    map.insert("timestamp".into(), timestamp.into());
    JsonValue::Object(map)
}

fn user_text_message(text: &str, timestamp: i64) -> JsonValue {
    let mut block = JsonMap::new();
    block.insert("type".into(), "text".into());
    block.insert("text".into(), text.into());

    let mut map = JsonMap::new();
    map.insert("role".into(), "user".into());
    map.insert("content".into(), JsonValue::Array(vec![JsonValue::Object(block)]));
    map.insert("timestamp".into(), timestamp.into());
    JsonValue::Object(map)
}

#[test]
fn summary_input_omits_recalled_memory() {
    let recalled = custom_message(
        RECALLED_MEMORY,
        "[memory] Long-term memory recalled.\n- (project) Deploys go through staging.",
        Some(true),
        1,
    );
    let schedule = custom_message("ultron.schedule", "nightly run", None, 2);
    let user = user_text_message("ship it", 3);
    let messages = [recalled, schedule.clone(), user.clone()];

    let summary = serialize_conversation(&convert_for_summary(&messages));
    assert!(!summary.contains("Deploys go through staging"), "{summary}");
    assert_eq!(
        summary,
        serialize_conversation(&convert_to_llm(&[schedule, user])),
        "other custom messages stay"
    );
}

/// The active refinements (session-core `auto_refine`) are not summarized either: the next
/// proposal pass would find its own instructions in the summary and quote them back as evidence.
#[test]
fn omits_active_refinements() {
    let refinements = custom_message(
        REFINEMENTS,
        "[refinements] Instructions.\n- [r1 v1] Run tests with scripts/nextest.sh.",
        Some(true),
        1,
    );
    let user = user_text_message("ship it", 2);

    let summary = serialize_conversation(&convert_for_summary(&[refinements, user.clone()]));
    assert_eq!(summary, serialize_conversation(&convert_to_llm(&[user])));
}
