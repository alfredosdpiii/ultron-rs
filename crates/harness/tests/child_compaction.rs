//! A child lane's compaction summary, as the TypeScript harness makes it (`compactWithRequest` of
//! packages/agent/src/harness/compaction/compaction.ts, replayed from fixtures/child-compaction.json written by
//! fixtures/child-compaction.mjs): the update prompt over a previous summary, the split turn's prefix summary, the
//! "No prior history." of a split turn with nothing before it, custom instructions, reasoning, and the file lists.

use crate::support::JsonAt;
use ai_types::{Message, SystemContent, UserContent, UserMessageContent};
use compaction::{CompactOptions, FileOperations};
use harness::chat::child_summary::{SummaryPlan, compose_summary, summary_requests};
use ultron_json::JsonValue as Value;

const NOW: i64 = 1_760_000_000_000;

fn fixture() -> Vec<Value> {
    ultron_json::from_json_str(include_str!("../fixtures/child-compaction.json")).unwrap()
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect()
}

fn system_text(messages: &[Message]) -> String {
    messages
        .iter()
        .find_map(|m| match m {
            Message::System(system) => Some(match &system.content {
                SystemContent::Text(text) => text.clone(),
                other => ultron_json::JsonEncode::to_json(other).to_string(),
            }),
            _ => None,
        })
        .expect("a system prompt")
}

fn user_blocks_text(blocks: &[UserContent]) -> String {
    blocks
        .iter()
        .filter_map(|block| match block {
            UserContent::Text(text) => Some(text.text.clone()),
            _ => None,
        })
        .collect()
}

fn user_text(messages: &[Message]) -> String {
    messages
        .iter()
        .find_map(|message| match message {
            Message::User(user) => Some(match &user.content {
                UserMessageContent::Text(text) => text.clone(),
                UserMessageContent::Blocks(blocks) => user_blocks_text(blocks),
            }),
            _ => None,
        })
        .expect("a user message")
}

fn model(value: &Value) -> ai_types::Model {
    let mut model = <ai_types::Model as ultron_json::JsonDecode>::from_json(value).expect("a model");
    model.max_tokens = value.get("maxTokens").and_then(Value::as_u64).unwrap();
    model
}

#[test]
fn child_compaction_matches_ts_harness() {
    let cases = fixture();
    assert_eq!(cases.len(), 5);
    for case in &cases {
        let name = case.at("name").as_str().unwrap();
        let mut file_ops = FileOperations::default();
        file_ops.read.extend(strings(case.at("fileOps").at("read")));
        file_ops
            .written
            .extend(strings(case.at("fileOps").at("written")));
        file_ops
            .edited
            .extend(strings(case.at("fileOps").at("edited")));
        let plan = SummaryPlan {
            history: case.at("history").as_array().unwrap().clone(),
            prefix: case.at("prefix").as_array().unwrap().clone(),
            split: case.at("splitTurn").as_bool() == Some(true),
            previous_summary: case.at("previousSummary").as_str().map(str::to_string),
            file_ops,
        };
        let model = model(case.at("model"));
        let options = CompactOptions {
            model: &model,
            custom_instructions: case.at("instructions").as_str(),
            thinking_level: case.at("thinking").as_str(),
            session_id: None,
            now_ms: NOW,
        };
        let requests =
            summary_requests(&plan, case.at("reserveTokens").as_u64().unwrap(), &options);
        let expected = case.at("requests").as_array().unwrap();
        assert_eq!(requests.len(), expected.len(), "{name}");
        for (request, want) in requests.iter().zip(expected) {
            assert_eq!(
                system_text(&request.context.messages),
                want.at("systemPrompt").as_str().unwrap(),
                "{name}"
            );
            assert_eq!(
                user_text(&request.context.messages),
                want.at("text").as_str().unwrap(),
                "{name}"
            );
            assert_eq!(
                request.max_tokens,
                want.at("maxTokens").as_u64().unwrap(),
                "{name}"
            );
            assert_eq!(
                request.reasoning.as_deref(),
                want.at("reasoning").as_str(),
                "{name}"
            );
        }
        let texts: Vec<String> = (1..=requests.len())
            .map(|n| format!("RESPONSE-{n}"))
            .collect();
        let (summary, read, modified) = compose_summary(&plan, &texts);
        assert_eq!(summary, case.at("summary").as_str().unwrap(), "{name}");
        assert_eq!(read, strings(case.at("details").at("readFiles")), "{name}");
        assert_eq!(
            modified,
            strings(case.at("details").at("modifiedFiles")),
            "{name}"
        );
    }
}
