//! Async-signal-safe self-pipe delivery for unblocked process signals.

use std::ffi::c_void;
use std::io;
use std::ptr;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

use crate::sys;

/// Write end of the global self-pipe (`-1` before `SignalPipe::install`).
static PIPE_WRITE_FD: AtomicI32 = AtomicI32::new(-1);

/// Last caught signal number, recorded inside the signal handler itself.
static LAST_RECEIVED: AtomicUsize = AtomicUsize::new(0);

extern "C" fn handle_signal(signum: sys::c_int) {
    LAST_RECEIVED.store(signum as usize, Ordering::SeqCst);
    let fd = PIPE_WRITE_FD.load(Ordering::Acquire);
    if fd >= 0 {
        let byte = signum as u8;
        // SAFETY: `write` is async-signal-safe; the write end is `O_NONBLOCK`
        // so a full pipe returns `EAGAIN` instead of blocking the handler.
        let _ = unsafe { sys::write(fd, (&byte as *const u8).cast::<c_void>(), 1) };
    }
}

/// Reader end of the self-pipe installed for caught signals.
pub struct SignalPipe {
    read_fd: sys::c_int,
}

impl SignalPipe {
    /// Installs handlers for `signals` without blocking them and returns the reader.
    pub fn install(signals: &[i32]) -> io::Result<Self> {
        let mut fds = [0 as sys::c_int; 2];
        // SAFETY: `fds` is a valid 2-int array for `pipe2`.
        if unsafe { sys::pipe2(fds.as_mut_ptr(), sys::O_CLOEXEC) } != 0 {
            return Err(crate::last_os_error());
        }
        let (read_fd, write_fd) = (fds[0], fds[1]);

        // Only the write end is non-blocking so `next_signal` can block on `read`.
        // SAFETY: `write_fd` is a valid pipe fd returned by `pipe2`.
        if unsafe { sys::fcntl(write_fd, sys::F_SETFL, sys::O_NONBLOCK) } != 0 {
            let err = crate::last_os_error();
            // SAFETY: closing fds just created by `pipe2`.
            unsafe {
                sys::close(read_fd);
                sys::close(write_fd);
            }
            return Err(err);
        }

        PIPE_WRITE_FD.store(write_fd, Ordering::Release);

        let mut unblock_set = sys::Sigset { raw: [0; 128] };
        // SAFETY: `sigemptyset` writes an initialized mask into `unblock_set`.
        unsafe { sys::sigemptyset(&mut unblock_set) };

        for &signum in signals {
            let mut action = sys::Sigaction {
                sa_handler: Some(handle_signal),
                sa_mask: sys::Sigset { raw: [0; 128] },
                sa_flags: sys::SA_RESTART,
                sa_restorer: 0,
            };
            // SAFETY: `action` points to our async-signal-safe `extern "C"` handler.
            unsafe {
                sys::sigemptyset(&mut action.sa_mask);
                if sys::sigaction(signum, &action, ptr::null_mut()) != 0 {
                    return Err(crate::last_os_error());
                }
                sys::sigaddset(&mut unblock_set, signum);
            }
        }

        // SAFETY: unblocks only the installed signals on the current thread.
        let rc = unsafe { sys::pthread_sigmask(sys::SIG_UNBLOCK, &unblock_set, ptr::null_mut()) };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }

        Ok(Self { read_fd })
    }

    /// Blocks until the next caught signal arrives, returning its signal number.
    pub fn next_signal(&self) -> Option<i32> {
        let mut byte = 0u8;
        loop {
            // SAFETY: `read_fd` is owned by `self` and `byte` is a valid 1-byte buffer.
            let n = unsafe { sys::read(self.read_fd, (&mut byte as *mut u8).cast::<c_void>(), 1) };
            if n == 1 {
                return Some(i32::from(byte));
            }
            if n == 0 {
                return None;
            }
            if crate::last_os_error().raw_os_error() != Some(sys::EINTR) {
                return None;
            }
        }
    }
}

impl Drop for SignalPipe {
    fn drop(&mut self) {
        // SAFETY: `self.read_fd` is exclusively owned by this `SignalPipe`.
        unsafe {
            sys::close(self.read_fd);
        }
    }
}

/// Last signal number recorded by the signal handler, or `0` before any.
pub fn last_received() -> i32 {
    LAST_RECEIVED.load(Ordering::SeqCst) as i32
}

/// Resets `signum` to `SIG_DFL` and re-raises it to emulate the default action.
pub fn emulate_default(signum: i32) -> io::Result<()> {
    let mut action = sys::Sigaction {
        sa_handler: None,
        sa_mask: sys::Sigset { raw: [0; 128] },
        sa_flags: 0,
        sa_restorer: 0,
    };
    // SAFETY: restores `SIG_DFL` for `signum` and raises it.
    unsafe {
        sys::sigemptyset(&mut action.sa_mask);
        if sys::sigaction(signum, &action, ptr::null_mut()) != 0 {
            return Err(crate::last_os_error());
        }
    }
    crate::status::raise(signum)
}
