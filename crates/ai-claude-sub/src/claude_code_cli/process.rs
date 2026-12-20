//! Concurrency limiting, `claude` child process management, and warm spare pool.

use super::probe::tail;
use super::{EXIT_GRACE, Env, KILL_GRACE, RuntimeConfig, STDERR_TAIL_CHARS};
use crate::async_ext::{AsyncNotify, Either, select2};
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write as _};
use std::path::Path;
use proc_shim::command::{ChildStdin, Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use ultron_json::JsonValue;

#[derive(Default)]
struct Limiter {
    active: Mutex<u64>,
    notify: AsyncNotify,
}

static LIMITER: LazyLock<Arc<Limiter>> = LazyLock::new(|| Arc::new(Limiter::default()));

pub(super) struct Permit(Arc<Limiter>);

impl Drop for Permit {
    fn drop(&mut self) {
        *jsrt::sync::lock(&self.0.active) -= 1;
        self.0.notify.notify_one();
    }
}

pub(super) async fn acquire(
    limit: u64,
    signal: Option<&ai_types::http::AbortSignal>,
) -> Result<Permit, String> {
    let limiter = LIMITER.clone();
    loop {
        let generation = limiter.notify.snapshot();
        {
            let mut active = jsrt::sync::lock(&limiter.active);
            if *active < limit {
                *active += 1;
                return Ok(Permit(limiter.clone()));
            }
        }
        match select2(
            limiter.notify.notified(generation),
            ai_types::http::cancelled(signal),
        )
        .await
        {
            Either::First(()) => {}
            Either::Second(()) => return Err(ai_anthropic::provider::OPERATION_ABORTED.into()),
        }
    }
}

pub(super) enum ChildEvent {
    Line(JsonValue),
    Exited(Option<i32>, Option<i32>),
}

/// One `claude` process: stdout JSON lines become events; stderr keeps a bounded tail.
pub struct CliProcess {
    /// `None` when it could not be spawned ([`CliProcess::spawn_error`]).
    child: Option<signals::child::Watched>,
    stdin: Option<ChildStdin>,
    pub(super) events: ultron_async::channel::Receiver<ChildEvent>,
    pub(super) stderr: Arc<Mutex<String>>,
    pub(super) spawn_error: Option<String>,
}

const STOP: signals::child::Stop = signals::child::Stop {
    group: true,
    term_grace: Some(KILL_GRACE),
};

impl CliProcess {
    pub(super) fn spawn(bin: &str, args: &[String], env: &Env, cwd: &Path) -> Self {
        let (sender, events) = ultron_async::unbounded_channel();
        let stderr_tail = Arc::new(Mutex::new(String::new()));
        let spawned = Command::new(bin)
            .args(args)
            .env_clear()
            .envs(env)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn();

        let mut child = match spawned {
            Ok(child) => child,
            Err(error) => {
                let _ = sender.send(ChildEvent::Exited(None, None));
                return CliProcess {
                    child: None,
                    stdin: None,
                    events,
                    stderr: stderr_tail,
                    spawn_error: Some(error.to_string()),
                };
            }
        };

        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let child = signals::child::Watched::new(child);
        let (stderr_closed, stderr_done) = std::sync::mpsc::channel::<()>();

        if let Some(stderr) = stderr {
            spawn_stderr_tail(stderr, stderr_tail.clone(), stderr_closed);
        }
        spawn_stdout_pump(stdout, child.clone(), stderr_done, sender);

        CliProcess {
            child: Some(child),
            stdin,
            events,
            stderr: stderr_tail,
            spawn_error: None,
        }
    }

    fn alive(&self) -> bool {
        self.child.as_ref().is_some_and(|child| !child.ended())
    }

    pub(super) fn send(&mut self, message: &JsonValue) {
        if let Some(stdin) = self.stdin.as_mut() {
            let _ = writeln!(stdin, "{message}");
            let _ = stdin.flush();
        }
    }

    /// Close stdin so the CLI exits cleanly; stop it if it lingers past [`EXIT_GRACE`].
    pub(super) fn finish(mut self) {
        self.stdin.take();
        let Some(child) = self.child.clone() else {
            return;
        };
        std::thread::spawn(move || {
            if !child.wait_timeout(EXIT_GRACE) {
                child.stop(STOP);
            }
        });
    }

    /// SIGTERM to the process group, SIGKILL after [`KILL_GRACE`].
    pub(super) fn kill(&self) {
        if let Some(child) = self.child.clone().filter(|_| self.alive()) {
            std::thread::spawn(move || child.stop(STOP));
        }
    }
}

fn spawn_stderr_tail(
    stderr: proc_shim::command::ChildStderr,
    tail_buffer: Arc<Mutex<String>>,
    stderr_closed: std::sync::mpsc::Sender<()>,
) {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut chunk = String::new();
        while reader.read_line(&mut chunk).is_ok_and(|count| count > 0) {
            let mut buffer = jsrt::sync::lock(&tail_buffer);
            let joined = format!("{buffer}{chunk}");
            *buffer = tail(&joined, STDERR_TAIL_CHARS);
            chunk.clear();
        }
        drop(stderr_closed);
    });
}

fn pump_stdout_lines(
    stdout: proc_shim::command::ChildStdout,
    sender: &ultron_async::channel::Sender<ChildEvent>,
) {
    for line in BufReader::new(stdout).lines() {
        let Ok(line) = line else { break };
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        if let Ok(value) = ultron_json::parse(trimmed) {
            let _ = sender.send(ChildEvent::Line(value));
        }
    }
}

fn spawn_stdout_pump(
    stdout: Option<proc_shim::command::ChildStdout>,
    child: signals::child::Watched,
    stderr_done: std::sync::mpsc::Receiver<()>,
    sender: ultron_async::channel::Sender<ChildEvent>,
) {
    std::thread::spawn(move || {
        if let Some(stdout) = stdout {
            pump_stdout_lines(stdout, &sender);
        }
        let status = child.wait();
        let _ = stderr_done.recv_timeout(signals::child::PIPE_GRACE);
        let _ = sender.send(ChildEvent::Exited(
            status.and_then(|exit| exit.code()),
            status.and_then(|exit| exit.signal()),
        ));
    });
}

const MAX_PROVEN_KEYS: usize = 256;
const SPARE_REAP_INTERVAL: Duration = Duration::from_secs(5);

struct Spare {
    key: String,
    process: CliProcess,
    expires: Instant,
}

static SPARES: LazyLock<Mutex<Vec<Spare>>> = LazyLock::new(Mutex::default);
static SPARE_REAPER: std::sync::OnceLock<()> = std::sync::OnceLock::new();
pub(super) static PROVEN_KEYS: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

pub(super) fn record_proven_key(key: &str) {
    let mut keys = jsrt::sync::lock(&PROVEN_KEYS);
    if keys.len() >= MAX_PROVEN_KEYS && !keys.contains(key) {
        keys.clear();
    }
    keys.insert(key.to_string());
}

fn reap_expired_spares(spares: &mut Vec<Spare>, now: Instant) {
    spares.retain(|spare| {
        let keep = spare.expires > now && spare.process.alive();
        if !keep {
            spare.process.kill();
        }
        keep
    });
}

fn spare_reaper_loop() {
    loop {
        std::thread::sleep(SPARE_REAP_INTERVAL);
        let mut spares = jsrt::sync::lock(&SPARES);
        if !spares.is_empty() {
            reap_expired_spares(&mut spares, Instant::now());
        }
    }
}

fn ensure_spare_reaper() {
    SPARE_REAPER.get_or_init(|| {
        let _ = std::thread::Builder::new()
            .name("claude-cli-spare-reaper".into())
            .spawn(spare_reaper_loop);
    });
}

pub(super) fn take_spare(key: &str) -> Option<CliProcess> {
    let mut spares = jsrt::sync::lock(&SPARES);
    let mut index = 0;
    while index < spares.len() {
        if spares[index].key != key {
            index += 1;
            continue;
        }
        let spare = spares.remove(index);
        if spare.process.alive() && spare.expires > Instant::now() {
            return Some(spare.process);
        }
        spare.process.kill();
    }
    None
}

pub(super) fn start_spare(
    key: &str,
    bin: &str,
    args: &[String],
    env: &Env,
    cwd: &Path,
    config: RuntimeConfig,
) {
    if config.warm_spares == 0 {
        return;
    }
    ensure_spare_reaper();

    let mut spares = jsrt::sync::lock(&SPARES);
    let now = Instant::now();
    reap_expired_spares(&mut spares, now);
    if spares.iter().any(|spare| spare.key == key) {
        return;
    }

    while spares.len() as u64 >= config.warm_spares {
        let oldest = spares.remove(0);
        oldest.process.kill();
    }
    spares.push(Spare {
        key: key.to_string(),
        process: CliProcess::spawn(bin, args, env, cwd),
        expires: now + Duration::from_millis(config.warm_ttl_ms),
    });
}

pub(super) fn reset_process_state() {
    jsrt::sync::lock(&PROVEN_KEYS).clear();
    for spare in jsrt::sync::lock(&SPARES).drain(..) {
        spare.process.kill();
    }
}

/// Active requests in flight and live warm spares.
pub fn claude_code_cli_stats() -> (u64, usize) {
    let in_flight = *jsrt::sync::lock(&LIMITER.active);
    let spares = jsrt::sync::lock(&SPARES)
        .iter()
        .filter(|spare| spare.process.alive())
        .count();
    (in_flight, spares)
}
