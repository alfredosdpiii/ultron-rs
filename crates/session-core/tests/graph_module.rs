//! `knowledge.*` as the REPL sends it, over a git repository: relations with what waits for the judge, verdicts
//! settled and mirrored, the whole mirror rewritten, and a mirror that fails reported without failing the
//! request.

use crate::common::JsonExt;
use crate::graph_fakes::{FakeHttp, git, password, write};
use config::keys::neo4j_settings;
use kernel::Signal;
use kernel_apis::{ApiModule, Request, RootOnly};
use ultron_json::{JsonValue as Value};
use session_core::graph::{KnowledgeModule, Mirrors};
use std::sync::{Arc, Mutex};

const LIB: &str = r#"pub fn home() -> String {
    std::env::var("STORE_HOME").unwrap_or_default()
}

pub fn level(settings: &Settings) -> String {
    settings.get("log.level")
}
"#;

struct World {
    _dir: crate::common::TempDir,
    root: std::path::PathBuf,
    http: Arc<FakeHttp>,
    mirrors: Arc<Mutex<Mirrors>>,
    module: KnowledgeModule,
}

fn world() -> World {
    let dir = crate::common::tempdir().unwrap();
    let root = dir.path().join("repo");
    std::fs::create_dir_all(root.join("src")).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    write(&root, "src/lib.rs", LIB);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "base"]);
    let http = Arc::new(FakeHttp::default());
    let mirrors: Arc<Mutex<Mirrors>> = Arc::default();
    let (source, transport) = (mirrors.clone(), http.clone());
    let module = KnowledgeModule::new(
        dir.path().join("agent/knowledge/graph.db"),
        root.join("src"),
        Arc::new(move || source.lock().unwrap().clone()),
        Arc::new(move || Ok(transport.clone() as Arc<dyn blocking_http::Transport>)),
        Arc::new(|_: &str| Ok(Some(password()))),
        // The session's judge issued one receipt, for d1.
        Arc::new(|receipt: &str| (receipt == "judge:7").then(|| ("d1".to_string(), "d1-2b".to_string()))),
    );
    World {
        _dir: dir,
        root,
        http,
        mirrors,
        module,
    }
}

fn with_neo4j(world: &World) {
    world.mirrors.lock().unwrap().neo4j = neo4j_settings(
        json!({"graph": {"neo4j": {"url": "https://neo4j.test"}}})
            .as_object()
            .unwrap(),
    );
}

fn call(module: &KnowledgeModule, kind: &str, payload: Value) -> Result<Value, String> {
    let host = RootOnly {
        now: kernel_apis::util::system_clock(),
    };
    let payload = payload.as_object().unwrap().clone();
    module.handle(&Request {
        kind,
        payload: &payload,
        lane: "main",
        caller_task: None,
        host: &host,
        signal: &Signal::new(),
    })
}

#[test]
fn knowledge_relations_checks_its_payload() {
    let w = world();
    for (payload, error) in [
        (json!({"extra": 1}), "Unknown payload field: extra"),
        (
            json!({"kinds": ["calls"]}),
            "unknown kind \"calls\" (known: reads_config, serves_route, touches_table, tests)",
        ),
        (json!({"kinds": "tests"}), "kinds must be a list of strings"),
        (
            json!({"paths": ["/etc"]}),
            "paths are relative to the repository root: \"/etc\"",
        ),
        (json!({"paths": ["src/../.."]}), "relative to the repository root"),
    ] {
        let got = call(&w.module, "knowledge.relations", payload.clone()).unwrap_err();
        assert!(got.contains(error), "{payload}: {got}");
    }
    let outside = crate::common::tempdir().unwrap();
    let module = KnowledgeModule::new(
        outside.path().join("graph.db"),
        outside.path().to_path_buf(),
        Arc::new(Mirrors::default),
        Arc::new(|| Err("unused".into())),
        Arc::new(|_: &str| Ok(None)),
        Arc::new(|_: &str| None),
    );
    let error = call(&module, "knowledge.relations", json!({})).unwrap_err();
    assert!(error.starts_with("knowledge needs a git repository"), "{error}");
}

#[test]
fn knowledge_relations_answers_settled_and_pending_and_settles_verdicts() {
    let w = world();
    let found = call(&w.module, "knowledge.relations", json!({"paths": null, "kinds": null})).unwrap();
    let rev = git(&w.root, &["rev-parse", "HEAD"]);
    let top = w.root.canonicalize().unwrap();
    assert_eq!(found.at("repo").as_str(), Some(format!("local:{}", top.display()).as_str()));
    assert_eq!(
        (found.at("rev").as_str(), found.at("files").clone(), found.at("read").clone()),
        (Some(rev.as_str()), json!(1), json!(1))
    );
    assert_eq!(found.at("mirror"), &Value::Null);
    let relations = found.at("relations").as_array().unwrap();
    assert_eq!(relations.len(), 2);
    assert_eq!(
        relations[0],
        json!({"id": relations[0].at("id"), "kind": "reads_config", "subject": "src/lib.rs::home", "object": "STORE_HOME",
            "path": "src/lib.rs", "line": 2, "evidence": "repo://src/lib.rs#L2",
            "quote": "std::env::var(\"STORE_HOME\").unwrap_or_default()", "status": "accepted", "checked_by": "code",
            "rung": null, "model": null, "confidence": null})
    );
    let pending = found.at("pending").as_array().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].at("object").as_str(), Some("log.level"));
    assert!(
        pending[0].at("context")
            .as_str()
            .unwrap()
            .contains("settings.get(\"log.level\")")
    );
    assert!(
        pending[0].at("question")
            .as_str()
            .unwrap()
            .starts_with("Does `src/lib.rs::level` read `log.level`")
    );
    // Nothing is sent without a mirror.
    assert!(w.http.seen().is_empty());

    with_neo4j(&w);
    let id = pending[0].at("id").clone();
    // A verdict the model only says a judge gave (no receipt, or one this session's judge never issued for that
    // backend) is kept as the model's.
    for receipt in [json!(null), json!("judge:99"), json!("judge:7")] {
        let backend = if receipt.as_str() == Some("judge:7") { "jev" } else { "d1" };
        let claimed = call(
            &w.module,
            "knowledge.settle",
            json!({"rev": rev, "verdicts": [{"id": id, "status": "review", "backend": backend, "rung": "first",
                "model": "m", "confidence": 0.91, "receipt": receipt}]}),
        )
        .unwrap();
        assert_eq!(claimed.at("settled").as_u64(), Some(1));
        let rels = call(&w.module, "knowledge.relations", json!({"kinds": ["reads_config"]})).unwrap();
        let level = rels.at("relations").idx(1);
        assert_eq!(
            (
                level.at("checked_by").clone(),
                level.at("rung").clone(),
                level.at("model").clone()
            ),
            (json!("model"), json!(null), json!(null)),
            "{receipt}"
        );
    }
    let settled = call(
        &w.module,
        "knowledge.settle",
        json!({"rev": rev, "verdicts": [{"id": id, "status": "accepted", "backend": "d1", "rung": "first",
            "model": "d1-2b", "confidence": 0.91, "receipt": "judge:7"}]}),
    )
    .unwrap();
    assert_eq!(settled, json!({"settled": 1, "mirror": {"mirrored": 1}}));
    let statements = w.http.statements();
    assert!(
        statements
            .iter()
            .any(|(s, p)| s.contains("READS_CONFIG") && p.at("rows").idx(0).at("object").as_str() == Some("log.level"))
    );
    let again = call(&w.module, "knowledge.relations", json!({"kinds": ["reads_config"]})).unwrap();
    assert_eq!(again.at("read").as_u64(), Some(0));
    assert!(again.at("pending").as_array().unwrap().is_empty());
    let level = again.at("relations").idx(1);
    assert_eq!(
        (level.at("status").clone(), level.at("checked_by").clone()),
        (json!("accepted"), json!("d1"))
    );
    assert_eq!(*(again.at("mirror")), json!({"mirrored": 2}));
    for (payload, error) in [
        (json!({"verdicts": []}), "rev must be the commit"),
        (
            json!({"rev": rev, "verdicts": [{"id": 1, "status": "maybe"}]}),
            "verdicts are {id, status",
        ),
        (
            json!({"rev": "0".repeat(40), "verdicts": []}),
            "no relations were read at",
        ),
    ] {
        let got = call(&w.module, "knowledge.settle", payload.clone()).unwrap_err();
        assert!(got.contains(error), "{payload}: {got}");
    }
}

#[test]
fn knowledge_a_mirror_that_fails_is_reported_and_the_request_succeeds() {
    let w = world();
    with_neo4j(&w);
    *w.http.down.lock().unwrap() = true;
    let found = call(&w.module, "knowledge.relations", json!({})).unwrap();
    assert_eq!(*(found.at("mirror")), json!({"error": "Neo4j at https://neo4j.test could not be reached"})
    );
    assert_eq!(found.at("relations").as_array().unwrap().len(), 2);
}

#[test]
fn knowledge_mirror_rewrites_relations_and_memories() {
    let w = world();
    let error = call(&w.module, "knowledge.mirror", json!({})).unwrap_err();
    assert_eq!(
        error,
        "knowledge.mirror: graph.neo4j.url is not set, so there is no mirror"
    );
    with_neo4j(&w);
    // Nothing read yet at HEAD: the repository's mirror is emptied, nothing else.
    let empty = call(&w.module, "knowledge.mirror", json!({})).unwrap();
    assert_eq!(empty, json!({"relations": 0, "errors": []}));
    call(&w.module, "knowledge.relations", json!({"paths": ["src"]})).unwrap();
    w.mirrors.lock().unwrap().memorantado = Some(memorantado::Endpoint {
        url: "http://mem.test".into(),
        project: "ultron".into(),
    });
    *w.http.memories.lock().unwrap() = vec![json!({"id": 7, "status": "active", "kind": "gotcha", "subject": "s",
        "content": "c", "tags": []})];
    let before = w.http.seen().len();
    let mirrored = call(&w.module, "knowledge.mirror", json!({})).unwrap();
    assert_eq!(mirrored, json!({"relations": 1, "memories": 1, "errors": []}));
    let sent: Vec<String> = w.http.seen()[before..].iter().map(|s| s.url.clone()).collect();
    assert_eq!(sent.iter().filter(|u| u.starts_with("http://mem.test/api/")).count(), 4);
    // A memory without a numeric id is passed over.
    *w.http.memories.lock().unwrap() = vec![json!({"id": "not a number"})];
    let partial = call(&w.module, "knowledge.mirror", json!({})).unwrap();
    assert_eq!(
        (partial.at("relations").clone(), partial.at("memories").clone()),
        (json!(1), json!(0))
    );
}

#[test]
fn knowledge_contract_and_check_validate_payloads_and_report_no_spec() {
    let w = world();
    for (op, payload, error) in [
        (
            "knowledge.contract",
            json!({"extra": 1}),
            "Unknown payload field: extra",
        ),
        ("knowledge.contract", json!({}), "non-empty"),
        ("knowledge.contract", json!({"paths": []}), "non-empty"),
        ("knowledge.contract", json!({"paths": ["/etc/passwd"]}), "relative"),
        ("knowledge.contract", json!({"paths": ["src/../secret"]}), "relative"),
        ("knowledge.contract", json!({"paths": ["-flag"]}), "relative"),
        ("knowledge.contract", json!({"paths": [""]}), "relative"),
        ("knowledge.check", json!({"extra": 1}), "Unknown payload field: extra"),
        ("knowledge.check", json!({"paths": ["/abs"]}), "relative"),
        ("knowledge.check", json!({"paths": ["../escape"]}), "relative"),
        ("knowledge.check", json!({"paths": ["--strict"]}), "relative"),
    ] {
        let got = call(&w.module, op, payload.clone()).unwrap_err();
        assert!(got.contains(error), "{op} {payload}: {got}");
    }

    let contract = call(&w.module, "knowledge.contract", json!({"paths": ["src/lib.rs"]})).unwrap();
    assert_eq!(
        contract,
        json!({"available": false, "reason": "no_spec", "contracts": []})
    );

    let check = call(&w.module, "knowledge.check", json!({})).unwrap();
    assert_eq!(
        check,
        json!({
            "available": false,
            "reason": "no_spec",
            "ok": true,
            "status": "unavailable",
            "diagnostics": [],
            "ignored_unowned": 0
        })
    );
}

#[cfg(unix)]
fn write_fake_ael(bin: &std::path::Path, log: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
saw_root=0
saw_no_daemon=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --root) saw_root=1; shift 2 ;;
    --no-daemon) saw_no_daemon=1; shift ;;
    *) break ;;
  esac
done
if [ "$saw_root" -ne 1 ] || [ "$saw_no_daemon" -ne 1 ]; then
  echo "missing read-only flags" >&2
  exit 2
fi
sub="$1"
shift
case "$sub" in
  contract)
    case "$*" in
      *src/bad.ts*)
        printf '%s\n' '{{"corpus_status":"partial","items":[{{"status":"ok","file":"src/lib.rs","contract":{{"kind":"source","exists":true,"owners":[{{"entity":"component.core","glob":"src/**","primary":true}}],"boundaries_enforced":true,"decisions":[{{"entity":"decision.d1","via":"component.core"}}]}}}},{{"status":"error","file":"src/bad.ts","error":{{"code":"not_found","message":"missing"}}}}]}}'
        exit 4
        ;;
      *)
        printf '%s\n' '{{"corpus_status":"complete","items":[{{"status":"ok","file":"src/lib.rs","contract":{{"kind":"source","exists":true,"owners":[{{"entity":"component.core","glob":"src/**","primary":true}}],"boundaries_enforced":true,"invariants":[{{"statement":"prose"}}],"forbids":[{{"target":"component.ui","declared_by":"component.core","reason":"layer","per":[]}}],"forbidden_effects":[{{"entity":"component.core","title":"Pure","effects":["net"]}}],"verifiers":[{{"entity":"inv.a","kind":"symbol","target":"t#1","file":"t.rs","line":4}}],"component_verifiers":[{{"entity":"inv.a","kind":"symbol","target":"t#1","file":"t.rs","line":4}},{{"entity":"inv.b","kind":"symbol","target":"t#2","file":"t.rs","line":8}}],"anchors":[{{"symbol":"home","lines":[1,3],"lock_state":"match","signature":"pub fn home()","entities":["op.home"]}},{{"symbol":"tmp","lines":[4,5],"lock_state":"unlocked","signature":null,"entities":[]}}],"decisions":[{{"entity":"decision.d1","via":"component.core"}}]}}}},{{"status":"ok","file":"src/proto.rs","contract":{{"kind":"source","exists":false,"owners":[],"boundaries_enforced":false,"decisions":[{{"entity":"decision.d1","via":"component.core"}}]}}}}]}}'
        exit 0
        ;;
    esac
    ;;
  inspect)
    printf '%s\n' '{{"entities":[{{"key":{{"kind":"decision","id":"d1"}},"body":{{"Decision":{{"rejected_alternatives":{{"alt_b":"reason b","alt_a":"reason a"}}}}}}}}]}}'
    exit 0
    ;;
  check)
    if [ -f "$(dirname '{log}')/force_exit3" ]; then
      echo ".ael/system.k modified" >&2
      exit 3
    fi
    printf '%s\n' '{{"status":"evaluated","strict":false,"diagnostics":[{{"severity":"error","rule":"bind/unowned-file","message":"unowned","entity":null,"loc":{{"file":"src/proto.rs","line":1}},"fix_in_code":""}},{{"severity":"error","rule":"arch/forbidden-dep","message":"forbidden","entity":{{"kind":"component","id":"core"}},"loc":{{"file":"src/lib.rs","line":2}},"fix_in_code":"remove import"}}]}}'
    exit 1
    ;;
  *)
    exit 2
    ;;
esac
"#,
        log = log.display()
    );
    std::fs::write(bin, script).unwrap();
    std::fs::set_permissions(bin, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
#[test]
fn knowledge_contract_and_check_handle_cli_missing_batching_exit_4_and_exit_3() {
    let w = world();
    write(&w.root, ".ael/kcl.mod", "[package]\nname = \"demo\"\n");
    write(&w.root, ".ael/system.k", "# authored spec\n");

    let missing_cli = KnowledgeModule::new(
        w._dir.path().join("agent/knowledge/graph.db"),
        w.root.join("src"),
        Arc::new(Mirrors::default),
        Arc::new(|| Err("unused".into())),
        Arc::new(|_: &str| Ok(None)),
        Arc::new(|_: &str| None),
    )
    .with_ael_env(None, Some(std::ffi::OsString::new()));

    assert_eq!(
        call(&missing_cli, "knowledge.contract", json!({"paths": ["src/lib.rs"]})).unwrap(),
        json!({"available": false, "reason": "cli_missing", "contracts": []})
    );
    assert_eq!(
        call(&missing_cli, "knowledge.check", json!({})).unwrap(),
        json!({
            "available": false,
            "reason": "cli_missing",
            "ok": true,
            "status": "unavailable",
            "diagnostics": [],
            "ignored_unowned": 0
        })
    );

    let fake_bin = w._dir.path().join("fake-ael");
    let log_path = w._dir.path().join("ael.log");
    write_fake_ael(&fake_bin, &log_path);
    let ready = KnowledgeModule::new(
        w._dir.path().join("agent/knowledge/graph.db"),
        w.root.join("src"),
        Arc::new(Mirrors::default),
        Arc::new(|| Err("unused".into())),
        Arc::new(|_: &str| Ok(None)),
        Arc::new(|_: &str| None),
    )
    .with_ael_env(Some(fake_bin.into_os_string()), None);

    let contract = call(
        &ready,
        "knowledge.contract",
        json!({"paths": ["src/lib.rs", "src/proto.rs"]}),
    )
    .unwrap();
    assert_eq!(*(contract.at("available")), json!(true));
    assert_eq!(*(contract.at("contracts").idx(0).at("owned")), json!(true));
    assert_eq!(contract.at("contracts").idx(0).at("verifiers").as_array().unwrap().len(), 2);
    assert_eq!(contract.at("contracts").idx(0).at("locked_anchors").as_array().unwrap().len(), 1);
    assert!(contract.at("contracts").idx(0).get("invariants").is_none());
    assert_eq!(*(contract.at("contracts").idx(0).at("rejected_alternatives")), json!([
            {"decision": "decision.d1", "alternative": "alt_a", "reason": "reason a"},
            {"decision": "decision.d1", "alternative": "alt_b", "reason": "reason b"}
        ])
    );
    assert_eq!(*(contract.at("contracts").idx(1).at("owned")), json!(false));

    let calls = std::fs::read_to_string(&log_path).unwrap();
    assert_eq!(calls.lines().filter(|l| l.contains(" inspect ")).count(), 1, "{calls}");

    let partial = call(
        &ready,
        "knowledge.contract",
        json!({"paths": ["src/lib.rs", "src/bad.ts"]}),
    )
    .unwrap();
    assert!(partial.at("contracts").idx(0).get("error").is_none());
    assert_eq!(*(partial.at("contracts").idx(1).at("error")), json!("not_found: missing"));

    let check_all = call(&ready, "knowledge.check", json!({})).unwrap();
    assert_eq!(*(check_all.at("ok")), json!(false));
    assert_eq!(*(check_all.at("status")), json!("violations"));
    assert_eq!(*(check_all.at("ignored_unowned")), json!(1));
    assert_eq!(check_all.at("diagnostics").as_array().unwrap().len(), 1);

    let check_proto = call(&ready, "knowledge.check", json!({"paths": ["src/proto.rs"]})).unwrap();
    assert_eq!(*(check_proto.at("ok")), json!(true));
    assert_eq!(*(check_proto.at("status")), json!("ok"));

    std::fs::write(w._dir.path().join("force_exit3"), "1").unwrap();
    let exit3 = call(&ready, "knowledge.check", json!({})).unwrap();
    assert_eq!(*(exit3.at("ok")), json!(false));
    assert_eq!(*(exit3.at("status")), json!("spec_modified"));
    assert_eq!(*(exit3.at("diagnostics").idx(0).at("rule")), json!("model/readonly-spec"));
}

#[cfg(unix)]
fn write_fake_auto_init_ael(bin: &std::path::Path, log: &std::path::Path, with_authored_spec: bool) {
    use std::os::unix::fs::PermissionsExt;
    let init_extra = if with_authored_spec {
        r#"printf 'schema System:\n    name: str\n' > "$root/.ael/system.k""#
    } else {
        r#"mkdir -p "$root/.ael/.gen/ael"
    printf '.gen/\n' > "$root/.ael/.gitignore"
    printf 'schema Base:\n    id: str\n' > "$root/.ael/.gen/ael/base.k""#
    };
    let script = format!(
        r#"#!/bin/sh
printf '%s
' "$*" >> '{log}'
root=""
saw_no_daemon=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --root) root="$2"; shift 2 ;;
    --no-daemon) saw_no_daemon=1; shift ;;
    *) break ;;
  esac
done
if [ -z "$root" ] || [ "$saw_no_daemon" -ne 1 ]; then
  echo "missing flags" >&2
  exit 2
fi
sub="$1"
shift
case "$sub" in
  init)
    mkdir -p "$root/.ael"
    printf '[package]
name = "demo"
' > "$root/.ael/kcl.mod"
    {init_extra}
    exit 0
    ;;
  contract)
    if [ ! -f "$root/.ael/system.k" ]; then
      echo "no .k files found" >&2
      exit 70
    fi
    printf '%s
' '{{"corpus_status":"complete","items":[{{"status":"ok","file":"src/lib.rs","contract":{{"kind":"source","exists":true,"owners":[],"boundaries_enforced":false}}}}]}}'
    exit 0
    ;;
  check)
    if [ ! -f "$root/.ael/system.k" ]; then
      echo "no .k files found" >&2
      exit 70
    fi
    printf '%s
' '{{"status":"evaluated","strict":false,"diagnostics":[{{"severity":"error","rule":"bind/unowned-file","message":"unowned","entity":null,"loc":{{"file":"src/lib.rs","line":1}},"fix_in_code":""}}]}}'
    exit 1
    ;;
  *)
    exit 2
    ;;
esac
"#,
        log = log.display(),
        init_extra = init_extra
    );
    std::fs::write(bin, script).unwrap();
    std::fs::set_permissions(bin, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
fn auto_init_module(w: &World, fake_bin: std::path::PathBuf) -> KnowledgeModule {
    KnowledgeModule::new(
        w._dir.path().join("agent/knowledge/graph.db"),
        w.root.join("src"),
        Arc::new(Mirrors::default),
        Arc::new(|| Err("unused".into())),
        Arc::new(|_: &str| Ok(None)),
        Arc::new(|_: &str| None),
    )
    .with_ael_env(Some(fake_bin.into_os_string()), None)
    .with_ael_auto_init(true)
}

#[cfg(unix)]
#[test]
fn knowledge_module_auto_init_initializes_ael_on_first_contract_or_check() {
    let w = world();
    let fake_bin = w._dir.path().join("fake-ael-init");
    let log_path = w._dir.path().join("ael-init.log");
    write_fake_auto_init_ael(&fake_bin, &log_path, true);

    let module = KnowledgeModule::new(
        w._dir.path().join("agent/knowledge/graph.db"),
        w.root.join("src"),
        Arc::new(Mirrors::default),
        Arc::new(|| Err("unused".into())),
        Arc::new(|_: &str| Ok(None)),
        Arc::new(|_: &str| None),
    )
    .with_ael_env(Some(fake_bin.into_os_string()), None)
    .with_ael_auto_init(true);

    assert!(!w.root.join(".ael/kcl.mod").is_file());
    let contract = call(&module, "knowledge.contract", json!({"paths": ["src/lib.rs"]})).unwrap();
    assert_eq!(*(contract.at("available")), json!(true));
    assert_eq!(*(contract.at("contracts").idx(0).at("file")), json!("src/lib.rs"));
    assert_eq!(*(contract.at("contracts").idx(0).at("owned")), json!(false));
    assert!(w.root.join(".ael/kcl.mod").is_file());

    let check = call(&module, "knowledge.check", json!({})).unwrap();
    assert_eq!(*(check.at("available")), json!(true));
    assert_eq!(*(check.at("ok")), json!(true));
    assert_eq!(*(check.at("status")), json!("ok"));
    assert_eq!(*(check.at("ignored_unowned")), json!(1));
    assert_eq!(*(check.at("diagnostics")), json!([]));

    let calls = std::fs::read_to_string(&log_path).unwrap();
    let init_calls: Vec<&str> = calls.lines().filter(|l| l.ends_with(" --no-daemon init")).collect();
    assert_eq!(
        init_calls.len(),
        1,
        "init should run exactly once:
{calls}"
    );

    let w2 = world();
    let log_path2 = w2._dir.path().join("ael-init-check.log");
    let fake_bin2 = w2._dir.path().join("fake-ael-init-check");
    write_fake_auto_init_ael(&fake_bin2, &log_path2, true);
    let module2 = auto_init_module(&w2, fake_bin2);

    let check2 = call(&module2, "knowledge.check", json!({})).unwrap();
    assert_eq!(*(check2.at("available")), json!(true));
    assert_eq!(*(check2.at("ok")), json!(true));
    assert_eq!(*(check2.at("ignored_unowned")), json!(1));
    assert!(w2.root.join(".ael/kcl.mod").is_file());
}

#[cfg(unix)]
#[test]
fn knowledge_module_auto_init_without_authored_spec_reports_no_spec_until_spec_added() {
    let w = world();
    let fake_bin = w._dir.path().join("fake-ael-empty-init");
    let log_path = w._dir.path().join("ael-empty-init.log");
    write_fake_auto_init_ael(&fake_bin, &log_path, false);
    let module = auto_init_module(&w, fake_bin);

    let contract = call(&module, "knowledge.contract", json!({"paths": ["src/lib.rs"]})).unwrap();
    assert_eq!(
        contract,
        json!({"available": false, "reason": "no_spec", "contracts": []})
    );
    assert!(w.root.join(".ael/kcl.mod").is_file());
    assert!(w.root.join(".ael/.gen/ael/base.k").is_file());

    let check = call(&module, "knowledge.check", json!({})).unwrap();
    assert_eq!(
        check,
        json!({
            "available": false,
            "reason": "no_spec",
            "ok": true,
            "status": "unavailable",
            "diagnostics": [],
            "ignored_unowned": 0
        })
    );

    let calls_before = std::fs::read_to_string(&log_path).unwrap();
    assert_eq!(
        calls_before
            .lines()
            .filter(|l| l.ends_with(" --no-daemon init"))
            .count(),
        1,
        "init should run once: {calls_before}"
    );
    assert!(
        !calls_before.contains(" contract ") && !calls_before.contains(" check "),
        "contract/check must not run before an authored .k file exists: {calls_before}"
    );

    write(&w.root, ".ael/system.k", "schema System:\n    name: str\n");

    let contract_ready = call(&module, "knowledge.contract", json!({"paths": ["src/lib.rs"]})).unwrap();
    assert_eq!(*(contract_ready.at("available")), json!(true));
    assert_eq!(*(contract_ready.at("contracts").idx(0).at("file")), json!("src/lib.rs"));

    let check_ready = call(&module, "knowledge.check", json!({})).unwrap();
    assert_eq!(*(check_ready.at("available")), json!(true));
    assert_eq!(*(check_ready.at("ok")), json!(true));
    assert_eq!(*(check_ready.at("status")), json!("ok"));

    let calls_after = std::fs::read_to_string(&log_path).unwrap();
    assert_eq!(
        calls_after.lines().filter(|l| l.ends_with(" --no-daemon init")).count(),
        1,
        "init must remain idempotent: {calls_after}"
    );
}
