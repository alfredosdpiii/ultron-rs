//! `knowledge.relations` (knowledge_api.py, graph, session_core::session_knowledge) in the product's session: a
//! root cell commits a small repository in the session directory and asks for its relations; plain code settles
//! the environment read, the judge (a loopback d1 server) settles the settings lookup it could not, and the
//! verdict is cached in the knowledge store under the agent directory. New in Rust: literal expectations.

use crate::common::JsonExt;
use crate::p_session_support;
use crate::reopen_support;

use p_session_support::{Setup, actor, in_order, text, tool};
use ultron_json::{JsonValue as Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

/// A d1 server answering yes (`noul: 0.97`) to every question it is asked; the bodies it saw.
fn fake_d1() -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut first = String::new();
            let _ = reader.read_line(&mut first);
            let mut length = 0;
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                    break;
                }
                if let Some((k, v)) = header.split_once(':')
                    && k.eq_ignore_ascii_case("content-length")
                {
                    length = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0; length];
            let _ = reader.read_exact(&mut body);
            let body: Value = ultron_json::from_json_str(std::str::from_utf8(&body).unwrap_or_default()).unwrap_or(Value::Null);
            let answers: ultron_json::JsonMap = body.at("questions")
                .as_object()
                .into_iter()
                .flatten()
                .map(|(name, _)| (name.clone(), json!({"noul": 0.97})))
                .collect();
            log.lock().unwrap().push(body);
            let answer = json!({"answers": answers, "ms": 12.0}).to_string();
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                answer.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(answer.as_bytes());
        }
    });
    (base, seen)
}

const CELL: &str = r#"import json, os, subprocess
env = dict(os.environ, GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_NOSYSTEM="1")
def g(*args):
    subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", *args],
                   check=True, env=env, capture_output=True)
os.makedirs("src", exist_ok=True)
with open("src/lib.rs", "w") as f:
    f.write('pub fn home() -> String {\n    std::env::var("STORE_HOME").unwrap_or_default()\n}\n\npub fn level(settings: &Settings) -> String {\n    settings.get("log.level")\n}\n')
g("init", "-q", "-b", "main"); g("add", "-A"); g("commit", "-q", "-m", "base")
found = await knowledge.relations()
print('found', json.dumps(found))
again = await knowledge.relations(kinds="reads_config")
print('again', json.dumps(again))
try:
    await knowledge.relations(kinds=["calls"])
except ValueError as e:
    print('error', json.dumps(str(e)))
print('doc', json.dumps('reads_config' in (type(knowledge).__doc__ or '')))"#;

fn printed(output: &str, prefix: &str) -> Vec<Value> {
    output
        .lines()
        .filter_map(|l| l.strip_prefix(&format!("{prefix} ")))
        .map(|l| ultron_json::from_json_str(l).unwrap())
        .collect()
}

#[test]
fn session_core_knowledge_relations_settles_with_the_judge_and_caches_it() {
    let (base, seen) = fake_d1();
    let a = actor(
        in_order(vec![tool("toolu_1", CELL), text("done")]),
        Setup {
            settings: Some(json!({"judge": {"provider": ["d1"], "d1": {"url": base}}})),
            vars: vec![("ULTRON_D1_KEY", ["fake", "-d1-", "key"].concat())],
            ..Setup::default()
        },
    );
    let ended = a.prompt("relations");
    assert_eq!(ended.at("error"), &Value::Null, "{ended}");
    let results = a.requests().last().map(p_session_support::tool_results).unwrap();
    let output = results[0].as_str().unwrap().to_string();
    let found = &printed(&output, "found")[0];
    let summary: Vec<String> = found.at("relations")
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            format!(
                "{} {} [{} by {}]",
                r.at("subject").as_str().unwrap(),
                r.at("object").as_str().unwrap(),
                r.at("status").as_str().unwrap(),
                r.at("checked_by").as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            "src/lib.rs::home STORE_HOME [accepted by code]",
            "src/lib.rs::level log.level [accepted by d1]"
        ],
        "{output}"
    );
    assert_eq!(*(found.at("judge")), json!({"calls": 1, "cost_usd": 0.0, "abstained": 0}));
    assert_eq!(found.at("mirror"), &Value::Null);
    let again = &printed(&output, "again")[0];
    assert_eq!(
        (again.at("read").clone(), again.at("judge").at("calls").clone()),
        (json!(0), json!(0))
    );
    assert_eq!(again.at("relations").idx(1).at("rung").as_str(), Some("first"));
    assert_eq!(
        printed(&output, "error"),
        [json!(
            "knowledge.relations kind 'calls' is not one of reads_config, serves_route, touches_table, tests"
        )]
    );
    assert_eq!(printed(&output, "doc"), [json!(true)]);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let text = seen[0].at("text").as_str().unwrap();
    assert!(
        text.starts_with("[0] src/lib.rs line 6:\n") && text.contains("settings.get(\"log.level\")"),
        "{text}"
    );
    assert!(
        seen[0].at("questions").at("r0").at("instructions")
            .as_str()
            .unwrap()
            .starts_with("Snippet [0]: Does")
    );
    // The store is the agent directory's, shared with reviews.
    assert!(a.root.join("agent/knowledge/graph.db").exists());
    let judged: Vec<Value> = a
        .writes()
        .into_iter()
        .filter(|w| w.at("kind").as_str() == Some("usage") && w.at("details").at("source").as_str() == Some("judge"))
        .collect();
    assert_eq!(judged.len(), 1);
    assert_eq!(judged[0].at("details").at("kind").as_str(), Some("relation"));
}

#[cfg(unix)]
fn write_fake_ael_script(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let script = r#"#!/bin/sh
saw_root=0
saw_no_daemon=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --root)
      saw_root=1
      shift 2
      ;;
    --no-daemon)
      saw_no_daemon=1
      shift
      ;;
    *)
      break
      ;;
  esac
done

if [ "$saw_root" -ne 1 ] || [ "$saw_no_daemon" -ne 1 ]; then
  echo "missing --root or --no-daemon" >&2
  exit 2
fi

for arg in "$@"; do
  if [ "$arg" = "--yes" ] || [ "$arg" = "--strict" ]; then
    echo "forbidden flag $arg" >&2
    exit 2
  fi
done

sub="$1"
shift
case "$sub" in
  contract)
    items=""
    sep=""
    for arg in "$@"; do
      case "$arg" in
        --json|--) continue ;;
        src/owned.ts)
          item='{"status":"ok","file":"src/owned.ts","contract":{"kind":"source","exists":true,"owners":[{"entity":"component.api","glob":"src/owned.ts","primary":true}],"boundaries_enforced":true,"forbids":[{"target":"component.ui","declared_by":"component.api","reason":"no UI deps","per":[]}],"forbidden_effects":[{"entity":"component.api","title":"Pure","effects":["fs.write"]}],"invariants":[{"entity":"inv.prose","statement":"prose dropped"}],"constraints":[{"entity":"con.prose","statement":"prose dropped"}],"uses":["component.core"],"also_in_scope":{"decisions":["decision.ignored"]},"verifiers":[{"entity":"inv.one","kind":"symbol","target":"tests/api.test.ts#t1","file":"tests/api.test.ts","line":10}],"component_verifiers":[{"entity":"inv.one","kind":"symbol","target":"tests/api.test.ts#t1","file":"tests/api.test.ts","line":10},{"entity":"inv.two","kind":"symbol","target":"tests/api.test.ts#t2","file":"tests/api.test.ts","line":22}],"anchors":[{"symbol":"fetchApi","lines":[5,20],"lock_state":"match","signature":"fn fetchApi()","entities":["op.fetch"]},{"symbol":"helper","lines":[22,30],"lock_state":"unlocked","signature":"fn helper()","entities":["op.helper"]}],"decisions":[{"entity":"decision.use_fetch","via":"component.api"}]}}'
          ;;
        *)
          item="{\"status\":\"ok\",\"file\":\"$arg\",\"contract\":{\"kind\":\"source\",\"exists\":false,\"owners\":[],\"boundaries_enforced\":false}}"
          ;;
      esac
      items="${items}${sep}${item}"
      sep=","
    done
    printf '{"corpus_status":"complete","items":[%s]}\n' "$items"
    exit 0
    ;;
  inspect)
    printf '%s\n' '{"entities":[{"key":{"kind":"decision","id":"use_fetch"},"body":{"Decision":{"rejected_alternatives":{"axios":"Extra dependency not needed.","xml_http":"Legacy callback API."}}}}]}'
    exit 0
    ;;
  check)
    printf '%s\n' '{"status":"evaluated","strict":false,"diagnostics":[{"severity":"error","rule":"bind/unowned-file","message":"Unowned file","entity":null,"loc":{"file":"src/proto.ts","line":1},"fix_in_code":""},{"severity":"warning","rule":"lint/orphan-requirement","message":"Warning ignored","entity":{"kind":"requirement","id":"r1"},"loc":{"file":"src/owned.ts","line":1},"fix_in_code":""},{"severity":"error","rule":"arch/forbidden-dep","message":"component.api forbids component.ui","entity":{"kind":"component","id":"api"},"loc":{"file":"src/owned.ts","line":3},"fix_in_code":"Remove the import from ui."}]}'
    exit 1
    ;;
  *)
    echo "unexpected subcommand: $sub" >&2
    exit 2
    ;;
esac
"#;
    std::fs::write(path, script).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

const AEL_CELL: &str = r#"import json, os, subprocess
env = dict(os.environ, GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_NOSYSTEM="1")
def g(*args):
    subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", *args],
                   check=True, env=env, capture_output=True)
os.makedirs("src", exist_ok=True)
with open("src/owned.ts", "w") as f:
    f.write("export const x = 1;\n")
g("init", "-q", "-b", "main"); g("add", "-A"); g("commit", "-q", "-m", "base")

no_spec_contract = await knowledge.contract("src/owned.ts")
no_spec_check = await knowledge.check()
print("no_spec_contract", json.dumps(no_spec_contract))
print("no_spec_check", json.dumps(no_spec_check))

os.makedirs(".ael", exist_ok=True)
with open(".ael/kcl.mod", "w") as f:
    f.write("[package]\nname = \"demo\"\n")
with open(".ael/system.k", "w") as f:
    f.write("schema System:\n    name: str\n")

contract = await knowledge.contract(["src/owned.ts", "src/proto.ts"])
check_all = await knowledge.check()
check_proto = await knowledge.check("src/proto.ts")
print("contract", json.dumps(contract))
print("check_all", json.dumps(check_all))
print("check_proto", json.dumps(check_proto))

errors = []
for bad in ([], "", "../x", "/abs", "-flag"):
    try:
        await knowledge.contract(bad)
    except ValueError as e:
        errors.append(str(e))
print("errors", json.dumps(len(errors)))
print("doc", json.dumps("knowledge.contract" in (type(knowledge).__doc__ or "") and "knowledge.check" in (type(knowledge).__doc__ or "")))"#;

#[cfg(unix)]
#[test]
fn session_core_knowledge_ael_contract_and_check_end_to_end() {
    if std::env::var_os("ULTRON_TEST_AEL_CHILD").is_none() {
        let tmp = crate::common::tempdir().unwrap();
        let fake_ael = tmp.path().join("fake-ael");
        write_fake_ael_script(&fake_ael);
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "knowledge_api::session_core_knowledge_ael_contract_and_check_end_to_end",
                "--nocapture",
            ])
            .env("ULTRON_TEST_AEL_CHILD", "1")
            .env("ULTRON_AEL_BIN", &fake_ael)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "child test failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }

    let a = actor(
        in_order(vec![tool("toolu_1", AEL_CELL), text("done")]),
        Setup::default(),
    );
    let ended = a.prompt("ael visibility");
    assert_eq!(ended.at("error"), &Value::Null, "{ended}");
    let results = a.requests().last().map(p_session_support::tool_results).unwrap();
    let output = results[0].as_str().unwrap().to_string();

    assert_eq!(
        printed(&output, "no_spec_contract")[0],
        json!({"available": false, "reason": "no_spec", "contracts": []}),
        "{output}"
    );
    assert_eq!(
        printed(&output, "no_spec_check")[0],
        json!({
            "available": false,
            "reason": "no_spec",
            "ok": true,
            "status": "unavailable",
            "diagnostics": [],
            "ignored_unowned": 0
        }),
        "{output}"
    );

    let contract = &printed(&output, "contract")[0];
    assert_eq!(*(contract.at("available")), json!(true), "{output}");
    assert_eq!(contract.at("reason"), &Value::Null, "{output}");
    let items = contract.at("contracts").as_array().unwrap();
    assert_eq!(items.len(), 2, "{output}");
    let owned = &items[0];
    assert_eq!(*(owned.at("file")), json!("src/owned.ts"));
    assert_eq!(*(owned.at("owned")), json!(true));
    assert_eq!(*(owned.at("owners")), json!(["component.api"]));
    assert_eq!(*(owned.at("boundaries_enforced")), json!(true));
    assert!(owned.get("invariants").is_none());
    assert!(owned.get("constraints").is_none());
    assert!(owned.get("uses").is_none());
    assert!(owned.get("also_in_scope").is_none());
    assert_eq!(owned.at("verifiers").as_array().unwrap().len(), 2);
    assert_eq!(*(owned.at("verifiers").idx(0).at("scope")), json!("file"));
    assert_eq!(*(owned.at("verifiers").idx(1).at("scope")), json!("component"));
    assert_eq!(owned.at("locked_anchors").as_array().unwrap().len(), 1);
    assert_eq!(*(owned.at("locked_anchors").idx(0).at("symbol")), json!("fetchApi"));
    assert_eq!(*(owned.at("rejected_alternatives")), json!([
            {"decision": "decision.use_fetch", "alternative": "axios", "reason": "Extra dependency not needed."},
            {"decision": "decision.use_fetch", "alternative": "xml_http", "reason": "Legacy callback API."}
        ])
    );
    assert!(owned.get("error").is_none());

    let unowned = &items[1];
    assert_eq!(*(unowned.at("file")), json!("src/proto.ts"));
    assert_eq!(*(unowned.at("owned")), json!(false));
    assert_eq!(*(unowned.at("owners")), json!([]));
    assert!(unowned.get("error").is_none());

    let check_all = &printed(&output, "check_all")[0];
    assert_eq!(*(check_all.at("available")), json!(true));
    assert_eq!(*(check_all.at("ok")), json!(false));
    assert_eq!(*(check_all.at("status")), json!("violations"));
    assert_eq!(*(check_all.at("ignored_unowned")), json!(1));
    assert_eq!(check_all.at("diagnostics").as_array().unwrap().len(), 1);
    assert_eq!(*(check_all.at("diagnostics").idx(0).at("rule")), json!("arch/forbidden-dep"));
    assert_eq!(*(check_all.at("diagnostics").idx(0).at("entity")), json!("component.api"));

    let check_proto = &printed(&output, "check_proto")[0];
    assert_eq!(*(check_proto.at("ok")), json!(true));
    assert_eq!(*(check_proto.at("status")), json!("ok"));
    assert_eq!(*(check_proto.at("ignored_unowned")), json!(1));
    assert_eq!(*(check_proto.at("diagnostics")), json!([]));

    assert_eq!(printed(&output, "errors")[0], json!(5));
    assert_eq!(printed(&output, "doc")[0], json!(true));
}

#[cfg(unix)]
#[test]
fn session_actor_auto_initializes_ael_in_git_repo_on_startup() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::mpsc;
    use std::time::Duration;

    let home = reopen_support::Home::new(None);
    let git = std::process::Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(&home.cwd)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(git.success(), "git init failed");

    let done_fifo = home.root.join("ael-init.fifo");
    let mkfifo = std::process::Command::new("mkfifo")
        .arg(&done_fifo)
        .stdin(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(mkfifo.success(), "mkfifo failed");

    let (init_tx, init_rx) = mpsc::channel();
    let fifo_for_reader = done_fifo.clone();
    std::thread::spawn(move || {
        let _ = init_tx.send(std::fs::read_to_string(&fifo_for_reader));
    });

    let fake_ael = home.root.join("fake-ael-startup");
    let log_path = home.root.join("ael-startup.log");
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
  echo "missing required flags" >&2
  exit 2
fi
case "$1" in
  init)
    mkdir -p "$root/.ael"
    printf '[package]
name = "demo"
' > "$root/.ael/kcl.mod"
    printf 'ready
' > '{fifo}'
    exit 0
    ;;
  check)
    printf '%s
' '{{"status":"evaluated","strict":false,"diagnostics":[{{"severity":"error","rule":"bind/unowned-file","message":"unowned","entity":null,"loc":{{"file":"src/new.rs","line":1}},"fix_in_code":""}}]}}'
    exit 1
    ;;
  *)
    exit 2
    ;;
esac
"#,
        log = log_path.display(),
        fifo = done_fifo.display(),
    );
    std::fs::write(&fake_ael, script).unwrap();
    std::fs::set_permissions(&fake_ael, std::fs::Permissions::from_mode(0o755)).unwrap();

    let cell = r#"import json
res = await knowledge.check()
print("auto_check", json.dumps(res))"#;
    let fake_str = fake_ael.display().to_string();
    let worker = home.open(
        in_order(vec![tool("toolu_auto_1", cell), text("done")]),
        &[
            (session_core::graph::ael::AEL_AUTO_INIT_ENV, "1"),
            (session_core::graph::ael::AEL_BIN_ENV, fake_str.as_str()),
        ],
        None,
    );

    let signal = init_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("startup ael-auto-init thread should run init")
        .expect("fifo read should succeed");
    assert_eq!(signal.trim(), "ready");
    assert!(home.cwd.join(".ael/kcl.mod").is_file());
    std::fs::write(
        home.cwd.join(".ael/system.k"),
        "# authored spec
",
    )
    .unwrap();

    let ended = worker
        .call(session_core::core::Op::PromptAndWait {
            message: "check ael".into(),
            images: Vec::new(),
        })
        .unwrap()
        .unwrap();
    assert_eq!(ended.at("error"), &Value::Null, "{ended}");
    let results = worker.requests().last().map(p_session_support::tool_results).unwrap();
    let output = results[0].as_str().unwrap().to_string();
    let check = &printed(&output, "auto_check")[0];
    assert_eq!(*(check.at("available")), json!(true), "{output}");
    assert_eq!(*(check.at("ok")), json!(true), "{output}");
    assert_eq!(*(check.at("status")), json!("ok"), "{output}");
    assert_eq!(*(check.at("ignored_unowned")), json!(1), "{output}");

    let logged = std::fs::read_to_string(&log_path).unwrap();
    let expected_init = format!("--root {} --no-daemon init", home.cwd.display());
    assert!(
        logged.lines().any(|line| line == expected_init),
        "expected {expected_init:?} in:
{logged}"
    );
    assert_eq!(
        logged.lines().filter(|line| line.ends_with(" init")).count(),
        1,
        "init should run exactly once:
{logged}"
    );
}
