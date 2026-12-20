//! Child exit observation and signaling.

use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::sys;

/// How a child process ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExitStatus {
    Exited(i32),
    Signaled(i32),
}

/// Linux `siginfo_t` field offsets used by `waitid` results.
const SI_CODE: usize = 8;
const SI_STATUS: usize = 24;

/// `si_code` values for a waited child.
const CLD_EXITED: i32 = 1;
const CLD_KILLED: i32 = 2;
const CLD_DUMPED: i32 = 3;

/// Blocks until the child exits; reports exit code or fatal signal, retrying on `EINTR`.
pub fn wait(pid: i32) -> io::Result<ExitStatus> {
    let mut info = sys::Siginfo { raw: [0; 128] };
    loop {
        // SAFETY: info is a 128-byte aligned siginfo_t buffer; waitid fills it
        // when the child referenced by pid exits.
        let result = unsafe { sys::waitid(sys::P_PID, pid as u32, &mut info, sys::WEXITED) };
        if result == 0 {
            return parse_exit(&info).ok_or_else(|| io::Error::other("no exit reported"));
        }
        let err = crate::last_os_error();
        if err.raw_os_error() != Some(sys::EINTR) {
            return Err(err);
        }
    }
}

/// Non-blocking variant of [`wait`]; `Ok(None)` while the child runs.
pub fn try_wait(pid: i32) -> io::Result<Option<ExitStatus>> {
    let mut info = sys::Siginfo { raw: [0; 128] };

    // SAFETY: same buffer contract as `wait`, with WNOHANG added so the
    // call returns immediately for a running child.
    let result = unsafe {
        sys::waitid(
            sys::P_PID,
            pid as u32,
            &mut info,
            sys::WEXITED | sys::WNOHANG,
        )
    };
    if result != 0 {
        return Err(crate::last_os_error());
    }

    Ok(parse_exit(&info))
}

fn parse_exit(info: &sys::Siginfo) -> Option<ExitStatus> {
    let code = read_i32(info, SI_CODE);
    let status = read_i32(info, SI_STATUS);

    match code {
        CLD_EXITED => Some(ExitStatus::Exited(status)),
        CLD_KILLED | CLD_DUMPED => Some(ExitStatus::Signaled(status)),
        _ => None,
    }
}

fn read_i32(info: &sys::Siginfo, offset: usize) -> i32 {
    let bytes: [u8; 4] = info.raw[offset..offset + 4].try_into().expect("4 bytes");
    i32::from_ne_bytes(bytes)
}

/// Sends `signal` to one process.
pub fn kill(pid: i32, signal: i32) -> io::Result<()> {
    // SAFETY: kill is an auditable syscall with an int pid and signal.
    let result = unsafe { sys::kill(pid, signal) };
    if result != 0 {
        return Err(crate::last_os_error());
    }

    Ok(())
}

/// Sends `signal` to every process in a group.
pub fn kill_pg(pgroup: i32, signal: i32) -> io::Result<()> {
    // SAFETY: killpg is an auditable syscall with an int group and signal.
    let result = unsafe { sys::killpg(pgroup, signal) };
    if result != 0 {
        return Err(crate::last_os_error());
    }

    Ok(())
}

/// Blocks until `pid` exits without reaping it (`WEXITED | WNOWAIT`), retrying on `EINTR`.
pub fn wait_nowait(pid: i32) -> io::Result<()> {
    let mut info = sys::Siginfo { raw: [0; 128] };
    loop {
        // SAFETY: `info` is a valid aligned `siginfo_t` buffer; `WNOWAIT` leaves
        // the child waitable so the caller can reap it under its own lock.
        let result = unsafe {
            sys::waitid(
                sys::P_PID,
                pid as u32,
                &mut info,
                sys::WEXITED | sys::WNOWAIT,
            )
        };
        if result == 0 {
            return Ok(());
        }
        let err = crate::last_os_error();
        if err.raw_os_error() != Some(sys::EINTR) {
            return Err(err);
        }
    }
}

/// Sends `signal` to the calling process.
pub fn raise(signal: i32) -> io::Result<()> {
    // SAFETY: `raise` delivers a signal to the current thread/process.
    let result = unsafe { sys::raise(signal) };
    if result != 0 {
        return Err(crate::last_os_error());
    }
    Ok(())
}

/// Real user ID of the calling process.
pub fn getuid() -> u32 {
    // SAFETY: `getuid` is always safe and cannot fail.
    unsafe { sys::getuid() }
}

/// Real group ID of the calling process.
pub fn getgid() -> u32 {
    // SAFETY: `getgid` is always safe and cannot fail.
    unsafe { sys::getgid() }
}

/// Process group ID of the calling process.
pub fn getpgrp() -> i32 {
    // SAFETY: `getpgrp` is always safe and cannot fail.
    unsafe { sys::getpgrp() }
}

/// Returns whether the calling process has write permission on `path` (`access(path, W_OK)`).
pub fn access_write(path: &Path) -> bool {
    let Ok(cstr) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `cstr` is a valid NUL-terminated path string.
    unsafe { sys::access(cstr.as_ptr(), sys::W_OK) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spawn::{self, SpawnSpec};

    fn spawn_sleep(pgroup: bool) -> i32 {
        let spec = SpawnSpec {
            program: "/bin/sleep".into(),
            argv: vec!["sleep".into(), "10".into()],
            new_pgroup: pgroup,
            ..SpawnSpec::default()
        };

        spawn::spawn(&spec).expect("sleep spawns")
    }

    #[test]
    fn wait_reports_child_exit_code() {
        let spec = SpawnSpec {
            program: "/bin/sh".into(),
            argv: vec!["sh".into(), "-c".into(), "exit 3".into()],
            ..SpawnSpec::default()
        };
        let pid = spawn::spawn(&spec).expect("sh spawns");

        assert_eq!(wait(pid).expect("wait reports"), ExitStatus::Exited(3));
    }

    #[test]
    fn try_wait_returns_none_while_running() {
        let pid = spawn_sleep(false);

        let early = try_wait(pid).expect("try_wait works");
        assert!(early.is_none());

        kill(pid, sys::SIGKILL).expect("kill works");
        assert_eq!(
            wait(pid).expect("wait reports"),
            ExitStatus::Signaled(sys::SIGKILL)
        );
    }

    #[test]
    fn kill_pg_signals_a_new_pgroup_child() {
        let pid = spawn_sleep(true);

        // With new_pgroup the child leads its own group, so the pid is
        // also the pgid.
        kill_pg(pid, sys::SIGTERM).expect("killpg works");

        assert_eq!(
            wait(pid).expect("wait reports"),
            ExitStatus::Signaled(sys::SIGTERM)
        );
    }

    #[test]
    fn wait_on_non_child_reports_echild() {
        // Kernel thread pid 2 is never this process's child.
        let error = wait(2).expect_err("wait must fail for a non-child");
        assert_eq!(error.raw_os_error(), Some(sys::ECHILD));
    }
}
