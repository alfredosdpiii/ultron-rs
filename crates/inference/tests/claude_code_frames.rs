//! Verifies that a `budget.depth > 1` frame on a `claude-code/<id>` model routes through
//! the Claude subscription without API credits, using a sealed environment and fake `claude`.

mod common;
#[path = "common/isolate.rs"]
mod isolate;

use agent::{AgentTool, AgentToolResult, ToolUpdate};
use ai::http::BoxFuture;
use ai::{AbortSignal, HttpRequest, HttpResponse, Transport};
use common::{TempDir, json_arr, json_obj};
use inference::{FrameExecution, FrameSession, FrameTasks, Inference, MemoryTraceStore};
use kernel::{EchoHandler, HostHandler, Signal};
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use ultron_json::JsonValue;

const HIT_LIMIT: &str = "rate_limit:You've hit your session limit · resets 3:45pm";

struct RlmTool(ai::Tool);

impl AgentTool for RlmTool {
    fn tool(&self) -> &ai::Tool {
        &self.0
    }

    fn execute<'a>(
        &'a self,
        _: &'a str,
        _: JsonValue,
        _: &'a AbortSignal,
        _: &'a ToolUpdate<'a>,
    ) -> BoxFuture<'a, Result<AgentToolResult, String>> {
        Box::pin(async { Err("no cells in this test".to_string()) })
    }
}

#[derive(Default)]
struct Tasks {
    session: OnceLock<Arc<FrameSession>>,
    results: Mutex<HashMap<String, Receiver<Result<JsonValue, String>>>>,
    spawned: Mutex<u64>,
}

impl FrameTasks for Tasks {
    fn caller_task(&self, _: &str) -> Option<String> {
        None
    }

    fn spawn(
        &self,
        _: &str,
        input: JsonValue,
        _: Option<&str>,
        timeout_ms: u64,
    ) -> Result<String, String> {
        let id = {
            let mut spawned = self.spawned.lock().unwrap();
            *spawned += 1;
            format!("task-{spawned}")
        };
        let session = self.session.get().unwrap().clone();
        let (send, receive) = channel();
        let run = FrameExecution {
            task_id: id.clone(),
            input,
            lane: format!("frame-{id}"),
            usage_root: None,
            deadline_at: None,
            timeout_ms,
            signal: Signal::new(),
        };
        std::thread::spawn(move || {
            let _ = send.send(session.execute(run));
        });
        self.results.lock().unwrap().insert(id.clone(), receive);
        Ok(id)
    }

    fn result(&self, _: &str, task_id: &str, _: &Signal) -> JsonValue {
        let receive = self.results.lock().unwrap().remove(task_id).unwrap();
        match receive
            .recv_timeout(Duration::from_secs(120))
            .expect("the frame task ends")
        {
            Ok(value) => json_obj([
                ("status", JsonValue::from("succeeded")),
                ("value", value),
            ]),
            Err(error) => json_obj([
                ("status", JsonValue::from("failed")),
                ("error", JsonValue::from(error)),
            ]),
        }
    }

    fn reserve(&self, _: &JsonValue) -> Result<Option<JsonValue>, String> {
        Ok(None)
    }

    fn settle(&self, _: &JsonValue, _: &str, _: Option<&JsonValue>) {}

    fn code_tool(&self, _: &str) -> Result<Arc<dyn AgentTool>, String> {
        let parameters = json_obj([
            ("type", JsonValue::from("object")),
            (
                "properties",
                json_obj([("code", json_obj([("type", JsonValue::from("string"))]))]),
            ),
            ("required", json_arr([JsonValue::from("code")])),
        ]);
        Ok(Arc::new(RlmTool(ai::Tool {
            name: "rlm".into(),
            description: "Run Python in the persistent REPL.".into(),
            parameters,
            constrained_sampling: None,
        })))
    }

    fn close_lane(&self, _: &str) {}
}

#[derive(Default)]
struct Recording(Mutex<Vec<String>>);

impl Transport for Recording {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, String>> {
        self.0.lock().unwrap().push(request.url);
        Box::pin(async { Err("no network in tests".to_string()) })
    }
}

fn claude_code(id: &str) -> ai::Model {
    let mut model = ai::claude_subscription::catalog::model(id).unwrap();
    model.api = "claude-code-cli".into();
    model.provider = "claude-code".into();
    model
}

#[test]
fn depth_frame_uses_claude_subscription() {
    isolate::seal();
    let dir = TempDir::new("claude-code-frames");
    let log = dir.path().join("claude.jsonl");
    let wrapper = common::ai_fixtures_dir().join("claude-subscription/claude");
    let env: ai::env::ProviderEnv = [
        (
            ai::claude_code_cli::CLAUDE_CODE_BIN_ENV,
            wrapper.display().to_string(),
        ),
        ("FAKE_LOG", log.display().to_string()),
        ("FAKE_NATIVE_ERROR", HIT_LIMIT.to_string()),
        (
            "ANTHROPIC_API_KEY",
            ["sk-ant-api03", "frame", "fixture"].join("-"),
        ),
    ]
    .into_iter()
    .map(|(key, val)| (key.to_string(), val))
    .collect();

    let transport = Arc::new(Recording::default());
    let session = FrameSession::new(Arc::new(MemoryTraceStore::default()));
    let tasks = Arc::new(Tasks::default());
    let _ = tasks.session.set(session.clone());
    session.set_tasks(tasks);

    let handler = Inference::new(
        Arc::new(EchoHandler),
        claude_code("claude-haiku-5-5"),
        None,
        transport.clone(),
        dir.path().join("context"),
    )
    .with_session(session, "main")
    .with_stream(Arc::new(common::EnvStream {
        env,
        transport: transport.clone(),
    }));

    let payload = json_obj([
        ("task", JsonValue::from("count")),
        (
            "budget",
            json_obj([
                ("depth", JsonValue::from(2u64)),
                ("calls", JsonValue::from(2u64)),
            ]),
        ),
    ]);
    let JsonValue::Object(payload) = payload else {
        unreachable!()
    };

    let observed = handler.handle("rlm.infer", payload, &Signal::new());
    let text = format!("{observed:?}");
    assert!(text.contains("You've hit your session limit"), "{text}");
    assert!(!text.contains("does not support tool calling"), "{text}");

    let records: Vec<JsonValue> = std::fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .map(|line| ultron_json::parse(line).unwrap())
        .filter(|rec| {
            rec.get("argv")
                .and_then(JsonValue::as_array)
                .is_some_and(|args| args.iter().any(|val| val.as_str() == Some("--model")))
        })
        .collect();
    assert_eq!(records.len(), 1, "{records:?}");

    let argv = records[0].get("argv").and_then(JsonValue::as_array).unwrap();
    let pos = argv
        .iter()
        .position(|val| val.as_str() == Some("--model"))
        .unwrap();
    let expected_model = ai::claude_subscription::catalog::native_model("claude-haiku-5-5").unwrap();
    assert_eq!(argv[pos + 1], JsonValue::from(expected_model));
    assert!(transport.0.lock().unwrap().is_empty());
}
