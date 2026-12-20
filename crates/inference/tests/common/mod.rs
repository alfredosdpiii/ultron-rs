//! Shared test helpers: RAII `TempDir`, scripted chat-completions transport, JSON builders,
//! repository paths, and `EnvStream`.

#![allow(dead_code, reason = "shared test helper used across integration test binaries")]

use ai::{Body, HttpRequest, HttpResponse, Model, Transport};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};
use ultron_json::{JsonDecode, JsonMap, JsonValue};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

static NEXT_TEMP_ID: AtomicUsize = AtomicUsize::new(0);

/// RAII temporary directory removed on drop.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        let id = NEXT_TEMP_ID.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "ultron-inference-{tag}-{}-{id}",
            std::process::id(),
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../repo")
}

pub fn runtime_path() -> PathBuf {
    repo_root()
        .join("packages/coding-agent/src/ultron/rlm/runtime.py")
        .canonicalize()
        .expect("runtime.py")
}

pub fn ai_fixtures_dir() -> PathBuf {
    repo_root()
        .join("crates/ai/fixtures")
        .canonicalize()
        .expect("ai fixtures dir")
}

pub fn json_obj<const N: usize>(entries: [(&str, JsonValue); N]) -> JsonValue {
    let mut map = JsonMap::with_capacity(N);
    for (key, value) in entries {
        map.insert(key.to_string(), value);
    }
    JsonValue::Object(map)
}

pub fn json_arr<const N: usize>(items: [JsonValue; N]) -> JsonValue {
    JsonValue::Array(items.into_iter().collect())
}

struct Chunks(std::vec::IntoIter<Vec<u8>>);

impl Body for Chunks {
    fn next_chunk(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, String>> {
        let next = self.0.next();
        Box::pin(async move { Ok(next) })
    }
}

/// Broadcast notifier for `Scripted` gather tests.
#[derive(Default)]
pub struct Notify {
    wakers: Mutex<Vec<Waker>>,
}

impl Notify {
    pub fn notify_waiters(&self) {
        let wakers: Vec<Waker> = self.wakers.lock().unwrap().drain(..).collect();
        for waker in wakers {
            waker.wake();
        }
    }

    pub fn register(&self, waker: &Waker) {
        self.wakers.lock().unwrap().push(waker.clone());
    }
}

struct WaitBodies<'a> {
    scripted: &'a Scripted,
    target: u64,
}

impl Future for WaitBodies<'_> {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.scripted.bodies.lock().unwrap().len() as u64 >= self.target {
            return Poll::Ready(());
        }
        self.scripted.arrived.register(cx.waker());
        if self.scripted.bodies.lock().unwrap().len() as u64 >= self.target {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }
}

/// Answers each chat-completions request with the next scripted reply as an SSE stream.
#[derive(Default)]
pub struct Scripted {
    pub replies: Mutex<Vec<JsonValue>>,
    pub bodies: Mutex<Vec<JsonValue>>,
    pub authorizations: Mutex<Vec<Option<String>>>,
    pub arrived: Notify,
}

impl Transport for Scripted {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, String>> {
        let auth = request
            .headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("authorization"))
            .map(|(_, val)| val.clone());
        self.authorizations.lock().unwrap().push(auth);
        self.bodies
            .lock()
            .unwrap()
            .push(ultron_json::parse(&request.body).unwrap());
        self.arrived.notify_waiters();

        let reply = {
            let mut replies = self.replies.lock().unwrap();
            (!replies.is_empty()).then(|| replies.remove(0))
        };

        if let Some(ms) = reply
            .as_ref()
            .and_then(|item| item.get("block_ms"))
            .and_then(JsonValue::as_u64)
        {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }

        Box::pin(async move {
            let reply = reply.ok_or("unexpected request")?;

            if let Some(count) = reply.get("gather").and_then(JsonValue::as_u64) {
                let wait = WaitBodies {
                    scripted: self,
                    target: count,
                };
                let _ = ultron_async::timeout(std::time::Duration::from_secs(120), wait).await;
            }

            if reply.get("hang").is_some() {
                std::future::pending::<()>().await;
            }

            if let Some(status) = reply.get("status").and_then(JsonValue::as_u64) {
                let body = br#"{"error":{"message":"scripted failure"}}"#.to_vec();
                let headers =
                    [("content-type".to_string(), "application/json".to_string())].into();
                return Ok(HttpResponse {
                    status: status as u16,
                    headers,
                    body: Box::new(Chunks(vec![body].into_iter())),
                });
            }

            let chunks = build_sse_chunks(&reply);
            let headers = [("content-type".to_string(), "text/event-stream".to_string())].into();
            Ok(HttpResponse {
                status: 200,
                headers,
                body: Box::new(Chunks(chunks.into_iter())),
            })
        })
    }
}

fn build_sse_chunks(reply: &JsonValue) -> Vec<Vec<u8>> {
    let usage = reply.get("usage").expect("usage");
    let input = usage.get("input").and_then(JsonValue::as_u64).unwrap();
    let output = usage.get("output").and_then(JsonValue::as_u64).unwrap();
    let cached = usage.get("cacheRead").and_then(JsonValue::as_u64).unwrap();
    let text = reply.get("text").cloned().unwrap_or(JsonValue::Null);

    let first_delta = json_obj([
        ("role", JsonValue::from("assistant")),
        ("content", text),
    ]);
    let first_choice = json_obj([
        ("index", JsonValue::from(0u64)),
        ("delta", first_delta),
        ("finish_reason", JsonValue::Null),
    ]);
    let first_chunk = json_obj([
        ("id", JsonValue::from("c")),
        ("object", JsonValue::from("chat.completion.chunk")),
        ("model", JsonValue::from("frame-model")),
        ("choices", json_arr([first_choice])),
    ]);

    let stop_choice = json_obj([
        ("index", JsonValue::from(0u64)),
        ("delta", json_obj([])),
        ("finish_reason", JsonValue::from("stop")),
    ]);
    let prompt_details = json_obj([("cached_tokens", JsonValue::from(cached))]);
    let usage_obj = json_obj([
        ("prompt_tokens", JsonValue::from(input + cached)),
        ("completion_tokens", JsonValue::from(output)),
        ("prompt_tokens_details", prompt_details),
    ]);
    let second_chunk = json_obj([
        ("id", JsonValue::from("c")),
        ("object", JsonValue::from("chat.completion.chunk")),
        ("model", JsonValue::from("frame-model")),
        ("choices", json_arr([stop_choice])),
        ("usage", usage_obj),
    ]);

    let mut chunks: Vec<Vec<u8>> = [first_chunk, second_chunk]
        .iter()
        .map(|event| format!("data: {event}\n\n").into_bytes())
        .collect();
    chunks.push(b"data: [DONE]\n\n".to_vec());
    chunks
}

pub fn model(recorded: &JsonValue) -> Model {
    let raw = json_obj([
        ("id", recorded.get("id").cloned().unwrap_or(JsonValue::Null)),
        ("name", JsonValue::from("Frame model")),
        ("api", recorded.get("api").cloned().unwrap_or(JsonValue::Null)),
        (
            "provider",
            recorded.get("provider").cloned().unwrap_or(JsonValue::Null),
        ),
        ("baseUrl", JsonValue::from("http://fake.invalid/v1")),
        ("reasoning", JsonValue::from(false)),
        ("input", json_arr([JsonValue::from("text")])),
        (
            "cost",
            json_obj([
                ("input", JsonValue::from(0u64)),
                ("output", JsonValue::from(0u64)),
                ("cacheRead", JsonValue::from(0u64)),
                ("cacheWrite", JsonValue::from(0u64)),
            ]),
        ),
        (
            "contextWindow",
            recorded
                .get("contextWindow")
                .cloned()
                .unwrap_or(JsonValue::Null),
        ),
        (
            "maxTokens",
            recorded
                .get("maxTokens")
                .cloned()
                .unwrap_or(JsonValue::Null),
        ),
    ]);
    Model::from_json(&raw).unwrap()
}

/// Dispatches frame requests over `transport` with `env` as the provider environment.
pub struct EnvStream {
    pub env: ai::env::ProviderEnv,
    pub transport: std::sync::Arc<dyn Transport>,
}

impl agent::StreamFn for EnvStream {
    fn stream<'a>(
        &'a self,
        model: &'a Model,
        context: &'a ai::TranscriptContext,
        options: &'a ai::SimpleStreamOptions,
        sink: &'a mut ai::EventSink<'_>,
    ) -> BoxFuture<'a, ai::AssistantMessage> {
        Box::pin(async move {
            let mut options = options.clone();
            options.base.env = Some(self.env.clone());
            let reply = match ai::model_registry::prepare_request(model, &options) {
                Ok((routed, prepared)) => {
                    let model = routed.as_ref().unwrap_or(model);
                    let options = prepared.as_ref().unwrap_or(&options);
                    ai::dispatch::stream_simple(model, context, options, &*self.transport, sink)
                        .await
                }
                Err(error) => Err(error),
            };
            reply.unwrap_or_else(|error| ai::AssistantMessage {
                content: Vec::new(),
                api: model.api.clone(),
                provider: model.provider.clone(),
                model: model.id.clone(),
                response_model: None,
                response_id: None,
                provider_thinking_level: None,
                diagnostics: None,
                usage: ai::Usage::default(),
                stop_reason: ai::StopReason::Error,
                deferred: None,
                error_message: Some(error),
                raw_stop_reason: None,
                end_turn: None,
                provider_metadata: None,
                timestamp: 0,
            })
        })
    }
}
