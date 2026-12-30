//! Host operations the Python kernel API calls (RLM-first core), served as a [`kernel::HostHandler`].
//!
//! Ported from the TypeScript session worker's host handler (experimental/session-worker.ts), its blocking
//! `bash` (ultron/rlm/host-bash.ts over core/bash-executor.ts) and host-owned shell jobs (ultron/rlm/shell-jobs.ts).
//! `read`, `write` and `edit` run inside runtime.py; the host only answers their `files.before_write` check.
//! Requests that need a model, subagents or durable stores are refused with [`not_available`].
//!
//! Shell jobs are durable (`Host::with_journal`): each runs under a small keeper shell in its own process group that
//! writes the raw output to `<id>.out` and the exit status to `<id>.exit`, so the job does not depend on the worker
//! that started it. The host follows those files into the cleaned, bounded spill file `<id>.log` and journals every
//! start and end. A reopened worker settles each job the journal lists as running from what really happened: still
//! running (the keeper is alive: it is followed again), completed with the status the keeper wrote, or `lost` (the
//! process ended without one); never silently gone.

pub mod bash_notes;
pub mod cell;
pub mod cell_writes;
pub mod file_hooks;
mod file_hooks_support;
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
use serde_json::{Map, Value, json};
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use text::{DEFAULT_MAX_BYTES, Decoder, clean, truncate_tail};

pub const JOB_TEXT_BYTES: usize = 16 * 1024;
pub const JOB_RETAINED_BYTES: usize = 4 * 1024 * 1024;
pub const JOB_MAX_ACTIVE: usize = 32;
pub const JOB_MAX_RETAINED: usize = 64;
pub const JOB_STALL_ENV: &str = "ULTRON_JOB_STALL_SECS";
pub const DEFAULT_JOB_STALL_SECS: f64 = 600.0;
const JOB_MAX_WAIT_SECONDS: f64 = 3600.0;

/// How long a running shell job may stay silent before emitting `job_stalled` (`ULTRON_JOB_STALL_SECS`).
pub fn job_stall_from_env(value: Option<&str>) -> Option<Duration> {
    let Some(trimmed) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Some(Duration::from_secs_f64(DEFAULT_JOB_STALL_SECS));
    };
    if jsrt::env::flag_off_or_no(Some(trimmed)) {
        return None;
    }
    match trimmed.parse::<f64>() {
        Ok(secs) if secs.is_finite() => (secs > 0.0).then(|| Duration::from_secs_f64(secs.min(MAX_TIMEOUT_SECONDS))),
        _ => Some(Duration::from_secs_f64(DEFAULT_JOB_STALL_SECS)),
    }
}
const MAX_TIMEOUT_SECONDS: f64 = 86_400.0;

/// The before-write and before-shell guards (Loki). Every method is required so wrappers like [`sandboxed::SandboxGuard`]
/// cannot silently drop forwarding when a new hook method is added; use [`AllowAll`] for a no-op guard.
pub trait Guard: Send + Sync {
    /// A command of the cell on `lane`: `Some(reason)` blocks it, "bash command was not run: {reason}".
    fn before_shell(&self, lane: &str, command: &str) -> Option<String>;
    /// A write of the cell on `lane`: `{blocked, reason?, notes?}` as runtime.py reads it.
    fn before_write(&self, lane: &str, path: &str, content: &str) -> Value;
    /// Advisory notes after a file read (`files.after_read`, e.g. trojan unicode & impact hints).
    fn after_read(&self, _lane: &str, _path: &str, _content: &str) -> Vec<String> {
        Vec::new()
    }
    /// Each file-hook guard's statistics (`fileHooks.stats()`), for `rlm.pool`.
    fn guard_stats(&self) -> Vec<Value>;
    /// A new root turn began: per-turn guard times start from zero.
    fn begin_turn(&self);
    /// A cell on `lane` is starting (after-cell checks take their baseline).
    fn cell_started(&self, lane: &str);
    /// A cell on `lane` ended (after-cell checks start in the background).
    fn cell_ended(&self, lane: &str);
    /// What after-cell checks found for `lane` and it has not been shown yet.
    fn take_pending(&self, lane: &str) -> Option<String>;
    /// Waits for the after-cell checks already started.
    fn settled(&self);
    /// Whether any after-cell check is still running in the background.
    fn is_checking(&self) -> bool;
    /// Open blocking findings already shown in earlier cells that remain unfixed.
    fn open_blocking_findings(&self) -> Option<String> {
        None
    }
}

pub struct AllowAll;
impl Guard for AllowAll {
    fn before_shell(&self, _lane: &str, _command: &str) -> Option<String> {
        None
    }
    fn before_write(&self, _lane: &str, _path: &str, _content: &str) -> Value {
        json!({ "blocked": false })
    }
    fn guard_stats(&self) -> Vec<Value> {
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
    /// Runs shell commands isolated (see [`Host::sandboxed`]); None runs them as before.
    launcher: Option<Arc<sandbox::Launcher>>,
    /// The `shellPath` setting (`~` expanded); None or empty runs the default shell ([`shell::shell_config`]).
    shell_path: Option<String>,
    /// Extra environment of every command (a worktree subagent's `ULTRON_WORKTREE`, `ULTRON_PARENT_REPO`,
    /// `ULTRON_WORKTREE_BRANCH`, `PWD`), over the inherited one.
    env: Vec<(String, String)>,
    /// The environment every command starts from (the session's own, [`Host::with_base_env`]); None: this
    /// process's.
    base_env: Option<Arc<Vec<(String, String)>>>,
    /// Whether this host owns its jobs table: a host sharing another's ([`Host::sharing_jobs`]) never stops them.
    owns_jobs: bool,
    shared: Arc<Shared>,
}

/// A job that ended, as `ShellJobs` `onEnd` reports it: its record, whether a caller was waiting on it (the result
/// came inline, so nothing is announced) and whether its root turn's abort stopped it.
#[derive(Clone, Debug, PartialEq)]
pub struct JobEnd {
    pub record: JobRecord,
    pub awaited: bool,
    pub root_aborted: bool,
}

impl JobEnd {
    /// The `job_done` event (`jobEvent`), unless the end was awaited or its root turn aborted.
    pub fn event(&self) -> Option<Value> {
        journal::job_event(&self.record, self.awaited, self.root_aborted)
    }
}

/// A running job that produced no output for the configured stall window.
#[derive(Clone, Debug, PartialEq)]
pub struct JobStalled {
    pub record: JobRecord,
    pub silent_secs: u64,
    pub elapsed_secs: u64,
    pub awaited: bool,
}

impl JobStalled {
    /// The `job_stalled` event, unless a caller is actively waiting on this job.
    pub fn event(&self) -> Option<Value> {
        if self.awaited {
            return None;
        }
        let mut event = json!({
            "kind": "job_stalled",
            "id": self.record.id,
            "status": "running",
            "summary": format!(
                "no output for {}s (elapsed {}s); check or cancel if hung",
                self.silent_secs, self.elapsed_secs
            ),
            "fetch": format!("await rlm.job(\"{}\")", self.record.id),
            "lane": self.record.lane,
        });
        if let Some(root) = &self.record.root_id {
            event["rootId"] = json!(root);
        }
        Some(event)
    }
}

/// Sees every job end (not those stopped by the host's shutdown).
pub type JobEnds = Arc<dyn Fn(JobEnd) + Send + Sync>;
/// Sees every job stall notice while the job keeps running.
pub type JobStalls = Arc<dyn Fn(JobStalled) + Send + Sync>;
/// The usage root a job started by `lane` belongs to (`host.rootOf(caller)`): the root turn running on the root
/// lane, or the root of the task that owns another lane.
pub type RootOf = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// What job threads share with the host: the jobs, the journal they are written to, whether the host released
/// its jobs to a next owner, and who hears of their ends.
pub(crate) struct Shared {
    pub(crate) jobs: Mutex<Vec<Arc<Job>>>,
    pub(crate) journal: Mutex<Option<Arc<dyn DocumentStore>>>,
    pub(crate) released: AtomicBool,
    pub(crate) ends: Mutex<Option<JobEnds>>,
    pub(crate) stalls: Mutex<Option<JobStalls>>,
    pub(crate) stall_after: Mutex<Option<Duration>>,
    pub(crate) roots: Mutex<Option<RootOf>>,
    /// What each lane's running cell wrote through checked writes ([`cell_writes`]).
    writes: cell_writes::CellWrites,
}

impl Shared {
    /// Writes the journal (every job, tails left out: they are not even copied), serialized under the jobs lock so the
    /// newest state wins.
    pub(crate) fn persist(&self) {
        self.persist_locked(&sync::lock(&self.jobs));
    }

    /// [`Shared::persist`] with the jobs lock held: a job's end and the release to a next owner are decided under it,
    /// so exactly one of the two workers settles each job.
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

pub(crate) fn command_of(payload: &Map<String, Value>) -> Result<String, String> {
    match payload.get("command") {
        Some(Value::String(command)) if !command.trim().is_empty() => Ok(command.clone()),
        _ => Err("bash command must be a non-empty string".into()),
    }
}

/// bashTimeoutSeconds: absent or null is no limit; at most a day.
pub(crate) fn timeout_of(value: Option<&Value>) -> Result<Option<f64>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => match value.as_f64() {
            Some(seconds) if seconds > 0.0 => Ok(Some(seconds.min(MAX_TIMEOUT_SECONDS))),
            _ => Err("bash timeout must be a positive number of seconds".into()),
        },
    }
}

pub(crate) fn wait_seconds(value: Option<&Value>, name: &str) -> Result<Option<f64>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => match value.as_f64() {
            Some(seconds) if seconds >= 0.0 => Ok(Some(seconds.min(JOB_MAX_WAIT_SECONDS))),
            _ => Err(format!("{name} must be a non-negative number of seconds")),
        },
    }
}

/// `Number.isSafeInteger(value) && value >= 0`, or `default` when absent.
pub(crate) fn safe_integer(value: Option<&Value>, default: u64) -> Option<u64> {
    match value {
        None => Some(default),
        Some(value) => jsrt::number::safe_integer(value).and_then(|n| u64::try_from(n).ok()),
    }
}

/// The verdict token of an `ultron mcp --child` server (`ULTRON_PARENT_TOKEN`), removed from every command's
/// environment.
pub const PARENT_TOKEN_ENV: &str = "ULTRON_PARENT_TOKEN";

/// `argv` as it runs inside a sandbox: every sandbox clears the environment to its allowlist (bwrap `--clearenv`,
/// `env -i` under unshare and in a Docker container), so the command's own variables (a worktree subagent's
/// `ULTRON_WORKTREE`, `ULTRON_PARENT_REPO`, `ULTRON_WORKTREE_BRANCH`, `PWD`) are set inside, by `env`.
pub fn sandboxed_argv(argv: Vec<String>, env: &[(String, String)]) -> Vec<String> {
    if env.is_empty() {
        return argv;
    }
    std::iter::once("env".to_string())
        .chain(env.iter().map(|(key, value)| format!("{key}={value}")))
        .chain(argv)
        .collect()
}

/// Where a command runs: its directory, the base environment (None: this process's) and its own variables.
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

/// Gives `process` its environment: an unisolated command gets the base environment (when there is one) and then
/// `env`. A sandboxed one keeps the launcher's own (the sandbox crate's `launch_env`, as its mechanism probe uses):
/// inside, the command sees the policy's allowlist, valued from the base environment ([`Host::sandboxed`]), and its
/// own variables ([`sandboxed_argv`]). An unisolated command's `TMPDIR` is the disk-backed temp dir
/// ([`jsrt::fs::resolve_temp_dir`] over its environment), so `mktemp` and the tools it runs stay out of `/tmp`.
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
    let lookup = |list: &[(String, String)], key: &str| list.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
    let var = |key: &str| {
        lookup(env, key).or_else(|| match base {
            Some(base) => lookup(base, key),
            None => std::env::var(key).ok(),
        })
    };
    let tmp = jsrt::fs::temp_dir_for(&var);
    if let Some(base) = base {
        process.env_clear().envs(base.iter().map(|(key, value)| (key, value)));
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

/// Runs `command` with `shell` in its own process group, stdout and stderr on one pipe. `on_text` gets each decoded,
/// cleaned chunk and the raw byte count; `signal` and `deadline` wake the wait directly and kill the process group.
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
        let next = match (killed, deadline) {
            (false, Some(deadline)) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    timed_out = true;
                    killed = true;
                    kernel::kill_command_group(group);
                    continue;
                }
                match events.recv_timeout(remaining) {
                    Ok(event) => Some(event),
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        timed_out = true;
                        killed = true;
                        kernel::kill_command_group(group);
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => None,
                }
            }
            _ => events.recv().ok(),
        };
        match next {
            Some(ShellEvent::Chunk(data)) => on_text(&clean(&decoder.decode(&data, true)), data.len()),
            Some(ShellEvent::Aborted) => {
                if !killed {
                    killed = true;
                    kernel::kill_command_group(group);
                }
            }
            Some(ShellEvent::Eof) | None => break,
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
    /// Each file-hook guard's statistics (`fileHooks.stats()`).
    pub fn guard_stats(&self) -> Vec<Value> {
        self.guard.guard_stats()
    }

    /// A new root turn began: per-turn guard times start from zero (`fileHooks.beginTurn()`).
    pub fn begin_turn(&self) {
        self.guard.begin_turn();
    }

    /// A cell on `lane` is starting: the after-cell file hooks take their baseline picture if they have none.
    pub fn cell_started(&self, lane: &str) {
        self.shared.writes.begin(lane);
        self.guard.cell_started(lane);
    }

    /// Record what each cell writes through checked writes, for [`Host::take_cell_writes`] (off by default).
    pub fn recording_cell_writes(self, on: bool) -> Self {
        self.shared.writes.set_enabled(on);
        self
    }

    /// Where commands run and relative paths resolve.
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// The files `lane`'s cell wrote through checked writes, with their texts (and forget them).
    pub fn take_cell_writes(&self, lane: &str) -> Vec<cell_writes::CellWrite> {
        self.shared.writes.take(lane)
    }

    /// A cell on `lane` ended: the after-cell file hooks check what it changed, in the background.
    pub fn cell_ended(&self, lane: &str) {
        self.guard.cell_ended(lane);
    }

    /// Findings of after-cell checks not yet shown to `lane` (and forget them), for its next cell result.
    pub fn take_pending(&self, lane: &str) -> Option<String> {
        self.guard.take_pending(lane)
    }

    /// Findings of the after-cell checks of `lane`'s cells so far, once those checks have finished: what the last
    /// cell of a turn changed has no next cell result to arrive with.
    pub fn settled_pending(&self, lane: &str) -> Option<String> {
        self.guard.settled();
        self.guard.take_pending(lane)
    }

    /// Whether any after-cell check is still running in the background.
    pub fn is_checking(&self) -> bool {
        self.guard.is_checking()
    }

    /// Open blocking findings already shown in earlier cells that remain unfixed.
    pub fn open_blocking_findings(&self) -> Option<String> {
        self.guard.open_blocking_findings()
    }

    /// `cwd` is where commands run; job spill files go to `jobs_dir/<id>.log`, blocking-bash spill files to
    /// `spill_dir/pi-bash-<hex>.log` (TS: the OS temp dir).
    pub fn new(
        cwd: impl Into<PathBuf>,
        jobs_dir: impl Into<PathBuf>,
        spill_dir: impl Into<PathBuf>,
        guard: Box<dyn Guard>,
    ) -> Self {
        let jobs_dir = jobs_dir.into();
        let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&jobs_dir);
        let cwd = cwd.into();
        Host {
            shared: Arc::new(Shared {
                jobs: Mutex::new(Vec::new()),
                journal: Mutex::new(None),
                released: AtomicBool::new(false),
                ends: Mutex::new(None),
                stalls: Mutex::new(None),
                stall_after: Mutex::new(job_stall_from_env(std::env::var(JOB_STALL_ENV).ok().as_deref())),
                roots: Mutex::new(None),
                writes: cell_writes::CellWrites::default(),
            }),
            cwd,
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

    /// Every command (blocking bash, shell jobs, the sandbox's allowlisted variables) starts from `env` instead of
    /// this process's environment, and the shell and the sandbox launcher are found on its PATH: a session's
    /// commands see the session's environment, never the server's. Call before [`Host::sandboxed`].
    pub fn with_base_env(mut self, env: Vec<(String, String)>) -> Self {
        self.base_env = Some(Arc::new(env));
        self
    }

    /// Every command (blocking bash and shell jobs) runs with `env` over the inherited environment, as
    /// `withShellEnv(operations, laneWorkspace(lane).env)` runs a worktree subagent's.
    pub fn with_env(mut self, env: Vec<(String, String)>) -> Self {
        self.env = env;
        self
    }

    /// This host's shell jobs join `session`'s one table (TypeScript's single `ShellJobs` for every lane): the root
    /// lane lists them, the root turn's abort cancels them, their ends are announced and journaled by the session's
    /// hooks. The jobs keep running after this host is dropped (they are the session's).
    pub fn sharing_jobs(mut self, session: &Host) -> Self {
        self.shared = session.shared.clone();
        self.owns_jobs = false;
        self
    }

    /// Commands run under `shell_path` (the `shellPath` setting), resolved for each command as TypeScript's
    /// `createLocalBashOperations({ shellPath })` does: a path that does not exist fails the command.
    pub fn with_shell_path(mut self, shell_path: Option<String>) -> Self {
        self.shell_path = shell_path;
        self
    }

    pub(crate) fn shell(&self) -> Result<shell::ShellConfig, String> {
        self.shell_named(self.shell_path.as_deref())
    }

    /// The shell `custom` names, else the default one, with `bash` looked up on the base environment's PATH.
    pub(crate) fn shell_named(&self, custom: Option<&str>) -> Result<shell::ShellConfig, String> {
        match &self.base_env {
            Some(env) => shell::shell_config_on_path(custom, path_of(env).as_deref()),
            None => shell::system_shell_config(custom),
        }
    }

    /// A request of `lane`'s kernel: its jobs belong to it (and to its root turn), and a lane other than the root's
    /// sees only its own.
    pub fn handle_lane(
        &self,
        lane: &str,
        kind: &str,
        payload: Map<String, Value>,
        signal: &Signal,
    ) -> Result<Value, String> {
        if kind == "files.before_write" {
            return self.handle_before_write(lane, &payload);
        }
        if kind == "files.after_read" {
            return self.handle_after_read(lane, &payload);
        }
        if matches!(kind, "bash" | "shell.run")
            && let Some(Value::String(command)) = payload.get("command")
            && let Some(reason) = self.guard.before_shell(lane, command)
        {
            return Err(format!("bash command was not run: {reason}"));
        }
        let requested = payload.get("command").and_then(Value::as_str).map(str::to_string);
        let mut result = self.dispatch_shell(lane, kind, payload, signal)?;
        self.annotate_shell_result(kind, requested, &mut result);
        Ok(result)
    }

    fn handle_before_write(&self, lane: &str, payload: &Map<String, Value>) -> Result<Value, String> {
        let writes = match payload.get("writes") {
            Some(Value::Array(writes)) if (1..=64).contains(&writes.len()) => writes,
            _ => return Err("files.before_write needs 1 to 64 writes".into()),
        };
        let mut proposed = Vec::new();
        for write in writes {
            match (write.get("path"), write.get("content")) {
                (Some(Value::String(path)), Some(Value::String(content)))
                    if !path.is_empty() && !path.contains('\0') =>
                {
                    proposed.push((path.as_str(), content.as_str()));
                }
                _ => return Err("files.before_write writes need a path and text content".into()),
            }
        }
        let results: Vec<Value> = proposed
            .into_iter()
            .map(|(path, content)| {
                let result = self.guard.before_write(lane, path, content);
                if result["blocked"] != true {
                    let path = file_hooks::resolve_lexical(&self.cwd, path);
                    self.shared.writes.record(lane, &path, content);
                }
                result
            })
            .collect();
        Ok(json!({ "results": results }))
    }

    fn handle_after_read(&self, lane: &str, payload: &Map<String, Value>) -> Result<Value, String> {
        let path = payload
            .get("path")
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty() && !p.contains('\0'))
            .ok_or("files.after_read needs a non-empty path")?;
        let content = payload
            .get("content")
            .and_then(Value::as_str)
            .ok_or("files.after_read needs text content")?;
        let notes = self.guard.after_read(lane, path, content);
        Ok(json!({ "notes": notes }))
    }

    fn annotate_shell_result(&self, kind: &str, requested: Option<String>, result: &mut Value) {
        if !matches!(
            kind,
            "bash" | "shell.run" | "shell.result" | "shell.get" | "shell.cancel"
        ) {
            return;
        }
        let command = requested.unwrap_or_else(|| result["command"].as_str().unwrap_or_default().to_string());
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
        payload: Map<String, Value>,
        signal: &Signal,
    ) -> Result<Value, String> {
        match kind {
            "bash" => self.dispatch_bash(lane, &payload, signal),
            "shell.run" => self.shell_run(lane, kind, &payload, signal),
            "shell.result" => self.shell_result(lane, kind, &payload, signal),
            "shell.get" | "shell.cancel" | "shell.read" => self.shell_job_action(lane, kind, &payload),
            "shell.list" => self.shell_list(lane, kind, &payload),
            other => Err(unknown_kind(other)),
        }
    }

    fn dispatch_bash(&self, lane: &str, payload: &Map<String, Value>, signal: &Signal) -> Result<Value, String> {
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
        payload: &Map<String, Value>,
        signal: &Signal,
    ) -> Result<Value, String> {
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
        payload: &Map<String, Value>,
        signal: &Signal,
    ) -> Result<Value, String> {
        kernel::ops::fields(kind, payload)?;
        let job = self.find_job(lane, payload.get("id"))?;
        if sync::lock(&job.record).status == journal::Status::Running {
            wait(&job, wait_seconds(payload.get("wait"), "wait")?, signal);
        }
        Ok(snapshot(&job))
    }

    fn shell_job_action(&self, lane: &str, kind: &str, payload: &Map<String, Value>) -> Result<Value, String> {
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

    fn shell_list(&self, lane: &str, kind: &str, payload: &Map<String, Value>) -> Result<Value, String> {
        kernel::ops::fields(kind, payload)?;
        let jobs = sync::lock(&self.shared.jobs).clone();
        Ok(Value::Array(
            jobs.iter()
                .rev()
                .filter(|job| visible(job, lane))
                .map(|job| {
                    let mut snapshot = snapshot(job);
                    snapshot["text"] = Value::Null;
                    snapshot
                })
                .collect(),
        ))
    }

    /// A user's own command (RPC `bash`, the TUI's `!`; AgentSession `executeBash`): the shell guard, then the
    /// blocking bash, each cleaned output chunk passed to `on_chunk` as it arrives (bash-executor.ts `onChunk`, which
    /// AgentSession streams as `bash_execution_update`).
    pub fn user_bash(&self, command: &str, signal: &Signal, on_chunk: &mut dyn FnMut(&str)) -> Result<Value, String> {
        if let Some(reason) = self.guard.before_shell(kernel::ROOT_LANE, command) {
            return Err(format!("bash command was not run: {reason}"));
        }
        let mut payload = Map::new();
        payload.insert("command".into(), command.into());
        self.blocking_bash(&payload, signal, on_chunk)
    }

    /// host-bash.ts runHostBash over bash-executor.ts: wait for the command, keep the tail, spill the whole output.
    fn blocking_bash(
        &self,
        payload: &Map<String, Value>,
        signal: &Signal,
        on_chunk: &mut dyn FnMut(&str),
    ) -> Result<Value, String> {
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
        Ok(json!({
            "output": output,
            "exit_code": if stopped { None } else { exit.code },
            "cancelled": stopped && !exit.timed_out,
            "timed_out": exit.timed_out,
            "truncated": truncated,
            "full_output_path": full_output_path,
        }))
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
    fn handle(&self, kind: &str, payload: Map<String, Value>, signal: &Signal) -> Result<Value, String> {
        self.handle_lane(kernel::ROOT_LANE, kind, payload, signal)
    }
}

impl Drop for Host {
    /// Worker shutdown: stop every running job, unless they were released to the next owner.
    fn drop(&mut self) {
        if self.owns_jobs && !self.shared.released.load(Ordering::SeqCst) {
            self.stop_jobs();
        }
    }
}
