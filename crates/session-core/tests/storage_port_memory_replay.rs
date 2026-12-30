//! Standalone `MemorySessionStorage` multi-turn session execution and replay tests.
//!
//! Proves `session-core` executes, persists, recovers, and replays multi-turn sessions completely through
//! `MemorySessionStorage` + `MemorySessionRepository` without touching `session_journal` or creating session files.

use crate::p_session_support::{Log, Script, server, text, tool, tool_results, user_texts};
use serde_json::{Value, json};
use session_core::core::{Input, Op, StorageOpenOptions, call, spawn_with_storage};
use session_core::recovery::settle;
use session_core::storage_port::ns::{BRANCH_TIP, LANE_STATE, OP_RESULT};
use session_core::storage_port::run::{self, PortRun as Run};
use session_core::storage_port::{
    MemorySessionRepository, MemorySessionStorage, SessionRepositoryPort, SharedSessionStorage, StorageWriteOp,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;
use tempfile::TempDir;

fn test_temp_root() -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&path).expect("mkdir target tmp");
    path
}

fn python() -> String {
    kernel::env::python(|name| std::env::var(name).ok())
}

fn has_any_jsonl(dir: &Path) -> bool {
    if !dir.exists() {
        return false;
    }
    let mut stack = vec![dir.to_path_buf()];
    while let Some(path) = stack.pop() {
        if let Ok(entries) = std::fs::read_dir(&path) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().and_then(|s| s.to_str()) == Some("jsonl") {
                    return true;
                }
            }
        }
    }
    false
}

struct MemoryActor {
    tx: Sender<Input>,
    handle: Option<JoinHandle<()>>,
    requests: Arc<Log<Value>>,
}

impl MemoryActor {
    fn open(
        root: &Path,
        cwd: &Path,
        agent_dir: &Path,
        sessions_dir: &Path,
        storage: SharedSessionStorage,
        repo: Arc<MemorySessionRepository>,
        script: Script,
    ) -> Self {
        let (port, requests) = server(script);
        std::fs::write(
            agent_dir.join("models.json"),
            json!({"providers": {"anthropic": {"baseUrl": format!("http://127.0.0.1:{port}")}}}).to_string(),
        )
        .unwrap();

        let vars: Vec<(String, String)> = vec![
            ("HOME".into(), root.display().to_string()),
            ("PATH".into(), "/usr/local/bin:/usr/bin:/bin".into()),
            (config::paths::ENV_AGENT_DIR.into(), agent_dir.display().to_string()),
            (
                config::paths::ENV_SERVER_DIR.into(),
                root.join("server").display().to_string(),
            ),
            ("ANTHROPIC_API_KEY".into(), "test-key".into()),
            (hindsight::resolve::HINDSIGHT_URL_ENV.into(), "off".into()),
            ("ULTRON_LSP".into(), "off".into()),
            ("ULTRON_MEMORANTADO_URL".into(), "off".into()),
            (session_core::graph::ael::AEL_AUTO_INIT_ENV.into(), "0".into()),
            (kernel::env::PYTHON_ENV.into(), python()),
            (config::env::OFFLINE_ENV.into(), "1".into()),
            ("TZ".into(), "UTC".into()),
            (kernel::env::CELL_YIELD_AFTER_ENV.into(), "off".into()),
        ];
        let env = session_core::RunEnv {
            cwd: cwd.to_path_buf(),
            home: root.to_path_buf(),
            var: Arc::new(move |key| vars.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v.clone())),
            package: config::paths::normalize(
                &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/coding-agent"),
            ),
        };
        let options = StorageOpenOptions {
            env,
            flags: session_core::ModelFlags {
                model: Some("anthropic/claude-sonnet-4-5".into()),
                ..Default::default()
            },
            sessions_dir: sessions_dir.to_path_buf(),
            mode: "rpc".into(),
            services: session_core::compose::Services::default(),
            auto_name: false,
        };
        let events: Arc<Log<Value>> = Arc::default();
        let sink = events;
        let (tx, handle, _initial) = spawn_with_storage(
            storage,
            Some(repo),
            None,
            options,
            Box::new(move |e| {
                sink.push(e);
            }),
        )
        .unwrap();
        Self {
            tx,
            handle: Some(handle),
            requests,
        }
    }

    fn call(&self, op: Op) -> Value {
        call(&self.tx, op).unwrap().unwrap_or(Value::Null)
    }

    fn prompt(&self, msg: &str) -> Value {
        let ended = self.call(Op::PromptAndWait {
            message: msg.into(),
            images: Vec::new(),
        });
        assert_eq!(ended["error"], Value::Null, "prompt '{msg}' failed: {ended}");
        ended
    }

    fn close(mut self) {
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = self.tx.send(Input::Close(tx));
        let _ = rx.recv();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[test]
fn session_core_memory_port_executes_and_replays_multiturn_session_without_filesystem() {
    let tmp = TempDir::new_in(test_temp_root()).unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let agent_dir = root.join("agent");
    let cwd = root.join("cwd");
    let sessions_dir = root.join("sessions-must-stay-empty");
    std::fs::create_dir_all(&agent_dir).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(&sessions_dir).unwrap();

    let mem = Arc::new(MemorySessionStorage::new("mem-multiturn-1", cwd.display().to_string()));
    let repo = Arc::new(MemorySessionRepository::new());
    repo.insert(mem.clone());
    let storage: SharedSessionStorage = mem;
    assert_eq!(storage.metadata().backing_path, None);

    let first_script: Script = Box::new(|request, _| {
        let users: Vec<String> = user_texts(request)
            .into_iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .filter(|s| !s.starts_with("[clock]"))
            .collect();
        let results = tool_results(request).len();
        match users.last().map(String::as_str) {
            Some("turn-1: hello") => text("reply-1: greetings"),
            Some("turn-2: compute") if results == 0 => tool("toolu_mem_1", "print(6 * 7)"),
            Some("turn-2: compute") => text("reply-2: computed 42"),
            Some("turn-3: summarize") => text("reply-3: all good"),
            other => text(&format!("unexpected: {other:?}")),
        }
    });

    let actor1 = MemoryActor::open(
        &root,
        &cwd,
        &agent_dir,
        &sessions_dir,
        storage.clone(),
        repo.clone(),
        first_script,
    );
    actor1.prompt("turn-1: hello");
    actor1.prompt("turn-2: compute");
    actor1.prompt("turn-3: summarize");
    actor1.call(Op::SetName {
        name: "in-memory-replay".into(),
    });

    let msgs_before = actor1.call(Op::Messages);
    let count_before = msgs_before.as_array().unwrap().len();
    assert!(
        count_before >= 6,
        "expected >= 6 messages across 3 turns + tool result, got {count_before}"
    );
    actor1.close();

    assert!(
        !has_any_jsonl(&sessions_dir),
        "MemorySessionStorage must not create any .jsonl files in sessions_dir"
    );
    assert!(
        !has_any_jsonl(&agent_dir),
        "MemorySessionStorage must not create any .jsonl files in agent_dir"
    );
    assert_eq!(storage.metadata().backing_path, None);
    assert_eq!(storage.session_name().unwrap().as_deref(), Some("in-memory-replay"));

    let second_script: Script = Box::new(|_request, _| text("reply-4: replayed cleanly"));
    let actor2 = MemoryActor::open(
        &root,
        &cwd,
        &agent_dir,
        &sessions_dir,
        storage.clone(),
        repo.clone(),
        second_script,
    );
    let state_replayed = actor2.call(Op::State);
    assert_eq!(state_replayed["sessionName"], "in-memory-replay");
    let msgs_replayed = actor2.call(Op::Messages);
    assert_eq!(
        msgs_replayed.as_array().unwrap().len(),
        count_before,
        "reopened actor must replay identical message history from MemorySessionStorage"
    );

    actor2.prompt("turn-4: confirm replay");
    let reqs = actor2.requests.all();
    assert_eq!(reqs.len(), 1);
    let seen_users: Vec<String> = user_texts(&reqs[0])
        .into_iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .filter(|s| !s.starts_with("[clock]"))
        .collect();
    assert!(seen_users.iter().any(|u| u.contains("turn-1: hello")), "{seen_users:?}");
    assert!(
        seen_users.iter().any(|u| u.contains("turn-2: compute")),
        "{seen_users:?}"
    );
    assert!(
        seen_users.iter().any(|u| u.contains("turn-3: summarize")),
        "{seen_users:?}"
    );
    assert!(
        seen_users.iter().any(|u| u.contains("turn-4: confirm replay")),
        "{seen_users:?}"
    );
    actor2.close();

    assert!(!has_any_jsonl(&sessions_dir));
    assert!(!has_any_jsonl(&agent_dir));
    assert!(repo.find("mem-multiturn-1").unwrap().is_some());
}

#[test]
fn session_core_memory_port_recovers_interrupted_run_without_filesystem() {
    let mem = Arc::new(MemorySessionStorage::with_deterministic_clock(
        "mem-recover-1",
        "/virtual-cwd",
        1_790_000_000_000,
        5,
    ));
    let mut storage: SharedSessionStorage = mem;
    storage
        .commit(&[StorageWriteOp::set_value(BRANCH_TIP, "main", Value::Null)])
        .unwrap();

    let cfg = run::lane_config("anthropic", "claude-sonnet-4-5", "medium", &["rlm"]);
    let user_msg = json!({"role": "user", "content": [{"type": "text", "text": "recover me"}], "timestamp": 1});
    let mut r = Run::admit(storage.as_ref(), cfg, run::default_settings(), user_msg).unwrap();
    r.begin_assistant(storage.as_ref(), 1000, 200_000).unwrap();
    let op_id = r.operation_id().to_string();
    let partial = json!({
        "role": "assistant",
        "content": [{"type": "text", "text": "partial answer"}],
        "api": "anthropic-messages",
        "provider": "anthropic",
        "model": "claude-sonnet-4-5",
        "usage": {"input": 3, "output": 2},
        "stopReason": "pending",
        "timestamp": 2
    });
    r.stream_event(storage.as_ref(), &json!({"type": "start", "partial": partial}))
        .unwrap();
    r.flush_held(storage.as_ref()).unwrap();
    drop(r);

    let recovered = settle(&mut storage).unwrap();
    assert_eq!(recovered.status.as_deref(), Some("failed"));
    let result = storage.value(OP_RESULT, &op_id).unwrap().unwrap();
    assert_eq!(result["error"]["code"], "interrupted");
    assert_eq!(
        storage.value(LANE_STATE, "main").unwrap().unwrap()["currentOperationId"],
        Value::Null
    );
    let entries = storage.branch_entries("main").unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["message"]["role"], "user");
    assert_eq!(entries[1]["message"]["role"], "assistant");
    assert_eq!(entries[1]["message"]["stopReason"], "error");
    assert_eq!(storage.metadata().backing_path, None);
}
