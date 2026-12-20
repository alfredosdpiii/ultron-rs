//! `ultron usage` and automatic memory: a session whose runs opened with recalled memories
//! (`ultron.memory` custom messages, session-core auto_memory) reports them, and does not say
//! Hindsight was not configured; a session with no memory at all reports as before.

use crate::common::TempDir;
use jsrt::localtime::Zone;
use std::path::Path;
use ultron_json::{JsonMap, JsonValue, json_object};
use usage::log::read_session_log;
use usage::report::build_session_report;
use usage::text::{TextOptions, render_session_report};

fn recall(id: &str, ids: &[&str], digest: Option<&str>, stale: u64) -> JsonValue {
    let mut details = JsonMap::new();
    details.insert(
        "ids".into(),
        JsonValue::Array(ids.iter().map(|val| JsonValue::from(*val)).collect()),
    );
    details.insert(
        "scopes".into(),
        JsonValue::Array(ids.iter().map(|_| JsonValue::from("project")).collect()),
    );
    if let Some(digest) = digest {
        details.insert("digest".into(), JsonValue::from(digest));
    }
    if stale > 0 {
        details.insert("stale".into(), JsonValue::from(stale));
    }

    json_object!(
        "kind" => "entry",
        "id" => id,
        "parentId" => JsonValue::Null,
        "timestamp" => 1001,
        "type" => "message",
        "message" => json_object!(
            "role" => "custom",
            "customType" => "ultron.memory",
            "content" => "[memory] ...",
            "display" => true,
            "details" => details,
            "timestamp" => 1001,
        ),
    )
}

fn memory_lines(dir: &Path, lines: &[JsonValue]) -> (JsonValue, Vec<String>) {
    let path = dir.join("session.jsonl");
    let mut text = String::from(
        r#"{"v":4,"kind":"header","id":"s1","storageVersion":1,"createdAt":1000,"cwd":"/x"}"#,
    );
    text.push('\n');
    for line in lines {
        text.push_str(&line.to_string());
        text.push('\n');
    }
    std::fs::write(&path, text).unwrap();

    let report = build_session_report(&read_session_log(&path).unwrap(), &[]);
    let zone = Zone::utc();
    let rendered = render_session_report(
        &report,
        &TextOptions {
            utc: true,
            home: "/home",
            zone: &zone,
        },
    );
    let section_idx = rendered.iter().position(|line| line == "Memory").unwrap();
    let memory = report.get("memory").cloned().unwrap_or(JsonValue::Null);
    (memory, rendered[section_idx + 1..].to_vec())
}

#[test]
fn usage_reports_automatic_recalls() {
    let dir = TempDir::new("auto-recalls");
    let (memory, lines) = memory_lines(
        dir.path(),
        &[
            recall("e1", &["m1", "f2"], Some("brief-1"), 0),
            recall("e2", &["f3"], None, 1),
            json_object!(
                "kind" => "entry",
                "id" => "e3",
                "parentId" => "e2",
                "timestamp" => 1002,
                "type" => "message",
                "message" => json_object!(
                    "role" => "custom",
                    "customType" => "loki",
                    "content" => "x",
                    "details" => json_object!("ids" => vec!["d"]),
                ),
            ),
        ],
    );

    assert_eq!(
        memory,
        json_object!(
            "operations" => JsonValue::Null,
            "recall" => json_object!(
                "messages" => 2,
                "memories" => 3,
                "briefs" => 1,
                "stale" => 1,
            ),
        )
    );
    let text = lines.join("\n");
    assert!(
        text.contains("Recall")
            && text.contains("2 automatic recalls · 3 memories · 1 project brief · 1 stale"),
        "{text}"
    );
    assert!(
        text.contains("the model made no memory call; automatic recall is below"),
        "{text}"
    );
    assert!(!text.contains("Hindsight not configured"), "{text}");
}

#[test]
fn unrecorded_memory_when_empty() {
    let dir = TempDir::new("no-memory");
    let (memory, lines) = memory_lines(dir.path(), &[]);
    assert_eq!(memory, json_object!("operations" => JsonValue::Null));
    let expected = concat!(
        "  Store    not recorded ",
        "(no memory operation recorded: Hindsight not configured, or memory unused)",
    );
    assert_eq!(lines, [expected]);
}
