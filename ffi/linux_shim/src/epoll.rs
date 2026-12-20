//! Level-triggered epoll set used by the async reactor.

use std::io;

use crate::errno::Errno;
use crate::sys::{self, c_long};

/// Which readiness events a registration asks to observe.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Interest {
    pub readable: bool,
    pub writable: bool,
}

impl Interest {
    fn events(self) -> u32 {
        let mut mask = sys::EPOLLERR | sys::EPOLLHUP | sys::EPOLLRDHUP;

        if self.readable {
            mask |= sys::EPOLLIN;
        }
        if self.writable {
            mask |= sys::EPOLLOUT;
        }

        mask
    }
}

/// One event reported by [`Epoll::wait`].
#[derive(Clone, Copy, Debug)]
pub struct EpollEvent {
    pub readable: bool,
    pub writable: bool,
    pub error: bool,
    pub hangup: bool,
    pub token: u64,
}

impl EpollEvent {
    fn from_raw(raw: sys::EpollEvent) -> EpollEvent {
        let events = raw.events();
        EpollEvent {
            readable: events & sys::EPOLLIN != 0,
            writable: events & sys::EPOLLOUT != 0,
            error: events & sys::EPOLLERR != 0,
            hangup: events & (sys::EPOLLHUP | sys::EPOLLRDHUP) != 0,
            token: raw.data(),
        }
    }
}

/// An owned epoll descriptor. Closing happens in `Drop`.
pub struct Epoll {
    handle: i32,
}

impl Epoll {
    /// Creates a fresh epoll set.
    pub fn new() -> io::Result<Epoll> {
        // SAFETY: epoll_create1 returns either a descriptor or -1.
        let handle = unsafe { sys::epoll_create1(sys::EPOLL_CLOEXEC) };
        if handle < 0 {
            return Err(Errno::last().into_io("epoll_create1"));
        }
        Ok(Epoll { handle })
    }

    /// Starts observing `target` under `token`.
    pub fn add(&self, target: i32, token: u64, interest: Interest) -> io::Result<()> {
        self.control(sys::EPOLL_CTL_ADD, target, token, interest)
    }

    /// Stops observing `target`; the descriptor itself stays open.
    pub fn remove(&self, target: i32) -> io::Result<()> {
        // SAFETY: epoll_ctl with DEL takes a null-safe event pointer.
        let result = unsafe {
            sys::epoll_ctl(self.handle, sys::EPOLL_CTL_DEL, target, std::ptr::null_mut())
        };
        if result != 0 {
            return Err(Errno::last().into_io("epoll_ctl DEL"));
        }
        Ok(())
    }

    fn control(
        &self,
        op: i32,
        target: i32,
        token: u64,
        interest: Interest,
    ) -> io::Result<()> {
        let mut raw = sys::EpollEvent::new(interest.events(), token);

        // SAFETY: the raw event struct is fully initialized and outlives
        // the call; the descriptor belongs to this epoll set.
        let result = unsafe { sys::epoll_ctl(self.handle, op, target, &mut raw) };
        if result != 0 {
            return Err(Errno::last().into_io("epoll_ctl ADD"));
        }

        Ok(())
    }

    /// Waits for events. `deadline` is the maximum wait in nanoseconds;
    /// zero polls once without blocking.
    pub fn wait(
        &self,
        output: &mut Vec<EpollEvent>,
        deadline: Option<std::time::Duration>,
    ) -> io::Result<usize> {
        let capacity = output.capacity().max(16);
        let mut raw: Vec<sys::EpollEvent> = Vec::with_capacity(capacity);
        let timeout = deadline.map(to_timespec);
        let timeout_ptr = timeout
            .as_ref()
            .map(|value| value as *const sys::Timespec)
            .unwrap_or(std::ptr::null());

        // SAFETY: raw holds capacity for maxevents entries; the timespec
        // pointer, when present, points at the stack value above.
        let count = unsafe {
            sys::epoll_pwait2(
                self.handle,
                raw.as_mut_ptr(),
                capacity as i32,
                timeout_ptr,
                std::ptr::null(),
            )
        };
        if count < 0 {
            return Err(map_wait_error());
        }

        // SAFETY: the kernel reported `count` initialized entries.
        unsafe {
            raw.set_len(count as usize);
        }

        publish_events(raw, output);

        Ok(count as usize)
    }
}

fn to_timespec(span: std::time::Duration) -> sys::Timespec {
    sys::Timespec {
        tv_sec: span.as_secs() as c_long,
        tv_nsec: span.subsec_nanos() as c_long,
    }
}

fn map_wait_error() -> io::Error {
    let errno = Errno::last();

    if errno.kind() == std::io::ErrorKind::Interrupted {
        return io::Error::new(
            std::io::ErrorKind::Interrupted,
            "epoll_pwait2: interrupted",
        );
    }

    errno.into_io("epoll_pwait2")
}

fn publish_events(raw: Vec<sys::EpollEvent>, output: &mut Vec<EpollEvent>) {
    output.clear();
    output.extend(raw.into_iter().map(EpollEvent::from_raw));
}

impl Drop for Epoll {
    fn drop(&mut self) {
        // SAFETY: the descriptor is owned exclusively by this value and
        // closed exactly once here.
        unsafe {
            sys::close(self.handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn reports_eventfd_readiness() {
        let poller = Epoll::new().unwrap();
        let notifier = crate::wake::EventFd::new().unwrap();
        notifier.notify().unwrap();

        poller
            .add(notifier.raw_handle(), 7, Interest { readable: true, writable: false })
            .unwrap();

        let mut events = Vec::with_capacity(16);
        let count = poller.wait(&mut events, Some(Duration::from_millis(100))).unwrap();
        assert_eq!(count, 1);
        assert!(events[0].readable);
        assert_eq!(events[0].token, 7);

        poller.remove(notifier.raw_handle()).unwrap();
    }

    #[test]
    fn times_out_when_quiet() {
        let poller = Epoll::new().unwrap();
        let notifier = crate::wake::EventFd::new().unwrap();
        poller
            .add(notifier.raw_handle(), 1, Interest { readable: true, writable: false })
            .unwrap();

        let mut events = Vec::with_capacity(16);
        let count = poller.wait(&mut events, Some(Duration::from_millis(10))).unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn preserves_full_64bit_tokens() {
        let poller = Epoll::new().unwrap();
        let notifier = crate::wake::EventFd::new().unwrap();
        notifier.notify().unwrap();

        let token: u64 = 0x1234_5678_9ABC_DEF0;
        poller
            .add(notifier.raw_handle(), token, Interest { readable: true, writable: false })
            .unwrap();

        let mut events = Vec::with_capacity(16);
        let count = poller.wait(&mut events, Some(Duration::from_millis(100))).unwrap();
        assert_eq!(count, 1);
        assert_eq!(events[0].token, token);
    }
}
