//! Automatic memory's service calls (kernel_apis::memory `recall_for_turn`, `retain_session_tail`,
//! `tail_kept_through`, `project_digest`), evidence quotes and staleness, and the model's `memory.reflect` /
//! `memory.invalidate`: Rust-only, with no TypeScript reference, so literal
//! expectations over an in-process Hindsight-shaped bank.

use crate::common::JsonExt;
use kernel::Signal;
use kernel::store::MemoryDocumentStore;
use kernel_apis::memory::{MemoryBackend, handle};
use kernel_apis::{MemoryService, worker_gate};
use std::sync::{Arc, Mutex};
use ultron_json::{JsonMap, JsonValue};

/// Answers every recall with `results`; keeps every request. Its units are `f1` (project) and `other` (another
/// project's); its mental model is `model` (`null`: none yet).
struct Bank {
    results: Arc<Mutex<JsonValue>>,
    recalls: Arc<Mutex<Vec<JsonValue>>>,
    retains: Arc<Mutex<Vec<JsonValue>>>,
    model: Arc<Mutex<JsonValue>>,
    /// Every Rust-only call: `[call, id, body]`.
    calls: Arc<Mutex<Vec<JsonValue>>>,
}

impl MemoryBackend for Bank {
    fn namespace(&self) -> String {
        "fake://bank".into()
    }
    fn scope_tags(&self) -> JsonMap {
        json!({
            "session": ["ultron:session:s1"],
            "project": ["ultron:project:p1"],
            "global": ["ultron:global:home"],
        })
        .as_object()
        .unwrap()
        .clone()
    }
    fn recall(&self, request: &JsonValue, _: &Signal) -> Result<JsonValue, String> {
        self.recalls.lock().unwrap().push(request.clone());
        Ok(json!({"results": *self.results.lock().unwrap()}))
    }
    fn retain(&self, request: &JsonValue, _: &Signal) -> Result<JsonValue, String> {
        self.retains.lock().unwrap().push(request.clone());
        // Hindsight's own shape: an async retain answers with its operation id and a null `operation_ids`.
        Ok(if request.at("async").as_bool() == Some(true) {
            json!({
                "success": true,
                "async": true,
                "operation_id": request.at("operation_id"),
                "operation_ids": null,
            })
        } else {
            json!({"success": true, "async": false})
        })
    }
    /// The document as its newest retain left it (its metadata, as Hindsight keeps it).
    fn get(&self, id: &str, _: &Signal) -> Result<JsonValue, String> {
        let retains = self.retains.lock().unwrap();
        let item = retains
            .iter()
            .rev()
            .flat_map(|request| request.at("items").as_array().cloned().unwrap_or_default())
            .find(|item| item.at("document_id").as_str() == Some(id));
        Ok(json!({
            "id": id, "original_text": "kept", "tags": ["ultron:project:p1"],
            "document_metadata": item.map_or(JsonValue::Null, |item| item.at("metadata").clone()),
        }))
    }
    fn delete(&self, id: &str, _: &Signal) -> Result<JsonValue, String> {
        Ok(json!({"success": true, "document_id": id}))
    }
    fn operation(&self, id: &str, _: &Signal) -> Result<JsonValue, String> {
        Ok(json!({"operation_id": id, "status": "completed"}))
    }
    fn unit(&self, id: &str, _: &Signal) -> Result<JsonValue, String> {
        self.calls.lock().unwrap().push(json!(["unit", id, null]));
        match id {
            "f1" => {
                Ok(json!({"id": "f1", "text": "Stale.", "tags": ["ultron:project:p1"]}))
            }
            "other" => {
                Ok(json!({"id": "other", "text": "Theirs.", "tags": ["ultron:project:p2"]}))
            }
            "o1" => Ok(json!({
                "id": "o1",
                "type": "observation",
                "text": "Tests run under nice; commits have no trailers.",
                "tags": ["ultron:project:p1"],
                "source_memories": [
                    {"id": "f1", "text": "Tests run under nice.", "type": "world"},
                    {"id": "f2", "text": "Commits have no trailers.", "type": "world"},
                    {"id": "f3", "text": "Retired.", "type": "world", "state": "invalidated"},
                ],
            })),
            _ => Err("HTTP_ERROR".into()),
        }
    }
    fn curate(
        &self,
        id: &str,
        request: &JsonValue,
        _: &Signal,
    ) -> Result<JsonValue, String> {
        self.calls
            .lock()
            .unwrap()
            .push(json!(["curate", id, request]));
        Ok(json!({"id": id, "state": "invalidated"}))
    }
    fn reflect(&self, request: &JsonValue, _: &Signal) -> Result<JsonValue, String> {
        self.calls
            .lock()
            .unwrap()
            .push(json!(["reflect", null, request]));
        Ok(json!({"text": "Run the tests with nextest.", "based_on": {"memories": []}}))
    }
    fn mental_model(&self, id: &str, _: &Signal) -> Result<JsonValue, String> {
        self.calls
            .lock()
            .unwrap()
            .push(json!(["mental_model", id, null]));
        Ok(self.model.lock().unwrap().clone())
    }
    fn create_mental_model(
        &self,
        request: &JsonValue,
        _: &Signal,
    ) -> Result<JsonValue, String> {
        self.calls
            .lock()
            .unwrap()
            .push(json!(["create_mental_model", null, request]));
        Ok(json!({"operation_id": "op1"}))
    }
}

type Requests = Arc<Mutex<Vec<JsonValue>>>;

fn service(results: JsonValue) -> (MemoryService, Requests, Requests) {
    let (memory, recalls, retains, _) = service_with(results);
    (memory, recalls, retains)
}

fn service_with(
    results: JsonValue,
) -> (MemoryService, Requests, Requests, Arc<Mutex<JsonValue>>) {
    let (memory, recalls, retains, results, _, _) = service_full(results);
    (memory, recalls, retains, results)
}

type Bench = (
    MemoryService,
    Requests,
    Requests,
    Arc<Mutex<JsonValue>>,
    Arc<Mutex<JsonValue>>,
    Requests,
);

/// The service, its recall and retain requests, its recall results, its mental model and its other calls.
fn service_full(results: JsonValue) -> Bench {
    let (recalls, retains, calls) = (
        Requests::default(),
        Requests::default(),
        Requests::default(),
    );
    let (results, model) = (
        Arc::new(Mutex::new(results)),
        Arc::new(Mutex::new(JsonValue::Null)),
    );

    let bank = Bank {
        results: results.clone(),
        recalls: recalls.clone(),
        retains: retains.clone(),
        model: model.clone(),
        calls: calls.clone(),
    };

    let memory = MemoryService::new(
        Arc::new(MemoryDocumentStore::default()),
        Arc::new(bank),
        worker_gate(),
    )
    .unwrap();

    (memory, recalls, retains, results, model, calls)
}

fn fact(id: &str, text: &str, tag: &str) -> JsonValue {
    json!({"id": id, "text": text, "type": "observation", "tags": [tag]})
}

#[test]
fn recall_asks_project_and_global() {
    let (memory, recalls, _) = service(json!([
        fact("f1", "Tests run under nice -n 19.", "ultron:project:p1"),
        fact(
            "f2",
            "The user prefers short answers.",
            "ultron:global:home"
        ),
        fact("f3", "This session's scratch note.", "ultron:session:s1"),
        fact("f4", "Two scopes at once.", "ultron:project:p1"),
        json!({"id": "f5", "text": "untagged"}),
        fact("f6", "Over the limit.", "ultron:project:p1"),
    ]));
    let found = memory
        .recall_for_turn("how do I run the tests", 3, &Signal::new())
        .unwrap();
    assert_eq!(
        recalls.lock().unwrap()[0],
        json!({
            "query": "how do I run the tests",
            "tags": ["ultron:project:p1", "ultron:global:home"],
            "tags_match": "any_strict",
            "types": ["observation", "world", "experience"],
            "prefer_observations": true,
            "budget": "low",
            "max_tokens": 1024,
            "include": {"entities": null},
            "trace": false,
            "min_scores": {"final": 0.005},
        })
    );
    // A session-scoped or untagged result is not this turn's; the limit cuts the rest.
    assert_eq!(
        found,
        [
            json!({
                "id": "f1",
                "text": "Tests run under nice -n 19.",
                "scope": "project",
                "type": "observation",
            }),
            json!({
                "id": "f2",
                "text": "The user prefers short answers.",
                "scope": "global",
                "type": "observation",
            }),
            json!({
                "id": "f4",
                "text": "Two scopes at once.",
                "scope": "project",
                "type": "observation",
            }),
        ]
    );
    assert_eq!(
        memory.recall_for_turn("  ", 3, &Signal::new()).unwrap(),
        Vec::<JsonValue>::new()
    );
    assert_eq!(
        recalls.lock().unwrap().len(),
        1,
        "a blank message recalls nothing"
    );
}

#[test]
fn recall_drops_aged_auto_memories() {
    let now = jsrt::date::parse_date("2026-11-11T00:00:00Z").unwrap();
    let day = 86_400_000;
    let at = |days_ago: i64| jsrt::date::iso_string(now - days_ago * day);
    let hit = |id: &str, source: &str, confirmed: String| {
        json!({
            "id": id,
            "text": id,
            "type": "observation",
            "tags": ["ultron:project:p1"],
            "confirmedAt": confirmed,
            "metadata": {"ultron_source": source},
        })
    };
    let (memory, _, _, _) = service_with(json!([
        hit("old-auto", "auto", at(91)),
        hit("old-user", "user", at(400)),
        hit("fresh-auto", "auto", at(89)),
        hit("confirmed-auto", "auto", at(10)),
    ]));
    let memory = memory.with_clock(Arc::new(move || now));
    let ids = |found: &[JsonValue]| {
        found
            .iter()
            .map(|f| f.at("id").as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    let tight = memory
        .recall_for_turn("how do deploys work here", 3, &Signal::new())
        .unwrap();
    assert_eq!(ids(&tight), ["old-user", "fresh-auto", "confirmed-auto"]);
    let found = memory
        .recall_for_turn("how do deploys work here", 6, &Signal::new())
        .unwrap();
    assert_eq!(
        ids(&found),
        ["old-user", "fresh-auto", "confirmed-auto", "old-auto"]
    );
    assert_eq!(found[3].at("aged").as_bool(), Some(true));
    // A deliberate prepare still finds the withheld memory.
    let prepared = request(
        &memory,
        "memory.prepare",
        json!({"query": "how do deploys work here", "taskId": "t1", "scope": "project"}),
    )
    .unwrap();
    let prepared_ids: Vec<&str> = prepared
        .at("results")
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r.at("id").as_str().unwrap())
        .collect();
    assert!(prepared_ids.contains(&"old-auto"), "{prepared_ids:?}");
}

#[test]
fn recall_for_turn_withholds_forgotten() {
    let (memory, _, _, results) = service_with(json!([]));
    let call = |kind: &str, payload: JsonValue| {
        handle(
            Some(&memory),
            kind,
            payload.as_object().unwrap(),
            &Signal::new(),
        )
    };
    let proposed = call(
        "memory.propose",
        json!({
            "text": "Deploys go through staging first.",
            "evidence": [{"ref": "notes"}],
            "scope": "project",
        }),
    )
    .unwrap();
    let memory_id = proposed.at("memoryId").clone();
    // An async retain stays `accepted` (BUSY to edits) until a read settles it from the operation receipts.
    assert_eq!(
        call("memory.get", json!({"id": memory_id}))
            .unwrap()
            .at("state")
            .as_str(),
        Some("stored")
    );
    assert_eq!(
        call("memory.forget", json!({"id": memory_id}))
            .unwrap()
            .at("state")
            .as_str(),
        Some("forgotten")
    );
    // The bank's index lags the delete and still returns the document: the local journal outranks it.
    let mut lagging = fact(
        "f1",
        "Deploys go through staging first.",
        "ultron:project:p1",
    );
    lagging.set("document_id", memory_id);
    *results.lock().unwrap() = json!([lagging, fact("f2", "Kept.", "ultron:project:p1")]);
    let found = memory
        .recall_for_turn("how do deploys work here", 6, &Signal::new())
        .unwrap();
    assert_eq!(
        found,
        [json!({"id": "f2", "text": "Kept.", "scope": "project", "type": "observation"})]
    );
}

fn request(
    memory: &MemoryService,
    kind: &str,
    payload: JsonValue,
) -> Result<JsonValue, String> {
    handle(
        Some(memory),
        kind,
        payload.as_object().unwrap(),
        &Signal::new(),
    )
}

#[test]
fn reflect_asks_read_or_named_scope() {
    let (memory, _, _, _, _, calls) = service_full(json!([]));
    assert_eq!(
        request(
            &memory,
            "memory.reflect",
            json!({"query": "how are tests run"})
        ),
        Ok(json!({"text": "Run the tests with nextest."}))
    );
    request(
        &memory,
        "memory.reflect",
        json!({"query": "what did we decide", "scope": "session"}),
    )
    .unwrap();
    let calls = calls.lock().unwrap();
    assert_eq!(
        calls[0].idx(2),
        &json!({"query": "how are tests run", "budget": "low", "max_tokens": 1024,
            "tags": ["ultron:project:p1", "ultron:global:home"], "tags_match": "any_strict"})
    );
    assert_eq!(calls[1].idx(2).at("tags"), &json!(["ultron:session:s1"]));
    for bad in [
        json!({}),
        json!({"query": ""}),
        json!({"query": "q", "scope": "team"}),
        json!({"query": "q", "x": 1}),
    ] {
        assert_eq!(
            request(&memory, "memory.reflect", bad),
            Err("Invalid memory request: memory.reflect".into())
        );
    }
}

#[test]
fn invalidate_retires_only_own_facts() {
    let (memory, _, _, _, _, calls) = service_full(json!([]));
    assert_eq!(
        request(
            &memory,
            "memory.invalidate",
            json!({"id": "f1", "reason": "The suite moved to nextest."})
        ),
        Ok(json!({"id": "f1", "state": "invalidated"}))
    );
    assert_eq!(
        calls.lock().unwrap()[1],
        json!(["curate", "f1", {"state": "invalidated", "reason": "The suite moved to nextest."}])
    );
    assert_eq!(
        request(&memory, "memory.invalidate", json!({"id": "other"})),
        Err("Memory operation did not complete (UNKNOWN_MEMORY)".into()),
        "another project's fact is not this session's to retire"
    );
    assert_eq!(
        request(
            &memory,
            "memory.invalidate",
            json!({"id": "o1", "reason": "Tests moved to nextest."})
        ),
        Ok(json!({
            "id": "o1",
            "state": "observation",
            "sources": [
                {"id": "f1", "text": "Tests run under nice."},
                {"id": "f2", "text": "Commits have no trailers."},
            ],
        })),
        "an observation names its live source facts instead of retiring all of them"
    );
    let secret = format!(
        "leaked {}={}",
        "api_key",
        ["sk", "fake", "0123456789"].join("-")
    );
    request(
        &memory,
        "memory.invalidate",
        json!({"id": "f1", "reason": secret}),
    )
    .unwrap();
    let calls = calls.lock().unwrap();
    let curated: Vec<&JsonValue> = calls
        .iter()
        .filter(|call| call.idx(0).as_str() == Some("curate"))
        .collect();
    assert_eq!(
        curated.len(),
        2,
        "an observation is never curated: {calls:?}"
    );
    assert_eq!(
        curated[1].idx(2),
        &json!({"state": "invalidated"}),
        "a sensitive reason is not sent"
    );
}

#[test]
fn project_digest_creates_once() {
    let (memory, _, _, _, model, calls) = service_full(json!([]));
    assert_eq!(memory.project_digest(&Signal::new()), Ok(None));
    {
        let calls = calls.lock().unwrap();
        assert_eq!(calls[0], json!(["mental_model", "ultron-project-p1", null]));
        let created = &calls[1].idx(2);
        let expected_trigger = json!({
            "refresh_after_consolidation": true,
            "min_refresh_interval_seconds": 3600,
            "exclude_mental_models": true,
            "mode": "delta",
            "budget": "low",
            "tags_match": "any_strict",
        });
        assert_eq!(
            (
                calls[1].idx(0).as_str(),
                created.at("id"),
                created.at("tags"),
                created.at("trigger")
            ),
            (
                Some("create_mental_model"),
                &json!("ultron-project-p1"),
                &json!(["ultron:project:p1", "ultron:global:home"]),
                &expected_trigger,
            )
        );
        assert!(
            created
                .at("source_query")
                .as_str()
                .unwrap()
                .contains("conventions")
        );
    }
    *model.lock().unwrap() =
        json!({"id": "ultron-project-p1", "content": "  ", "last_refreshed_at": null});
    assert_eq!(
        memory.project_digest(&Signal::new()),
        Ok(None),
        "no content yet"
    );
    *model.lock().unwrap() = json!({"id": "ultron-project-p1", "content": "## Commands\n- nextest\n",
        "last_refreshed_at": "2026-10-27T08:00:00+00:00"});
    assert_eq!(
        memory.project_digest(&Signal::new()),
        Ok(Some(
            json!({"id": "ultron-project-p1", "content": "## Commands\n- nextest",
            "refreshedAt": "2026-10-27T08:00:00+00:00"})
        ))
    );
    let created = calls
        .lock()
        .unwrap()
        .iter()
        .filter(|call| call.idx(0).as_str() == Some("create_mental_model"))
        .count();
    assert_eq!(created, 1);
}

#[test]
fn user_brief_reads_global_only() {
    let (memory, _, _, _, model, calls) = service_full(json!([]));
    assert_eq!(memory.user_brief(&Signal::new()), Ok(None));
    {
        let calls = calls.lock().unwrap();
        assert_eq!(calls[0], json!(["mental_model", "ultron-user-home", null]));
        let created = &calls[1].idx(2);
        assert_eq!(
            (
                created.at("id"),
                created.at("tags"),
                created.at("trigger").at("tags_match")
            ),
            (
                &json!("ultron-user-home"),
                &json!(["ultron:global:home"]),
                &json!("any_strict")
            ),
            concat!(
                "the user's brief reads only global memories: ",
                "one project's rule must not become every project's",
            )
        );
        assert!(
            created
                .at("source_query")
                .as_str()
                .unwrap()
                .contains("corrected")
        );
        assert_eq!(
            created.at("trigger").at("exclude_mental_models"),
            &json!(true),
            "a brief built from other briefs keeps their stale lines"
        );
    }
    *model.lock().unwrap() = json!({"id": "ultron-user-home", "content": "- Short answers.\n", "last_refreshed_at": null});
    assert_eq!(
        memory.user_brief(&Signal::new()),
        Ok(Some(
            json!({"id": "ultron-user-home", "content": "- Short answers.", "refreshedAt": null})
        ))
    );
    let created = calls
        .lock()
        .unwrap()
        .iter()
        .filter(|call| call.idx(0).as_str() == Some("create_mental_model"))
        .count();
    assert_eq!(created, 1);
}

#[test]
fn retain_session_tail_replaces() {
    let (memory, _, retains) = service(json!([]));
    let signal = Signal::new();
    let doc = "ultron:session:s1:tail:start";
    assert!(
        !memory.tail_kept_through(doc, "e4", &signal),
        "nothing kept yet"
    );
    assert!(
        memory
            .retain_session_tail(
                doc,
                "- Speed up the journal.",
                "Session tail.",
                "e4",
                &signal
            )
            .unwrap()
    );
    let sent = retains.lock().unwrap()[0].clone();
    let item = &sent.at("items").idx(0);
    assert_eq!(sent.at("async").as_bool(), Some(true));
    assert_eq!(item.at("update_mode").as_str(), Some("replace"));
    assert_eq!(item.at("document_id").as_str(), Some(doc));
    assert_eq!(item.at("content").as_str(), Some("- Speed up the journal."));
    assert_eq!(item.at("tags"), &json!(["ultron:project:p1"]));
    assert_eq!(
        item.at("metadata"),
        &json!({"ultron_source": "auto", "ultron_through": "e4"})
    );
    assert_eq!(item.at("context").as_str(), Some("Session tail."));
    assert!(
        item.at("timestamp")
            .as_str()
            .is_some_and(|at| at.ends_with('Z'))
    );
    assert!(memory.tail_kept_through(doc, "e4", &signal));
    assert!(
        !memory.tail_kept_through(doc, "e9", &signal),
        "a later end is distilled again"
    );
    let secret = format!(
        "- use {}={}",
        "api_key",
        ["sk", "fake", "0123456789"].join("-")
    );
    assert!(
        !memory
            .retain_session_tail(doc, &secret, "c", "e12", &signal)
            .unwrap(),
        "a secret is not sent"
    );
    assert_eq!(retains.lock().unwrap().len(), 1);
}

#[test]
fn evidence_quotes_bypass_journal() {
    let (memory, _, retains) = service(json!([]));
    let proposed = request(
        &memory,
        "memory.propose",
        json!({
            "text": "Journal writes go through op_journal.",
            "scope": "project",
            "evidence": [
                {"ref": "src/journal.rs:12-14", "quote": "fn  commit(\n  &self"},
                {"ref": "notes"},
            ],
        }),
    )
    .unwrap();
    let retained = retains.lock().unwrap();
    let item = retained[0].at("items").idx(0);
    assert_eq!(
        item.at("metadata").at("ultron_quotes").as_str(),
        Some(
            json!([{"path": "src/journal.rs", "quote": "fn  commit(\n  &self"}])
                .to_string()
                .as_str()
        )
    );
    assert_eq!(
        proposed.at("evidence"),
        &json!([{"ref": "src/journal.rs:12-14"}, {"ref": "notes"}]),
        "the journal keeps refs only"
    );
    for evidence in [
        json!([{"ref": "/etc/passwd", "quote": "root"}]),
        json!([{"ref": "../other/a.rs", "quote": "x"}]),
        json!([{"ref": "https://example.com/a", "quote": "x"}]),
        json!([{"ref": "a.rs", "quote": "x".repeat(301)}]),
        json!([{"ref": "a.rs", "quote": " "}]),
        json!([{"ref": "a.rs", "quote": ""}]),
        json!(
            (0..5)
                .map(|n| json!({"ref": format!("a{n}.rs"), "quote": "x"}))
                .collect::<Vec<_>>()
        ),
    ] {
        assert!(
            request(
                &memory,
                "memory.propose",
                json!({"text": "t", "evidence": evidence})
            )
            .is_err(),
            "{evidence}"
        );
    }
    let secret = format!("{}={}", "api_key", ["sk", "fake", "0123456789"].join("-"));
    let refused = request(
        &memory,
        "memory.propose",
        json!({"text": "Keys live in the env file.", "evidence": [{"ref": "a.rs", "quote": secret}]}),
    )
    .unwrap();
    assert_eq!(
        refused.at("state").as_str(),
        Some("sensitive"),
        "a quote holding a secret is screened too"
    );
}

#[test]
fn recall_marks_stale_when_quote_gone() {
    let dir = crate::common::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("src/journal.rs"),
        "pub fn commit(\n    &self,\n) {}\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("src/old.rs"), "fn renamed() {}\n").unwrap();
    let quoted = |id: &str, path: &str, quote: &str, tag: &str| {
        let mut item = fact(id, &format!("{id} text"), tag);
        item.set(
            "metadata",
            json!({"ultron_quotes": json!([{"path": path, "quote": quote}]).to_string()}),
        );
        item
    };
    let (memory, _, _, results) = service_with(json!([
        quoted(
            "held",
            "src/journal.rs",
            "fn commit( &self,",
            "ultron:project:p1"
        ),
        quoted(
            "changed",
            "src/old.rs",
            "fn original()",
            "ultron:project:p1"
        ),
        quoted("gone", "src/removed.rs", "x", "ultron:project:p1"),
        quoted("elsewhere", "src/removed.rs", "x", "ultron:global:home"),
        fact("plain", "No quotes.", "ultron:project:p1"),
    ]));
    let memory = memory.with_root(dir.path());
    let found = memory
        .recall_for_turn("how are journal writes done", 6, &Signal::new())
        .unwrap();
    let stale: Vec<(&str, Option<&str>)> = found
        .iter()
        .map(|item| (item.at("id").as_str().unwrap(), item.at("stale").as_str()))
        .collect();
    assert_eq!(
        stale,
        [
            ("held", None),
            ("changed", Some("src/old.rs no longer has the quoted text")),
            ("gone", Some("src/removed.rs is gone")),
            ("elsewhere", None),
            ("plain", None),
        ],
        "whitespace aside; a global memory's quotes name another project's files"
    );
    // A deliberate `memory.prepare` marks them too.
    *results.lock().unwrap() = json!([
        quoted(
            "held",
            "src/journal.rs",
            "fn commit( &self,",
            "ultron:project:p1"
        ),
        quoted("gone", "src/removed.rs", "x", "ultron:project:p1"),
    ]);
    let prepared = request(
        &memory,
        "memory.prepare",
        json!({"query": "journal writes", "taskId": "t1", "scope": "project"}),
    )
    .unwrap();
    assert_eq!(prepared.at("results").idx(0).get("stale"), None);
    assert_eq!(
        prepared.at("results").idx(1).at("stale").as_str(),
        Some("src/removed.rs is gone")
    );
    assert!(
        prepared
            .at("context")
            .as_str()
            .unwrap()
            .ends_with("2. gone text [stale: src/removed.rs is gone]"),
        "{}",
        prepared.at("context")
    );
}
