//! Audited process-spawning and terminal leaf.
//!
//! Wraps `posix_spawn` (with arbitrary fd mappings into the child), `waitid`,
//! `kill`/`killpg`, and termios raw-mode toggles. In the Rattle target this
//! surface maps to the C `ffi/proc_shim` from the rewrite plan; here the same
//! symbols come from direct glibc externs. All `unsafe` lives in [`sys`].

pub mod command;
pub mod signal;
pub mod spawn;
pub mod status;
pub mod sys;
pub mod termios;

pub use signal::{SignalPipe, emulate_default, last_received};
pub use spawn::{FdAction, SpawnSpec, spawn};
pub use status::{
    ExitStatus, access_write, getgid, getpgrp, getuid, kill, kill_pg, raise, try_wait, wait,
    wait_nowait,
};
pub use termios::{RawGuard, tcget, tcset, tcset_raw, winsize};

pub(crate) use sys::last_os_error;
