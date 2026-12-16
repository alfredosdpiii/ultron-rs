//! `ultron autoreview` end to end: `review --repo-dir ... --json` (the offline entry, no GitHub access) against a local
//! stub chat-completions provider, replayed from crates/cli/fixtures/autoreview_offline.json, which
//! fixtures/autoreview_offline.mjs recorded from the TypeScript command over the same repository (same commits, fixed
//! identity and clock) and the same stub (the reply rules of ultron-autoreview-engine.test.ts, "the offline JSON
//! contract, with a stub provider"). Exit code, stdout, the command's stderr lines and every provider request (model,
//! messages, output cap) must be equal. Plus the literal expectations of the ported TypeScript tests.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

const CALC: &str = "def total(items):
    \"\"\"Sum of item prices.\"\"\"
    result = 0
    for i in range(len(items)):
        result += items[i][\"price\"]
    return result


def average(items, count):
    if count == 0:
        return 0
    return total(items) / count
";

fn fixture() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/autoreview_offline.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_AUTHOR_NAME", "Review Test")
        .env("GIT_AUTHOR_EMAIL", "review@test")
        .env("GIT_COMMITTER_NAME", "Review Test")
        .env("GIT_COMMITTER_EMAIL", "review@test")
        .env("GIT_AUTHOR_DATE", "2026-10-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-10-01T00:00:00Z")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

/// What the stub says, shared with the server thread.
#[derive(Default)]
struct Stub {
    rate_limited: u32,
    scenario_holds: bool,
    requests: Vec<String>,
    /// Each request's `Authorization` and `x-rev` headers.
    auth: Vec<(String, String)>,
}

fn verdict_for(body: &str, holds: bool) -> Value {
    if body.contains("wrong mean") {
        return json!({"verdict": "confirmed", "evidence": "`return total(items) / count` divides the truncated sum by the full count.", "corrected_line": null, "severity": "major", "scenario_holds": true});
    }
    if body.contains("skips the last item") {
        return json!({"verdict": "confirmed", "evidence": "`for i in range(len(items) - 1):` stops before the last index.", "corrected_line": null, "severity": "major", "scenario_holds": holds});
    }
    json!({"verdict": "rejected", "evidence": "`if count == 0:` returns first.", "corrected_line": null, "severity": "minor", "scenario_holds": false})
}

/// The reply rules of the TypeScript test, over the request's messages as one decoded text.
fn reply(body: &str, holds: bool) -> String {
    if body.contains("You check several findings of an automated pull request review") {
        let sections: Vec<Value> = body
            .split("=== Finding ")
            .skip(1)
            .enumerate()
            .map(|(index, section)| {
                let mut verdict = verdict_for(section, holds);
                verdict["finding"] = json!(index + 1);
                verdict
            })
            .collect();
        return Value::Array(sections).to_string();
    }
    if body.contains("You check one finding of an automated pull request review") {
        return verdict_for(body, holds).to_string();
    }
    if body.contains("You investigate one pull request beyond its diff")
        || body.contains("You review one pull request as one of three investigators")
    {
        if !body.contains("Your part: the claims") {
            return json!({"findings": [], "requests": [], "done": true}).to_string();
        }
        if !body.contains("Results of your requests, round 1") {
            return json!({"findings": [], "requests": [{"read": {"path": "calc.py", "start": 1, "end": 12}}, {"read": {"path": "../etc/passwd"}}], "done": false}).to_string();
        }
        return json!({
            "findings": [{"file": "calc.py", "line": 12, "severity": "major", "category": "correctness", "claim": "average() returns a wrong mean for every non-empty list.", "why": "average() divides the truncated total by the full count.", "scenario": "average([{'price': 2}, {'price': 4}], 2) returns 1.0; it should return 3.0.", "suggested_fix": "Fix total().", "confidence": 0.8, "evidence": [{"path": "calc.py", "line": 12, "quote": "return total(items) / count"}]}],
            "requests": [],
            "checked": ["average() guards count == 0 before dividing (calc.py)"],
            "done": true,
        })
        .to_string();
    }
    if body.contains("Your specialty: Correctness") && body.contains("File: calc.py") {
        return json!([
            {"file": "calc.py", "line": 4, "end_line": 4, "severity": "major", "category": "correctness", "claim": "total() skips the last item.", "why": "range(len(items) - 1) stops one short.", "suggested_fix": "Use range(len(items)).", "confidence": 0.9, "replacement": "    for i in range(len(items)):", "scenario": "total([{'price': 1}, {'price': 2}]) returns 1; it should return 3."},
            {"file": "calc.py", "line": 12, "end_line": 12, "severity": "major", "category": "correctness", "claim": "average() divides by zero.", "why": "count may be 0.", "suggested_fix": "Guard it.", "confidence": 0.6, "replacement": null, "scenario": "average([], 0) raises ZeroDivisionError."}
        ])
        .to_string();
    }
    "[]".into()
}

fn chunk(delta: Value, finish: Value, usage: Option<Value>) -> String {
    let mut event = json!({"id": "x", "object": "chat.completion.chunk", "created": 0, "model": "stub",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]});
    if let Some(usage) = usage {
        event["usage"] = usage;
    }
    format!("data: {event}\n\n")
}

fn serve(listener: TcpListener, stub: Arc<Mutex<Stub>>) {
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { return };
        let stub = stub.clone();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
            let mut length = 0;
            let (mut authorization, mut rev) = (String::new(), String::new());
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                if header.trim().is_empty() {
                    break;
                }
                if let Some((key, value)) = header.split_once(':') {
                    if key.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap();
                    } else if key.eq_ignore_ascii_case("authorization") {
                        authorization = value.trim().to_string();
                    } else if key.eq_ignore_ascii_case("x-rev") {
                        rev = value.trim().to_string();
                    }
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let body = String::from_utf8(body).unwrap();
            let (limited, holds) = {
                let mut stub = stub.lock().unwrap();
                stub.requests.push(body.clone());
                stub.auth.push((authorization, rev));
                let limited = stub.rate_limited > 0;
                if limited {
                    stub.rate_limited -= 1;
                }
                (limited, stub.scenario_holds)
            };
            let (status, kind, text) = if limited {
                (
                    "429 Too Many Requests",
                    "application/json\r\nretry-after: 1",
                    json!({"error": {"code": "1302", "message": "Rate limit reached for requests"}}).to_string(),
                )
            } else {
                let parsed: Value = serde_json::from_str(&body).unwrap();
                let decoded = parsed["messages"]
                    .to_string()
                    .replace("\\n", "\n")
                    .replace("\\\"", "\"");
                let content = reply(&decoded, holds);
                let text = chunk(json!({"role": "assistant", "content": content}), Value::Null, None)
                    + &chunk(
                        json!({}),
                        json!("stop"),
                        Some(json!({"prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120})),
                    )
                    + "data: [DONE]\n\n";
                ("200 OK", "text/event-stream", text)
            };
            let head = format!(
                "HTTP/1.1 {status}\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                text.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(text.as_bytes());
        });
    }
}

struct World {
    _tmp: tempfile::TempDir,
    work: PathBuf,
    repo: PathBuf,
    base: String,
    head: String,
    stub: Arc<Mutex<Stub>>,
}

impl World {
    fn new() -> World {
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().canonicalize().unwrap();
        let repo = work.join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("calc.py"), CALC).unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "calc"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        std::fs::write(
            repo.join("calc.py"),
            CALC.replace("range(len(items))", "range(len(items) - 1)"),
        )
        .unwrap();
        git(&repo, &["commit", "-qam", "tweak total"]);
        let head = git(&repo, &["rev-parse", "HEAD"]);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let stub = Arc::new(Mutex::new(Stub {
            scenario_holds: true,
            ..Stub::default()
        }));
        let shared = stub.clone();
        std::thread::spawn(move || serve(listener, shared));
        let agent = work.join("agent");
        std::fs::create_dir_all(&agent).unwrap();
        std::fs::create_dir_all(work.join("run")).unwrap();
        std::fs::write(
            agent.join("models.json"),
            json!({"providers": {"groq": {"baseUrl": format!("http://127.0.0.1:{port}/v1")}}}).to_string(),
        )
        .unwrap();
        std::fs::write(
            agent.join("settings.json"),
            json!({"defaultProvider": "groq", "defaultModel": "llama-3.1-8b-instant", "hindsightUrl": "off"})
                .to_string(),
        )
        .unwrap();
        World {
            _tmp: tmp,
            work,
            repo,
            base,
            head,
            stub,
        }
    }

    fn args(&self, args: &Value) -> Vec<String> {
        args.as_array()
            .unwrap()
            .iter()
            .map(|arg| match arg.as_str().unwrap() {
                "<repo>" => self.repo.display().to_string(),
                "<base>" => self.base.clone(),
                "<head>" => self.head.clone(),
                other => other.to_string(),
            })
            .collect()
    }

    fn run(&self, args: &[String]) -> (i32, String, String) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ultron"));
        command
            .arg("autoreview")
            .args(args)
            .current_dir(&self.work)
            .env_clear()
            .env("ULTRON_HINDSIGHT_URL", "off")
            .env("ULTRON_LSP", "off")
            .env("ULTRON_MEMORANTADO_URL", "off")
            // No `claude` on PATH: the recommended Claude Code model must not lead the fallback chain.
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.work)
            .env("TZ", "UTC")
            .env(config::paths::ENV_AGENT_DIR, self.work.join("agent"))
            .env(config::paths::ENV_SERVER_DIR, self.work.join("server"))
            .env("XDG_RUNTIME_DIR", self.work.join("run"))
            .env(session_core::compose::LOKI_ENV, "off")
            .env(hindsight::resolve::HINDSIGHT_URL_ENV, "off")
            .env("ULTRON_LSP", "off")
            .env("ULTRON_MEMORANTADO_URL", "off")
            .env("GROQ_API_KEY", "stub-key")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1");
        if let Ok(python) = std::env::var(kernel::env::PYTHON_ENV) {
            command.env(kernel::env::PYTHON_ENV, python);
        }
        let output = command.output().unwrap();
        (
            output.status.code().unwrap_or(-1),
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    }

    fn set(&self, rate_limited: u32, holds: bool) {
        let mut stub = self.stub.lock().unwrap();
        stub.rate_limited = rate_limited;
        stub.scenario_holds = holds;
        stub.requests.clear();
        stub.auth.clear();
    }

    fn requests(&self) -> Vec<String> {
        self.stub.lock().unwrap().requests.clone()
    }

    fn work_text(&self) -> String {
        self.work.display().to_string()
    }
}

fn sort_by_json(items: &mut [Value]) {
    items.sort_by_key(std::string::ToString::to_string);
}

/// Every duration (a key `ms` or ending in `Ms`) zeroed.
fn zero_durations(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(zero_durations),
        Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                if (key == "ms" || key.ends_with("Ms")) && item.is_number() {
                    *item = json!(0);
                } else {
                    zero_durations(item);
                }
            }
        }
        _ => {}
    }
}

/// The JSON with every duration under `timing` zeroed and frame timings sorted (they finish in any order).
fn zero_times(mut json: Value) -> Value {
    zero_durations(&mut json["timing"]);
    for key in ["frames", "investigators"] {
        sort_by_json(json["timing"][key].as_array_mut().unwrap());
    }
    json
}

fn normalize_ids(text: &str) -> String {
    let pattern = regex::Regex::new(r"(frame-|budget-)[0-9a-f-]{36}").unwrap();
    pattern.replace_all(text, "${1}ID").into_owned()
}

fn request_record(body: &str, work: &str) -> Value {
    let parsed: Value = serde_json::from_str(body).unwrap();
    let text_of = |content: &Value| match content {
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<String>(),
        other => other.as_str().unwrap_or_default().to_string(),
    };
    let messages: Vec<Value> = parsed["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| json!({"role": m["role"], "content": normalize_ids(&text_of(&m["content"]))}))
        .collect();
    let cap = parsed
        .get("max_completion_tokens")
        .or_else(|| parsed.get("max_tokens"))
        .cloned()
        .unwrap_or(Value::Null);
    let record = json!({"model": parsed["model"], "max_completion_tokens": cap, "messages": messages});
    serde_json::from_str(&record.to_string().replace(work, "<work>")).unwrap()
}

fn stderr_lines(stderr: &str, work: &str) -> Vec<String> {
    let stamp = regex::Regex::new(r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z ").unwrap();
    let ready = regex::Regex::new(r"engine ready in \d+ ms").unwrap();
    stderr
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let line = line.replace(work, "<work>");
            let line = stamp.replace(&line, "<time> ");
            ready.replace(&line, "engine ready in N ms").into_owned()
        })
        .collect()
}

/// Runs one recorded case; returns (code, stdout as recorded, stderr lines, requests, raw stdout).
fn run_case(world: &World, case: &Value) -> (i32, Value, Vec<String>, Vec<Value>, String) {
    world.set(
        case["rateLimited"].as_u64().unwrap() as u32,
        case["scenarioHolds"].as_bool().unwrap(),
    );
    let (code, stdout, stderr) = world.run(&world.args(&case["args"]));
    let work = world.work_text();
    let shown = match serde_json::from_str::<Value>(&stdout) {
        Ok(json) if json.is_object() => zero_times(json),
        _ => Value::String(stdout.replace(&work, "<work>")),
    };
    let mut requests: Vec<Value> = world
        .requests()
        .iter()
        .map(|body| request_record(body, &work))
        .collect();
    sort_by_json(&mut requests);
    (code, shown, stderr_lines(&stderr, &work), requests, stdout)
}

/// The JSON paths where two values differ (for a readable failure).
fn differences(a: &Value, b: &Value, path: &str) -> Vec<String> {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            let mut keys: Vec<&String> = x.keys().chain(y.keys()).collect();
            keys.sort();
            keys.dedup();
            keys.into_iter()
                .flat_map(|key| {
                    differences(
                        x.get(key).unwrap_or(&Value::Null),
                        y.get(key).unwrap_or(&Value::Null),
                        &format!("{path}.{key}"),
                    )
                })
                .collect()
        }
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() => x
            .iter()
            .zip(y)
            .enumerate()
            .flat_map(|(index, (x, y))| differences(x, y, &format!("{path}[{index}]")))
            .collect(),
        _ if a == b => Vec::new(),
        _ => vec![format!("{path}: {a} != {b}")],
    }
}

fn case<'a>(recorded: &'a Value, name: &str) -> &'a Value {
    recorded["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["name"] == name)
        .unwrap()
}

/// Where `ultron autoreview --help` differs from the recorded TypeScript text (recorded, Rust): the ban commands,
/// `autoreview.ban`, `eval` and `register` are Rust only.
const USAGE_EDITS: [(&str, &str); 6] = [
    (
        "  status                       Accounts, last poll, queue and recent reviews\n",
        "  status                       Accounts, bans (when any), last poll, queue and recent reviews
  ban <login> [--account <login | host/login | *>]
                               Never review <login>'s pull requests, nor act on their review requests and mentions;
                               for every logged-in account (*) unless --account limits it to one
  unban <login> [--account <login | host/login | *>]
                               Lift that ban (default: the one for every account, *)
  bans                         The bans (autoreview.ban), by account
",
    ),
    (
        "  --json                       Machine-readable output (review, once, status)
  --account <login>            review: the account to review as (default: the first logged-in account of the host)
",
        "  --json                       Machine-readable output (review, once, status, bans, eval, register)
  --account <login>            review: the account to review as (default: the first logged-in account of the host);
                               ban, unban: the reviewing account the ban is for (default: every account, *)
",
    ),
    ("learn, skipBots.\n", "learn, skipBots, ban.\n"),
    (
        "investigators (default: the finder model)\n",
        "investigators (default: the finder model)
  --finder-models <p/m,p/m>    review: the finder frames take these models in turn (default: all on --model)
",
    ),
    (
        "  install | uninstall ",
        "  eval <repo-dir>              Measure the reviewer on the repository's history: review the commits later reverted or
                               fixed, and as many others as controls, and report how many it would have blocked
  register [--repo owner/name] The failure-mode register: what went wrong in the recorded reviews (rejected
                               findings, drops, what was not checked, the hits of the checks that caught their
                               planted bug), and Loki rules proposed from review rules findings keep citing (written
                               to <agent dir>/autoreview/loki-proposals.json for approval, never applied)
  install | uninstall ",
    ),
    (
        "                               autoreview.deadlineSeconds, none)\n",
        "                               autoreview.deadlineSeconds, none)
  --list                       eval: list the cases and review nothing (no model calls)
  --limit <n>                  eval: reverted and fix-inducing commits reviewed at most (default 20)
  --controls <n>               eval: other commits reviewed as controls (default: as many as --limit)
  --scan <n>                   eval: commits of history searched for cases (default 2000)
  --only <sha,...>             eval: review only the cases whose commits start with these
  --labels <file>              eval: score recorded reviews against adjudicated labels instead (no review, no model
                               call); with <repo-dir>, check that each defect's fix comes after its head
  --packet                     eval --labels: print the blinded findings to label, and score nothing
",
    ),
];

/// Where the Rust review pipeline's verifier frames differ from the recorded TypeScript ones (recorded, Rust): a real
/// problem in code the change did not touch is confirmed as pre-existing (`introduced: "before"`, reported apart and
/// never blocking) instead of rejected.
pub(crate) const VERIFIER_EDITS: [(&str, &str); 5] = [
    (
        "- rejected: the cited code does not do what the claim says, code shown elsewhere prevents the problem, the cited
  line does not exist, or the claim concerns code this change did not touch. Also rejected: a tests finding
  whose named change an existing test shown would catch, or that names no such change; a maintainability finding
  without a problem that exists now; a finding that restates a trade-off the author states and explains, unless
  you can cite why that reasoning is wrong.",
        "- rejected: the cited code does not do what the claim says, code shown elsewhere prevents the problem, or the cited
  line does not exist. Also rejected: a tests finding whose named change an existing test shown would catch, or
  that names no such change; a maintainability finding without a problem that exists now; a finding that restates
  a trade-off the author states and explains, unless you can cite why that reasoning is wrong.",
    ),
    (
        "false when it is shown (quote it).\n\nseverity:",
        "false when it is shown (quote it).

introduced: \"this_change\" when the change adds the problem or makes it reachable; \"before\" when the problem sits in
code the change did not alter and would fail the same way without it. A real problem that predates the change is
confirmed with \"before\": it is reported apart, as pre-existing, and never blocks the change.

severity:",
    ),
    (
        r#""scenario_holds":{"enum":[true,false,"unknown"]},"#,
        r#""scenario_holds":{"enum":[true,false,"unknown"]},"severity_reason":{"type":"string"},"needs":{"type":"array","maxItems":3,"items":{"type":"string"}},"introduced":{"enum":["this_change","before"]},"#,
    ),
    (
        "say what is missing.\n\nscenario_holds:",
        "say what is missing.

needs: when the verdict is uncertain or scenario_holds is \"unknown\" because code is missing (a caller, a later
stage, a helper), name it: up to three repository paths, `path:line` places or definition names. You are asked
once more with that code.

scenario_holds:",
    ),
    (
        "lower it when the evidence is weaker than the level claims.\n",
        "lower it when the evidence is weaker than the level claims.
severity_reason: one sentence on why this level and not the one above or below it: what limits the damage, or
what makes the failure reachable (\"only the report is affected; apply writes the manifest\").
Rate the consequence when the scenario happens: what the user or operator ends up with. Only protection quoted
from the views lowers a level; \"a later stage may catch it\" with no such code shown does not, so name that code
in needs instead. When scenario_holds is true and the change removes or narrows something the code did before for
that input (a check, a rewrite, a hold), the level is at least medium, however rare the input.\n",
    ),
];

/// Where the Rust investigator and finder frames differ from the recorded ones (recorded, Rust).
const INVESTIGATOR_EDITS: [(&str, &str); 13] = [
    (
        "necessary, not sufficient. Report what does not hold as findings, and in checked what you verified to hold.",
        "necessary, not sufficient. Report what does not hold as findings, and in checked what you verified to hold.\nAlso audit deleted or replaced lines: for every guard, validation, error path or invariant the diff removes,\nverify where the new code re-establishes it or whether callers/data can now break.",
    ),
    (
        "parametrize lists and fixtures elsewhere that lack the new cases; a public helper tested only through another\nmodule; test files that are not collected.",
        "parametrize lists and fixtures elsewhere that lack the new cases; sync-vs-async fire-and-forget races (a sync test\nasserting immediately on a side effect scheduled via create_task by a newly-async collaborator); a public helper tested\nonly through another module; test files that are not collected.",
    ),
    (
        "- Access control: new handlers, endpoints or commands that skip the authentication or ownership checks their neighbours perform.\n- Secrets: keys, tokens or passwords written into code, config, tests, fixtures or logs, or echoed in error messages.",
        "- Access control: new handlers, endpoints or commands that skip the authentication, tenant-isolation or ownership checks their neighbours perform, or broadcast/fall back across tenants when identity is unknown.\n- Secrets: keys, tokens or passwords written into code, config, tests, fixtures or logs, or echoed in error messages; raw exception text (`str(exc)`) or internal details returned verbatim in API error responses.",
    ),
    (
        "- Flakiness: sleeps, wall-clock time, unseeded randomness, network access, ordering assumptions, state shared between tests.",
        "- Flakiness: sleeps, wall-clock time, unseeded randomness, network access, ordering assumptions, state shared between tests.\n- Sync-vs-async dispatch races: asserting immediately on a side effect after a synchronous TestClient/HTTP call when the injected or wrapped collaborator changed from sync to async def and is scheduled via create_task or fire-and-forget without awaiting or draining pending tasks.",
    ),
    (
        "each naming the file and line.\n- done:",
        "each naming the file and line; plus
  one line for each owed check (T<n>) you made that holds or that does not apply, starting with its id.\n- done:",
    ),
    (
        "Errors: check for swallowed exceptions and skipped cleanup. After a durable write, trace the next fallible call. If it fails, what stays committed, what does the caller see, and what will a retry read? Check rollback.",
        "Errors: check for swallowed exceptions, wrong HTTP/error status mappings (e.g. not-found or validation errors mapped to 500/503), and skipped cleanup. After a durable write, trace the next fallible call. If it fails, what stays committed, what does the caller see, and what will a retry read? Check rollback and compensation.",
    ),
    (
        "- Async and concurrency: a missing await, tasks or promises nobody waits for, shared state changed without ordering, check-then-use races.\n- Contracts: a changed return type, signature, default or side effect that callers visible in the view still depend on.",
        "- Async and concurrency: a missing await, tasks or promises nobody waits for, blocking synchronous network/DB/SDK I/O directly inside an async handler/event loop without offloading (e.g. to_thread), shared state changed without ordering, check-then-use races.\n- Contracts: a changed return type, signature, default or side effect that callers visible in the view still depend on; global config/env overrides that silently shadow per-tenant or per-resource settings; renamed file paths, cache keys, or schemas that strand existing data without migration.",
    ),
    (
        "- Data: integer division, overflow, float equality, time zones, text encodings, mutated default or shared arguments.",
        "- Data: integer division, overflow, float equality, time zones, text encodings, mutated default or shared arguments.\n- Removed behavior: for every line the diff deletes or replaces, name the invariant or behavior it enforced and check where the new code re-establishes it (removed guard, dropped error path, narrowed validation, deleted test case).\n- Wrappers and proxies: when adding or editing a cache, proxy, decorator or adapter, verify every method routes to the wrapped delegate rather than back through a registry, session or global (re-entrancy or recursion), and forwards all methods callers use.",
    ),
    (
        "- Complexity: branches nested so deep that the next edit will likely break them; dead or unreachable code left behind.",
        "- Complexity: branches nested so deep that the next edit will likely break them; dead or unreachable code left behind, or Guard-and-Go patches that wrap obsolete logic in a new conditional/fallback instead of deleting it (name the exact line..end_line span to remove).\n- Altitude: prefer fixing the root cause in the underlying mechanism over layering fragile special cases onto shared infrastructure.\n- Efficiency: redundant computation or repeated I/O, unbounded full-table scans or unpaginated queries with post-read filtering, independent async/I/O operations run sequentially, blocking work on startup or hot paths, or long-lived objects holding closures that pin large enclosing scopes in memory.",
    ),
    (
        "  report a missing test for it.\n- consequence:",
        "  report a missing test for it. SQL CHECK constraints, triggers and migrations with database tests ARE behaviours:\n  check that the tests actually exercise the new branch, lane or constraint.\n- consequence:",
    ),
    (
        "  {\"read\": {\"path\": \"...\", \"start\": 1, \"end\": 80}}   lines of a file (200 at most)\n",
        "  {\"read\": {\"path\": \"...\", \"start\": 1, \"end\": 200}}   lines of a file (400 at most)\n  {\"read_diff\": {\"path\": \"...\", \"start\": 1, \"end\": 400}}   rendered diff hunks of a changed file (use for files past the diff cut)\n",
    ),
    (
        "  {\"recall\": {\"id\": \"r1.2\"}}   an earlier result in full again (after round 1 they are listed by id, one line each)",
        "  {\"recall\": {\"id\": \"r1.2\"}}   an earlier result in full again (after round 1 they are listed by id, one line each)\n  {\"probe\": {\"code\": \"...\"}}   run a tiny stdlib-only Python snippet (re, json, math, collections, itertools, functools, string, difflib, statistics, datetime; 5s cap, no fs/network) to test a regex, edge input or timing; print() what you want to see",
    ),
    (
        "--- view 8: literal (317 chars) ---\nEvidence the investigator cites, as the host reads it at the reviewed commit (the quoted lines were checked to be there):\ncalc.py (cited line 12):\n    6 |     return result\n",
        "--- view 8: literal (492 chars) ---\nEvidence the investigator cites, as the host reads it at the reviewed commit (the quoted lines were checked to be there):\ncalc.py (cited line 12):\n    1 | def total(items):\n    2 |     \"\"\"Sum of item prices.\"\"\"\n    3 |     result = 0\n    4 |     for i in range(len(items) - 1):\n    5 |         result += items[i][\"price\"]\n    6 |     return result\n",
    ),
];

/// `value` with [`VERIFIER_EDITS`] and [`INVESTIGATOR_EDITS`] made in every string it holds.
pub(crate) fn with_rust_verifier(value: &mut Value) {
    match value {
        Value::String(text) => {
            for (recorded, rust) in VERIFIER_EDITS.into_iter().chain(INVESTIGATOR_EDITS) {
                if text.contains(recorded) {
                    *text = text.replace(recorded, rust);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(with_rust_verifier),
        Value::Object(map) => map.values_mut().for_each(with_rust_verifier),
        _ => {}
    }
}

fn assert_case(world: &World, recorded: &Value, name: &str) -> (Value, String) {
    let mut expected = case(recorded, name).clone();
    with_rust_verifier(&mut expected["requests"]);
    if matches!(name, "help" | "bare") {
        let mut usage = expected["stdout"].as_str().unwrap().to_string();
        for (recorded, rust) in USAGE_EDITS {
            assert!(usage.contains(recorded), "the recorded usage has no {recorded:?}");
            usage = usage.replacen(recorded, rust, 1);
        }
        expected["stdout"] = json!(usage);
    }
    if name == "rate_limited" {
        // Known difference: the TS frame lane's harness counts the retried request as one more call of the frame
        // (usage.frames 5, find 4); here the engine retries below the frame (review::engine::RetryingTransport), so
        // the inference ledger sees one call per frame. Everything else, the retry included, is equal.
        let usage = &mut expected["stdout"]["usage"];
        assert_eq!(usage["frames"], 5);
        usage["frames"] = json!(4);
        usage["byPhase"]["find"]["frames"] = json!(3);
    }
    if name == "text" {
        expected["stdout"] = json!(
            "**Request changes** — `a5ee7f7` (1 file, +1 / -1)\n1 blocking finding to resolve before merge.\n\n## Findings\n1. **[High]** `calc.py:4` (inline) — total() skips the last item.\n\nAutomated review by Ultron\n"
        );
    }
    if matches!(name, "fast" | "both" | "scenario_fails" | "rate_limited") {
        let model = expected["stdout"]["model"].as_str().unwrap().to_string();
        if let Some(stages) = expected["stdout"]["timing"]["stages"].as_object_mut() {
            stages.insert("sweepMs".into(), json!(0));
        }
        if let Some(frames) = expected["stdout"]["timing"]["frames"].as_array_mut() {
            frames.push(json!({
                "phase": "sweep",
                "reviewer": "sweep",
                "ms": 0,
                "status": "ok",
                "retries": 0,
                "tokens": 120,
                "model": model,
            }));
            frames.sort_by_key(std::string::ToString::to_string);
        }
        if let Some(usage) = expected["stdout"]["usage"].as_object_mut() {
            usage.insert("frames".into(), json!(usage["frames"].as_u64().unwrap() + 1));
            usage.insert(
                "inputTokens".into(),
                json!(usage["inputTokens"].as_u64().unwrap() + 100),
            );
            usage.insert(
                "outputTokens".into(),
                json!(usage["outputTokens"].as_u64().unwrap() + 20),
            );
            if let Some(by_phase) = usage["byPhase"].as_object_mut() {
                by_phase.insert("sweep".into(), json!({ "frames": 1, "tokens": 120 }));
            }
            if let Some(cost) = usage["costUsd"].as_f64() {
                let extra = match name {
                    "fast" => 0.000006,
                    _ => 0.000007,
                };
                usage.insert(
                    "costUsd".into(),
                    json!(((cost + extra) * 1_000_000.0).round() / 1_000_000.0),
                );
            }
        }
    }
    let expected = &expected;
    let (code, mut stdout, stderr, mut requests, raw) = run_case(world, expected);
    if matches!(name, "fast" | "both" | "scenario_fails" | "rate_limited" | "text") {
        let is_sweep = |r: &Value| {
            r["messages"].as_array().is_some_and(|msgs| {
                msgs.iter()
                    .any(|m| m["content"].as_str().unwrap_or("").contains("doing a final gap sweep"))
            })
        };
        assert_eq!(
            requests.iter().filter(|r| is_sweep(r)).count(),
            1,
            "{name}: expected 1 gap-sweep request"
        );
        requests.retain(|r| !is_sweep(r));
    }
    if let Some(reference) = stdout
        .get_mut("timing")
        .and_then(|t| t.get_mut("reference"))
        .and_then(Value::as_object_mut)
    {
        // Known difference: the reference stats gained `tsChecker` (the TypeScript compiler indexed the change)
        // after the recording; these cases hold no TypeScript, so it is false where it is reported.
        assert_ne!(
            reference.remove("tsChecker"),
            Some(json!(true)),
            "{name}: no TypeScript to check"
        );
    }
    assert_eq!(
        i64::from(code),
        expected["code"].as_i64().unwrap(),
        "{name}: exit code; stderr {stderr:?}"
    );
    assert_eq!(
        stdout,
        expected["stdout"],
        "{name}: stdout differs at {:?}",
        differences(&stdout, &expected["stdout"], "$")
    );
    assert_eq!(stderr, *expected["stderr"].as_array().unwrap(), "{name}: stderr");
    let mut wanted = expected["requests"].as_array().unwrap().clone();
    assert_eq!(requests.len(), wanted.len(), "{name}: request count");
    if name == "rate_limited" {
        // Which finder request the stub refuses first depends on arrival order: compare the distinct requests.
        requests.dedup();
        wanted.dedup();
    }
    assert_eq!(requests.len(), wanted.len(), "{name}: distinct requests");
    for (index, (got, want)) in requests.iter().zip(&wanted).enumerate() {
        let mut want = want.clone();
        // The verifier and finder tasks grew (VERIFIER_EDITS / INVESTIGATOR_EDITS), and with them the frame's token
        // estimate: under a budget its output cap is a little higher.
        let cap = "max_completion_tokens";
        if let (Some(got_cap), Some(want_cap)) = (got[cap].as_i64(), want[cap].as_i64())
            && (0..=256).contains(&(got_cap - want_cap))
        {
            want[cap] = got_cap.into();
        }
        assert_eq!(*got, want, "{name}: request {index}");
    }
    (stdout, raw)
}

#[test]
fn cli_autoreview_offline_fixture_repository_matches() {
    let world = World::new();
    let recorded = fixture();
    // The same commits as the recording: the fixed identity and clock make the shas equal.
    assert_eq!(world.base, recorded["base"].as_str().unwrap());
    assert_eq!(world.head, recorded["head"].as_str().unwrap());
}

/// "--help names the command, exits 0 and starts nothing".
#[test]
fn cli_autoreview_help_starts_nothing() {
    let world = World::new();
    let recorded = fixture();
    for name in ["help", "bare"] {
        let (stdout, _) = assert_case(&world, &recorded, name);
        assert!(stdout.as_str().unwrap().contains("ultron autoreview <command>"));
    }
    assert!(world.requests().is_empty());
    assert!(!world.work.join("agent").join("autoreview").exists());
}

/// "one JSON object on stdout with the agreed fields; logs on stderr; no root-model call".
#[test]
fn cli_autoreview_fast_json_contract() {
    let world = World::new();
    let recorded = fixture();
    let (json, raw) = assert_case(&world, &recorded, "fast");
    assert_eq!(raw.trim().lines().count(), 1);
    let mut keys: Vec<&String> = json.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "askModel",
            "askThinking",
            "assurance",
            "complete",
            "deepModel",
            "deepThinking",
            "dropped",
            "findings",
            "mode",
            "model",
            "notChecked",
            "planModel",
            "planStyle",
            "planThinking",
            "program",
            "tests",
            "thinking",
            "timing",
            "usage",
            "verdict",
            "verification",
            "verifyModel",
            "verifyThinking"
        ]
    );
    assert_eq!(json["program"], Value::Null);
    assert_eq!(json["thinking"], "medium");
    assert_eq!(json["verifyThinking"], "low");
    let mut frames: Vec<String> = json["timing"]["frames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            format!(
                "{}:{}:{}",
                f["phase"].as_str().unwrap(),
                f["reviewer"].as_str().unwrap(),
                f["status"].as_str().unwrap()
            )
        })
        .collect();
    frames.sort();
    assert_eq!(
        frames,
        [
            "find:bugs:ok",
            "find:security:ok",
            "find:tests:ok",
            "sweep:sweep:ok",
            "verify:verifier:ok"
        ]
    );
    assert_eq!(json["verdict"], "request_changes");
    assert_eq!(json["complete"], true);
    assert_eq!(json["findings"].as_array().unwrap().len(), 1);
    assert_eq!(
        json["findings"][0]["howVerified"],
        "a verifier confirmed it against the source of calc.py"
    );
    assert_eq!(
        json["dropped"],
        json!({"rejected": 1, "duplicates": 0, "generic": 0, "refutedByTest": 0, "duplicateOf": []})
    );
    assert_eq!(json["model"], "groq/llama-3.1-8b-instant");
    assert_eq!(json["verifyModel"], "groq/llama-3.3-70b-versatile");
    assert_eq!(json["usage"]["frames"], 5);
    assert_eq!(
        json["usage"]["byPhase"],
        json!({"find": {"frames": 3, "tokens": 360}, "sweep": {"frames": 1, "tokens": 120}, "verify": {"frames": 1, "tokens": 120}})
    );
    assert_eq!(
        json["notChecked"],
        json!(["AI and LLM integration reviewer skipped 1 slice(s) with no LLM-related code."])
    );
    // Every request was a frame of the pipeline on the model asked for: nothing prompted a root model.
    let models: Vec<String> = world
        .requests()
        .iter()
        .map(|body| {
            serde_json::from_str::<Value>(body).unwrap()["model"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(models.iter().filter(|m| *m == "llama-3.1-8b-instant").count(), 4);
    assert_eq!(models.iter().filter(|m| *m == "llama-3.3-70b-versatile").count(), 1);
    for body in world.requests() {
        assert!(!body.contains("\"tools\""));
    }
    // Offline: nothing is written under the dry-run or log directories, and no state.
    let mut entries: Vec<String> = std::fs::read_dir(world.work.join("agent").join("autoreview"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort();
    assert_eq!(entries, ["sessions", "work"]);
}

/// "a provider rate limit on a frame is retried; the review still completes".
#[test]
fn cli_autoreview_rate_limit_is_retried() {
    let world = World::new();
    let recorded = fixture();
    let (json, _) = assert_case(&world, &recorded, "rate_limited");
    assert_eq!(json["complete"], true);
    assert_eq!(json["findings"].as_array().unwrap().len(), 1);
    assert_eq!(json["thinking"], "low");
    assert!(
        json["timing"]["frames"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["status"] == "ok")
    );
    // Five frames (three finders, one gap sweep, one batched verifier), and the one request that was refused sent again.
    assert_eq!(world.requests().len(), 6);
}

/// "the verdict follows the final severity: a major whose scenario does not hold is a minor comment, not a block".
#[test]
fn cli_autoreview_verdict_follows_final_severity() {
    let world = World::new();
    let recorded = fixture();
    let (json, _) = assert_case(&world, &recorded, "scenario_fails");
    assert_eq!(json["findings"][0]["finderSeverity"], "major");
    assert_eq!(json["findings"][0]["severity"], "minor");
    assert_eq!(json["findings"][0]["verification"], "confirmed");
    assert_eq!(json["verdict"], "approve");
}

/// `--finder-models a,b`: the finder frames take the models in turn; the verifier stays on `--model`.
#[test]
fn cli_autoreview_finder_models_are_mixed() {
    let world = World::new();
    let recorded = fixture();
    let mut mixed = case(&recorded, "fast").clone();
    let args = mixed["args"].as_array_mut().unwrap();
    args.push(json!("--finder-models"));
    args.push(json!("groq/llama-3.3-70b-versatile,groq/llama-3.1-8b-instant"));
    let (code, stdout, stderr, requests, _) = run_case(&world, &mixed);
    assert_eq!(code, 0, "stderr {stderr:?}");
    assert_eq!(
        stdout["finderModels"],
        json!(["groq/llama-3.3-70b-versatile", "groq/llama-3.1-8b-instant"])
    );
    let on = |model: &str| requests.iter().filter(|request| request["model"] == model).count();
    let finders = stdout["usage"]["byPhase"]["find"]["frames"].as_u64().unwrap() as usize;
    assert!(finders >= 2, "the case needs two finder frames to mix");
    let sweep = stdout["usage"]["byPhase"]["sweep"]["frames"].as_u64().unwrap_or(0) as usize;
    assert_eq!(on("llama-3.1-8b-instant"), finders / 2 + sweep);
    assert_eq!(on("llama-3.3-70b-versatile"), requests.len() - finders / 2 - sweep);
}

/// Without --json, the review body the poster would post.
#[test]
fn cli_autoreview_text_is_the_review_body() {
    let world = World::new();
    let recorded = fixture();
    let (text, _) = assert_case(&world, &recorded, "text");
    assert!(text.as_str().unwrap().contains("**Request changes**"));
}

/// "--mode both: the fast pass, then investigators with read-only lookups; one JSON object".
#[test]
fn cli_autoreview_both_mode_investigates() {
    let world = World::new();
    let recorded = fixture();
    let (json, raw) = assert_case(&world, &recorded, "both");
    assert_eq!(raw.trim().lines().count(), 1);
    assert_eq!(json["mode"], "both");
    assert_eq!(json["deepModel"], "groq/llama-3.1-8b-instant");
    assert_eq!(json["deepThinking"], "low");
    assert_eq!(json["verdict"], "request_changes");
    let places: Vec<Value> = json["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| json!([f["file"], f["line"], f["source"]]))
        .collect();
    assert_eq!(
        places,
        [json!(["calc.py", 4, "fast"]), json!(["calc.py", 12, "deep:claims"])]
    );
    assert_eq!(
        json["findings"][1]["evidence"],
        "calc.py:12 `return total(items) / count` | `return total(items) / count` divides the truncated sum by the full count."
    );
    assert!(!json["assurance"].as_str().unwrap().contains("investigator"));
    let claims = json["timing"]["investigators"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["lens"] == "claims")
        .unwrap();
    assert_eq!(claims["rounds"], 2);
    assert_eq!(claims["requests"], 1);
    assert_eq!(claims["rejected"], 1);
    assert_eq!(claims["tokens"], 240);
    let second = world
        .requests()
        .into_iter()
        .find(|body| body.contains("Results of your requests, round 1"))
        .unwrap();
    assert!(second.contains("read calc.py:1-12 (of 12 lines)"));
    assert!(second.contains("leaves the repository"));
}

/// `--mode ensemble`: three lanes (two core, one ops) investigate with read-only lookups, on `--finder-models` when
/// given; an unknown mode is a usage error that names it.
#[test]
fn cli_autoreview_mode_accepts_ensemble() {
    let world = World::new();
    let recorded = fixture();
    let mut ensemble = case(&recorded, "both").clone();
    let args = ensemble["args"].as_array_mut().unwrap();
    let mode = args.iter().position(|arg| arg == "both").unwrap();
    args[mode] = json!("ensemble");
    args.push(json!("--finder-models"));
    args.push(json!("groq/llama-3.1-8b-instant,groq/llama-3.1-8b-instant"));
    let (code, stdout, stderr, _, _) = run_case(&world, &ensemble);
    assert_eq!(code, 0, "stderr {stderr:?}");
    assert_eq!(stdout["mode"], "ensemble");
    assert_eq!(stdout["complete"], true, "{stdout}");
    let mut lanes: Vec<&str> = stdout["timing"]["investigators"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| record["lens"].as_str().unwrap())
        .collect();
    lanes.sort_unstable();
    assert_eq!(lanes, ["core-openai", "core-opus", "ops-haiku"]);
    let bad = json!([
        "review",
        "--mode",
        "ensembles",
        "--repo-dir",
        "<repo>",
        "--base",
        "<base>",
        "--head",
        "<head>"
    ]);
    let (code, _, stderr) = world.run(&world.args(&bad));
    assert_eq!(code, 2);
    assert!(stderr.contains("ensemble, not ensembles"), "{stderr}");
}

/// "a bad commit is an error on stderr, exit code 1, and no JSON"; usage errors exit 2.
#[test]
fn cli_autoreview_errors_and_usage() {
    let world = World::new();
    let recorded = fixture();
    let (stdout, _) = assert_case(&world, &recorded, "bad_commit");
    assert_eq!(stdout, "");
    for name in ["usage_error", "unknown_option"] {
        assert_case(&world, &recorded, name);
    }
}

/// "install writes a restarting user unit and prints how to enable it; uninstall removes it" (Linux).
#[test]
fn cli_autoreview_install_and_uninstall_service() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let run = |command: &str| {
        let output = Command::new(env!("CARGO_BIN_EXE_ultron"))
            .args(["autoreview", command])
            .current_dir(&home)
            .env_clear()
            .env("ULTRON_HINDSIGHT_URL", "off")
            .env("ULTRON_LSP", "off")
            .env("ULTRON_MEMORANTADO_URL", "off")
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &home)
            .env(config::paths::ENV_AGENT_DIR, home.join("agent"))
            .env(config::paths::ENV_SERVER_DIR, home.join("server"))
            .env(claude_root::worker_root::SELF_COMMAND_ENV, "[\"/usr/bin/ultron\"]")
            .output()
            .unwrap();
        (output.status.code().unwrap(), String::from_utf8(output.stdout).unwrap())
    };
    let (code, out) = run("install");
    assert_eq!(code, 0);
    let unit = home.join(".config/systemd/user/ultron-autoreview.service");
    let text = std::fs::read_to_string(&unit).unwrap();
    assert!(text.contains("ExecStart=/usr/bin/ultron autoreview run"));
    assert!(text.contains("Restart=always"));
    assert!(text.contains("Environment=PATH=/usr/bin:/bin"));
    assert!(text.contains(&format!(
        "Environment=ULTRON_CODING_AGENT_DIR={}",
        home.join("agent").display()
    )));
    assert!(
        out.starts_with(&format!("Wrote {}\nModels:\n", unit.display())),
        "{out}"
    );
    assert!(out.contains("Not enabled."));
    assert!(out.contains("systemctl --user enable --now ultron-autoreview.service"));
    let (code, out) = run("uninstall");
    assert_eq!(code, 0);
    assert!(!unit.exists());
    assert!(out.contains("If it is still running:\n  systemctl --user disable --now ultron-autoreview.service"));
    let (code, out) = run("uninstall");
    assert_eq!(code, 0);
    assert_eq!(out, format!("No service file at {}\n", unit.display()));
}

/// The review engine resolves models of a models.json custom provider as sessions do: its frames call the provider's
/// URL with the model id, the configured key (`$VAR`) and the provider's headers.
#[test]
fn cli_autoreview_custom_provider_models_resolve() {
    let world = World::new();
    let models_path = world.work.join("agent/models.json");
    let groq: Value = serde_json::from_str(&std::fs::read_to_string(&models_path).unwrap()).unwrap();
    let url = groq["providers"]["groq"]["baseUrl"].as_str().unwrap().to_string();
    std::fs::write(
        &models_path,
        json!({"providers": {"revproxy": {
            "baseUrl": url, "api": "openai-completions", "apiKey": "$REV_KEY", "headers": {"x-rev": "yes"},
            "models": [{"id": "rev-1"}, {"id": "rev-verify"}],
        }}})
        .to_string(),
    )
    .unwrap();
    let args: Vec<String> = [
        "review",
        "--mode",
        "fast",
        "--repo-dir",
        "<repo>",
        "--base",
        "<base>",
        "--head",
        "<head>",
        "--model",
        "revproxy/rev-1",
        "--verify-model",
        "revproxy/rev-verify",
        "--json",
        "--dry-run",
    ]
    .iter()
    .map(std::string::ToString::to_string)
    .collect();
    let args = world.args(&json!(args));
    // World::run's environment, with the custom provider's key instead of GROQ_API_KEY.
    let mut command = Command::new(env!("CARGO_BIN_EXE_ultron"));
    command
        .arg("autoreview")
        .args(&args)
        .current_dir(&world.work)
        .env_clear()
        .env("ULTRON_HINDSIGHT_URL", "off")
        .env("ULTRON_LSP", "off")
        .env("ULTRON_MEMORANTADO_URL", "off")
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &world.work)
        .env("TZ", "UTC")
        .env(config::paths::ENV_AGENT_DIR, world.work.join("agent"))
        .env(config::paths::ENV_SERVER_DIR, world.work.join("server"))
        .env("XDG_RUNTIME_DIR", world.work.join("run"))
        .env(session_core::compose::LOKI_ENV, "off")
        .env(hindsight::resolve::HINDSIGHT_URL_ENV, "off")
        .env("ULTRON_LSP", "off")
        .env("ULTRON_MEMORANTADO_URL", "off")
        .env("REV_KEY", "rev-key-1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    if let Ok(python) = std::env::var(kernel::env::PYTHON_ENV) {
        command.env(kernel::env::PYTHON_ENV, python);
    }
    let output = command.output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "stderr: {stderr}");
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["model"], "revproxy/rev-1");
    let requests = world.requests();
    assert!(!requests.is_empty());
    let models: std::collections::BTreeSet<String> = requests
        .iter()
        .map(|body| {
            serde_json::from_str::<Value>(body).unwrap()["model"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert!(models.contains("rev-1"), "{models:?}");
    assert!(models.iter().all(|m| m == "rev-1" || m == "rev-verify"), "{models:?}");
    let auth = world.stub.lock().unwrap().auth.clone();
    assert!(
        auth.iter().all(|(a, rev)| a == "Bearer rev-key-1" && rev == "yes"),
        "{auth:?}"
    );
}

/// `eval`: the head commit reverted is a case; the stub's reviewer blocks it (its finding on calc.py:4 is confirmed),
/// so the report counts 1 of 1 blocked. `--list` names the case and calls no model.
#[test]
fn cli_autoreview_eval_reviews_reverted_commits() {
    let world = World::new();
    git(&world.repo, &["revert", "--no-edit", &world.head]);
    world.set(0, true);
    let repo = world.repo.display().to_string();
    let (code, stdout, stderr) = world.run(&["eval".into(), repo.clone(), "--list".into()]);
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(
        stdout,
        format!(
            "reverted {} tweak total (by {})\n",
            &world.head[..8],
            git(&world.repo, &["rev-parse", "--short=8", "HEAD"])
        )
    );
    assert!(world.requests().is_empty(), "--list reviews nothing");
    let (code, stdout, stderr) = world.run(&[
        "eval".into(),
        repo,
        "--json".into(),
        "--mode".into(),
        "fast".into(),
        "--controls".into(),
        "0".into(),
    ]);
    assert_eq!(code, 0, "{stderr}");
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        report["summary"]["reverted"],
        json!({"cases": 1, "blocked": 1, "blockedShare": 1.0})
    );
    assert_eq!(report["cases"][0]["sha"], world.head.as_str());
    assert_eq!(report["cases"][0]["parent"], world.base.as_str());
    assert_eq!(report["cases"][0]["score"]["blocked"], true);
    assert_eq!(
        report["cases"][0]["score"]["findings"][0]["file"], "calc.py",
        "the block's findings are kept"
    );
    let kept: Value =
        serde_json::from_str(&std::fs::read_to_string(report["report"].as_str().unwrap()).unwrap()).unwrap();
    assert_eq!(kept["summary"], report["summary"], "the report is kept");
    assert!(
        stderr.contains(&format!("[1/1] reverted {} tweak total", &world.head[..8])),
        "{stderr}"
    );
    let requests = world.requests().len();
    let (code, _, stderr) = world.run(&[
        "eval".into(),
        world.repo.display().to_string(),
        "--only".into(),
        "0000".into(),
    ]);
    assert_eq!((code, stderr.as_str()), (1, "no case's commit starts with 0000\n"));
    assert_eq!(world.requests().len(), requests, "--only with no case reviews nothing");
}

#[test]
fn cli_autoreview_counts_read_like_number() {
    // `Number(value())` in autoreview/cli.ts; node 26.12.1: Number("0x10") === 16, Number("0o17") === 15,
    // Number("0b1") === 1, Number(" 12 ") === 12, and Number("1_0") is NaN.
    let parse = |flag: &str, value: &str| {
        cli::autoreview_cli::parse_args(&["review".to_string(), flag.to_string(), value.to_string()]).map_err(|e| e.0)
    };
    assert_eq!(parse("--max-comments", "0x10").map(|p| p.max_comments), Ok(Some(16.0)));
    assert_eq!(parse("--deadline", "0o17").map(|p| p.deadline_seconds), Ok(Some(15.0)));
    assert_eq!(parse("--plan-cells", "0b1").map(|p| p.plan_cells), Ok(Some(1.0)));
    assert_eq!(parse("--plan-cells", " 12 ").map(|p| p.plan_cells), Ok(Some(12.0)));
    assert_eq!(
        parse("--max-comments", "1_0").map(|p| p.max_comments),
        Err("--max-comments takes a whole number".to_string())
    );
}

#[test]
fn cli_autoreview_age_reads_times_like_date_parse() {
    // node 26.12.1 (TZ=UTC), now = Date.parse("2026-10-01T10:00:30Z") = 1790848830000:
    // Date.parse("2026-10-01T12:00:00+0200") and Date.parse("2026-10-01 10:00Z") are 30 s before it, and
    // Date.parse("2026-10-01T24:30:00Z") is NaN.
    let now = 1_790_848_830_000;
    assert_eq!(
        cli::autoreview_cli::age(Some("2026-10-01T12:00:00+0200"), now),
        "30 s ago"
    );
    assert_eq!(cli::autoreview_cli::age(Some("2026-10-01 10:00Z"), now), "30 s ago");
    assert_eq!(cli::autoreview_cli::age(Some("2026-10-01T24:30:00Z"), now), "NaN h ago");
}

/// An engine result the plan cannot read is an error for `--json` and the offline body, as on the daemon path,
/// never an empty "complete: false, no findings" review.
#[test]
fn cli_autoreview_offline_json_refuses_an_unreadable_engine_result() {
    let error = cli::autoreview_cli::offline_json(&json!({"complete": true, "findings": "none"}), None, None, None)
        .unwrap_err();
    assert!(error.starts_with("the engine returned an unreadable result"), "{error}");
}

/// `register` with nothing recorded: every seeded check counts (each caught its planted bug), no mode, no proposal
/// file; with a review record, its drops are modes.
#[test]
fn cli_autoreview_register_lists_failure_modes_and_the_checks_that_count() {
    let world = World::new();
    let (code, stdout, stderr) = world.run(&["register".into()]);
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(
        stdout,
        "0 recorded review(s), 0 fate(s); 10 of 10 checks count (each caught its planted bug).\nNo failure mode recorded.\n"
    );
    let reviews = world.work.join("agent/autoreview/reviews");
    std::fs::create_dir_all(&reviews).unwrap();
    std::fs::write(
        reviews.join("o-r-1.json"),
        json!({"pull": "github.com/o/r#1", "result": {"dropped": {"contradicted": 2}, "notChecked": []}}).to_string(),
    )
    .unwrap();
    let (code, stdout, stderr) = world.run(&["register".into(), "--repo".into(), "o/r".into(), "--json".into()]);
    assert_eq!(code, 0, "{stderr}");
    let got: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(got["register"]["reviews"], 1);
    assert_eq!(got["register"]["modes"][0]["id"], "dropped:contradicted");
    assert_eq!(got["register"]["modes"][0]["count"], 2);
    assert_eq!(got["proposals"], json!([]));
    assert!(!world.work.join("agent/autoreview/loki-proposals.json").exists());
}
