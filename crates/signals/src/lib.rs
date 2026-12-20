//! Process signal handling without `unsafe`: SIGINT, SIGTERM and SIGHUP are caught via
//! `proc_shim::SignalPipe` and read on a dedicated thread without blocking the signal mask.
//!
//! Children inherit default signal handling so timeouts and SIGTERM still reach them.
//! [`child`] runs child processes with timeout, cancel and group-stop bounds.

pub mod child;

use std::fmt;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Signals handled or sent by Ultron.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum Sig {
    SIGHUP = proc_shim::sys::SIGHUP,
    SIGINT = proc_shim::sys::SIGINT,
    SIGKILL = proc_shim::sys::SIGKILL,
    SIGTERM = proc_shim::sys::SIGTERM,
}

impl TryFrom<i32> for Sig {
    type Error = ();

    fn try_from(value: i32) -> Result<Self, Self::Error> {
        match value {
            proc_shim::sys::SIGHUP => Ok(Self::SIGHUP),
            proc_shim::sys::SIGINT => Ok(Self::SIGINT),
            proc_shim::sys::SIGKILL => Ok(Self::SIGKILL),
            proc_shim::sys::SIGTERM => Ok(Self::SIGTERM),
            _ => Err(()),
        }
    }
}

impl fmt::Display for Sig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::SIGHUP => "SIGHUP",
            Self::SIGINT => "SIGINT",
            Self::SIGKILL => "SIGKILL",
            Self::SIGTERM => "SIGTERM",
        };
        f.write_str(name)
    }
}

/// The signals caught by [`install`].
pub const HANDLED: [Sig; 3] = [Sig::SIGINT, Sig::SIGTERM, Sig::SIGHUP];

pub type Handler = Arc<dyn Fn(Sig) + Send + Sync>;

static HANDLER: Mutex<Option<Handler>> = Mutex::new(None);
static STARTED: OnceLock<()> = OnceLock::new();
static HANDLING: AtomicBool = AtomicBool::new(false);

/// Returns whether a process with `pid` exists (`kill(pid, 0)` succeeds or fails with `EPERM`).
pub fn pid_alive(pid: u32) -> bool {
    let Ok(raw) = i32::try_from(pid) else {
        return false;
    };
    if raw <= 0 {
        return false;
    }
    match proc_shim::kill(raw, 0) {
        Ok(()) => true,
        Err(error) => error.raw_os_error() == Some(proc_shim::sys::EPERM),
    }
}

/// Sends `signal` to the current process.
pub fn raise(signal: Sig) -> io::Result<()> {
    proc_shim::raise(signal as i32)
}

/// The exit code a signal ends a process with (`128 + n`: SIGINT 130, SIGTERM 143, SIGHUP 129).
pub fn exit_code(signal: Sig) -> i32 {
    128 + signal as i32
}

/// Catches [`HANDLED`] signals and starts the dispatch thread. Safe to call more than once.
pub fn install() -> Result<(), String> {
    if STARTED.get().is_some() {
        return Ok(());
    }
    let raw_signals = HANDLED.map(|signal| signal as i32);
    let pipe = proc_shim::SignalPipe::install(&raw_signals).map_err(|err| err.to_string())?;
    let _ = STARTED.set(());
    std::thread::Builder::new()
        .name("signals".into())
        .spawn(move || {
            while let Some(number) = pipe.next_signal() {
                if let Ok(signal) = Sig::try_from(number) {
                    dispatch(signal);
                }
            }
        })
        .map_err(|err| err.to_string())?;
    Ok(())
}

fn dispatch(signal: Sig) {
    let handler = HANDLER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let Some(handler) = handler else {
        die(signal);
    };
    if HANDLING.swap(true, Ordering::SeqCst) {
        std::process::exit(exit_code(signal));
    }
    std::thread::spawn(move || handler(signal));
}

/// Ends the process with `signal`'s default action, as an uncaught signal would.
fn die(signal: Sig) -> ! {
    let _ = proc_shim::emulate_default(signal as i32);
    std::process::exit(exit_code(signal));
}

/// Last handled signal received by this process (recorded inside the signal handler).
pub fn received() -> Option<Sig> {
    Sig::try_from(proc_shim::last_received()).ok()
}

/// Installs `handler` for caught signals, replacing any previous handler.
pub fn set_handler(handler: Handler) {
    *HANDLER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(handler);
}

/// Restores the default action for caught signals.
pub fn clear_handler() {
    *HANDLER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}
