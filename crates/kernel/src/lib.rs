//! Supervisor for Ultron's persistent Python kernel (`runtime.py`): process lifecycle,
//! line-delimited JSON protocol over fds 3/4, raw fd 1/2 capture, host request dispatch,
//! signed snapshots, and continuity recovery.

mod config;
pub mod continuity;
mod dispatch;
pub mod env;
mod lifecycle;
pub mod ops;
mod output;
mod process;
mod protocol;
mod sandboxed;
mod signal;
pub mod snapshot;
pub mod snapshot_store;
pub mod store;
pub mod tree_memory;

pub use config::{KernelResourceLimits, LimitOverrides};
pub use config::{kernel_environment, kernel_resource_limits, rlm_output_budget};
pub use continuity::{ContinuityPolicy, ContinuityReport, LostName};
pub use process::kill_command_group;
pub use signal::{Link, Signal};
pub use snapshot::{DEFAULT_MAX_SNAPSHOT_BYTES, ENV_MAX_SNAPSHOT_BYTES};
pub use snapshot::{RestoreReport, SnapshotReport};
pub use snapshot::is_orphan_snapshot_temp;
pub use snapshot::load_or_create_snapshot_key;
pub use snapshot::max_snapshot_bytes;
pub use snapshot::{process_snapshot_key, sign_snapshot, sweep_orphan_snapshots, verify_snapshot};
pub use tree_memory::TreeMemoryBackend;

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak, mpsc};
use std::time::{Duration, Instant};

use proc_shim::ExitStatus;
use proc_shim::sys::{SIGKILL, SIGTERM, SIGXCPU};
use ultron_json::{JsonEncode, JsonMap, JsonValue};

use continuity::{Crash, recovery_report};
use output::{
    MAX_FRAME_BYTES, MAX_ORPHAN_CHARS, RawCapture, Utf8Stream, append_bounded, find, flush_marker,
    keep_tail, marker_prefix_len, orphan_text,
};
use protocol::{entry_reject, finish_cell, handle_raw, read_chunks, take_raw_output};

/// The root agent's lane; every other lane is a child's.
pub const ROOT_LANE: &str = "main";

/// Whether `viewer`'s kernel sees work owned by `owner`.
pub fn sees(viewer: &str, owner: &str) -> bool {
    viewer == ROOT_LANE || viewer == owner
}

/// Failed kernel call: process failure, shutdown, cancellation, or transport error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelError {
    message: String,
}

impl KernelError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for KernelError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for KernelError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    Error,
}

impl JsonEncode for Status {
    fn to_json(&self) -> JsonValue {
        match self {
            Status::Ok => JsonValue::from("ok"),
            Status::Error => JsonValue::from("error"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellError {
    pub ename: String,
    pub evalue: String,
    pub traceback: Vec<String>,
}

impl JsonEncode for CellError {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("ename".into(), JsonValue::from(self.ename.clone()));
        map.insert("evalue".into(), JsonValue::from(self.evalue.clone()));
        map.insert("traceback".into(), self.traceback.to_json());
        JsonValue::Object(map)
    }
}

/// Result of one cell or control request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionResult {
    pub status: Status,
    pub stdout: String,
    pub stderr: String,
    pub result: Option<String>,
    pub error: Option<CellError>,
}

impl ExecutionResult {
    fn write_fields(&self, map: &mut JsonMap) {
        map.insert("status".into(), self.status.to_json());
        map.insert("stdout".into(), JsonValue::from(self.stdout.clone()));
        map.insert("stderr".into(), JsonValue::from(self.stderr.clone()));
        if let Some(result) = &self.result {
            map.insert("result".into(), JsonValue::from(result.clone()));
        }
        if let Some(error) = &self.error {
            map.insert("error".into(), error.to_json());
        }
    }
}

impl JsonEncode for ExecutionResult {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        self.write_fields(&mut map);
        JsonValue::Object(map)
    }
}

/// Full reply of a kernel call, including optional snapshot, restore, and continuity reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelReply {
    pub result: ExecutionResult,
    pub snapshot: Option<SnapshotReport>,
    pub restore: Option<RestoreReport>,
    pub recovery: Option<ContinuityReport>,
}

impl JsonEncode for KernelReply {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        self.result.write_fields(&mut map);
        if let Some(snapshot) = &self.snapshot {
            map.insert("snapshot".into(), snapshot.to_json());
        }
        if let Some(restore) = &self.restore {
            map.insert("restore".into(), restore.to_json());
        }
        if let Some(recovery) = &self.recovery {
            map.insert("recovery".into(), recovery.to_json());
        }
        JsonValue::Object(map)
    }
}

impl KernelReply {
    fn from_result(result: ExecutionResult) -> Self {
        Self {
            result,
            snapshot: None,
            restore: None,
            recovery: None,
        }
    }
}

/// Serves host requests from Python (`await rlm.host_request(type, payload)`).
pub trait HostHandler: Send + Sync {
    fn handle(
        &self,
        kind: &str,
        payload: JsonMap,
        signal: &Signal,
    ) -> Result<JsonValue, String>;
}

impl<F> HostHandler for F
where
    F: Fn(&str, JsonMap, &Signal) -> Result<JsonValue, String> + Send + Sync,
{
    fn handle(
        &self,
        kind: &str,
        payload: JsonMap,
        signal: &Signal,
    ) -> Result<JsonValue, String> {
        self(kind, payload, signal)
    }
}

/// Test handler that echoes `{type, payload}` and refuses `test.fail`.
pub struct EchoHandler;

impl HostHandler for EchoHandler {
    fn handle(
        &self,
        kind: &str,
        payload: JsonMap,
        _signal: &Signal,
    ) -> Result<JsonValue, String> {
        if kind == "test.fail" {
            return Err(format!("refused {kind}"));
        }
        let mut reply = JsonMap::new();
        reply.insert("type".into(), JsonValue::String(kind.into()));
        reply.insert("payload".into(), JsonValue::Object(payload));
        Ok(JsonValue::Object(reply))
    }
}

pub struct KernelOptions {
    pub cwd: PathBuf,
    pub runtime_path: PathBuf,
    pub python: Option<PathBuf>,
    pub startup_timeout: Duration,
    pub limits: LimitOverrides,
    pub env: Vec<(String, String)>,
    pub snapshot_path: Option<PathBuf>,
    pub snapshot_key: Option<Vec<u8>>,
    pub continuity: Option<ContinuityPolicy>,
    pub sandbox: Option<Arc<sandbox::Launcher>>,
    pub tree_memory: Option<TreeMemoryOptions>,
    pub base_env: Option<Vec<(String, String)>>,
}

/// Configuration for the whole-tree memory cap ([`tree_memory`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeMemoryOptions {
    pub max_mb: Option<u64>,
    pub backend: Option<String>,
    pub launcher: PathBuf,
}

impl Default for TreeMemoryOptions {
    fn default() -> Self {
        Self {
            max_mb: None,
            backend: None,
            launcher: "systemd-run".into(),
        }
    }
}

impl KernelOptions {
    pub fn new(cwd: impl Into<PathBuf>, runtime_path: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            runtime_path: runtime_path.into(),
            python: None,
            startup_timeout: Duration::from_secs(10),
            limits: LimitOverrides::default(),
            env: Vec::new(),
            snapshot_path: None,
            snapshot_key: None,
            continuity: None,
            sandbox: None,
            tree_memory: None,
            base_env: None,
        }
    }

    /// Reads `name` from [`KernelOptions::base_env`], or this process's environment.
    pub fn var(&self, name: &str) -> Option<String> {
        match &self.base_env {
            Some(env) => env
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone()),
            None => std::env::var(name).ok(),
        }
    }

    fn base_environment(&self) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
        match &self.base_env {
            Some(env) => env
                .iter()
                .map(|(key, value)| (key.into(), value.into()))
                .collect(),
            None => std::env::vars_os().collect(),
        }
    }
}

const EXIT_MEMORY: i32 = 86;
const EXIT_CPU: i32 = 87;
const MAX_HOST_REQUESTS: usize = 16;
const RAW_FLUSH_TIMEOUT: Duration = Duration::from_secs(5);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(1);
const CLOSED_CHANNEL_GRACE: Duration = Duration::from_millis(200);
const WATCHDOG_INTERVAL: Duration = Duration::from_millis(500);
const PLACEHOLDER_ID: &str = "00000000-0000-0000-0000-000000000000";
const SHUT_DOWN: &str = "RLM kernel is shut down";
const NOT_RUNNING: &str = "RLM kernel is not running";

fn memory_limit_message(limits: &KernelResourceLimits) -> String {
    let mb = limits.max_memory_mb;
    format!(
        concat!(
            "RLM kernel exceeded its memory limit ({mb} MiB per process, ",
            "ULTRON_RLM_MAX_MEMORY_MB) and was stopped; the next cell starts ",
            "a fresh kernel without earlier Python state"
        ),
        mb = mb,
    )
}

fn cpu_limit_message(limits: &KernelResourceLimits) -> String {
    let secs = limits.max_cpu_seconds;
    format!(
        concat!(
            "RLM kernel exceeded its CPU limit ({secs} CPU-seconds per cell, ",
            "ULTRON_RLM_MAX_CPU_SECONDS) and was stopped; the next cell starts ",
            "a fresh kernel without earlier Python state"
        ),
        secs = secs,
    )
}

fn frame_string(value: Option<&JsonValue>) -> String {
    match value {
        None | Some(JsonValue::Null) => String::new(),
        Some(JsonValue::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

fn encode_frame(frame: &JsonMap) -> Result<String, KernelError> {
    let line = ultron_json::stringify_exact(&JsonValue::Object(frame.clone()));
    if line.len() > MAX_FRAME_BYTES {
        return Err(KernelError::new(format!(
            "RLM kernel outbound frame exceeds 1 MiB ({MAX_FRAME_BYTES} bytes)"
        )));
    }
    Ok(line + "\n")
}

fn object(entries: impl IntoIterator<Item = (&'static str, JsonValue)>) -> JsonMap {
    entries
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect()
}

fn random_uuid() -> Result<String, KernelError> {
    let mut bytes = [0u8; 16];
    ultron_hash::fill_random(&mut bytes);
    Ok(jsrt::random::uuid_v4_from(bytes))
}

/// Replaces lone UTF-16 surrogate escapes with `\ufffd` so valid UTF-8 strings can hold them.
fn replace_lone_surrogates(line: &str) -> std::borrow::Cow<'_, str> {
    if !line.contains("\\u") {
        return line.into();
    }
    let hex = |index: usize| -> Option<u16> {
        let digits = line.get(index..index + 6)?.strip_prefix("\\u")?;
        u16::from_str_radix(digits, 16).ok()
    };
    let bytes = line.as_bytes();
    let mut text = String::with_capacity(line.len());
    let (mut index, mut copied) = (0, 0);
    while index < bytes.len() {
        if bytes[index] != b'\\' {
            index += 1;
            continue;
        }
        match hex(index) {
            Some(0xd800..=0xdbff) if matches!(hex(index + 6), Some(0xdc00..=0xdfff)) => {
                index += 12;
            }
            Some(0xd800..=0xdfff) => {
                text.push_str(&line[copied..index]);
                text.push_str("\\ufffd");
                index += 6;
                copied = index;
            }
            _ => index += 2,
        }
    }
    if copied == 0 {
        return line.into();
    }
    text.push_str(&line[copied..]);
    text.into()
}

#[derive(Default)]
struct Exit {
    state: Mutex<(bool, Option<ExitStatus>)>,
    changed: Condvar,
}

impl Exit {
    fn exited(&self) -> bool {
        jsrt::sync::lock(&self.state).0
    }

    fn wait_reaped(&self, timeout: Duration) -> bool {
        let state = jsrt::sync::lock(&self.state);
        let (state, _) = self
            .changed
            .wait_timeout_while(state, timeout, |state| state.1.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        state.1.is_some()
    }
}

#[derive(Default)]
struct RawStream {
    decoder: Utf8Stream,
    held: Vec<u8>,
    orphan: String,
    orphan_dropped: bool,
    started: bool,
}

struct Waiter {
    op: u64,
    state: KernelReply,
    controller: Signal,
    handler: Option<Arc<dyn HostHandler>>,
}

struct CellOutput {
    request_id: String,
    marker: Vec<u8>,
    captures: [RawCapture; 2],
    orphan: [String; 2],
    awaiting: Option<[bool; 2]>,
    deadline: Option<Instant>,
    finished: Option<Waiter>,
}

struct Generation {
    id: u64,
    pid: i32,
    tree_backend: TreeMemoryBackend,
    cgroup_dir: Option<PathBuf>,
    oom_kills_at_start: u64,
    known_descendants: Arc<Mutex<HashMap<i32, u64>>>,
    writer: mpsc::Sender<String>,
    exit: Arc<Exit>,
    raw: [RawStream; 2],
    output: Option<CellOutput>,
    pending: HashMap<String, Waiter>,
    active_cell: Option<String>,
    host_requests: HashMap<String, Signal>,
    ready_received: bool,
    initialized: bool,
    startup_deadline: Instant,
    cell_cpu_start: Option<f64>,
    cpu_pid: Option<i32>,
    sandbox: Option<sandbox::Mechanism>,
    buffer: Vec<u8>,
    restore_path: Option<PathBuf>,
    host_completes_startup: bool,
    completing: bool,
}

struct HostRequest {
    id: String,
    kind: String,
    payload: JsonMap,
    cell: Option<String>,
}

struct Op {
    running: bool,
    outcome: Option<Result<KernelReply, KernelError>>,
    cell: Option<Signal>,
    handler: Option<Arc<dyn HostHandler>>,
    recovery: Option<ContinuityReport>,
}

#[derive(Default)]
struct Continuity {
    checkpoint: Option<SnapshotReport>,
    cells: u64,
    checkpoint_cells: u64,
    last_checkpoint: Option<Instant>,
    dirty: bool,
    snapshot_queued: bool,
    idle_flush_scheduled: bool,
    crash: Option<Crash>,
    notice: Option<ContinuityReport>,
    last_recovery: Option<ContinuityReport>,
    restart: bool,
}

#[derive(Default)]
struct State {
    generation: Option<Generation>,
    next_generation: u64,
    failure: Option<(u64, KernelError)>,
    closed: bool,
    stderr: String,
    ops: HashMap<u64, Op>,
    queue: VecDeque<u64>,
    next_op: u64,
    no_auto_restore: bool,
    continuity: Continuity,
}

impl State {
    fn current(&mut self, generation: u64) -> Option<&mut Generation> {
        self.generation
            .as_mut()
            .filter(|current| current.id == generation)
    }

    fn diagnostics(&self) -> String {
        if self.stderr.is_empty() {
            String::new()
        } else {
            format!(": {}", self.stderr)
        }
    }

    fn resolve(&mut self, waiter: Waiter) {
        if let Some(op) = self.ops.get_mut(&waiter.op)
            && op.outcome.is_none()
        {
            op.outcome = Some(Ok(waiter.state));
        }
    }

    fn reject_ops(&mut self, error: &KernelError) {
        for op in self.ops.values_mut() {
            op.outcome.get_or_insert_with(|| Err(error.clone()));
        }
        self.queue.clear();
    }
}

struct Shared {
    options: KernelOptions,
    handler: Arc<dyn HostHandler>,
    limits: KernelResourceLimits,
    tree_memory_mb: u64,
    snapshot_key: Vec<u8>,
    state: Mutex<State>,
    changed: Condvar,
}

/// Persistent Python kernel supervisor managing sequential process generations.
pub struct Kernel {
    shared: Arc<Shared>,
}

impl Kernel {
    pub fn new(
        options: KernelOptions,
        handler: Arc<dyn HostHandler>,
    ) -> Result<Self, KernelError> {
        let limits = kernel_resource_limits(|name| options.var(name), options.limits)?;
        if options.startup_timeout.is_zero()
            || options.startup_timeout > Duration::from_millis(2_147_483_647)
        {
            return Err(KernelError::new(
                "RLM startupTimeoutMs must be a positive, finite timer duration",
            ));
        }
        if options.continuity.is_some() && options.snapshot_path.is_none() {
            return Err(KernelError::new(
                "RLM kernel continuity requires a snapshot path",
            ));
        }
        let snapshot_key = options
            .snapshot_key
            .clone()
            .unwrap_or_else(process_snapshot_key);
        let tree_memory_mb = match &options.tree_memory {
            Some(tree) => tree_memory::kernel_tree_memory_limit(
                options.var(crate::env::RLM_MAX_TREE_MEMORY_MB_ENV).as_deref(),
                limits.max_memory_mb,
                tree.max_mb,
            )?,
            None => 0,
        };
        Ok(Self {
            shared: Arc::new(Shared {
                options,
                handler,
                limits,
                tree_memory_mb,
                snapshot_key,
                state: Mutex::new(State::default()),
                changed: Condvar::new(),
            }),
        })
    }

    pub fn limits(&self) -> KernelResourceLimits {
        self.shared.limits
    }

    pub fn is_running(&self) -> bool {
        let state = jsrt::sync::lock(&self.shared.state);
        !state.closed
            && state
                .generation
                .as_ref()
                .is_some_and(|generation| generation.initialized)
    }

    pub fn stderr_tail(&self) -> String {
        jsrt::sync::lock(&self.shared.state).stderr.clone()
    }

    pub fn pending_calls(&self) -> usize {
        jsrt::sync::lock(&self.shared.state).queue.len()
    }

    pub fn pid(&self) -> Option<u32> {
        let state = jsrt::sync::lock(&self.shared.state);
        state
            .generation
            .as_ref()
            .and_then(|generation| u32::try_from(generation.pid).ok())
    }

    /// Proportional memory of the kernel's process tree and the tree cap in bytes.
    pub fn memory_usage(&self) -> Option<(u64, Option<u64>)> {
        let pid = {
            let state = jsrt::sync::lock(&self.shared.state);
            if state.closed {
                return None;
            }
            state.generation.as_ref()?.pid
        };
        if !cfg!(target_os = "linux") {
            return None;
        }
        let cap = self.shared.tree_memory_mb;
        Some((
            tree_memory::tree_memory_usage(pid).0,
            (cap > 0).then(|| cap * 1024 * 1024),
        ))
    }

    pub fn tree_memory_backend(&self) -> Option<TreeMemoryBackend> {
        let state = jsrt::sync::lock(&self.shared.state);
        state
            .generation
            .as_ref()
            .map(|generation| generation.tree_backend)
    }

    pub fn sandbox(&self) -> Option<sandbox::Mechanism> {
        let state = jsrt::sync::lock(&self.shared.state);
        state
            .generation
            .as_ref()
            .and_then(|generation| generation.sandbox)
    }

    pub fn start(&self) -> Result<(), KernelError> {
        let mut state = jsrt::sync::lock(&self.shared.state);
        let generation = self.shared.ensure_started(&mut state, true)?;
        self.shared.wait_started(state, generation, None).map(drop)
    }

    pub fn execute(
        &self,
        code: &str,
        signal: Option<&Signal>,
        handler: Option<Arc<dyn HostHandler>>,
    ) -> Result<ExecutionResult, KernelError> {
        self.execute_cell(code, signal, handler)
            .map(|reply| reply.result)
    }

    pub fn execute_cell(
        &self,
        code: &str,
        signal: Option<&Signal>,
        handler: Option<Arc<dyn HostHandler>>,
    ) -> Result<KernelReply, KernelError> {
        let frame = object([
            ("request", JsonValue::from("execute")),
            ("code", JsonValue::from(code)),
        ]);
        self.shared.enqueue(frame, signal, handler)
    }

    pub fn reset_scratch(&self) -> Result<ExecutionResult, KernelError> {
        let frame = object([("request", JsonValue::from("reset_scratch"))]);
        self.shared
            .enqueue(frame, None, None)
            .map(|reply| reply.result)
    }

    pub fn snapshot(&self, path: Option<&Path>) -> Result<KernelReply, KernelError> {
        let path = self.snapshot_target(path)?;
        let frame = object([
            ("request", JsonValue::from("snapshot")),
            ("path", JsonValue::from(path)),
        ]);
        self.shared.enqueue(frame, None, None)
    }

    pub fn restore(&self, path: Option<&Path>) -> Result<KernelReply, KernelError> {
        let path = self.snapshot_target(path)?;
        let frame = object([
            ("request", JsonValue::from("restore")),
            ("path", JsonValue::from(path)),
        ]);
        self.shared.enqueue(frame, None, None)
    }

    fn snapshot_target(&self, path: Option<&Path>) -> Result<String, KernelError> {
        path.or(self.shared.options.snapshot_path.as_deref())
            .map(|path| path.to_string_lossy().into_owned())
            .ok_or_else(|| KernelError::new("RLM snapshot path is not configured"))
    }

    pub fn last_recovery(&self) -> Option<ContinuityReport> {
        jsrt::sync::lock(&self.shared.state)
            .continuity
            .last_recovery
            .clone()
    }

    pub fn checkpoint(&self) -> Option<SnapshotReport> {
        jsrt::sync::lock(&self.shared.state)
            .continuity
            .checkpoint
            .clone()
    }

    /// Sends an in-band interrupt frame and `SIGINT` to the active cell without killing the kernel.
    pub fn interrupt_active(&self) -> bool {
        let Some((writer, cell_id, pid)) = self.active_cell_target() else {
            return false;
        };

        let frame = object([
            ("request", JsonValue::from("interrupt")),
            ("id", JsonValue::from(cell_id)),
        ]);

        let mut sent = false;
        if let Ok(line) = encode_frame(&frame)
            && writer.send(line).is_ok()
        {
            sent = true;
        }
        if process::interrupt_process(pid) {
            sent = true;
        }
        sent
    }

    fn active_cell_target(&self) -> Option<(mpsc::Sender<String>, String, i32)> {
        let state = jsrt::sync::lock(&self.shared.state);
        let generation = state.generation.as_ref()?;
        let cell_id = generation.active_cell.clone()?;
        let target_pid = generation.cpu_pid.unwrap_or(generation.pid);
        Some((generation.writer.clone(), cell_id, target_pid))
    }

    /// Permanently closes this kernel, kills its process tree, rejects pending calls, and waits.
    pub fn shutdown(&self) {
        let exit = {
            let mut state = jsrt::sync::lock(&self.shared.state);
            state.closed = true;
            let error = KernelError::new(SHUT_DOWN);
            let exit = match state
                .generation
                .as_ref()
                .map(|generation| (generation.id, generation.exit.clone()))
            {
                Some((id, exit)) => {
                    self.shared.fail(&mut state, id, error);
                    Some(exit)
                }
                None => {
                    state.reject_ops(&error);
                    None
                }
            };
            self.shared.changed.notify_all();
            exit
        };
        if let Some(exit) = exit {
            exit.wait_reaped(SHUTDOWN_TIMEOUT);
        }
    }
}

impl Drop for Kernel {
    fn drop(&mut self) {
        self.shutdown();
    }
}
