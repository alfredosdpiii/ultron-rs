//! Drop-in replacement for `std::process::{Command, Child, Stdio, Output, ExitStatus}`
//! built over `proc_shim::spawn`, `proc_shim::status`, and `proc_shim::sys::pipe2`.

use std::collections::BTreeMap;
use std::ffi::{CString, OsStr, OsString};
use std::fmt;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use crate::spawn::{self, FdAction, SpawnSpec};
use crate::status;
use crate::sys;

const STDIN_FD: i32 = 0;
const STDOUT_FD: i32 = 1;
const STDERR_FD: i32 = 2;

/// Owned file descriptor closed automatically on drop.
#[derive(Debug)]
struct PipeFd {
    fd: i32,
}

impl PipeFd {
    fn from_raw(fd: i32) -> Self {
        Self { fd }
    }

    fn raw(&self) -> i32 {
        self.fd
    }
}

impl Drop for PipeFd {
    fn drop(&mut self) {
        // SAFETY: `PipeFd` owns the descriptor returned by `pipe2` and closes it once.
        unsafe {
            sys::close(self.fd);
        }
    }
}

fn make_pipe() -> io::Result<(PipeFd, PipeFd)> {
    let mut ends = [0i32; 2];
    // SAFETY: `pipe2` initializes both elements of `ends` on success.
    let result = unsafe { sys::pipe2(ends.as_mut_ptr(), sys::O_CLOEXEC) };
    if result != 0 {
        return Err(crate::last_os_error());
    }
    Ok((PipeFd::from_raw(ends[0]), PipeFd::from_raw(ends[1])))
}

/// Handle to a child process's standard input stream.
#[derive(Debug)]
pub struct ChildStdin(PipeFd);

impl Write for ChildStdin {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        loop {
            // SAFETY: `buf` is valid for `buf.len()` bytes and `self.0.fd` is an open pipe fd.
            let written = unsafe { sys::write(self.0.fd, buf.as_ptr().cast(), buf.len()) };
            if written >= 0 {
                return Ok(written as usize);
            }
            let err = crate::last_os_error();
            if err.raw_os_error() != Some(sys::EINTR) {
                return Err(err);
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Handle to a child process's standard output stream.
#[derive(Debug)]
pub struct ChildStdout(PipeFd);

impl Read for ChildStdout {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        read_pipe(&self.0, buf)
    }
}

/// Handle to a child process's standard error stream.
#[derive(Debug)]
pub struct ChildStderr(PipeFd);

impl Read for ChildStderr {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        read_pipe(&self.0, buf)
    }
}

fn read_pipe(pipe: &PipeFd, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        // SAFETY: `buf` is valid for `buf.len()` writable bytes and `pipe.fd` is an open pipe fd.
        let count = unsafe { sys::read(pipe.fd, buf.as_mut_ptr().cast(), buf.len()) };
        if count >= 0 {
            return Ok(count as usize);
        }
        let err = crate::last_os_error();
        if err.raw_os_error() != Some(sys::EINTR) {
            return Err(err);
        }
    }
}

#[derive(Debug)]
enum StdioKind {
    Inherit,
    Piped,
    Null,
    Fd(PipeFd),
}

/// Configuration for a child process's standard I/O stream.
#[derive(Debug)]
pub struct Stdio(StdioKind);

impl Stdio {
    pub fn piped() -> Self {
        Self(StdioKind::Piped)
    }

    pub fn null() -> Self {
        Self(StdioKind::Null)
    }

    pub fn inherit() -> Self {
        Self(StdioKind::Inherit)
    }
}

impl From<std::fs::File> for Stdio {
    fn from(file: std::fs::File) -> Self {
        use std::os::fd::IntoRawFd;
        Self(StdioKind::Fd(PipeFd::from_raw(file.into_raw_fd())))
    }
}

impl From<std::io::PipeWriter> for Stdio {
    fn from(writer: std::io::PipeWriter) -> Self {
        use std::os::fd::IntoRawFd;
        Self(StdioKind::Fd(PipeFd::from_raw(writer.into_raw_fd())))
    }
}

impl From<std::io::PipeReader> for Stdio {
    fn from(reader: std::io::PipeReader) -> Self {
        use std::os::fd::IntoRawFd;
        Self(StdioKind::Fd(PipeFd::from_raw(reader.into_raw_fd())))
    }
}

impl From<std::os::fd::OwnedFd> for Stdio {
    fn from(fd: std::os::fd::OwnedFd) -> Self {
        use std::os::fd::IntoRawFd;
        Self(StdioKind::Fd(PipeFd::from_raw(fd.into_raw_fd())))
    }
}

/// Exit status of a finished child process.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExitStatus(status::ExitStatus);

impl ExitStatus {
    pub fn success(&self) -> bool {
        matches!(self.0, status::ExitStatus::Exited(0))
    }

    pub fn code(&self) -> Option<i32> {
        match self.0 {
            status::ExitStatus::Exited(code) => Some(code),
            status::ExitStatus::Signaled(_) => None,
        }
    }

    pub fn signal(&self) -> Option<i32> {
        match self.0 {
            status::ExitStatus::Exited(_) => None,
            status::ExitStatus::Signaled(sig) => Some(sig),
        }
    }
}

impl From<status::ExitStatus> for ExitStatus {
    fn from(raw: status::ExitStatus) -> Self {
        Self(raw)
    }
}

impl fmt::Display for ExitStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            status::ExitStatus::Exited(code) => write!(formatter, "exit status: {code}"),
            status::ExitStatus::Signaled(sig) => write!(formatter, "signal: {sig}"),
        }
    }
}

/// Captured output of a finished child process.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Output {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Handle to a running or finished child process.
#[derive(Debug)]
pub struct Child {
    pid: i32,
    reaped: Option<ExitStatus>,
    pub stdin: Option<ChildStdin>,
    pub stdout: Option<ChildStdout>,
    pub stderr: Option<ChildStderr>,
}

impl Child {
    pub fn id(&self) -> u32 {
        self.pid as u32
    }

    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        drop(self.stdin.take());
        if let Some(done) = self.reaped {
            return Ok(done);
        }
        let done = ExitStatus::from(status::wait(self.pid)?);
        self.reaped = Some(done);
        Ok(done)
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if let Some(done) = self.reaped {
            return Ok(Some(done));
        }
        let maybe = status::try_wait(self.pid)?.map(ExitStatus::from);
        if let Some(done) = maybe {
            self.reaped = Some(done);
        }
        Ok(maybe)
    }

    pub fn kill(&mut self) -> io::Result<()> {
        if self.reaped.is_some() {
            return Ok(());
        }
        status::kill(self.pid, sys::SIGKILL)
    }

    pub fn wait_with_output(mut self) -> io::Result<Output> {
        drop(self.stdin.take());
        let (stdout, stderr) = drain_streams(self.stdout.take(), self.stderr.take())?;
        let exit = self.wait()?;
        Ok(Output {
            status: exit,
            stdout,
            stderr,
        })
    }
}

fn drain_streams(
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let err_thread = stderr.map(|mut stream| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            stream.read_to_end(&mut bytes).map(|_| bytes)
        })
    });

    let mut out_bytes = Vec::new();
    let out_result = match stdout {
        Some(mut stream) => stream.read_to_end(&mut out_bytes).map(|_| ()),
        None => Ok(()),
    };

    let err_bytes = match err_thread {
        Some(handle) => match handle.join() {
            Ok(result) => result?,
            Err(_) => return Err(io::Error::other("stderr reader thread panicked")),
        },
        None => Vec::new(),
    };

    out_result?;
    Ok((out_bytes, err_bytes))
}

/// Process builder mirroring `std::process::Command`.
#[derive(Debug)]
pub struct Command {
    program: OsString,
    args: Vec<OsString>,
    env_clear: bool,
    envs: BTreeMap<OsString, Option<OsString>>,
    cwd: Option<PathBuf>,
    stdin: Option<StdioKind>,
    stdout: Option<StdioKind>,
    stderr: Option<StdioKind>,
    new_pgroup: bool,
}

impl Command {
    pub fn new<S: AsRef<OsStr>>(program: S) -> Self {
        Self {
            program: program.as_ref().to_os_string(),
            args: Vec::new(),
            env_clear: false,
            envs: BTreeMap::new(),
            cwd: None,
            stdin: None,
            stdout: None,
            stderr: None,
            new_pgroup: false,
        }
    }

    pub fn arg<S: AsRef<OsStr>>(&mut self, arg: S) -> &mut Self {
        self.args.push(arg.as_ref().to_os_string());
        self
    }

    pub fn args<I, S>(&mut self, args: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        for item in args {
            self.args.push(item.as_ref().to_os_string());
        }
        self
    }

    pub fn env<K, V>(&mut self, key: K, val: V) -> &mut Self
    where
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        self.envs.insert(
            key.as_ref().to_os_string(),
            Some(val.as_ref().to_os_string()),
        );
        self
    }

    pub fn envs<I, K, V>(&mut self, vars: I) -> &mut Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        for (key, val) in vars {
            self.env(key, val);
        }
        self
    }

    pub fn env_remove<K: AsRef<OsStr>>(&mut self, key: K) -> &mut Self {
        let key_os = key.as_ref().to_os_string();
        if self.env_clear {
            self.envs.remove(&key_os);
        } else {
            self.envs.insert(key_os, None);
        }
        self
    }

    pub fn env_clear(&mut self) -> &mut Self {
        self.env_clear = true;
        self.envs.clear();
        self
    }

    pub fn current_dir<P: AsRef<Path>>(&mut self, dir: P) -> &mut Self {
        self.cwd = Some(dir.as_ref().to_path_buf());
        self
    }

    pub fn stdin<T: Into<Stdio>>(&mut self, cfg: T) -> &mut Self {
        self.stdin = Some(cfg.into().0);
        self
    }

    pub fn stdout<T: Into<Stdio>>(&mut self, cfg: T) -> &mut Self {
        self.stdout = Some(cfg.into().0);
        self
    }

    pub fn stderr<T: Into<Stdio>>(&mut self, cfg: T) -> &mut Self {
        self.stderr = Some(cfg.into().0);
        self
    }

    pub fn process_group(&mut self, pgroup: i32) -> &mut Self {
        self.new_pgroup = pgroup == 0;
        self
    }

    pub fn get_program(&self) -> &OsStr {
        self.program.as_os_str()
    }

    pub fn get_args(&self) -> impl Iterator<Item = &OsStr> {
        self.args.iter().map(OsString::as_os_str)
    }

    pub fn get_envs(&self) -> impl Iterator<Item = (&OsStr, Option<&OsStr>)> {
        self.envs
            .iter()
            .map(|(key, val)| (key.as_os_str(), val.as_deref()))
    }

    pub fn get_current_dir(&self) -> Option<&Path> {
        self.cwd.as_deref()
    }

    pub fn spawn(&mut self) -> io::Result<Child> {
        let stdin_cfg = self.stdin.as_ref().unwrap_or(&StdioKind::Inherit);
        let stdout_cfg = self.stdout.as_ref().unwrap_or(&StdioKind::Inherit);
        let stderr_cfg = self.stderr.as_ref().unwrap_or(&StdioKind::Inherit);
        self.spawn_with(stdin_cfg, stdout_cfg, stderr_cfg)
    }

    pub fn output(&mut self) -> io::Result<Output> {
        let stdin_cfg = self.stdin.as_ref().unwrap_or(&StdioKind::Null);
        let child = self.spawn_with(stdin_cfg, &StdioKind::Piped, &StdioKind::Piped)?;
        child.wait_with_output()
    }

    pub fn status(&mut self) -> io::Result<ExitStatus> {
        let mut child = self.spawn()?;
        child.wait()
    }

    fn spawn_with(
        &self,
        stdin_cfg: &StdioKind,
        stdout_cfg: &StdioKind,
        stderr_cfg: &StdioKind,
    ) -> io::Result<Child> {
        let env = self.build_env();
        let program_text = os_to_string(&self.program)?;
        let resolved_program = resolve_program(&program_text, env.as_deref(), self.env_clear);

        let mut argv = Vec::with_capacity(self.args.len() + 1);
        argv.push(program_text);
        for arg in &self.args {
            argv.push(os_to_string(arg)?);
        }

        let cwd = match &self.cwd {
            Some(dir) => Some(os_to_string(dir.as_os_str())?),
            None => None,
        };

        let mut fd_actions = Vec::new();
        let mut child_ends = Vec::new();

        let stdin = wire_input(stdin_cfg, STDIN_FD, &mut fd_actions, &mut child_ends)?;
        let stdout = wire_output(stdout_cfg, STDOUT_FD, &mut fd_actions, &mut child_ends)?;
        let stderr = wire_output(stderr_cfg, STDERR_FD, &mut fd_actions, &mut child_ends)?;

        let spec = SpawnSpec {
            program: resolved_program,
            argv,
            env,
            cwd,
            fd_actions,
            new_pgroup: self.new_pgroup,
            reset_signals: false,
        };

        let pid = spawn::spawn(&spec)?;
        drop(child_ends);

        Ok(Child {
            pid,
            reaped: None,
            stdin: stdin.map(ChildStdin),
            stdout: stdout.map(ChildStdout),
            stderr: stderr.map(ChildStderr),
        })
    }

    fn build_env(&self) -> Option<Vec<(String, String)>> {
        if !self.env_clear && self.envs.is_empty() {
            return None;
        }

        let mut merged: BTreeMap<String, String> = if self.env_clear {
            BTreeMap::new()
        } else {
            std::env::vars().collect()
        };

        for (key, value) in &self.envs {
            let key_str = key.to_string_lossy().into_owned();
            match value {
                Some(val) => {
                    merged.insert(key_str, val.to_string_lossy().into_owned());
                }
                None => {
                    merged.remove(&key_str);
                }
            }
        }

        Some(merged.into_iter().collect())
    }
}

fn wire_input(
    kind: &StdioKind,
    target_fd: i32,
    actions: &mut Vec<FdAction>,
    child_ends: &mut Vec<PipeFd>,
) -> io::Result<Option<PipeFd>> {
    match kind {
        StdioKind::Inherit => Ok(None),
        StdioKind::Null => {
            actions.push(FdAction::OpenNull {
                fd: target_fd,
                write: false,
            });
            Ok(None)
        }
        StdioKind::Piped => {
            let (read_end, write_end) = make_pipe()?;
            actions.push(FdAction::Dup {
                from: read_end.raw(),
                to: target_fd,
            });
            child_ends.push(read_end);
            Ok(Some(write_end))
        }
        StdioKind::Fd(fd) => {
            actions.push(FdAction::Dup {
                from: fd.raw(),
                to: target_fd,
            });
            Ok(None)
        }
    }
}

fn wire_output(
    kind: &StdioKind,
    target_fd: i32,
    actions: &mut Vec<FdAction>,
    child_ends: &mut Vec<PipeFd>,
) -> io::Result<Option<PipeFd>> {
    match kind {
        StdioKind::Inherit => Ok(None),
        StdioKind::Null => {
            actions.push(FdAction::OpenNull {
                fd: target_fd,
                write: true,
            });
            Ok(None)
        }
        StdioKind::Piped => {
            let (read_end, write_end) = make_pipe()?;
            actions.push(FdAction::Dup {
                from: write_end.raw(),
                to: target_fd,
            });
            child_ends.push(write_end);
            Ok(Some(read_end))
        }
        StdioKind::Fd(fd) => {
            actions.push(FdAction::Dup {
                from: fd.raw(),
                to: target_fd,
            });
            Ok(None)
        }
    }
}

fn os_to_string(value: &OsStr) -> io::Result<String> {
    match value.to_str() {
        Some(text) => Ok(text.to_owned()),
        None => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "argument is not valid UTF-8",
        )),
    }
}

fn resolve_program(
    program: &str,
    env: Option<&[(String, String)]>,
    env_clear: bool,
) -> String {
    if program.contains('/') {
        return program.to_owned();
    }

    let search_path = match env {
        Some(entries) => entries
            .iter()
            .find(|(key, _)| key == "PATH")
            .map(|(_, val)| val.clone()),
        None if !env_clear => std::env::var("PATH").ok(),
        None => None,
    };

    let Some(path_var) = search_path else {
        return program.to_owned();
    };

    for dir in path_var.split(':') {
        let base = if dir.is_empty() { "." } else { dir };
        let candidate = Path::new(base).join(program);
        if is_executable_file(&candidate) {
            if let Some(found) = candidate.to_str() {
                return found.to_owned();
            }
        }
    }

    program.to_owned()
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    let Some(path_str) = path.to_str() else {
        return false;
    };
    let Ok(cstr) = CString::new(path_str) else {
        return false;
    };
    // SAFETY: `cstr` is a valid NUL-terminated path string.
    unsafe { sys::access(cstr.as_ptr(), sys::X_OK) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_captures_stdout_and_stderr() {
        let out = Command::new("sh")
            .args(["-c", "printf out; printf err >&2"])
            .output()
            .expect("sh output succeeds");

        assert!(out.status.success());
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(out.status.signal(), None);
        assert_eq!(out.stdout, b"out");
        assert_eq!(out.stderr, b"err");
    }

    #[test]
    fn piped_stdin_round_trip() {
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("cat spawns");

        let mut stdin = child.stdin.take().expect("stdin piped");
        stdin.write_all(b"hello proc_shim").expect("write stdin");
        drop(stdin);

        let out = child.wait_with_output().expect("wait_with_output");
        assert!(out.status.success());
        assert_eq!(out.stdout, b"hello proc_shim");
    }

    #[test]
    fn env_clear_and_env_override() {
        let out = Command::new("env")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("KEEP_ME", "yes")
            .output()
            .expect("env runs");

        assert!(out.status.success());
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("KEEP_ME=yes"));
        assert!(!text.contains("HOME="));
    }

    #[test]
    fn status_reports_exit_code() {
        let status = Command::new("sh")
            .args(["-c", "exit 7"])
            .status()
            .expect("status succeeds");
        assert!(!status.success());
        assert_eq!(status.code(), Some(7));
    }

    #[test]
    fn kill_terminates_running_child() {
        let mut sleeper = Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .expect("sleep spawns");
        assert!(sleeper.id() > 0);
        assert!(sleeper.try_wait().expect("try_wait").is_none());

        sleeper.kill().expect("kill succeeds");
        let killed = sleeper.wait().expect("wait after kill");
        assert!(!killed.success());
        assert_eq!(killed.signal(), Some(sys::SIGKILL));
        assert_eq!(sleeper.wait().expect("second wait is cached"), killed);
    }

    #[test]
    fn current_dir_and_getters() {
        let mut cmd = Command::new("pwd");
        cmd.current_dir("/tmp").env("B", "2").env("A", "1");

        assert_eq!(cmd.get_program(), OsStr::new("pwd"));
        assert_eq!(cmd.get_current_dir(), Some(Path::new("/tmp")));
        let envs: Vec<_> = cmd.get_envs().collect();
        assert_eq!(
            envs,
            vec![
                (OsStr::new("A"), Some(OsStr::new("1"))),
                (OsStr::new("B"), Some(OsStr::new("2"))),
            ]
        );

        let out = cmd.output().expect("pwd runs");
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "/tmp");
    }
}
