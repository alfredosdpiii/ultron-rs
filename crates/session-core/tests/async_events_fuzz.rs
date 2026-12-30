//! Unit tests for `Dispatcher::on_new_root` + `job_stalled` delivery, and a deterministic stateful property fuzzer
//! (>= 50 seeds, >= 10,000 randomized operations) verifying wake/cap/reset/abort/compaction-retry/refusal invariants.

use serde_json::Value;
use session_core::async_events::{
    Accepted, Cancelled, Chains, Delivery, Dispatcher, DispatcherOptions, EventLanes, Execution, RuntimeEvent,
};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MAIN: &str = "main";
const CHILD: &str = "ultron.rlm-child.c1";

struct LaneState {
    current: Option<String>,
    inbox: Vec<(String, &'static str, Value)>,
    consumed: Vec<String>,
    runs: Vec<(String, String, Value)>,
    next: usize,
    other: bool,
    last_execution: Execution,
    refuse_accept: Option<String>,
}

impl Default for LaneState {
    fn default() -> Self {
        LaneState {
            current: None,
            inbox: Vec::new(),
            consumed: Vec::new(),
            runs: Vec::new(),
            next: 0,
            other: false,
            last_execution: Execution::Idle,
            refuse_accept: None,
        }
    }
}

#[derive(Default)]
struct ModelLanes {
    lanes: Mutex<HashMap<String, LaneState>>,
    aliases: Mutex<HashMap<String, String>>,
    accept_calls_while_other: Mutex<usize>,
}

impl ModelLanes {
    fn with<T>(&self, lane: &str, f: impl FnOnce(&mut LaneState) -> T) -> T {
        let mut lanes = self.lanes.lock().unwrap();
        f(lanes.entry(lane.to_string()).or_default())
    }

    fn start_manual(&self, lane: &str, root: &str) -> String {
        self.with(lane, |state| {
            state.next += 1;
            let id = format!("manual-{lane}-{}", state.next);
            state.current = Some(id.clone());
            self.aliases.lock().unwrap().insert(id.clone(), root.to_string());
            id
        })
    }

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

    fn end_run(&self, lane: &str, aborted: bool, dispatcher: &Dispatcher) -> Option<String> {
        let run = self.with(lane, |state| {
            if aborted {
                state.inbox.retain(|(_, kind, _)| *kind != "steer");
            }
            state.current.take()
        })?;
        dispatcher.run_ended(lane, &run, aborted);
        Some(run)
    }

    fn take_next_runs(&self, lane: &str) -> Vec<Value> {
        self.with(lane, |state| {
            let mut kept = Vec::new();
            let mut next_runs = Vec::new();
            for item in std::mem::take(&mut state.inbox) {
                if item.1 == "nextRun" {
                    next_runs.push(item.2);
                } else {
                    kept.push(item);
                }
            }
            state.inbox = kept;
            next_runs
        })
    }

    fn take_auto_runs(&self, lane: &str) -> Vec<(String, String, Value)> {
        self.with(lane, |state| std::mem::take(&mut state.runs))
    }
}

impl EventLanes for ModelLanes {
    fn execution(&self, lane: &str) -> Execution {
        self.with(lane, |state| {
            let execution = if state.other {
                Execution::Other
            } else if state.current.is_some() {
                Execution::Run
            } else {
                Execution::Idle
            };
            state.last_execution = execution;
            execution
        })
    }

    fn accept(&self, lane: &str, message: &Value, root: &str) -> Accepted {
        let (was_other, refuse, busy) = self.with(lane, |state| {
            (
                state.last_execution == Execution::Other,
                state.refuse_accept.clone(),
                state.current.is_some(),
            )
        });
        if was_other {
            *self.accept_calls_while_other.lock().unwrap() += 1;
        }
        if let Some(err) = refuse {
            return Accepted::Refused(err);
        }
        if busy {
            return Accepted::Busy;
        }
        let id = self.with(lane, |state| {
            state.next += 1;
            let id = format!("auto-{lane}-{}", state.next);
            state.current = Some(id.clone());
            state.runs.push((id.clone(), root.to_string(), message.clone()));
            id
        });
        self.aliases.lock().unwrap().insert(id.clone(), root.to_string());
        Accepted::Run(id)
    }

    fn steer(&self, lane: &str, message: &Value) -> Result<String, String> {
        Ok(self.with(lane, |state| {
            state.next += 1;
            let entry = format!("s-{}", state.next);
            state.inbox.push((entry.clone(), "steer", message.clone()));
            entry
        }))
    }

    fn next_run(&self, lane: &str, message: &Value) -> Result<String, String> {
        Ok(self.with(lane, |state| {
            state.next += 1;
            let entry = format!("n-{}", state.next);
            state.inbox.push((entry.clone(), "nextRun", message.clone()));
            entry
        }))
    }

    fn cancel_queued(&self, lane: &str, entry: &str) -> Result<Cancelled, String> {
        Ok(self.with(lane, |state| {
            if let Some(idx) = state.inbox.iter().position(|(id, _, _)| id == entry) {
                state.inbox.remove(idx);
                Cancelled::Cancelled
            } else if state.consumed.iter().any(|id| id == entry) {
                Cancelled::AlreadyConsumed
            } else {
                Cancelled::NotFound
            }
        }))
    }
}

struct Harness {
    lanes: Arc<ModelLanes>,
    dispatcher: Arc<Dispatcher>,
    saved: Arc<Mutex<Chains>>,
    deliveries: Arc<Mutex<Vec<Delivery>>>,
    budget_refusal: Arc<Mutex<Option<String>>>,
}

fn build_harness(max_runs: usize) -> Harness {
    let lanes = Arc::new(ModelLanes::default());
    let aliases = lanes.clone();
    let saved = Arc::new(Mutex::new(Chains::default()));
    let keep = saved.clone();
    let deliveries: Arc<Mutex<Vec<Delivery>>> = Arc::default();
    let seen = deliveries.clone();
    let budget_refusal: Arc<Mutex<Option<String>>> = Arc::default();
    let refuse_ref = budget_refusal.clone();

    let mut options = DispatcherOptions::new(Arc::new(move |run: &str| {
        aliases
            .aliases
            .lock()
            .unwrap()
            .get(run)
            .cloned()
            .unwrap_or_else(|| format!("turn:{run}"))
    }));
    options.coalesce = Duration::ZERO;
    options.retry_after = Duration::from_millis(1);
    options.max_runs = max_runs;
    options.save_chains = Some(Arc::new(move |chains: &Chains| *keep.lock().unwrap() = chains.clone()));
    options.on_delivery = Some(Arc::new(move |delivery: &Delivery| {
        seen.lock().unwrap().push(delivery.clone());
    }));
    options.refuse = Some(Arc::new(move |_| refuse_ref.lock().unwrap().clone()));
    let dispatcher = Dispatcher::new(options, lanes.clone());
    Harness {
        lanes,
        dispatcher,
        saved,
        deliveries,
        budget_refusal,
    }
}

fn runtime_event(kind: &str, id: &str, lane: &str, root: Option<&str>) -> RuntimeEvent {
    RuntimeEvent {
        kind: kind.into(),
        id: id.into(),
        status: if kind == "job_stalled" { "running" } else { "completed" }.into(),
        summary: format!("{kind} {id}"),
        fetch: format!("await rlm.job(\"{id}\")"),
        lane: lane.into(),
        root_id: root.map(str::to_string),
    }
}

#[test]
fn session_core_async_events_on_new_root_resets_chains_keeps_aborted_and_handles_job_stalled() {
    let h = build_harness(1);

    h.dispatcher
        .publish(runtime_event("job_stalled", "job-1", MAIN, Some("turn:r1")));
    h.dispatcher.drain();
    assert_eq!(
        h.lanes.take_auto_runs(MAIN).len(),
        1,
        "job_stalled should wake idle main"
    );
    h.lanes.end_run(MAIN, false, &h.dispatcher);

    let _ = h.lanes.start_manual(MAIN, "turn:aborted");
    h.lanes.end_run(MAIN, true, &h.dispatcher);
    h.dispatcher.drain();
    assert!(h.dispatcher.root_aborted(Some("turn:aborted")));

    h.dispatcher.on_new_root();
    h.dispatcher.drain();
    let chains = h.saved.lock().unwrap().clone();
    assert!(chains.runs.is_empty(), "on_new_root must clear chainRuns: {chains:?}");
    assert!(
        chains.aborted.contains("turn:aborted"),
        "on_new_root must never clear abortedRoots: {chains:?}"
    );

    h.dispatcher
        .publish(runtime_event("job_done", "job-2", MAIN, Some("turn:r1")));
    h.dispatcher.drain();
    assert_eq!(h.lanes.take_auto_runs(MAIN).len(), 1, "reset root r1 may wake again");
    h.lanes.end_run(MAIN, false, &h.dispatcher);

    h.dispatcher
        .publish(runtime_event("job_stalled", "job-aborted", MAIN, Some("turn:aborted")));
    h.dispatcher.drain();
    assert!(
        h.lanes.take_auto_runs(MAIN).is_empty(),
        "aborted root must stay blocked"
    );
    let aborted_msgs = h.lanes.take_next_runs(MAIN);
    assert_eq!(aborted_msgs.len(), 1);
    assert_eq!(aborted_msgs[0]["details"]["refusalReason"], "the root turn was aborted");

    *h.budget_refusal.lock().unwrap() = Some("budget spent".into());
    h.dispatcher.on_new_root();
    h.dispatcher
        .publish(runtime_event("job_stalled", "job-budget", MAIN, Some("turn:r2")));
    h.dispatcher.drain();
    assert!(
        h.lanes.take_auto_runs(MAIN).is_empty(),
        "budget refusal must block job_stalled"
    );
    let budget_msgs = h.lanes.take_next_runs(MAIN);
    assert_eq!(budget_msgs.len(), 1);
    assert_eq!(budget_msgs[0]["details"]["refusalReason"], "budget spent");
    assert!(
        budget_msgs[0]["content"]
            .as_str()
            .unwrap_or_default()
            .contains("\n[automatic wake paused: budget spent]")
    );
}

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }
}

fn assert_step_invariants(
    h: &Harness,
    seed: u64,
    step: usize,
    max_runs: usize,
    aborted_roots: &HashSet<String>,
    runs_since_reset: &mut HashMap<String, usize>,
) {
    for (_, root, _) in h.lanes.take_auto_runs(MAIN) {
        assert!(
            !aborted_roots.contains(&root),
            "seed {seed} step {step}: aborted root {root} must never wake"
        );
        let count = runs_since_reset.entry(root.clone()).or_default();
        *count += 1;
        assert!(
            *count <= max_runs,
            "seed {seed} step {step}: root {root} exceeded max_runs ({count} > {max_runs})"
        );
    }
    assert!(
        h.lanes.take_auto_runs(CHILD).is_empty(),
        "seed {seed} step {step}: child lane must never start automatic runs"
    );
    for msg in h.lanes.take_next_runs(MAIN) {
        let reason = msg["details"]["refusalReason"]
            .as_str()
            .unwrap_or_else(|| panic!("seed {seed} step {step}: silent main nextRun without refusalReason: {msg}"));
        let content = msg["content"].as_str().unwrap_or_default();
        assert!(
            content.contains(&format!("\n[automatic wake paused: {reason}]")),
            "seed {seed} step {step}: main nextRun missing visible banner for {reason:?}: {content}"
        );
    }
    for msg in h.lanes.take_next_runs(CHILD) {
        assert!(
            msg["details"].get("refusalReason").is_none(),
            "seed {seed} step {step}: child nextRun must not attach refusalReason: {msg}"
        );
        assert!(
            !msg["content"]
                .as_str()
                .unwrap_or_default()
                .contains("[automatic wake paused:"),
            "seed {seed} step {step}: child nextRun must not append wake-paused banner: {msg}"
        );
    }
    for delivery in std::mem::take(&mut *h.deliveries.lock().unwrap()) {
        if delivery.lane == MAIN && delivery.mode == "nextRun" {
            assert!(
                delivery.reason.is_some(),
                "seed {seed} step {step}: main nextRun delivery must always carry a reason"
            );
        }
    }
    for root in aborted_roots {
        assert!(
            h.dispatcher.root_aborted(Some(root)),
            "seed {seed} step {step}: aborted root {root} lost from dispatcher"
        );
    }
}

fn run_fuzz_step(
    h: &Harness,
    rng: &mut Rng,
    seed: u64,
    step: usize,
    aborted_roots: &mut HashSet<String>,
    runs_since_reset: &mut HashMap<String, usize>,
) {
    const ROOTS: [Option<&str>; 4] = [Some("turn:r0"), Some("turn:r1"), Some("turn:r2"), None];
    const KINDS: [&str; 3] = ["job_done", "child_done", "job_stalled"];
    match rng.range(10) {
        0..=2 => {
            let lane = if rng.range(4) == 0 { CHILD } else { MAIN };
            let kind = KINDS[rng.range(KINDS.len())];
            let root = ROOTS[rng.range(ROOTS.len())];
            h.dispatcher
                .publish(runtime_event(kind, &format!("ev-{seed}-{step}"), lane, root));
        }
        3 => {
            let lane = if rng.range(3) == 0 { CHILD } else { MAIN };
            let root = format!("turn:r{}", rng.range(3));
            if h.lanes.with(lane, |state| state.current.is_none() && !state.other) {
                h.lanes.start_manual(lane, &root);
            }
        }
        4 => h.lanes.boundary(if rng.range(3) == 0 { CHILD } else { MAIN }),
        5 => {
            let lane = if rng.range(3) == 0 { CHILD } else { MAIN };
            let aborted = rng.range(4) == 0;
            if let Some(run_id) = h.lanes.end_run(lane, aborted, &h.dispatcher)
                && lane == MAIN
                && aborted
            {
                let root = h
                    .lanes
                    .aliases
                    .lock()
                    .unwrap()
                    .get(&run_id)
                    .cloned()
                    .unwrap_or_else(|| format!("turn:{run_id}"));
                aborted_roots.insert(root);
            }
        }
        6 => {
            h.dispatcher.on_new_root();
            h.dispatcher.drain();
            runs_since_reset.clear();
        }
        7 => {
            let other = rng.range(2) == 0;
            h.lanes.with(MAIN, |state| state.other = other);
        }
        8 => {
            let err = (rng.range(2) == 0).then(|| format!("accept-refused-{step}"));
            h.lanes.with(MAIN, |state| state.refuse_accept = err);
            *h.budget_refusal.lock().unwrap() = (rng.range(3) == 0).then(|| format!("budget-{step}"));
        }
        _ => h.dispatcher.drain(),
    }
}

fn verify_seed(seed: u64, ops: usize) {
    let mut rng = Rng(seed.wrapping_add(0x9E37_79B9_7F4A_7C15));
    let max_runs = 1 + rng.range(4);
    let h = build_harness(max_runs);
    let mut aborted_roots: HashSet<String> = HashSet::new();
    let mut runs_since_reset: HashMap<String, usize> = HashMap::new();

    for step in 0..ops {
        run_fuzz_step(&h, &mut rng, seed, step, &mut aborted_roots, &mut runs_since_reset);
        h.dispatcher.drain();
        assert_step_invariants(&h, seed, step, max_runs, &aborted_roots, &mut runs_since_reset);
    }

    h.lanes.with(MAIN, |state| {
        state.other = false;
        state.refuse_accept = None;
    });
    *h.budget_refusal.lock().unwrap() = None;
    let _ = h.lanes.end_run(MAIN, false, &h.dispatcher);
    let _ = h.lanes.end_run(CHILD, false, &h.dispatcher);
    h.dispatcher.drain();
    assert_eq!(
        *h.lanes.accept_calls_while_other.lock().unwrap(),
        0,
        "seed {seed}: accept must never be called while Execution::Other is active"
    );
    let chains = h.saved.lock().unwrap().clone();
    for root in &aborted_roots {
        assert!(
            chains.aborted.contains(root),
            "seed {seed}: persisted chains missing aborted root {root}"
        );
    }
    h.dispatcher.close();
}

#[test]
fn session_core_async_events_stateful_property_fuzzer_50_seeds_10000_ops() {
    for seed in 0..60u64 {
        verify_seed(seed, 200);
    }
}
