//! Terminal mode control: raw mode with automatic restore.

use std::io;

use crate::sys;

/// Reads the current terminal settings of `handle`.
pub fn tcget(handle: i32) -> io::Result<sys::Termios> {
    let mut termios = sys::Termios::default();

    // SAFETY: termios is the real glibc struct by value; tcgetattr fills
    // it for terminal handles and fails with ENOTTY for others.
    let result = unsafe { sys::tcgetattr(handle, &mut termios) };
    if result != 0 {
        return Err(crate::last_os_error());
    }

    Ok(termios)
}

/// Applies `termios` to `handle` immediately.
pub fn tcset(handle: i32, termios: &sys::Termios) -> io::Result<()> {
    // SAFETY: the struct comes from tcget or is otherwise fully formed;
    // tcsetattr copies it into kernel state for this terminal.
    let result = unsafe { sys::tcsetattr(handle, sys::TCSANOW, termios) };
    if result != 0 {
        return Err(crate::last_os_error());
    }

    Ok(())
}

/// Switches a terminal into raw mode; dropping the guard restores the
/// previous settings.
pub struct RawGuard {
    handle: i32,
    saved: sys::Termios,
}

impl RawGuard {
    /// The descriptor under raw-mode management.
    pub fn handle(&self) -> i32 {
        self.handle
    }
}

impl Drop for RawGuard {
    fn drop(&mut self) {
        // A failed restore is unrecoverable from Drop; leaving the
        // terminal raw is the least surprising outcome to report loudly.
        if let Err(error) = tcset(self.handle, &self.saved) {
            eprintln!("ultron proc_shim: raw-mode restore failed: {error}");
        }
    }
}

/// Queries terminal `(columns, rows)` via `ioctl(TIOCGWINSZ)`.
pub fn winsize(handle: i32) -> io::Result<(u16, u16)> {
    let mut ws = sys::Winsize::default();
    // SAFETY: `ws` is a valid `struct winsize` filled by `TIOCGWINSZ`.
    let result = unsafe { sys::ioctl(handle, sys::TIOCGWINSZ, &mut ws) };
    if result != 0 {
        return Err(crate::last_os_error());
    }
    if ws.ws_col == 0 || ws.ws_row == 0 {
        return Err(io::Error::other("zero terminal dimensions"));
    }
    Ok((ws.ws_col, ws.ws_row))
}

/// Enters raw mode on `handle`, returning the restore guard.
pub fn tcset_raw(handle: i32) -> io::Result<RawGuard> {
    let saved = tcget(handle)?;

    let mut raw = saved;
    // SAFETY: cfmakeraw rewrites the passed termios in place; it cannot
    // fail and only touches flags within the struct.
    unsafe {
        sys::cfmakeraw(&mut raw);
    }
    tcset(handle, &raw)?;

    Ok(RawGuard { handle, saved })
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsRawFd;

    use super::*;

    // Linux c_lflag bits that raw mode must clear.
    const ICANON: u32 = 0o0000002;
    const ECHO: u32 = 0o0000010;

    #[test]
    fn tcget_reports_error_for_non_terminal() {
        let mut ends = [0i32; 2];
        // SAFETY: pipe2 fills two descriptors; both are closed below.
        let made = unsafe { crate::sys::pipe2(ends.as_mut_ptr(), 0) };
        assert_eq!(made, 0);

        let error = tcget(ends[0]).expect_err("pipes are not terminals");
        assert_eq!(error.raw_os_error(), Some(25)); // ENOTTY

        // SAFETY: closing descriptors owned by this test.
        unsafe {
            crate::sys::close(ends[0]);
            crate::sys::close(ends[1]);
        }
    }

    #[test]
    fn raw_mode_round_trips() {
        let Ok(terminal) = std::fs::OpenOptions::new().read(true).open("/dev/tty") else {
            // Test environments without a controlling terminal cannot
            // exercise this path; the non-terminal error test above covers
            // the failure branch.
            return;
        };

        let guard = tcset_raw(terminal.as_raw_fd()).expect("terminal accepts raw mode");
        let during = tcget(guard.handle()).expect("raw settings readable");

        // Raw mode clears canonical processing and echo.
        assert_eq!(during.c_lflag & ICANON, 0);
        assert_eq!(during.c_lflag & ECHO, 0);
        drop(guard);

        let after = tcget(terminal.as_raw_fd()).expect("restored settings readable");
        assert_ne!(after, during);
    }
}
