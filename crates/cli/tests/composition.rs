//! The composition root end to end: `ultron -p` (and the library's prompted run) over the real host stack
//! (KernelApis -> inference -> delegation and extensions -> sandboxed host with Loki's file hooks) and the real
//! Python kernel, against a scripted provider. Every run uses a private HOME, ULTRON_CODING_AGENT_DIR and
//! ULTRON_SERVER_DIR under the system temp dir (asserted), never the user's.

use crate::json_ext::JsonExt;
use crate::common;

use common::{
    Naming, Sandbox, anthropic_text, anthropic_tool, assert_private_home, mock_server, routed_server,
    routed_server_held, session_files, tool_result_text,
};
use kernel::Signal;
use kernel_apis::MemoryBackend;
use ultron_json::{JsonMap as Map, JsonValue as Value};
use std::path::Path;
use std::process::Output;
use std::sync::{Arc, Mutex};

const MODEL: &str = "anthropic/claude-sonnet-4-5";

fn sandbox(port: u16) -> Sandbox {
    let sandbox = Sandbox::new(port);
    assert_private_home(&sandbox.root);
    std::fs::write(
        sandbox.agent_dir.join("settings.json"),
        r#"{"sessionNaming":{"enabled":false}}"#,
    )
    .unwrap();
    sandbox
}

/// [`sandbox`] whose cells run in the command sandbox (`sandbox.mode`, off by default).
fn sandboxed(port: u16) -> Sandbox {
    let sandbox = sandbox(port);
    std::fs::write(
        sandbox.agent_dir.join("settings.json"),
        r#"{"sessionNaming":{"enabled":false},"sandbox":{"mode":"auto"}}"#,
    )
    .unwrap();
    sandbox
}

fn run(sandbox: &Sandbox, args: &[&str]) -> Output {
    sandbox.ultron().args(args).output().unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The tool list of every model request: exactly the `rlm` tool.
fn assert_only_rlm(requests: &[Value]) {
    assert!(!requests.is_empty());
    for request in requests {
        let names: Vec<&str> = request.at("body").at("tools")
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t.at("name").as_str().unwrap())
            .collect();
        assert_eq!(names, ["rlm"], "the model's tool list");
        assert!(session_core::compose::only_rlm(
            request.at("body").at("tools").as_array().unwrap()
        ));
    }
}

/// Whether the sandbox isolates shell commands here (bubblewrap, unshare or Docker works).
fn isolation_available(sandbox: &Sandbox) -> bool {
    let output = run(sandbox, &["sandbox", "doctor"]);
    let report: Value = ultron_json::from_json_str(&stdout(&output)).unwrap();
    !report.at("mechanism").is_null()
}

#[test]
fn cli_composition_sandboxed_cell_cannot_write_home() {
    let write_home = "import os\ntry:\n    await write(os.path.expanduser('~/escape.txt'), 'x')\nexcept Exception as e:\n    print('write refused:', e)\nprint('exists:', os.path.exists(os.path.expanduser('~/escape.txt')))";
    let shell_home = "r = await bash('echo x > ~/escape-shell.txt; echo rc=$?')\nprint(r)";
    let write_project = "await write('inside.txt', 'ok')\nprint(open('inside.txt').read())";
    // The kernel itself runs inside the sandbox: Python's own open() cannot write the home either.
    let open_home = "import os\ntry:\n    open(os.path.expanduser('~/direct.txt'), 'w').write('x')\n    print('opened')\nexcept OSError as e:\n    print('open refused', e.errno)";
    let (port, seen) = mock_server(
        vec![
            anthropic_tool("toolu_a", write_home),
            anthropic_tool("toolu_b", shell_home),
            anthropic_tool("toolu_c", write_project),
            anthropic_tool("toolu_d", open_home),
            anthropic_text("done"),
        ],
        Naming::Fail,
    );
    let sandbox = sandboxed(port);
    let output = run(&sandbox, &["-p", "--model", MODEL, "try to escape"]);
    assert_eq!(stdout(&output), "done\n", "{}", stderr(&output));
    let requests = seen.lock().unwrap().requests.clone();
    assert_only_rlm(&requests);
    let write = tool_result_text(requests[1].at("body").as_value(), "toolu_a").unwrap();
    assert!(write.contains("write refused:"), "{write}");
    assert!(write.contains("outside the sandbox's writable paths"), "{write}");
    assert!(write.contains("exists: False"), "{write}");
    assert!(!sandbox.root.join("escape.txt").exists());
    if isolation_available(&sandbox) {
        let shell = tool_result_text(requests[2].at("body").as_value(), "toolu_b").unwrap();
        assert!(!shell.contains("rc=0"), "the shell wrote into HOME: {shell}");
        assert!(!sandbox.root.join("escape-shell.txt").exists());
        let opened = tool_result_text(requests[4].at("body").as_value(), "toolu_d").unwrap();
        assert!(
            opened.starts_with("open refused"),
            "the kernel wrote into HOME: {opened}"
        );
        assert!(!sandbox.root.join("direct.txt").exists());
    }
    // The project stays writable.
    let inside = tool_result_text(requests[3].at("body").as_value(), "toolu_c").unwrap();
    assert!(inside.contains("ok"), "{inside}");
    assert_eq!(std::fs::read_to_string(sandbox.cwd.join("inside.txt")).unwrap(), "ok");
}

#[test]
fn cli_composition_kernel_sigkill_recovers_state_and_reports_restored_names() {
    let (port, seen) = mock_server(
        vec![
            anthropic_tool("toolu_1", "answer = 41\nnotes = ['kept']\nanswer"),
            anthropic_tool("toolu_2", "import os, signal\nos.kill(os.getpid(), signal.SIGKILL)"),
            anthropic_tool("toolu_3", "answer + 1, notes, (await rlm.recovery())['restored']"),
            anthropic_text("recovered"),
        ],
        Naming::Fail,
    );
    let sandbox = sandbox(port);
    let output = run(&sandbox, &["-p", "--model", MODEL, "crash the kernel"]);
    assert_eq!(stdout(&output), "recovered\n", "{}", stderr(&output));
    let requests = seen.lock().unwrap().requests.clone();
    assert_only_rlm(&requests);
    let killed = tool_result_text(requests[2].at("body").as_value(), "toolu_2").unwrap();
    assert!(!killed.contains("Restored"), "{killed}");
    let after = tool_result_text(requests[3].at("body").as_value(), "toolu_3").unwrap();
    assert!(after.contains("[RLM kernel restarted after:"), "{after}");
    assert!(after.contains("[Restored: _, answer, notes, state]"), "{after}");
    // rlm.recovery() (the lanes' API) reports the same restart to the cell.
    assert!(
        after.contains("(42, ['kept'], ['_', 'answer', 'notes', 'state'])"),
        "{after}"
    );
    // The checkpoint lives under the profile's per-session snapshot directory, signed with the profile key.
    let snapshots = sandbox.agent_dir.join("rlm-snapshots");
    let session = std::fs::read_dir(&snapshots).unwrap().next().unwrap().unwrap().path();
    assert!(session.join("main.snapshot").exists());
    assert!(sandbox.agent_dir.join("rlm-snapshot.key").exists());
}

#[test]
fn cli_composition_cell_calls_a_code_skill() {
    let propose = "r = await skills.propose_code('double', 'def double(x):\\n    return 2 * x\\n', 'from code_skills import double\\ndef test_double():\\n    assert double.double(2) == 4\\n', {'worked': 'doubling'})\nprint(r['status'], r['test']['passed'])";
    let call = "from code_skills import double\ndouble.double(21)";
    let (port, seen) = mock_server(
        vec![
            anthropic_tool("toolu_p", propose),
            anthropic_tool("toolu_q", call),
            anthropic_tool("toolu_l", "[s['name'] for s in await skills.code_list()]"),
            anthropic_text("done"),
        ],
        Naming::Fail,
    );
    let sandbox = sandbox(port);
    let output = run(&sandbox, &["-p", "--model", MODEL, "learn a skill"]);
    assert_eq!(stdout(&output), "done\n", "{}", stderr(&output));
    let requests = seen.lock().unwrap().requests.clone();
    assert_only_rlm(&requests);
    let proposed = tool_result_text(requests[1].at("body").as_value(), "toolu_p").unwrap();
    assert_eq!(proposed, "active True");
    assert_eq!(tool_result_text(requests[2].at("body").as_value(), "toolu_q").unwrap(), "42");
    assert_eq!(tool_result_text(requests[3].at("body").as_value(), "toolu_l").unwrap(), "['double']");
    // Code skills live in the profile (ULTRON_CODE_SKILLS_DIR defaults to <agent>/skills).
    assert!(sandbox.agent_dir.join("skills").join("double").exists());
}

/// Pi extensions are not supported by ultron-rs: one in the profile's extensions directory gives the kernel no `ext`
/// (runtime.py's ext_api.py leaves it out without `ULTRON_EXT_FUNCTIONS`), an `ext.call` host request is refused
/// with that reason, the system prompt lists no extension functions, and the tool list stays [rlm].
#[test]
fn cli_composition_cell_has_no_extension_functions_and_only_the_rlm_tool() {
    let (port, seen) = mock_server(
        vec![
            anthropic_tool(
                "toolu_e",
                "print('ext' in globals())\ntry:\n    await rlm.host_request('ext.call', {'extension': 'hello', 'function': 'greet', 'arguments': {}})\nexcept Exception as e:\n    print('REFUSED', e)",
            ),
            anthropic_text("checked"),
        ],
        Naming::Fail,
    );
    let sandbox = sandbox(port);
    let installed = sandbox.agent_dir.join("extensions").join("hello");
    std::fs::create_dir_all(&installed).unwrap();
    std::fs::write(
        installed.join("extension.json"),
        r#"{"name": "hello", "command": "/bin/false", "capabilities": {"functions": [{"name": "greet"}]}}"#,
    )
    .unwrap();
    let output = run(&sandbox, &["-p", "--model", MODEL, "-e", "./elsewhere", "greet"]);
    assert_eq!(stdout(&output), "checked\n", "{}", stderr(&output));
    assert!(
        stderr(&output)
            .contains("Warning: Pi extensions are not supported by ultron-rs; ignoring --extension ./elsewhere\n"),
        "{}",
        stderr(&output)
    );
    let requests = seen.lock().unwrap().requests.clone();
    assert_only_rlm(&requests);
    let system = requests[0].at("body").at("system").to_string();
    assert!(!system.contains("ext.hello"), "{system}");
    assert!(!system.contains("## Extension tools"), "{system}");
    let checked = tool_result_text(requests[1].at("body").as_value(), "toolu_e").unwrap();
    assert!(checked.starts_with("False\nREFUSED "), "{checked}");
    assert!(
        checked.contains("Pi extensions are not supported by ultron-rs"),
        "{checked}"
    );
}

#[test]
fn cli_composition_delegation_child_done_continues_the_run() {
    // Host collect mode: the cell that spawns never waits; the parent ends its turn, the host waits for the child,
    // and the child's end continues the run as a child_done runtime event; collecting then returns its result.
    let (port, seen) = routed_server_held(
        vec![
            anthropic_tool(
                "toolu_s",
                "h = await rlm.spawn('say hi', name='greeter')\ntry:\n    await rlm.collect([h])\nexcept RuntimeError as e:\n    print('not waiting:', 'The host waits for them, not this cell' in str(e))\nprint('spawned')",
            ),
            anthropic_text("waiting for the child"),
            anthropic_tool(
                "toolu_c",
                "r = await rlm.collect([h])\nprint(r[0]['result']['status'], r[0]['result'].get('value'))",
            ),
            anthropic_text("parent done"),
        ],
        "say hi",
        vec![anthropic_text("hi from the child")],
        // The child answers only once the spawning cell is over (its result is the parent's second request): a
        // child that finished before the cell's `collect` would make that collect return instead of refusing.
        2,
    );
    let sandbox = sandbox(port);
    let output = run(&sandbox, &["-p", "--model", MODEL, "delegate"]);
    assert_eq!(stdout(&output), "parent done\n", "{}", stderr(&output));
    let requests = seen.lock().unwrap().clone();
    assert_only_rlm(&requests);
    let parent: Vec<&Value> = requests.iter().filter(|r| r.at("child") == false).collect();
    let child: Vec<&Value> = requests.iter().filter(|r| r.at("child") == true).collect();
    assert_eq!((parent.len(), child.len()), (4, 1));
    // The cell's collect does not wait for the running child (host collect mode).
    assert_eq!(
        tool_result_text(parent[1].at("body").as_value(), "toolu_s").unwrap(),
        "not waiting: True\nspawned"
    );
    // The third parent request carries the event that continued the run.
    let event = parent[2].at("body").at("messages")
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .to_string();
    assert!(event.contains("<runtime_event kind=\\\"child_done\\\""), "{event}");
    assert!(
        event.contains("status=\\\"succeeded\\\" summary=\\\"rlm-child@1: [unverified] hi from the child\\\""),
        "{event}"
    );
    assert_eq!(
        tool_result_text(parent[3].at("body").as_value(), "toolu_c").unwrap(),
        "succeeded hi from the child"
    );
}

#[test]
fn cli_composition_a_child_cancelled_at_the_root_wall_deadline_continues_the_run() {
    // The frame starts the root's 2 s wall budget; the child never answers and is cancelled after 3 s, past that
    // budget. Its end reaches the idle parent as any other does: it continues the run.
    let (port, seen) = routed_server_held(
        vec![
            anthropic_tool(
                "toolu_s",
                "await rlm.infer('one word')\nh = await rlm.spawn('say hi', name='greeter', timeout_ms=3000)",
            ),
            anthropic_text("frame"),
            anthropic_text("waiting for the child"),
            anthropic_text("parent saw the end"),
        ],
        "say hi",
        vec![anthropic_text("never sent")],
        usize::MAX,
    );
    let sandbox = sandbox(port);
    let output = sandbox
        .ultron()
        .env(delegation::usage::MAX_WALL_MS_ENV, "2000")
        .args(["-p", "--model", MODEL, "delegate"])
        .output()
        .unwrap();
    assert_eq!(stdout(&output), "parent saw the end\n", "{}", stderr(&output));
    let requests = seen.lock().unwrap().clone();
    let last = requests.iter().rfind(|r| r.at("child") == false).unwrap();
    let event = last.at("body").at("messages").as_array().unwrap().last().unwrap().to_string();
    assert!(
        event.contains("<runtime_event kind=\\\"child_done\\\"") && event.contains("status=\\\"cancelled\\\""),
        "{event}"
    );
}

#[test]
fn cli_composition_session_files_stay_private() {
    // Every file a composed session writes is under the private profile or the project.
    let (port, _seen) = mock_server(
        vec![anthropic_tool("toolu_x", "x = 1"), anthropic_text("ok")],
        Naming::Fail,
    );
    let sandbox = sandbox(port);
    let output = run(&sandbox, &["-p", "--model", MODEL, "hello"]);
    assert_eq!(stdout(&output), "ok\n", "{}", stderr(&output));
    let files = session_files(&sandbox.sessions_dir());
    assert_eq!(files.len(), 1);
    let session = files[0]
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .rsplit('_')
        .next()
        .unwrap()
        .to_string();
    for dir in ["rlm-snapshots", "rlm-output", "rlm-tmp"] {
        assert!(sandbox.agent_dir.join(dir).join(&session).is_dir(), "{dir}");
    }
}

/// A Hindsight-shaped memory bank in memory: retained items are recalled by substring.
#[derive(Default)]
struct FakeBank {
    calls: Mutex<Vec<Value>>,
    items: Mutex<Vec<Value>>,
}

impl MemoryBackend for FakeBank {
    fn namespace(&self) -> String {
        "fake://bank".into()
    }
    fn scope_tags(&self) -> Map {
        json!({"session": ["ultron:session:s1"], "project": ["ultron:project:p1"]})
            .as_object()
            .unwrap()
            .clone()
    }
    fn recall(&self, request: &Value, _: &Signal) -> Result<Value, String> {
        self.calls.lock().unwrap().push(json!(["recall", request]));
        let query = request.at("query").as_str().unwrap_or_default().to_lowercase();
        let results: Vec<Value> = self
            .items
            .lock()
            .unwrap()
            .iter()
            .filter(|item| {
                item.at("content")
                    .as_str()
                    .unwrap_or_default()
                    .to_lowercase()
                    .contains(&query)
            })
            .map(|item| {
                json!({"id": item.at("document_id"), "text": item.at("content"), "tags": item.at("tags"),
                    "document_id": item.at("document_id"), "type": "world", "metadata": item.at("metadata")})
            })
            .collect();
        Ok(json!({"results": results}))
    }
    fn retain(&self, request: &Value, _: &Signal) -> Result<Value, String> {
        self.calls.lock().unwrap().push(json!(["retain", request]));
        self.items.lock().unwrap().push(request.at("items").idx(0).clone());
        Ok(json!({"success": true, "async": false}))
    }
    fn get(&self, id: &str, _: &Signal) -> Result<Value, String> {
        let items = self.items.lock().unwrap();
        let item = items.iter().find(|item| item.at("document_id") == id);
        Ok(
            json!({"id": id, "original_text": item.map(|i| i.at("content").clone()), "tags": item.map(|i| i.at("tags").clone())}),
        )
    }
    fn delete(&self, id: &str, _: &Signal) -> Result<Value, String> {
        Ok(json!({"success": true, "document_id": id}))
    }
    fn operation(&self, id: &str, _: &Signal) -> Result<Value, String> {
        Ok(json!({"operation_id": id, "status": "completed"}))
    }
}

#[test]
fn cli_composition_cell_calls_the_memory_api_on_the_injected_backend() {
    let (port, seen) = mock_server(
        vec![
            anthropic_tool(
                "toolu_m",
                "m = await memory.propose('The build uses cargo workspaces', [{'ref': 'Cargo.toml'}])\nprint(m['state'], m['scope'], m['evidence'])\nprint([(x['state'], x['memoryId'] == m['memoryId']) for x in await memory.list()])",
            ),
            anthropic_text("remembered"),
        ],
        Naming::Fail,
    );
    let sandbox = sandbox(port);
    let bank = Arc::new(FakeBank::default());
    let vars: Vec<(String, String)> = vec![
        ("ULTRON_HINDSIGHT_URL".into(), "off".into()),
        ("ULTRON_LSP".into(), "off".into()),
        ("ULTRON_MEMORANTADO_URL".into(), "off".into()),
        ("HOME".into(), sandbox.root.display().to_string()),
        (
            config::paths::ENV_AGENT_DIR.into(),
            sandbox.agent_dir.display().to_string(),
        ),
        (
            config::paths::ENV_SERVER_DIR.into(),
            sandbox.root.join("server").display().to_string(),
        ),
        ("ANTHROPIC_API_KEY".into(), "test-key".into()),
    ];
    let env = cli::Env {
        cwd: sandbox.cwd.clone(),
        home: sandbox.root.clone(),
        var: Arc::new(move |key| vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())),
        package: config::paths::normalize(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../repo/packages/coding-agent")),
    };
    // The session actor (what the session worker runs) with the backend injected, in this process.
    let root = sandbox.sessions_dir();
    let repo = session_journal::SessionRepo::new(&root, session_journal::SystemClock::shared());
    let created = repo.create(&sandbox.cwd.display().to_string(), None, None).unwrap();
    let open = session_core::core::OpenOptions {
        env,
        flags: session_core::ModelFlags {
            model: Some(MODEL.into()),
            ..Default::default()
        },
        session_root: root,
        metadata: created.metadata().clone(),
        mode: "print".into(),
        services: session_core::compose::Services {
            memory: Some(bank.clone()),
            ..Default::default()
        },
        auto_name: true,
    };
    drop(created);
    let (core, actor, _) = session_core::core::spawn(open, Box::new(|_| {})).unwrap();
    let ran = session_core::core::call(
        &core,
        session_core::core::Op::PromptAndWait {
            message: "remember".into(),
            images: Vec::new(),
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(ran.at("error"), Value::Null);
    let last = session_core::core::call(&core, session_core::core::Op::LastAssistantText).unwrap();
    let (done, closed) = std::sync::mpsc::channel();
    core.send(session_core::core::Input::Close(done)).unwrap();
    closed.recv().unwrap();
    actor.join().unwrap();
    let prompted_text = last.unwrap();
    assert_eq!(prompted_text.as_str(), Some("remembered"));
    let requests = seen.lock().unwrap().requests.clone();
    assert_only_rlm(&requests);
    let result = tool_result_text(requests[1].at("body").as_value(), "toolu_m").unwrap();
    assert_eq!(result, "stored session [{'ref': 'Cargo.toml'}]\n[('stored', True)]");
    let calls = bank.calls.lock().unwrap().clone();
    let retained = calls
        .iter()
        .find(|c| c.idx(0) == "retain")
        .expect("the backend retained the memory");
    assert_eq!(retained.idx(1).at("items").idx(0).at("content"), "The build uses cargo workspaces");
}

/// A bank that recalls the same project fact for every query and keeps every call.
#[derive(Default)]
struct RecallBank {
    calls: Mutex<Vec<Value>>,
}

impl MemoryBackend for RecallBank {
    fn namespace(&self) -> String {
        "fake://recall".into()
    }
    fn scope_tags(&self) -> Map {
        json!({"session": ["ultron:session:s1"], "project": ["ultron:project:p1"], "global": ["ultron:global:home"]})
            .as_object()
            .unwrap()
            .clone()
    }
    fn recall(&self, request: &Value, _: &Signal) -> Result<Value, String> {
        self.calls.lock().unwrap().push(json!(["recall", request]));
        Ok(
            json!({"results": [{"id": "f1", "text": "Tests here run under nice -n 19.", "type": "observation",
            "tags": ["ultron:project:p1"]}]}),
        )
    }
    fn retain(&self, request: &Value, _: &Signal) -> Result<Value, String> {
        self.calls.lock().unwrap().push(json!(["retain", request]));
        Ok(json!({"success": true, "async": true}))
    }
    fn get(&self, id: &str, _: &Signal) -> Result<Value, String> {
        Ok(json!({"id": id}))
    }
    fn delete(&self, id: &str, _: &Signal) -> Result<Value, String> {
        Ok(json!({"success": true, "document_id": id}))
    }
    fn operation(&self, id: &str, _: &Signal) -> Result<Value, String> {
        Ok(json!({"operation_id": id, "status": "completed"}))
    }
    fn mental_model(&self, id: &str, _: &Signal) -> Result<Value, String> {
        self.calls.lock().unwrap().push(json!(["mental_model", id]));
        Ok(
            json!({"id": id, "content": "## Commands\n- cargo nextest run", "last_refreshed_at": "2026-10-27T08:00:00Z"}),
        )
    }
}

/// Automatic recall (session_core::auto_memory): a user message's run opens with the memories recalled for it, as
/// a custom message the request carries before the prompt, the first with the project's brief; a memory or brief
/// already in the context is not shown again, and a short message recalls nothing. Closing sends the session's
/// messages, which no compaction summarized, to one side request, and keeps the facts it answers with as the tail.
#[test]
fn cli_composition_auto_memory_recalls_before_a_user_message() {
    let facts = r#"{"facts": [{"text": "The user asks how to run this project's tests and lints.",
        "quote": "how do I run the tests here"}], "used": []}"#;
    let (port, seen) = mock_server(
        vec![
            anthropic_text("one"),
            anthropic_text("two"),
            anthropic_text("three"),
            anthropic_text(facts),
        ],
        Naming::Fail,
    );
    let sandbox = sandbox(port);
    std::fs::write(
        sandbox.agent_dir.join("settings.json"),
        r#"{"sessionNaming":{"enabled":false},"memory":{"autoRecall":true,"autoRetain":true}}"#,
    )
    .unwrap();
    let bank = Arc::new(RecallBank::default());
    let vars: Vec<(String, String)> = vec![
        ("ULTRON_HINDSIGHT_URL".into(), "off".into()),
        ("ULTRON_LSP".into(), "off".into()),
        ("ULTRON_MEMORANTADO_URL".into(), "off".into()),
        ("HOME".into(), sandbox.root.display().to_string()),
        (
            config::paths::ENV_AGENT_DIR.into(),
            sandbox.agent_dir.display().to_string(),
        ),
        (
            config::paths::ENV_SERVER_DIR.into(),
            sandbox.root.join("server").display().to_string(),
        ),
        ("ANTHROPIC_API_KEY".into(), "test-key".into()),
    ];
    let env = cli::Env {
        cwd: sandbox.cwd.clone(),
        home: sandbox.root.clone(),
        var: Arc::new(move |key| vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())),
        package: config::paths::normalize(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../repo/packages/coding-agent")),
    };
    let root = sandbox.sessions_dir();
    let repo = session_journal::SessionRepo::new(&root, session_journal::SystemClock::shared());
    let created = repo.create(&sandbox.cwd.display().to_string(), None, None).unwrap();
    let open = session_core::core::OpenOptions {
        env,
        flags: session_core::ModelFlags {
            model: Some(MODEL.into()),
            ..Default::default()
        },
        session_root: root,
        metadata: created.metadata().clone(),
        mode: "print".into(),
        services: session_core::compose::Services {
            memory: Some(bank.clone()),
            ..Default::default()
        },
        auto_name: false,
    };
    let session_id = created.metadata().id.clone();
    drop(created);
    let (core, actor, _) = session_core::core::spawn(open, Box::new(|_| {})).unwrap();
    for message in ["how do I run the tests here", "and how do I run the lints", "ok thanks"] {
        let ran = session_core::core::call(
            &core,
            session_core::core::Op::PromptAndWait {
                message: message.into(),
                images: Vec::new(),
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(ran.at("error"), Value::Null);
    }
    let (done, closed) = std::sync::mpsc::channel();
    core.send(session_core::core::Input::Close(done)).unwrap();
    closed.recv().unwrap();
    actor.join().unwrap();
    let recalls: Vec<Value> = bank
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|call| call.idx(0) == "recall")
        .map(|call| call.idx(1).at("query").clone())
        .collect();
    assert_eq!(
        recalls,
        [
            json!("how do I run the tests here"),
            json!("and how do I run the lints")
        ],
        "a two-word message recalls nothing"
    );
    let retains: Vec<Value> = bank
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|call| call.idx(0) == "retain")
        .map(|call| call.idx(1).at("items").idx(0).clone())
        .collect();
    assert_eq!(retains.len(), 1, "{retains:?}");
    assert_eq!(
        retains[0].at("document_id"),
        format!("ultron:session:{session_id}:tail:start")
    );
    assert_eq!(
        retains[0].at("content"),
        "- The user asks how to run this project's tests and lints."
    );
    assert_eq!(retains[0].at("update_mode"), "replace");
    let requests = seen.lock().unwrap().requests.clone();
    let texts = |request: &Value| -> Vec<String> {
        request.at("body").at("messages")
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m.at("role") == "user")
            .flat_map(|m| match m.at("content").as_value() {
                Value::String(text) => vec![text.clone()],
                Value::Array(blocks) => blocks
                    .iter()
                    .filter_map(|b| b.at("text").as_str().map(str::to_string))
                    .collect(),
                _ => Vec::new(),
            })
            .collect()
    };
    let distilled = texts(&requests[3]).concat();
    assert!(
        distilled.starts_with(
            "<source>\nUser: how do I run the tests here\n\nAgent: one\n\nUser: and how do I run the lints\n\n\
             Agent: two\n\nUser: ok thanks\n\nAgent: three\n</source>"
        ),
        "recalled memory is not in what gets distilled: {distilled}"
    );
    let first = texts(&requests[0]);
    assert_eq!(first.len(), 2, "{first:?}");
    assert!(
        first[0].starts_with("[memory] Long-term memory recalled for the next message."),
        "{first:?}"
    );
    assert!(
        first[0].ends_with(
            "\n\nProject brief (written by Hindsight from memory, 2026-10-27):\n## Commands\n- cargo nextest run\n\n\
             User brief (across projects) (written by Hindsight from memory, 2026-10-27):\n## Commands\n\
             - cargo nextest run\n\nRecalled:\n- (project) Tests here run under nice -n 19. [fact f1]"
        ),
        "{first:?}"
    );
    let briefs = bank
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|call| call.idx(0) == "mental_model")
        .count();
    assert_eq!(
        briefs, 2,
        "the project's and the user's briefs are each read once per context"
    );
    assert_eq!(first[1], "how do I run the tests here");
    // The second run's request extends the first: the memory is where it was, and not added again.
    let second = texts(&requests[1]);
    assert_eq!(second[..2], first[..]);
    assert_eq!(
        second.iter().filter(|t| t.starts_with("[memory]")).count(),
        1,
        "{second:?}"
    );
}

#[test]
fn cli_composition_sandbox_doctor_reports_isolation() {
    let (port, _seen) = mock_server(vec![], Naming::Fail);
    let sandbox = sandboxed(port);
    let output = run(&sandbox, &["sandbox", "doctor"]);
    let report: Value = ultron_json::from_json_str(&stdout(&output)).unwrap();
    assert_eq!(report.at("mode"), "auto");
    assert_eq!(output.status.code(), Some(i32::from(report.at("ok") != true)));
    if !report.at("mechanism").is_null() {
        // The self-check tried the escapes: the project is writable, the home and the system are not.
        assert_eq!(report.at("selfCheck").at("project"), "writable", "{report:#}");
        assert_eq!(report.at("selfCheck").at("home"), "read-only", "{report:#}");
        assert_eq!(report.at("selfCheck").at("system"), "read-only", "{report:#}");
    }
    std::fs::write(sandbox.agent_dir.join("settings.json"), r#"{"sandbox":{"mode":"off"}}"#).unwrap();
    let off = run(&sandbox, &["sandbox", "doctor"]);
    let report: Value = ultron_json::from_json_str(&stdout(&off)).unwrap();
    assert_eq!(
        (report.at("mode").as_str(), report.at("ok").as_bool()),
        (Some("off"), Some(true))
    );
    assert_eq!(off.status.code(), Some(0));
    let unknown = run(&sandbox, &["sandbox", "frobnicate"]);
    assert_eq!(unknown.status.code(), Some(1));
    assert!(stderr(&unknown).starts_with("Error: unknown sandbox command: frobnicate\nUsage: ultron sandbox doctor"));
}

#[test]
fn cli_composition_lane_declares_exactly_the_rlm_tool() {
    // The lane's tool list and the tools its system message declares are both exactly [rlm]. A Pi extension in the
    // profile's extensions directory changes nothing: Pi extensions are not supported by ultron-rs.
    let sandbox = sandbox(1);
    let installed = sandbox.agent_dir.join("extensions").join("hello");
    std::fs::create_dir_all(&installed).unwrap();
    std::fs::write(
        installed.join("extension.json"),
        r#"{"name": "hello", "command": "/bin/false", "capabilities": {"functions": [{"name": "hello"}]}}"#,
    )
    .unwrap();
    std::fs::write(installed.join("index.ts"), "export default function () {}").unwrap();
    let vars: Vec<(String, String)> = vec![
        ("ULTRON_HINDSIGHT_URL".into(), "off".into()),
        ("ULTRON_LSP".into(), "off".into()),
        ("ULTRON_MEMORANTADO_URL".into(), "off".into()),
        ("HOME".into(), sandbox.root.display().to_string()),
        (
            config::paths::ENV_AGENT_DIR.into(),
            sandbox.agent_dir.display().to_string(),
        ),
        ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
    ];
    let env = cli::Env {
        cwd: sandbox.cwd.clone(),
        home: sandbox.root.clone(),
        var: Arc::new(move |key| vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())),
        package: config::paths::normalize(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../repo/packages/coding-agent")),
    };
    let runtime = session_core::compose::Runtime::new(
        &env,
        "print",
        sandbox.sessions_dir().join("lane"),
        session_core::compose::Services::default(),
    )
    .unwrap();
    assert!(runtime.diagnostics.is_empty(), "{:?}", runtime.diagnostics);
    let model = ai::models::builtin_model("anthropic", "claude-sonnet-4-5")
        .unwrap()
        .clone();
    let lane = session_core::lane::Lane::open(&runtime, &model, Some("test-key".into()), "lane-test").unwrap();
    let tools: Vec<String> = lane.tools().iter().map(|t| t.tool().name.clone()).collect();
    assert_eq!(tools, ["rlm"]);
    let Some(ai::Message::System(system)) = lane.system_message(&runtime.system.current()) else {
        panic!("no system message");
    };
    let declared: Vec<String> = system.tools_added.iter().flatten().map(|t| t.name.clone()).collect();
    assert_eq!(declared, ["rlm"]);
    assert!(
        !runtime.system.current().contains("hello"),
        "no extension reaches the prompt"
    );
    lane.shutdown();
}

#[test]
fn cli_composition_cell_reaches_the_lane_api() {
    let cell = "await rlm.lane.open('side')\nprint([(l['lane'], l['cell'] is not None) for l in await rlm.lanes()])\nprint([c['lane'] for c in await rlm.cells()])";
    let (port, seen) = mock_server(
        vec![anthropic_tool("toolu_l", cell), anthropic_text("lanes")],
        Naming::Fail,
    );
    let sandbox = sandbox(port);
    let output = run(&sandbox, &["-p", "--model", MODEL, "lanes"]);
    assert_eq!(stdout(&output), "lanes\n", "{}", stderr(&output));
    let requests = seen.lock().unwrap().requests.clone();
    // The lane running this cell is busy; the opened one is idle; the running cell is listed.
    assert_eq!(
        tool_result_text(requests[1].at("body").as_value(), "toolu_l").unwrap(),
        "[('main', True), ('side', False)]\n['main']"
    );
}

#[test]
fn cli_composition_worktree_subagent_has_its_own_directory_and_prompt() {
    let (port, seen) = routed_server(
        vec![
            anthropic_tool(
                "toolu_w",
                "h = await rlm.spawn('look around', name='scout', worktree=True)\nprint('spawned')",
            ),
            anthropic_text("waiting"),
            anthropic_text("parent done"),
        ],
        "look around",
        vec![
            anthropic_tool("toolu_cwd", "import os\nprint(os.getcwd())"),
            anthropic_text("child done"),
        ],
    );
    let sandbox = sandbox(port);
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(&sandbox.cwd)
            .env("HOME", &sandbox.root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            status.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&status.stderr)
        );
    };
    git(&["init", "-q"]);
    std::fs::write(sandbox.cwd.join("README.md"), "repo\n").unwrap();
    git(&["add", "README.md"]);
    git(&[
        "-c",
        "user.email=t@t",
        "-c",
        "user.name=t",
        "commit",
        "-q",
        "-m",
        "init",
    ]);
    let output = run(&sandbox, &["-p", "--model", MODEL, "delegate"]);
    assert_eq!(stdout(&output), "parent done\n", "{}", stderr(&output));
    let requests = seen.lock().unwrap().clone();
    let child: Vec<&Value> = requests.iter().filter(|r| r.at("child") == true).collect();
    assert_eq!(child.len(), 2);
    let cwd = sandbox.cwd.display().to_string();
    let worktree = tool_result_text(child[1].at("body").as_value(), "toolu_cwd").unwrap();
    assert_ne!(worktree, cwd, "the child runs in its own worktree");
    assert!(
        worktree.starts_with(&format!("{cwd}/.git/ultron-worktrees/")) && worktree.contains("-scout-"),
        "{worktree}"
    );
    // Its system prompt names the worktree, not the parent's checkout.
    let system = child[0].at("body").at("system").to_string();
    assert!(system.contains(&worktree), "{system}");
    assert!(
        !system.contains(&format!("{cwd}\\n")) && !system.contains(&format!("{cwd}<")),
        "{system}"
    );
}
