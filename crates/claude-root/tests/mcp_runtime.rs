//! `ultron mcp` servers run in-process through their product entry (`mcp_server::start` + the MCP `serve` loop over
//! pipes, as `mcp_server::run` drives them), with a private temp root as their environment: no `claude` on the
//! injected PATH (children are Ultron lanes), Loki off, and an OpenAI-compatible fake provider on 127.0.0.1 where a
//! test runs a child. Covered (mcp-server.ts, external-root.ts, session-worker.ts with `externalRoot`):
//!
//! - a subagent server's `rlm.finish` is relayed to its parent as `child.finish` with ULTRON_PARENT_TOKEN, which its
//!   kernel never sees; its spawns count from `--level` and `--allowance`;
//! - `--children ultron` children run on `--ultron-child-model`, and a keyed frame model's key resolves per request;
//! - `ctx.*` works on the root lane, shell-job ends reach Claude Code at the top of the next result, and
//!   `ctx.state`, `rlm.pool` and `async.pending` are answered over the control socket;
//! - the nudges of ULTRON_TOOL_ROUNDS_NUDGE are appended to cell results;
//! - the shutdown a signal runs (tested as the function it calls, never with a signal) unregisters the server and
//!   closes its runtime.

use claude_root::control::{ControlClient, listen};
use claude_root::mcp_protocol::serve;
use claude_root::mcp_server::{Running, start};
use crate::common::JsonExt;
use ultron_json::{JsonMap as Map, JsonValue as Value};
use session_core::RunEnv;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Hang guard only: every wait below ends on a condition.
const HANG_GUARD: Duration = Duration::from_secs(120);

fn python() -> String {
    kernel::env::python(|name| std::env::var(name).ok())
}

fn repo() -> PathBuf {
    std::fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../repo")).unwrap()
}

struct Root {
    dir: crate::common::TempDir,
}

impl Root {
    fn new() -> Root {
        let dir = crate::common::tempdir_in("/tmp", "ucm-").unwrap();
        for sub in ["h", "a", "s", "r", "w", "tmp"] {
            std::fs::create_dir(dir.path().join(sub)).unwrap();
        }
        Root { dir }
    }

    fn path(&self, sub: &str) -> PathBuf {
        self.dir.path().join(sub)
    }

    fn env(&self, extra: &[(&str, &str)]) -> RunEnv {
        let p = |s: &str| self.path(s).display().to_string();
        let mut vars: Vec<(String, String)> = vec![
            ("ULTRON_HINDSIGHT_URL".into(), "off".into()),
            ("ULTRON_LSP".into(), "off".into()),
            ("ULTRON_MEMORANTADO_URL".into(), "off".into()),
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("HOME".into(), p("h")),
            (config::paths::ENV_AGENT_DIR.into(), p("a")),
            (config::paths::ENV_SERVER_DIR.into(), p("s")),
            ("XDG_RUNTIME_DIR".into(), p("r")),
            ("ULTRON_TMPDIR".into(), p("tmp")),
            (
                claude_root::worker_root::SELF_COMMAND_ENV.into(),
                r#"["/opt/ultron/bin/ultron"]"#.into(),
            ),
            (session_core::compose::LOKI_ENV.into(), "off".into()),
            (kernel::env::PYTHON_ENV.into(), python()),
            (config::env::OFFLINE_ENV.into(), "1".into()),
        ];
        for (key, value) in extra {
            vars.retain(|(k, _)| k != key);
            vars.push((key.to_string(), value.to_string()));
        }
        RunEnv {
            cwd: self.path("w"),
            home: self.path("h"),
            var: Arc::new(move |k: &str| vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())),
            package: repo().join("packages/coding-agent"),
        }
    }
}

/// A server started through its product entry, its MCP connection on pipes.
struct Server {
    running: Arc<Running>,
    stdin: Option<std::io::PipeWriter>,
    stdout: BufReader<std::io::PipeReader>,
    serving: Option<std::thread::JoinHandle<()>>,
    next: u64,
}

impl Server {
    fn start(args: &[&str], env: RunEnv) -> Server {
        let argv: Vec<String> = args.iter().map(std::string::ToString::to_string).collect();
        let (running, handlers) = start(&argv, &claude_root::Ctx { env }).unwrap();
        let (input, stdin) = std::io::pipe().unwrap();
        let (stdout, output) = std::io::pipe().unwrap();
        let serving = std::thread::spawn(move || {
            serve(handlers, &mut BufReader::new(input), Box::new(output));
        });
        let mut server = Server {
            running,
            stdin: Some(stdin),
            stdout: BufReader::new(stdout),
            serving: Some(serving),
            next: 0,
        };
        server.call("initialize", json!({"protocolVersion": "2025-06-18"}));
        server
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
        loop {
            let mut text = String::new();
            assert!(self.stdout.read_line(&mut text).unwrap() > 0, "the server closed");
            let message: Value = ultron_json::parse(&text).unwrap();
            if message.at("id").as_u64() == Some(id) {
                return message;
            }
        }
    }

    /// One cell's result text.
    fn cell(&mut self, code: &str) -> String {
        let reply = self.call("tools/call", json!({"name": "rlm", "arguments": {"code": code}}));
        reply.at("result").at("content").idx(0).at("text").as_str().unwrap().to_string()
    }

    fn control(&self, op: &str, fields: Value) -> Result<Value, String> {
        let mut client = ControlClient::connect(Path::new(&self.running.socket()), HANG_GUARD)?;
        client.request(op, fields.as_object().cloned().unwrap_or_default(), HANG_GUARD)
    }

    fn inspect(&self, request: &str) -> Result<Value, String> {
        self.control("inspect", json!({"request": request, "payload": {}}))
    }

    fn close(mut self) {
        drop(self.stdin.take());
        self.serving.take().unwrap().join().unwrap();
        self.running.shutdown();
    }
}

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + HANG_GUARD;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The requests a fake parent server received.
type Requests = Arc<Mutex<Vec<Map>>>;

/// A parent server's control socket that records `child.finish` requests and accepts them.
fn parent(root: &Root) -> (claude_root::control::ControlServer, Requests) {
    let seen: Requests = Arc::default();
    let record = seen.clone();
    let server = listen(
        &root.path("r/parent.sock"),
        Arc::new(move |request: Map| {
            record.lock().unwrap().push(request);
            Ok(json!({"recorded": true, "status": "blocked"}))
        }),
    )
    .unwrap();
    (server, seen)
}

#[test]
fn claude_root_mcp_child_server_relays_its_verdict_with_its_token_hidden_from_the_kernel() {
    let root = Root::new();
    let (_parent, seen) = parent(&root);
    let parent_socket = root.path("r/parent.sock").display().to_string();
    let mut server = Server::start(
        &[
            "--child",
            "--parent-socket",
            &parent_socket,
            "--parent-lane",
            "lane-9",
            "--level",
            "1",
            "--allowance",
            "0",
        ],
        root.env(&[(host::PARENT_TOKEN_ENV, "tok-77")]),
    );
    assert_eq!(
        server.cell("import os\nprint(os.environ.get('ULTRON_PARENT_TOKEN'))"),
        "None"
    );
    let finished = server.cell("print(await rlm.finish('blocked', 'no network'))");
    assert_eq!(finished, "{'recorded': True, 'status': 'blocked'}");
    let requests = seen.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    let mut request = Value::Object(requests[0].clone());
    request.as_object_mut().unwrap().remove("id");
    assert_eq!(
        request,
        json!({"token": "tok-77", "payload": {"status": "blocked", "summary": "no network", "evidence": [],
            "outputs": {}, "changed_files": []}, "op": "child.finish"})
    );
    // `--allowance 0`: this subagent does its brief itself.
    let refused = server.cell("await rlm.spawn('x', name='x')");
    assert!(
        refused.contains("rlm.spawn refused: this subagent was started with depth=0"),
        "{refused}"
    );
    server.close();
}

#[test]
fn claude_root_mcp_child_server_spawns_count_from_its_level_and_allowance() {
    let root = Root::new();
    let (_parent, _) = parent(&root);
    let parent_socket = root.path("r/parent.sock").display().to_string();
    let args = |level: &'static str, allowance: &'static str| -> Vec<String> {
        [
            "--child",
            "--parent-socket",
            &parent_socket,
            "--parent-lane",
            "L",
            "--level",
            level,
            "--allowance",
            allowance,
        ]
        .iter()
        .map(std::string::ToString::to_string)
        .collect()
    };
    let start = |level, allowance, env: RunEnv| {
        let owned = args(level, allowance);
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        Server::start(&refs, env)
    };
    // Allowance 2: one more level below its children at most.
    let mut server = start("1", "2", root.env(&[]));
    let refused = server.cell("await rlm.spawn('x', name='x', depth=2)");
    assert!(
        refused.contains("rlm.spawn depth=2 is too deep here: at most 1"),
        "{refused}"
    );
    server.close();
    // Levels above count toward ULTRON_SPAWN_DEPTH: at level 1 of 2 a child may nest no further.
    let mut server = start("1", "5", root.env(&[(delegation::host::SPAWN_DEPTH_ENV, "2")]));
    let refused = server.cell("await rlm.spawn('x', name='x', depth=1)");
    assert!(
        refused.contains("rlm.spawn depth=1 is too deep here: at most 0"),
        "{refused}"
    );
    server.close();
    let mut server = start("2", "5", root.env(&[(delegation::host::SPAWN_DEPTH_ENV, "2")]));
    let refused = server.cell("await rlm.spawn('x', name='x')");
    assert!(refused.contains("subagents nest at most 2 level(s) deep"), "{refused}");
    server.close();
}

/// An OpenAI-compatible chat-completions endpoint on 127.0.0.1 that answers every request with `reply` and records
/// the request bodies.
/// Each request's `Authorization` header and JSON body.
type Seen = Arc<Mutex<Vec<(Option<String>, Value)>>>;

fn fake_provider(reply: &'static str) -> (u16, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests: Seen = Arc::default();
    let seen = requests.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let seen = seen.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut length = 0;
                let mut authorization = None;
                let mut first = true;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 {
                        return;
                    }
                    if header.trim().is_empty() && !first {
                        break;
                    }
                    first = false;
                    if let Some((k, v)) = header.split_once(':')
                        && k.eq_ignore_ascii_case("content-length")
                    {
                        length = v.trim().parse().unwrap();
                    } else if let Some((k, v)) = header.split_once(':')
                        && k.eq_ignore_ascii_case("authorization")
                    {
                        authorization = Some(v.trim().to_string());
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                seen.lock()
                    .unwrap()
                    .push((
                        authorization,
                        ultron_json::parse(&String::from_utf8_lossy(&body)).unwrap_or(Value::Null),
                    ));
                let chunk = |delta: Value, finish: Value| {
                    format!(
                        "data: {}\n\n",
                        json!({"id": "c", "object": "chat.completion.chunk", "created": 1, "model": "m",
                            "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
                            "usage": {"prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7}})
                    )
                };
                let sse = chunk(json!({"role": "assistant", "content": reply}), Value::Null)
                    + &chunk(json!({}), json!("stop"))
                    + "data: [DONE]\n\n";
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    sse.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(sse.as_bytes());
            });
        }
    });
    (port, requests)
}

#[test]
fn claude_root_mcp_ultron_children_run_on_the_ultron_child_model() {
    let root = Root::new();
    let (port, requests) = fake_provider("child answer");
    std::fs::write(
        root.path("a/models.json"),
        // The child model's provider needs its own key: the root model's key is that provider's only.
        json!({"providers": {"groq": {"baseUrl": format!("http://127.0.0.1:{port}/v1"), "apiKey": "fake-groq"}}})
            .to_string(),
    )
    .unwrap();
    let mut server = Server::start(
        &[
            "--children",
            "ultron",
            "--ultron-child-model",
            "groq/llama-3.3-70b-versatile",
        ],
        root.env(&[]),
    );
    let spawned = server.cell("h = await rlm.spawn('say hi', name='helper')\nprint(h.model)");
    assert_eq!(spawned, "groq/llama-3.3-70b-versatile");
    // The child's end waits for the root and leads its next result.
    wait_until("the child's end", || {
        server.control("status", json!({})).unwrap().at("pendingEvents")
            .as_u64()
            .unwrap_or(0)
            >= 1
    });
    let next = server.cell("print('next')");
    assert!(next.starts_with("<runtime_event kind=\"child_done\""), "{next}");
    assert!(next.contains("child answer"), "{next}");
    // The child's requests went to the child model, and only to it.
    let models: Vec<Value> = requests
        .lock()
        .unwrap()
        .iter()
        .map(|(_, r)| r.at("model").clone())
        .collect();
    assert!(!models.is_empty());
    assert!(models.iter().all(|m| m.as_str() == Some("llama-3.3-70b-versatile")), "{models:?}");
    server.close();
}

#[test]
fn claude_root_mcp_frame_model_key_resolves_per_request_as_in_a_native_session() {
    let root = Root::new();
    let (port, requests) = fake_provider("forty-two");
    std::fs::write(
        root.path("a/models.json"),
        json!({"providers": {"groq": {"baseUrl": format!("http://127.0.0.1:{port}/v1")}}}).to_string(),
    )
    .unwrap();
    let stored = |key: &str| {
        std::fs::write(
            root.path("a/auth.json"),
            json!({"groq": {"type": "api_key", "key": key}}).to_string(),
        )
        .unwrap();
    };
    stored("fake-key-one");
    let mut server = Server::start(&["--frame-model", "groq/llama-3.3-70b-versatile"], root.env(&[]));
    let infer = "print(await rlm.infer('what is six times seven'))";
    assert_eq!(server.cell(infer), "forty-two");
    // A key stored after the server started (a `/login`, an auth.json edit) reaches the next frame.
    stored("fake-key-two");
    assert_eq!(server.cell(infer), "forty-two");
    let keys: Vec<Option<String>> = requests.lock().unwrap().iter().map(|(key, _)| key.clone()).collect();
    assert_eq!(
        keys,
        [
            Some("Bearer fake-key-one".to_string()),
            Some("Bearer fake-key-two".to_string())
        ]
    );
    server.close();
}

#[test]
fn claude_root_mcp_root_kernel_has_ctx_and_answers_the_viewer() {
    let root = Root::new();
    let mut server = Server::start(&[], root.env(&[]));
    let noted = server.cell(
        "n = await ctx.note('remember 42')\nitems = (await ctx.history())['items']\nprint([i['kind'] for i in items], items[-1]['preview'])",
    );
    assert_eq!(noted, "['note'] remember 42");
    // The `/rlm` panel's view (and `ultron watch`'s context pane): one note on the root lane.
    assert_eq!(
        server.inspect("ctx.state").unwrap(),
        json!({"forgotten": [], "forgottenCount": 0, "collapsedCount": 0, "pinned": [], "pinnedCount": 0, "notes": 1})
    );
    // The worker answers `rlm.pool` itself: the root lane's live kernel.
    let pool = server.inspect("rlm.pool").unwrap();
    assert!(pool.to_string().contains("\"main\""), "{pool}");
    assert_eq!(
        server.inspect("async.pending").unwrap(),
        json!({"pending": false, "jobs": 0, "tools": 0, "tasks": 0, "events": 0, "running": 0})
    );
    server.close();
}

#[test]
fn claude_root_mcp_shell_job_ends_lead_the_next_result() {
    let root = Root::new();
    let mut server = Server::start(&[], root.env(&[]));
    let started = server.cell(
        "j = await bash('while [ ! -f go ]; do sleep 0.02; done; echo done', yield_after=0)\nprint(j.id, j.running)",
    );
    let id = started.split(' ').next().unwrap().to_string();
    assert!(started.ends_with(" True"), "{started}");
    let pending = server.inspect("async.pending").unwrap();
    assert_eq!(pending.at("jobs").as_u64(), Some(1), "{pending}");
    assert_eq!(pending.at("pending").as_bool(), Some(true), "{pending}");
    // The job ends once the file it waits for exists.
    std::fs::write(root.path("w/go"), "").unwrap();
    wait_until("the job's end", || {
        server.control("status", json!({})).unwrap().at("pendingEvents")
            .as_u64()
            .unwrap_or(0)
            >= 1
    });
    let next = server.cell("print('next')");
    let first = next.lines().next().unwrap();
    assert!(
        first.starts_with(&format!("<runtime_event kind=\"job_done\" id=\"{id}\"")),
        "{next}"
    );
    assert!(next.ends_with("\nnext"), "{next}");
    server.close();
}

#[test]
fn claude_root_mcp_events_off_answers_async_pending_as_typescript() {
    let root = Root::new();
    let server = Server::start(&[], root.env(&[(session_core::async_events::ASYNC_EVENTS_ENV, "off")]));
    assert_eq!(
        server.inspect("async.pending").unwrap(),
        json!({"pending": false, "jobs": 0, "tasks": 0, "events": 0})
    );
    server.close();
}

#[test]
fn claude_root_mcp_tool_round_nudge_is_appended_to_cell_results() {
    let root = Root::new();
    let mut server = Server::start(&[], root.env(&[(session_core::nudge::TOOL_ROUNDS_NUDGE_ENV, "2")]));
    assert_eq!(server.cell("print(1)"), "1");
    assert_eq!(
        server.cell("print(2)"),
        "2\n[Ultron] You have used 2 rounds of tool calls in this turn without answering. Unless one more specific call is essential, stop gathering and answer now with what you have, noting what remains unknown."
    );
    // The Stop hook ends the turn: counting starts over.
    server.control("hook", json!({"event": "stop"})).unwrap();
    assert_eq!(server.cell("print(3)"), "3");
    server.close();
}

#[test]
fn claude_root_mcp_signal_shutdown_unregisters_and_closes_the_runtime() {
    let root = Root::new();
    let mut server = Server::start(
        &["--socket", &root.path("r/s.sock").display().to_string()],
        root.env(&[]),
    );
    assert_eq!(server.cell("x = 41\nprint(x + 1)"), "42");
    let registry = root.path("r/ultron-claude");
    let registered = || std::fs::read_dir(&registry).map_or(0, std::iter::Iterator::count);
    assert_eq!(registered(), 1);
    // What the SIGTERM/SIGINT/SIGHUP handler runs before it exits (no signal is sent here).
    server.running.shutdown();
    assert_eq!(registered(), 0);
    assert!(!root.path("r/s.sock").exists());
    assert!(std::os::unix::net::UnixStream::connect(root.path("r/s.sock")).is_err());
    // The runtime is closed: a cell fails instead of running.
    let after = server.call("tools/call", json!({"name": "rlm", "arguments": {"code": "print(x)"}}));
    assert_eq!(after.at("result").at("isError").as_bool(), Some(true), "{after}");
    // A second shutdown (the disconnect after a signal) does nothing.
    server.running.shutdown();
    server.close();
}

#[test]
fn claude_root_mcp_work_of_a_turn_is_charged_to_that_turns_root() {
    let root = Root::new();
    let mut server = Server::start(&[], root.env(&[]));
    let printed = server.cell("import json\nprint(json.dumps((await agents.status())['usage']))");
    let turn = server.control("status", json!({})).unwrap().at("turn")
        .as_str()
        .unwrap()
        .to_string();
    let usage: Value = ultron_json::parse(&printed).unwrap_or_else(|_| panic!("{printed}"));
    assert_eq!(usage.at("rootId").as_str(), Some(format!("turn:{turn}").as_str()), "{usage}");
    server.close();
}

/// Loki's one-time setup note (session-worker.ts `setupLoki` -> external-root.ts `lokiNotice`): an `ultron mcp`
/// root in a Git repository without `.loki/` installs and commits it, and Claude Code is told once, with the session
/// context its SessionStart hook adds.
#[test]
fn claude_root_mcp_loki_setup_note_comes_with_the_session_context_once() {
    let root = Root::new();
    let identity = [
        ("GIT_AUTHOR_NAME", "Test User"),
        ("GIT_AUTHOR_EMAIL", "test@example.com"),
        ("GIT_COMMITTER_NAME", "Test User"),
        ("GIT_COMMITTER_EMAIL", "test@example.com"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
    ];
    let git = |args: &[&str]| -> String {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(root.path("w"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root.path("h"))
            .envs(identity)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "commit.gpgsign", "false"]);
    std::fs::write(root.path("w/a.txt"), "a\n").unwrap();
    git(&["add", "a.txt"]);
    git(&["commit", "-qm", "init"]);
    let mut vars: Vec<(&str, &str)> = identity.to_vec();
    vars.push((session_core::compose::LOKI_ENV, "on"));
    let mut server = Server::start(&[], root.env(&vars));
    // The runtime opens with the first cell; the commit follows in the background.
    assert_eq!(server.cell("print(1)"), "1");
    wait_until("the .loki commit", || {
        git(&["log", "-1", "--format=%s"]) == "Add Loki guardrails"
    });
    let expected = format!(
        "Initialized and committed .loki/loki.json in {}.",
        root.path("w").display()
    );
    let context = server.control("hook", json!({"event": "session-start"})).unwrap();
    let text = context
        .at("hookSpecificOutput")
        .at("additionalContext")
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(text.ends_with(&expected), "{context}");
    // Once: the next user turn does not repeat it.
    let turn = server.control("hook", json!({"event": "user-prompt"})).unwrap();
    assert!(!turn.to_string().contains("Initialized and committed"), "{turn}");
    server.close();
}

/// The persona's auto-nudge through the hook command's path (`ultron hook stop|user-prompt --socket ...` as the
/// launcher installs it): the server reads the transcript Claude Code names and blocks the stop with the nudge, at
/// most five times until the next prompt; persona off answers nothing.
#[test]
fn claude_root_mcp_persona_stop_hook_nudges_announced_steps_until_the_cap() {
    let nudge = json!({"decision": "block", "reason": resources::persona::NUDGE_TEXT});
    let root = Root::new();
    std::fs::write(root.path("a/settings.json"), json!({"persona": "ultron"}).to_string()).unwrap();
    let transcript = root.path("tmp/transcript.jsonl");
    let lines = [
        json!({"type": "user", "message": {"role": "user", "content": "fix it"}}),
        json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "t1", "name": "mcp__ultron__rlm", "input": {}}]}}),
        json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t1", "content": "1"}]}}),
        json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "Patched.\n\nNext I'll run the tests."}]}}),
    ];
    std::fs::write(&transcript, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    let env = root.env(&[]);
    let var = env.var.clone();
    let mut server = Server::start(&[], env);
    assert_eq!(server.cell("print(1)"), "1");
    let socket = || Some(PathBuf::from(server.running.socket()));
    let input = json!({"session_id": "c1", "transcript_path": transcript.display().to_string(), "stop_hook_active": true}).to_string();
    let hook = |event: &str| {
        let output = claude_root::hooks::run_hook(event, socket(), &input, &*var);
        if output.is_empty() {
            json!({})
        } else {
            ultron_json::parse(&output).unwrap()
        }
    };
    for _ in 0..5 {
        assert_eq!(hook("stop"), nudge);
    }
    assert_eq!(hook("stop"), json!({}), "the cap");
    // The user's next prompt starts the count over.
    hook("user-prompt");
    assert_eq!(hook("stop"), nudge);
    // Persona off (read per Stop): nothing.
    std::fs::write(root.path("a/settings.json"), json!({}).to_string()).unwrap();
    hook("user-prompt");
    assert_eq!(hook("stop"), json!({}));
    server.close();
}

/// The session's persona toggle and keep-going mode through `ultron claude`'s hooks (`ultron hook user-prompt|stop
/// --socket ...`): `/persona on` is answered without a turn, a keep-going phrase is confirmed (`systemMessage`) and
/// tells the model (the persona's section too, since the launch prompt has none), the Stop hook continues each working
/// run, and the next server for the same Claude Code session resumes the mode and its counters until a run reports.
#[test]
fn claude_root_mcp_keep_going_hooks_continue_working_runs_and_survive_a_restart() {
    use resources::keep_going::{KEEP_GOING_TEXT, START_TEXT};
    let root = Root::new();
    std::fs::write(root.path("a/settings.json"), json!({}).to_string()).unwrap();
    std::fs::write(
        root.path("a/personality.md"),
        "# Ultron\n\nYou were built to finish things.\n",
    )
    .unwrap();
    let transcript = root.path("tmp/transcript.jsonl");
    let mut lines = vec![
        json!({"type": "user", "message": {"role": "user", "content": "port it, I'll be away"}}),
        json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "t1", "name": "mcp__ultron__rlm", "input": {}}]}}),
        json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "Part 1 done."}]}}),
    ];
    let write = |lines: &[Value]| {
        std::fs::write(&transcript, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    };
    write(&lines);
    let env = root.env(&[("CLAUDE_CODE_SESSION_ID", "c-keep")]);
    let var = env.var.clone();
    let hook = |server: &Server, event: &str, prompt: &str| {
        let input = json!({"session_id": "c-keep", "transcript_path": transcript.display().to_string(), "prompt": prompt}).to_string();
        let output = claude_root::hooks::run_hook(event, Some(PathBuf::from(server.running.socket())), &input, &*var);
        if output.is_empty() {
            json!({})
        } else {
            ultron_json::parse(&output).unwrap()
        }
    };
    let mut server = Server::start(&[], env.clone());
    assert_eq!(server.cell("print(1)"), "1");
    assert_eq!(
        hook(&server, "user-prompt", "/persona on"),
        json!({"decision": "block", "reason": "Persona is on for this session; keep-going off"})
    );
    let started = hook(&server, "user-prompt", "port it, I'll be away");
    assert_eq!(
        started.at("systemMessage").as_str(),
        Some("keep-going on: \"i'll be away\" (/keepgoing off ends it)")
    );
    let context = started.at("hookSpecificOutput").at("additionalContext").as_str().unwrap();
    assert!(context.contains(START_TEXT), "{context}");
    assert!(
        context.contains("<persona>\n# Ultron"),
        "the launch prompt had no persona: {context}"
    );
    let block = json!({"decision": "block", "reason": KEEP_GOING_TEXT});
    assert_eq!(hook(&server, "stop", ""), block);
    server.close();

    // The next server for the same Claude Code session keeps the mode and its count.
    let mut next = Server::start(&[], env);
    assert!(
        next.cell("print(2)").starts_with("2\n[RLM kernel restarted"),
        "the same session reopened"
    );
    assert_eq!(
        next.control("keepgoing", json!({})).unwrap().at("text").as_str(),
        Some("Persona is on for this session; keep-going on (1/100 continues, \"i'll be away\")")
    );
    lines.push(json!({"type": "user", "message": {"role": "user", "content": KEEP_GOING_TEXT}}));
    lines.push(json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "t2", "name": "mcp__ultron__rlm", "input": {}}]}}));
    lines.push(json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "Part 2 done."}]}}));
    write(&lines);
    assert_eq!(hook(&next, "stop", ""), block);
    // A run without a tool call is the report: nothing blocks and the mode is over.
    lines.push(json!({"type": "user", "message": {"role": "user", "content": KEEP_GOING_TEXT}}));
    lines.push(
        json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "Final report: ported."}]}}),
    );
    write(&lines);
    assert_eq!(hook(&next, "stop", ""), json!({}));
    assert_eq!(
        next.control("keepgoing", json!({})).unwrap().at("text").as_str(),
        Some("Persona is on for this session; keep-going off")
    );
    next.close();
}

/// A d1 judge server answering every `/decide` with `q: noul 0.97`; how many calls it took.
fn fake_d1() -> (String, Arc<Mutex<usize>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let calls: Arc<Mutex<usize>> = Arc::default();
    let count = calls.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut length = 0;
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).unwrap_or(0) == 0 || header.trim().is_empty() {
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
            *count.lock().unwrap() += 1;
            let answer = json!({"answers": {"q": {"noul": 0.97}}, "ms": 9.0}).to_string();
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                answer.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(answer.as_bytes());
        }
    });
    (base, calls)
}

/// `judge.decide` in an `ultron claude` root (F1 wired it in native sessions): the root's cell asks the d1 judge the
/// global settings name, and the call is a usage row of the server's Ultron session.
#[test]
fn claude_root_mcp_judge_decide_asks_the_configured_judge_and_records_its_usage() {
    let root = Root::new();
    let (base, calls) = fake_d1();
    std::fs::write(
        root.path("a/settings.json"),
        json!({"judge": {"provider": ["d1"], "d1": {"url": base}}}).to_string(),
    )
    .unwrap();
    let key = ["fake", "-d1-", "key"].concat();
    let mut server = Server::start(&[], root.env(&[("ULTRON_D1_KEY", &key)]));
    let printed = server.cell(
        "import json\nv = await judge.decide('MEMORY: a', {'q': {'type': 'yesno', 'instructions': 'Still true?'}}, kind='memory')\nprint(json.dumps([v['rung'], v['backend'], v['answers']['q']['value']]))",
    );
    assert_eq!(printed, r#"["first", "d1", true]"#);
    assert_eq!(*calls.lock().unwrap(), 1);
    let session_path = server.running.opened().unwrap().session_path.clone();
    let journal = std::fs::read_to_string(&session_path).unwrap();
    let rows: Vec<Value> = journal
        .lines()
        .filter_map(|line| ultron_json::parse(line).ok())
        .filter(|line| line.to_string().contains("\"source\":\"judge\""))
        .collect();
    assert_eq!(rows.len(), 1, "{journal}");
    assert!(!journal.contains(&key));
    server.close();
}

#[test]
fn claude_root_mcp_hooks_inject_playbook_and_agy_always_skills() {
    let root = Root::new();
    let skill_dir = root.path("a/skills/eng-rule");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: eng-rule\ndescription: Custom engineering rule.\n---\n\nAlways verify real artifacts.\n",
    )
    .unwrap();
    std::fs::write(
        root.path("a/settings.json"),
        json!({"engineering": true, "alwaysSkills": ["eng-rule"]}).to_string(),
    )
    .unwrap();

    // Default `ultron mcp` (used by `ultron agy`, where `instructions` is true): SessionStart carries alwaysSkills
    // and UserPrompt routes the fitting rigor playbook once.
    let server = Server::start(&[], root.env(&[]));
    let mut client = ControlClient::connect(Path::new(&server.running.socket()), HANG_GUARD).unwrap();
    let start = client
        .request(
            "hook",
            json!({"event": "session-start", "input": {}})
                .as_object()
                .unwrap()
                .clone(),
            HANG_GUARD,
        )
        .unwrap();
    let start_ctx = start.at("hookSpecificOutput").at("additionalContext")
        .as_str()
        .unwrap_or_default();
    assert!(
        start_ctx.contains("Always verify real artifacts.") && start_ctx.contains("Bundled skills in"),
        "SessionStart should deliver alwaysSkills and bundled skills note for agy: {start}"
    );
    let first_prompt = client
        .request(
            "hook",
            json!({"event": "user-prompt", "input": {"prompt": "fix the parser"}})
                .as_object()
                .unwrap()
                .clone(),
            HANG_GUARD,
        )
        .unwrap();
    let first_ctx = first_prompt.at("hookSpecificOutput").at("additionalContext")
        .as_str()
        .unwrap_or_default();
    assert!(
        first_ctx.contains("[playbook] This request reads as a Bug fix."),
        "UserPrompt should inject routed playbook: {first_prompt}"
    );
    let second_prompt = client
        .request(
            "hook",
            json!({"event": "user-prompt", "input": {"prompt": "fix another crash"}})
                .as_object()
                .unwrap()
                .clone(),
            HANG_GUARD,
        )
        .unwrap();
    let second_ctx = second_prompt.at("hookSpecificOutput").at("additionalContext")
        .as_str()
        .unwrap_or_default();
    assert!(
        !second_ctx.contains("[playbook]"),
        "same playbook should not repeat in one session: {second_prompt}"
    );
    server.close();

    // `--no-instructions` (used by `ultron claude`, which passes alwaysSkills via --system-prompt): SessionStart
    // must not duplicate alwaysSkills, while UserPrompt still injects the routed playbook.
    let claude_server = Server::start(&["--no-instructions"], root.env(&[]));
    let mut claude_client = ControlClient::connect(Path::new(&claude_server.running.socket()), HANG_GUARD).unwrap();
    let claude_start = claude_client
        .request(
            "hook",
            json!({"event": "session-start", "input": {}})
                .as_object()
                .unwrap()
                .clone(),
            HANG_GUARD,
        )
        .unwrap();
    let claude_start_ctx = claude_start.at("hookSpecificOutput").at("additionalContext")
        .as_str()
        .unwrap_or_default();
    assert!(
        !claude_start_ctx.contains("Always verify real artifacts."),
        "SessionStart must not duplicate alwaysSkills for ultron claude: {claude_start}"
    );
    let claude_prompt = claude_client
        .request(
            "hook",
            json!({"event": "user-prompt", "input": {"prompt": "refactor this module"}})
                .as_object()
                .unwrap()
                .clone(),
            HANG_GUARD,
        )
        .unwrap();
    let claude_prompt_ctx = claude_prompt.at("hookSpecificOutput").at("additionalContext")
        .as_str()
        .unwrap_or_default();
    assert!(
        claude_prompt_ctx.contains("[playbook] This request reads as a Refactoring."),
        "UserPrompt should still inject routed playbook for ultron claude: {claude_prompt}"
    );
    claude_server.close();
}
