//! Peer-credential authenticated local machine daemon, transport, workspace primitives,
//! process-group cancellation, bounded HTTP proxy, retained PTY sessions, sandbox launcher adapter,
//! and login-shell environment follower.

pub mod daemon;
pub mod file_stream;
pub mod fs_ops;
pub mod http_proxy;
pub mod process;
pub mod protocol;
pub mod pty;
pub mod sandbox_adapter;
pub mod shell_env;
pub mod ssh;
pub mod watch;

pub use daemon::{MachineClient, MachineDaemon, MachineDaemonConfig, RevokeReport};
pub use protocol::{
    ExecResult, HttpProxyResponse, LeaseGrant, ListFilesEntry, MachineError, MachineLeaseId, MachineRequest,
    MachineResponse, MachineSearchMatch, MachineWatchEvent, PtyId, StatEntry, WatchId,
};
pub use sandbox_adapter::{SandboxAdapter, SandboxStatus};
pub use shell_env::{STARTUP_DOTFILES, ShellEnvFollower, capture_login_shell_env};
