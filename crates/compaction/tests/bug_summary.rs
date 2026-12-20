//! Replays `fixtures/bug_summary.json` (recorded from `generateBugReportSummary` of
//! `core/bug-report.ts` by `fixtures/bug_summary.mjs`): the same conversation, hint, model and
//! thinking level make the same summary request, and the same response gives the same report text
//! or the same error.

use ai_types::{AssistantMessage, Model};
use compaction::{bug_summary_request, bug_summary_text};
use ultron_json::{JsonDecode, JsonEncode, JsonMap, JsonValue, parse};

fn load_fixture() -> JsonValue {
    parse(include_str!("../fixtures/bug_summary.json")).expect("parse bug_summary fixture")
}

fn field<'a>(value: &'a JsonValue, key: &str) -> &'a JsonValue {
    value.get(key).unwrap_or(&JsonValue::Null)
}

#[test]
fn bug_summary_matches_typescript() {
    let fixture = load_fixture();
    let now = field(&fixture, "now").as_i64().unwrap();
    let cases = field(&fixture, "cases").as_array().unwrap();

    for case in cases {
        let name = field(case, "name").as_str().unwrap();
        let model = Model::from_json(field(case, "model")).unwrap();
        let request = bug_summary_request(
            field(case, "messages").as_array().unwrap(),
            field(case, "hint").as_str(),
            &model,
            field(case, "thinkingLevel").as_str(),
            field(case, "sessionId").as_str(),
            now,
        );

        let mut options = JsonMap::new();
        options.insert("maxTokens".into(), request.max_tokens.into());
        options.insert("apiKey".into(), "key".into());
        options.insert(
            "sessionId".into(),
            request.session_id.as_deref().unwrap_or("<fresh>").into(),
        );
        options.insert("cacheRetention".into(), "none".into());
        if let Some(reasoning) = &request.reasoning {
            options.insert("reasoning".into(), reasoning.clone().into());
        }

        let requests = field(case, "requests").as_array().unwrap();
        assert_eq!(requests.len(), 1, "{name}");
        let recorded = &requests[0];
        assert_eq!(
            request.context.to_json(),
            *field(recorded, "context"),
            "{name} context"
        );
        assert_eq!(
            JsonValue::Object(options),
            *field(recorded, "options"),
            "{name} options"
        );

        let response = AssistantMessage::from_json(field(case, "response")).unwrap();
        let mut outcome = JsonMap::new();
        match bug_summary_text(&response) {
            Ok(text) => {
                outcome.insert("ok".into(), text.into());
            }
            Err(error) => {
                outcome.insert("error".into(), error.into());
            }
        }
        assert_eq!(
            JsonValue::Object(outcome),
            *field(case, "outcome"),
            "{name} outcome"
        );
    }
}

/// `selectMessages` keeps the newest message even when it alone is over the budget, and notes
/// what it left out.
#[test]
fn bug_summary_keeps_newest_message() {
    let fixture = load_fixture();
    let case = field(&fixture, "cases")
        .as_array()
        .unwrap()
        .iter()
        .find(|item| field(item, "name").as_str() == Some("newest-only"))
        .unwrap();
    let recorded = &field(case, "requests").as_array().unwrap()[0];
    let messages = field(field(recorded, "context"), "messages")
        .as_array()
        .unwrap();
    let blocks = field(&messages[1], "content").as_array().unwrap();
    let prompt = field(&blocks[0], "text").as_str().unwrap();

    assert!(prompt.starts_with(
        "Note: only the last 1 of 3 messages are shown.\n\n<conversation>\n[User]: now it hangs"
    ));
}
