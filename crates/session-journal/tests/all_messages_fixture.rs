//! Replays `fixtures/all-messages.json`: the text the session selector searches is every user and
//! assistant message's text, for a format-4 journal and a Pi v3 file alike.

use crate::common::TempDir;
use session_journal::catalog::read_metadata;
use session_journal::names::{self, session_details};
use ultron_json::JsonValue as Value;

fn fixture() -> Vec<Value> {
    match ultron_json::parse(include_str!("../fixtures/all-messages.json")).unwrap() {
        Value::Array(items) => items,
        other => panic!("expected array, got {other}"),
    }
}

#[test]
fn all_messages_text_matches_ts() {
    let cases = fixture();
    assert_eq!(cases.len(), 8);
    for case in &cases {
        let name = case.get("name").and_then(Value::as_str).unwrap();
        let expected = case.get("allMessagesText").and_then(Value::as_str).unwrap();
        for (format, text_key, details_key) in [
            ("native", "nativeText", "nativeDetails"),
            ("pi", "piText", "piDetails"),
        ] {
            let text = case.get(text_key).and_then(Value::as_str).unwrap();
            let details = case.get(details_key).unwrap();
            let got = session_details(text);
            assert_eq!(got.all_messages_text, expected, "{name} ({format})");
            assert_eq!(
                got.first_message,
                details.get("firstMessage").and_then(Value::as_str).unwrap(),
                "{name} ({format})"
            );
            assert_eq!(
                got.message_count as u64,
                details.get("messageCount").and_then(Value::as_u64).unwrap(),
                "{name} ({format})"
            );
            assert_eq!(
                got.name.as_deref(),
                details.get("name").and_then(Value::as_str),
                "{name} ({format})"
            );
        }
        if let Some(info) = case.get("sessionInfo").and_then(Value::as_object) {
            let got = info.get("allMessagesText").and_then(Value::as_str).unwrap();
            assert_eq!(got, expected, "{name}");
        }
    }
    let dropped: Vec<&str> = cases
        .iter()
        .filter(|c| c.get("sessionInfo").is_some_and(Value::is_null))
        .map(|c| c.get("name").and_then(Value::as_str).unwrap())
        .collect();
    assert_eq!(dropped, ["content-upstream-throws-on"]);
}

#[test]
fn listing_carries_all_messages_text() {
    let case = fixture()
        .into_iter()
        .find(|c| c.get("name").and_then(Value::as_str) == Some("later-messages-are-searched"))
        .unwrap();
    let dir = TempDir::new("all-msgs");
    let folder = dir.path().join("--work-project--");
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("2026-09-21T14-13-20-000Z_11111111-aaaa.jsonl");
    let native_text = case.get("nativeText").and_then(Value::as_str).unwrap();
    std::fs::write(&path, native_text).unwrap();
    let listed = names::list_sessions(dir.path(), "/work/project");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].first_message, "fix the parser");
    assert_eq!(
        listed[0].all_messages_text,
        "fix the parser Done. now the kestrel lexer Kestrel lexer fixed."
    );
    assert_eq!(names::listing(read_metadata(&path).unwrap()), listed[0]);
}
