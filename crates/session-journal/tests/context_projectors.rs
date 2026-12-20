//! `buildSessionContext` with `entryProjectors`: custom entries project messages at their place.

use session_journal::context::{
    EntryProjector, build_session_context, build_session_context_with,
};
use ultron_json::{JsonValue as Value, json_object};

fn note(entry: &Value) -> Vec<Value> {
    let text = entry
        .get("data")
        .and_then(|d| d.get("text"))
        .cloned()
        .unwrap_or(Value::Null);
    let ts = entry.get("timestamp").cloned().unwrap_or(Value::Null);
    vec![json_object!(
        "role" => "custom",
        "customType" => "note",
        "content" => text,
        "display" => true,
        "timestamp" => ts,
    )]
}

const PROJECTORS: &[(&str, EntryProjector)] = &[("ultron:context-note", note)];

fn path() -> Vec<Value> {
    vec![
        json_object!(
            "id" => "u1",
            "parentId" => Value::Null,
            "timestamp" => 1,
            "type" => "message",
            "message" => json_object!("role" => "user", "content" => "hi", "timestamp" => 1),
        ),
        json_object!(
            "id" => "n1",
            "parentId" => "u1",
            "timestamp" => 2,
            "type" => "custom",
            "customType" => "ultron:context-note",
            "data" => json_object!("text" => "first"),
        ),
        json_object!(
            "id" => "x1",
            "parentId" => "n1",
            "timestamp" => 3,
            "type" => "custom",
            "customType" => "other",
            "data" => json_object!("text" => "ignored"),
        ),
        json_object!(
            "id" => "n2",
            "parentId" => "x1",
            "timestamp" => 4,
            "type" => "custom",
            "customType" => "ultron:context-note",
            "data" => json_object!("text" => "second"),
        ),
    ]
}

#[test]
fn context_projectors_respect_edits() {
    let projected = build_session_context_with(&path(), PROJECTORS);
    assert_eq!(
        projected,
        vec![
            json_object!("role" => "user", "content" => "hi", "timestamp" => 1),
            json_object!(
                "role" => "custom",
                "customType" => "note",
                "content" => "first",
                "display" => true,
                "timestamp" => 2,
            ),
            json_object!(
                "role" => "custom",
                "customType" => "note",
                "content" => "second",
                "display" => true,
                "timestamp" => 4,
            ),
        ]
    );
    assert_eq!(
        build_session_context(&path()),
        vec![json_object!("role" => "user", "content" => "hi", "timestamp" => 1)]
    );

    let mut edited = path();
    let edit_item = json_object!("targetId" => "n1", "replacement" => Value::Null);
    edited.push(json_object!(
        "id" => "e1",
        "parentId" => "n2",
        "timestamp" => 5,
        "type" => "custom",
        "customType" => "context_edit",
        "data" => json_object!("edits" => Value::Array(vec![edit_item])),
    ));
    let texts: Vec<Value> = build_session_context_with(&edited, PROJECTORS)
        .into_iter()
        .map(|m| m.get("content").cloned().unwrap_or(Value::Null))
        .collect();
    assert_eq!(texts, [Value::from("hi"), Value::from("second")]);
}
