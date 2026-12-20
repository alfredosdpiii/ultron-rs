//! Live agy sessions, the default (`ULTRON_AGY_SESSIONS=0` turns them off). agy reaches the
//! lane's bridge through the `ultron` stdio server of its own config
//! (`~/.gemini/config/mcp_config.json`), the only place that raises its 3-minute MCP call
//! timeout. Live `agy` processes and their OS-thread-backed bridges stay alive in a shared
//! registry across model calls, with a background reaper archiving idle sessions.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use ai_types::env::ProviderEnv;
use ai_types::types::{AssistantContent, Message, Model, TranscriptContext, Usage};
use ultron_async::channel::Sender;
use ultron_json::{
    JsonEncode, JsonMap, JsonValue, from_json_str, impl_json_struct, parse, stringify_exact,
    stringify_pretty, to_json_string_pretty,
};

use super::client::{Agy, AgyDelta, Step, TempDir, WorkspaceDir};
use super::prompt::{delta_prompt, tool_result};
use crate::provider::json_object;

/// Idle eviction for live `agy` processes (30 min); evicted sessions free memory and reattach
/// via ACP `session/resume` / `session/load`.
pub(super) const IDLE: Duration = Duration::from_mins(30);
/// Hard ceiling for abandoned held tool-call sessions so they cannot leak forever.
const STALE_HELD: Duration = Duration::from_mins(60);
/// Grace window after `session/cancel` before dropping (SIGKILLing) the `agy` process.
const CANCEL_GRACE: Duration = Duration::from_secs(5);
const MAX_LIVE: usize = 8;
/// Archived (process-stopped) sessions kept for ACP `session/load` reattachment.
const ARCHIVE_TTL: Duration = Duration::from_hours(24);
const MAX_ARCHIVED: usize = 32;

type Outcome = io::Result<(Vec<AssistantContent>, Usage)>;

#[derive(Default)]
struct Pool {
    live: Vec<Live>,
    archived: Vec<Archived>,
}

type Registry = Arc<Mutex<Pool>>;

struct Live {
    agy: Agy,
    model: String,
    /// How many transcript messages agy has seen, and their `prefix_hash`.
    seen: usize,
    hash: u64,
    used: Instant,
}

/// An evicted or persisted `agy` session whose process was stopped, keeping its ACP `session_id`
/// and workspace so a later turn (including after an Ultron restart) can reattach via
/// `session/load` and send only the delta messages.
struct Archived {
    session_id: String,
    workspace: WorkspaceDir,
    model: String,
    seen: usize,
    hash: u64,
    used: Instant,
}

#[derive(Clone, Debug)]
struct PersistedSession {
    session_id: String,
    workspace: String,
    model: String,
    seen: usize,
    hash: u64,
    saved_ms: u64,
}

impl_json_struct!(PersistedSession {
    required session_id: "session_id",
    required workspace: "workspace",
    required model: "model",
    required seen: "seen",
    required hash: "hash",
    required saved_ms: "saved_ms",
});

fn now_ms() -> u64 {
    jsrt::date::now_ms().max(0) as u64
}

fn store_dir(env: Option<&ProviderEnv>) -> Option<PathBuf> {
    let var = |key: &str| {
        env.and_then(|map| map.get(key).cloned())
            .or_else(|| std::env::var(key).ok())
            .filter(|val| !val.trim().is_empty())
    };
    if let Some(agent_dir) = var("ULTRON_CODING_AGENT_DIR") {
        return Some(PathBuf::from(agent_dir));
    }
    var("HOME").map(|home| PathBuf::from(home).join(".ultron/agent"))
}

impl Live {
    fn is_idle(&self) -> bool {
        self.agy.held.is_none() && self.agy.turn.is_none() && !self.agy.session.is_empty()
    }
}

fn prune_persisted(
    entries: &mut Vec<PersistedSession>,
    current_session: &str,
    now: u64,
    ttl_ms: u64,
) {
    entries.retain(|entry| {
        let keep = now.saturating_sub(entry.saved_ms) < ttl_ms
            && Path::new(&entry.workspace).is_dir();
        if !keep && entry.session_id != current_session {
            let _ = std::fs::remove_dir_all(&entry.workspace);
        }
        keep && entry.session_id != current_session
    });
}

fn trim_persisted(entries: &mut Vec<PersistedSession>) {
    entries.sort_by_key(|entry| entry.saved_ms);
    while entries.len() > MAX_ARCHIVED {
        let evicted = entries.remove(0);
        let _ = std::fs::remove_dir_all(&evicted.workspace);
    }
}

fn persist_live(live: &Live, env: Option<&ProviderEnv>) {
    if !live.is_idle() {
        return;
    }
    let Some(WorkspaceDir::Persistent(workspace)) = live.agy.workspace.as_ref() else {
        return;
    };
    let Some(dir) = store_dir(env) else {
        return;
    };
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }

    let file = dir.join("agy-sessions.json");
    let now = now_ms();
    let ttl_ms = ARCHIVE_TTL.as_millis() as u64;

    let mut entries: Vec<PersistedSession> = std::fs::read_to_string(&file)
        .ok()
        .and_then(|raw| from_json_str(&raw).ok())
        .unwrap_or_default();

    prune_persisted(&mut entries, &live.agy.session, now, ttl_ms);
    entries.push(PersistedSession {
        session_id: live.agy.session.clone(),
        workspace: workspace.display().to_string(),
        model: live.model.clone(),
        seen: live.seen,
        hash: live.hash,
        saved_ms: now,
    });
    trim_persisted(&mut entries);
    let encoded = to_json_string_pretty(&entries);
    let _ = write_atomic(&file, encoded.as_bytes());
}

fn load_persisted(
    model: &str,
    messages: &[Message],
    env: Option<&ProviderEnv>,
) -> Option<Archived> {
    let dir = store_dir(env)?;
    let file = dir.join("agy-sessions.json");
    let entries: Vec<PersistedSession> =
        from_json_str(&std::fs::read_to_string(&file).ok()?).ok()?;
    let now = now_ms();
    let ttl_ms = ARCHIVE_TTL.as_millis() as u64;
    entries
        .into_iter()
        .filter(|entry| {
            now.saturating_sub(entry.saved_ms) < ttl_ms
                && entry.seen < messages.len()
                && Path::new(&entry.workspace).is_dir()
                && prefix_hash(&messages[..entry.seen]) == entry.hash
        })
        .max_by_key(|entry| (entry.seen, entry.model == model))
        .map(|entry| Archived {
            session_id: entry.session_id,
            workspace: WorkspaceDir::Persistent(PathBuf::from(entry.workspace)),
            model: entry.model,
            seen: entry.seen,
            hash: entry.hash,
            used: Instant::now(),
        })
}

fn session_workspace(env: Option<&ProviderEnv>) -> io::Result<WorkspaceDir> {
    if let Some(dir) = store_dir(env) {
        let path = dir.join("agy-workspaces").join(jsrt::random::random_hex(8));
        std::fs::create_dir_all(&path)?;
        return Ok(WorkspaceDir::Persistent(path));
    }
    Ok(WorkspaceDir::Temp(TempDir::new_in(&jsrt::fs::temp_dir())?))
}

impl Pool {
    fn archive(&mut self, mut live: Live) {
        if live.agy.held.is_some() || live.agy.turn.is_some() || live.agy.session.is_empty() {
            return;
        }
        let Some(workspace) = live.agy.workspace.take() else {
            return;
        };
        self.archived.push(Archived {
            session_id: std::mem::take(&mut live.agy.session),
            workspace,
            model: live.model,
            seen: live.seen,
            hash: live.hash,
            used: live.used,
        });
        while self.archived.len() > MAX_ARCHIVED {
            let oldest = (0..self.archived.len())
                .min_by_key(|&idx| self.archived[idx].used)
                .expect("non-empty");
            self.archived.swap_remove(oldest);
        }
    }
}

/// The relay agy runs as its `ultron` config server; it reaches the lane bridge named in its
/// environment.
const RELAY: &str = include_str!("relay.py");
/// Negative `timeoutSeconds` disables agy's MCP connect and per-tool-call timeouts (`docs/mcp.md`),
/// so long `rlm` cells never get cancelled by agy.
const RELAY_TIMEOUT_SECONDS: i64 = -1;

/// Session mode is the default; `ULTRON_AGY_SESSIONS=0` turns it off. It needs Ultron's relay
/// entry in agy's config, which this writes (leaving every other entry alone); when it cannot,
/// agy runs per model call.
pub(super) fn enabled(env: Option<&ProviderEnv>) -> bool {
    let var = |key: &str| {
        env.and_then(|map| map.get(key).cloned())
            .or_else(|| std::env::var(key).ok())
    };
    if var("ULTRON_AGY_SESSIONS").as_deref() == Some("0") {
        return false;
    }
    let config = Path::new(&var("HOME").unwrap_or_default()).join(".gemini/config");
    let stamp = fs_stamp(&config.join("mcp_config.json"));
    static INSTALLED: OnceLock<RelayCache> = OnceLock::new();
    let cache = INSTALLED.get_or_init(|| Mutex::new(HashMap::new()));
    if stamp.is_some() && jsrt::sync::lock(cache).get(&config).copied().flatten() == stamp {
        return true;
    }
    match install_relay(&config, &var("PATH").unwrap_or_default()) {
        Ok(()) => {
            let new_stamp = fs_stamp(&config.join("mcp_config.json"));
            jsrt::sync::lock(cache).insert(config, new_stamp);
            true
        }
        Err(error) => {
            jsrt::sync::lock(cache).remove(&config);
            static WARNED: Once = Once::new();
            WARNED.call_once(|| {
                eprintln!("agy session mode is off ({error}); starting agy per model call");
            });
            false
        }
    }
}

type FileStamp = (std::time::SystemTime, u64);
type RelayCache = Mutex<HashMap<PathBuf, Option<FileStamp>>>;

fn fs_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// Ensures `~/.gemini/config/ultron-mcp-relay.py` and the `ultron` entry of
/// `~/.gemini/config/mcp_config.json` are installed for both `agy acp` session mode and
/// `ultron agy`.
pub fn ensure_relay(home: &Path, path: &str) -> io::Result<()> {
    install_relay(&home.join(".gemini/config"), path)
}

/// Path of the PID-keyed launch record that `ultron-mcp-relay.py` checks when
/// `ULTRON_AGY_MCP_EXEC` is absent.
pub fn agy_session_record_path(home: &Path, pid: u32) -> PathBuf {
    home.join(".gemini/config/ultron-agy-sessions")
        .join(format!("{pid}.json"))
}

fn relay_entry(python: PathBuf, script: &Path) -> JsonValue {
    json_object([
        ("disabled", JsonValue::Bool(false)),
        ("command", JsonValue::String(python.display().to_string())),
        (
            "args",
            JsonValue::Array(vec![JsonValue::String(script.display().to_string())]),
        ),
        ("timeoutSeconds", JsonValue::from(RELAY_TIMEOUT_SECONDS)),
        (
            "tools",
            json_object([(
                "rlm",
                json_object([
                    ("eager", JsonValue::Bool(true)),
                    ("background", JsonValue::String("off".into())),
                ]),
            )]),
        ),
    ])
}

fn load_mcp_config(file: &Path) -> io::Result<JsonValue> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(JsonValue::Object(JsonMap::new()));
        }
        Err(error) => return Err(error),
    };
    if text.trim().is_empty() {
        return Ok(JsonValue::Object(JsonMap::new()));
    }
    parse(&text)
        .map_err(|err| io::Error::other(format!("{} is not valid JSON: {err}", file.display())))
}

fn upsert_ultron_entry(file: &Path, settings: &mut JsonValue, entry: JsonValue) -> io::Result<()> {
    let root = settings
        .as_object_mut()
        .ok_or_else(|| io::Error::other(format!("{} is not a JSON object", file.display())))?;
    if !root.contains_key("mcpServers") {
        root.insert("mcpServers".into(), JsonValue::Object(JsonMap::new()));
    }
    let servers = root
        .get_mut("mcpServers")
        .and_then(JsonValue::as_object_mut)
        .ok_or_else(|| {
            io::Error::other(format!("mcpServers in {} is not an object", file.display()))
        })?;
    if servers.get("ultron") != Some(&entry) {
        servers.insert("ultron".into(), entry);
        let mut bytes = stringify_pretty(settings).into_bytes();
        bytes.push(b'\n');
        write_atomic(file, &bytes)?;
    }
    Ok(())
}

/// Writes the relay script and the `ultron` entry of `mcp_config.json` when they differ from
/// what Ultron needs.
fn install_relay(config: &Path, path: &str) -> io::Result<()> {
    let python = jsrt::process::which("python3", path)
        .ok_or_else(|| io::Error::other("python3 is not on PATH"))?;
    std::fs::create_dir_all(config)?;
    let script = config.join("ultron-mcp-relay.py");
    if std::fs::read_to_string(&script).ok().as_deref() != Some(RELAY) {
        write_atomic(&script, RELAY.as_bytes())?;
    }
    let file = config.join("mcp_config.json");
    let mut settings = load_mcp_config(&file)?;
    upsert_ultron_entry(&file, &mut settings, relay_entry(python, &script))
}

fn write_atomic(target: &Path, bytes: &[u8]) -> io::Result<()> {
    jsrt::fs::atomic_write(target, bytes)
}

fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let reg = Registry::default();
        let reaper_reg = Arc::clone(&reg);
        let _ = std::thread::Builder::new()
            .name("agy-reaper".into())
            .spawn(move || reap_loop(reaper_reg));
        reg
    })
}

fn reap_loop(registry: Registry) {
    loop {
        std::thread::sleep(Duration::from_secs(30));
        let mut pool = jsrt::sync::lock(&registry);
        let mut idx = 0;
        while idx < pool.live.len() {
            let elapsed = pool.live[idx].used.elapsed();
            if pool.live[idx].is_idle() && elapsed >= IDLE {
                let evicted = pool.live.swap_remove(idx);
                pool.archive(evicted);
            } else if !pool.live[idx].is_idle() && elapsed >= STALE_HELD {
                let _dropped = pool.live.swap_remove(idx);
            } else {
                idx += 1;
            }
        }
        pool.archived.retain(|entry| entry.used.elapsed() < ARCHIVE_TTL);
    }
}

/// Sends `session/cancel` and waits briefly before dropping `live` if the driving future is
/// cancelled mid-turn.
struct CancelGuard(Option<Live>);

fn send_cancel(mut live: Live) {
    let params = json_object([("sessionId", JsonValue::String(live.agy.session.clone()))]);
    let cancel = json_object([
        ("jsonrpc", JsonValue::String("2.0".into())),
        ("method", JsonValue::String("session/cancel".into())),
        ("params", params),
    ]);
    match live.agy.send(cancel) {
        Ok(()) => {
            let _ = live.agy.watched.wait_timeout(CANCEL_GRACE);
        }
        Err(error) => eprintln!("agy session/cancel: {error}"),
    }
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        let Some(live) = self.0.take() else {
            return;
        };
        let _ = std::thread::Builder::new()
            .name("agy-cancel".into())
            .spawn(move || send_cancel(live));
    }
}

/// Runs one model call. The session is out of the registry meanwhile, so no two calls drive one
/// agy.
pub(super) async fn submit(
    model: Model,
    context: TranscriptContext,
    env: Option<ProviderEnv>,
    reasoning: Option<String>,
    deltas: Sender<AgyDelta>,
) -> Outcome {
    let reg = registry();
    let messages = &context.messages;
    let (slot, archived) = take(reg, &model.id, messages, env.as_ref());
    let mut guard = CancelGuard(slot);
    let outcome = serve(
        &mut guard.0,
        archived,
        &model,
        messages,
        env.as_ref(),
        reasoning.as_deref(),
        &deltas,
    )
    .await;
    let finished = guard.0.take();
    if outcome.is_ok()
        && let Some(mut live) = finished
    {
        live.used = Instant::now();
        persist_live(&live, env.as_ref());
        let mut pool = jsrt::sync::lock(reg);
        pool.live.push(live);
        while pool.live.len() > MAX_LIVE {
            let oldest = (0..pool.live.len())
                .min_by_key(|&idx| pool.live[idx].used)
                .expect("non-empty");
            let evicted = pool.live.swap_remove(oldest);
            pool.archive(evicted);
        }
    }
    outcome
}

fn take(
    registry: &Registry,
    model: &str,
    messages: &[Message],
    env: Option<&ProviderEnv>,
) -> (Option<Live>, Option<Archived>) {
    let mut pool = jsrt::sync::lock(registry);
    if let Some(index) = (0..pool.live.len())
        .filter(|&idx| {
            let live = &pool.live[idx];
            live.seen < messages.len() && prefix_hash(&messages[..live.seen]) == live.hash
        })
        .max_by_key(|&idx| (pool.live[idx].seen, pool.live[idx].model == model))
    {
        return (Some(pool.live.swap_remove(index)), None);
    }
    let archived = (0..pool.archived.len())
        .filter(|&idx| {
            let entry = &pool.archived[idx];
            entry.seen < messages.len() && prefix_hash(&messages[..entry.seen]) == entry.hash
        })
        .max_by_key(|&idx| (pool.archived[idx].seen, pool.archived[idx].model == model))
        .map(|index| pool.archived.swap_remove(index));
    drop(pool);
    (None, archived.or_else(|| load_persisted(model, messages, env)))
}

async fn try_continue_live(
    slot: &mut Option<Live>,
    model: &Model,
    messages: &[Message],
    deltas: &Sender<AgyDelta>,
) -> Option<Outcome> {
    let live = slot.as_mut()?;
    let step = continuation(live, messages)?;
    if live.model != model.id && matches!(step, Step::Prompt(_)) {
        if let Err(error) = live.agy.set_model(&model.id).await {
            eprintln!("agy session/set_model failed, replaying to a fresh agy: {error}");
            return None;
        }
        live.model = model.id.clone();
    }
    let answered = matches!(step, Step::Answer(_));
    match live.agy.advance(step, Some(deltas)).await {
        Ok(done) => {
            live.seen = messages.len();
            live.hash = prefix_hash(messages);
            Some(Ok(done))
        }
        Err(error) if answered => Some(Err(slot.take().expect("matched").agy.failed(error).await)),
        Err(error) => {
            eprintln!("agy session ended, replaying the transcript to a fresh agy: {error}");
            None
        }
    }
}

async fn try_resume_archived(
    slot: &mut Option<Live>,
    archived: Archived,
    model: &Model,
    messages: &[Message],
    env: Option<&ProviderEnv>,
    reasoning: Option<&str>,
    deltas: &Sender<AgyDelta>,
) -> Option<Outcome> {
    let delta = &messages[archived.seen..];
    let prompt = delta_prompt_after_assistant(delta)?;
    let agy = match Agy::resume(
        model,
        messages,
        env,
        reasoning,
        archived.session_id,
        archived.workspace,
    )
    .await
    {
        Ok(agy) => agy,
        Err(error) => {
            eprintln!("agy session/load failed, replaying to a fresh agy: {error}");
            return None;
        }
    };
    let live = slot.insert(Live {
        agy,
        model: model.id.clone(),
        seen: messages.len(),
        hash: prefix_hash(messages),
        used: Instant::now(),
    });
    match live.agy.advance(Step::Prompt(prompt), Some(deltas)).await {
        Ok(done) => Some(Ok(done)),
        Err(error) => {
            eprintln!("agy resumed session failed, replaying to a fresh agy: {error}");
            None
        }
    }
}

async fn serve(
    slot: &mut Option<Live>,
    archived: Option<Archived>,
    model: &Model,
    messages: &[Message],
    env: Option<&ProviderEnv>,
    reasoning: Option<&str>,
    deltas: &Sender<AgyDelta>,
) -> Outcome {
    if let Some(outcome) = try_continue_live(slot, model, messages, deltas).await {
        return outcome;
    }
    if let Some(archived) = archived
        && let Some(outcome) =
            try_resume_archived(slot, archived, model, messages, env, reasoning, deltas).await
    {
        return outcome;
    }
    *slot = None;
    let workspace = session_workspace(env)?;
    let (agy, step) = Agy::start_in(model, messages, env, reasoning, true, workspace).await?;
    let live = slot.insert(Live {
        agy,
        model: model.id.clone(),
        seen: messages.len(),
        hash: prefix_hash(messages),
        used: Instant::now(),
    });
    match live.agy.advance(step, Some(deltas)).await {
        Ok(done) => Ok(done),
        Err(error) => Err(slot.take().expect("just inserted").agy.failed(error).await),
    }
}

pub(super) fn answer_held_call(id: &str, delta: &[Message]) -> Option<Step> {
    let [Message::Assistant(call), Message::ToolResult(result), trailing @ ..] = delta else {
        return None;
    };
    let matches_call = result.tool_call_id == id
        && call
            .content
            .iter()
            .any(|block| matches!(block, AssistantContent::ToolCall(tool) if tool.id == id));
    if !matches_call
        || !trailing
            .iter()
            .all(|msg| matches!(msg, Message::User(_) | Message::System(_)))
    {
        return None;
    }
    Some(Step::Answer(tool_result(result, trailing)))
}

fn delta_prompt_after_assistant(delta: &[Message]) -> Option<Vec<JsonValue>> {
    let start = delta
        .iter()
        .take_while(|msg| matches!(msg, Message::Assistant(_)))
        .count();
    (start < delta.len())
        .then(|| delta_prompt(&delta[start..]))
        .flatten()
}

/// The step that feeds agy the messages after those it has seen, if they continue its session:
/// the result of its held tool call, or new messages after its finished turn.
fn continuation(live: &mut Live, messages: &[Message]) -> Option<Step> {
    if live.agy.watched.ended() {
        return None;
    }
    let delta = &messages[live.seen..];
    if let Some((id, reply)) = &live.agy.held {
        return (!reply.is_closed())
            .then(|| answer_held_call(id, delta))
            .flatten();
    }
    if live.agy.turn.is_some() {
        return None;
    }
    delta_prompt_after_assistant(delta).map(Step::Prompt)
}

/// What identifies a transcript prefix. Assistant and tool messages count by role, content and
/// call id only, since Ultron annotates stored messages (usage, timestamps) after agy produced
/// them.
fn prefix_hash(messages: &[Message]) -> u64 {
    let mut hasher = DefaultHasher::new();
    for message in messages {
        let value = message.to_json();
        let key = match message {
            Message::System(_) => value,
            _ => JsonValue::Array(vec![
                value.get("role").cloned().unwrap_or(JsonValue::Null),
                value.get("content").cloned().unwrap_or(JsonValue::Null),
                value.get("toolCallId").cloned().unwrap_or(JsonValue::Null),
            ]),
        };
        stringify_exact(&key).hash(&mut hasher);
    }
    hasher.finish()
}
