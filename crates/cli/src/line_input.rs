//! A one-line answer read from the terminal that can be given up: Esc or Ctrl+C cancels it, and the caller's `stop`
//! (the flow finished another way, or its time ran out) ends it within one poll. The read happens on the caller's
//! thread, byte by byte as they arrive, so nothing is left reading stdin afterwards to swallow later input (the
//! TypeScript prompt is a `readline.question` with an abort signal, closed when the sign-in ends).
//!
//! The terminal is in non-canonical mode without echo or signals while the line is read; the typed text is echoed
//! here and the mode restored after.

use std::io::Write;
use std::time::Duration;

/// How long one wait for input lasts before `stop` is checked again.
pub const POLL: Duration = Duration::from_millis(50);

pub trait Input {
    /// The bytes available within `timeout`: `None` when none came, an empty vector at the end of the input.
    fn wait(&mut self, timeout: Duration) -> std::io::Result<Option<Vec<u8>>>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum LineRead {
    /// Enter: the text typed.
    Line(String),
    /// Esc or Ctrl+C.
    Cancelled,
    /// The input ended (Ctrl+D on an empty line, a closed stdin, a read error).
    Closed,
    Stopped,
}

fn skip_escape_sequence(bytes: &[u8], i: &mut usize) -> bool {
    match bytes.get(*i) {
        Some(b'[') => {
            *i += 1;
            while *i < bytes.len() && !(0x40..=0x7e).contains(&bytes[*i]) {
                *i += 1;
            }
            *i += 1;
            true
        }
        Some(b'O') => {
            *i += 2;
            true
        }
        _ => false,
    }
}

fn pop_utf8_char(line: &mut Vec<u8>, echo: &mut dyn Write) {
    while line.last().is_some_and(|b| b & 0xc0 == 0x80) {
        line.pop();
    }
    if line.pop().is_some() {
        let _ = echo.write_all(b"\x08 \x08");
    }
}

fn handle_control_byte(
    byte: u8,
    bytes: &[u8],
    i: &mut usize,
    line: &mut Vec<u8>,
    echo: &mut dyn Write,
) -> Option<LineRead> {
    match byte {
        b'\r' | b'\n' => {
            let _ = echo.write_all(b"\r\n");
            let _ = echo.flush();
            Some(LineRead::Line(String::from_utf8_lossy(line).into_owned()))
        }
        0x03 => Some(LineRead::Cancelled),
        0x1b if !skip_escape_sequence(bytes, i) => Some(LineRead::Cancelled),
        0x08 => {
            pop_utf8_char(line, echo);
            None
        }
        0x04 if line.is_empty() => Some(LineRead::Closed),
        _ => None,
    }
}

fn process_bytes(bytes: &[u8], line: &mut Vec<u8>, echo: &mut dyn Write) -> Option<LineRead> {
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        i += 1;
        if byte == 0x7f {
            pop_utf8_char(line, echo);
        } else if byte < 0x20 {
            if let Some(done) = handle_control_byte(byte, bytes, &mut i, line, echo) {
                return Some(done);
            }
        } else {
            line.push(byte);
            let _ = echo.write_all(&[byte]);
        }
    }
    None
}

/// Read one line from `input`, echoing it to `echo`, until Enter, Esc/Ctrl+C, the end of the input or `stop()`.
pub fn read_line(input: &mut dyn Input, echo: &mut dyn Write, stop: &dyn Fn() -> bool) -> LineRead {
    let mut line: Vec<u8> = Vec::new();
    loop {
        if stop() {
            return LineRead::Stopped;
        }
        let bytes = match input.wait(POLL) {
            Ok(None) => continue,
            Ok(Some(bytes)) if bytes.is_empty() => return LineRead::Closed,
            Ok(Some(bytes)) => bytes,
            Err(_) => return LineRead::Closed,
        };
        if let Some(done) = process_bytes(&bytes, &mut line, echo) {
            return done;
        }
        let _ = echo.flush();
    }
}

/// The process's terminal stdin in non-canonical mode, without echo or signals, until dropped.
pub struct TerminalInput {
    saved: proc_shim::sys::Termios,
}

// Linux termios c_lflag bits and c_cc indices.
const ICANON: u32 = 0o000_0002;
const ECHO: u32 = 0o000_0010;
const ISIG: u32 = 0o000_0001;
const IEXTEN: u32 = 0o010_0000;
const VTIME: usize = 5;
const VMIN: usize = 6;

impl TerminalInput {
    pub fn open() -> std::io::Result<TerminalInput> {
        use std::os::fd::AsRawFd;
        let fd = std::io::stdin().as_raw_fd();
        let saved = proc_shim::tcget(fd)?;
        let mut raw = saved;
        raw.c_lflag &= !(ICANON | ECHO | ISIG | IEXTEN);
        raw.c_cc[VMIN] = 1;
        raw.c_cc[VTIME] = 0;
        proc_shim::tcset(fd, &raw)?;
        Ok(TerminalInput { saved })
    }
}

impl Drop for TerminalInput {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        let _ = proc_shim::tcset(std::io::stdin().as_raw_fd(), &self.saved);
    }
}

impl Input for TerminalInput {
    fn wait(&mut self, timeout: Duration) -> std::io::Result<Option<Vec<u8>>> {
        wait_fd(&std::io::stdin(), timeout)
    }
}

/// Poll `fd` for up to `timeout`; read only what is there (straight from the descriptor, so no buffer keeps bytes a
/// later reader should get).
fn wait_fd(fd: &impl std::os::fd::AsFd, timeout: Duration) -> std::io::Result<Option<Vec<u8>>> {
    use std::os::fd::AsRawFd;
    let raw_fd = fd.as_fd().as_raw_fd();
    let epoll = linux_shim::Epoll::new()?;
    let interest = linux_shim::Interest {
        readable: true,
        writable: false,
    };
    match epoll.add(raw_fd, 1, interest) {
        Ok(()) => {
            let mut events = Vec::new();
            match epoll.wait(&mut events, Some(timeout)) {
                Ok(0) => return Ok(None),
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => return Ok(None),
                Err(e) => return Err(e),
            }
        }
        // Regular files (e.g. redirected stdin) are not epollable (EPERM) and are always readable.
        Err(e) if e.raw_os_error() == Some(1) => {}
        Err(e) => return Err(e),
    }
    let mut buf = [0u8; 1024];
    match linux_shim::fd::read_bytes(raw_fd, &mut buf) {
        Ok(n) => Ok(Some(buf[..n].to_vec())),
        Err(e) if matches!(e.kind(), std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Any readable descriptor (a pipe in tests) as [`Input`], without changing its mode.
pub struct FdInput<F: std::os::fd::AsFd>(pub F);

impl<F: std::os::fd::AsFd> Input for FdInput<F> {
    fn wait(&mut self, timeout: Duration) -> std::io::Result<Option<Vec<u8>>> {
        wait_fd(&self.0, timeout)
    }
}
