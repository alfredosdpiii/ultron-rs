//! Process terminal control: raw mode via `proc_shim::termios`, escape-sequence writes,
//! terminal size lookup, and a background input pump over [`StdinBuffer`].

use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use proc_shim::{RawGuard, tcset_raw};

use crate::keyboard_protocol::KeyboardProtocol;
use crate::stdin_buffer::{StdinBuffer, StdinEvent};

pub const TUI_ESC_TIMEOUT_ENV: &str = "PI_TUI_ESC_TIMEOUT";

/// Escape-sequence terminal writer with RAII raw-mode guard and Kitty keyboard protocol state.
pub struct Terminal<W: Write> {
    pub out: W,
    pub keyboard: KeyboardProtocol,
    raw_guard: Option<RawGuard>,
}

impl<W: Write> Terminal<W> {
    pub fn new(out: W) -> Self {
        Self {
            out,
            keyboard: KeyboardProtocol::new(),
            raw_guard: None,
        }
    }

    pub fn write(&mut self, data: &str) -> io::Result<()> {
        self.out.write_all(data.as_bytes())?;
        self.out.flush()
    }

    /// Enter raw mode on stdin (when `raw`) and enable bracketed paste.
    pub fn start(&mut self, raw: bool) -> io::Result<()> {
        if raw && self.raw_guard.is_none() {
            let guard = tcset_raw(io::stdin().as_raw_fd())?;
            self.raw_guard = Some(guard);
        }
        self.write("\x1b[?2004h")
    }

    /// Push and query Kitty keyboard protocol flags with a DA sentinel.
    pub fn start_keyboard_protocol(&mut self) -> io::Result<()> {
        let query = self.keyboard.query();
        self.write(query)
    }

    /// Disable bracketed paste, pop keyboard protocol flags, and restore termios settings.
    pub fn stop(&mut self) -> io::Result<()> {
        self.write("\x1b[?2004l")?;
        let keyboard = self.keyboard.stop();
        if !keyboard.is_empty() {
            self.write(&keyboard)?;
        }
        self.raw_guard.take();
        Ok(())
    }

    pub fn hide_cursor(&mut self) -> io::Result<()> {
        self.write("\x1b[?25l")
    }

    pub fn show_cursor(&mut self) -> io::Result<()> {
        self.write("\x1b[?25h")
    }
}

/// Terminal `(columns, rows)`: `TIOCGWINSZ` on stdout/stdin, else `$COLUMNS`/`$LINES`, else `(80, 24)`.
pub fn size() -> (u16, u16) {
    if let Ok(dims) = proc_shim::winsize(io::stdout().as_raw_fd()) {
        return dims;
    }
    if let Ok(dims) = proc_shim::winsize(io::stdin().as_raw_fd()) {
        return dims;
    }
    let read_dim = |key: &str, default: u16| {
        std::env::var(key)
            .ok()
            .and_then(|val| val.parse().ok())
            .filter(|&val| val > 0)
            .unwrap_or(default)
    };
    (read_dim("COLUMNS", 80), read_dim("LINES", 24))
}

fn deliver(events: Vec<StdinEvent>, tx: &mpsc::Sender<String>) -> bool {
    events.into_iter().all(|event| {
        let data = match event {
            StdinEvent::Data(seq) => seq,
            StdinEvent::Paste(body) => format!("\x1b[200~{body}\x1b[201~"),
        };
        tx.send(data).is_ok()
    })
}

/// How long a lone ESC waits before flushing as the Escape key: `PI_TUI_ESC_TIMEOUT` (ms),
/// else 100 ms over SSH (`SSH_CONNECTION` or `SSH_TTY`), else 10 ms.
pub fn resolve_escape_timeout(env: &dyn Fn(&str) -> Option<String>) -> Duration {
    let configured = js_number(env(TUI_ESC_TIMEOUT_ENV).as_deref());
    if configured.is_finite() && configured > 0.0 {
        return Duration::from_secs_f64(configured / 1000.0);
    }
    let is_set = |name: &str| env(name).is_some_and(|val| !val.is_empty());
    if is_set("SSH_CONNECTION") || is_set("SSH_TTY") {
        return Duration::from_millis(100);
    }
    Duration::from_millis(10)
}

fn js_number(value: Option<&str>) -> f64 {
    let Some(value) = value else {
        return f64::NAN;
    };
    let text = value.trim();
    if text.is_empty() {
        return 0.0;
    }
    for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if let Some(digits) = text
            .get(..2)
            .filter(|head| head.eq_ignore_ascii_case(prefix))
            .map(|_| &text[2..])
        {
            return u64::from_str_radix(digits, radix).map_or(f64::NAN, |num| num as f64);
        }
    }
    match text.trim_start_matches(['+', '-']) {
        "Infinity" => {
            if text.starts_with('-') {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            }
        }
        rest if rest
            .chars()
            .all(|ch| ch.is_ascii_digit() || matches!(ch, '.' | 'e' | 'E' | '+' | '-')) =>
        {
            text.parse().unwrap_or(f64::NAN)
        }
        _ => f64::NAN,
    }
}

/// Read `input` on a background thread, decode via [`StdinBuffer`], and send each sequence.
pub fn spawn_input_pump<R: Read + Send + 'static>(mut input: R) -> Receiver<String> {
    let (bytes_tx, bytes_rx) = mpsc::channel::<Vec<u8>>();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(count) = input.read(&mut buf) {
            if count == 0 || bytes_tx.send(buf[..count].to_vec()).is_err() {
                break;
            }
        }
    });
    thread::spawn(move || {
        let timeout = resolve_escape_timeout(&|key| std::env::var(key).ok());
        let mut buffer = StdinBuffer::new().with_escape_timeout(timeout);
        loop {
            let chunk = match buffer.flush_after() {
                Some(wait) => bytes_rx.recv_timeout(wait),
                None => bytes_rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            let events = match chunk {
                Ok(bytes) => buffer.process_bytes(&bytes),
                Err(RecvTimeoutError::Timeout) => {
                    buffer.flush().into_iter().map(StdinEvent::Data).collect()
                }
                Err(RecvTimeoutError::Disconnected) => {
                    let flushed = buffer.flush().into_iter().map(StdinEvent::Data).collect();
                    deliver(flushed, &tx);
                    break;
                }
            };
            if !deliver(events, &tx) {
                break;
            }
        }
    });
    rx
}

/// [`spawn_input_pump`] reading from process stdin.
pub fn spawn_stdin_pump() -> Receiver<String> {
    spawn_input_pump(io::stdin())
}
