//! The memorantado client over the in-process fake: Ultron's Hindsight-shaped calls as memorantado requests, claim
//! curation, file-snapshot evidence, errors and the outage pause.

use crate::fake::FakeMemorantado;
use crate::tempdir::{arr, at, obj, parse_json};
use kernel::Signal;
use kernel_apis::MemoryBackend;
use kernel_apis::memory::OUTAGE_PAUSE_AFTER as PAUSE_AFTER;
use memorantado::{MemorantadoBackend, MemorantadoOptions};
use std::sync::Arc;
use ultron_json::{JsonMap, JsonValue};

fn scopes() -> JsonValue {
    obj([
        ("session", arr(["ultron:session:s1".into()])),
        ("project", arr(["ultron:project:p1".into()])),
        ("global", arr(["ultron:global:g1".into()])),
    ])
}

fn backend(fake: &FakeMemorantado) -> MemorantadoBackend {
    let mut options = MemorantadoOptions::new(
        "http://memo.test",
        "ultron",
        scopes().as_object().unwrap().clone(),
    );
    options.transport = Some(Arc::new(fake.clone()));
    MemorantadoBackend::new(options).unwrap()
}

fn sig() -> Signal {
    Signal::new()
}

fn keep(
    backend: &MemorantadoBackend,
    key: &str,
    text: &str,
    scope: &str,
    metadata: JsonValue,
) -> JsonValue {
    let scope_tags = at(&scopes(), scope).clone();
    let item = obj([
        ("content", text.into()),
        ("document_id", key.into()),
        ("tags", scope_tags),
        ("update_mode", "replace".into()),
        ("metadata", metadata),
    ]);
    backend
        .retain(&obj([("items", arr([item])), ("async", true.into())]), &sig())
        .unwrap()
}

#[test]
fn retain_keyed_claim_sync() {
    let fake = FakeMemorantado::new();
    let client = backend(&fake);
    let metadata = obj([
        ("ultron_operation", "op-1".into()),
        ("ultron_type", "procedure".into()),
        ("ultron_situation", "before a commit".into()),
    ]);
    let answer = keep(
        &client,
        "doc-1",
        "Run cargo fmt before committing",
        "project",
        metadata,
    );
    assert_eq!(answer, parse_json(r#"{"success": true, "async": false}"#));
    let sent = fake.captured().pop().unwrap();
    assert_eq!(
        (sent.method.as_str(), sent.path.as_str()),
        ("POST", "/semantic-memories")
    );
    assert_eq!(sent.query.get("project").and_then(JsonValue::as_str), Some("ultron"));
    let body = sent.body.unwrap();
    assert_eq!(at(&body, "project"), &JsonValue::from("ultron"));
    assert_eq!(at(&body, "key"), &JsonValue::from("doc-1"));
    assert_eq!(at(&body, "kind"), &JsonValue::from("procedure"));
    assert_eq!(at(&body, "subject"), &JsonValue::from("before a commit"));
    assert_eq!(at(&body, "predicate"), &JsonValue::from("procedure"));
    assert_eq!(at(&body, "scope"), &JsonValue::from("project"));
    assert!(
        at(&body, "object").is_null(),
        "no object: claims never conflict by themselves"
    );
    assert_eq!(at(&body, "tags"), &parse_json(r#"["ultron:project:p1"]"#));

    keep(
        &client,
        "doc-1",
        "Run cargo fmt --all before committing",
        "project",
        parse_json("{}"),
    );
    let current = fake.active("doc-1").unwrap();
    assert_eq!(
        at(&current, "content"),
        &JsonValue::from("Run cargo fmt --all before committing")
    );
    assert_eq!(fake.lock().memories.len(), 2);
    keep(
        &client,
        "doc-1",
        "Run cargo fmt --all before committing",
        "project",
        parse_json("{}"),
    );
    assert_eq!(fake.lock().memories.len(), 2);
}

#[test]
fn append_retain_creates_episode() {
    let fake = FakeMemorantado::new();
    let client = backend(&fake);
    let item = obj([
        ("content", "summary".into()),
        ("document_id", "ultron:session:s1:summaries".into()),
        ("tags", at(&scopes(), "project").clone()),
        ("update_mode", "append".into()),
        ("metadata", parse_json(r#"{"ultron_source": "auto"}"#)),
    ]);
    client.retain(&obj([("items", arr([item]))]), &sig()).unwrap();
    let body = fake.captured().pop().unwrap().body.unwrap();
    assert_eq!(at(&body, "session"), &JsonValue::from("ultron:session:s1:summaries"));
    assert_eq!(at(&body, "extract"), &JsonValue::from(false));
    assert_eq!(at(&body, "source"), &JsonValue::from("ultron:auto"));
    assert_eq!(fake.lock().episodes.len(), 1);
}

#[test]
fn recall_maps_memories_and_episodes() {
    let fake = FakeMemorantado::new();
    let client = backend(&fake);
    keep(
        &client,
        "doc-p",
        "The build uses nextest",
        "project",
        parse_json(r#"{"ultron_operation": "op-p"}"#),
    );
    keep(
        &client,
        "doc-g",
        "The user wants nextest output short",
        "global",
        parse_json("{}"),
    );
    keep(&client, "doc-s", "nextest in this session", "session", parse_json("{}"));
    let episode_item = obj([
        ("content", "nextest flaked once".into()),
        ("document_id", "s".into()),
        ("tags", at(&scopes(), "project").clone()),
        ("update_mode", "append".into()),
    ]);
    client
        .retain(&obj([("items", arr([episode_item]))]), &sig())
        .unwrap();

    let tags = parse_json(r#"["ultron:project:p1", "ultron:global:g1"]"#);
    let answer = client
        .recall(
            &obj([
                ("query", "nextest".into()),
                ("tags", tags.clone()),
                ("tags_match", "any_strict".into()),
                ("max_tokens", 1024_u64.into()),
                ("types", parse_json(r#"["observation", "world", "experience"]"#)),
                ("min_scores", parse_json(r#"{"final": 0.005}"#)),
            ]),
            &sig(),
        )
        .unwrap();
    let body = fake.captured().pop().unwrap().body.unwrap();
    assert_eq!(at(&body, "tagsMatch"), &JsonValue::from("any"));
    assert_eq!(at(&body, "tokenBudget"), &JsonValue::from(1024_u64));
    assert!(body.get("min_scores").is_none());
    let results = at(&answer, "results").as_array().unwrap();
    let texts: Vec<&str> = results
        .iter()
        .map(|entry| at(entry, "text").as_str().unwrap())
        .collect();
    assert_eq!(
        texts,
        [
            "The build uses nextest",
            "The user wants nextest output short",
            "nextest flaked once"
        ]
    );
    assert_eq!(at(&results[0], "document_id"), &JsonValue::from("doc-p"));
    assert_eq!(at(&results[0], "type"), &JsonValue::from("world"));
    assert_eq!(
        at(at(&results[0], "metadata"), "ultron_operation"),
        &JsonValue::from("op-p")
    );
    assert!(at(&results[0], "id").as_str().unwrap().parse::<u64>().is_ok());
    assert_eq!(at(&results[2], "type"), &JsonValue::from("experience"));
    assert!(at(&results[2], "document_id").is_null());
    assert!(
        at(&results[0], "confirmedAt").is_string(),
        "a memory's confirmation time comes back for the decay check"
    );

    let worlds = client
        .recall(
            &obj([
                ("query", "nextest".into()),
                ("tags", tags),
                ("tags_match", "exact".into()),
                ("types", parse_json(r#"["world"]"#)),
            ]),
            &sig(),
        )
        .unwrap();
    assert_eq!(
        at(&fake.captured().pop().unwrap().body.unwrap(), "tagsMatch"),
        &JsonValue::from("exact")
    );
    assert!(
        at(&worlds, "results")
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| at(entry, "type").as_str() == Some("world"))
    );
}

#[test]
fn file_evidence_snapshotted_and_cited() {
    let fake = FakeMemorantado::new();
    let client = backend(&fake);
    let evidence = parse_json(
        r#"[
            {"source": "repo://src/a.rs", "content": "fn a() {}\n", "quote": "fn a()"},
            {"source": "repo://src/b.rs", "content": "fn b() {}\n", "quote": "fn b()"}
        ]"#,
    );
    let item = obj([
        ("content", "a and b exist".into()),
        ("document_id", "doc-e".into()),
        ("tags", at(&scopes(), "project").clone()),
        ("update_mode", "replace".into()),
        ("metadata", parse_json("{}")),
        ("evidence", evidence),
    ]);
    client.retain(&obj([("items", arr([item]))]), &sig()).unwrap();
    let paths: Vec<String> = fake
        .captured()
        .iter()
        .map(|call| format!("{} {}", call.method, call.path))
        .collect();
    let memory = fake.active("doc-e").unwrap();
    let id = at(&memory, "id").as_u64().unwrap();
    assert_eq!(
        paths,
        [
            "POST /file-snapshots".to_string(),
            "POST /file-snapshots".into(),
            "POST /semantic-memories".into(),
            format!("POST /semantic-memories/{id}/confirm"),
        ]
    );
    let quotes: Vec<&JsonValue> = at(&memory, "evidence")
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| at(entry, "quote"))
        .collect();
    assert_eq!(quotes, [&JsonValue::from("fn a()"), &JsonValue::from("fn b()")]);
    assert_eq!(fake.lock().snapshots.len(), 2);
    assert!(memory.get("body").is_none());

    keep(&client, "doc-f", "other", "project", parse_json("{}"));
    let confirm_evidence = obj([(
        "evidence",
        arr([obj([
            ("source", "repo://src/a.rs".into()),
            ("content", "fn a() {}\n".into()),
            ("quote", "fn a()".into()),
        ])]),
    )]);
    client.confirm(&id.to_string(), &confirm_evidence, &sig()).unwrap();
    assert_eq!(fake.lock().snapshots.len(), 2);
}

#[test]
fn get_delete_and_mental_models() {
    let fake = FakeMemorantado::new();
    let client = backend(&fake);
    keep(
        &client,
        "doc-1",
        "first",
        "project",
        parse_json(r#"{"ultron_through": "entry-9"}"#),
    );
    keep(
        &client,
        "doc-1",
        "second",
        "project",
        parse_json(r#"{"ultron_through": "entry-9"}"#),
    );
    let got = client.get("doc-1", &sig()).unwrap();
    let expected = obj([
        ("id", "doc-1".into()),
        ("original_text", "second".into()),
        ("tags", arr(["ultron:project:p1".into()])),
        ("document_metadata", obj([("ultron_through", "entry-9".into())])),
    ]);
    assert_eq!(got, expected);
    assert_eq!(client.get("missing", &sig()).unwrap_err(), "HTTP_ERROR");
    assert_eq!(
        client.delete("doc-1", &sig()).unwrap(),
        parse_json(r#"{"success": true, "document_id": "doc-1", "memory_units_deleted": 1}"#)
    );
    assert!(fake.lock().memories.is_empty(), "the superseded version goes too");
    assert_eq!(
        at(&client.delete("doc-1", &sig()).unwrap(), "memory_units_deleted").as_u64(),
        Some(0)
    );

    assert!(client.mental_model("ultron-project-p1", &sig()).unwrap().is_null());
    assert_eq!(
        client
            .create_mental_model(&parse_json(r#"{"id": "x"}"#), &sig())
            .unwrap(),
        parse_json("{}")
    );
    keep(
        &client,
        "ultron-project-p1",
        "Brief text",
        "project",
        parse_json(r#"{"ultron_page": "brief"}"#),
    );
    let model = client.mental_model("ultron-project-p1", &sig()).unwrap();
    assert_eq!(at(&model, "content"), &JsonValue::from("Brief text"));
    assert_eq!(at(&model, "writer"), &JsonValue::from("dreaming"));
    assert!(at(&model, "last_refreshed_at").is_string());
    assert_eq!(
        at(&fake.active("ultron-project-p1").unwrap(), "kind"),
        &JsonValue::from("brief")
    );
    assert!(!client.supports("operation"));
    assert!(client.supports("claims") && client.supports("fileEvidence"));
    assert_eq!(client.reflect(&parse_json("{}"), &sig()).unwrap_err(), "UNSUPPORTED_API");
}

#[test]
fn curation_lifecycle_and_conflicts() {
    let fake = FakeMemorantado::new();
    let client = backend(&fake);
    let old = fake.seed(parse_json(
        r#"{"content": "old claim", "tags": ["ultron:project:p1"], "key": "k-old"}"#,
    ));
    fake.lock().now += 86_400_000;
    let new = fake.seed(parse_json(
        r#"{"content": "new claim", "tags": ["ultron:project:p1"], "key": "k-new"}"#,
    ));
    fake.seed(parse_json(r#"{"content": "global claim", "tags": ["ultron:global:g1"]}"#));

    let list_req = obj([
        ("tags", arr(["ultron:project:p1".into()])),
        ("status", "active".into()),
        ("sort", "confirmed".into()),
        ("limit", 10_u64.into()),
    ]);
    let listed = client.list(&list_req, &sig()).unwrap();
    let query = &fake.captured().pop().unwrap().query;
    assert_eq!(query.get("tags").and_then(JsonValue::as_str), Some("ultron:project:p1"));
    assert_eq!(query.get("tagsMatch").and_then(JsonValue::as_str), Some("any"));
    assert_eq!(query.get("sort").and_then(JsonValue::as_str), Some("confirmed"));
    let claims = at(&listed, "claims").as_array().unwrap();
    assert_eq!(claims.len(), 2);
    assert_eq!(at(&claims[0], "id"), &JsonValue::from(old.to_string()));
    assert_eq!(at(&claims[0], "text"), &JsonValue::from("old claim"));
    assert_eq!(at(&claims[0], "key"), &JsonValue::from("k-old"));
    assert_eq!(at(&claims[0], "metadata"), &parse_json("{}"));

    let confirmed = client.confirm(&old.to_string(), &parse_json("{}"), &sig()).unwrap();
    assert!(at(&confirmed, "lastConfirmedAt").is_string());
    let revised = client
        .supersede(
            &new.to_string(),
            &parse_json(r#"{"text": "newer claim", "metadata": {"a": "b"}}"#),
            &sig(),
        )
        .unwrap();
    assert_eq!(at(&revised, "text"), &JsonValue::from("newer claim"));
    assert_eq!(at(&revised, "key"), &JsonValue::from("k-new"));
    assert_eq!(at(&revised, "tags"), &parse_json(r#"["ultron:project:p1"]"#));
    let conflict = client
        .conflict(
            &obj([
                ("id", old.to_string().into()),
                ("conflictingId", at(&revised, "id").clone()),
                ("reason", "they disagree".into()),
            ]),
            &sig(),
        )
        .unwrap();
    assert_eq!(at(&conflict, "resolutionStatus"), &JsonValue::from("open"));
    let retired = client
        .curate(
            &old.to_string(),
            &parse_json(r#"{"state": "invalidated", "reason": "wrong"}"#),
            &sig(),
        )
        .unwrap();
    assert_eq!(at(&retired, "status"), &JsonValue::from("invalidated"));
    let unit = client.unit(&old.to_string(), &sig()).unwrap();
    assert_eq!(at(&unit, "text"), &JsonValue::from("old claim"));
    assert_eq!(at(&unit, "type"), &JsonValue::from("world"));
    assert_eq!(client.unit("unit-abc", &sig()).unwrap_err(), "UNKNOWN_MEMORY");
    assert_eq!(
        client.list(&parse_json(r#"{"tags": []}"#), &sig()).unwrap_err(),
        "UNSUPPORTED_SCOPE"
    );
}

#[test]
fn errors_and_outage_pause() {
    let fake = FakeMemorantado::new();
    let client = backend(&fake);
    fake.lock().fail_next.push("POST /semantic-memories".into());
    let item = obj([
        ("content", "x".into()),
        ("document_id", "d".into()),
        ("tags", at(&scopes(), "project").clone()),
        ("update_mode", "replace".into()),
    ]);
    let error = client
        .retain(&obj([("items", arr([item]))]), &sig())
        .unwrap_err();
    assert_eq!(error, "HTTP_ERROR");

    fake.lock().down = true;
    for _ in 0..PAUSE_AFTER {
        assert_eq!(client.get("d", &sig()).unwrap_err(), "HTTP_ERROR");
    }
    fake.lock().down = false;
    let before = fake.captured().len();
    assert_eq!(client.get("d", &sig()).unwrap_err(), "HTTP_ERROR");
    assert_eq!(fake.captured().len(), before, "a paused client sends nothing");

    let aborted = Signal::new();
    aborted.abort("stop");
    assert_eq!(client.get("d", &aborted).unwrap_err(), "ABORTED");

    let bad = |url: &str, project: &str| {
        MemorantadoBackend::new(MemorantadoOptions::new(url, project, JsonMap::new()))
            .err()
            .map(|error| error.code.as_str())
    };
    assert_eq!(bad("ftp://x", "ultron"), Some("INVALID_CONFIG"));
    assert_eq!(bad("http://x", " "), Some("INVALID_CONFIG"));
    let mut tags = JsonMap::new();
    tags.insert("project".into(), parse_json(r#"["has space"]"#));
    assert_eq!(
        MemorantadoBackend::new(MemorantadoOptions::new("http://x", "ultron", tags))
            .err()
            .map(|error| error.code.as_str()),
        Some("UNSUPPORTED_SCOPE")
    );
}
