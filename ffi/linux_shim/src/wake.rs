//! Eventfd-based wake-up counters for cross-thread executor wakes.

use std::io;

use crate::errno::Errno;
use crate::fd;
use crate::sys;

/// An owned non-blocking eventfd used as a wake-up pipe.
pub struct EventFd {
    handle: i32,
}

impl EventFd {
    /// Creates a close-on-exec eventfd starting at zero.
    pub fn new() -> io::Result<EventFd> {
        let flags = sys::EFD_NONBLOCK | sys::EFD_CLOEXEC;
        // SAFETY: eventfd returns either a descriptor or -1.
        let handle = unsafe { sys::eventfd(0, flags) };
        if handle < 0 {
            return Err(Errno::last().into_io("eventfd"));
        }
        Ok(EventFd { handle })
    }

    /// Adds one wake-up; safe to call from any thread.
    pub fn notify(&self) -> io::Result<()> {
        // SAFETY: write consumes 8 bytes from a stack buffer.
        let counter: u64 = 1;
        let bytes = counter.to_ne_bytes();
        let written = unsafe {
            sys::write(self.handle, bytes.as_ptr().cast(), bytes.len())
        };
        if written != bytes.len() as isize {
            let errno = Errno::last();
            return Err(errno.into_io("eventfd write"));
        }
        Ok(())
    }

    /// Consumes the pending wake-up count without blocking.
    pub fn drain(&self) -> io::Result<u64> {
        fd::read_counter(self.handle)
    }

    /// The raw descriptor, for epoll registration.
    pub fn raw_handle(&self) -> i32 {
        self.handle
    }
}

impl Drop for EventFd {
    fn drop(&mut self) {
        // SAFETY: the descriptor is owned exclusively by this value.
        unsafe {
            sys::close(self.handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notify_accumulates_and_drains() {
        let notifier = EventFd::new().unwrap();
        notifier.notify().unwrap();
        notifier.notify().unwrap();
        assert_eq!(notifier.drain().unwrap(), 2);
        notifier.notify().unwrap();
        assert_eq!(notifier.drain().unwrap(), 1);
    }

    #[test]
    fn drain_when_empty_would_block() {
        let notifier = EventFd::new().unwrap();
        let blocked = notifier.drain().unwrap_err();
        assert_eq!(blocked.kind(), std::io::ErrorKind::WouldBlock);
    }
}
