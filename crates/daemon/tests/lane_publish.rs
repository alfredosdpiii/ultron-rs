//! A lane publication sets the transcript aside for an event that leaves it alone (every streamed token): the lane
//! ends each event with the value a full copy-and-compare change gives, its transcript in place.

use crate::common::JsonExt;
use daemon::chord::State;
use daemon::lane::Lane;
use protocol::watch::reducer::Reduction;
use ultron_json::JsonValue as Value;

fn snapshot() -> Value {
    json!({
        "lane": "main",
        "tipId": "b",
        "operation": null,
        "transcript": [
            {"id": "a", "type": "message", "message": {"role": "user", "content": "hi"}},
            {"id": "b", "type": "message", "message": {"role": "assistant", "content": [{"type": "text", "text": "hello"}]}},
        ],
        "stats": {"messageCount": 2},
    })
}

fn streaming(text: &str) -> Value {
    json!({
        "type": "message_update", "runId": "r1", "lane": "main",
        "message": {"role": "assistant", "content": [{"type": "text", "text": text}], "stopReason": "pending"},
    })
}

#[test]
fn lane_publish_folds_like_a_full_change_and_keeps_the_transcript() {
    let lane = Lane::new(snapshot());
    let full = State::new(json!({"snapshot": snapshot(), "event": null}));
    let events = [
        json!({"type": "run_start", "runId": "r1", "startedAt": 1, "lane": "main"}),
        streaming("wor"),
        streaming("working"),
        json!({"type": "tool_start", "runId": "r1", "lane": "main", "toolCallId": "t1", "toolName": "rlm", "args": {}}),
        json!({"type": "tool_update", "runId": "r1", "lane": "main", "toolCallId": "t1", "partialResult": {"n": 1}}),
        json!({"type": "message_end", "runId": "r1", "lane": "main", "message": {"role": "assistant"}}),
        json!({"type": "entry_added", "lane": "main", "entry": {"id": "c", "type": "message", "message": {"role": "assistant"}}}),
        json!({"type": "compaction_start", "runId": "r1", "lane": "main"}),
        json!({"type": "entry_added", "lane": "main", "entry": {"id": "d", "type": "compaction", "summary": "s"}}),
        json!({"type": "run_end", "runId": "r1", "lane": "main", "status": "completed", "tipId": "d", "endedAt": 2}),
    ];
    for event in events {
        assert_eq!(lane.publish(event.clone()), None);
        full.change(|state| {
            if let Some(snap) = state.get_mut("snapshot") {
                protocol::watch::reducer::reduce_lane_snapshot(snap, &event);
            }
            state.set("event", event.clone());
        });
        assert_eq!(lane.transcript.value(), full.value(), "after {}", event.at("type"));
    }
    let ids: Vec<Value> = lane.snapshot().at("transcript")
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e.at("id").clone())
        .collect();
    assert_eq!(ids, [json!("d")]);
}

/// A change that panics while the transcript is set aside leaves it in place: the lock is recovered after the panic,
/// so a transcript left out would stay null for every later reader.
#[test]
fn lane_publish_panic_keeps_the_transcript() {
    let state = State::new(json!({"snapshot": snapshot(), "event": null}));
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        state.change_beside("/snapshot/transcript", |_| panic!("a malformed event"));
    }));
    assert!(panicked.is_err());
    assert_eq!(state.value(), json!({"snapshot": snapshot(), "event": null}));
    state.change_beside("/snapshot/transcript", |value| value.set("event", json!("next")));
    assert_eq!(
        &state.read(|value| value.at("snapshot").at("transcript").clone()),
        snapshot().at("transcript")
    );
    assert_eq!(state.read(|value| value.at("event").clone()), json!("next"));
}

/// A navigation's end cannot be folded (the reducer asks for a rebase): the lane says so and takes the session's
/// snapshot, so a client that subscribes later does not hydrate a navigation still open over the old branch. An
/// operation that opened after the navigation, and what only the events know, stay.
#[test]
fn lane_publish_rebases_on_the_session_snapshot_after_a_navigation() {
    let lane = Lane::new(snapshot());
    let start = json!({"type": "navigation_start", "runId": "n1", "lane": "main", "targetId": "a", "startedAt": 1});
    assert_eq!(lane.publish(start), None);
    lane.transcript.change(|state| {
        if let Some(snap) = state.get_mut("snapshot") {
            snap.set("queues", json!([{"kind": "steer"}]));
        }
    });
    let end = json!({"type": "navigation_end", "runId": "n1", "lane": "main", "status": "completed", "tipId": "a", "endedAt": 2});
    assert_eq!(lane.publish(end), Some(Reduction::Rebase));
    assert_eq!(lane.snapshot().at("operation").at("kind").as_str(), Some("navigation"));

    let mut fresh = snapshot();
    fresh.set("tipId", json!("a"));
    fresh.set("transcript", json!([snapshot().at("transcript").idx(0).clone()]));
    fresh.set("queues", json!([]));
    lane.rebase(fresh.clone(), &json!("n1"));
    let rebased = lane.snapshot();
    assert_eq!(rebased.at("operation"), &Value::Null);
    assert_eq!(rebased.at("tipId").as_str(), Some("a"));
    assert_eq!(rebased.at("transcript"), fresh.at("transcript"));
    assert_eq!(rebased.at("queues"), &json!([{"kind": "steer"}]));

    // A run that started before the snapshot arrived stays open.
    assert_eq!(
        lane.publish(json!({"type": "navigation_start", "runId": "n2", "lane": "main", "startedAt": 3})),
        None
    );
    assert_eq!(
        lane.publish(
            json!({"type": "navigation_end", "runId": "n2", "lane": "main", "status": "completed", "endedAt": 4})
        ),
        Some(Reduction::Rebase)
    );
    assert_eq!(
        lane.publish(json!({"type": "run_start", "runId": "r2", "lane": "main", "startedAt": 5})),
        None
    );
    lane.rebase(fresh, &json!("n2"));
    assert_eq!(lane.snapshot().at("operation").at("id").as_str(), Some("r2"));
}
