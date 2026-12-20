//! Lane-watch events: what a session's lane publishes to its watchers (the TUI, the RPC stream,
//! herdr, the daemon's lane replica), one JSON object per event tagged by `type`.
//!
//! Field order is the order the worker writes. A field a watcher may not get from another
//! producer reads as its default.

use ultron_json::{JsonDecode, JsonEncode, JsonValue as Value};

mod codec;
pub mod reducer;
pub mod stream_fold;

/// A queue a message can join while a run streams (`steer`, `followUp`, `nextRun`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum QueueKind {
    Steer,
    /// Held until the next run starts: the run in progress never takes it, and the next run's
    /// admission places it before its prompt.
    NextRun,
    /// Also what a kind this build does not know reads as.
    #[default]
    FollowUp,
}

impl QueueKind {
    pub fn name(self) -> &'static str {
        match self {
            QueueKind::Steer => "steer",
            QueueKind::FollowUp => "followUp",
            QueueKind::NextRun => "nextRun",
        }
    }

    pub fn parse(name: &str) -> Option<QueueKind> {
        match name {
            "steer" => Some(QueueKind::Steer),
            "followUp" => Some(QueueKind::FollowUp),
            "nextRun" => Some(QueueKind::NextRun),
            _ => None,
        }
    }
}

/// How a run, a compaction or a navigation ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Ended {
    Completed,
    Failed,
    Aborted,
    /// An automatic compaction a hook declined (it trimmed the context instead).
    Declined,
    #[default]
    Unknown,
}

impl Ended {
    pub fn name(self) -> &'static str {
        match self {
            Ended::Completed => "completed",
            Ended::Failed => "failed",
            Ended::Aborted => "aborted",
            Ended::Declined => "declined",
            Ended::Unknown => "unknown",
        }
    }
}

/// Why something failed (`{code?, message}`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Failure {
    pub code: Option<String>,
    pub message: String,
}

/// One item of a [`WatchEvent::QueueUpdate`]: a queued message, or a host item shown as
/// `<customType>`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct QueueItem {
    /// `message`, or a host item's own type.
    pub item: String,
    pub kind: QueueKind,
    pub entry_id: String,
    pub message: Option<Value>,
    pub custom_type: Option<String>,
}

/// One lane-watch event.
#[derive(Clone, Debug, PartialEq)]
pub enum WatchEvent {
    RunStart {
        run_id: String,
        started_at: i64,
        lane: String,
    },
    RunEnd {
        lane: String,
        run_id: String,
        status: Ended,
        /// A failed run's error (`code: run_failed`).
        error: Option<Failure>,
        from_tip_id: Option<String>,
        tip_id: Option<String>,
        ended_at: i64,
    },
    /// A message started: the run's assistant answer or tool result, or a message outside a run.
    MessageStart {
        run_id: Option<String>,
        lane: String,
        message: Value,
    },
    /// The streaming assistant message changed: the provider frame and usage so far.
    MessageUpdate {
        run_id: Option<String>,
        lane: String,
        frame: Value,
        usage: Value,
        message: Option<Value>,
    },
    MessageEnd {
        run_id: Option<String>,
        lane: String,
        message: Value,
    },
    ToolStart {
        run_id: Option<String>,
        lane: String,
        tool_call_id: String,
        tool_name: String,
        args: Value,
    },
    ToolUpdate {
        run_id: Option<String>,
        lane: String,
        tool_call_id: String,
        tool_name: String,
        args: Value,
        partial_result: Value,
    },
    ToolEnd {
        run_id: Option<String>,
        lane: String,
        tool_call_id: String,
        tool_name: String,
        result: Value,
        is_error: bool,
    },
    /// The queued items now.
    QueueUpdate {
        lane: String,
        queues: Vec<QueueItem>,
    },
    /// The session's name now (`None`: cleared).
    SessionName {
        lane: String,
        name: Option<String>,
    },
    /// AgentSession `setSessionName`.
    SessionInfoChanged {
        lane: String,
        name: Option<String>,
    },
    /// A journal entry joined the session.
    EntryAdded {
        lane: String,
        entry: Value,
    },
    /// A usage row, with the lane's totals after it.
    Usage {
        lane: String,
        row: Value,
        totals: Value,
    },
    /// A generation's request failed and is retried after `delay_ms`.
    RetryScheduled {
        lane: String,
        run_id: Option<String>,
        step: String,
        attempt: u64,
        max_attempts: u64,
        delay_ms: u64,
        not_before: i64,
        error_message: String,
    },
    /// The retry wait ended: the step's next attempt starts.
    RetryStart {
        lane: String,
        run_id: Option<String>,
        step: String,
        attempt: u64,
    },
    /// A retried request's retries ended; `final_error` when the last attempt failed too.
    RetryEnd {
        lane: String,
        run_id: Option<String>,
        step: String,
        attempt: u64,
        success: bool,
        final_error: Option<String>,
    },
    /// A chunk of a user `!` command's output.
    BashExecutionUpdate {
        lane: String,
        id: Option<String>,
        delta: String,
    },
    /// A lane setting changed (`thinkingLevel`).
    ConfigUpdate {
        lane: String,
        property: String,
        value: Value,
    },
    /// A compaction's or branch summary's request failed and is retried.
    SummarizationRetryScheduled {
        lane: String,
        attempt: u64,
        max_attempts: u64,
        delay_ms: u64,
        error_message: String,
    },
    /// The summary's retry starts.
    SummarizationRetryAttemptStart {
        lane: String,
        source: String,
        reason: Option<String>,
    },
    /// The summary's retries ended.
    SummarizationRetryFinished {
        lane: String,
    },
    /// A compaction started.
    CompactionStart {
        lane: String,
        run_id: Option<String>,
        reason: String,
    },
    CompactionEnd {
        lane: String,
        run_id: Option<String>,
        reason: String,
        status: Ended,
        error: Option<Failure>,
    },
    /// A tree navigation started (`target_id`: the entry, `None`: the root).
    NavigationStart {
        lane: String,
        run_id: String,
        target_id: Option<String>,
        started_at: i64,
    },
    NavigationEnd {
        lane: String,
        run_id: String,
        status: Ended,
        error: Option<Failure>,
        from_tip_id: Option<String>,
        tip_id: Option<String>,
        ended_at: i64,
    },
    /// Whether detached work of the session is active.
    Activity {
        lane: String,
        active: bool,
    },
}

impl WatchEvent {
    /// The event a lane-watch JSON object is; `None` for one of a type this build does not know
    /// (or a malformed one).
    pub fn decode(event: &Value) -> Option<WatchEvent> {
        WatchEvent::from_json(event).ok()
    }

    /// The event as it goes on the wire.
    pub fn to_value(&self) -> Value {
        self.to_json()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ultron_json::{json_object, parse};

    #[test]
    fn watch_event_codec_round_trips() {
        let run_end = WatchEvent::RunEnd {
            lane: "main".into(),
            run_id: "r1".into(),
            status: Ended::Failed,
            error: Some(Failure {
                code: Some("run_failed".into()),
                message: "boom".into(),
            }),
            from_tip_id: None,
            tip_id: Some("e1".into()),
            ended_at: 42,
        };
        let encoded = run_end.to_value();
        assert_eq!(encoded.get("type").and_then(Value::as_str), Some("run_end"));
        assert!(encoded.get("fromTipId").is_some_and(Value::is_null));
        assert_eq!(WatchEvent::decode(&encoded), Some(run_end));

        let unknown_kind = parse(r#"{"type":"queue_update","queues":[{"kind":"futureKind"}]}"#).unwrap();
        let decoded = WatchEvent::decode(&unknown_kind).expect("decodes unknown queue kind");
        match decoded {
            WatchEvent::QueueUpdate { lane, queues } => {
                assert_eq!(lane, "");
                assert_eq!(queues.len(), 1);
                assert_eq!(queues[0].kind, QueueKind::FollowUp);
            }
            other => panic!("unexpected variant: {other:?}"),
        }

        let unknown_event = json_object!("type" => "future_event_type");
        assert_eq!(WatchEvent::decode(&unknown_event), None);
    }
}
