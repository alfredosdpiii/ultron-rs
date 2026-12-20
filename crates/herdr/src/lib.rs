//! Ultron in herdr's agents panel (herdr 0.9.5's socket API; herdr-gpui is a client of the same
//! daemon, so this one integration shows in both). Inside a herdr pane the environment has
//! `HERDR_ENV=1`, `HERDR_SOCKET_PATH` (a unix socket) and `HERDR_PANE_ID`; a client writes one
//! JSON line `{"id", "method", "params"}` per connection and reads one reply line, whose content
//! it ignores.
//!
//! [`detect`] reads the injected environment (never the process's own) and the `herdr` setting. A
//! [`Reporter`] owns one background thread: callers only update a small queue (never blocking on
//! the socket, so nothing on a paint path waits for herdr), where the latest state wins, metadata
//! is sent at most once a [`METADATA_INTERVAL`] and only when it changed, and an idle or blocked
//! state is held for [`SETTLE`] so a run that continues at once (an auto-nudge, a keep-going
//! continuation) stays `working`. Every error is silent (logged once to stderr under
//! `ULTRON_DEBUG_INTERNAL=1`); every request has an [`IO_TIMEOUT`] write and read timeout and a
//! monotonic `seq`.
//! Dropping the reporter (or [`Reporter::release`], or [`release_active`] from a signal handler)
//! sends the pending state at once and then `pane.release_agent`, waiting at most
//! [`RELEASE_WAIT`].

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ultron_json::{JsonMap, JsonValue, stringify_exact};

pub const ULTRON_HERDR_ENV: &str = "ULTRON_HERDR";

pub const SOURCE: &str = "ultron";
pub const AGENT: &str = "ultron";
pub const IO_TIMEOUT: Duration = Duration::from_millis(500);
/// How long an idle or blocked state waits for a newer one before it is sent.
pub const SETTLE: Duration = Duration::from_millis(300);
/// Metadata is sent at most this often.
pub const METADATA_INTERVAL: Duration = Duration::from_secs(1);
/// How long a release waits for the reporter thread to send it.
pub const RELEASE_WAIT: Duration = Duration::from_millis(1_500);
/// herdr's limit on metadata tokens.
pub const MAX_TOKENS: usize = 16;

/// The herdr pane this process runs in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pane {
    pub socket: PathBuf,
    pub pane_id: String,
    /// `ULTRON_DEBUG_INTERNAL=1`: the first error is written to stderr.
    pub debug: bool,
}

/// `ULTRON_HERDR` turns the integration off with `0`, `false`, `off` or `no`.
pub fn disabled_by_env(value: Option<&str>) -> bool {
    value.is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        )
    })
}

/// The pane to report to, from the injected environment and the `herdr` setting (`false` turns it
/// off): `None` outside herdr, when turned off, and inside an Ultron kernel (a cell's `ultron -p`
/// must not take over the pane of the session that runs it).
pub fn detect(var: &dyn Fn(&str) -> Option<String>, setting: Option<&JsonValue>) -> Option<Pane> {
    if setting == Some(&JsonValue::Bool(false))
        || disabled_by_env(var(ULTRON_HERDR_ENV).as_deref())
    {
        return None;
    }
    if kernel::env::inside_kernel(var) {
        return None;
    }
    if var("HERDR_ENV").as_deref().map(str::trim) != Some("1") {
        return None;
    }

    let socket = var("HERDR_SOCKET_PATH").filter(|val| !val.trim().is_empty())?;
    let pane_id = var("HERDR_PANE_ID").filter(|val| !val.trim().is_empty())?;

    Some(Pane {
        socket: PathBuf::from(socket),
        pane_id,
        debug: var(config::env::DEBUG_INTERNAL_ENV).as_deref() == Some("1"),
    })
}

/// The herdr-core (`hc`) terminal this process runs in (OSC 7501 status reporting).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoreTerminal {
    pub terminal_id: String,
    pub socket: PathBuf,
    pub debug: bool,
}

/// Either legacy `herdr` (0.9.5 unix socket API) or `herdr-core` (`hc`, OSC 7501).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Legacy(Pane),
    Core(CoreTerminal),
}

/// `herdr-core` (`hc`) terminal from `HC_TERMINAL_ID` and `HC_TERMINAL_SOCKET`.
pub fn detect_core(
    var: &dyn Fn(&str) -> Option<String>,
    setting: Option<&JsonValue>,
) -> Option<CoreTerminal> {
    if setting == Some(&JsonValue::Bool(false))
        || disabled_by_env(var(ULTRON_HERDR_ENV).as_deref())
    {
        return None;
    }
    if kernel::env::inside_kernel(var) {
        return None;
    }

    let terminal_id = var("HC_TERMINAL_ID").filter(|val| !val.trim().is_empty())?;
    let socket = var("HC_TERMINAL_SOCKET").filter(|val| !val.trim().is_empty())?;

    Some(CoreTerminal {
        terminal_id,
        socket: PathBuf::from(socket),
        debug: var(config::env::DEBUG_INTERNAL_ENV).as_deref() == Some("1"),
    })
}

/// Detects either legacy `herdr` or `herdr-core` (`hc`).
pub fn detect_any(
    var: &dyn Fn(&str) -> Option<String>,
    setting: Option<&JsonValue>,
) -> Option<Target> {
    if let Some(pane) = detect(var, setting) {
        return Some(Target::Legacy(pane));
    }
    detect_core(var, setting).map(Target::Core)
}

/// System-prompt guidance when running inside `herdr-core` (`hc` + `herdr-app`).
pub fn session_note(var: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    if disabled_by_env(var(ULTRON_HERDR_ENV).as_deref()) {
        return None;
    }

    let terminal_id = var("HC_TERMINAL_ID").filter(|val| !val.trim().is_empty())?;
    let socket = var("HC_TERMINAL_SOCKET").filter(|val| !val.trim().is_empty())?;

    const GUIDANCE: &str = concat!(
        "- `herdr-core` (CLI: `hc` or `herdr-core`) manages persistent terminals, ",
        "background jobs, child agents, and remote machines; run `hc --skill` ",
        "(or `herdr-core --skill`) for the full manual.\n",
        "- `herdr-app` drives the user's Herdr window (spaces, tabs, panes); ",
        "run `herdr-app --skill` for its commands.\n",
        "- For slow commands or delegated interactive agents the user may watch or take over, ",
        "prefer `hc run --bg --name <name> ...` with `hc wait` / `hc read` instead of blocking ",
        "your shell. Never run `hc server stop` or restart the user's core unless asked.",
    );

    Some(format!(
        "You are running inside herdr-core (terminal {terminal_id}, socket {socket}).\n{GUIDANCE}"
    ))
}

/// `PaneAgentState` / OSC 7501 states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
    Unknown,
}

impl State {
    /// Legacy `herdr 0.9.5` state wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            State::Idle | State::Done | State::Error => "idle",
            State::Working => "working",
            State::Blocked => "blocked",
            State::Unknown => "unknown",
        }
    }

    /// OSC 7501 (`herdr-core`) state wire name.
    pub fn osc_str(self) -> &'static str {
        match self {
            State::Idle | State::Unknown => "idle",
            State::Working => "working",
            State::Done => "done",
            State::Blocked => "blocked",
            State::Error => "error",
        }
    }
}

/// OSC 7501 `kind` for `blocked` states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockKind {
    Permission,
    Question,
    Auth,
}

impl BlockKind {
    pub fn as_str(self) -> &'static str {
        match self {
            BlockKind::Permission => "permission",
            BlockKind::Question => "question",
            BlockKind::Auth => "auth",
        }
    }
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(input.len().div_ceil(3) * 4);

    for chunk in input.chunks(3) {
        let byte0 = chunk[0];
        let byte1 = *chunk.get(1).unwrap_or(&0);
        let byte2 = *chunk.get(2).unwrap_or(&0);

        encoded.push(TABLE[(byte0 >> 2) as usize] as char);
        encoded.push(TABLE[(((byte0 & 0x03) << 4) | (byte1 >> 4)) as usize] as char);

        if chunk.len() > 1 {
            encoded.push(TABLE[(((byte1 & 0x0f) << 2) | (byte2 >> 6)) as usize] as char);
        } else {
            encoded.push('=');
        }

        if chunk.len() > 2 {
            encoded.push(TABLE[(byte2 & 0x3f) as usize] as char);
        } else {
            encoded.push('=');
        }
    }

    encoded
}

/// Formats one OSC 7501 Program Status Protocol sequence (`ESC ] 7501 ; ... ESC \`).
pub fn osc_7501(
    state: State,
    kind: Option<BlockKind>,
    app: Option<&str>,
    title: Option<&str>,
    msg: Option<&str>,
) -> String {
    osc_7501_inner(None, state, kind, app, title, msg)
}

/// Formats a keyed OSC 7501 sub-task record (`id=<id>`) for concurrent subagents or background
/// jobs.
pub fn osc_7501_task(
    id: &str,
    state: State,
    kind: Option<BlockKind>,
    app: Option<&str>,
    title: Option<&str>,
    msg: Option<&str>,
) -> String {
    osc_7501_inner(Some(id), state, kind, app, title, msg)
}

fn osc_7501_inner(
    id: Option<&str>,
    state: State,
    kind: Option<BlockKind>,
    app: Option<&str>,
    title: Option<&str>,
    msg: Option<&str>,
) -> String {
    let mut parts = vec![format!("state={}", state.osc_str())];

    if let Some(task_id) = id.map(str::trim).filter(|val| !val.is_empty()) {
        parts.push(format!("id={task_id}"));
    }
    if state == State::Blocked
        && let Some(block_kind) = kind
    {
        parts.push(format!("kind={}", block_kind.as_str()));
    }
    if let Some(app_name) = app.filter(|val| !val.is_empty()) {
        parts.push(format!("app={app_name}"));
    }
    if let Some(clean_title) = title.map(str::trim).filter(|val| !val.is_empty()) {
        parts.push(format!(
            "title={}",
            base64_encode(clip(clean_title).as_bytes())
        ));
    }
    if let Some(clean_msg) = msg.map(str::trim).filter(|val| !val.is_empty()) {
        parts.push(format!("msg={}", base64_encode(clip(clean_msg).as_bytes())));
    }

    format!("\x1b]7501;{}\x1b\\", parts.join(":"))
}

/// Clears the terminal's OSC 7501 status on exit.
pub fn osc_7501_clear() -> &'static str {
    "\x1b]7501;state=clear\x1b\\"
}

/// Clears one keyed OSC 7501 sub-task record.
pub fn osc_7501_clear_task(id: &str) -> String {
    format!("\x1b]7501;state=clear:id={}\x1b\\", id.trim())
}

/// The agent session a pane shows (and resumes after a herdr restart).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Session {
    pub id: String,
    pub path: Option<String>,
    /// The first element is a plain command name.
    pub resume_argv: Option<Vec<String>>,
    /// `session_start_source` (`startup`, `resume`, `clear`, ...).
    pub start_source: Option<String>,
}

/// `pane.report_metadata` fields Ultron sets.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Metadata {
    pub display_agent: Option<String>,
    pub title: Option<String>,
    /// At most [`MAX_TOKENS`], keys `^[A-Za-z0-9_-]{1,32}$` (others are dropped).
    pub tokens: BTreeMap<String, String>,
}

/// Whether herdr accepts a metadata token key.
pub fn valid_token_key(key: &str) -> bool {
    (1..=32).contains(&key.len())
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

impl Metadata {
    fn sanitized(mut self) -> Metadata {
        self.tokens.retain(|key, _| valid_token_key(key));
        while self.tokens.len() > MAX_TOKENS {
            let last = self.tokens.keys().next_back().cloned().expect("non-empty");
            self.tokens.remove(&last);
        }
        self
    }
}

/// The longest message or title herdr is sent.
pub const MAX_TEXT: usize = 200;

/// `text` trimmed, cut at [`MAX_TEXT`] characters with an ellipsis.
pub fn clip(text: &str) -> String {
    let trimmed = text.trim();
    match trimmed.char_indices().nth(MAX_TEXT) {
        Some((cut, _)) => format!("{}…", &trimmed[..cut]),
        None => trimmed.to_string(),
    }
}

/// The question a run's final answer ends with, clipped, when it [asks one](ends_with_question):
/// the `blocked` state's message.
pub fn question(final_text: &str) -> Option<String> {
    ends_with_question(final_text).then(|| {
        let paragraph = final_text.trim().rsplit("\n\n").next().unwrap_or_default();
        clip(paragraph)
    })
}

/// Whether a run's final answer asks the user something: its last paragraph ends with a question
/// mark (after closing emphasis, quotes and brackets).
pub fn ends_with_question(text: &str) -> bool {
    let trimmed = text.trim();
    let paragraph = trimmed.rsplit("\n\n").next().unwrap_or(trimmed);
    let stripped = paragraph.trim_end_matches(|ch: char| {
        ch.is_whitespace()
            || matches!(
                ch,
                '*' | '_' | '`' | ')' | ']' | '"' | '\'' | '\u{201d}' | '\u{2019}' | '\u{bb}'
            )
    });
    stripped.ends_with('?') || stripped.ends_with('\u{ff1f}')
}

/// Whether a failed run needs the user: an auth, model or usage-limit error.
pub fn needs_user(error: &str) -> bool {
    const MARKERS: [&str; 24] = [
        "api key",
        "api_key",
        "apikey",
        "unauthorized",
        "401",
        "403",
        "forbidden",
        "authentication",
        "not logged in",
        "log in",
        "login",
        "credential",
        "oauth",
        "no model",
        "model not found",
        "unknown model",
        "not a model",
        "usage limit",
        "rate limit",
        "limit reached",
        "quota",
        "insufficient",
        "billing",
        "429",
    ];
    let lower = error.to_lowercase();
    MARKERS.iter().any(|marker| lower.contains(marker))
}

/// Where requests go.
pub trait Transport: Send + 'static {
    /// Send one request line (without its newline); `Err` when it could not be delivered.
    fn send(&mut self, line: &str) -> Result<(), String>;
}

/// herdr's unix socket: one connection per request, [`IO_TIMEOUT`] to write it and to read the
/// reply line.
pub struct SocketTransport {
    pub path: PathBuf,
}

/// A connection to a unix socket whose writes and reads each give up after [`IO_TIMEOUT`].
pub fn connect(path: &Path) -> std::io::Result<UnixStream> {
    let stream = UnixStream::connect(path)?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    Ok(stream)
}

fn drain_reply_line(stream: &mut UnixStream) {
    let mut reply = [0u8; 4096];
    let mut total_read = 0;

    while total_read < reply.len() {
        let Ok(bytes_read) = stream.read(&mut reply[total_read..]) else {
            break;
        };
        if bytes_read == 0 {
            break;
        }
        total_read += bytes_read;
        if reply[..total_read].contains(&b'\n') {
            break;
        }
    }
}

impl Transport for SocketTransport {
    fn send(&mut self, line: &str) -> Result<(), String> {
        let mut stream =
            connect(&self.path).map_err(|err| format!("{}: {err}", self.path.display()))?;
        stream
            .write_all(format!("{line}\n").as_bytes())
            .map_err(|err| err.to_string())?;
        drain_reply_line(&mut stream);
        Ok(())
    }
}

/// Writes OSC 7501 sequences directly to `/dev/tty`.
pub struct TtyOscTransport;

impl Transport for TtyOscTransport {
    fn send(&mut self, seq: &str) -> Result<(), String> {
        let mut tty = std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/tty")
            .map_err(|err| format!("/dev/tty: {err}"))?;
        tty.write_all(seq.as_bytes())
            .map_err(|err| err.to_string())?;
        tty.flush().map_err(|err| err.to_string())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Protocol {
    LegacySocket,
    Osc7501,
}

#[derive(Default)]
struct Queue {
    session: Option<Session>,
    session_dirty: bool,
    /// The pending state, optional block kind, message, and when it was set.
    state: Option<(State, Option<BlockKind>, Option<String>, Instant)>,
    /// Keyed OSC 7501 sub-task sequences queued for immediate emission.
    task_events: VecDeque<String>,
    metadata: Option<Metadata>,
    sent_metadata: Option<Metadata>,
    metadata_at: Option<Instant>,
    releasing: bool,
    released: bool,
    seq: u64,
    logged: bool,
}

struct Shared {
    pane_id: String,
    agent: String,
    protocol: Protocol,
    debug: bool,
    queue: Mutex<Queue>,
    wake: Condvar,
    done: Mutex<bool>,
    done_wake: Condvar,
}

fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos() as u64)
}

/// `<source>:<ms>:<6 digits>`.
fn request_id(seq: u64) -> String {
    let millis = now_ns() / 1_000_000;
    let mix = seq ^ u64::from(std::process::id()).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    format!("{SOURCE}:{millis}:{:06}", mix % 1_000_000)
}

enum Next {
    Send(String),
    Wait(Option<Duration>),
    Exit,
}

impl Shared {
    fn request(&self, queue: &mut Queue, method: &str, mut params: JsonMap) -> String {
        queue.seq = (queue.seq + 1).max(now_ns());
        params.insert("seq".into(), queue.seq.into());

        let mut head = JsonMap::new();
        head.insert("pane_id".into(), self.pane_id.clone().into());
        head.insert("source".into(), SOURCE.into());
        head.insert("agent".into(), self.agent.clone().into());
        for (key, value) in params {
            head.insert(key, value);
        }

        let mut envelope = JsonMap::new();
        envelope.insert("id".into(), request_id(queue.seq).into());
        envelope.insert("method".into(), method.into());
        envelope.insert("params".into(), JsonValue::Object(head));
        stringify_exact(&JsonValue::Object(envelope))
    }

    fn session_fields(queue: &Queue, params: &mut JsonMap) {
        let Some(session) = &queue.session else {
            return;
        };
        params.insert("agent_session_id".into(), session.id.clone().into());
        if let Some(path) = &session.path {
            params.insert("agent_session_path".into(), path.clone().into());
        }
        if let Some(argv) = &session.resume_argv {
            let items: Vec<JsonValue> = argv.iter().cloned().map(JsonValue::from).collect();
            params.insert("resume_argv".into(), JsonValue::Array(items));
        }
    }

    fn state_request(&self, queue: &mut Queue) -> String {
        let (state, kind, message, _) = queue.state.take().expect("pending state");
        if self.protocol == Protocol::Osc7501 {
            let title = queue
                .metadata
                .as_ref()
                .or(queue.sent_metadata.as_ref())
                .and_then(|meta| meta.title.as_deref());
            return osc_7501(state, kind, Some(&self.agent), title, message.as_deref());
        }

        let mut params = JsonMap::new();
        params.insert("state".into(), state.as_str().into());
        if let Some(text) = message {
            params.insert("message".into(), text.into());
        }
        Self::session_fields(queue, &mut params);
        self.request(queue, "pane.report_agent", params)
    }

    fn next(&self, queue: &mut Queue, now: Instant) -> Next {
        if queue.releasing {
            return self.next_releasing(queue);
        }
        if let Some(seq) = queue.task_events.pop_front() {
            return Next::Send(seq);
        }
        if let Some(next) = self.next_session_dirty(queue) {
            return next;
        }

        let mut wait: Option<Duration> = None;
        if let Some(next) = self.next_state(queue, now, &mut wait) {
            return next;
        }
        if let Some(next) = self.next_metadata(queue, now, &mut wait) {
            return next;
        }
        Next::Wait(wait)
    }

    fn next_releasing(&self, queue: &mut Queue) -> Next {
        if queue.state.is_some() {
            return Next::Send(self.state_request(queue));
        }
        if queue.released {
            return Next::Exit;
        }

        queue.released = true;
        if self.protocol == Protocol::Osc7501 {
            return Next::Send(osc_7501_clear().to_string());
        }
        Next::Send(self.request(queue, "pane.release_agent", JsonMap::new()))
    }

    fn next_session_dirty(&self, queue: &mut Queue) -> Option<Next> {
        if !queue.session_dirty {
            return None;
        }
        queue.session_dirty = false;
        if self.protocol != Protocol::LegacySocket {
            return None;
        }

        let mut params = JsonMap::new();
        Self::session_fields(queue, &mut params);
        if let Some(source) = queue
            .session
            .as_ref()
            .and_then(|sess| sess.start_source.clone())
        {
            params.insert("session_start_source".into(), source.into());
        }
        Some(Next::Send(self.request(
            queue,
            "pane.report_agent_session",
            params,
        )))
    }

    fn next_state(&self, queue: &mut Queue, now: Instant, wait: &mut Option<Duration>) -> Option<Next> {
        let (state, _, _, queued_at) = queue.state.as_ref()?;
        let ready_at = if *state == State::Working {
            *queued_at
        } else {
            *queued_at + SETTLE
        };
        if now >= ready_at {
            return Some(Next::Send(self.state_request(queue)));
        }
        *wait = Some(ready_at - now);
        None
    }

    fn next_metadata(
        &self,
        queue: &mut Queue,
        now: Instant,
        wait: &mut Option<Duration>,
    ) -> Option<Next> {
        queue.metadata.as_ref()?;
        if self.protocol == Protocol::Osc7501 {
            queue.sent_metadata = queue.metadata.take();
            return None;
        }

        let ready_at = queue
            .metadata_at
            .map_or(now, |sent_at| sent_at + METADATA_INTERVAL);
        if now < ready_at {
            let remaining = ready_at - now;
            *wait = Some(wait.map_or(remaining, |current| current.min(remaining)));
            return None;
        }

        let metadata = queue.metadata.take()?;
        let params = metadata_params(queue.sent_metadata.as_ref(), &metadata)?;
        queue.metadata_at = Some(now);
        queue.sent_metadata = Some(metadata);
        Some(Next::Send(self.request(queue, "pane.report_metadata", params)))
    }
}

/// The fields of a metadata report from what was sent last; `None` when nothing changed.
fn metadata_params(sent: Option<&Metadata>, now: &Metadata) -> Option<JsonMap> {
    let empty = Metadata::default();
    let previous = sent.unwrap_or(&empty);
    if previous == now {
        return None;
    }

    let mut params = JsonMap::new();
    insert_metadata_field(
        &mut params,
        "display_agent",
        "clear_display_agent",
        &previous.display_agent,
        &now.display_agent,
    );
    insert_metadata_field(
        &mut params,
        "title",
        "clear_title",
        &previous.title,
        &now.title,
    );

    let tokens = diff_metadata_tokens(previous, now);
    if !tokens.is_empty() {
        params.insert("tokens".into(), JsonValue::Object(tokens));
    }
    Some(params)
}

fn insert_metadata_field(
    params: &mut JsonMap,
    key: &str,
    clear_key: &str,
    sent: &Option<String>,
    now: &Option<String>,
) {
    match now {
        Some(value) => {
            params.insert(key.into(), value.clone().into());
        }
        None if sent.is_some() => {
            params.insert(clear_key.into(), true.into());
        }
        None => {}
    }
}

fn diff_metadata_tokens(sent: &Metadata, now: &Metadata) -> JsonMap {
    let mut tokens = JsonMap::new();
    for (key, value) in &now.tokens {
        tokens.insert(key.clone(), value.clone().into());
    }
    for key in sent
        .tokens
        .keys()
        .filter(|key| !now.tokens.contains_key(*key))
    {
        if tokens.len() < MAX_TOKENS {
            tokens.insert(key.clone(), JsonValue::Null);
        }
    }
    tokens
}

fn wait_on_queue<'a>(
    wake: &Condvar,
    queue: std::sync::MutexGuard<'a, Queue>,
    timeout: Option<Duration>,
) -> std::sync::MutexGuard<'a, Queue> {
    match timeout {
        None => wake.wait(queue).unwrap_or_else(PoisonError::into_inner),
        Some(remaining) => wake
            .wait_timeout(queue, remaining)
            .unwrap_or_else(PoisonError::into_inner)
            .0,
    }
}

fn next_outbound_line(shared: &Shared) -> Option<String> {
    let mut queue = jsrt::sync::lock(&shared.queue);
    loop {
        match shared.next(&mut queue, Instant::now()) {
            Next::Send(line) => return Some(line),
            Next::Exit => return None,
            Next::Wait(timeout) => queue = wait_on_queue(&shared.wake, queue, timeout),
        }
    }
}

fn run(shared: Arc<Shared>, mut transport: Box<dyn Transport>) {
    while let Some(line) = next_outbound_line(&shared) {
        if let Err(error) = transport.send(&line) {
            let mut queue = jsrt::sync::lock(&shared.queue);
            if shared.debug && !queue.logged {
                eprintln!("ultron: herdr report failed: {error}");
            }
            queue.logged = true;
        }
    }

    *jsrt::sync::lock(&shared.done) = true;
    shared.done_wake.notify_all();
}

/// The reporter of one process's agent in one pane; dropping it releases the agent.
pub struct Reporter {
    shared: Arc<Shared>,
}

static ACTIVE: Mutex<Option<Weak<Shared>>> = Mutex::new(None);

impl Reporter {
    pub fn start(pane: &Pane, agent: &str) -> Reporter {
        Reporter::with_transport(
            &pane.pane_id,
            agent,
            pane.debug,
            Box::new(SocketTransport {
                path: pane.socket.clone(),
            }),
        )
    }

    pub fn start_target(target: &Target, agent: &str) -> Reporter {
        match target {
            Target::Legacy(pane) => Reporter::start(pane, agent),
            Target::Core(core) => Reporter::with_osc_transport(
                &core.terminal_id,
                agent,
                core.debug,
                Box::new(TtyOscTransport),
            ),
        }
    }

    /// A legacy socket reporter over any transport (tests).
    pub fn with_transport(
        pane_id: &str,
        agent: &str,
        debug: bool,
        transport: Box<dyn Transport>,
    ) -> Reporter {
        Reporter::spawn(pane_id, agent, Protocol::LegacySocket, debug, transport)
    }

    /// An OSC 7501 (`herdr-core`) reporter over any transport (tests).
    pub fn with_osc_transport(
        terminal_id: &str,
        agent: &str,
        debug: bool,
        transport: Box<dyn Transport>,
    ) -> Reporter {
        Reporter::spawn(terminal_id, agent, Protocol::Osc7501, debug, transport)
    }

    fn spawn(
        pane_id: &str,
        agent: &str,
        protocol: Protocol,
        debug: bool,
        transport: Box<dyn Transport>,
    ) -> Reporter {
        let shared = Arc::new(Shared {
            pane_id: pane_id.to_string(),
            agent: agent.to_string(),
            protocol,
            debug,
            queue: Mutex::default(),
            wake: Condvar::new(),
            done: Mutex::new(false),
            done_wake: Condvar::new(),
        });

        let worker = Arc::clone(&shared);
        let spawned = std::thread::Builder::new()
            .name("herdr-reporter".into())
            .spawn(move || run(worker, transport));
        if spawned.is_err() {
            *jsrt::sync::lock(&shared.done) = true;
        }

        *jsrt::sync::lock(&ACTIVE) = Some(Arc::downgrade(&shared));
        Reporter { shared }
    }

    fn update(&self, change: impl FnOnce(&mut Queue)) {
        let mut queue = jsrt::sync::lock(&self.shared.queue);
        if queue.releasing {
            return;
        }
        change(&mut queue);
        drop(queue);
        self.shared.wake.notify_all();
    }

    /// The pane's session (sent as `pane.report_agent_session` when it changed; later state
    /// reports carry it).
    pub fn session(&self, session: Session) {
        self.update(|queue| {
            if queue.session.as_ref() != Some(&session) {
                queue.session = Some(session);
                queue.session_dirty = true;
            }
        });
    }

    /// The agent's state; replaces a state not sent yet.
    pub fn state(&self, state: State, message: Option<String>) {
        self.state_with_kind(state, None, message);
    }

    /// The agent's state with an optional OSC 7501 `kind` for `Blocked`.
    pub fn state_with_kind(&self, state: State, kind: Option<BlockKind>, message: Option<String>) {
        self.update(|queue| queue.state = Some((state, kind, message, Instant::now())));
    }

    /// Reports a keyed OSC 7501 sub-task state (no-op on legacy `herdr 0.9.5` sockets).
    pub fn task_state(
        &self,
        id: &str,
        state: State,
        kind: Option<BlockKind>,
        title: Option<&str>,
        message: Option<&str>,
    ) {
        if self.shared.protocol != Protocol::Osc7501 {
            return;
        }
        let seq = osc_7501_task(id, state, kind, Some(&self.shared.agent), title, message);
        self.update(|queue| queue.task_events.push_back(seq));
    }

    /// Clears a keyed OSC 7501 sub-task record (no-op on legacy `herdr 0.9.5` sockets).
    pub fn task_clear(&self, id: &str) {
        if self.shared.protocol != Protocol::Osc7501 {
            return;
        }
        let seq = osc_7501_clear_task(id);
        self.update(|queue| queue.task_events.push_back(seq));
    }

    /// The pane's metadata; sent when it differs from what was sent last, at most once a
    /// [`METADATA_INTERVAL`].
    pub fn metadata(&self, metadata: Metadata) {
        let sanitized = metadata.sanitized();
        self.update(|queue| {
            queue.metadata = (queue.sent_metadata.as_ref() != Some(&sanitized)).then_some(sanitized);
        });
    }

    /// Send the pending state at once, then `pane.release_agent` (dropping pending metadata), and
    /// wait for it at most [`RELEASE_WAIT`]. Later calls and updates do nothing.
    pub fn release(&self) {
        release(&self.shared);
    }
}

fn release(shared: &Shared) {
    {
        let mut queue = jsrt::sync::lock(&shared.queue);
        if !queue.releasing {
            queue.releasing = true;
            queue.metadata = None;
            queue.session_dirty = false;
        }
    }
    shared.wake.notify_all();

    let deadline = Instant::now() + RELEASE_WAIT;
    let mut done = jsrt::sync::lock(&shared.done);
    while !*done {
        let now = Instant::now();
        if now >= deadline {
            return;
        }
        done = shared
            .done_wake
            .wait_timeout(done, deadline - now)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
}

impl Drop for Reporter {
    fn drop(&mut self) {
        release(&self.shared);
    }
}

/// Release the most recently started reporter that is still alive (for signal handlers that exit
/// the process without running destructors).
pub fn release_active() {
    let active = jsrt::sync::lock(&ACTIVE).as_ref().and_then(Weak::upgrade);
    if let Some(shared) = active {
        release(&shared);
    }
}
