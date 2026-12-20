//! Raw glibc externs for process control (x86-64 System V ABI).

#![allow(non_camel_case_types)]

use std::ffi::c_void;

pub type c_char = i8;
pub type c_int = i32;
pub type c_short = i16;
pub type c_uint = u32;
pub type pid_t = i32;
pub type id_t = c_uint;

pub const P_PID: id_t = 1;

pub const WNOHANG: c_int = 1;
pub const WEXITED: c_int = 4;
pub const WNOWAIT: c_int = 0x0100_0000;

pub const SIGHUP: c_int = 1;
pub const SIGINT: c_int = 2;
pub const SIGKILL: c_int = 9;
pub const SIGTERM: c_int = 15;
pub const SIGSTOP: c_int = 19;
pub const SIGXCPU: c_int = 24;

pub const EPERM: c_int = 1;
pub const EINTR: c_int = 4;
pub const ECHILD: c_int = 10;

pub const SIG_UNBLOCK: c_int = 1;
pub const SA_RESTART: c_int = 0x1000_0000;
pub const SIG_DFL: usize = 0;

pub const O_RDONLY: c_int = 0;
pub const O_WRONLY: c_int = 1;
pub const O_CLOEXEC: c_int = 0x80000;
pub const O_NONBLOCK: c_int = 0x800;
pub const F_SETFL: c_int = 4;

pub const POSIX_SPAWN_SETPGROUP: c_short = 0x02;
pub const POSIX_SPAWN_SETSIGDEF: c_short = 0x10;
pub const POSIX_SPAWN_SETSIGMASK: c_short = 0x20;

pub const TCSANOW: c_int = 0;
pub const X_OK: c_int = 1;
pub const W_OK: c_int = 2;
pub const TIOCGWINSZ: u64 = 0x5413;

/// Opaque glibc `siginfo_t`; fields are read at known offsets below.
#[repr(C, align(4))]
pub struct Siginfo {
    pub raw: [u8; 128],
}

/// Opaque glibc `sigset_t` (1024 bits on Linux).
#[repr(C, align(8))]
pub struct Sigset {
    pub raw: [u8; 128],
}

/// glibc `struct sigaction` for Linux x86-64.
#[repr(C)]
pub struct Sigaction {
    pub sa_handler: Option<extern "C" fn(c_int)>,
    pub sa_mask: Sigset,
    pub sa_flags: c_int,
    pub sa_restorer: usize,
}

/// glibc `struct winsize` for Linux x86-64.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, Eq, PartialEq)]
pub struct Winsize {
    pub ws_row: u16,
    pub ws_col: u16,
    pub ws_xpixel: u16,
    pub ws_ypixel: u16,
}

/// glibc `struct termios` for Linux x86-64.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, Eq, PartialEq)]
pub struct Termios {
    pub c_iflag: c_uint,
    pub c_oflag: c_uint,
    pub c_cflag: c_uint,
    pub c_lflag: c_uint,
    pub c_line: u8,
    pub c_cc: [u8; 32],
    pub c_ispeed: c_uint,
    pub c_ospeed: c_uint,
}

unsafe extern "C" {
    pub(crate) fn __errno_location() -> *mut c_int;

    pub(crate) fn posix_spawn(
        pid: *mut pid_t,
        path: *const c_char,
        file_actions: *const c_void,
        attrp: *const c_void,
        argv: *const *const c_char,
        envp: *const *const c_char,
    ) -> c_int;

    pub(crate) fn posix_spawn_file_actions_init(actions: *mut c_void) -> c_int;
    pub(crate) fn posix_spawn_file_actions_destroy(actions: *mut c_void) -> c_int;
    pub(crate) fn posix_spawn_file_actions_adddup2(
        actions: *mut c_void,
        newfd: c_int,
        oldfd: c_int,
    ) -> c_int;
    pub(crate) fn posix_spawn_file_actions_addclose(
        actions: *mut c_void,
        fd: c_int,
    ) -> c_int;
    pub(crate) fn posix_spawn_file_actions_addopen(
        actions: *mut c_void,
        fildes: c_int,
        path: *const c_char,
        oflag: c_int,
        mode: c_uint,
    ) -> c_int;
    pub(crate) fn posix_spawn_file_actions_addchdir_np(
        actions: *mut c_void,
        path: *const c_char,
    ) -> c_int;

    pub(crate) fn posix_spawnattr_init(attr: *mut c_void) -> c_int;
    pub(crate) fn posix_spawnattr_destroy(attr: *mut c_void) -> c_int;
    pub(crate) fn posix_spawnattr_setpgroup(attr: *mut c_void, pgroup: pid_t) -> c_int;
    pub(crate) fn posix_spawnattr_setflags(attr: *mut c_void, flags: c_short) -> c_int;
    pub(crate) fn posix_spawnattr_setsigdefault(attr: *mut c_void, sigdefault: *const Sigset)
        -> c_int;
    pub(crate) fn posix_spawnattr_setsigmask(attr: *mut c_void, sigmask: *const Sigset) -> c_int;

    pub(crate) fn sigfillset(set: *mut Sigset) -> c_int;
    pub(crate) fn sigemptyset(set: *mut Sigset) -> c_int;
    pub(crate) fn sigaddset(set: *mut Sigset, signum: c_int) -> c_int;
    pub(crate) fn sigaction(
        signum: c_int,
        act: *const Sigaction,
        oldact: *mut Sigaction,
    ) -> c_int;
    pub(crate) fn pthread_sigmask(
        how: c_int,
        set: *const Sigset,
        oldset: *mut Sigset,
    ) -> c_int;

    pub(crate) fn waitid(
        idtype: id_t,
        id: id_t,
        infop: *mut Siginfo,
        options: c_int,
    ) -> c_int;

    pub(crate) fn kill(pid: pid_t, signal: c_int) -> c_int;
    pub(crate) fn killpg(pgrp: pid_t, signal: c_int) -> c_int;
    pub(crate) fn raise(signal: c_int) -> c_int;
    pub(crate) fn getuid() -> c_uint;
    pub(crate) fn getgid() -> c_uint;
    pub(crate) fn getpgrp() -> pid_t;
    pub(crate) fn access(pathname: *const c_char, mode: c_int) -> c_int;

    pub(crate) fn tcgetattr(fd: c_int, termios_p: *mut Termios) -> c_int;
    pub(crate) fn tcsetattr(fd: c_int, optional_actions: c_int, termios_p: *const Termios)
        -> c_int;
    pub(crate) fn cfmakeraw(termios_p: *mut Termios);
    pub(crate) fn ioctl(fd: c_int, request: u64, arg: *mut Winsize) -> c_int;

    pub(crate) fn pipe2(fds: *mut c_int, flags: c_int) -> c_int;
    pub(crate) fn fcntl(fd: c_int, cmd: c_int, arg: c_int) -> c_int;
    pub(crate) fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
    pub(crate) fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
    pub(crate) fn close(fd: c_int) -> c_int;
}

pub(crate) fn last_os_error() -> std::io::Error {
    // SAFETY: `__errno_location` returns a valid thread-local errno pointer.
    let code = unsafe { *__errno_location() };
    std::io::Error::from_raw_os_error(code)
}
