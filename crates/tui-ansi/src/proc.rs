//! Bounded execution of external terminal helper binaries (clipboard tools, tmux, git, etc.)
//! looked up on the session's `PATH`.

use std::ffi::OsStr;
use std::time::Duration;

use proc_shim::command::{Command, Stdio};

/// Run `name` found on `path_var`, returning its stdout when it exits with status 0.
/// Writers (when `input` is `Some`) receive `Stdio::null()` for stdout because tools like
/// `xclip` daemonize and would hold a piped stdout open.
pub fn run<S: AsRef<OsStr>>(
    name: &str,
    path_var: Option<&str>,
    args: &[S],
    input: Option<&str>,
    timeout: Option<Duration>,
) -> Option<Vec<u8>> {
    let bound = signals::child::Bound {
        timeout,
        ..Default::default()
    };
    let stdout_cfg = if input.is_some() {
        Stdio::null()
    } else {
        Stdio::piped()
    };
    let program = jsrt::process::which(name, path_var?)?;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdout(stdout_cfg)
        .stderr(Stdio::null());
    let output = signals::child::run(&mut command, input.map(str::as_bytes), bound).ok()?;
    output.success().then_some(output.stdout)
}
