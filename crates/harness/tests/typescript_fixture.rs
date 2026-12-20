//! Replays crates/harness/fixtures/task-store.json, recorded from the TypeScript task journal
//! (packages/coding-agent/src/ultron/rlm/task-store.ts) by fixtures/generate.mjs: every operation's value or
//! error message and the stored document after it must match.

use crate::support::JsonAt;
use kernel::store::DocumentStore;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use harness::task_store::{TaskJournal, TaskState, task_fingerprint};
use ultron_json::JsonValue as Value;

#[derive(Default)]
struct Shared {
    value: Option<Value>,
    fail_writes: bool,
    fail_read: bool,
}

#[derive(Clone, Default)]
struct MemoryStore(Arc<Mutex<Shared>>);

impl DocumentStore for MemoryStore {
    fn read(&self) -> Result<Option<Value>, String> {
        let shared = self.0.lock().unwrap();
        if shared.fail_read {
            return Err("read failed".into());
        }
        Ok(shared.value.clone())
    }

    fn write(&self, document: &Value) -> Result<(), String> {
        let mut shared = self.0.lock().unwrap();
        if shared.fail_writes {
            return Err("write failed".into());
        }
        shared.value = Some(document.clone());
        Ok(())
    }
}

fn fixture() -> Value {
    ultron_json::parse(include_str!("../fixtures/task-store.json")).unwrap()
}

fn open(store: &MemoryStore, ids: &Arc<Mutex<VecDeque<String>>>) -> TaskJournal<MemoryStore> {
    let ids = ids.clone();
    TaskJournal::with_id_source(
        store.clone(),
        Box::new(move || ids.lock().unwrap().pop_front().expect("recorded id")),
    )
}

fn outcome<T>(
    result: Result<T, harness::task_store::TaskStoreError>,
    ok: impl FnOnce(T) -> Value,
) -> Value {
    match result {
        Ok(value) => json!({ "ok": ok(value) }),
        Err(error) => json!({ "error": error.to_string() }),
    }
}

fn resolve_id(minted: &[String], value: &Value) -> String {
    let text = value.as_str().unwrap();
    match text.strip_prefix('$') {
        Some(index) => minted[index.parse::<usize>().unwrap()].clone(),
        None => text.into(),
    }
}

fn run_cycle(journal: &mut TaskJournal<MemoryStore>, count: u64) -> Value {
    let fingerprint = "a".repeat(64);
    for index in 0..count {
        let key = format!("request-{index}");
        let (task, _) = journal.admit("identity@1", &fingerprint, &key, None).unwrap();
        journal
            .transition(&task.id, TaskState::Running, None)
            .unwrap();

        if index + 1 < count {
            let done = json!({ "status": "succeeded", "verification": "unverified" });
            journal
                .transition(&task.id, TaskState::Completed, Some(done))
                .unwrap();
        }
    }
    json!({ "ok": null })
}

fn replay_step(
    store: &MemoryStore,
    ids: &Arc<Mutex<VecDeque<String>>>,
    minted: &[String],
    journal: &mut TaskJournal<MemoryStore>,
    step: &Value,
) -> Value {
    match step.at("op").as_str().unwrap() {
        "seed" => {
            store.0.lock().unwrap().value = Some(step.at("value").clone());
            json!({ "ok": null })
        }
        "open" => {
            *journal = open(store, ids);
            json!({ "ok": null })
        }
        "failWrites" => {
            store.0.lock().unwrap().fail_writes = step.at("on").as_bool().unwrap();
            json!({ "ok": null })
        }
        "failRead" => {
            store.0.lock().unwrap().fail_read = step.at("on").as_bool().unwrap();
            json!({ "ok": null })
        }
        "ready" => outcome(journal.ready(), |()| Value::Null),

        "list" => outcome(journal.list(), |tasks| {
            let items = tasks
                .iter()
                .map(harness::task_store::Task::to_json)
                .collect();
            Value::Array(items)
        }),

        "count" => outcome(journal.list(), |tasks| json!(tasks.len())),

        "admit" => {
            let parent = step.get("parentId").map(|v| resolve_id(minted, v));
            let result = journal.admit(
                step.at("definition").as_str().unwrap(),
                step.at("fingerprint").as_str().unwrap(),
                step.at("key").as_str().unwrap(),
                parent.as_deref(),
            );
            outcome(result, |(task, created)| {
                json!({ "task": task.to_json(), "created": created })
            })
        }

        "transition" => {
            let state = TaskState::parse(step.at("state").as_str().unwrap()).unwrap();
            let id = resolve_id(minted, step.at("id"));
            let result = journal.transition(&id, state, step.get("result").cloned());
            outcome(result, |task| task.to_json())
        }

        "cycle" => run_cycle(journal, step.at("count").as_u64().unwrap()),
        other => panic!("unknown op {other}"),
    }
}

fn replay(name: &str, scenario: &Value) {
    let minted: Vec<String> = scenario
        .at("ids")
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().into())
        .collect();
    let ids = Arc::new(Mutex::new(minted.iter().cloned().collect::<VecDeque<_>>()));
    let store = MemoryStore::default();
    let mut journal = open(&store, &ids);

    for (index, step) in scenario.at("steps").as_array().unwrap().iter().enumerate() {
        let got = replay_step(&store, &ids, &minted, &mut journal, step);
        assert_eq!(
            &got,
            step.at("outcome"),
            "{name} step {index} ({}) outcome",
            step.at("op")
        );

        let stored = store.0.lock().unwrap().value.clone().unwrap_or(Value::Null);
        assert_eq!(
            &stored,
            step.at("stored"),
            "{name} step {index} ({}) stored document",
            step.at("op")
        );
    }
}

#[test]
fn replays_typescript_scenarios() {
    let fixture = fixture();
    let scenarios = fixture.at("scenarios").as_object().unwrap();
    assert!(scenarios.len() >= 30);
    for (name, scenario) in scenarios {
        replay(name, scenario);
    }
}

/// `JSON.stringify({ n: 12345678901234567890 })` is `{"n":12345678901234567000}` in node: an integer beyond 2^53
/// prints as the double it parses to, so the fingerprint hashes that text, not the integer's digits.
#[test]
fn fingerprint_rounds_large_integers() {
    let big: Value = ultron_json::parse(r#"{"n":12345678901234567890}"#).unwrap();
    assert_eq!(
        task_fingerprint(&big),
        jsrt::hash::sha256_hex(r#"{"n":12345678901234567000}"#)
    );
}

#[test]
fn fingerprints_match_typescript() {
    for case in fixture().at("fingerprints").as_array().unwrap() {
        assert_eq!(
            task_fingerprint(case.at("input")),
            case.at("hash").as_str().unwrap(),
            "{}",
            case.at("input")
        );
    }
}
