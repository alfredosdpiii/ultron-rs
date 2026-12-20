//! Raw glibc externs for the syscall surface this shim exposes.
//!
//! Aliases assume the x86-64 System V ABI used by every supported target:
//! `c_long` is 64-bit and `c_int` is 32-bit.

#![allow(non_camel_case_types)]

use std::ffi::c_void;

pub type c_int = i32;
pub type c_uint = u32;
pub type c_long = i64;
pub type c_ulong = u64;

pub const CLOCK_MONOTONIC: c_int = 1;

pub const O_NONBLOCK: c_int = 0o4000;
pub const O_CLOEXEC: c_int = 0o2000000;

pub const TFD_NONBLOCK: c_int = O_NONBLOCK;
pub const TFD_CLOEXEC: c_int = O_CLOEXEC;

pub const EFD_CLOEXEC: c_int = O_CLOEXEC;
pub const EFD_NONBLOCK: c_int = O_NONBLOCK;

pub const EPOLL_CLOEXEC: c_uint = 0o2000000;
pub const EPOLL_CTL_ADD: c_int = 1;
pub const EPOLL_CTL_DEL: c_int = 2;

pub const EPOLLIN: u32 = 0x001;
pub const EPOLLOUT: u32 = 0x004;
pub const EPOLLERR: u32 = 0x008;
pub const EPOLLHUP: u32 = 0x010;
pub const EPOLLRDHUP: u32 = 0x2000;

pub const F_GETFL: c_int = 3;
pub const F_SETFL: c_int = 4;

pub const SOL_SOCKET: c_int = 1;
pub const SO_ERROR: c_int = 1;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Timespec {
    pub tv_sec: c_long,
    pub tv_nsec: c_long,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Itimerspec {
    pub it_interval: Timespec,
    pub it_value: Timespec,
}

/// The x86-64 kernel epoll ABI packs `data` right after `events` with no
/// alignment padding: 12 bytes total (`events` at 0..4, `data` at 4..12).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct EpollEvent {
    pub raw: [u8; 12],
}

impl EpollEvent {
    pub fn new(events: u32, data: c_ulong) -> Self {
        let mut raw = [0u8; 12];
        raw[0..4].copy_from_slice(&events.to_ne_bytes());
        raw[4..12].copy_from_slice(&data.to_ne_bytes());
        Self { raw }
    }

    pub fn events(self) -> u32 {
        u32::from_ne_bytes([self.raw[0], self.raw[1], self.raw[2], self.raw[3]])
    }

    pub fn data(self) -> c_ulong {
        u64::from_ne_bytes([
            self.raw[4],
            self.raw[5],
            self.raw[6],
            self.raw[7],
            self.raw[8],
            self.raw[9],
            self.raw[10],
            self.raw[11],
        ])
    }
}

unsafe extern "C" {
    pub(crate) fn __errno_location() -> *mut c_int;

    pub(crate) fn epoll_create1(flags: c_uint) -> c_int;
    pub(crate) fn epoll_ctl(
        epfd: c_int,
        op: c_int,
        fd: c_int,
        event: *mut EpollEvent,
    ) -> c_int;
    pub(crate) fn epoll_pwait2(
        epfd: c_int,
        events: *mut EpollEvent,
        maxevents: c_int,
        timeout: *const Timespec,
        sigmask: *const c_void,
    ) -> c_int;

    pub(crate) fn timerfd_create(clockid: c_int, flags: c_int) -> c_int;
    pub(crate) fn timerfd_settime(
        fd: c_int,
        flags: c_int,
        new_value: *const Itimerspec,
        old_value: *mut Itimerspec,
    ) -> c_int;

    pub(crate) fn eventfd(initval: c_uint, flags: c_int) -> c_int;

    pub(crate) fn fcntl(fd: c_int, cmd: c_int, arg: c_int) -> c_int;
    pub(crate) fn getsockopt(
        fd: c_int,
        level: c_int,
        optname: c_int,
        optval: *mut c_void,
        optlen: *mut u32,
    ) -> c_int;

    // ssize_t: glibc returns a signed word-sized count, which is isize
    // on this target; a wrong return type trips the runtime-symbol lint.
    pub(crate) fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
    pub(crate) fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;

    #[cfg(test)]
    pub(crate) fn pipe2(fds: *mut c_int, flags: c_int) -> c_int;

    pub(crate) fn close(fd: c_int) -> c_int;
}
