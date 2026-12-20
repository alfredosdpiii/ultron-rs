//! Child processes with a bound: [`run`] spawns a command, feeds its stdin, drains its output
//! while it runs, and stops it past a timeout or on cancel. [`Watched`] observes exit via
//! `waitid` with `WNOWAIT` so the pid is never reaped before a concurrent signal completes.

use std::io::{Read, Write};
use proc_shim::command::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::Sig;

/// Grace period for output pipes to close after the child has been reaped.
pub const PIPE_GRACE: Duration = Duration::from_secs(2);

const READ_CHUNK_BYTES: usize = 64 * 1024;

/// How a child run is bounded and stopped.
#[derive(Clone, Copy, Debug, Default)]
pub struct Bound {
    /// Stopped once it runs longer than this duration.
    pub timeout: Option<Duration>,
    pub stop: Stop,
    /// At most this many trailing bytes of each stream are kept (`None` keeps all).
    pub keep: Option<usize>,
}

/// How a child process is stopped.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stop {
    /// Run the child in its own process group and signal the whole group.
    pub group: bool,
    /// Send SIGTERM first and SIGKILL after this grace (`None` sends SIGKILL at once).
    pub term_grace: Option<Duration>,
}

/// Why a child run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// Exited on its own (`None` if its status could not be read).
    Exited(Option<ExitStatus>),
    TimedOut,
    Cancelled,
}

/// Output and termination reason from [`run`] or [`Running::finish`].
#[derive(Debug)]
pub struct Output {
    pub end: End,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// True when output was truncated by [`Bound::keep`].
    pub cut: bool,
}

impl Output {
    /// Exit status if the child exited on its own.
    pub fn status(&self) -> Option<ExitStatus> {
        match self.end {
            End::Exited(status) => status,
            End::TimedOut | End::Cancelled => None,
        }
    }

    /// True if the child exited on its own with status 0.
    pub fn success(&self) -> bool {
        self.status().is_some_and(|status| status.success())
    }

    pub fn code(&self) -> Option<i32> {
        self.status().and_then(|status| status.code())
    }
}

/// Runs `command` to completion under `bound`.
pub fn run(command: &mut Command, input: Option<&[u8]>, bound: Bound) -> std::io::Result<Output> {
    Ok(start(command, input, bound)?.finish())
}

/// Spawns `command`, starts feeding `input` (if any), and drains piped stdout/stderr.
pub fn start(
    command: &mut Command,
    input: Option<&[u8]>,
    bound: Bound,
) -> std::io::Result<Running> {
    let stdin_cfg = if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    command.stdin(stdin_cfg);
    if bound.stop.group {
        command.process_group(0);
    }

    let mut child = command.spawn()?;
    if let (Some(mut stdin), Some(input)) = (child.stdin.take(), input) {
        let owned = input.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&owned);
        });
    }

    let (sender, done) = mpsc::channel();
    let streams: [Option<Box<dyn Read + Send>>; 2] = [
        child.stdout.take().map(|out| Box::new(out) as Box<dyn Read + Send>),
        child.stderr.take().map(|err| Box::new(err) as Box<dyn Read + Send>),
    ];
    let kept: [Arc<Mutex<Kept>>; 2] = Default::default();
    let mut readers = 0;

    for (stream, slot) in streams.into_iter().zip(&kept) {
        let Some(stream) = stream else { continue };
        let (sender, slot) = (sender.clone(), slot.clone());
        readers += 1;
        std::thread::spawn(move || {
            read_kept(stream, &slot, bound.keep);
            let _ = sender.send(());
        });
    }

    Ok(Running {
        watched: Watched::new(child),
        bound,
        kept,
        done,
        readers,
    })
}

#[derive(Default)]
struct Kept {
    bytes: Vec<u8>,
    cut: bool,
}

impl Kept {
    fn take(slot: &Mutex<Kept>, keep: Option<usize>) -> Kept {
        let mut kept = std::mem::take(&mut *slot.lock().unwrap_or_else(PoisonError::into_inner));
        if let Some(limit) = keep
            && kept.bytes.len() > limit
        {
            kept.bytes.drain(..kept.bytes.len() - limit);
            kept.cut = true;
        }
        kept
    }
}

/// A child spawned by [`start`].
pub struct Running {
    watched: Watched,
    bound: Bound,
    kept: [Arc<Mutex<Kept>>; 2],
    done: mpsc::Receiver<()>,
    readers: usize,
}

impl Running {
    /// Handle for observing or cancelling the child from another thread.
    pub fn watched(&self) -> &Watched {
        &self.watched
    }

    /// Waits until the child exits, times out, or is cancelled, then collects its output.
    pub fn finish(self) -> Output {
        let deadline = self.bound.timeout.map(|timeout| Instant::now() + timeout);
        let end = match self.watched.wait_until(deadline) {
            Waited::Ended(status) => End::Exited(status),
            Waited::Cancelled => End::Cancelled,
            Waited::Running => End::TimedOut,
        };

        if !matches!(end, End::Exited(_)) {
            self.watched.stop(self.bound.stop);
            self.watched.wait();
        }

        let grace = Instant::now() + PIPE_GRACE;
        for _ in 0..self.readers {
            let remaining = grace.saturating_duration_since(Instant::now());
            if self.done.recv_timeout(remaining).is_err() {
                break;
            }
        }

        let [stdout, stderr] = self
            .kept
            .each_ref()
            .map(|slot| Kept::take(slot, self.bound.keep));
        Output {
            end,
            stdout: stdout.bytes,
            stderr: stderr.bytes,
            cut: stdout.cut || stderr.cut,
        }
    }
}

/// Drains `stream` into `slot`, retaining at most roughly twice `keep` bytes while streaming.
fn read_kept(mut stream: impl Read, slot: &Mutex<Kept>, keep: Option<usize>) {
    let mut chunk = [0u8; READ_CHUNK_BYTES];
    loop {
        let count = match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        append_kept(slot, &chunk[..count], keep);
    }
}

fn append_kept(slot: &Mutex<Kept>, bytes: &[u8], keep: Option<usize>) {
    let mut kept = slot.lock().unwrap_or_else(PoisonError::into_inner);
    kept.bytes.extend_from_slice(bytes);
    let Some(limit) = keep else { return };
    if kept.bytes.len() > limit.saturating_mul(2).max(READ_CHUNK_BYTES) {
        let excess = kept.bytes.len() - limit;
        kept.bytes.drain(..excess);
        kept.cut = true;
    }
}

#[derive(Default)]
struct State {
    reaped: Option<Option<ExitStatus>>,
    cancelled: bool,
}

enum Waited {
    Ended(Option<ExitStatus>),
    Cancelled,
    Running,
}

/// A spawned child observed by a dedicated wait thread. Clones share the same child.
#[derive(Clone)]
pub struct Watched {
    pid: i32,
    shared: Arc<(Mutex<State>, Condvar)>,
}

impl Watched {
    /// Takes ownership of `child` (take its stdio pipes first) and begins watching its exit.
    pub fn new(mut child: Child) -> Self {
        let pid = child.id() as i32;
        let shared: Arc<(Mutex<State>, Condvar)> = Arc::default();
        let waiter = shared.clone();

        std::thread::spawn(move || {
            let _ = proc_shim::wait_nowait(pid);
            let mut state = waiter.0.lock().unwrap_or_else(PoisonError::into_inner);
            state.reaped = Some(child.wait().ok());
            drop(state);
            waiter.1.notify_all();
        });

        Self { pid, shared }
    }

    pub fn id(&self) -> u32 {
        self.pid.unsigned_abs()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.shared.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Exit status once the child has ended (`None` while running or if unreadable).
    pub fn status(&self) -> Option<ExitStatus> {
        self.state().reaped.flatten()
    }

    pub fn ended(&self) -> bool {
        self.state().reaped.is_some()
    }

    /// Blocks until the child has ended and returns its exit status.
    pub fn wait(&self) -> Option<ExitStatus> {
        let state = self.state();
        let state = self
            .shared
            .1
            .wait_while(state, |state| state.reaped.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        state.reaped.flatten()
    }

    /// Blocks until the child ends or `timeout` elapses; returns whether it ended.
    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        let state = self.state();
        let (state, _) = self
            .shared
            .1
            .wait_timeout_while(state, timeout, |state| state.reaped.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        state.reaped.is_some()
    }

    /// Wakes a waiting [`Running::finish`], which then stops the child.
    pub fn cancel(&self) {
        self.state().cancelled = true;
        self.shared.1.notify_all();
    }

    fn wait_until(&self, deadline: Option<Instant>) -> Waited {
        let mut state = self.state();
        loop {
            if let Some(status) = state.reaped {
                return Waited::Ended(status);
            }
            if state.cancelled {
                return Waited::Cancelled;
            }
            let Some(next) = self.wait_step(state, deadline) else {
                return Waited::Running;
            };
            state = next;
        }
    }

    fn wait_step<'a>(
        &'a self,
        state: std::sync::MutexGuard<'a, State>,
        deadline: Option<Instant>,
    ) -> Option<std::sync::MutexGuard<'a, State>> {
        let condvar = &self.shared.1;
        let Some(deadline) = deadline else {
            return Some(condvar.wait(state).unwrap_or_else(PoisonError::into_inner));
        };
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        let (next, _) = condvar
            .wait_timeout(state, left)
            .unwrap_or_else(PoisonError::into_inner);
        Some(next)
    }

    fn signal(&self, signal: Sig, group: bool) {
        let state = self.state();
        if state.reaped.is_none() {
            let raw = signal as i32;
            let _ = if group {
                proc_shim::kill_pg(self.pid, raw)
            } else {
                proc_shim::kill(self.pid, raw)
            };
        }
    }

    /// Stops the child according to `stop`, returning once it exits or SIGKILL is sent.
    pub fn stop(&self, stop: Stop) {
        if let Some(grace) = stop.term_grace {
            self.signal(Sig::SIGTERM, stop.group);
            if self.wait_timeout(grace) {
                return;
            }
        }
        self.signal(Sig::SIGKILL, stop.group);
    }
}
