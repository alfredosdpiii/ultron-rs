//! Completion events (the dispatcher's delivery rules): every case of
//! packages/coding-agent/test/ultron-async-events.test.ts, against a fake lane that follows the harness's queue
//! semantics as the TypeScript one does: a steer is consumed by a running run or left in the inbox once the run has
//! ended, `cancel_queued` reports which, and an abort drops queued steers. `drain` delivers at once where the
//! TypeScript test waits out the coalescing window.

use serde_json::{Value, json};
use session_core::async_events::{
    Accepted, Cancelled, Chains, DEFAULT_MAX_EVENT_RUNS, Delivery, Dispatcher, DispatcherOptions, EventLanes,
    Execution, RUNTIME_EVENT_MESSAGE_TYPE, RuntimeEvent, async_events_enabled, default_mask, max_event_runs_from_env,
    runtime_event_text,
};
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const HANG: Duration = Duration::from_secs(120);

#[derive(Default)]
struct LaneState {
    current: Option<String>,
    /// entry id -> (kind, message), in insertion order.
    inbox: Vec<(String, &'static str, Value)>,
    consumed: Vec<String>,
    runs: Vec<(String, Value)>,
    next: usize,
    /// The lane runs another operation (a compaction, a navigation): events wait and are retried.
    other: bool,
    refuse_accept: Option<String>,
}

#[derive(Default)]
struct Fake {
    lanes: Mutex<HashMap<String, LaneState>>,
    aliases: Mutex<HashMap<String, String>>,
    /// Told each time the dispatcher finds a lane busy with another operation.
    busy: Mutex<Option<Sender<()>>>,
}

impl Fake {
    fn with<T>(&self, lane: &str, f: impl FnOnce(&mut LaneState) -> T) -> T {
        let mut lanes = self.lanes.lock().unwrap();
        f(lanes.entry(lane.to_string()).or_default())
    }

    /// Start a run of `lane` by hand (a user prompt); its operation id.
    fn start(&self, lane: &str, message: Value) -> String {
        self.with(lane, |state| {
            state.next += 1;
            let id = format!("run-{lane}-{}", state.next);
            state.current = Some(id.clone());
            state.runs.push((id.clone(), message));
            id
        })
    }

    /// The running run places every queued steer at its boundary.
    fn boundary(&self, lane: &str) {
        self.with(lane, |state| {
            let steers: Vec<String> = state
                .inbox
                .iter()
                .filter(|(_, kind, _)| *kind == "steer")
                .map(|(id, _, _)| id.clone())
                .collect();
            state.inbox.retain(|(_, kind, _)| *kind != "steer");
            state.consumed.extend(steers);
        });
    }

    /// End the current run; an abort drops queued steers, as the harness does. Emits `run_end`.
    fn end(&self, lane: &str, aborted: bool, dispatcher: &Dispatcher) {
        let run = self.with(lane, |state| {
            if aborted {
                state.inbox.retain(|(_, kind, _)| *kind != "steer");
            }
            state.current.take().unwrap_or_else(|| "none".into())
        });
        dispatcher.run_ended(lane, &run, aborted);
    }

    fn queued(&self, lane: &str, kind: &str) -> Vec<String> {
        self.queued_messages(lane, kind).iter().map(text).collect()
    }

    fn queued_messages(&self, lane: &str, kind: &str) -> Vec<Value> {
        self.with(lane, |state| {
            state
                .inbox
                .iter()
                .filter(|(_, k, _)| *k == kind)
                .map(|(_, _, m)| m.clone())
                .collect()
        })
    }

    fn runs(&self, lane: &str) -> Vec<(String, String)> {
        self.with(lane, |state| {
            state.runs.iter().map(|(id, m)| (id.clone(), text(m))).collect()
        })
    }

    fn inbox_len(&self, lane: &str) -> usize {
        self.with(lane, |state| state.inbox.len())
    }
}

impl EventLanes for Fake {
    fn execution(&self, lane: &str) -> Execution {
        let execution = self.with(lane, |state| {
            if state.other {
                Execution::Other
            } else if state.current.is_some() {
                Execution::Run
            } else {
                Execution::Idle
            }
        });
        if matches!(execution, Execution::Other)
            && let Some(busy) = self.busy.lock().unwrap().as_ref()
        {
            let _ = busy.send(());
        }
        execution
    }

    fn accept(&self, lane: &str, message: &Value, root: &str) -> Accepted {
        if let Some(reason) = self.with(lane, |state| state.refuse_accept.clone()) {
            return Accepted::Refused(reason);
        }
        if self.with(lane, |state| state.current.is_some()) {
            return Accepted::Busy;
        }
        let id = self.start(lane, message.clone());
        self.aliases.lock().unwrap().insert(id.clone(), root.to_string());
        Accepted::Run(id)
    }

    fn steer(&self, lane: &str, message: &Value) -> Result<String, String> {
        Ok(self.with(lane, |state| {
            state.next += 1;
            let entry = format!("e{}", state.next);
            state.inbox.push((entry.clone(), "steer", message.clone()));
            entry
        }))
    }

    fn next_run(&self, lane: &str, message: &Value) -> Result<String, String> {
        Ok(self.with(lane, |state| {
            state.next += 1;
            let entry = format!("e{}", state.next);
            state.inbox.push((entry.clone(), "nextRun", message.clone()));
            entry
        }))
    }

    fn cancel_queued(&self, lane: &str, entry: &str) -> Result<Cancelled, String> {
        Ok(self.with(lane, |state| {
            if let Some(index) = state.inbox.iter().position(|(id, _, _)| id == entry) {
                state.inbox.remove(index);
                Cancelled::Cancelled
            } else if state.consumed.iter().any(|id| id == entry) {
                Cancelled::AlreadyConsumed
            } else {
                Cancelled::NotFound
            }
        }))
    }
}

fn text(message: &Value) -> String {
    message["content"].as_str().unwrap_or_default().to_string()
}

struct Setup {
    fake: Arc<Fake>,
    dispatcher: Arc<Dispatcher>,
    aborted: Arc<Mutex<Vec<String>>>,
    deliveries: Arc<Mutex<Vec<String>>>,
    messages: Arc<Mutex<Vec<Value>>>,
    /// One message per delivery, sent as the dispatcher delivers.
    delivered: Receiver<()>,
}

impl Setup {
    /// Waits for the next delivery, then for the dispatcher to finish it (its `drain` runs after the delivery).
    fn wait_delivery(&self) {
        self.delivered.recv_timeout(HANG).expect("the dispatcher delivered");
        self.dispatcher.drain();
    }
}

fn setup(configure: impl FnOnce(&mut DispatcherOptions)) -> Setup {
    let fake = Arc::new(Fake::default());
    let aliases = fake.clone();
    let mut options = DispatcherOptions::new(Arc::new(move |run: &str| {
        aliases
            .aliases
            .lock()
            .unwrap()
            .get(run)
            .cloned()
            .unwrap_or_else(|| format!("turn:{run}"))
    }));
    options.coalesce = Duration::from_millis(30);
    let aborted = Arc::new(Mutex::new(Vec::new()));
    let seen = aborted.clone();
    options.on_root_aborted = Some(Arc::new(move |root: &str| seen.lock().unwrap().push(root.to_string())));
    let deliveries = Arc::new(Mutex::new(Vec::new()));
    let messages = Arc::new(Mutex::new(Vec::new()));
    let (log, kept) = (deliveries.clone(), messages.clone());
    let (delivering, delivered) = channel();
    options.on_delivery = Some(Arc::new(move |delivery: &Delivery| {
        let _ = delivering.send(());
        log.lock().unwrap().push(format!(
            "{}:{}",
            delivery.mode,
            delivery.reason.clone().unwrap_or_default()
        ));
        kept.lock()
            .unwrap()
            .push(json!(delivery.events.iter().map(|e| e.id.clone()).collect::<Vec<_>>()));
    }));
    configure(&mut options);
    let dispatcher = Dispatcher::new(options, fake.clone());
    Setup {
        fake,
        dispatcher,
        aborted,
        deliveries,
        messages,
        delivered,
    }
}

fn event(id: &str) -> RuntimeEvent {
    RuntimeEvent {
        kind: "job_done".into(),
        id: id.into(),
        status: "completed".into(),
        summary: format!("exit 0; {id} passed"),
        fetch: format!("await rlm.job(\"{id}\")"),
        lane: "main".into(),
        root_id: Some("turn:user-1".into()),
    }
}

#[test]
fn session_core_async_events_an_idle_root_is_reinvoked_once_per_coalesced_batch_charged_to_its_root() {
    let s = setup(|_| {});
    s.dispatcher.publish(event("job-a"));
    s.dispatcher.publish(RuntimeEvent {
        kind: "child_done".into(),
        fetch: "await rlm.collect([\"t1\"])".into(),
        ..event("job-b")
    });
    s.dispatcher.publish(event("job-c"));
    s.dispatcher.drain();
    let runs = s.fake.runs("main");
    assert_eq!(runs.len(), 1);
    let message = s.fake.with("main", |state| state.runs[0].1.clone());
    assert_eq!(message["role"], "custom");
    assert_eq!(message["customType"], RUNTIME_EVENT_MESSAGE_TYPE);
    assert_eq!(message["display"], true);
    assert_eq!(runs[0].1.split('\n').count(), 3);
    assert!(
        runs[0]
            .1
            .contains("<runtime_event kind=\"job_done\" id=\"job-a\" status=\"completed\""),
        "{}",
        runs[0].1
    );
    assert_eq!(s.fake.aliases.lock().unwrap()[&runs[0].0], "turn:user-1");
    s.fake.end("main", false, &s.dispatcher);
    // A later completion is its own batch and its own run, still charged to the same root.
    s.dispatcher.publish(event("job-d"));
    s.dispatcher.drain();
    let runs = s.fake.runs("main");
    assert_eq!(runs.len(), 2);
    assert_eq!(s.fake.aliases.lock().unwrap()[&runs[1].0], "turn:user-1");
}

/// An event that finds the lane busy with another operation waits to be retried, and is counted pending all the
/// while: the session's activity check reads the count, and a worker with no client retires when it is 0, which
/// dropped the event before it was ever delivered.
#[test]
fn session_core_async_events_an_event_waiting_for_a_retry_still_counts_as_pending() {
    let s = setup(|options| options.retry_after = Duration::from_millis(50));
    let (busy, found_busy) = channel();
    *s.fake.busy.lock().unwrap() = Some(busy);
    s.fake.with("main", |state| state.other = true);
    s.dispatcher.publish(event("job-a"));
    s.dispatcher.drain();
    assert!(s.fake.runs("main").is_empty());
    assert_eq!(s.dispatcher.pending_for("main"), 1);
    // A retry finds the lane busy again: the event is still pending once that attempt is over.
    for attempt in ["the first", "a retried"] {
        found_busy
            .recv_timeout(HANG)
            .unwrap_or_else(|_| panic!("{attempt} attempt"));
    }
    s.dispatcher.drain();
    assert!(s.fake.runs("main").is_empty());
    assert_eq!(s.dispatcher.pending_for("main"), 1);
    s.fake.with("main", |state| state.other = false);
    s.wait_delivery();
    assert_eq!(s.fake.runs("main").len(), 1);
    assert_eq!(s.dispatcher.pending_for("main"), 0);
}

#[test]
fn session_core_async_events_coalesce_within_the_window_without_a_drain() {
    let s = setup(|options| options.coalesce = Duration::from_millis(200));
    s.dispatcher.publish(event("job-a"));
    s.dispatcher.publish(event("job-b"));
    assert_eq!(s.dispatcher.pending_for("main"), 2);
    s.wait_delivery();
    assert_eq!(s.dispatcher.pending_for("main"), 0);
    assert_eq!(s.fake.runs("main").len(), 1);
    assert_eq!(s.fake.runs("main")[0].1.split('\n').count(), 2);
}

#[test]
fn session_core_async_events_a_mid_turn_event_is_steered_to_the_next_boundary_and_never_starts_a_second_run() {
    let s = setup(|_| {});
    s.fake.start("main", json!({"role": "user", "content": "work"}));
    s.dispatcher.publish(event("job-a"));
    s.dispatcher.drain();
    assert_eq!(s.fake.queued("main", "steer").len(), 1);
    assert_eq!(s.dispatcher.pending_for("main"), 1);
    s.fake.boundary("main");
    s.fake.end("main", false, &s.dispatcher);
    s.dispatcher.drain();
    assert_eq!(s.fake.runs("main").len(), 1);
    assert_eq!(s.fake.inbox_len("main"), 0);
    assert_eq!(s.dispatcher.pending_for("main"), 0);
}

#[test]
fn session_core_async_events_an_unconsumed_steer_is_taken_back_and_reinvokes_the_idle_root() {
    let s = setup(|_| {});
    s.fake.start("main", json!({"role": "user", "content": "work"}));
    s.dispatcher.publish(event("job-a"));
    s.dispatcher.drain();
    s.fake.end("main", false, &s.dispatcher);
    s.dispatcher.drain();
    assert_eq!(s.fake.inbox_len("main"), 0);
    let runs = s.fake.runs("main");
    assert_eq!(runs.len(), 2);
    assert!(runs[1].1.contains("id=\"job-a\""), "{}", runs[1].1);
}

#[test]
fn session_core_async_events_turn_budget_cost_cap_and_chain_cap_turn_reinvocation_into_quiet_delivery() {
    let refused = setup(|options| {
        options.refuse = Some(Arc::new(|_: &str| {
            Some("Usage turn limit reached for root turn:user-1".into())
        }));
    });
    refused.dispatcher.publish(event("job-a"));
    refused.dispatcher.drain();
    assert!(refused.fake.runs("main").is_empty());
    assert_eq!(refused.fake.queued("main", "nextRun").len(), 1);

    let capped = setup(|options| options.max_runs = 1);
    capped.dispatcher.publish(event("job-a"));
    capped.dispatcher.drain();
    capped.fake.end("main", false, &capped.dispatcher);
    capped.dispatcher.publish(event("job-b"));
    capped.dispatcher.drain();
    assert_eq!(capped.fake.runs("main").len(), 1);
    assert_eq!(capped.fake.queued("main", "nextRun").len(), 1);
    assert_eq!(
        *capped.deliveries.lock().unwrap(),
        [
            "run:",
            "nextRun:1 of 1 automatic runs used for turn:user-1; send a message to continue or raise ULTRON_ASYNC_EVENTS_MAX_RUNS"
        ]
    );
}

#[test]
fn session_core_async_events_after_an_abort_the_root_never_restarts_and_later_completions_wait_quietly() {
    let s = setup(|_| {});
    let run = s.fake.start("main", json!({"role": "user", "content": "work"}));
    let root = format!("turn:{run}");
    // A child's completion is steered into the run, then the user presses Esc: the harness drops the steer.
    s.dispatcher.publish(RuntimeEvent {
        kind: "child_done".into(),
        root_id: Some(root.clone()),
        ..event("t1")
    });
    s.dispatcher.publish(RuntimeEvent {
        status: "cancelled".into(),
        root_id: Some(root.clone()),
        ..event("job-x")
    });
    s.dispatcher.drain();
    assert_eq!(s.fake.queued("main", "steer").len(), 1);
    s.fake.end("main", true, &s.dispatcher);
    s.dispatcher.drain();
    assert_eq!(s.aborted.lock().unwrap().as_slice(), std::slice::from_ref(&root));
    assert!(s.dispatcher.root_aborted(Some(&root)));
    // No new run; the child's result waits for the next user turn, the cancelled job is not announced.
    assert_eq!(s.fake.runs("main").len(), 1);
    let waiting = s.fake.queued("main", "nextRun");
    assert_eq!(waiting.len(), 1);
    assert!(waiting[0].contains("id=\"t1\""), "{}", waiting[0]);
    assert!(!waiting[0].contains("job-x"), "{}", waiting[0]);
    s.dispatcher.publish(RuntimeEvent {
        kind: "task_done".into(),
        root_id: Some(root),
        ..event("t2")
    });
    s.dispatcher.drain();
    assert_eq!(s.fake.runs("main").len(), 1);
    assert_eq!(s.fake.queued("main", "nextRun").len(), 2);
}

/// What delivery remembers is saved after each change and given to the next worker's dispatcher (a hand-over, a
/// restart): an aborted root's late completion does not wake the model there, and a chain's automatic-run budget
/// is not reset.
#[test]
fn session_core_async_events_aborted_roots_and_chain_budgets_survive_the_worker() {
    let saved = Arc::new(Mutex::new(Chains::default()));
    let keep = saved.clone();
    let first = setup(|options| {
        options.max_runs = 1;
        options.save_chains = Some(Arc::new(move |chains: &Chains| *keep.lock().unwrap() = chains.clone()));
    });
    // Chain `turn:user-1` uses its one automatic run.
    first.dispatcher.publish(event("job-a"));
    first.dispatcher.drain();
    assert_eq!(first.fake.runs("main").len(), 1);
    first.fake.end("main", false, &first.dispatcher);
    // The user's next turn is aborted.
    let run = first.fake.start("main", json!({"role": "user", "content": "work"}));
    let aborted = format!("turn:{run}");
    first.fake.end("main", true, &first.dispatcher);
    first.dispatcher.drain();
    first.dispatcher.close();
    let chains = saved.lock().unwrap().clone();
    assert_eq!(chains.aborted.iter().collect::<Vec<_>>(), [&aborted]);
    assert_eq!(chains.runs.get("turn:user-1"), Some(&1));
    // The stored value reads back the same.
    assert_eq!(Chains::from_value(Some(&chains.to_value())), chains);

    let next = setup(|options| {
        options.max_runs = 1;
        options.chains = chains;
    });
    assert!(next.dispatcher.root_aborted(Some(&aborted)));
    next.dispatcher.publish(RuntimeEvent {
        kind: "task_done".into(),
        root_id: Some(aborted),
        ..event("t1")
    });
    next.dispatcher.drain();
    next.dispatcher.publish(event("job-b"));
    next.dispatcher.drain();
    assert!(next.fake.runs("main").is_empty(), "no completion woke the model");
    assert_eq!(
        *next.deliveries.lock().unwrap(),
        [
            "nextRun:the root turn was aborted",
            "nextRun:1 of 1 automatic runs used for turn:user-1; send a message to continue or raise ULTRON_ASYNC_EVENTS_MAX_RUNS"
        ]
    );
}

#[test]
fn session_core_async_events_childrens_events_go_to_their_own_lane_steered_when_running_never_reinvoked() {
    let s = setup(|_| {});
    let child = "ultron.rlm-child.t1";
    s.dispatcher.publish(RuntimeEvent {
        lane: child.into(),
        ..event("job-c1")
    });
    s.dispatcher.drain();
    assert!(s.fake.runs(child).is_empty());
    assert_eq!(s.fake.queued(child, "nextRun").len(), 1);
    s.fake.start(child, json!({"role": "user", "content": "child work"}));
    s.dispatcher.publish(RuntimeEvent {
        lane: child.into(),
        ..event("job-c2")
    });
    s.dispatcher.drain();
    assert_eq!(s.fake.queued(child, "steer").len(), 1);
    assert!(s.fake.runs("main").is_empty());
    assert_eq!(s.fake.inbox_len("main"), 0);
}

#[test]
fn session_core_async_events_off_disables_events() {
    let s = setup(|options| options.enabled = async_events_enabled(Some("off")));
    s.dispatcher.publish(event("job-a"));
    s.dispatcher.drain();
    assert!(s.fake.runs("main").is_empty());
    assert_eq!(s.fake.inbox_len("main"), 0);
    assert!(s.messages.lock().unwrap().is_empty());
    assert!(async_events_enabled(None));
    assert!(async_events_enabled(Some("on")));
    assert!(!async_events_enabled(Some(" No ")));
    assert_eq!(max_event_runs_from_env(Some("3")), 3);
    assert_eq!(max_event_runs_from_env(Some("x")), 256);
    assert_eq!(max_event_runs_from_env(None), 256);
}

#[test]
fn session_core_async_events_the_event_text_is_one_bounded_escaped_line_per_completion() {
    let line = runtime_event_text(
        &[RuntimeEvent {
            summary: format!("a \"quoted\" <b>\n{}", "x".repeat(1000)),
            ..event("job-a")
        }],
        &default_mask(),
    );
    let head =
        "<runtime_event kind=\"job_done\" id=\"job-a\" status=\"completed\" summary=\"a &quot;quoted&quot; &lt;b&gt; ";
    let tail = "…\" fetch=\"await rlm.job(&quot;job-a&quot;)\" />";
    assert!(line.starts_with(head) && line.ends_with(tail), "{line}");
    let xs = &line[head.len()..line.len() - tail.len()];
    assert!(!xs.is_empty() && xs.chars().all(|c| c == 'x'), "{line}");
    assert!(line.chars().count() < 400);
}

#[test]
fn session_core_async_events_default_max_runs_is_256_and_allows_more_than_16_sequential_wakes() {
    assert_eq!(DEFAULT_MAX_EVENT_RUNS, 256, "default chain wake cap should be 256");
    assert_eq!(max_event_runs_from_env(None), 256, "unset env should default to 256");
    assert_eq!(
        max_event_runs_from_env(Some("x")),
        256,
        "invalid env should default to 256"
    );
    let s = setup(|_| {});
    for i in 1..=17 {
        s.dispatcher.publish(event(&format!("job-{i}")));
        s.dispatcher.drain();
        assert_eq!(
            s.fake.runs("main").len(),
            i,
            "wake {i} should start an automatic run under the default cap"
        );
        s.fake.end("main", false, &s.dispatcher);
    }
}

#[test]
fn session_core_async_events_main_lane_refusal_and_accept_refusal_surface_visible_reason_while_child_lane_stays_quiet()
{
    let accept_refused = setup(|_| {});
    accept_refused.fake.with("main", |state| {
        state.refuse_accept = Some("provider auth missing".into());
    });
    accept_refused.dispatcher.publish(event("job-auth"));
    accept_refused.dispatcher.drain();
    let msgs = accept_refused.fake.queued_messages("main", "nextRun");
    assert_eq!(msgs.len(), 1, "refused accept should fall back to nextRun");
    assert_eq!(
        msgs[0]["details"]["refusalReason"],
        json!("provider auth missing"),
        "details.refusalReason should preserve Accepted::Refused error"
    );
    assert!(
        text(&msgs[0]).contains("\n[automatic wake paused: provider auth missing]"),
        "main nextRun content should append visible wake-paused notice: {}",
        text(&msgs[0])
    );
    assert_eq!(
        *accept_refused.deliveries.lock().unwrap(),
        ["nextRun:provider auth missing"],
        "on_delivery should receive Accepted::Refused reason"
    );

    let capped = setup(|options| options.max_runs = 1);
    capped.dispatcher.publish(event("job-1"));
    capped.dispatcher.drain();
    capped.fake.end("main", false, &capped.dispatcher);
    capped.dispatcher.publish(event("job-2"));
    capped.dispatcher.drain();
    let expected_reason =
        "1 of 1 automatic runs used for turn:user-1; send a message to continue or raise ULTRON_ASYNC_EVENTS_MAX_RUNS";
    let capped_msgs = capped.fake.queued_messages("main", "nextRun");
    assert_eq!(capped_msgs.len(), 1, "capped wake should land in nextRun");
    assert_eq!(
        capped_msgs[0]["details"]["refusalReason"],
        json!(expected_reason),
        "capped main nextRun should record actionable refusalReason"
    );
    assert!(
        text(&capped_msgs[0]).contains(&format!("\n[automatic wake paused: {expected_reason}]")),
        "capped main nextRun content should show actionable wake-paused notice: {}",
        text(&capped_msgs[0])
    );

    let child = setup(|_| {});
    let child_lane = "ultron.rlm-child.t1";
    child.dispatcher.publish(RuntimeEvent {
        lane: child_lane.into(),
        ..event("job-child")
    });
    child.dispatcher.drain();
    let child_msgs = child.fake.queued_messages(child_lane, "nextRun");
    assert_eq!(child_msgs.len(), 1, "child lane completion should land in nextRun");
    assert!(
        child_msgs[0]["details"].get("refusalReason").is_none(),
        "child lane nextRun must not attach main-lane refusalReason: {}",
        child_msgs[0]
    );
    assert!(
        !text(&child_msgs[0]).contains("[automatic wake paused:"),
        "child lane nextRun must not append wake-paused banner: {}",
        text(&child_msgs[0])
    );
}
