//! `ultron usage` over session files whose durable records hold sub-agent conversations: each
//! child response is read from its `ultron.assistant` entry (model, input/output/cache split,
//! cost); the host's ledger only adds what the records lack, as a totals-only row; a session
//! without durable records reports from the ledger as before.

use crate::common::TempDir;
use std::path::Path;
use ultron_json::{JsonValue, json_object};
use usage::log::read_session_log;
use usage::report::{DURABLE_CHILDREN_MODEL, build_session_report};

fn usage(input: u64, output: u64, cache_read: u64, cost: f64) -> JsonValue {
    json_object!(
        "input" => input,
        "output" => output,
        "cacheRead" => cache_read,
        "cacheWrite" => 0,
        "totalTokens" => input + output + cache_read,
        "cost" => json_object!("total" => cost),
    )
}

/// The root's one transcript response (on `main`), 10 in / 5 out.
fn root_lines() -> Vec<JsonValue> {
    vec![
        json_object!(
            "kind" => "entry",
            "id" => "e1",
            "parentId" => JsonValue::Null,
            "timestamp" => 1001,
            "type" => "message",
            "message" => json_object!(
                "role" => "assistant",
                "provider" => "anthropic",
                "model" => "claude-sonnet-4-5",
                "content" => Vec::<JsonValue>::new(),
                "usage" => usage(10, 5, 0, 0.5),
            ),
        ),
        json_object!(
            "kind" => "value",
            "op" => "set",
            "seq" => 2,
            "namespace" => "ultron.branch.tip",
            "key" => "main",
            "value" => "e1",
        ),
    ]
}

/// One durable commit (an `ultron.module/durable` list append).
fn durable(seq: u64, writes: Vec<JsonValue>) -> JsonValue {
    json_object!(
        "kind" => "list",
        "op" => "append",
        "seq" => 100 + seq,
        "namespace" => "ultron.module",
        "key" => "durable",
        "value" => json_object!(
            "seq" => seq,
            "writes" => writes,
        ),
    )
}

fn assistant(id: u64, conversation: u64, model: &str, usage_val: JsonValue) -> JsonValue {
    json_object!(
        "type" => "entry",
        "value" => json_object!(
            "id" => id,
            "conversationId" => conversation,
            "kind" => "ultron.assistant",
            "model" => vec![json_object!(
                "role" => "assistant",
                "provider" => "anthropic",
                "model" => model,
                "content" => Vec::<JsonValue>::new(),
                "usage" => usage_val,
            )],
        ),
    )
}

/// The ledger's document with one root's tree turns.
fn ledger(count: u64, tokens: f64, cost: f64) -> JsonValue {
    let turns = json_object!(
        "count" => count,
        "tokens" => tokens,
        "lastAt" => 2000,
        "cost" => cost,
        "unpriced" => 0,
    );

    let root = json_object!(
        "rootId" => "turn:op1",
        "startedAt" => JsonValue::Null,
        "deadlineAt" => JsonValue::Null,
        "reservations" => Vec::<JsonValue>::new(),
        "calls" => Vec::<JsonValue>::new(),
        "turns" => turns,
    );

    let value = json_object!(
        "version" => 1,
        "roots" => json_object!("turn:op1" => root),
    );

    json_object!(
        "kind" => "value",
        "op" => "set",
        "seq" => 90,
        "namespace" => "ultron.usage",
        "key" => "root",
        "value" => value,
    )
}

fn report_of(dir: &Path, lines: &[JsonValue]) -> JsonValue {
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
    build_session_report(&read_session_log(&path).unwrap(), &[])
}

fn field<'a>(value: &'a JsonValue, key: &str) -> &'a JsonValue {
    value.get(key).unwrap_or(&JsonValue::Null)
}

fn split(bucket: &JsonValue) -> [f64; 6] {
    [
        "responses",
        "input",
        "output",
        "cacheRead",
        "cacheWrite",
        "totalTokens",
    ]
    .map(|name| field(bucket, name).as_f64().unwrap_or(f64::NAN))
}

fn models(report: &JsonValue) -> Vec<(String, [f64; 6], f64)> {
    field(field(report, "usage"), "models")
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                field(item, "model").as_str().unwrap().to_string(),
                split(item),
                field(field(item, "cost"), "reportedUsd")
                    .as_f64()
                    .unwrap_or(0.0),
            )
        })
        .collect()
}

fn task_write(id: u64, name: &str) -> JsonValue {
    json_object!(
        "type" => "task",
        "value" => json_object!(
            "id" => id,
            "conversationId" => 1,
            "kind" => "ultron.child",
            "input" => json_object!("name" => name),
        ),
    )
}

fn owned_conversation(id: u64, task_id: u64) -> JsonValue {
    json_object!(
        "type" => "conversation",
        "value" => json_object!(
            "id" => id,
            "owner" => json_object!(
                "conversationId" => 1,
                "taskId" => task_id,
            ),
        ),
    )
}

fn root_conversation(id: u64) -> JsonValue {
    json_object!(
        "type" => "conversation",
        "value" => json_object!("id" => id),
    )
}

fn completed_child_task(id: &str) -> JsonValue {
    json_object!(
        "id" => id,
        "definition" => "rlm-child@1",
        "state" => "completed",
    )
}

fn tasks_root(tasks: Vec<JsonValue>) -> JsonValue {
    json_object!(
        "kind" => "value",
        "op" => "set",
        "seq" => 80,
        "namespace" => "ultron.tasks",
        "key" => "root",
        "value" => json_object!(
            "version" => 1,
            "tasks" => tasks,
        ),
    )
}

#[test]
fn durable_children_by_model() {
    let dir = TempDir::new("durable-children");
    let mut lines = root_lines();
    lines.extend([
        // Root conversation's durable copy must not be double-counted with the transcript entry.
        durable(
            1,
            vec![
                root_conversation(1),
                assistant(2, 1, "claude-sonnet-4-5", usage(10, 5, 0, 0.5)),
            ],
        ),
        durable(
            2,
            vec![
                task_write(15, "ultron.rlm-child.ultron-task-a"),
                owned_conversation(16, 15),
                task_write(20, "ultron.rlm-child.ultron-task-b"),
                owned_conversation(21, 20),
            ],
        ),
        durable(
            3,
            vec![assistant(17, 16, "claude-haiku-4-5", usage(100, 20, 30, 0.1))],
        ),
        durable(
            4,
            vec![assistant(18, 16, "claude-haiku-4-5", usage(50, 10, 0, 0.05))],
        ),
        durable(
            5,
            vec![assistant(22, 21, "claude-sonnet-4-5", usage(7, 3, 0, 0.25))],
        ),
        durable(
            6,
            vec![
                root_conversation(30),
                assistant(31, 30, "claude-opus-4-5", usage(4, 1, 0, 1.0)),
            ],
        ),
        tasks_root(vec![
            completed_child_task("ultron-task-a"),
            completed_child_task("ultron-task-b"),
        ]),
        durable(
            7,
            vec![
                owned_conversation(40, 41),
                assistant(42, 40, "claude-haiku-4-5", usage(2, 1, 0, 0.01)),
            ],
        ),
        ledger(
            6,
            15.0 + 150.0 + 60.0 + 10.0 + 5.0 + 3.0,
            0.5 + 0.15 + 0.25 + 1.0 + 0.01,
        ),
    ]);

    let report = report_of(dir.path(), &lines);
    let lanes = field(field(&report, "usage"), "lanes");
    assert_eq!(
        split(field(lanes, "root")),
        [1.0, 10.0, 5.0, 0.0, 0.0, 15.0],
        "{lanes}"
    );
    assert_eq!(
        split(field(lanes, "subagents")),
        [4.0, 159.0, 34.0, 30.0, 0.0, 223.0],
        "{lanes}"
    );
    assert_eq!(
        split(field(lanes, "other")),
        [1.0, 4.0, 1.0, 0.0, 0.0, 5.0],
        "{lanes}"
    );
    assert_eq!(
        split(field(field(&report, "usage"), "total")),
        [6.0, 173.0, 40.0, 30.0, 0.0, 243.0],
        "{report}"
    );

    let mut rows = models(&report);
    rows.sort_by(|left, right| left.0.cmp(&right.0));
    assert_eq!(
        rows,
        vec![
            (
                "anthropic/claude-haiku-4-5".into(),
                [3.0, 152.0, 31.0, 30.0, 0.0, 213.0],
                0.16000000000000003
            ),
            (
                "anthropic/claude-opus-4-5".into(),
                [1.0, 4.0, 1.0, 0.0, 0.0, 5.0],
                1.0
            ),
            (
                "anthropic/claude-sonnet-4-5".into(),
                [2.0, 17.0, 8.0, 0.0, 0.0, 25.0],
                0.75
            ),
        ],
        "{report}"
    );

    assert_eq!(
        field(field(field(&report, "depth"), "subagents"), "byModel"),
        &JsonValue::Array(vec![
            json_object!(
                "model" => "anthropic/claude-haiku-4-5",
                "count" => 1,
                "tokens" => 210,
                "unmeasured" => 0,
            ),
            json_object!(
                "model" => "anthropic/claude-sonnet-4-5",
                "count" => 1,
                "tokens" => 10,
                "unmeasured" => 0,
            ),
        ]),
        "{report}"
    );
}

#[test]
fn ledger_leftover_as_totals_row() {
    let dir = TempDir::new("ledger-leftover");
    let mut lines = root_lines();
    lines.extend([
        durable(
            1,
            vec![
                task_write(15, "ultron.rlm-child.ultron-task-a"),
                owned_conversation(16, 15),
                assistant(17, 16, "claude-haiku-4-5", usage(100, 20, 0, 0.1)),
            ],
        ),
        durable(
            2,
            vec![
                root_conversation(30),
                assistant(31, 30, "claude-opus-4-5", usage(4, 1, 0, 1.0)),
            ],
        ),
        ledger(5, 15.0 + 120.0 + 5.0 + 40.0, 0.5 + 0.1 + 1.0 + 0.2),
    ]);

    let report = report_of(dir.path(), &lines);
    let rows = models(&report);
    let leftover = rows
        .iter()
        .find(|row| row.0 == DURABLE_CHILDREN_MODEL)
        .expect("a totals row");
    assert_eq!(leftover.1, [2.0, 0.0, 0.0, 0.0, 0.0, 40.0], "{report}");
    assert!((leftover.2 - 0.2).abs() < 1e-9, "{report}");
    assert_eq!(
        split(field(field(field(&report, "usage"), "lanes"), "subagents")),
        [3.0, 100.0, 20.0, 0.0, 0.0, 160.0]
    );
    assert_eq!(
        field(field(field(&report, "usage"), "total"), "totalTokens"),
        &JsonValue::from(180),
        "{report}"
    );
    assert_eq!(
        field(field(field(&report, "usage"), "total"), "responses"),
        &JsonValue::from(5),
        "{report}"
    );
}

/// A session written before the durable records (or by a host without them): the ledger's turns
/// beyond the transcript are its children's usage, a totals-only row as before.
#[test]
fn ledger_fallback_without_durable() {
    let dir = TempDir::new("ledger-only");
    let mut lines = root_lines();
    lines.push(ledger(3, 15.0 + 30.0, 0.5 + 0.3));

    let report = report_of(dir.path(), &lines);
    let rows = models(&report);
    assert_eq!(
        rows.iter()
            .map(|row| (row.0.as_str(), row.1))
            .collect::<Vec<_>>(),
        vec![
            (DURABLE_CHILDREN_MODEL, [2.0, 0.0, 0.0, 0.0, 0.0, 30.0]),
            ("anthropic/claude-sonnet-4-5", [1.0, 10.0, 5.0, 0.0, 0.0, 15.0]),
        ],
        "{report}"
    );
    assert!((rows[0].2 - 0.3).abs() < 1e-9, "{report}");
    assert_eq!(
        split(field(field(field(&report, "usage"), "lanes"), "subagents")),
        [2.0, 0.0, 0.0, 0.0, 0.0, 30.0]
    );
}
