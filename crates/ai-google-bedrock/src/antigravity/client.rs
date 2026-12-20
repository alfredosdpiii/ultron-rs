//! ACP child process client for `agy acp`: process spawn, JSON-RPC framing, permission checks,
//! and turn execution.

use proc_shim::command::{ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::collections::HashSet;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ai_types::env::ProviderEnv;
use ai_types::transcript::current_tools;
use ai_types::types::{
    AssistantContent, Message, Model, TextContent, ThinkingContent, ToolCall, TranscriptContext,
    Usage,
};
use signals::child::{Stop, Watched};
use ultron_async::channel::{OneshotReceiver, Receiver, Sender};
use ultron_json::{JsonMap, JsonValue, parse, stringify_exact};

use super::bridge::{self, Bridge, Captured, ReplySender};
use super::catalog;
use super::prompt::{
    prompt_blocks_with_system,
    prompt_budget,
    session_meta,
    supports_eager_mcp_servers,
    system_text,
};
use crate::provider::{Select2Outcome, json_object, select_two};

/// agy keeps about 20K tokens of one external MCP server's tool schemas and silently drops the
/// tools past it (agy issue #1530): 3 characters per token, less a fifth for margin.
const MANIFEST_BUDGET: usize = 48_000;
const STDERR_TAIL: usize = 4096;
const FRAME_LIMIT: u64 = 8 << 20;

static TEMP_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

/// Pure-std temporary directory removed on drop.
pub(super) struct TempDir(PathBuf);

impl TempDir {
    pub(super) fn new_in(parent: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(parent)?;
        let seq = TEMP_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let name = format!(
            "agy-{}-{seq}-{}",
            std::process::id(),
            jsrt::random::random_hex(6)
        );
        let path = parent.join(name);
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }

    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Detects `agy` quota/limit warning banners emitted as `end_turn` text with zero token usage so
/// they surface as errors instead of being committed to the transcript as assistant replies.
pub(super) fn quota_banner_error(text: &str, usage: &Usage) -> Option<String> {
    if usage.total_tokens > 0 || usage.input > 0 || usage.output > 0 {
        return None;
    }
    let trimmed = text.trim();
    let lower = trimmed.to_ascii_lowercase();
    let is_quota = trimmed.starts_with('⚠')
        && (lower.contains("quota") || lower.contains("limit") || lower.contains("rate"));
    let is_wallet = lower.contains("prepaid wallet") || lower.contains("exhausted your quota");
    (is_quota || is_wallet).then(|| trimmed.to_string())
}

/// Normalizes per-turn prompt usage at the driver boundary, falling back to mid-turn
/// `usage_update` context size when `inputTokens` is absent, clamping multi-step cumulative turn
/// sums back to `context_used` so compaction tracks actual context window size, and filling
/// `total_tokens` when `totalTokens` is omitted.
pub(super) fn normalize_usage(result: &JsonValue, context_used: u64) -> Usage {
    let usage = result.get("usage");
    let count = |key: &str| {
        usage
            .and_then(|obj| obj.get(key))
            .and_then(JsonValue::as_u64)
            .unwrap_or(0)
    };
    let raw_input = count("inputTokens");
    let output = count("outputTokens");
    let thought = count("thoughtTokens");
    let cache_read = count("cachedReadTokens");
    let cache_write = count("cachedWriteTokens");
    let raw_total = count("totalTokens");
    let doubled_context = context_used.saturating_add(output).saturating_mul(2);
    if context_used > 0 && (cache_read > context_used || raw_total > doubled_context) {
        let raw_prompt = raw_input.saturating_add(cache_read);
        let scaled_cache = if raw_prompt > 0 {
            ((u128::from(context_used) * u128::from(cache_read)) / u128::from(raw_prompt)) as u64
        } else {
            0
        };
        let scaled_input = context_used.saturating_sub(scaled_cache);
        return Usage {
            input: scaled_input,
            output,
            cache_read: scaled_cache,
            cache_write: 0,
            reasoning: (thought > 0).then_some(thought),
            total_tokens: context_used,
            ..Usage::default()
        };
    }
    let input = if raw_input > 0 {
        raw_input
    } else {
        context_used
    };
    let total_tokens = if raw_total > 0 {
        raw_total
    } else {
        input.saturating_add(output)
    };
    Usage {
        input,
        output,
        cache_read,
        cache_write,
        reasoning: (thought > 0).then_some(thought),
        total_tokens,
        ..Usage::default()
    }
}

/// Whether an ACP permission request is for a tool of this request's inventory, in agy's
/// `mcp_ultron_<tool>` form (a session's own server) or its `call_mcp_tool` form (a server from
/// agy's config).
pub(super) fn permitted(tool: &JsonValue, names: &HashSet<String>) -> bool {
    if tool.get("name").and_then(JsonValue::as_str) == Some("call_mcp_tool") {
        let Some(args) = tool.get("args") else {
            return false;
        };
        return args.get("ServerName").and_then(JsonValue::as_str) == Some("ultron")
            && args
                .get("ToolName")
                .and_then(JsonValue::as_str)
                .is_some_and(|name| names.contains(name));
    }
    names.iter().any(|name| {
        let qualified = format!("mcp_ultron_{name}");
        match tool.get("name").and_then(JsonValue::as_str) {
            Some(tool_name) => tool_name == qualified,
            None => {
                tool.get("title").and_then(JsonValue::as_str)
                    == Some(format!("Run {qualified}").as_str())
            }
        }
    })
}

/// Live chunk streamed by `agy acp` during a turn.
#[derive(Clone, Debug)]
pub(super) enum AgyDelta {
    Text(String),
    Thinking(String),
}

enum Event {
    Reply(JsonValue),
    Call(Captured),
}

/// What advances agy to Ultron's next model response.
pub(super) enum Step {
    Prompt(Vec<JsonValue>),
    Answer(JsonValue),
}

/// Workspace directory for an `agy acp` process: ephemeral for one-shot turns, persistent for
/// resumable sessions.
pub(super) enum WorkspaceDir {
    Temp(TempDir),
    Persistent(PathBuf),
}

impl WorkspaceDir {
    pub(super) fn path(&self) -> &Path {
        match self {
            WorkspaceDir::Temp(dir) => dir.path(),
            WorkspaceDir::Persistent(path) => path.as_path(),
        }
    }
}

/// One running `agy acp` with its tool bridge; dropping it kills agy's process group.
pub(super) struct Agy {
    pub(super) watched: Watched,
    input: ChildStdin,
    frames: Receiver<io::Result<JsonValue>>,
    tail: Option<OneshotReceiver<Vec<u8>>>,
    bridge: Bridge,
    names: HashSet<String>,
    pub(super) workspace: Option<WorkspaceDir>,
    pub(super) session: String,
    next_id: u64,
    /// The `session/prompt` in flight.
    pub(super) turn: Option<u64>,
    /// The tool call Ultron is running for agy, with the held MCP request it answers.
    pub(super) held: Option<(String, ReplySender)>,
    text: String,
    thought: String,
    /// The context agy last reported in a `usage_update` (`used`), the only size it sends
    /// mid-turn.
    context_used: u64,
}

impl Drop for Agy {
    fn drop(&mut self) {
        self.watched.stop(Stop {
            group: true,
            term_grace: None,
        });
    }
}

fn resolve_agy_bin(env: Option<&ProviderEnv>) -> PathBuf {
    let path_env = env
        .and_then(|map| map.get("PATH").cloned())
        .or_else(|| std::env::var("PATH").ok())
        .unwrap_or_default();
    let home_env = env
        .and_then(|map| map.get("HOME").cloned())
        .or_else(|| std::env::var("HOME").ok())
        .map(PathBuf::from);
    catalog::resolve_agy(&path_env, home_env.as_deref()).unwrap_or_else(|| PathBuf::from("agy"))
}

fn initialize_params() -> JsonValue {
    json_object([
        ("protocolVersion", JsonValue::from(1i64)),
        ("clientCapabilities", JsonValue::Object(JsonMap::new())),
        (
            "clientInfo",
            json_object([
                ("name", JsonValue::String("ultron".into())),
                ("version", JsonValue::String(env!("CARGO_PKG_VERSION").into())),
            ]),
        ),
    ])
}

fn with_meta(mut params: JsonValue, init: &JsonValue, append: Option<&str>) -> JsonValue {
    let eager: &[&str] = if supports_eager_mcp_servers(init) {
        &["ultron"]
    } else {
        &[]
    };
    if let Some(meta) = session_meta(append, eager)
        && let Some(object) = params.as_object_mut()
    {
        object.insert("_meta".into(), meta);
    }
    params
}

pub(super) fn agy_acp_args() -> &'static [&'static str] {
    &["acp"]
}

fn build_agy_command(
    agy_bin: PathBuf,
    workspace: &WorkspaceDir,
    env: Option<&ProviderEnv>,
    bridge: &Bridge,
) -> Command {
    let mut command = Command::new(agy_bin);
    command
        .args(agy_acp_args())
        .current_dir(workspace.path())
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(env) = env {
        command.envs(env);
    }
    command
        .env_remove("ULTRON_AGY_MCP_EXEC")
        .env("ULTRON_AGY_BRIDGE_URL", &bridge.url)
        .env("ULTRON_AGY_BRIDGE_TOKEN", &bridge.token);
    command
}

fn spawn_stderr_tail(mut stderr: ChildStderr) -> OneshotReceiver<Vec<u8>> {
    let (sender, receiver) = ultron_async::oneshot_channel();
    let _ = std::thread::Builder::new()
        .name("agy-stderr".into())
        .spawn(move || {
            let mut tail = Vec::new();
            let mut chunk = [0u8; 4096];
            while let Ok(read @ 1..) = stderr.read(&mut chunk) {
                tail.extend_from_slice(&chunk[..read]);
                let excess = tail.len().saturating_sub(STDERR_TAIL);
                if excess > 0 {
                    tail.drain(..excess);
                }
            }
            let _ = sender.send(tail);
        });
    receiver
}

fn read_next_frame(output: &mut BufReader<ChildStdout>) -> io::Result<JsonValue> {
    let mut line = Vec::new();
    output.take(FRAME_LIMIT).read_until(b'\n', &mut line)?;
    if line.last() != Some(&b'\n') {
        return Err(io::Error::other(
            "agy closed stdout or exceeded ACP frame limit",
        ));
    }
    let text = std::str::from_utf8(&line).map_err(|err| io::Error::other(err.to_string()))?;
    parse(text).map_err(|err| io::Error::other(err.to_string()))
}

fn spawn_frame_reader(stdout: ChildStdout) -> Receiver<io::Result<JsonValue>> {
    let (sender, frames) = ultron_async::unbounded_channel();
    let _ = std::thread::Builder::new()
        .name("agy-stdout".into())
        .spawn(move || {
            let mut output = BufReader::new(stdout);
            loop {
                let frame = read_next_frame(&mut output);
                let is_err = frame.is_err();
                if sender.send(frame).is_err() || is_err {
                    break;
                }
            }
        });
    frames
}

fn format_rpc_error(err: Option<&JsonValue>) -> io::Error {
    let msg = err
        .and_then(|obj| obj.get("message"))
        .and_then(JsonValue::as_str)
        .unwrap_or("unknown error");
    let code = err
        .and_then(|obj| obj.get("code"))
        .and_then(JsonValue::as_i64);

    let detail = match code {
        Some(code) => format!("agy (code {code}): {msg}"),
        None => format!("agy: {msg}"),
    };
    io::Error::other(detail)
}

fn handle_reply(frame: &JsonValue, id: u64) -> Option<io::Result<Event>> {
    if frame.get("id").and_then(JsonValue::as_u64) != Some(id) {
        return None;
    }
    Some(match frame.get("result") {
        Some(result) => Ok(Event::Reply(result.clone())),
        None => Err(format_rpc_error(frame.get("error"))),
    })
}

fn find_allow_option_id(params: Option<&JsonValue>, allowed: bool) -> Option<&str> {
    if !allowed {
        return None;
    }
    params
        .and_then(|obj| obj.get("options"))
        .and_then(JsonValue::as_array)?
        .iter()
        .find(|opt| opt.get("kind").and_then(JsonValue::as_str) == Some("allow_once"))
        .and_then(|opt| opt.get("optionId"))
        .and_then(JsonValue::as_str)
}

fn build_server_reply(frame: &JsonValue, method: &str, names: &HashSet<String>) -> JsonValue {
    let frame_id = frame.get("id").cloned().unwrap_or(JsonValue::Null);
    if method != "session/request_permission" {
        return json_object([
            ("jsonrpc", JsonValue::String("2.0".into())),
            ("id", frame_id),
            (
                "error",
                json_object([
                    ("code", JsonValue::from(-32601i64)),
                    (
                        "message",
                        JsonValue::String("Client capability not supported".into()),
                    ),
                ]),
            ),
        ]);
    }

    let params = frame.get("params");
    let allowed = params
        .and_then(|obj| obj.get("toolCall"))
        .is_some_and(|tool| permitted(tool, names));

    let outcome = match find_allow_option_id(params, allowed) {
        Some(option_id) => json_object([
            ("outcome", JsonValue::String("selected".into())),
            ("optionId", JsonValue::String(option_id.to_string())),
        ]),
        None => json_object([("outcome", JsonValue::String("cancelled".into()))]),
    };

    json_object([
        ("jsonrpc", JsonValue::String("2.0".into())),
        ("id", frame_id),
        ("result", json_object([("outcome", outcome)])),
    ])
}

fn push_stream_chunk(
    target: &mut String,
    chunk: &str,
    limit_error: &str,
    make_delta: impl FnOnce(String) -> AgyDelta,
    deltas: Option<&Sender<AgyDelta>>,
) -> io::Result<()> {
    if !chunk.is_empty() {
        target.push_str(chunk);
        if let Some(tx) = deltas {
            let _ = tx.send(make_delta(chunk.to_string()));
        }
    }
    if target.len() > FRAME_LIMIT as usize {
        return Err(io::Error::other(limit_error));
    }
    Ok(())
}

fn supports_system_prompt_append(init: &JsonValue) -> bool {
    init.get("agentCapabilities")
        .and_then(|caps| caps.get("_meta"))
        .and_then(|meta| meta.get("antigravity"))
        .and_then(|ag| ag.get("systemPrompt"))
        .and_then(|sp| sp.get("append"))
        .and_then(JsonValue::as_bool)
        == Some(true)
}

fn supports_session_resume(init: &JsonValue) -> bool {
    init.get("agentCapabilities")
        .and_then(|caps| caps.get("sessionCapabilities"))
        .and_then(|sc| sc.get("resume"))
        .is_some_and(JsonValue::is_object)
}

fn find_thought_level_config(session_resp: &JsonValue) -> Option<String> {
    session_resp
        .get("configOptions")
        .and_then(JsonValue::as_array)?
        .iter()
        .find(|opt| opt.get("category").and_then(JsonValue::as_str) == Some("thought_level"))
        .and_then(|opt| opt.get("id"))
        .and_then(JsonValue::as_str)
        .map(str::to_string)
}

impl Agy {
    /// Spawns `agy acp` in `workspace` with its loopback MCP bridge ready.
    fn spawn_in(
        messages: &[Message],
        env: Option<&ProviderEnv>,
        workspace: WorkspaceDir,
    ) -> io::Result<Agy> {
        let tools = current_tools(messages);
        let manifest = bridge::manifest(&tools);
        let size = stringify_exact(&manifest).len();
        if size > MANIFEST_BUDGET {
            let count = tools.len();
            let msg = format!(
                concat!(
                    "The {} tool schemas are {} bytes, ",
                    "over the {} agy keeps for one MCP server; ",
                    "agy would drop tools silently"
                ),
                count, size, MANIFEST_BUDGET
            );
            return Err(io::Error::other(msg));
        }

        let bridge = Bridge::start(manifest)?;
        let mut command = build_agy_command(resolve_agy_bin(env), &workspace, env, &bridge);
        let mut child = command.spawn()?;
        let input = child.stdin.take().expect("piped stdin");
        let tail = spawn_stderr_tail(child.stderr.take().expect("piped stderr"));
        let frames = spawn_frame_reader(child.stdout.take().expect("piped stdout"));
        let watched = Watched::new(child);
        Ok(Agy {
            watched,
            input,
            frames,
            tail: Some(tail),
            names: tools.into_iter().map(|tool| tool.name).collect(),
            bridge,
            workspace: Some(workspace),
            session: String::new(),
            next_id: 0,
            turn: None,
            held: None,
            text: String::new(),
            thought: String::new(),
            context_used: 0,
        })
    }

    /// Starts a fresh `agy` session in `workspace` and returns the step that sends their full
    /// replay.
    pub(super) async fn start_in(
        model: &Model,
        messages: &[Message],
        env: Option<&ProviderEnv>,
        reasoning: Option<&str>,
        sessions: bool,
        workspace: WorkspaceDir,
    ) -> io::Result<(Agy, Step)> {
        let mut agy = Self::spawn_in(messages, env, workspace)?;
        match agy.open(model, messages, reasoning, sessions).await {
            Ok(step) => Ok((agy, step)),
            Err(error) => Err(agy.failed(error).await),
        }
    }

    /// Starts a fresh `agy` session for `messages` in a temporary workspace.
    async fn start(
        model: &Model,
        messages: &[Message],
        env: Option<&ProviderEnv>,
        reasoning: Option<&str>,
        sessions: bool,
    ) -> io::Result<(Agy, Step)> {
        Self::start_in(
            model,
            messages,
            env,
            reasoning,
            sessions,
            WorkspaceDir::Temp(TempDir::new_in(&jsrt::fs::temp_dir())?),
        )
        .await
    }

    /// Reattaches a fresh `agy acp` process to a previously saved `session_id` via ACP
    /// `session/resume` (when advertised, avoiding history replay over stdout) or `session/load`,
    /// avoiding a full transcript replay after an idle eviction or Ultron restart.
    pub(super) async fn resume(
        model: &Model,
        messages: &[Message],
        env: Option<&ProviderEnv>,
        reasoning: Option<&str>,
        session_id: String,
        workspace: WorkspaceDir,
    ) -> io::Result<Agy> {
        let mut agy = Self::spawn_in(messages, env, workspace)?;
        let loaded = async {
            let init = agy.request("initialize", initialize_params()).await?;
            let method = if supports_session_resume(&init) {
                "session/resume"
            } else {
                "session/load"
            };
            let append = supports_system_prompt_append(&init)
                .then(|| system_text(messages))
                .flatten();
            let cwd = agy
                .workspace
                .as_ref()
                .expect("workspace")
                .path()
                .display()
                .to_string();
            let params = with_meta(
                json_object([
                    ("sessionId", JsonValue::String(session_id.clone())),
                    ("cwd", JsonValue::String(cwd)),
                    ("mcpServers", JsonValue::Array(Vec::new())),
                ]),
                &init,
                append.as_deref(),
            );
            let loaded_resp = agy.request(method, params).await?;
            agy.session = session_id;
            agy.set_model(&model.id).await?;
            agy.apply_thought_level(&loaded_resp, reasoning).await;
            let _ = agy.bridge.wait_ready(Duration::from_secs(5)).await;
            Ok(())
        }
        .await;
        match loaded {
            Ok(()) => Ok(agy),
            Err(error) => Err(agy.failed(error).await),
        }
    }

    async fn open(
        &mut self,
        model: &Model,
        messages: &[Message],
        reasoning: Option<&str>,
        sessions: bool,
    ) -> io::Result<Step> {
        let init = self.request("initialize", initialize_params()).await?;
        let append = supports_system_prompt_append(&init)
            .then(|| system_text(messages))
            .flatten();
        let servers = if sessions {
            JsonValue::Array(Vec::new())
        } else {
            self.http_mcp_servers()
        };
        let cwd = self
            .workspace
            .as_ref()
            .expect("workspace")
            .path()
            .display()
            .to_string();
        let params = with_meta(
            json_object([("cwd", JsonValue::String(cwd)), ("mcpServers", servers)]),
            &init,
            append.as_deref(),
        );
        let session = self.request("session/new", params).await?;
        self.session = session
            .get("sessionId")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| io::Error::other("agy did not return a session ID"))?
            .to_string();
        self.set_model(&model.id).await?;
        self.apply_thought_level(&session, reasoning).await;
        if sessions {
            let _ = self.bridge.wait_ready(Duration::from_secs(5)).await;
        }
        Ok(Step::Prompt(prompt_blocks_with_system(
            messages,
            prompt_budget(),
            append.is_none(),
        )?))
    }

    fn http_mcp_servers(&self) -> JsonValue {
        let auth_header = json_object([
            ("name", JsonValue::String("Authorization".into())),
            ("value", JsonValue::String(format!("Bearer {}", self.bridge.token))),
        ]);
        let server = json_object([
            ("type", JsonValue::String("http".into())),
            ("name", JsonValue::String("ultron".into())),
            ("url", JsonValue::String(self.bridge.url.clone())),
            ("headers", JsonValue::Array(vec![auth_header])),
        ]);
        JsonValue::Array(vec![server])
    }

    pub(super) async fn set_model(&mut self, model_id: &str) -> io::Result<()> {
        self.request(
            "session/set_model",
            json_object([
                ("sessionId", JsonValue::String(self.session.clone())),
                ("modelId", JsonValue::String(model_id.to_string())),
            ]),
        )
        .await?;
        Ok(())
    }

    pub(super) async fn apply_thought_level(
        &mut self,
        session_resp: &JsonValue,
        reasoning: Option<&str>,
    ) {
        let Some(level) = reasoning.filter(|val| !val.is_empty()) else {
            return;
        };

        let Some(config_id) = find_thought_level_config(session_resp) else {
            return;
        };

        let params = json_object([
            ("sessionId", JsonValue::String(self.session.clone())),
            ("configId", JsonValue::String(config_id)),
            ("value", JsonValue::String(level.to_string())),
        ]);
        let _ = self.request("session/set_config_option", params).await;
    }

    pub(super) fn send(&mut self, message: JsonValue) -> io::Result<()> {
        let mut line = stringify_exact(&message).into_bytes();
        line.push(b'\n');
        self.input.write_all(&line)?;
        self.input.flush()
    }

    fn call(&mut self, method: &str, params: JsonValue) -> io::Result<u64> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json_object([
            ("jsonrpc", JsonValue::String("2.0".into())),
            ("id", JsonValue::from(id)),
            ("method", JsonValue::String(method.to_string())),
            ("params", params),
        ]))?;
        Ok(id)
    }

    async fn request(&mut self, method: &str, params: JsonValue) -> io::Result<JsonValue> {
        let id = self.call(method, params)?;
        match self.next(id, None).await? {
            Event::Reply(result) => Ok(result),
            Event::Call(_) => unreachable!("tool calls are watched only during a prompt"),
        }
    }

    fn handle_session_update(
        &mut self,
        update: &JsonValue,
        deltas: Option<&Sender<AgyDelta>>,
    ) -> io::Result<()> {
        let kind = update.get("sessionUpdate").and_then(JsonValue::as_str);
        if kind == Some("usage_update") {
            self.context_used = update
                .get("used")
                .and_then(JsonValue::as_u64)
                .unwrap_or(self.context_used);
            return Ok(());
        }
        if self.turn.is_none() {
            return Ok(());
        }
        let chunk = update
            .get("content")
            .and_then(|content| content.get("text"))
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        match kind {
            Some("agent_message_chunk") => push_stream_chunk(
                &mut self.text,
                chunk,
                "agy response exceeds limit",
                AgyDelta::Text,
                deltas,
            ),
            Some("agent_thought_chunk") => push_stream_chunk(
                &mut self.thought,
                chunk,
                "agy thought exceeds limit",
                AgyDelta::Thinking,
                deltas,
            ),
            _ => Ok(()),
        }
    }

    fn dispatch_frame(
        &mut self,
        frame: &JsonValue,
        id: u64,
        deltas: Option<&Sender<AgyDelta>>,
    ) -> io::Result<Option<Event>> {
        let Some(method) = frame.get("method").and_then(JsonValue::as_str) else {
            return handle_reply(frame, id).transpose();
        };
        if frame.get("id").is_some_and(|val| !val.is_null()) {
            let reply = build_server_reply(frame, method, &self.names);
            self.send(reply)?;
        } else if method == "session/update"
            && let Some(update) = frame.get("params").and_then(|params| params.get("update"))
        {
            self.handle_session_update(update, deltas)?;
        }
        Ok(None)
    }

    async fn recv_frame(&mut self) -> io::Result<JsonValue> {
        self.frames
            .recv()
            .await
            .unwrap_or_else(|| Err(io::Error::other("agy closed stdout")))
    }

    async fn recv_turn_step(&mut self) -> io::Result<Result<JsonValue, Captured>> {
        match select_two(self.bridge.calls.recv(), self.frames.recv()).await {
            Select2Outcome::First(Some(call)) => Ok(Err(call)),
            Select2Outcome::First(None) => Err(io::Error::other("Ultron tool bridge closed")),
            Select2Outcome::Second(Some(frame)) => frame.map(Ok),
            Select2Outcome::Second(None) => Err(io::Error::other("agy closed stdout")),
        }
    }

    /// Serves agy's requests and collects its text until the reply to `id` or, during a prompt,
    /// a captured tool call.
    async fn next(&mut self, id: u64, deltas: Option<&Sender<AgyDelta>>) -> io::Result<Event> {
        loop {
            let frame = if self.turn == Some(id) {
                match self.recv_turn_step().await? {
                    Ok(frame) => frame,
                    Err(call) => return Ok(Event::Call(call)),
                }
            } else {
                self.recv_frame().await?
            };
            if let Some(event) = self.dispatch_frame(&frame, id, deltas)? {
                return Ok(event);
            }
        }
    }

    fn start_step(&mut self, step: Step) -> io::Result<u64> {
        match step {
            Step::Prompt(blocks) => {
                self.context_used = 0;
                let params = json_object([
                    ("sessionId", JsonValue::String(self.session.clone())),
                    ("prompt", JsonValue::Array(blocks)),
                ]);
                self.turn = Some(self.call("session/prompt", params)?);
            }
            Step::Answer(result) => {
                let (_, held) = self
                    .held
                    .take()
                    .ok_or_else(|| io::Error::other("no held agy tool call"))?;
                held.send(result)
                    .map_err(|_| io::Error::other("agy dropped its held tool call"))?;
            }
        }
        self.text.clear();
        self.thought.clear();
        self.turn
            .ok_or_else(|| io::Error::other("agy has no turn in flight"))
    }

    fn push_buffered_thought(&mut self, content: &mut Vec<AssistantContent>) {
        if !self.thought.is_empty() {
            content.push(AssistantContent::Thinking(ThinkingContent {
                thinking: std::mem::take(&mut self.thought),
                thinking_signature: None,
                redacted: None,
            }));
        }
    }

    fn finish_tool_call(&mut self, call: Captured) -> (Vec<AssistantContent>, Usage) {
        let mut content = Vec::new();
        self.push_buffered_thought(&mut content);
        if !self.text.is_empty() {
            content.push(AssistantContent::Text(TextContent {
                text: std::mem::take(&mut self.text),
                text_signature: None,
            }));
        }
        let id = jsrt::random::random_hex(16);
        self.held = Some((id.clone(), call.reply));
        content.push(AssistantContent::ToolCall(ToolCall {
            name: call.name,
            arguments: call.arguments,
            id,
            namespace: None,
            thought_signature: None,
        }));
        let usage = Usage {
            input: self.context_used,
            total_tokens: self.context_used,
            ..Usage::default()
        };
        (content, usage)
    }

    fn finish_turn_reply(
        &mut self,
        result: JsonValue,
    ) -> io::Result<(Vec<AssistantContent>, Usage)> {
        self.turn = None;
        let stop = result
            .get("stopReason")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        if stop != "end_turn" && stop != "max_tokens" {
            return Err(io::Error::other(format!("agy stopped: {stop}")));
        }
        if self.text.trim().is_empty() && self.thought.trim().is_empty() {
            return Err(io::Error::other(
                "agy ended its turn without text or an Ultron tool call",
            ));
        }
        let usage = normalize_usage(&result, self.context_used);
        if let Some(banner) = quota_banner_error(&self.text, &usage) {
            return Err(io::Error::other(format!("agy: {banner}")));
        }
        let mut content = Vec::new();
        self.push_buffered_thought(&mut content);
        if !self.text.trim().is_empty() {
            content.push(AssistantContent::Text(TextContent {
                text: std::mem::take(&mut self.text),
                text_signature: None,
            }));
        }
        Ok((content, usage))
    }

    /// Runs agy to its next captured tool call or the end of its turn.
    pub(super) async fn advance(
        &mut self,
        step: Step,
        deltas: Option<&Sender<AgyDelta>>,
    ) -> io::Result<(Vec<AssistantContent>, Usage)> {
        let turn = self.start_step(step)?;
        match self.next(turn, deltas).await? {
            Event::Call(call) => Ok(self.finish_tool_call(call)),
            Event::Reply(result) => self.finish_turn_reply(result),
        }
    }

    /// Kills agy and returns `error` with the end of what agy wrote to stderr.
    pub(super) async fn failed(mut self, error: io::Error) -> io::Error {
        self.watched.stop(Stop {
            group: true,
            term_grace: None,
        });
        let tail = match self.tail.take() {
            Some(rx) => ultron_async::timeout(Duration::from_secs(1), rx)
                .await
                .ok()
                .flatten()
                .unwrap_or_default(),
            None => Vec::new(),
        };
        match String::from_utf8_lossy(&tail).trim() {
            "" => error,
            tail => io::Error::new(error.kind(), format!("{error}; agy stderr: {tail}")),
        }
    }
}

pub(super) async fn turn(
    model: &Model,
    context: &TranscriptContext,
    env: Option<&ProviderEnv>,
    reasoning: Option<&str>,
    deltas: Sender<AgyDelta>,
) -> io::Result<(Vec<AssistantContent>, Usage)> {
    let (mut agy, step) = Agy::start(model, &context.messages, env, reasoning, false).await?;
    match agy.advance(step, Some(&deltas)).await {
        Ok(done) => Ok(done),
        Err(error) => Err(agy.failed(error).await),
    }
}
