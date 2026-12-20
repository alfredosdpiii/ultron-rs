//! `posix_spawn` with arbitrary fd mappings and clean child state.

use std::ffi::CString;
use std::io;

use crate::sys;

/// One descriptor adjustment applied in the child before exec.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FdAction {
    /// The child's `to` descriptor becomes a duplicate of parent `from`.
    Dup { from: i32, to: i32 },
    /// The child's descriptor is closed.
    Close(i32),
    /// The child's descriptor is opened to `/dev/null` (read-only or write-only).
    OpenNull { fd: i32, write: bool },
}

/// Everything [`spawn`] needs to start a child process.
#[derive(Clone, Debug, Default)]
pub struct SpawnSpec {
    /// Absolute or PATH-resolved program path.
    pub program: String,
    /// argv including argv[0]; empty argv falls back to the program name.
    pub argv: Vec<String>,
    /// Explicit environment; `None` inherits the parent's.
    pub env: Option<Vec<(String, String)>>,
    /// Working directory applied in the child before exec; `None` inherits the parent's.
    pub cwd: Option<String>,
    /// Descriptor actions applied before exec (see [`FdAction`]).
    pub fd_actions: Vec<FdAction>,
    /// The child runs in its own process group, enabling `kill_pg`.
    pub new_pgroup: bool,
    /// Signal dispositions and the signal mask are reset in the child.
    pub reset_signals: bool,
}

/// Opaque, over-aligned storage standing in for glibc's internal
/// `posix_spawn_file_actions_t` / `posix_spawnattr_t`.
#[repr(align(8))]
struct Opaque {
    bytes: [u8; 1024],
}

impl Opaque {
    fn new() -> Opaque {
        Opaque {
            bytes: [0; 1024],
        }
    }
}

struct FileActions {
    storage: Opaque,
}

impl FileActions {
    fn open() -> io::Result<FileActions> {
        let mut actions = FileActions {
            storage: Opaque::new(),
        };

        // SAFETY: the storage is 1 KiB and 8-aligned, comfortably larger
        // than glibc's posix_spawn_file_actions_t; init only writes within
        // that real size and returns 0 on success.
        let result = unsafe {
            sys::posix_spawn_file_actions_init(actions.storage.bytes.as_mut_ptr().cast())
        };
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result));
        }

        Ok(actions)
    }

    fn dup(&mut self, from: i32, to: i32) -> io::Result<()> {
        // SAFETY: the handle was initialized by `open`; adddup2 dups the
        // parent's `from` descriptor onto the child's `to` descriptor.
        let result = unsafe {
            sys::posix_spawn_file_actions_adddup2(
                self.storage.bytes.as_mut_ptr().cast(),
                from,
                to,
            )
        };
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result));
        }

        Ok(())
    }

    fn close(&mut self, fd: i32) -> io::Result<()> {
        // SAFETY: same initialized handle; addclose records a close.
        let result = unsafe {
            sys::posix_spawn_file_actions_addclose(
                self.storage.bytes.as_mut_ptr().cast(),
                fd,
            )
        };
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result));
        }

        Ok(())
    }

    fn open_null(&mut self, fd: i32, write: bool) -> io::Result<()> {
        let flags = if write { sys::O_WRONLY } else { sys::O_RDONLY };
        let path = CString::new("/dev/null").expect("static path has no NUL");
        // SAFETY: initialized handle; `path` is a valid NUL-terminated C string
        // whose contents glibc copies into the file actions object.
        let result = unsafe {
            sys::posix_spawn_file_actions_addopen(
                self.storage.bytes.as_mut_ptr().cast(),
                fd,
                path.as_ptr(),
                flags,
                0,
            )
        };
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result));
        }

        Ok(())
    }

    fn chdir(&mut self, path: &CString) -> io::Result<()> {
        // SAFETY: initialized handle; `path` is a valid NUL-terminated C string
        // whose contents glibc copies into the file actions object.
        let result = unsafe {
            sys::posix_spawn_file_actions_addchdir_np(
                self.storage.bytes.as_mut_ptr().cast(),
                path.as_ptr(),
            )
        };
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result));
        }

        Ok(())
    }
}

impl Drop for FileActions {
    fn drop(&mut self) {
        // SAFETY: destroy is paired with the successful init in `open`;
        // double-destroy cannot happen because Drop runs once.
        unsafe {
            sys::posix_spawn_file_actions_destroy(self.storage.bytes.as_mut_ptr().cast());
        }
    }
}

struct SpawnAttr {
    storage: Opaque,
    flags: sys::c_short,
}

impl SpawnAttr {
    fn open() -> io::Result<SpawnAttr> {
        let mut attr = SpawnAttr {
            storage: Opaque::new(),
            flags: 0,
        };

        // SAFETY: same oversized aligned storage argument as FileActions.
        let result =
            unsafe { sys::posix_spawnattr_init(attr.storage.bytes.as_mut_ptr().cast()) };
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result));
        }

        Ok(attr)
    }

    fn set_pgroup(&mut self) -> io::Result<()> {
        let handle = self.storage.bytes.as_mut_ptr().cast();
        self.flags |= sys::POSIX_SPAWN_SETPGROUP;

        // SAFETY: initialized handle; setpgroup(0) plus the SETPGROUP
        // flag makes the child the leader of its own process group.
        let group = unsafe { sys::posix_spawnattr_setpgroup(handle, 0) };
        if group != 0 {
            return Err(io::Error::from_raw_os_error(group));
        }
        let flags = unsafe { sys::posix_spawnattr_setflags(handle, self.flags) };
        if flags != 0 {
            return Err(io::Error::from_raw_os_error(flags));
        }

        Ok(())
    }

    fn reset_signals(&mut self) -> io::Result<()> {
        let handle = self.storage.bytes.as_mut_ptr().cast();
        let mut full = sys::Sigset { raw: [0; 128] };
        let mut empty = sys::Sigset { raw: [0; 128] };
        self.flags |= sys::POSIX_SPAWN_SETSIGDEF | sys::POSIX_SPAWN_SETSIGMASK;

        // SAFETY: full/empty are 128-byte sigset_t buffers; fill/emptyset
        // only write within them, and the attr handle is initialized.
        unsafe {
            if sys::sigfillset(&mut full) != 0 || sys::sigemptyset(&mut empty) != 0 {
                return Err(crate::last_os_error());
            }
            let sigdef = sys::posix_spawnattr_setsigdefault(handle, &full);
            if sigdef != 0 {
                return Err(io::Error::from_raw_os_error(sigdef));
            }
            let sigmask = sys::posix_spawnattr_setsigmask(handle, &empty);
            if sigmask != 0 {
                return Err(io::Error::from_raw_os_error(sigmask));
            }
            let flags = sys::posix_spawnattr_setflags(handle, self.flags);
            if flags != 0 {
                return Err(io::Error::from_raw_os_error(flags));
            }
        }

        Ok(())
    }
}

impl Drop for SpawnAttr {
    fn drop(&mut self) {
        // SAFETY: destroy is paired with the successful init in `open`.
        unsafe {
            sys::posix_spawnattr_destroy(self.storage.bytes.as_mut_ptr().cast());
        }
    }
}

/// Spawns `spec.program`, returning the child pid.
pub fn spawn(spec: &SpawnSpec) -> io::Result<i32> {
    let program = CString::new(spec.program.as_str())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "program contains NUL"))?;

    let mut argv_words = spec.argv.clone();
    if argv_words.is_empty() {
        argv_words.push(spec.program.clone());
    }
    let argv_c = build_word_list(&argv_words)?;
    let env_list = spec
        .env
        .clone()
        .unwrap_or_else(|| std::env::vars().collect());
    let env_c = build_env_list(&env_list)?;

    let mut actions = FileActions::open()?;
    if let Some(dir) = &spec.cwd {
        let dir_c = CString::new(dir.as_str())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "cwd contains NUL"))?;
        actions.chdir(&dir_c)?;
    }
    for action in &spec.fd_actions {
        match action {
            FdAction::Dup { from, to } => actions.dup(*from, *to)?,
            FdAction::Close(fd) => actions.close(*fd)?,
            FdAction::OpenNull { fd, write } => actions.open_null(*fd, *write)?,
        }
    }

    let mut attr = SpawnAttr::open()?;
    if spec.new_pgroup {
        attr.set_pgroup()?;
    }
    if spec.reset_signals {
        attr.reset_signals()?;
    }

    let mut child: sys::pid_t = 0;
    // SAFETY: argv/envp are NUL-terminated C string lists owned by the
    // locals above and alive for the whole call; the actions and attr
    // handles were initialized by their open calls.
    let result = unsafe {
        sys::posix_spawn(
            &mut child,
            program.as_ptr(),
            actions.storage.bytes.as_ptr().cast(),
            attr.storage.bytes.as_ptr().cast(),
            argv_c.1.as_ptr(),
            env_c.1.as_ptr(),
        )
    };
    if result != 0 {
        return Err(io::Error::from_raw_os_error(result));
    }

    Ok(child)
}

/// Builds NUL-terminated C words; the owned strings stay alive alongside
/// the pointer list so nothing dangles across the spawn call.
fn build_word_list(
    words: &[String],
) -> io::Result<(Vec<CString>, Vec<*const sys::c_char>)> {
    let owned: Vec<CString> = words
        .iter()
        .map(|word| CString::new(word.as_str()))
        .collect::<Result<_, _>>()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "argv contains NUL"))?;

    let mut list: Vec<*const sys::c_char> = owned.iter().map(|word| word.as_ptr()).collect();
    list.push(std::ptr::null());

    Ok((owned, list))
}

fn build_env_list(
    entries: &[(String, String)],
) -> io::Result<(Vec<CString>, Vec<*const sys::c_char>)> {
    let owned: Vec<CString> = entries
        .iter()
        .map(|(name, value)| CString::new(format!("{name}={value}")))
        .collect::<Result<_, _>>()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "env contains NUL"))?;

    let mut list: Vec<*const sys::c_char> = owned.iter().map(|entry| entry.as_ptr()).collect();
    list.push(std::ptr::null());

    Ok((owned, list))
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::os::fd::FromRawFd;

    use super::*;

    /// A parent-to-child pipe pair, closed on drop.
    struct Pipes {
        read: i32,
        write: i32,
    }

    impl Pipes {
        fn open() -> Pipes {
            let mut ends = [0i32; 2];
            // SAFETY: pipe2 fills two descriptors; ownership is tracked by
            // this struct and closed exactly once in Drop.
            let made = unsafe { sys::pipe2(ends.as_mut_ptr(), 0) };
            assert_eq!(made, 0, "pipe2 must succeed in tests");

            Pipes {
                read: ends[0],
                write: ends[1],
            }
        }

        fn reader(&self) -> std::fs::File {
            // SAFETY: the read end transfers ownership into an OwnedFd, so
            // Drop closes it exactly once.
            let owned = unsafe { std::os::fd::OwnedFd::from_raw_fd(self.read) };
            std::fs::File::from(owned)
        }

        fn writer(&self) -> std::fs::File {
            let owned = unsafe { std::os::fd::OwnedFd::from_raw_fd(self.write) };
            std::fs::File::from(owned)
        }
    }

    fn wait_for_exit(pid: i32) -> crate::status::ExitStatus {
        for _ in 0..500 {
            if let Some(done) = crate::status::try_wait(pid).expect("try_wait works") {
                return done;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        panic!("child did not exit within the wait budget");
    }

    fn capture(spec: &mut SpawnSpec) -> String {
        let pipes = Pipes::open();
        spec.fd_actions.push(FdAction::Dup {
            from: pipes.write,
            to: 1,
        });

        let pid = spawn(spec).expect("spawn succeeds");
        drop(pipes.writer());

        let mut text = String::new();
        pipes
            .reader()
            .read_to_string(&mut text)
            .expect("pipe read succeeds");
        let exit = wait_for_exit(pid);

        assert_eq!(exit, crate::status::ExitStatus::Exited(0));
        text
    }

    #[test]
    fn captures_child_stdout_through_dup() {
        let spec = &mut SpawnSpec {
            program: "/bin/echo".into(),
            argv: vec!["echo".into(), "ultron".into()],
            ..SpawnSpec::default()
        };

        assert_eq!(capture(spec), "ultron\n");
    }

    #[test]
    fn maps_arbitrary_child_fds() {
        let out = Pipes::open();
        let err = Pipes::open();

        let spec = SpawnSpec {
            program: "/bin/sh".into(),
            argv: vec![
                "sh".into(),
                "-c".into(),
                "printf pipe3 >&3; printf pipe4 >&4".into(),
            ],
            fd_actions: vec![
                FdAction::Dup { from: out.write, to: 3 },
                FdAction::Dup { from: err.write, to: 4 },
            ],
            ..SpawnSpec::default()
        };

        let pid = spawn(&spec).expect("spawn succeeds");
        drop(out.writer());
        drop(err.writer());

        let mut first = String::new();
        out.reader().read_to_string(&mut first).expect("fd 3 read");
        let mut second = String::new();
        err.reader().read_to_string(&mut second).expect("fd 4 read");
        let exit = wait_for_exit(pid);

        assert_eq!(exit, crate::status::ExitStatus::Exited(0));
        assert_eq!(first, "pipe3");
        assert_eq!(second, "pipe4");
    }

    #[test]
    fn passes_explicit_environment() {
        let spec = &mut SpawnSpec {
            program: "/usr/bin/env".into(),
            argv: vec!["env".into()],
            env: Some(vec![("ULTRON_PROBE".to_string(), "present".to_string())]),
            ..SpawnSpec::default()
        };

        assert!(capture(spec).contains("ULTRON_PROBE=present"));
    }

    #[test]
    fn missing_program_reports_not_found() {
        let spec = SpawnSpec {
            program: "/nonexistent/ultron-probe".into(),
            ..SpawnSpec::default()
        };

        let error = spawn(&spec).expect_err("missing program must fail");
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    }
}
