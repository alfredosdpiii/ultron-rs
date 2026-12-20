//! Request traces (`ULTRON_REQUEST_TRACE`, crate::request_trace; Rust-only feature, no TypeScript reference): the
//! session actor against a scripted provider on loopback writes one JSON line per answered root request with the
//! delta from the previous request of its lane: the first request starts the lane, the next turn appends (the
//! answer and the new prompt), and a compaction resets it with the reason `compaction`.

use crate::common::JsonExt;
use crate::p_session_support;

use p_session_support::{Setup, actor, text};
use ultron_json::JsonValue as Value;
use session_core::core::Op;

fn is_summary(body: &Value) -> bool {
    body.at("system").to_string().contains("summarization")
}

fn lines(path: &std::path::Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|l| ultron_json::from_json_str(l).unwrap())
        .collect()
}

fn user_texts(messages: &Value) -> Vec<String> {
    messages
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m.at("role").as_str() == Some("user"))
        .map(|m| match m.at("content") {
            Value::String(text) => text.clone(),
            blocks => blocks.idx(0).at("text").as_str().unwrap_or_default().to_string(),
        })
        .collect()
}

#[test]
fn session_core_request_trace_appends_deltas_and_marks_the_compaction_reset() {
    let dir = crate::common::tempdir().unwrap();
    let trace = dir.path().join("calls.jsonl");
    let script = Box::new(|body: &Value, index: usize| {
        if is_summary(body) {
            text("## Goal\nSummary from the model.")
        } else {
            text(&format!("Answer {index}."))
        }
    });
    let a = actor(
        script,
        Setup {
            vars: vec![
                (session_core::request_trace::TRACE_ENV, trace.display().to_string()),
                // Clock lines open a turn after a gap; off, the deltas are exact.
                (session_core::lane::CLOCK_CONTEXT_ENV, "off".into()),
            ],
            ..Setup::default()
        },
    );
    assert_eq!(a.prompt("first").at("error"), &Value::Null);
    assert_eq!(a.prompt("second").at("error"), &Value::Null);
    a.call(Op::Compact { instructions: None }).unwrap();
    assert_eq!(a.prompt("third").at("error"), &Value::Null);

    let records = lines(&trace);
    // The summary request is not a conversation request: three lines, all of the root lane.
    assert_eq!(records.len(), 3, "{records:#?}");
    let session = records[0].at("session").as_str().unwrap().to_string();
    for (i, record) in records.iter().enumerate() {
        assert_eq!(record.at("lane").as_str(), Some("main"));
        assert_eq!(record.at("session").as_str(), Some(session.as_str()));
        assert_eq!(record.at("request").as_u64(), Some(i as u64 + 1));
        assert_eq!(record.at("model").as_str(), Some("anthropic/claude-sonnet-4-5"));
        assert_eq!(record.at("stopReason").as_str(), Some("stop"));
        assert_eq!(record.at("usage").at("output").as_u64(), Some(5));
    }
    assert_eq!(records[0].at("kind").as_str(), Some("start"));
    assert_eq!(records[0].at("base").as_u64(), Some(0));
    assert_eq!(user_texts(records[0].at("messages")), ["first"]);
    // The second request appends the first answer and the second prompt, nothing else.
    assert_eq!(records[1].at("kind").as_str(), Some("append"));
    let base = records[0].at("messages").as_array().unwrap().len();
    assert_eq!(records[1].at("base").as_u64(), Some(base as u64));
    let appended = records[1].at("messages").as_array().unwrap();
    assert_eq!(appended.len(), 2, "{appended:#?}");
    assert_eq!(appended[0].at("role").as_str(), Some("assistant"));
    assert_eq!(appended[0].at("content").idx(0).at("text").as_str(), Some("Answer 0."));
    assert_eq!(user_texts(records[1].at("messages")), ["second"]);
    // After the compaction the prefix changed: a reset with its reason and the whole context.
    assert_eq!(records[2].at("kind").as_str(), Some("reset"));
    assert_eq!(records[2].at("reason").as_str(), Some("compaction"));
    assert!(records[2].at("at").as_u64().unwrap() >= 1);
    let texts = user_texts(records[2].at("messages"));
    assert!(
        texts[0].starts_with("The conversation history before this point was compacted"),
        "{texts:?}"
    );
    assert_eq!(texts.last().unwrap(), "third");

    let report = session_core::request_trace::check(&std::fs::read_to_string(&trace).unwrap()).unwrap();
    assert_eq!(report.requests, 3);
    assert_eq!(report.lanes, 1);
    assert_eq!(report.resets.len(), 1);
    assert_eq!(report.resets[0].reason, "compaction");
    assert_eq!(report.resets[0].line, 3);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&trace).unwrap().permissions().mode() & 0o777, 0o600);
    }
}
