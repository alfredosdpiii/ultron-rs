//! Typed memory records (kernel_apis::memory_records), file-linked pointers (kernel_apis::memory_pointers) and the
//! import readers (kernel_apis::memory_import). A new feature with no TypeScript reference: literal expectations,
//! through the worker's `memory.*` dispatch over an in-process Hindsight-shaped bank.

use crate::common::JsonExt;
use host::file_hooks::{CellChanges, CellObserver, FileHooks, Snapshot};
use kernel::Signal;
use kernel::store::{DocumentStore, MemoryDocumentStore};
use kernel_apis::memory::{MemoryBackend, handle};
use kernel_apis::memory_import::{self, Action, Harness};
use kernel_apis::memory_pointers::{
    MemoryPointers, file_pointers_enabled, session_pointers,
};
use kernel_apis::memory_records::{RecordIndex, glob_matches};
use kernel_apis::{MemoryService, worker_gate};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use ultron_json::{JsonMap, JsonValue};

/// Documents by id, every retain request, with the given scope tags.
struct Bank {
    tags: JsonValue,
    docs: Arc<Mutex<BTreeMap<String, (String, JsonValue)>>>,
    retains: Arc<Mutex<Vec<JsonValue>>>,
}

impl Bank {
    fn new(tags: JsonValue) -> Bank {
        Bank {
            tags,
            docs: Arc::default(),
            retains: Arc::default(),
        }
    }

    /// Another session's view of the same bank.
    fn sibling(&self, tags: JsonValue) -> Bank {
        Bank {
            tags,
            docs: self.docs.clone(),
            retains: self.retains.clone(),
        }
    }
}

impl MemoryBackend for Bank {
    fn namespace(&self) -> String {
        "fake://bank".into()
    }
    fn scope_tags(&self) -> JsonMap {
        self.tags.as_object().unwrap().clone()
    }
    fn recall(&self, _: &JsonValue, _: &Signal) -> Result<JsonValue, String> {
        Ok(json!({"results": []}))
    }
    fn retain(&self, request: &JsonValue, _: &Signal) -> Result<JsonValue, String> {
        self.retains.lock().unwrap().push(request.clone());
        let item = &request.at("items").idx(0);
        self.docs.lock().unwrap().insert(
            item.at("document_id").as_str().unwrap().to_string(),
            (
                item.at("content").as_str().unwrap().to_string(),
                item.at("tags").clone(),
            ),
        );
        Ok(json!({"success": true, "async": false}))
    }
    fn get(&self, id: &str, _: &Signal) -> Result<JsonValue, String> {
        match self.docs.lock().unwrap().get(id) {
            Some((text, tags)) => {
                Ok(json!({"id": id, "original_text": text, "tags": tags}))
            }
            None => Err("HTTP_ERROR".into()),
        }
    }
    fn delete(&self, id: &str, _: &Signal) -> Result<JsonValue, String> {
        self.docs.lock().unwrap().remove(id);
        Ok(json!({"success": true, "document_id": id}))
    }
    fn operation(&self, id: &str, _: &Signal) -> Result<JsonValue, String> {
        Ok(json!({"operation_id": id, "status": "completed"}))
    }
}

fn tags(session: &str, project: &str) -> JsonValue {
    json!({
        "session": [format!("ultron:session:{session}")],
        "project": [format!("ultron:project:{project}")],
        "global": ["ultron:global:home"],
    })
}

fn service(
    bank: Bank,
    index: &Arc<RecordIndex>,
    store: Arc<dyn DocumentStore>,
) -> MemoryService {
    MemoryService::new(store, Arc::new(bank), worker_gate())
        .unwrap()
        .with_records(index.clone())
}

fn call(
    service: &MemoryService,
    kind: &str,
    payload: JsonValue,
) -> Result<JsonValue, String> {
    handle(
        Some(service),
        kind,
        payload.as_object().unwrap(),
        &Signal::new(),
    )
}

fn pitfall(text: &str) -> JsonValue {
    json!({
        "text": text, "evidence": [{"ref": "notes"}], "scope": "project", "type": "pitfall",
        "key": "pkill-self-match", "situation": "killing a background process from bash",
        "pathGlobs": ["scripts/**/*.sh"],
    })
}

fn with(mut base: JsonValue, key: &str, value: JsonValue) -> JsonValue {
    base.set(key, value);
    base
}

fn without(mut base: JsonValue, key: &str) -> JsonValue {
    base.as_object_mut().unwrap().remove(key);
    base
}

#[test]
fn typed_propose_validates_caps() {
    let index = Arc::new(RecordIndex::in_memory());
    let bank = Bank::new(tags("s1", "p1"));
    let retains = bank.retains.clone();
    let memory = service(bank, &index, Arc::new(MemoryDocumentStore::default()));
    let schema = Err("Invalid memory request: memory.propose".to_string());
    let input = Err("Memory operation did not complete (INVALID_INPUT)".to_string());
    // The worker's schema: a known type, non-empty strings, a list of strings; `source` is import-only.
    for payload in [
        with(pitfall("x"), "type", json!("lesson")),
        with(pitfall("x"), "key", json!("")),
        with(pitfall("x"), "pathGlobs", json!("scripts/*.sh")),
        with(pitfall("x"), "pathGlobs", json!([1])),
        with(
            pitfall("x"),
            "source",
            json!("Codex ~/.codex/memories/MEMORY.md"),
        ),
    ] {
        assert_eq!(
            call(&memory, "memory.propose", payload.clone()),
            schema,
            "{payload}"
        );
    }
    // The service's rules.
    let long_situation = "s".repeat(201);
    for payload in [
        without(pitfall("x"), "type"),
        without(pitfall("x"), "situation"),
        with(pitfall("x"), "situation", json!("two\nlines")),
        with(pitfall("x"), "situation", json!(long_situation)),
        with(pitfall("x"), "situation", json!("   ")),

        with(pitfall("x"), "key", json!("Not-Kebab")),
        with(pitfall("x"), "key", json!("double--dash")),
        with(pitfall("x"), "key", json!("k".repeat(65))),

        with(pitfall("x"), "pathGlobs", json!(["../outside/*.rs"])),
        with(pitfall("x"), "pathGlobs", json!(["/abs/*.rs"])),
        with(pitfall("x"), "pathGlobs", json!(["src//x"])),
        with(pitfall("x"), "pathGlobs", json!(["src/[ab"])),
        with(pitfall("x"), "pathGlobs", json!(["src/{a,b"])),
        with(pitfall("x"), "pathGlobs", json!(["a**b"])),
        with(
            pitfall("x"),
            "pathGlobs",
            json!((0..17).map(|i| format!("f{i}")).collect::<Vec<_>>()),
        ),

        pitfall(&"p".repeat(1025)),
        with(
            with(pitfall(&"f".repeat(4097)), "type", json!("fact")),
            "key",
            json!("f"),
        ),
        with(
            with(pitfall(&"r".repeat(2049)), "type", json!("preference")),
            "key",
            json!("r"),
        ),
        with(
            with(pitfall(&"q".repeat(8193)), "type", json!("procedure")),
            "key",
            json!("q"),
        ),
    ] {
        assert_eq!(
            call(&memory, "memory.propose", payload.clone()),
            input,
            "{payload}"
        );
    }
    assert!(
        retains.lock().unwrap().is_empty(),
        "nothing invalid reached the backend"
    );
    // At the caps: stored.
    for (kind, size) in [
        ("pitfall", 1024),
        ("preference", 2048),
        ("fact", 4096),
        ("reference", 4096),
        ("procedure", 8192),
    ] {
        let payload = with(
            with(pitfall(&"c".repeat(size)), "type", json!(kind)),
            "key",
            json!(kind),
        );
        let stored = call(&memory, "memory.propose", payload).unwrap();
        assert_eq!(stored.at("state").as_str(), Some("stored"), "{kind}");
        assert_eq!(stored.at("record").at("type").as_str(), Some(kind));
    }
    let situation = "s".repeat(200);
    let at_cap = with(
        with(pitfall("x"), "situation", json!(situation)),
        "key",
        json!("max-situation"),
    );
    assert_eq!(
        call(&memory, "memory.propose", at_cap)
            .unwrap()
            .at("state")
            .as_str(),
        Some("stored")
    );
}

#[test]
fn typed_record_reaches_index() {
    let index = Arc::new(RecordIndex::in_memory());
    let bank = Bank::new(tags("s1", "p1"));
    let retains = bank.retains.clone();
    let memory = service(bank, &index, Arc::new(MemoryDocumentStore::default()));
    let stored = call(
        &memory,
        "memory.propose",
        pitfall("pkill -f matches the tool shell itself"),
    )
    .unwrap();
    assert_eq!(stored.at("kind").as_str(), Some("propose"));
    assert_eq!(stored.at("state").as_str(), Some("stored"));
    assert_eq!(
        stored.at("record"),
        &json!({
            "type": "pitfall",
            "key": "pkill-self-match",
            "situation": "killing a background process from bash",
            "pathGlobs": ["scripts/**/*.sh"],
            "indexed": true,
        })
    );
    let id = stored.at("memoryId").as_str().unwrap().to_string();
    let metadata = retains.lock().unwrap()[0]
        .at("items")
        .idx(0)
        .at("metadata")
        .clone();
    assert_eq!(metadata.at("ultron_type").as_str(), Some("pitfall"));
    assert_eq!(metadata.at("ultron_key").as_str(), Some("pkill-self-match"));
    assert_eq!(
        metadata.at("ultron_situation").as_str(),
        Some("killing a background process from bash")
    );
    let entries = index.entries().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, id);
    assert_eq!(entries[0].scope, "project");
    assert_eq!(entries[0].tags, vec!["ultron:project:p1".to_string()]);
    assert_eq!(
        entries[0].typed.path_globs,
        vec!["scripts/**/*.sh".to_string()]
    );
    // The journal still holds no memory text or typed text, only hashes.
    let listed = call(&memory, "memory.list", json!({})).unwrap().to_string();
    assert!(
        !listed.contains("pkill") && !listed.contains("killing"),
        "{listed}"
    );
    // An untyped record is as before: no `record`, no typed metadata, nothing indexed.
    let plain = call(
        &memory,
        "memory.propose",
        json!({"text": "plain fact", "evidence": [{"ref": "x"}]}),
    )
    .unwrap();
    assert!(plain.get("record").is_none());
    let metadata = retains.lock().unwrap()[1]
        .at("items")
        .idx(0)
        .at("metadata")
        .clone();
    assert_eq!(
        metadata.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["ultron_operation", "ultron_evidence_class"]
    );
    assert_eq!(index.entries().unwrap().len(), 1);
    // get adds the record's typed fields.
    let read = call(&memory, "memory.get", json!({"id": id})).unwrap();
    assert_eq!(
        read.at("content").as_str(),
        Some("pkill -f matches the tool shell itself")
    );
    assert_eq!(
        read.at("record").at("situation").as_str(),
        Some("killing a background process from bash")
    );
}

#[test]
fn key_upsert_replaces_across_sessions() {
    let index = Arc::new(RecordIndex::in_memory());
    let store: Arc<dyn DocumentStore> = Arc::new(MemoryDocumentStore::default());
    let bank = Bank::new(tags("s1", "p1"));
    let docs = bank.docs.clone();
    let other_project = bank.sibling(tags("s3", "p2"));
    let second = bank.sibling(tags("s2", "p1"));
    let memory = service(bank, &index, store.clone());
    let first = call(&memory, "memory.propose", pitfall("first text")).unwrap();
    let id = first.at("memoryId").clone();
    // The same key again in the same session: a correction of that document.
    let again = call(&memory, "memory.propose", pitfall("second text")).unwrap();
    assert_eq!(again.at("kind").as_str(), Some("correct"));
    assert_eq!(again.at("memoryId"), &id);
    assert_eq!(again.at("supersedes"), first.at("id"));
    assert_eq!(index.entries().unwrap().len(), 1);
    assert_eq!(docs.lock().unwrap()[id.as_str().unwrap()].0, "second text");

    let reopened = service(Bank::new(tags("s1", "p1")), &index, store.clone());
    assert_eq!(
        call(&reopened, "memory.list", json!({}))
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        2
    );
    // Another session of the same project: a new claim on the same document, then its own corrections.
    let store2: Arc<dyn DocumentStore> = Arc::new(MemoryDocumentStore::default());
    let other = service(second, &index, store2.clone());
    let replaced = call(&other, "memory.propose", pitfall("third text")).unwrap();
    assert_eq!(replaced.at("kind").as_str(), Some("propose"));
    assert_eq!(replaced.at("memoryId"), &id);
    assert!(replaced.get("supersedes").is_none());
    assert_eq!(docs.lock().unwrap()[id.as_str().unwrap()].0, "third text");
    let corrected = call(&other, "memory.propose", pitfall("fourth text")).unwrap();
    assert_eq!(corrected.at("kind").as_str(), Some("correct"));
    assert_eq!(corrected.at("memoryId"), &id);
    let reopened2 = service(Bank::new(tags("s2", "p1")), &index, store2);
    assert_eq!(
        call(&reopened2, "memory.list", json!({}))
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(index.entries().unwrap().len(), 1);
    // A session of another project does not see the key: a record of its own.
    let elsewhere = service(
        other_project,
        &index,
        Arc::new(MemoryDocumentStore::default()),
    );
    let own = call(&elsewhere, "memory.propose", pitfall("other project")).unwrap();
    assert_ne!(own.at("memoryId"), &id);
    assert_eq!(index.entries().unwrap().len(), 2);
}

#[test]
fn get_reads_cross_session_record() {
    let index = Arc::new(RecordIndex::in_memory());
    let bank = Bank::new(tags("s1", "p1"));
    let later = bank.sibling(tags("s2", "p1"));
    let stranger = bank.sibling(tags("s3", "p2"));
    let writer = service(bank, &index, Arc::new(MemoryDocumentStore::default()));
    let stored = call(
        &writer,
        "memory.propose",
        pitfall("bracket the pkill pattern"),
    )
    .unwrap();
    let id = stored.at("memoryId").as_str().unwrap().to_string();
    let reader = service(later, &index, Arc::new(MemoryDocumentStore::default()));
    let read = call(&reader, "memory.get", json!({"id": id})).unwrap();
    assert_eq!(
        read.at("content").as_str(),
        Some("bracket the pkill pattern")
    );
    assert_eq!(read.at("state").as_str(), Some("stored"));
    assert_eq!(read.at("scope").as_str(), Some("project"));
    assert_eq!(
        read.at("record").at("key").as_str(),
        Some("pkill-self-match")
    );
    // Another project's session cannot read it.
    let other = service(stranger, &index, Arc::new(MemoryDocumentStore::default()));
    assert_eq!(
        call(&other, "memory.get", json!({"id": id})),
        Err("Memory operation did not complete (UNKNOWN_MEMORY)".into())
    );
}

#[test]
fn typed_record_with_secret_is_refused() {
    let index = Arc::new(RecordIndex::in_memory());
    let bank = Bank::new(tags("s1", "p1"));
    let retains = bank.retains.clone();
    let memory = service(bank, &index, Arc::new(MemoryDocumentStore::default()));
    let secret = format!("when using api_key={}", "Zx9".repeat(6));
    let refused = call(
        &memory,
        "memory.propose",
        with(pitfall("harmless"), "situation", json!(secret)),
    )
    .unwrap();
    assert_eq!(refused.at("state").as_str(), Some("sensitive"));
    assert_eq!(refused.at("record").at("indexed").as_bool(), Some(false));
    let token = format!("sk-{}", "a1B2c3D4".repeat(3));
    let refused =
        call(&memory, "memory.propose", pitfall(&format!("use {token}"))).unwrap();
    assert_eq!(refused.at("state").as_str(), Some("sensitive"));
    assert!(retains.lock().unwrap().is_empty());
    assert!(index.entries().unwrap().is_empty());
}

#[test]
fn forget_and_correct_keep_index_in_step() {
    let index = Arc::new(RecordIndex::in_memory());
    let memory = service(
        Bank::new(tags("s1", "p1")),
        &index,
        Arc::new(MemoryDocumentStore::default()),
    );
    let stored = call(&memory, "memory.propose", pitfall("short")).unwrap();
    let id = stored.at("memoryId").clone();
    // A pitfall stays a pitfall: its correction is held to the 1 KiB cap.
    assert_eq!(
        call(
            &memory,
            "memory.correct",
            json!({"id": id, "text": "x".repeat(1025), "evidence": [{"ref": "r"}]})
        ),
        Err("Memory operation did not complete (INVALID_INPUT)".into())
    );
    let corrected = call(
        &memory,
        "memory.correct",
        json!({"id": id, "text": "better", "evidence": [{"ref": "r"}]}),
    )
    .unwrap();
    assert_eq!(corrected.at("record").at("type").as_str(), Some("pitfall"));
    assert_eq!(
        index.entries().unwrap()[0].text_hash,
        jsrt::hash::sha256_hex(b"better")
    );
    let forgotten = call(&memory, "memory.forget", json!({"id": id})).unwrap();
    assert_eq!(forgotten.at("state").as_str(), Some("forgotten"));
    assert!(index.entries().unwrap().is_empty());
    // A new propose of the key is a new document.
    let fresh = call(&memory, "memory.propose", pitfall("again")).unwrap();
    assert_eq!(fresh.at("kind").as_str(), Some("propose"));
    assert_ne!(fresh.at("memoryId"), &id);
}

#[test]
fn record_index_file_is_locked() {
    let dir = crate::common::tempdir().unwrap();
    let path = dir.path().join("memory/records.json");
    let a = Arc::new(RecordIndex::file(&path));
    let b = Arc::new(RecordIndex::file(&path));
    let memory_a = service(
        Bank::new(tags("s1", "p1")),
        &a,
        Arc::new(MemoryDocumentStore::default()),
    );
    let memory_b = service(
        Bank::new(tags("s2", "p1")),
        &b,
        Arc::new(MemoryDocumentStore::default()),
    );
    // Both sessions write at once; neither loses the other's records.
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for n in 0..10 {
                let payload = with(pitfall("a"), "key", json!(format!("a-{n}")));
                call(&memory_a, "memory.propose", payload).unwrap();
            }
        });
        scope.spawn(|| {
            for n in 0..10 {
                let payload = with(pitfall("b"), "key", json!(format!("b-{n}")));
                call(&memory_b, "memory.propose", payload).unwrap();
            }
        });
    });
    assert_eq!(RecordIndex::file(&path).entries().unwrap().len(), 20);
    let saved: JsonValue =
        ultron_json::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(saved.at("version").as_i64(), Some(1));
}

#[test]
fn globs_match_repository_paths() {
    for (pattern, hits, misses) in [
        (
            "**/*.rs",
            &["src/main.rs", "main.rs", "a/b/c.rs"][..],
            &["src/main.py", "src/main.rsx"][..],
        ),
        (
            "src/**/*.rs",
            &["src/bin/main.rs", "src/main.rs"],
            &["tests/main.rs", "src2/main.rs"],
        ),
        (
            "scripts/*.sh",
            &["scripts/run.sh"],
            &["scripts/nested/run.sh", "scripts/run.shx"],
        ),
        (
            "Cargo.toml",
            &["Cargo.toml"],
            &["crates/app/Cargo.toml", "Cargo_toml"],
        ),
        (
            "docs/**",
            &["docs/a.md", "docs/x/y.md"],
            &["docsx/a.md", "src/docs/a.md"],
        ),
        ("src/?.ts", &["src/a.ts"], &["src/ab.ts", "src/a/b.ts"]),
        ("src/[ab].ts", &["src/a.ts", "src/b.ts"], &["src/c.ts"]),
        ("src/[!ab].ts", &["src/c.ts"], &["src/a.ts", "src//.ts"]),
        (
            "web/*.{ts,tsx}",
            &["web/a.ts", "web/a.tsx"],
            &["web/a.js", "web/a.t"],
        ),
        ("a+b (1).txt", &["a+b (1).txt"], &["aab (1).txt"]),
    ] {
        for hit in hits {
            assert!(glob_matches(pattern, hit), "{pattern} must match {hit}");
        }
        for miss in misses {
            assert!(
                !glob_matches(pattern, miss),
                "{pattern} must not match {miss}"
            );
        }
    }
}

fn indexed(
    id: &str,
    globs: &[&str],
    scope: &str,
    tag: &str,
) -> kernel_apis::memory_records::IndexEntry {
    kernel_apis::memory_records::IndexEntry {
        id: id.into(),
        typed: kernel_apis::memory_records::Typed {
            kind: "pitfall".into(),
            key: None,
            situation: format!("situation of {id}"),
            path_globs: globs.iter().map(std::string::ToString::to_string).collect(),
            source: None,
        },
        scope: scope.into(),
        tags: vec![tag.into()],
        text_hash: "0".repeat(64),
        updated_at: String::new(),
    }
}

#[test]
fn pointers_capped_deduped_and_scoped() {
    let index = Arc::new(RecordIndex::in_memory());
    for n in 1..=5 {
        index
            .upsert(indexed(
                &format!("m{n}"),
                &["src/**/*.rs"],
                "project",
                "ultron:project:p1",
            ))
            .unwrap();
    }
    index
        .upsert(indexed(
            "other",
            &["src/**/*.rs"],
            "project",
            "ultron:project:p2",
        ))
        .unwrap();
    index
        .upsert(indexed(
            "docs",
            &["docs/*.md"],
            "global",
            "ultron:global:home",
        ))
        .unwrap();
    index
        .upsert(indexed("unscoped", &[], "project", "ultron:project:p1"))
        .unwrap();
    let pointers =
        MemoryPointers::new(index.clone(), tags("s1", "p1").as_object().unwrap().clone());
    let cwd = Path::new("/w");
    let changes = |files: &[&str], checked: &[&str]| CellChanges {
        files: files.iter().map(|f| cwd.join(f)).collect(),
        checked: checked.iter().map(|f| cwd.join(f)).collect(),
        deleted: vec![cwd.join("src/gone.rs")],
        complete: true,
    };
    assert_eq!(
        pointers.cell_changed(&changes(&["src/lib.rs"], &[]), cwd, "main"),
        vec![
            "[memory] m1 pitfall: situation of m1",
            "[memory] m2 pitfall: situation of m2",
            "[memory] m3 pitfall: situation of m3",
        ]
    );
    // Once per record: the next change points at the rest; a checked write counts like any other change.
    assert_eq!(
        pointers.cell_changed(&changes(&[], &["src/main.rs", "docs/a.md"]), cwd, "main"),
        vec![
            "[memory] m4 pitfall: situation of m4",
            "[memory] m5 pitfall: situation of m5",
            "[memory] docs pitfall: situation of docs",
        ]
    );
    assert!(
        pointers
            .cell_changed(&changes(&["src/lib.rs", "docs/a.md"], &[]), cwd, "main")
            .is_empty()
    );
    // Deleted files and files outside the directory point at nothing.
    let fresh = MemoryPointers::new(index, tags("s1", "p1").as_object().unwrap().clone());
    let outside = CellChanges {
        files: vec![PathBuf::from("/elsewhere/src/lib.rs")],
        checked: Vec::new(),
        deleted: vec![cwd.join("src/lib.rs")],
        complete: true,
    };
    assert!(fresh.cell_changed(&outside, cwd, "main").is_empty());
    assert!(file_pointers_enabled(&json!({})));
    assert!(file_pointers_enabled(
        &json!({"memory": {"filePointers": true}})
    ));
    assert!(!file_pointers_enabled(
        &json!({"memory": {"filePointers": false}})
    ));
    let filters = tags("s1", "p1").as_object().unwrap().clone();
    let off = json!({"memory": {"filePointers": false}});
    assert!(
        session_pointers(&off, Arc::new(RecordIndex::in_memory()), filters.clone())
            .is_none()
    );
    let on =
        session_pointers(&json!({}), Arc::new(RecordIndex::in_memory()), filters).unwrap();
    assert!(on.enabled());
}

/// The observer through `FileHooks`: snapshots taken because it watches, its lines delivered verbatim with the
/// lane's pending findings.
#[test]
fn pointers_reach_file_hooks() {
    let index = Arc::new(RecordIndex::in_memory());
    index
        .upsert(indexed("m1", &["src/*.rs"], "project", "ultron:project:p1"))
        .unwrap();
    let pictures: Arc<Mutex<Vec<BTreeMap<String, String>>>> = Arc::new(Mutex::new(vec![
        BTreeMap::new(),
        BTreeMap::from([("src/lib.rs".to_string(), "1".to_string())]),
    ]));
    let source = pictures;
    let hooks = FileHooks::with_snapshots(
        "/w",
        Arc::new(move |root: &Path| {
            let mut pictures = source.lock().unwrap();
            let entries = if pictures.len() > 1 {
                pictures.remove(0)
            } else {
                pictures[0].clone()
            };
            Ok(Snapshot {
                root: root.to_path_buf(),
                entries,
                complete: true,
            })
        }),
    );
    assert!(!hooks.watches_cells());
    let pointers = Arc::new(MemoryPointers::new(
        index,
        tags("s1", "p1").as_object().unwrap().clone(),
    ));
    hooks.observe(pointers);
    assert!(hooks.watches_cells());
    hooks.cell_started("main");
    hooks.cell_ended("main");
    hooks.settled();
    assert_eq!(
        hooks.take_pending("main").as_deref(),
        Some("[memory] m1 pitfall: situation of m1")
    );
    assert_eq!(hooks.take_pending("main"), None);
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

#[test]
fn import_reads_claude_code_notes() {
    let dir = crate::common::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap().join("home");
    let checkout = home.join("src/my-app");
    std::fs::create_dir_all(&checkout).unwrap();
    let encoded = checkout.display().to_string().replace('/', "-");
    let memory = home.join(".claude/projects").join(&encoded).join("memory");
    write(&memory.join("MEMORY.md"), "- [Index](a.md)\n");
    write(
        &memory.join("build.md"),
        concat!(
            "---\nname: Build Steps\ndescription: when building the app\n",
            "metadata:\n  type: project\n---\n\nRun make build.\n",
        ),
    );
    write(
        &memory.join("style.md"),
        "---\nname: style\ndescription: writing code\ntype: feedback\n---\nNo emojis.\n",
    );
    write(
        &memory.join("plain.md"),
        "Just a note without frontmatter.\n",
    );
    write(&memory.join("empty.md"), "---\nname: empty\n---\n\n");
    write(&memory.join("old/stale.md"), "superseded\n");
    write(&memory.join(".hidden.md"), "hidden\n");
    write(
        &memory.join("nested/deep.md"),
        "---\nname: deep\n---\nDeep note.\n",
    );

    let orphan = home.join(".claude/projects/-nowhere-at-all/memory");
    write(&orphan.join("x.md"), "orphan note\n");
    let root = memory_import::notes_root(Harness::ClaudeCode, &home, &|_| None);
    assert_eq!(root, home.join(".claude/projects"));
    let sources = memory_import::discover(Harness::ClaudeCode, &root);
    assert_eq!(sources.len(), 2);
    let project = sources.iter().find(|s| s.directory == memory).unwrap();
    assert_eq!(project.project.as_deref(), Some(checkout.as_path()));
    assert_eq!(
        sources
            .iter()
            .find(|s| s.directory == orphan)
            .unwrap()
            .project,
        None
    );
    let notes = project.read().unwrap();
    let summary: Vec<(&str, &str, &str, &str)> = notes
        .iter()
        .map(|n| {
            (
                n.key.as_str(),
                n.kind,
                n.situation.as_str(),
                n.content.as_str(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            (
                "build-steps",
                "fact",
                "when building the app",
                "Run make build."
            ),
            ("deep", "reference", "", "Deep note."),
            ("plain", "reference", "", "Just a note without frontmatter."),
            ("style", "preference", "writing code", "No emojis."),
        ]
    );
    // CLAUDE_CONFIG_DIR moves the configuration directory.
    let moved = memory_import::notes_root(Harness::ClaudeCode, &home, &|key| {
        (key == "CLAUDE_CONFIG_DIR").then(|| "/elsewhere/claude".to_string())
    });
    assert_eq!(moved, PathBuf::from("/elsewhere/claude/projects"));
}

#[test]
fn import_reads_codex_memories() {
    let dir = crate::common::tempdir().unwrap();
    let home = dir.path().join("home");
    let memories = home.join(".codex/memories");
    write(
        &memories.join("memory_summary.md"),
        concat!(
            "# Summary\n\n## User Profile\nA backend engineer.\nWorks in Rust.\n\n",
            "## User preferences\n- Short answers\n  without filler\n- Tests first\n\n",
            "## General Tips\n- Run the linter before committing\n## Other\n- ignored\n",
        ),
    );
    write(
        &memories.join("MEMORY.md"),
        concat!(
            "## Task 2: Fix the flaky build\n\n",
            "## Reusable knowledge\n",
            "- The cache lives in target/ [Task 2]\n",
            "- Unknown tag stays [Task 9]\n\n",
            "## Failures and how to do differently\n",
            "- Do not pkill -f the shell\n\n",
            "## User preferences\n- [Task 2]\n",
        ),
    );
    let root = memory_import::notes_root(Harness::Codex, &home, &|_| None);
    let sources = memory_import::discover(Harness::Codex, &root);
    assert_eq!(sources.len(), 1);
    let notes = sources[0].read().unwrap();
    let summary: Vec<(&str, &str, &str)> = notes
        .iter()
        .map(|n| (n.kind, n.situation.as_str(), n.content.as_str()))
        .collect();
    assert_eq!(
        summary,
        vec![
            (
                "fact",
                "who the user is, as Codex summarized it",
                "A backend engineer. Works in Rust."
            ),
            (
                "preference",
                "how the user wants work done, as Codex summarized it",
                "Short answers without filler"
            ),
            (
                "preference",
                "how the user wants work done, as Codex summarized it",
                "Tests first"
            ),
            (
                "procedure",
                "working practice Codex learned across tasks",
                "Run the linter before committing"
            ),
            (
                "fact",
                "Codex task: Fix the flaky build",
                "The cache lives in target/"
            ),
            (
                "fact",
                "from the user's Codex task memory",
                "Unknown tag stays"
            ),
            (
                "pitfall",
                "from the user's Codex task memory",
                "Do not pkill -f the shell"
            ),
        ]
    );
    assert_eq!(notes[0].key, "codex-user-profile");
    assert_eq!(notes[2].key, "codex-pref-tests-first");
    assert!(memory_import::discover(Harness::Codex, &home.join("nothing")).is_empty());
    let moved = memory_import::notes_root(Harness::Codex, &home, &|key| {
        (key == "CODEX_HOME").then(|| "/c".into())
    });
    assert_eq!(moved, PathBuf::from("/c/memories"));
}

#[test]
fn import_plan_keys_refusals_and_reruns() {
    let dir = crate::common::tempdir().unwrap();
    let home = dir.path().join("home");
    let memories = home.join(".codex/memories");
    let token = format!("ghp_{}", "a".repeat(36));
    write(
        &memories.join("MEMORY.md"),
        &format!(
            concat!(
                "## Reusable knowledge\n- Same bullet\n- Same bullet\n",
                "- The token is {token}\n\n",
                "## Failures and how to do differently\n- {body}\n",
            ),
            token = token,
            body = "long ".repeat(250),
        ),
    );
    let sources = memory_import::discover(Harness::Codex, &memories);
    let index = Arc::new(RecordIndex::in_memory());
    let filters = |_: Option<&Path>| tags("import", "p1").as_object().unwrap().clone();
    let plan = memory_import::plan(&sources, &home, &index, &filters).unwrap();
    assert_eq!(plan.len(), 4);
    let keys: Vec<&str> = plan
        .iter()
        .map(|p| p.typed.key.as_deref().unwrap())
        .collect();
    assert!(
        keys[0].starts_with("codex-fact-same-bullet-")
            && keys[0].len() == "codex-fact-same-bullet-".len() + 12
    );
    assert_ne!(keys[0], keys[1], "a repeated note gets its own key");
    assert_eq!(plan[0].action, Action::Add);
    assert_eq!(plan[1].action, Action::Add);
    assert_eq!(
        plan[2].action,
        Action::Refuse("holds a secret or personal identifier".into())
    );
    assert_eq!(
        plan[3].action,
        Action::Refuse("over the 1024-byte cap of a pitfall record".into())
    );
    assert_eq!(plan[0].scope, "global");
    assert_eq!(
        plan[0].typed.source.as_deref(),
        Some("Codex ~/.codex/memories/MEMORY.md")
    );

    let memory = service(
        Bank::new(tags("import", "p1")),
        &index,
        Arc::new(MemoryDocumentStore::default()),
    );
    let stored = memory_import::import_one(&memory, &plan[0]).unwrap();
    assert_eq!(stored.at("state").as_str(), Some("stored"));
    assert_eq!(stored.at("evidenceClass").as_str(), Some("user_statement"));
    assert_eq!(
        stored.at("record").at("source").as_str(),
        Some("Codex ~/.codex/memories/MEMORY.md")
    );
    let rerun = memory_import::plan(&sources, &home, &index, &filters).unwrap();
    assert_eq!(
        rerun[0].action,
        Action::Unchanged(stored.at("memoryId").as_str().unwrap().into())
    );
    assert_eq!(rerun[1].action, Action::Add);
    let mut entry = index.entries().unwrap().remove(0);
    entry.text_hash = "f".repeat(64);
    index.upsert(entry).unwrap();
    let changed = memory_import::plan(&sources, &home, &index, &filters).unwrap();
    assert_eq!(
        changed[0].action,
        Action::Replace(stored.at("memoryId").as_str().unwrap().into())
    );
}

#[test]
fn get_reads_visible_docs_with_isolation() {
    let index = Arc::new(RecordIndex::in_memory());
    let bank = Bank::new(tags("s1", "p1"));
    let seed_docs = [
        ("imported-global", "Global template text", "ultron:global:home"),
        ("other-session-project", "Shared project fact", "ultron:project:p1"),
        ("own-session-doc", "Current session note", "ultron:session:s1"),
        ("other-project-doc", "Secret p2 fact", "ultron:project:p2"),
        ("other-session-doc", "Private s2 note", "ultron:session:s2"),
    ];
    for (id, text, tag) in seed_docs {
        bank.docs
            .lock()
            .unwrap()
            .insert(id.into(), (text.into(), json!([tag])));
    }

    let store = Arc::new(MemoryDocumentStore::default());
    let borrowed_bank = bank.sibling(tags("s2", "p1"));
    let reader = service(bank, &index, store.clone());

    let global_read =
        call(&reader, "memory.get", json!({"id": "imported-global"})).unwrap();
    assert_eq!(
        global_read,
        json!({
            "id": "imported-global",
            "scope": "global",
            "state": "stored",
            "operation": null,
            "content": "Global template text",
        })
    );

    let project_read = call(
        &reader,
        "memory.get",
        json!({"id": "other-session-project"}),
    )
    .unwrap();
    assert_eq!(project_read.at("scope").as_str(), Some("project"));
    assert_eq!(
        project_read.at("content").as_str(),
        Some("Shared project fact")
    );
    assert_eq!(project_read.at("state").as_str(), Some("stored"));
    assert!(project_read.at("operation").is_null());

    let session_read =
        call(&reader, "memory.get", json!({"id": "own-session-doc"})).unwrap();
    assert_eq!(session_read.at("scope").as_str(), Some("session"));
    assert_eq!(
        session_read.at("content").as_str(),
        Some("Current session note")
    );

    for denied in ["other-project-doc", "other-session-doc", "does-not-exist"] {
        assert_eq!(
            call(&reader, "memory.get", json!({"id": denied})),
            Err("Memory operation did not complete (UNKNOWN_MEMORY)".into()),
            "memory.get must reject inaccessible or missing id {denied}"
        );
    }

    let stored = call(
        &reader,
        "memory.propose",
        json!({"text": "Owned fact", "scope": "session", "evidence": [{"ref": "notes.md"}]}),
    )
    .unwrap();
    let owned_id = stored.at("memoryId").as_str().unwrap().to_string();
    call(&reader, "memory.forget", json!({"id": owned_id})).unwrap();
    assert_eq!(
        call(&reader, "memory.get", json!({"id": owned_id})),
        Err("Memory operation did not complete (FORGOTTEN)".into()),
        "forgotten journal-owned id must still return FORGOTTEN"
    );

    let borrowed = service(borrowed_bank, &index, store);
    let owned_other = call(
        &reader,
        "memory.propose",
        json!({"text": "Session s1 only", "scope": "session", "evidence": [{"ref": "notes.md"}]}),
    )
    .unwrap();
    assert_eq!(
        call(
            &borrowed,
            "memory.get",
            json!({"id": owned_other.at("memoryId")})
        ),
        Err("Memory operation did not complete (UNSUPPORTED_SCOPE)".into()),
        "borrowed journal with mismatched scope tags must still return UNSUPPORTED_SCOPE"
    );
}
