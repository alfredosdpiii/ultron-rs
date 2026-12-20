//! The worker's main lane as presentations see it: the `ultron.transcript` state `{ snapshot, event }`
//! (experimental/services/transcript-provider.ts), folded with the harness reducer (crates/harness) from the
//! lane-watch events the session actor (crates/session-core `core`) reports.

use crate::json_ext::JsonExt;
use crate::chord::State;
use protocol::watch::reducer::{Reduction, reduce_lane_snapshot};
use ultron_json::JsonValue as Value;
use std::sync::Arc;

/// The transcript service state of one lane.
pub struct Lane {
    pub transcript: Arc<State>,
}

impl Lane {
    pub fn new(snapshot: Value) -> Lane {
        Lane {
            transcript: State::with_sequence(json!({"snapshot": snapshot, "event": null}), 1),
        }
    }

    pub fn snapshot(&self) -> Value {
        self.transcript.value().at("snapshot").clone()
    }

    /// Fold one harness event into the snapshot and publish it as the current event. Only `entry_added` changes the
    /// transcript (protocol::watch::reducer): every other event leaves it aside rather than copying and comparing it.
    /// [`Reduction::Rebase`] (a navigation ended): the snapshot is stale until [`Lane::rebase`] gives it the session's.
    #[must_use]
    pub fn publish(&self, harness_event: Value) -> Option<Reduction> {
        let entry_added = harness_event.at("type").as_str() == Some("entry_added");
        let mut reduction = None;
        let fold = |state: &mut Value| {
            if let Some(snapshot) = state.get_mut("snapshot") {
                reduction = reduce_lane_snapshot(snapshot, &harness_event);
            }
            state.set("event", harness_event);
        };
        if entry_added {
            self.transcript.change(fold);
        } else {
            self.transcript.change_beside("/snapshot/transcript", fold);
        }
        reduction
    }

    /// Take the session's own lane snapshot (`fresh`, session_core `Op::LaneSnapshot`) after navigation `ended` (its
    /// operation id): its transcript, tip, configuration and stats. What only the events know stays: the queues, the
    /// fault, the last result, and an operation that opened since; the navigation itself is over.
    pub fn rebase(&self, fresh: Value, ended: &Value) {
        self.transcript.change(|state| {
            let current = state
                .get_mut("snapshot")
                .map(JsonExt::take_value)
                .unwrap_or(Value::Null);
            let mut snapshot = fresh;
            for key in ["queues", "faulted", "lastResult"] {
                if let Some(value) = current.get(key) {
                    snapshot.set(key, value.clone());
                }
            }
            let op = match current.get("operation") {
                Some(operation) if !operation.is_null() && operation.at("id") != ended => operation.clone(),
                _ => Value::Null,
            };
            snapshot.set("operation", op);
            state.set("snapshot", snapshot);
        });
    }
}
