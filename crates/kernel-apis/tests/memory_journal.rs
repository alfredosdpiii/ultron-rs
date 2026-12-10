//! Replays fixtures/memory-journal.json (generate-memory-journal.mjs): the TS NativeMemoryService reopened over a
//! journal it wrote and over corrupted variants. The Rust service must list the same operations (interrupted ones
//! settled as interrupted/unknown with OWNER_ENDED), refuse the same documents with the same error, and leave the
//! store holding the same document.

use crate::common;

use common::normalize;
use kernel::Signal;
use kernel::store::{DocumentStore, MemoryDocumentStore};
use kernel_apis::memory::{MemoryBackend, handle};
use kernel_apis::{MemoryService, worker_gate};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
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

/// splitmix64: a seeded, dependency-free source for the journal property tests.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// A bank that answers every call at once: retains are synchronous, so every operation settles in its call.
struct Instant(&'static str);

impl MemoryBackend for Instant {
    fn namespace(&self) -> String {
        self.0.into()
    }
    fn scope_tags(&self) -> Map<String, Value> {
        json!({"session": ["ultron:session:s1"], "project": ["ultron:project:p1"]})
            .as_object()
            .unwrap()
            .clone()
    }
    fn recall(&self, _: &Value, _: &Signal) -> Result<Value, String> {
        Ok(json!({"results": []}))
    }
    fn retain(&self, _: &Value, _: &Signal) -> Result<Value, String> {
        Ok(json!({"success": true, "async": false}))
    }
    fn get(&self, id: &str, _: &Signal) -> Result<Value, String> {
        Ok(json!({"id": id, "original_text": "kept", "tags": ["ultron:session:s1"]}))
    }
    fn delete(&self, id: &str, _: &Signal) -> Result<Value, String> {
        Ok(json!({"success": true, "document_id": id}))
    }
    fn operation(&self, id: &str, _: &Signal) -> Result<Value, String> {
        Ok(json!({"operation_id": id, "status": "completed"}))
    }
}

const NAMESPACES: [&str; 3] = ["fake://a", "fake://b", "fake://c"];
const SEEDS: u64 = 50;
const STEPS: usize = 200;
const CORRUPT_CASES: u64 = 600;

fn without_links(list: &Value) -> Vec<Value> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|op| {
            let mut op = op.clone();
            op.as_object_mut().unwrap().remove("supersededBy");
            op
        })
        .collect()
}

fn owned_ids(list: &Value) -> Vec<String> {
    list.as_array()
        .unwrap()
        .iter()
        .filter(|op| op["kind"] == "propose" && op["phase"] == "backend")
        .map(|op| op["memoryId"].as_str().unwrap().to_string())
        .collect()
}

/// Runs one seed: memory calls, backend switches (back to earlier namespaces too) and reopenings over one store.
/// Returns the stored documents seen along the way and how many switches went back to a namespace's journal.
fn journal_run(seed: u64) -> (Vec<Value>, usize) {
    let mut rng = Rng(seed);
    let store = Arc::new(MemoryDocumentStore::new(None));
    let open = |namespace: &'static str| {
        MemoryService::new(store.clone(), Arc::new(Instant(namespace)), worker_gate()).unwrap()
    };
    let mut namespace = NAMESPACES[0];
    let mut service = open(namespace);
    let mut journals: HashMap<&str, Value> = HashMap::new();
    let (mut documents, mut returns) = (Vec::new(), 0);
    for step in 0..STEPS {
        let at = format!("seed {seed} step {step}");
        let before = service.list().unwrap();
        let owned = owned_ids(&before);
        let pick = |rng: &mut Rng| match owned.len() {
            0 => "missing".to_string(),
            n => owned[rng.below(n)].clone(),
        };
        let call =
            |kind: &str, payload: Value| handle(Some(&service), kind, payload.as_object().unwrap(), &Signal::new());
        match rng.below(10) {
            0..=2 => {
                let scope = ["session", "project"][rng.below(2)];
                let text = format!("Fact {} of seed {seed}.", rng.next() % 1000);
                call(
                    "memory.propose",
                    json!({"text": text, "evidence": [{"ref": "notes"}], "scope": scope}),
                )
                .unwrap_or_else(|e| panic!("{at}: propose: {e}"));
            }
            3 => {
                let _ = call(
                    "memory.correct",
                    json!({"id": pick(&mut rng), "text": "Corrected.", "evidence": [{"ref": "notes"}]}),
                );
            }
            4 => {
                let _ = call("memory.forget", json!({"id": pick(&mut rng)}));
            }
            5 => {
                let _ = call("memory.get", json!({"id": pick(&mut rng)}));
            }
            6 => {
                call(
                    "memory.prepare",
                    json!({"query": "how are tests run", "taskId": format!("t{step}")}),
                )
                .unwrap_or_else(|e| panic!("{at}: prepare: {e}"));
            }
            7 => service = open(namespace),
            _ => {
                let next = NAMESPACES[rng.below(NAMESPACES.len())];
                if next != namespace
                    && journals
                        .get(next)
                        .is_some_and(|list| !list.as_array().unwrap().is_empty())
                {
                    returns += 1;
                }
                namespace = next;
                service = open(namespace);
            }
        }
        let after = service.list().unwrap_or_else(|e| panic!("{at}: list: {e}"));
        let expected = journals.get(namespace).cloned().unwrap_or(json!([]));
        let (kept, now) = (without_links(&expected), without_links(&after));
        assert!(
            now.len() >= kept.len() && now[..kept.len()] == kept[..],
            "{at}: {namespace} lost or changed a settled operation\nbefore {expected}\nafter {after}"
        );
        if now.len() == kept.len() {
            assert_eq!(after, expected, "{at}: {namespace} came back different");
        }
        journals.insert(namespace, after);
        if let Some(saved) = store.read().unwrap() {
            assert_stored(&saved, namespace, &journals, &at);
            documents.push(saved);
        }
    }
    (documents, returns)
}

/// The stored document holds `namespace`'s journal as active and every other journal seen so far under `previous`.
fn assert_stored(saved: &Value, namespace: &str, journals: &HashMap<&str, Value>, at: &str) {
    assert_eq!(saved["namespace"], namespace, "{at}");
    assert_eq!(
        saved["operations"],
        without_links(&journals[namespace]).into_iter().collect::<Value>(),
        "{at}"
    );
    let parked: HashMap<&str, &Value> = saved
        .get("previous")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|j| (j["namespace"].as_str().unwrap(), &j["operations"]))
        .collect();
    for other in NAMESPACES.into_iter().filter(|other| *other != namespace) {
        let want: Vec<Value> = journals.get(other).map_or_else(Vec::new, without_links);
        let have: Vec<Value> = parked
            .get(other)
            .map_or_else(Vec::new, |ops| ops.as_array().unwrap().clone());
        assert_eq!(have, want, "{at}: parked journal of {other}");
    }
}

#[test]
fn kernel_apis_memory_journal_survives_seeded_switches_and_reopens() {
    let (mut operations, mut returns) = (0, 0);
    for seed in 0..SEEDS {
        let (_, back) = journal_run(seed);
        operations += STEPS;
        returns += back;
    }
    assert!(
        operations >= 10_000 && SEEDS >= 50,
        "{operations} operations over {SEEDS} seeds"
    );
    assert!(
        returns >= SEEDS as usize,
        "only {returns} switches went back to a kept journal"
    );
}

/// Paths to the journals of `document`: the active one (the root) and each `previous` entry.
fn journal_paths(document: &Value) -> Vec<Vec<Value>> {
    std::iter::once(vec![])
        .chain((0..document["previous"].as_array().map_or(0, Vec::len)).map(|i| vec![json!("previous"), json!(i)]))
        .collect()
}

/// Paths to every operation of every journal of `document`.
fn operation_paths(document: &Value) -> Vec<Vec<Value>> {
    let mut paths = Vec::new();
    for journal in journal_paths(document) {
        let ops = pointer(document, &journal)["operations"].as_array().unwrap().len();
        for i in 0..ops {
            let mut path = journal.clone();
            path.extend([json!("operations"), json!(i)]);
            paths.push(path);
        }
    }
    paths
}

fn pointer<'a>(document: &'a Value, path: &[Value]) -> &'a Value {
    path.iter().fold(document, |at, key| match key {
        Value::String(key) => &at[key.as_str()],
        _ => &at[key.as_u64().unwrap() as usize],
    })
}

fn pointer_mut<'a>(document: &'a mut Value, path: &[Value]) -> &'a mut Value {
    path.iter().fold(document, |at, key| match key {
        Value::String(key) => &mut at[key.as_str()],
        _ => &mut at[key.as_u64().unwrap() as usize],
    })
}

/// One mutation that makes a valid journal invalid, or `None` when `document` has nothing it applies to.
fn corrupt(document: &Value, rng: &mut Rng) -> Option<(String, Value)> {
    let mut bad = document.clone();
    let ops = operation_paths(document);
    let journals = journal_paths(document);
    let journal = journals[rng.below(journals.len())].clone();
    let op = (!ops.is_empty()).then(|| ops[rng.below(ops.len())].clone());
    let label = match rng.below(11) {
        0 => {
            let field = ["namespace", "operations"][rng.below(2)];
            pointer_mut(&mut bad, &journal).as_object_mut().unwrap().remove(field);
            format!("truncated: {journal:?} without {field}")
        }
        1 => {
            let op = op?;
            let field = ["id", "kind", "state", "phase", "createdAt", "updatedAt"][rng.below(6)];
            pointer_mut(&mut bad, &op).as_object_mut().unwrap().remove(field);
            format!("truncated: {op:?} without {field}")
        }
        2 => {
            let op = op?;
            let field = ["textHash", "queryHash"]
                .into_iter()
                .find(|field| pointer(document, &op).get(*field).is_some())?;
            let hash = pointer_mut(&mut bad, &op).get_mut(field).unwrap();
            let cut = rng.below(64);
            *hash = hash.as_str().unwrap()[..cut].into();
            format!("truncated: {op:?} {field} to {cut} characters")
        }
        3 => {
            let op = op?;
            pointer_mut(&mut bad, &op)["id"] = "".into();
            format!("truncated: {op:?} id emptied")
        }
        4 => {
            let target = op.filter(|_| rng.below(2) == 0).unwrap_or(journal);
            pointer_mut(&mut bad, &target)["unexpected"] = json!(1);
            format!("mutated: {target:?} gained an unknown field")
        }
        5 => {
            let op = op?;
            let field = ["kind", "state", "phase"][rng.below(3)];
            pointer_mut(&mut bad, &op)[field] = "bogus".into();
            format!("mutated: {op:?} {field} unknown")
        }
        6 => {
            let op = op?;
            let field = ["id", "kind", "state", "createdAt", "updatedAt", "scope"][rng.below(6)];
            pointer_mut(&mut bad, &op)[field] = json!(rng.below(1000));
            format!("mutated: {op:?} {field} a number")
        }
        7 => {
            let field = ["namespace", "operations", "previous"][rng.below(3)];
            bad[field] = json!(rng.below(1000));
            format!("mutated: root {field} a number")
        }
        8 => {
            let first = op?;
            let siblings: Vec<&Vec<Value>> = ops
                .iter()
                .filter(|other| other[..other.len() - 1] == first[..first.len() - 1] && **other != first)
                .collect();
            let second = siblings.get(rng.below(siblings.len().max(1)))?.to_vec();
            let id = pointer(document, &first)["id"].clone();
            pointer_mut(&mut bad, &second)["id"] = id;
            format!("mutated: {second:?} took the id of {first:?}")
        }
        9 => {
            let previous = bad.get_mut("previous")?.as_array_mut()?;
            let at = rng.below(previous.len());
            previous[at]["namespace"] = document["namespace"].clone();
            format!("mutated: previous {at} names the active namespace")
        }
        _ => {
            let op = op?;
            let target = pointer_mut(&mut bad, &op);
            let field = ["createdAt", "updatedAt"][rng.below(2)];
            target[field] = "not a time".into();
            format!("mutated: {op:?} {field} not a time")
        }
    };
    Some((label, bad))
}

#[test]
fn kernel_apis_memory_journal_refuses_seeded_corrupt_documents_untouched() {
    let documents: Vec<Value> = (0..5).flat_map(|seed| journal_run(1000 + seed).0).collect();
    let mut rng = Rng(7);
    let mut cases = 0;
    while cases < CORRUPT_CASES {
        let document = &documents[rng.below(documents.len())];
        let Some((label, bad)) = corrupt(document, &mut rng) else {
            continue;
        };
        cases += 1;
        let at = format!("case {cases} ({label})");
        let store = Arc::new(MemoryDocumentStore::new(Some(bad.clone())));
        let namespace = NAMESPACES.into_iter().find(|n| document["namespace"] == *n).unwrap();
        let service = MemoryService::new(store.clone(), Arc::new(Instant(namespace)), worker_gate()).unwrap();
        assert_eq!(
            service.list().map_err(|e| e.code.as_str()).err(),
            Some("INVALID_JOURNAL"),
            "{at}"
        );
        let refused = handle(
            Some(&service),
            "memory.propose",
            json!({"text": "Fact.", "evidence": [{"ref": "notes"}]})
                .as_object()
                .unwrap(),
            &Signal::new(),
        );
        assert!(refused.is_err_and(|e| e.contains("INVALID_JOURNAL")), "{at}");
        assert_eq!(
            store.read().unwrap(),
            Some(bad),
            "{at}: the corrupt journal was rewritten"
        );
    }
    assert!(cases >= 500, "{cases} corrupt cases");
}
