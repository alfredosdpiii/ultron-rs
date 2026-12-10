//! Replays fixtures/memory-journal.json (generate-memory-journal.mjs): the TS NativeMemoryService reopened over a
//! journal it wrote and over corrupted variants. The Rust service must list the same operations (interrupted ones
//! settled as interrupted/unknown with OWNER_ENDED), refuse the same documents with the same error, and leave the
//! store holding the same document.

use crate::common;

use common::normalize;
use kernel::Signal;
use kernel::store::{DocumentStore, MemoryDocumentStore};
use kernel_apis::memory::MemoryBackend;
use kernel_apis::{MemoryService, worker_gate};
use serde_json::{Map, Value, json};
use std::path::Path;
use std::sync::Arc;

struct Bank;

impl MemoryBackend for Bank {
    fn namespace(&self) -> String {
        "fake://bank".into()
    }
    fn scope_tags(&self) -> Map<String, Value> {
        json!({"session": ["ultron:session:s1"], "project": ["ultron:project:p1"]})
            .as_object()
            .unwrap()
            .clone()
    }
    fn recall(&self, _: &Value, _: &Signal) -> Result<Value, String> {
        Err("unused".into())
    }
    fn retain(&self, _: &Value, _: &Signal) -> Result<Value, String> {
        Err("unused".into())
    }
    fn get(&self, _: &str, _: &Signal) -> Result<Value, String> {
        Err("unused".into())
    }
    fn delete(&self, _: &str, _: &Signal) -> Result<Value, String> {
        Err("unused".into())
    }
    fn operation(&self, _: &str, _: &Signal) -> Result<Value, String> {
        Err("unused".into())
    }
}

#[test]
fn kernel_apis_memory_journal_reopen_matches_typescript() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/memory-journal.json");
    let fixture: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    for case in fixture["cases"].as_array().unwrap() {
        let store = Arc::new(MemoryDocumentStore::new(Some(case["input"].clone())));
        let service = MemoryService::new(store.clone(), Arc::new(Bank), worker_gate()).unwrap();
        let mut produced = match service.list() {
            Ok(list) => json!({"ok": list}),
            Err(error) => json!({"error": error.to_string()}),
        };
        produced["stored"] = store.read().unwrap().unwrap_or(Value::Null);
        let produced: Value = serde_json::from_str(&normalize(&jsrt::json::stringify(&produced), "\u{0}")).unwrap();
        let mut actual = json!({"name": case["name"], "input": case["input"]});
        for (key, value) in produced.as_object().unwrap() {
            actual[key] = value.clone();
        }
        assert_eq!(actual, *case, "{}", case["name"]);
    }
}

/// A bank whose namespace and session scope tag are given.
struct Tagged(&'static str, &'static str);

impl MemoryBackend for Tagged {
    fn namespace(&self) -> String {
        self.0.into()
    }
    fn scope_tags(&self) -> Map<String, Value> {
        json!({"session": [self.1]}).as_object().unwrap().clone()
    }
    fn recall(&self, _: &Value, _: &Signal) -> Result<Value, String> {
        Err("unused".into())
    }
    fn retain(&self, _: &Value, _: &Signal) -> Result<Value, String> {
        Err("unused".into())
    }
    fn get(&self, _: &str, _: &Signal) -> Result<Value, String> {
        Err("unused".into())
    }
    fn delete(&self, _: &str, _: &Signal) -> Result<Value, String> {
        Err("unused".into())
    }
    fn operation(&self, _: &str, _: &Signal) -> Result<Value, String> {
        Err("unused".into())
    }
}

#[test]
fn kernel_apis_memory_scope_tags_and_namespace_use_javascript_whitespace() {
    // D-W1: JavaScript's `\s` and `trim` leave U+0085 alone (`/^session:[^\s:][^\s]*$/.test("session:s\u0085")` is
    // true and `"\u0085".trim()` is not blank in node).
    let open = |namespace, tag| {
        let store = Arc::new(MemoryDocumentStore::new(None));
        MemoryService::new(store, Arc::new(Tagged(namespace, tag)), worker_gate())
            .err()
            .map(|e| e.code.as_str())
    };
    assert_eq!(open("fake://bank", "ultron:session:s\u{85}1"), None);
    assert_eq!(open("\u{85}", "ultron:session:s1"), None);
    assert_eq!(
        open("fake://bank", "ultron:session:s\u{a0}1"),
        Some("UNSUPPORTED_SCOPE")
    );
    assert_eq!(open(" \u{feff} ", "ultron:session:s1"), Some("INVALID_CONFIG"));
}

/// A session journal written under one backend, reopened under another: the old operations are settled (a started
/// mutation becomes `unknown`, never replayed) and set aside; reopening under the first backend restores them.
#[test]
fn kernel_apis_memory_journal_follows_a_backend_switch_and_back() {
    let fixture: Value = serde_json::from_str(
        &std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/memory-journal.json")).unwrap(),
    )
    .unwrap();
    let mut journal = fixture["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["name"] == "other namespace")
        .unwrap()["input"]
        .clone();
    let correct = &mut journal["operations"][2];
    assert_eq!(correct["kind"], "correct");
    correct["state"] = "started".into();
    let store = Arc::new(MemoryDocumentStore::new(Some(journal)));
    let open = |namespace| {
        MemoryService::new(
            store.clone(),
            Arc::new(Tagged(namespace, "ultron:session:s1")),
            worker_gate(),
        )
        .unwrap()
    };

    assert_eq!(open("fake://bank").list().unwrap(), json!([]));
    let saved = store.read().unwrap().unwrap();
    assert_eq!(saved["namespace"], "fake://bank");
    let parked = &saved["previous"][0];
    assert_eq!(parked["namespace"], "fake://other");
    assert_eq!(
        (&parked["operations"][2]["state"], &parked["operations"][2]["error"]),
        (&json!("unknown"), &json!({"code": "OWNER_ENDED"}))
    );

    let back = open("fake://other").list().unwrap();
    assert_eq!(back.as_array().unwrap().len(), 6, "{back}");
    assert_eq!(back[2]["state"], "unknown");
    let saved = store.read().unwrap().unwrap();
    assert_eq!(saved["namespace"], "fake://other");
    assert_eq!(
        saved["previous"],
        json!([{"namespace": "fake://bank", "operations": []}])
    );
}

#[test]
fn kernel_apis_memory_journal_refuses_a_corrupt_previous_journal() {
    let store = Arc::new(MemoryDocumentStore::new(Some(json!({
        "version": 1, "namespace": "fake://bank", "operations": [],
        "previous": [{"namespace": "fake://bank", "operations": []}],
    }))));
    let service = MemoryService::new(store, Arc::new(Bank), worker_gate()).unwrap();
    assert_eq!(service.list().unwrap_err().code, "INVALID_JOURNAL");
}
