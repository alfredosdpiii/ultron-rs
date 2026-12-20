//! Durable work in kernel-apis: the next fire time a reopened schedules module derives from its durable fields, and
//! the session goal reconciled with a task journal on reopen (every journal state a goal job can be in), plus the
//! ticker on a manual clock. Kill/reopen evidence over real processes is in crates/acceptance/tests/a23_durable_work.rs.

use crate::common;
use crate::common::JsonExt;

use common::fixed;
use kernel::store::{DocumentStore, MemoryDocumentStore};
use kernel_apis::goal::{GoalCheckResult, GoalDriver, GoalJobs, HOST_CLOSED, JobState};
use kernel_apis::schedules::next_fire_at;
use kernel_apis::{ManualTickClock, ScheduleTicker, SchedulesModule, TaskHost};
use std::collections::HashMap;
use std::sync::mpsc;
use std::time::Duration;
use ultron_json::JsonValue;

/// Hang guard of every wait (never a timing expectation).
const HANG: Duration = Duration::from_secs(120);
use std::sync::{Arc, Mutex};

fn schedule(extra: JsonValue) -> JsonValue {
    let mut out = json!({"id": "schedule-1", "state": "active", "start_at": 10_000, "every_ms": 1000,
        "last_slot": null, "pending_slot": null, "goal_id": null});
    for (key, value) in extra.as_object().unwrap() {
        out.set(key, value.clone());
    }
    out
}

#[test]
fn next_fire_follows_durable_fields() {
    let none: &[JsonValue] = &[];
    assert_eq!(next_fire_at(&schedule(json!({})), none), Some(10_000));
    assert_eq!(
        next_fire_at(&schedule(json!({"last_slot": 0})), none),
        Some(11_000)
    );
    assert_eq!(
        next_fire_at(&schedule(json!({"last_slot": 5})), none),
        Some(16_000)
    );
    assert_eq!(
        next_fire_at(&schedule(json!({"last_slot": 5, "pending_slot": 5})), none),
        Some(i64::MIN)
    );
    assert_eq!(
        next_fire_at(&schedule(json!({"state": "paused"})), none),
        None
    );
    assert_eq!(
        next_fire_at(&schedule(json!({"state": "completed"})), none),
        None
    );
    let goals = [
        json!({"id": "goal-a", "state": "active"}),
        json!({"id": "goal-p", "state": "paused"}),
    ];
    assert_eq!(
        next_fire_at(&schedule(json!({"goal_id": "goal-a"})), &goals),
        Some(10_000)
    );
    assert_eq!(
        next_fire_at(
            &schedule(json!({"goal_id": "goal-p", "pending_slot": 0})),
            &goals
        ),
        None
    );
    assert_eq!(
        next_fire_at(&schedule(json!({"goal_id": "goal-gone"})), &goals),
        None
    );
}

/// A task host whose spawns are idempotent by key and complete at once.
#[derive(Default)]
struct Journal {
    tasks: Mutex<Vec<JsonValue>>,
}

impl TaskHost for Journal {
    fn caller_task_id(&self, _: &str) -> Option<String> {
        None
    }
    fn task_lane(&self, _: &str) -> Option<String> {
        None
    }
    fn strategy(&self, _: &str) -> Result<String, String> {
        Ok("deterministic".into())
    }
    fn tasks(&self) -> Result<Vec<JsonValue>, String> {
        Ok(jsrt::sync::lock(&self.tasks).clone())
    }
    fn spawn(&self, request: &JsonValue, _: Option<&str>) -> Result<JsonValue, String> {
        let mut tasks = jsrt::sync::lock(&self.tasks);
        if let Some(task) = tasks.iter().find(|t| t.at("key") == request.at("key")) {
            return Ok(task.clone());
        }
        let task =
            json!({"id": format!("task-{}", tasks.len() + 1), "key": request.at("key")});
        tasks.push(task.clone());
        Ok(task)
    }
    fn result(&self, _: &str) -> Result<JsonValue, String> {
        Ok(json!({"status": "succeeded", "value": null}))
    }
    fn cancel(&self, _: &str, _: &str) -> Result<JsonValue, String> {
        Ok(json!({}))
    }
    fn steer(&self, _: &str, _: &str) -> Result<bool, String> {
        Ok(false)
    }
    fn now(&self) -> i64 {
        0
    }
}

#[test]
fn ticker_fires_and_recomputes() {
    let store: Arc<MemoryDocumentStore> = Arc::default();
    let clock = ManualTickClock::new(10_000);
    let journal = Arc::new(Journal::default());
    let open = || {
        let module = Arc::new(SchedulesModule::new(store.clone(), Some(clock.as_clock())));
        module.start(journal.as_ref()).unwrap();
        let (reports, ticks) = mpsc::channel();
        let reports = Mutex::new(reports);
        let ticker = ScheduleTicker::start(
            module.clone(),
            journal.clone(),
            clock.clone(),
            Some(Arc::new(move |report: &Result<JsonValue, String>| {
                let _ = jsrt::sync::lock(&reports).send(report.clone().unwrap());
            })),
        );
        (module, ticker, ticks)
    };
    let (module, ticker, ticks) = open();
    let created = module
        .handle(
            "schedules.create",
            json!({"definition": "identity@1", "input": {}, "every_ms": 1000, "max_runs": 3})
                .as_object()
                .unwrap(),
            None,
            journal.as_ref(),
        )
        .unwrap();
    let id = created.at("id").clone();
    assert_eq!(
        ticks.recv_timeout(HANG).unwrap(),
        json!({"fired": [{"schedule_id": id, "slot": 0, "task_id": "task-1", "skipped": 0}], "failed": []})
    );
    assert_eq!(module.next_fire().unwrap(), Some(11_000));
    ticker.close();
    assert!(ticks.recv().is_err());

    // Reopened 2.5 slots later: the missed slots coalesce into one run, fired without a request.
    clock.set(12_500);
    let (module, ticker, ticks) = open();
    assert_eq!(
        ticks.recv_timeout(HANG).unwrap(),
        json!({"fired": [{"schedule_id": id, "slot": 2, "task_id": "task-2", "skipped": 1}], "failed": []})
    );
    clock.set(13_000);
    ticker.wake();
    assert_eq!(
        ticks
            .recv_timeout(HANG)
            .unwrap()
            .at("fired")
            .idx(0)
            .at("slot")
            .as_i64(),
        Some(3)
    );
    // max_runs reached: completed, nothing more is due.
    assert_eq!(module.next_fire().unwrap(), None);
    ticker.close();
    let keys: Vec<JsonValue> = journal
        .tasks()
        .unwrap()
        .iter()
        .map(|t| t.at("key").clone())
        .collect();
    let id = id.as_str().unwrap();
    assert_eq!(
        keys,
        [0, 2, 3].map(|slot| json!(format!("schedule:{id}:{slot}")))
    );
}

/// GoalJobs over a scripted journal: task id → its state, key → task id; every start and stop is logged.
#[derive(Default)]
struct Jobs {
    journal: Option<Mutex<HashMap<String, JobState>>>,
    keys: Mutex<HashMap<String, String>>,
    log: Mutex<Vec<JsonValue>>,
}

impl Jobs {
    fn with_journal(states: &[(&str, JobState)], keys: &[(&str, &str)]) -> Arc<Jobs> {
        Arc::new(Jobs {
            journal: Some(Mutex::new(
                states
                    .iter()
                    .map(|(id, s)| (id.to_string(), s.clone()))
                    .collect(),
            )),
            keys: Mutex::new(
                keys.iter()
                    .map(|(k, id)| (k.to_string(), id.to_string()))
                    .collect(),
            ),
            log: Mutex::default(),
        })
    }
    fn log(&self) -> Vec<JsonValue> {
        jsrt::sync::lock(&self.log).clone()
    }
}

impl GoalJobs for Jobs {
    fn run_check(&self, _: &str, _: u64) -> Result<GoalCheckResult, String> {
        Ok(GoalCheckResult {
            exit_code: Some(1),
            timed_out: false,
            output: "1 failed".into(),
        })
    }
    fn start_job(&self, _: &str, key: &str, _: &str) -> Result<String, String> {
        jsrt::sync::lock(&self.log).push(json!(["start", key]));
        Ok(format!("job-{key}"))
    }
    fn stop_job(&self, task_id: &str, reason: &str) -> Result<(), String> {
        jsrt::sync::lock(&self.log).push(json!(["stop", task_id, reason]));
        Ok(())
    }
    fn lane_of_job(&self, _: &str) -> Option<String> {
        None
    }
    fn job_state(&self, task_id: &str) -> Option<JobState> {
        let journal = jsrt::sync::lock(self.journal.as_ref()?);
        journal.get(task_id).cloned()
    }
    fn job_with_key(&self, key: &str) -> Option<String> {
        jsrt::sync::lock(&self.keys).get(key).cloned()
    }
}

fn saved_goal(extra: JsonValue) -> Arc<MemoryDocumentStore> {
    let mut goal = json!({
        "id": "goal-0000abcd", "revision": 1, "objective": "ship it", "check": null, "status": "active",
        "reason": null, "job": "task-1", "runs": 1, "checks": 3, "stuck": 2, "last_signature": "x",
        "run_progress": false, "last_check": null, "last_answer": null, "created_at": 1, "updated_at": 1,
        "completion": null,
    });
    for (key, value) in extra.as_object().unwrap() {
        goal.set(key, value.clone());
    }
    Arc::new(MemoryDocumentStore::new(Some(
        json!({"version": 1, "goal": goal}),
    )))
}

fn recover(store: Arc<MemoryDocumentStore>, jobs: Arc<Jobs>) -> JsonValue {
    let driver = GoalDriver::new(store.clone(), jobs, fixed(5));
    let goal = driver.recover().unwrap().unwrap();
    // What recovery found is durable.
    if goal.at("status").as_str() == Some("active") {
        assert_eq!(store.read().unwrap().unwrap().at("goal"), &goal);
    }
    goal
}

fn pick(goal: &JsonValue, keys: &[&str]) -> JsonValue {
    JsonValue::Object(
        keys.iter()
            .map(|k| (k.to_string(), goal.at(k).clone()))
            .collect(),
    )
}

const FIELDS: &[&str] = &[
    "status",
    "reason",
    "job",
    "runs",
    "checks",
    "stuck",
    "last_answer",
];

#[test]
fn goal_recovery_reconciles_journal() {
    // Still running under this worker: kept as is.
    let jobs = Jobs::with_journal(&[("task-1", JobState::Running)], &[]);
    let goal = recover(saved_goal(json!({})), jobs.clone());
    assert_eq!(
        pick(&goal, FIELDS),
        json!({
            "status": "active",
            "reason": null,
            "job": "task-1",
            "runs": 1,
            "checks": 3,
            "stuck": 2,
            "last_answer": null,
        })
    );
    assert_eq!(jobs.log(), Vec::<JsonValue>::new());

    // Interrupted by the restart, or stopped because its host closed: the next run starts; checks are kept.
    let interrupted_msg = concat!(
        "The previous run was interrupted when Ultron restarted; ",
        "continue from the goal's state and the files."
    );
    for result in [
        json!({"status": "interrupted", "error": "Owner ended; automatic replay is disabled"}),
        json!({"status": "cancelled", "error": HOST_CLOSED}),
    ] {
        let jobs = Jobs::with_journal(&[("task-1", JobState::Ended(result))], &[]);
        let goal = recover(saved_goal(json!({})), jobs.clone());
        assert_eq!(
            pick(&goal, FIELDS),
            json!({
                "status": "active",
                "reason": null,
                "job": "job-goal-0000abcd:2",
                "runs": 2,
                "checks": 3,
                "stuck": 2,
                "last_answer": interrupted_msg,
            })
        );
        assert_eq!(jobs.log(), vec![json!(["start", "goal-0000abcd:2"])]);
    }

    // Ended on its own while no worker ran: settled as task_ended would have (no progress: paused).
    let jobs = Jobs::with_journal(
        &[(
            "task-1",
            JobState::Ended(json!({"status": "succeeded", "value": "gave up"})),
        )],
        &[],
    );
    let goal = recover(saved_goal(json!({})), jobs);
    assert_eq!(
        pick(&goal, FIELDS),
        json!({
            "status": "paused",
            "reason": "the goal job ended without progress; /goal resume continues",
            "job": null,
            "runs": 1,
            "checks": 3,
            "stuck": 2,
            "last_answer": "gave up",
        })
    );

    // With progress, recovery starts the next run.
    let jobs = Jobs::with_journal(
        &[(
            "task-1",
            JobState::Ended(json!({"status": "failed", "error": "boom"})),
        )],
        &[],
    );
    let goal = recover(saved_goal(json!({"run_progress": true})), jobs);
    assert_eq!(
        pick(&goal, &["status", "job", "runs", "last_answer"]),
        json!({"status": "active", "job": "job-goal-0000abcd:2", "runs": 2, "last_answer": "boom"})
    );

    // The run was written but its task not recorded: the admitted task is adopted, not started again.
    let jobs = Jobs::with_journal(
        &[("task-9", JobState::Running)],
        &[("goal-0000abcd:2", "task-9")],
    );
    let goal = recover(saved_goal(json!({"job": null, "runs": 2})), jobs.clone());
    assert_eq!(
        pick(&goal, &["status", "job", "runs"]),
        json!({"status": "active", "job": "task-9", "runs": 2})
    );
    assert_eq!(jobs.log(), Vec::<JsonValue>::new());

    // Without prior admission, recovery starts the run.
    let jobs = Jobs::with_journal(&[], &[]);
    let goal = recover(saved_goal(json!({"job": null, "runs": 2})), jobs);
    assert_eq!(
        pick(&goal, &["status", "job", "runs"]),
        json!({"status": "active", "job": "job-goal-0000abcd:3", "runs": 3})
    );

    // A goal that is not active runs nothing.
    let jobs = Jobs::with_journal(
        &[("task-1", JobState::Ended(json!({"status": "interrupted"})))],
        &[],
    );
    let goal = recover(
        saved_goal(
            json!({"status": "paused", "reason": "paused by you; /goal resume continues"}),
        ),
        jobs.clone(),
    );
    assert_eq!(
        pick(&goal, &["status", "job", "runs"]),
        json!({"status": "paused", "job": "task-1", "runs": 1})
    );
    assert_eq!(jobs.log(), Vec::<JsonValue>::new());

    // Without a task journal: TypeScript's behavior, the goal pauses.
    let goal = recover(saved_goal(json!({})), Arc::new(Jobs::default()));
    assert_eq!(
        pick(&goal, &["status", "reason", "job"]),
        json!({
            "status": "paused",
            "reason": "Ultron restarted while the goal job ran; /goal resume continues",
            "job": null,
        })
    );
}

/// The run is written before its task is admitted: the document holds `runs` with no job while the start is in
/// flight, so a reopen finds the admitted task by `<goal id>:<runs>`.
#[test]
fn goal_writes_run_before_admitting() {
    struct Watching {
        store: Arc<MemoryDocumentStore>,
        seen: Mutex<Option<JsonValue>>,
    }
    impl GoalJobs for Watching {
        fn run_check(&self, _: &str, _: u64) -> Result<GoalCheckResult, String> {
            Err("unused".into())
        }
        fn start_job(&self, _: &str, key: &str, _: &str) -> Result<String, String> {
            let goal = self.store.read().unwrap().unwrap().at("goal").clone();
            *jsrt::sync::lock(&self.seen) =
                Some(json!({"key": key, "runs": goal.at("runs"), "job": goal.at("job")}));
            Ok("task-1".into())
        }
        fn stop_job(&self, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn lane_of_job(&self, _: &str) -> Option<String> {
            None
        }
    }
    let store: Arc<MemoryDocumentStore> = Arc::default();
    let jobs = Arc::new(Watching {
        store: store.clone(),
        seen: Mutex::default(),
    });
    let driver = GoalDriver::new(store.clone(), jobs.clone(), fixed(5));
    driver.command("ship it").unwrap();
    let id = driver
        .get()
        .unwrap()
        .unwrap()
        .at("id")
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        jsrt::sync::lock(&jobs.seen).clone().unwrap(),
        json!({"key": format!("{id}:1"), "runs": 1, "job": null})
    );
    assert_eq!(
        store.read().unwrap().unwrap().at("goal").at("job").as_str(),
        Some("task-1")
    );
}

/// Every committed change calls the change hook (the ticker's wake-up), so a new or resumed schedule is seen without
/// waiting for a timeout; a rejected request commits nothing and calls nothing.
#[test]
fn schedule_changes_wake_ticker() {
    let journal = Journal::default();
    let module = SchedulesModule::new(
        Arc::new(MemoryDocumentStore::default()),
        Some(fixed(10_000)),
    );
    let calls = Arc::new(Mutex::new(0));
    let counted = calls.clone();
    module.on_change(Some(Arc::new(move || *jsrt::sync::lock(&counted) += 1)));
    let call = |kind: &str, payload: JsonValue| {
        module.handle(kind, payload.as_object().unwrap(), None, &journal)
    };
    let created = call(
        "schedules.create",
        json!({"definition": "identity@1", "input": {}, "every_ms": 1000}),
    )
    .unwrap();
    assert_eq!(*jsrt::sync::lock(&calls), 1);
    call("schedules.pause", json!({"id": created.at("id")})).unwrap();
    call("schedules.resume", json!({"id": created.at("id")})).unwrap();
    assert_eq!(*jsrt::sync::lock(&calls), 3);
    assert!(call("schedules.create", json!({"every_ms": 0})).is_err());
    assert_eq!(*jsrt::sync::lock(&calls), 3);
    module.on_change(None);
    call("schedules.delete", json!({"id": created.at("id")})).unwrap();
    assert_eq!(*jsrt::sync::lock(&calls), 3);
}
