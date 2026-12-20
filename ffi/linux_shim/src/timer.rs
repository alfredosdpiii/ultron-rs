//! Monotonic one-shot timer descriptors.

use std::io;
use std::time::Duration;

use crate::errno::Errno;
use crate::fd;
use crate::sys;

/// An owned timerfd. The timer is rearmed through [`TimerFd::arm`], and
/// expiry is observed by reading a counter or polling readability.
pub struct TimerFd {
    handle: i32,
}

impl TimerFd {
    /// Creates a non-blocking, close-on-exec monotonic timer.
    pub fn new() -> io::Result<TimerFd> {
        let flags = sys::TFD_NONBLOCK | sys::TFD_CLOEXEC;
        // SAFETY: timerfd_create returns either a descriptor or -1.
        let handle = unsafe { sys::timerfd_create(sys::CLOCK_MONOTONIC, flags) };
        if handle < 0 {
            return Err(Errno::last().into_io("timerfd_create"));
        }
        Ok(TimerFd { handle })
    }

    /// Schedules a single expiry after `delay`; zero disarms the timer.
    pub fn arm(&self, delay: Duration) -> io::Result<()> {
        let value = sys::Itimerspec {
            it_interval: sys::Timespec { tv_sec: 0, tv_nsec: 0 },
            it_value: sys::Timespec {
                tv_sec: delay.as_secs() as i64,
                tv_nsec: delay.subsec_nanos() as i64,
            },
        };
        // SAFETY: the new-value struct is fully initialized; the old-value
        // pointer is null because the previous setting is discarded.
        let result = unsafe {
            sys::timerfd_settime(self.handle, 0, &value, std::ptr::null_mut())
        };
        if result != 0 {
            return Err(Errno::last().into_io("timerfd_settime"));
        }
        Ok(())
    }

    /// Consumes the expiry counter without blocking.
    pub fn drain(&self) -> io::Result<u64> {
        fd::read_counter(self.handle)
    }

    /// The raw descriptor, for epoll registration.
    pub fn raw_handle(&self) -> i32 {
        self.handle
    }
}

impl Drop for TimerFd {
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
    fn fires_and_reports_expiry_count() {
        let timer = TimerFd::new().unwrap();
        timer.arm(Duration::from_millis(5)).unwrap();

        // Poll for readability through a short epoll wait, then drain.
        let poller = crate::epoll::Epoll::new().unwrap();
        poller
            .add(
                timer.raw_handle(),
                1,
                crate::epoll::Interest { readable: true, writable: false },
            )
            .unwrap();
        let mut events = Vec::with_capacity(4);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let span = deadline.saturating_duration_since(std::time::Instant::now());
            let count = poller.wait(&mut events, Some(span)).unwrap();
            if count > 0 {
                break;
            }
        }
        assert_eq!(timer.drain().unwrap(), 1);
    }

    #[test]
    fn zero_delay_disarms() {
        let timer = TimerFd::new().unwrap();
        timer.arm(Duration::ZERO).unwrap();
        let blocked = timer.drain().unwrap_err();
        assert_eq!(blocked.kind(), std::io::ErrorKind::WouldBlock);
    }
}
