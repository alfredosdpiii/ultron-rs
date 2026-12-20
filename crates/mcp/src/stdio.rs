//! Newline-delimited JSON-RPC over a child process's stdin/stdout (`transports/stdio.ts`).
//!
//! The server runs in its own process group, so closing the transport also ends the processes it
//! started (`npx`, `uvx` wrappers). Shutdown follows the spec: close stdin, wait, SIGTERM the
//! group, wait, SIGKILL.

use crate::jsonrpc::{Error, parse_message};
use crate::{Incoming, Sink, Transport};
use jsrt::sync;
use proc_shim::command::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use proc_shim::sys::{SIGKILL, SIGTERM};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use ultron_json::JsonValue;

pub const DEFAULT_MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_MAX_STDERR_BYTES: usize = 64 * 1024;
const DEFAULT_CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a server gets to exit on its own after stdin closes, before it is sent SIGTERM.
const STDIN_CLOSE_GRACE: Duration = Duration::from_millis(500);
/// How long the close of an exited server waits for the rest of its stderr.
const STDERR_DRAIN_GRACE: Duration = Duration::from_secs(2);

#[derive(Clone, Default)]
pub struct StdioOptions {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// Added to the host's environment, or the whole environment when `inherit_env` is false.
    pub env: Vec<(String, String)>,
    /// Default (None): true.
    pub inherit_env: Option<bool>,
    pub max_message_bytes: Option<usize>,
    pub max_stderr_bytes: Option<usize>,
    /// Time to wait after SIGTERM before SIGKILL. Default: 2 s.
    pub close_timeout: Option<Duration>,
}

#[derive(Default)]
struct State {
    started: bool,
    closed: bool,
    stdin: Option<ChildStdin>,
    pid: Option<u32>,
}

pub struct StdioTransport {
    options: StdioOptions,
    state: Mutex<State>,
    stderr: Arc<Mutex<Vec<u8>>>,
    /// Set once the child has exited and its stdout is drained.
    exited: Arc<(Mutex<bool>, Condvar)>,
}

fn signal_group(pid: u32, signal: i32) {
    if let Ok(pgid) = i32::try_from(pid)
        && pgid > 0
    {
        drop(proc_shim::kill_pg(pgid, signal));
    }
}

/// Splits complete lines off `buffer` and turns each into a message or an error, like
/// `handleStdout`.
fn drain_lines(buffer: &mut Vec<u8>, max: usize, emit: &dyn Fn(Incoming)) {
    loop {
        let Some(newline) = buffer.iter().position(|&byte| byte == b'\n') else {
            if buffer.len() > max {
                buffer.clear();
                emit(Incoming::Error(format!(
                    "MCP stdio message exceeds {max} bytes"
                )));
            }
            return;
        };

        let line: Vec<u8> = buffer.drain(..=newline).take(newline).collect();
        if line.len() > max {
            emit(Incoming::Error(format!(
                "MCP stdio message exceeds {max} bytes"
            )));
            continue;
        }

        let text = String::from_utf8_lossy(&line);
        let text = text.strip_suffix('\r').unwrap_or(&text);
        if text.trim().is_empty() {
            continue;
        }

        match ultron_json::parse(text)
            .map_err(|error| Error::Other(error.to_string()))
            .and_then(parse_message)
        {
            Ok(message) => emit(Incoming::Message(message)),
            Err(error) => emit(Incoming::Error(error.to_string())),
        }
    }
}

impl StdioTransport {
    pub fn new(options: StdioOptions) -> Self {
        Self {
            options,
            state: Mutex::new(State::default()),
            stderr: Arc::new(Mutex::new(Vec::new())),
            exited: Arc::new((Mutex::new(false), Condvar::new())),
        }
    }

    pub fn pid(&self) -> Option<u32> {
        sync::lock(&self.state).pid
    }

    /// The last `max_stderr_bytes` the server wrote to stderr.
    pub fn stderr(&self) -> String {
        String::from_utf8_lossy(&sync::lock(&self.stderr)).into_owned()
    }

    /// Waits up to `timeout` for the child to exit; true when it has.
    fn wait_exit(&self, timeout: Duration) -> bool {
        let (done, condvar) = &*self.exited;
        let end = Instant::now() + timeout;
        let mut guard = sync::lock(done);
        while !*guard {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            guard = condvar
                .wait_timeout(guard, left)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
        true
    }
}

fn spawn_stderr_reader(
    mut stderr: ChildStderr,
    buffer: Arc<Mutex<Vec<u8>>>,
    max: usize,
    done: std::sync::mpsc::Sender<()>,
) {
    std::thread::spawn(move || {
        let _done = done;
        let mut chunk = [0u8; 8192];
        while let Ok(count @ 1..) = stderr.read(&mut chunk) {
            let mut buffer = sync::lock(&buffer);
            buffer.extend_from_slice(&chunk[..count]);
            if buffer.len() > max {
                let excess = buffer.len() - max;
                buffer.drain(..excess);
            }
        }
    });
}

fn read_stdout_loop(
    stdout: &mut ChildStdout,
    buffer: &mut Vec<u8>,
    max: usize,
    sink: &Sink,
) {
    let mut chunk = vec![0u8; 65536];
    loop {
        match stdout.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => {
                buffer.extend_from_slice(&chunk[..count]);
                drain_lines(buffer, max, &**sink);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => {
                sink(Incoming::Error(error.to_string()));
                break;
            }
        }
    }
}

fn spawn_stdout_reader(
    mut child: Child,
    mut stdout: Option<ChildStdout>,
    max: usize,
    exited: Arc<(Mutex<bool>, Condvar)>,
    stderr_ended: std::sync::mpsc::Receiver<()>,
    sink: Sink,
) {
    let close_sink = sink.clone();
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        if let Some(stdout) = stdout.as_mut() {
            read_stdout_loop(stdout, &mut buffer, max, &sink);
        }

        drop(child.wait());
        let _ = stderr_ended.recv_timeout(STDERR_DRAIN_GRACE);
        if !String::from_utf8_lossy(&buffer).trim().is_empty() {
            sink(Incoming::Error(
                "MCP stdio server closed with an incomplete JSON-RPC message".into(),
            ));
        }

        let (done, condvar) = &*exited;
        *sync::lock(done) = true;
        condvar.notify_all();
        close_sink(Incoming::Closed);
    });
}

impl StdioTransport {
    fn spawn_child(&self) -> Result<Child, Error> {
        let mut command = Command::new(&self.options.command);
        command
            .args(&self.options.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command.process_group(0);

        if let Some(cwd) = &self.options.cwd {
            command.current_dir(cwd);
        }
        if self.options.inherit_env == Some(false) {
            command.env_clear();
        }
        command.envs(self.options.env.iter().map(|(key, val)| (key, val)));
        command
            .spawn()
            .map_err(|error| Error::Other(format!("spawn {} failed: {error}", self.options.command)))
    }
}

impl Transport for StdioTransport {
    fn start(&self, sink: Sink) -> Result<(), Error> {
        let mut state = sync::lock(&self.state);
        if state.started {
            return Err(Error::Other("MCP stdio transport already started".into()));
        }
        if state.closed {
            return Err(Error::closed());
        }
        state.started = true;
        let mut child = self.spawn_child()?;
        state.pid = Some(child.id());
        state.stdin = child.stdin.take();
        drop(state);

        let (stderr_done, stderr_ended) = std::sync::mpsc::channel::<()>();
        if let Some(stderr) = child.stderr.take() {
            let max = self
                .options
                .max_stderr_bytes
                .unwrap_or(DEFAULT_MAX_STDERR_BYTES);
            spawn_stderr_reader(stderr, self.stderr.clone(), max, stderr_done);
        }

        let stdout = child.stdout.take();
        let max = self
            .options
            .max_message_bytes
            .unwrap_or(DEFAULT_MAX_MESSAGE_BYTES);
        spawn_stdout_reader(
            child,
            stdout,
            max,
            self.exited.clone(),
            stderr_ended,
            sink,
        );
        Ok(())
    }

    fn send(&self, message: &JsonValue) -> Result<(), Error> {
        let mut state = sync::lock(&self.state);
        let ready = state.started && !state.closed;
        let Some(stdin) = state.stdin.as_mut().filter(|_| ready) else {
            return Err(Error::closed());
        };

        let mut payload = message.to_string();
        payload.push('\n');
        stdin
            .write_all(payload.as_bytes())
            .and_then(|()| stdin.flush())
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::BrokenPipe {
                    Error::closed()
                } else {
                    Error::Other(error.to_string())
                }
            })
    }

    fn close(&self) {
        let (pid, stdin) = {
            let mut state = sync::lock(&self.state);
            if state.closed {
                return;
            }
            state.closed = true;
            (state.pid, state.stdin.take())
        };
        let Some(pid) = pid else {
            return;
        };

        drop(stdin);
        let close_timeout = self.options.close_timeout.unwrap_or(DEFAULT_CLOSE_TIMEOUT);
        if !self.wait_exit(STDIN_CLOSE_GRACE.min(close_timeout)) {
            signal_group(pid, SIGTERM);
            if !self.wait_exit(close_timeout) {
                signal_group(pid, SIGKILL);
                while !self.wait_exit(Duration::from_secs(60)) {}
            }
        }
        signal_group(pid, SIGTERM);
    }
}
