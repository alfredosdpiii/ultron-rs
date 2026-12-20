//! Audited Linux syscall leaf for the ultron runtime.
//!
//! In the Rattle target these calls come from the language's `os::linux`
//! module; until that bootstrap lands, this crate exposes the same surface
//! through direct glibc externs on x86-64 Linux. All `unsafe` lives in
//! [`sys`]; every other module is a safe wrapper.
//!
//! The exposed surface is deliberately minimal: epoll, timerfd, eventfd,
//! raw descriptor IO, and non-blocking mode toggles. Nothing else.

pub mod epoll;
pub mod errno;
pub mod fd;
pub mod sys;
pub mod timer;
pub mod wake;

pub use epoll::{Epoll, EpollEvent, Interest};
pub use errno::Errno;
pub use timer::TimerFd;
pub use wake::EventFd;
