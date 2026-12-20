//! Dreaming and the pages it writes, through `MemoryService` over the memorantado client and the fake server:
//! plain-code checks first (no judge call when nothing changed), then the judge's verdicts as confirm, revise,
//! retract and conflict; the startup brief and topic pages within their budgets; file evidence as snapshots and
//! session spans on a write; `verified` kept for the host.

use crate::fake::FakeMemorantado;
use crate::tempdir::{TempDir, arr, at, obj, parse_json};
use kernel::store::MemoryDocumentStore;
use kernel::{HostHandler, Signal};
use kernel_apis::memory::{Decide, MemoryGate, handle};
use kernel_apis::{KernelApis, MemoryApi, MemoryBackend, MemoryService};
use memorantado::{MemorantadoBackend, MemorantadoOptions};
use std::sync::{Arc, Mutex};
use ultron_json::{JsonMap, JsonValue};

fn scopes() -> JsonValue {
    obj([
        ("session", arr(["ultron:session:s1".into()])),
        ("project", arr(["ultron:project:p1".into()])),
        ("global", arr(["ultron:global:g1".into()])),
    ])
}

fn keep_all() -> MemoryGate {
    Arc::new(|request: &JsonValue, _: &Signal| {
        let text = at(request, "text").as_str().unwrap_or_default();
        Ok(if text.contains("SECRET") {
            parse_json(r#"{"action": "sensitive"}"#)
        } else {
            parse_json(r#"{"action": "keep", "retrieve": true}"#)
        })
    })
}

struct Rig {
    fake: FakeMemorantado,
    root: TempDir,
    asked: Arc<Mutex<Vec<(String, String)>>>,
}

impl Rig {
    fn new() -> Rig {
        let root = crate::tempdir::create();
        std::fs::create_dir_all(root.path().join("src")).unwrap();
        std::fs::write(root.path().join("src/a.rs"), "fn alpha() {}\nfn beta() {}\n").unwrap();
        let fake = FakeMemorantado::new();
        fake.lock().now = jsrt::date::now_ms();
        Rig {
            fake,
            root,
            asked: Arc::default(),
        }
    }

    fn backend(&self) -> Arc<dyn MemoryBackend> {
        let mut options = MemorantadoOptions::new(
            "http://memo.test",
            "ultron",
            scopes().as_object().unwrap().clone(),
        );
        options.transport = Some(Arc::new(self.fake.clone()));
        Arc::new(MemorantadoBackend::new(options).unwrap())
    }

    /// A service whose judge answers `verdicts` (by kind) in order.
    fn service(&self, verdicts: Option<Vec<JsonValue>>) -> MemoryService {
        let store = Arc::new(MemoryDocumentStore::default());
        let service = MemoryService::new(store, self.backend(), keep_all())
            .unwrap()
            .with_root(self.root.path());
        match verdicts {
            None => service,
            Some(verdicts) => {
                let (asked, verdicts) = (self.asked.clone(), Arc::new(Mutex::new(verdicts)));
                let decide: Decide = Arc::new(move |state: &str, _: &JsonValue, kind: &str, _: &Signal| {
                    asked.lock().unwrap().push((kind.to_string(), state.to_string()));
                    Ok(verdicts.lock().unwrap().remove(0))
                });
                service.with_judge(decide)
            }
        }
    }

    fn claim(&self, text: &str, scope: &str, metadata: JsonValue, created: &str) -> u64 {
        self.fake.seed(obj([
            ("content", text.into()),
            ("tags", at(&scopes(), scope).clone()),
            ("metadata", metadata),
            ("createdAt", created.into()),
            ("key", format!("k-{text}").replace(' ', "-").into()),
        ]))
    }
}

fn quotes(items: &[(&str, &str)]) -> JsonValue {
    let list: Vec<JsonValue> = items
        .iter()
        .map(|(path, quote)| obj([("path", (*path).into()), ("quote", (*quote).into())]))
        .collect();
    JsonValue::Array(list).to_string().into()
}

fn verdict(name: &str, value: JsonValue, rung: &str) -> JsonValue {
    let settled = matches!(rung, "first" | "escalated");
    let mut answers = JsonMap::new();
    answers.insert(
        name.to_string(),
        obj([("value", value), ("confidence", 0.9_f64.into())]),
    );
    obj([
        ("answers", JsonValue::Object(answers)),
        ("rung", rung.into()),
        ("settled", settled.into()),
    ])
}

fn params(value: JsonValue) -> JsonMap {
    value.as_object().unwrap().clone()
}

fn sig() -> Signal {
    Signal::new()
}

const OLD: &str = "2026-01-01T00:00:00.000Z";

#[test]
fn dream_confirms_without_judge() {
    let rig = Rig::new();
    let held = rig.claim(
        "alpha exists",
        "project",
        obj([("ultron_quotes", quotes(&[("src/a.rs", "fn alpha()")]))]),
        OLD,
    );
    rig.claim("no evidence", "project", parse_json("{}"), OLD);
    rig.claim(
        "global rule",
        "global",
        obj([("ultron_quotes", quotes(&[("src/a.rs", "fn zeta()")]))]),
        OLD,
    );
    let report = rig
        .service(Some(Vec::new()))
        .dream(&params(parse_json("{}")), &sig())
        .unwrap();
    assert_eq!(at(&report, "confirmed"), &arr([held.to_string().into()]));
    assert_eq!(
        at(&report, "unchecked"),
        &JsonValue::from(2_u64),
        "no quotes; a global claim's files are elsewhere"
    );
    assert_eq!(at(&report, "judged"), &JsonValue::from(0_u64));
    assert!(
        rig.asked.lock().unwrap().is_empty(),
        "no judge call when nothing changed"
    );
    let confirmed = rig
        .fake
        .lock()
        .memories
        .iter()
        .find(|memory| at(memory, "id").as_u64() == Some(held))
        .cloned()
        .unwrap();
    assert!(at(&confirmed, "lastConfirmedAt").is_string());
    assert_eq!(
        at(&at(&confirmed, "evidence").as_array().unwrap()[0], "quote"),
        &JsonValue::from("fn alpha()"),
        "the file is cited as it is now"
    );
    assert_eq!(
        at(&rig.fake.lock().snapshots[0], "source"),
        &JsonValue::from("repo://src/a.rs")
    );

    let again = rig
        .service(Some(Vec::new()))
        .dream(&params(parse_json("{}")), &sig())
        .unwrap();
    assert_eq!(at(&again, "confirmed"), &parse_json("[]"));
}

#[test]
fn dream_judges_changes_and_conflicts() {
    let rig = Rig::new();
    let moved = rig.claim(
        "beta and gamma exist",
        "project",
        obj([
            (
                "ultron_quotes",
                quotes(&[("src/a.rs", "fn beta()"), ("src/a.rs", "fn gamma()")]),
            ),
            ("ultron_evidence_class", "tool_evidence".into()),
            ("ultron_operation", "op-1".into()),
        ]),
        OLD,
    );
    let gone = rig.claim(
        "c has delta",
        "project",
        obj([("ultron_quotes", quotes(&[("src/c.rs", "fn delta()")]))]),
        OLD,
    );
    let unsure = rig.claim(
        "a has eta",
        "project",
        obj([("ultron_quotes", quotes(&[("src/a.rs", "fn eta()")]))]),
        OLD,
    );
    let older = rig.claim(
        "use tabs",
        "project",
        parse_json(r#"{"ultron_situation": "formatting rust"}"#),
        OLD,
    );
    let now = jsrt::date::iso_string(jsrt::date::now_ms());
    let newer = rig.claim(
        "use spaces",
        "project",
        parse_json(r#"{"ultron_situation": "formatting rust"}"#),
        &now,
    );
    let service = rig.service(Some(vec![
        verdict("status", "supported".into(), "first"),
        verdict("status", "stale".into(), "escalated"),
        verdict("status", "contradicted".into(), "review"),
        verdict("contradict", true.into(), "first"),
    ]));
    let report = service.dream(&params(parse_json("{}")), &sig()).unwrap();
    assert_eq!(at(&report, "judged"), &JsonValue::from(4_u64));
    let revised = &at(&report, "revised").as_array().unwrap()[0];
    assert_eq!(at(revised, "id"), &JsonValue::from(moved.to_string()));
    let revised_by = at(revised, "by").as_str().and_then(|value| value.parse::<u64>().ok());
    let replacement = rig
        .fake
        .lock()
        .memories
        .iter()
        .find(|memory| at(memory, "id").as_u64() == revised_by)
        .cloned()
        .unwrap();
    assert_eq!(at(&replacement, "content"), &JsonValue::from("beta and gamma exist"));
    assert_eq!(
        at(&replacement, "key"),
        &JsonValue::from("k-beta-and-gamma-exist"),
        "the key carries over"
    );
    assert_eq!(
        at(at(&replacement, "metadata"), "ultron_quotes"),
        &quotes(&[("src/a.rs", "fn beta()")])
    );
    assert_eq!(
        at(at(&replacement, "metadata"), "ultron_evidence_class"),
        &JsonValue::from("verified"),
        "only the host's check marks it"
    );
    assert_eq!(
        at(at(&replacement, "metadata"), "ultron_operation"),
        &JsonValue::from("op-1")
    );
    let retracted = &at(&report, "retracted").as_array().unwrap()[0];
    assert_eq!(at(retracted, "id"), &JsonValue::from(gone.to_string()));
    assert!(
        at(retracted, "reason")
            .as_str()
            .unwrap()
            .starts_with("dream: stale")
    );
    let state_of = |id: u64| {
        at(
            rig.fake
                .lock()
                .memories
                .iter()
                .find(|memory| at(memory, "id").as_u64() == Some(id))
                .unwrap(),
            "status",
        )
        .as_str()
        .unwrap()
        .to_string()
    };
    assert_eq!(state_of(gone), "invalidated");
    assert_eq!(state_of(unsure), "active", "a verdict for review changes nothing");
    assert_eq!(
        at(&at(&report, "review").as_array().unwrap()[0], "id"),
        &JsonValue::from(unsure.to_string())
    );
    assert_eq!(
        at(&report, "conflicts"),
        &arr([obj([
            ("id", newer.to_string().into()),
            ("conflictingId", older.to_string().into()),
        ])])
    );
    assert_eq!(rig.fake.lock().conflicts.len(), 1);
    let looked_at = rig
        .fake
        .lock()
        .memories
        .iter()
        .find(|memory| at(memory, "id").as_u64() == Some(newer))
        .cloned()
        .unwrap();
    assert!(
        at(&looked_at, "lastConfirmedAt").is_string(),
        "a settled pair is not asked again"
    );
    let asked = rig.asked.lock().unwrap().clone();
    let kinds: Vec<&str> = asked.iter().map(|(kind, _)| kind.as_str()).collect();
    assert_eq!(
        kinds,
        [
            "memory.evidence",
            "memory.evidence",
            "memory.evidence",
            "memory.conflict"
        ]
    );
    assert!(asked[0].1.contains("The file still holds this text"));
    assert!(asked[0].1.contains("The file now reads"));
    assert!(asked[1].1.contains("The file is gone"));
    assert!(asked[3].1.contains("use spaces") && asked[3].1.contains("formatting rust"));
}

#[test]
fn dream_without_judge_marks_review() {
    let rig = Rig::new();
    let gone = rig.claim(
        "c has delta",
        "project",
        obj([("ultron_quotes", quotes(&[("src/c.rs", "fn delta()")]))]),
        OLD,
    );
    let report = rig.service(None).dream(&params(parse_json("{}")), &sig()).unwrap();
    assert_eq!(
        at(&at(&report, "review").as_array().unwrap()[0], "id"),
        &JsonValue::from(gone.to_string())
    );
    assert_eq!(at(&report, "judged"), &JsonValue::from(0_u64));
    assert_eq!(at(&report, "retracted"), &parse_json("[]"));
}

#[test]
fn pages_brief_and_topics_budget() {
    let rig = Rig::new();
    let service = rig.service(None);
    assert_eq!(
        service.project_digest(&sig()).unwrap(),
        None,
        "no brief before a dream writes one"
    );
    let written = service
        .write_page(
            &params(parse_json(r#"{"text": "Use nextest.\nRun fmt first."}"#)),
            &sig(),
        )
        .unwrap();
    assert_eq!(at(&written, "scope"), &JsonValue::from("project"));
    let digest = service.project_digest(&sig()).unwrap().unwrap();
    assert_eq!(at(&digest, "content"), &JsonValue::from("Use nextest.\nRun fmt first."));
    assert_eq!(at(&digest, "writer"), &JsonValue::from("dreaming"));
    assert_eq!(at(&digest, "id"), at(&written, "id"));
    service
        .write_page(
            &params(parse_json(r#"{"text": "Prefers short answers.", "scope": "global"}"#)),
            &sig(),
        )
        .unwrap();
    assert_eq!(
        at(&service.user_brief(&sig()).unwrap().unwrap(), "content"),
        &JsonValue::from("Prefers short answers.")
    );
    service
        .write_page(
            &params(parse_json(r#"{"text": "How releases go.", "topic": "releases"}"#)),
            &sig(),
        )
        .unwrap();
    assert_eq!(
        service.topic(&params(parse_json("{}")), &sig()).unwrap(),
        parse_json(r#"["releases"]"#)
    );
    assert_eq!(
        at(
            &service
                .topic(&params(parse_json(r#"{"topic": "releases"}"#)), &sig())
                .unwrap(),
            "content"
        ),
        &JsonValue::from("How releases go.")
    );
    assert_eq!(
        service
            .topic(&params(parse_json(r#"{"topic": "other"}"#)), &sig())
            .unwrap(),
        JsonValue::Null
    );
    let recalled = service.recall_for_turn("nextest releases answers", 6, &sig()).unwrap();
    assert!(recalled.is_empty(), "{recalled:?}");

    let long = "line\n".repeat(201);
    assert_eq!(
        handle(
            Some(&service),
            "memory.brief",
            &params(obj([("text", long.into())])),
            &sig()
        )
        .unwrap_err(),
        "memory.brief: the brief is over its budget (200 lines, 4000 characters)"
    );
    assert!(
        handle(
            Some(&service),
            "memory.brief",
            &params(parse_json(r#"{"text": "SECRET x"}"#)),
            &sig()
        )
        .is_err()
    );
    assert!(
        handle(
            Some(&service),
            "memory.brief",
            &params(parse_json(r#"{"text": "x", "scope": "session"}"#)),
            &sig()
        )
        .is_err()
    );
}

/// The REPL's `memory.*` (the session's host module), as a cell's request reaches it.
fn repl(service: MemoryService) -> impl Fn(&str, JsonValue) -> Result<JsonValue, String> {
    let refuse: Arc<dyn HostHandler> =
        Arc::new(|kind: &str, _: JsonMap, _: &Signal| Err(format!("Unknown host request: {kind}")));
    let apis = KernelApis::new(refuse).with(Arc::new(MemoryApi { service: Some(service) }));
    move |kind: &str, payload: JsonValue| {
        let map = payload.as_object().unwrap().clone();
        apis.handle(kind, map, &Signal::new())
    }
}

#[test]
fn write_evidence_spans_and_verified() {
    let rig = Rig::new();
    let call = repl(rig.service(None));
    let kept = call(
        "memory.propose",
        parse_json(
            r#"{"text": "alpha is the entry point", "scope": "project", "evidence": [
                {"ref": "src/a.rs:1", "quote": "fn alpha()"},
                {"ref": "session://s-1#e1..e4"}
            ]}"#,
        ),
    )
    .unwrap();
    assert_eq!(
        at(&kept, "state"),
        &JsonValue::from("stored"),
        "memorantado writes are synchronous"
    );
    let memory = rig.fake.active(at(&kept, "memoryId").as_str().unwrap()).unwrap();
    assert_eq!(
        at(&at(&memory, "evidence").as_array().unwrap()[0], "quote"),
        &JsonValue::from("fn alpha()")
    );
    assert_eq!(
        at(&rig.fake.lock().snapshots[0], "source"),
        &JsonValue::from("repo://src/a.rs")
    );
    assert_eq!(
        at(at(&memory, "metadata"), "ultron_spans"),
        &JsonValue::from(parse_json(r#"["session://s-1#e1..e4"]"#).to_string())
    );
    let got = call("memory.get", obj([("id", at(&kept, "memoryId").clone())])).unwrap();
    assert_eq!(at(&got, "content"), &JsonValue::from("alpha is the entry point"));

    let bad_span = call(
        "memory.propose",
        parse_json(r#"{"text": "x", "evidence": [{"ref": "session://"}]}"#),
    )
    .unwrap_err();
    assert!(bad_span.contains("INVALID_INPUT"), "{bad_span}");
    let verified = call(
        "memory.propose",
        parse_json(r#"{"text": "x", "evidence": [{"ref": "e"}], "evidenceClass": "verified"}"#),
    )
    .unwrap_err();
    assert!(verified.contains("only by the host"), "{verified}");

    let forgotten = call("memory.forget", obj([("id", at(&kept, "memoryId").clone())])).unwrap();
    assert_eq!(at(&forgotten, "state"), &JsonValue::from("forgotten"));
    assert!(rig.fake.lock().memories.is_empty());
}

#[test]
fn dream_and_pages_for_other_project() {
    let rig = Rig::new();
    let other = crate::tempdir::create();
    std::fs::write(other.path().join("README"), "run make check\n").unwrap();
    let path = other.path().display().to_string();
    let tag = format!("ultron:project:{}", kernel_apis::memory::directory_identity(&path));
    let held = rig.fake.seed(obj([
        ("content", "make check runs the tests".into()),
        ("tags", arr([tag.into()])),
        ("createdAt", OLD.into()),
        (
            "metadata",
            obj([("ultron_quotes", quotes(&[("README", "run make check")]))]),
        ),
    ]));
    let service = rig.service(Some(Vec::new()));
    let own = service.dream(&params(parse_json("{}")), &sig()).unwrap();
    assert_eq!(
        at(&own, "confirmed"),
        &parse_json("[]"),
        "not this session's project"
    );
    let report = service
        .dream(&params(obj([("project", path.clone().into())])), &sig())
        .unwrap();
    assert_eq!(at(&report, "confirmed"), &arr([held.to_string().into()]));
    assert!(
        service
            .dream(&params(parse_json(r#"{"project": "relative/dir"}"#)), &sig())
            .is_err()
    );

    service
        .write_page(
            &params(obj([
                ("text", "Use make check.".into()),
                ("project", path.clone().into()),
            ])),
            &sig(),
        )
        .unwrap();
    assert_eq!(
        service.project_digest(&sig()).unwrap(),
        None,
        "this session's brief is another one"
    );
    let id = format!("ultron-project-{}", kernel_apis::memory::directory_identity(&path));
    assert_eq!(
        at(&rig.fake.active(&id).unwrap(), "content"),
        &JsonValue::from("Use make check.")
    );
}
