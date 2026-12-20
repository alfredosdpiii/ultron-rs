//! Host operations the Python kernel API calls (RLM-first core), served as a [`kernel::HostHandler`].

pub mod bash_notes;
pub mod cell;
pub mod cell_writes;
pub mod file_hooks;
mod file_hooks_support;
pub mod image_codec;
mod jobs;
pub mod journal;
pub mod loki_guard;
pub mod orchestrator_guard;
pub mod sandboxed;
pub mod secrets;
pub mod shell;
pub mod text;
pub mod view_image;

use jobs::{Job, StopReason, cancel, job_record, read_output, snapshot, visible, wait};
use journal::JobRecord;
use jsrt::sync;
use kernel::store::DocumentStore;
use kernel::{HostHandler, Signal};
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::DirBuilderExt;
use proc_shim::command::{Command, Stdio};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use text::{DEFAULT_MAX_BYTES, Decoder, clean, truncate_tail};
use ultron_json::{JsonMap, JsonValue};

pub const JOB_TEXT_BYTES: usize = 16 * 1024;
pub const JOB_RETAINED_BYTES: usize = 4 * 1024 * 1024;
pub const JOB_MAX_ACTIVE: usize = 32;
pub const JOB_MAX_RETAINED: usize = 64;
const JOB_MAX_WAIT_SECONDS: f64 = 3600.0;
const MAX_TIMEOUT_SECONDS: f64 = 86_400.0;

/// The before-write and before-shell guards (Loki).
pub trait Guard: Send + Sync {
    fn before_shell(&self, lane: &str, command: &str) -> Option<String>;
    fn before_write(&self, lane: &str, path: &str, content: &str) -> JsonValue;
    fn after_read(&self, _lane: &str, _path: &str, _content: &str) -> Vec<String> {
        Vec::new()
    }
    fn guard_stats(&self) -> Vec<JsonValue>;
    fn begin_turn(&self);
    fn cell_started(&self, lane: &str);
    fn cell_ended(&self, lane: &str);
    fn take_pending(&self, lane: &str) -> Option<String>;
    fn settled(&self);
    fn is_checking(&self) -> bool;
    fn open_blocking_findings(&self) -> Option<String> {
        None
    }
}

pub struct AllowAll;

impl Guard for AllowAll {
    fn before_shell(&self, _lane: &str, _command: &str) -> Option<String> {
        None
    }
    fn before_write(&self, _lane: &str, _path: &str, _content: &str) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("blocked".into(), JsonValue::from(false));
        JsonValue::Object(map)
    }
    fn guard_stats(&self) -> Vec<JsonValue> {
        Vec::new()
    }
    fn begin_turn(&self) {}
    fn cell_started(&self, _lane: &str) {}
    fn cell_ended(&self, _lane: &str) {}
    fn take_pending(&self, _lane: &str) -> Option<String> {
        None
    }
    fn settled(&self) {}
    fn is_checking(&self) -> bool {
        false
    }
}

pub fn not_available(kind: &str) -> String {
    format!("Ultron RLM host request is not available in this host yet: {kind}")
}

pub struct Host {
    cwd: PathBuf,
    jobs_dir: PathBuf,
    spill_dir: PathBuf,
    guard: Box<dyn Guard>,
    launcher: Option<Arc<sandbox::Launcher>>,
    shell_path: Option<String>,
    env: Vec<(String, String)>,
    base_env: Option<Arc<Vec<(String, String)>>>,
    owns_jobs: bool,
    shared: Arc<Shared>,
}

/// A job that ended, as `ShellJobs` `onEnd` reports it.
#[derive(Clone, Debug, PartialEq)]
pub struct JobEnd {
    pub record: JobRecord,
    pub awaited: bool,
    pub root_aborted: bool,
}

impl JobEnd {
    pub fn event(&self) -> Option<JsonValue> {
        journal::job_event(&self.record, self.awaited, self.root_aborted)
    }
}

pub type JobEnds = Arc<dyn Fn(JobEnd) + Send + Sync>;
pub type RootOf = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

pub(crate) struct Shared {
    pub(crate) jobs: Mutex<Vec<Arc<Job>>>,
    pub(crate) journal: Mutex<Option<Arc<dyn DocumentStore>>>,
    pub(crate) released: AtomicBool,
    pub(crate) ends: Mutex<Option<JobEnds>>,
    pub(crate) roots: Mutex<Option<RootOf>>,
    writes: cell_writes::CellWrites,
}

impl Shared {
    pub(crate) fn persist(&self) {
        self.persist_locked(&sync::lock(&self.jobs));
    }

    pub(crate) fn persist_locked(&self, jobs: &[Arc<Job>]) {
        let Some(journal) = sync::lock(&self.journal).clone() else {
            return;
        };
        if self.released.load(Ordering::SeqCst) {
            return;
        }
        let records: Vec<JobRecord> = jobs.iter().map(|job| job_record(job, false)).collect();
        let _ = journal.write(&journal::persisted(&records));
    }
}

pub(crate) fn command_of(payload: &JsonMap) -> Result<String, String> {
    match payload.get("command") {
        Some(JsonValue::String(command)) if !command.trim().is_empty() => Ok(command.clone()),
        _ => Err("bash command must be a non-empty string".into()),
    }
}

pub(crate) fn timeout_of(value: Option<&JsonValue>) -> Result<Option<f64>, String> {
    match value {
        None | Some(JsonValue::Null) => Ok(None),
        Some(value) => match value.as_f64() {
            Some(seconds) if seconds > 0.0 => Ok(Some(seconds.min(MAX_TIMEOUT_SECONDS))),
            _ => Err("bash timeout must be a positive number of seconds".into()),
        },
    }
}

pub(crate) fn wait_seconds(value: Option<&JsonValue>, name: &str) -> Result<Option<f64>, String> {
    match value {
        None | Some(JsonValue::Null) => Ok(None),
        Some(value) => match value.as_f64() {
            Some(seconds) if seconds >= 0.0 => Ok(Some(seconds.min(JOB_MAX_WAIT_SECONDS))),
            _ => Err(format!("{name} must be a non-negative number of seconds")),
        },
    }
}

pub(crate) fn safe_integer(value: Option<&JsonValue>, default: u64) -> Option<u64> {
    match value {
        None => Some(default),
        Some(value) => jsrt::number::safe_integer(value).and_then(|num| u64::try_from(num).ok()),
    }
}

pub const PARENT_TOKEN_ENV: &str = "ULTRON_PARENT_TOKEN";

pub fn sandboxed_argv(argv: Vec<String>, env: &[(String, String)]) -> Vec<String> {
    if env.is_empty() {
        return argv;
    }
    std::iter::once("env".to_string())
        .chain(env.iter().map(|(key, value)| format!("{key}={value}")))
        .chain(argv)
        .collect()
}

#[derive(Clone, Copy)]
pub(crate) struct CommandEnv<'a> {
    pub(crate) cwd: &'a Path,
    pub(crate) base: Option<&'a [(String, String)]>,
    pub(crate) env: &'a [(String, String)],
}

fn path_of(env: &[(String, String)]) -> Option<String> {
    env.iter()
        .find(|(key, _)| key == "PATH")
        .map(|(_, value)| value.clone())
}

pub(crate) fn command_env(
    process: &mut Command,
    base: Option<&[(String, String)]>,
    env: &[(String, String)],
    isolated: bool,
) {
    if isolated {
        process.envs(env.iter().map(|(key, value)| (key, value)));
        return;
    }
    let lookup = |list: &[(String, String)], key: &str| {
        list.iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
    };
    let var = |key: &str| {
        lookup(env, key).or_else(|| match base {
            Some(base) => lookup(base, key),
            None => std::env::var(key).ok(),
        })
    };
    let tmp = jsrt::fs::temp_dir_for(&var);
    if let Some(base) = base {
        process
            .env_clear()
            .envs(base.iter().map(|(key, value)| (key, value)));
    }
    process
        .envs(env.iter().map(|(key, value)| (key, value)))
        .env("TMPDIR", tmp);
}

enum ShellEvent {
    Chunk(Vec<u8>),
    Eof,
    Aborted,
}

struct ShellExit {
    code: Option<i32>,
    timed_out: bool,
}

enum NextEvent {
    Event(ShellEvent),
    TimedOut,
    Closed,
}

fn recv_shell_event(
    events: &mpsc::Receiver<ShellEvent>,
    killed: bool,
    deadline: Option<Instant>,
) -> NextEvent {
    let Some(deadline) = (!killed).then_some(deadline).flatten() else {
        return events.recv().map_or(NextEvent::Closed, NextEvent::Event);
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return NextEvent::TimedOut;
    }
    match events.recv_timeout(remaining) {
        Ok(event) => NextEvent::Event(event),
        Err(mpsc::RecvTimeoutError::Timeout) => NextEvent::TimedOut,
        Err(mpsc::RecvTimeoutError::Disconnected) => NextEvent::Closed,
    }
}

fn run_shell(
    shell: &shell::ShellConfig,
    command: &str,
    CommandEnv { cwd, base, env }: CommandEnv<'_>,
    launcher: Option<&sandbox::Launcher>,
    deadline: Option<Instant>,
    signal: &Signal,
    mut on_text: impl FnMut(&str, usize),
) -> Result<ShellExit, String> {
    let argv = shell.argv(command);
    let mut process = match launcher {
        Some(launcher) => launcher.command(&sandboxed_argv(argv, env), cwd)?,
        None => {
            let mut process = Command::new(&argv[0]);
            process.args(&argv[1..]).current_dir(cwd);
            process
        }
    };
    let isolated = launcher.is_some_and(|launcher| launcher.mechanism().is_some());
    command_env(&mut process, base, env, isolated);
    process.env_remove(PARENT_TOKEN_ENV);

    let (reader, writer) = std::io::pipe().map_err(|error| error.to_string())?;
    let stderr = writer.try_clone().map_err(|error| error.to_string())?;
    let mut child = process
        .stdin(Stdio::null())
        .stdout(writer)
        .stderr(stderr)
        .process_group(0)
        .spawn()
        .map_err(|error| error.to_string())?;
    drop(process);

    let group = i32::try_from(child.id()).unwrap_or(0);
    let (sender, events) = mpsc::channel::<ShellEvent>();
    let abort_tx = sender.clone();
    let _abort = signal.link(move |_| {
        let _ = abort_tx.send(ShellEvent::Aborted);
    });
    let pump = std::thread::spawn(move || {
        let mut reader = reader;
        let mut buffer = vec![0u8; 64 * 1024];
        while let Ok(read) = reader.read(&mut buffer) {
            if read == 0 || sender.send(ShellEvent::Chunk(buffer[..read].to_vec())).is_err() {
                break;
            }
        }
        let _ = sender.send(ShellEvent::Eof);
    });

    let mut decoder = Decoder::default();
    let mut killed = false;
    let mut timed_out = false;
    loop {
        match recv_shell_event(&events, killed, deadline) {
            NextEvent::TimedOut => {
                timed_out = true;
                killed = true;
                kernel::kill_command_group(group);
            }
            NextEvent::Event(ShellEvent::Chunk(data)) => {
                on_text(&clean(&decoder.decode(&data, true)), data.len());
            }
            NextEvent::Event(ShellEvent::Aborted) => {
                if !killed {
                    killed = true;
                    kernel::kill_command_group(group);
                }
            }
            NextEvent::Event(ShellEvent::Eof) | NextEvent::Closed => break,
        }
    }

    let _ = pump.join();
    on_text(&clean(&decoder.decode(&[], false)), 0);
    let status = child.wait().map_err(|error| error.to_string())?;
    Ok(ShellExit {
        code: status.code(),
        timed_out,
    })
}

impl Host {
    pub fn guard_stats(&self) -> Vec<JsonValue> {
        self.guard.guard_stats()
    }

    pub fn begin_turn(&self) {
        self.guard.begin_turn();
    }

    pub fn cell_started(&self, lane: &str) {
        self.shared.writes.begin(lane);
        self.guard.cell_started(lane);
    }

    pub fn recording_cell_writes(self, on: bool) -> Self {
        self.shared.writes.set_enabled(on);
        self
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub fn take_cell_writes(&self, lane: &str) -> Vec<cell_writes::CellWrite> {
        self.shared.writes.take(lane)
    }

    pub fn cell_ended(&self, lane: &str) {
        self.guard.cell_ended(lane);
    }

    pub fn take_pending(&self, lane: &str) -> Option<String> {
        self.guard.take_pending(lane)
    }

    pub fn settled_pending(&self, lane: &str) -> Option<String> {
        self.guard.settled();
        self.guard.take_pending(lane)
    }

    pub fn is_checking(&self) -> bool {
        self.guard.is_checking()
    }

    pub fn open_blocking_findings(&self) -> Option<String> {
        self.guard.open_blocking_findings()
    }

    pub fn new(
        cwd: impl Into<PathBuf>,
        jobs_dir: impl Into<PathBuf>,
        spill_dir: impl Into<PathBuf>,
        guard: Box<dyn Guard>,
    ) -> Self {
        let jobs_dir = jobs_dir.into();
        let _ = std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&jobs_dir);
        Host {
            shared: Arc::new(Shared {
                jobs: Mutex::new(Vec::new()),
                journal: Mutex::new(None),
                released: AtomicBool::new(false),
                ends: Mutex::new(None),
                roots: Mutex::new(None),
                writes: cell_writes::CellWrites::default(),
            }),
            cwd: cwd.into(),
            jobs_dir,
            spill_dir: spill_dir.into(),
            guard,
            launcher: None,
            shell_path: None,
            env: Vec::new(),
            base_env: None,
            owns_jobs: true,
        }
    }

    pub fn with_base_env(mut self, env: Vec<(String, String)>) -> Self {
        self.base_env = Some(Arc::new(env));
        self
    }

    pub fn with_env(mut self, env: Vec<(String, String)>) -> Self {
        self.env = env;
        self
    }

    pub fn sharing_jobs(mut self, session: &Host) -> Self {
        self.shared = session.shared.clone();
        self.owns_jobs = false;
        self
    }

    pub fn with_shell_path(mut self, shell_path: Option<String>) -> Self {
        self.shell_path = shell_path;
        self
    }

    pub(crate) fn shell(&self) -> Result<shell::ShellConfig, String> {
        self.shell_named(self.shell_path.as_deref())
    }

    pub(crate) fn shell_named(&self, custom: Option<&str>) -> Result<shell::ShellConfig, String> {
        match &self.base_env {
            Some(env) => shell::shell_config_on_path(custom, path_of(env).as_deref()),
            None => shell::system_shell_config(custom),
        }
    }

    pub fn handle_lane(
        &self,
        lane: &str,
        kind: &str,
        payload: JsonMap,
        signal: &Signal,
    ) -> Result<JsonValue, String> {
        if kind == "files.before_write" {
            return self.handle_before_write(lane, &payload);
        }
        if kind == "files.after_read" {
            return self.handle_after_read(lane, &payload);
        }
        if matches!(kind, "bash" | "shell.run")
            && let Some(JsonValue::String(command)) = payload.get("command")
            && let Some(reason) = self.guard.before_shell(lane, command)
        {
            return Err(format!("bash command was not run: {reason}"));
        }
        let requested = payload
            .get("command")
            .and_then(JsonValue::as_str)
            .map(str::to_string);
        let mut result = self.dispatch_shell(lane, kind, payload, signal)?;
        self.annotate_shell_result(kind, requested, &mut result);
        Ok(result)
    }

    fn handle_before_write(&self, lane: &str, payload: &JsonMap) -> Result<JsonValue, String> {
        let writes = match payload.get("writes") {
            Some(JsonValue::Array(writes)) if (1..=64).contains(&writes.len()) => writes,
            _ => return Err("files.before_write needs 1 to 64 writes".into()),
        };

        let mut proposed = Vec::with_capacity(writes.len());
        for write in writes {
            let Some(path) = write.get("path").and_then(JsonValue::as_str) else {
                return Err("files.before_write writes need a path and text content".into());
            };
            let Some(content) = write.get("content").and_then(JsonValue::as_str) else {
                return Err("files.before_write writes need a path and text content".into());
            };
            if path.is_empty() || path.contains('\0') {
                return Err("files.before_write writes need a path and text content".into());
            }
            proposed.push((path, content));
        }

        let results: Vec<JsonValue> = proposed
            .into_iter()
            .map(|(path, content)| {
                let result = self.guard.before_write(lane, path, content);
                if result.get("blocked").and_then(JsonValue::as_bool) != Some(true) {
                    let path = file_hooks::resolve_lexical(&self.cwd, path);
                    self.shared.writes.record(lane, &path, content);
                }
                result
            })
            .collect();

        let mut map = JsonMap::new();
        map.insert("results".into(), JsonValue::Array(results));
        Ok(JsonValue::Object(map))
    }

    fn handle_after_read(&self, lane: &str, payload: &JsonMap) -> Result<JsonValue, String> {
        let path = payload
            .get("path")
            .and_then(JsonValue::as_str)
            .filter(|text| !text.is_empty() && !text.contains('\0'))
            .ok_or("files.after_read needs a non-empty path")?;
        let content = payload
            .get("content")
            .and_then(JsonValue::as_str)
            .ok_or("files.after_read needs text content")?;

        let notes: Vec<JsonValue> = self
            .guard
            .after_read(lane, path, content)
            .into_iter()
            .map(JsonValue::from)
            .collect();

        let mut map = JsonMap::new();
        map.insert("notes".into(), JsonValue::Array(notes));
        Ok(JsonValue::Object(map))
    }

    fn annotate_shell_result(&self, kind: &str, requested: Option<String>, result: &mut JsonValue) {
        if !matches!(
            kind,
            "bash" | "shell.run" | "shell.result" | "shell.get" | "shell.cancel"
        ) {
            return;
        }
        let command = requested.unwrap_or_else(|| {
            result
                .get("command")
                .and_then(JsonValue::as_str)
                .unwrap_or_default()
                .to_string()
        });
        let policy = self
            .launcher
            .as_deref()
            .filter(|launcher| launcher.mechanism().is_some())
            .map(|launcher| &launcher.policy);
        bash_notes::annotate(result, &command, policy);
    }

    fn dispatch_shell(
        &self,
        lane: &str,
        kind: &str,
        payload: JsonMap,
        signal: &Signal,
    ) -> Result<JsonValue, String> {
        match kind {
            "bash" => self.dispatch_bash(lane, &payload, signal),
            "shell.run" => self.shell_run(lane, kind, &payload, signal),
            "shell.result" => self.shell_result(lane, kind, &payload, signal),
            "shell.get" | "shell.cancel" | "shell.read" => {
                self.shell_job_action(lane, kind, &payload)
            }
            "shell.list" => self.shell_list(lane, kind, &payload),
            other => Err(unknown_kind(other)),
        }
    }

    fn dispatch_bash(
        &self,
        lane: &str,
        payload: &JsonMap,
        signal: &Signal,
    ) -> Result<JsonValue, String> {
        if payload.contains_key("yield_after") {
            self.shell_bash(lane, payload, signal)
        } else {
            self.blocking_bash(payload, signal, &mut |_| {})
        }
    }

    fn shell_run(
        &self,
        lane: &str,
        kind: &str,
        payload: &JsonMap,
        signal: &Signal,
    ) -> Result<JsonValue, String> {
        kernel::ops::fields(kind, payload)?;
        let command = command_of(payload)?;
        let timeout = timeout_of(payload.get("timeout"))?;
        let yield_after = wait_seconds(payload.get("yield_after"), "yield_after")?.unwrap_or(0.0);
        let job = self.start_job(lane, command, timeout)?;
        wait(&job, Some(yield_after), signal);
        Ok(snapshot(&job))
    }

    fn shell_result(
        &self,
        lane: &str,
        kind: &str,
        payload: &JsonMap,
        signal: &Signal,
    ) -> Result<JsonValue, String> {
        kernel::ops::fields(kind, payload)?;
        let job = self.find_job(lane, payload.get("id"))?;
        if sync::lock(&job.record).status == journal::Status::Running {
            wait(&job, wait_seconds(payload.get("wait"), "wait")?, signal);
        }
        Ok(snapshot(&job))
    }

    fn shell_job_action(
        &self,
        lane: &str,
        kind: &str,
        payload: &JsonMap,
    ) -> Result<JsonValue, String> {
        kernel::ops::fields(kind, payload)?;
        let job = self.find_job(lane, payload.get("id"))?;
        match kind {
            "shell.get" => Ok(snapshot(&job)),
            "shell.cancel" => {
                cancel(&job, StopReason::Cancelled, &self.shared);
                Ok(snapshot(&job))
            }
            _ => read_output(&job, payload.get("cursor"), payload.get("max_bytes")),
        }
    }

    fn shell_list(&self, lane: &str, kind: &str, payload: &JsonMap) -> Result<JsonValue, String> {
        kernel::ops::fields(kind, payload)?;
        let jobs = sync::lock(&self.shared.jobs).clone();
        let items = jobs
            .iter()
            .rev()
            .filter(|job| visible(job, lane))
            .map(|job| {
                let mut snap = snapshot(job);
                if let Some(obj) = snap.as_object_mut() {
                    obj.insert("text".into(), JsonValue::Null);
                }
                snap
            })
            .collect();
        Ok(JsonValue::Array(items))
    }

    pub fn user_bash(
        &self,
        command: &str,
        signal: &Signal,
        on_chunk: &mut dyn FnMut(&str),
    ) -> Result<JsonValue, String> {
        if let Some(reason) = self.guard.before_shell(kernel::ROOT_LANE, command) {
            return Err(format!("bash command was not run: {reason}"));
        }
        let mut payload = JsonMap::new();
        payload.insert("command".into(), JsonValue::from(command));
        self.blocking_bash(&payload, signal, on_chunk)
    }

    fn blocking_bash(
        &self,
        payload: &JsonMap,
        signal: &Signal,
        on_chunk: &mut dyn FnMut(&str),
    ) -> Result<JsonValue, String> {
        let command = command_of(payload)?;
        let timeout = timeout_of(payload.get("timeout"))?;
        let deadline = timeout.map(|seconds| Instant::now() + Duration::from_secs_f64(seconds));
        let shell = self.shell()?;
        let mut buffer = BashOutputBuffer::new(&self.spill_dir);
        let exit = run_shell(
            &shell,
            &command,
            CommandEnv {
                cwd: &self.cwd,
                base: self.base_env.as_deref().map(Vec::as_slice),
                env: &self.env,
            },
            self.launcher.as_deref(),
            deadline,
            signal,
            |text, raw| buffer.push(text, raw, on_chunk),
        )?;
        let (output, truncated, full_output_path) = buffer.finish()?;
        let stopped = exit.timed_out || signal.is_aborted();

        let mut map = JsonMap::new();
        map.insert("output".into(), JsonValue::from(output));
        map.insert(
            "exit_code".into(),
            if stopped {
                JsonValue::Null
            } else {
                exit.code.map_or(JsonValue::Null, JsonValue::from)
            },
        );
        map.insert("cancelled".into(), JsonValue::from(stopped && !exit.timed_out));
        map.insert("timed_out".into(), JsonValue::from(exit.timed_out));
        map.insert("truncated".into(), JsonValue::from(truncated));
        map.insert(
            "full_output_path".into(),
            full_output_path.map_or(JsonValue::Null, JsonValue::from),
        );
        Ok(JsonValue::Object(map))
    }
}

fn unknown_kind(other: &str) -> String {
    if other.starts_with("shell.") {
        kernel::ops::not_wired(other)
    } else {
        not_available(other)
    }
}

struct BashOutputBuffer<'a> {
    spill_dir: &'a Path,
    chunks: std::collections::VecDeque<String>,
    kept_units: usize,
    total_bytes: usize,
    spill: Option<(PathBuf, File)>,
    failure: Option<String>,
}

impl<'a> BashOutputBuffer<'a> {
    fn new(spill_dir: &'a Path) -> Self {
        Self {
            spill_dir,
            chunks: Default::default(),
            kept_units: 0,
            total_bytes: 0,
            spill: None,
            failure: None,
        }
    }

    fn open_spill(&mut self) -> Result<(), String> {
        if self.spill.is_none() {
            let path = self
                .spill_dir
                .join(format!("pi-bash-{}.log", jsrt::random::random_hex(8)));
            let mut file = File::create(&path).map_err(|error| error.to_string())?;
            for chunk in &self.chunks {
                let _ = file.write_all(chunk.as_bytes());
            }
            self.spill = Some((path, file));
        }
        Ok(())
    }

    fn push(&mut self, text: &str, raw: usize, on_chunk: &mut dyn FnMut(&str)) {
        if raw > 0 || !text.is_empty() {
            on_chunk(text);
        }
        self.total_bytes += raw;
        if self.total_bytes > DEFAULT_MAX_BYTES
            && let Err(error) = self.open_spill()
        {
            self.failure = Some(error);
        }
        if let Some((_, file)) = self.spill.as_mut() {
            let _ = file.write_all(text.as_bytes());
        }
        self.chunks.push_back(text.to_owned());
        self.kept_units += text.encode_utf16().count();
        self.trim_chunks();
    }

    fn trim_chunks(&mut self) {
        while self.kept_units > DEFAULT_MAX_BYTES * 2 && self.chunks.len() > 1 {
            if let Some(removed) = self.chunks.pop_front() {
                self.kept_units -= removed.encode_utf16().count();
            }
        }
    }

    fn finish(mut self) -> Result<(String, bool, Option<String>), String> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        let full: String = self.chunks.iter().map(String::as_str).collect();
        let truncated = truncate_tail(&full);
        if truncated.is_some() {
            self.open_spill()?;
        }
        let is_truncated = truncated.is_some();
        let output = truncated.unwrap_or(full);
        let full_output_path = self.spill.map(|(path, _)| path.to_string_lossy().into_owned());
        Ok((output, is_truncated, full_output_path))
    }
}

impl HostHandler for Host {
    fn handle(
        &self,
        kind: &str,
        payload: JsonMap,
        signal: &Signal,
    ) -> Result<JsonValue, String> {
        self.handle_lane(kernel::ROOT_LANE, kind, payload, signal)
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        if self.owns_jobs && !self.shared.released.load(Ordering::SeqCst) {
            self.stop_jobs();
        }
    }
}
