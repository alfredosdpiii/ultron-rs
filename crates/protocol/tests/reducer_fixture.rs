//! Replays `fixtures/reducer.json` recorded from the TypeScript lane snapshot reducer.

use protocol::watch::reducer::{Reduction, reduce_lane_snapshot};
use ultron_json::{JsonValue as Value, parse};

fn fixture() -> Value {
    parse(include_str!("../fixtures/reducer.json")).unwrap()
}

fn reduction(value: Option<Reduction>) -> Value {
    match value {
        Some(Reduction::Rebase) => "rebase".into(),
        None => Value::Null,
    }
}

fn replay_lane_phase(name: &str, phase_idx: usize, phase: &Value) {
    let mut snapshot = phase.get("start").unwrap().clone();
    let events = phase.get("events").and_then(Value::as_array).unwrap();
    let reductions = phase.get("reductions").and_then(Value::as_array).unwrap();
    for (event, expected) in events.iter().zip(reductions) {
        let kind = event.get("type").unwrap_or(&Value::Null);
        let got = reduction(reduce_lane_snapshot(&mut snapshot, event));
        assert_eq!(got, *expected, "{name} phase {phase_idx} {kind}");
    }
    assert_eq!(
        &snapshot,
        phase.get("resnapshot").unwrap(),
        "{name} phase {phase_idx} folded vs resnapshot"
    );
    assert_eq!(
        &snapshot,
        phase.get("folded").unwrap(),
        "{name} phase {phase_idx} folded vs TypeScript fold"
    );
}

#[test]
fn reducer_folds_lane_events() {
    let fixture = fixture();
    let lanes = fixture.get("lane").and_then(Value::as_object).unwrap();
    assert!(lanes.len() >= 5);
    for (name, phases) in lanes {
        for (phase_idx, phase) in phases.as_array().unwrap().iter().enumerate() {
            replay_lane_phase(name, phase_idx, phase);
        }
    }
}

#[test]
fn reducer_matches_synthetic_events() {
    let fixture = fixture();
    let cases = fixture.get("synthetic").and_then(Value::as_object).unwrap();
    assert!(cases.len() >= 6);
    for (name, case) in cases {
        let mut snapshot = case.get("snapshot").unwrap().clone();
        for (step_idx, step) in case.get("steps").and_then(Value::as_array).unwrap().iter().enumerate() {
            let event = step.get("event").unwrap();
            let got = reduction(reduce_lane_snapshot(&mut snapshot, event));
            assert_eq!(
                &got,
                step.get("reduction").unwrap(),
                "{name} step {step_idx} reduction"
            );
            assert_eq!(
                &snapshot,
                step.get("snapshot").unwrap(),
                "{name} step {step_idx} ({}) snapshot",
                event.get("type").unwrap_or(&Value::Null)
            );
        }
    }
}

fn make_update(fields: Value) -> Value {
    let mut event = parse(r#"{"type":"message_update","runId":"r1","lane":"main"}"#).unwrap();
    let map = event.as_object_mut().unwrap();
    for (key, value) in fields.as_object().unwrap() {
        map.insert(key.clone(), value.clone());
    }
    event
}

#[test]
fn stream_fold_accepts_whole_message() {
    let raw_snapshot = concat!(
        r#"{"lane":"main","operation":{"id":"r1","kind":"run","#,
        r#""streamingMessage":{"role":"assistant","content":[{"type":"text","text":"Hel"}]}}}"#,
    );
    let mut snapshot = parse(raw_snapshot).unwrap();
    let delta = parse(
        r#"{"frame":{"type":"text_delta","contentIndex":0,"delta":"lo"},"usage":{"output":2}}"#,
    )
    .unwrap();
    reduce_lane_snapshot(&mut snapshot, &make_update(delta));

    let streaming = snapshot
        .get("operation")
        .and_then(|op| op.get("streamingMessage"))
        .unwrap();
    let text = streaming
        .get("content")
        .and_then(|arr| arr.get_index(0))
        .and_then(|block| block.get("text"))
        .and_then(Value::as_str);
    assert_eq!(text, Some("Hello"));
    assert_eq!(streaming.get("usage"), Some(&parse(r#"{"output":2}"#).unwrap()));

    let whole =
        parse(r#"{"role":"assistant","content":[{"type":"text","text":"Hello, world"}]}"#).unwrap();
    let mut replace_fields =
        parse(r#"{"frame":{"type":"text_delta","contentIndex":0,"delta":", world"}}"#).unwrap();
    replace_fields
        .as_object_mut()
        .unwrap()
        .insert("message".into(), whole.clone());
    reduce_lane_snapshot(&mut snapshot, &make_update(replace_fields));
    assert_eq!(
        snapshot
            .get("operation")
            .and_then(|op| op.get("streamingMessage")),
        Some(&whole),
        "a whole message replaces the fold"
    );
}
