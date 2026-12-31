//! Attached SSH machines: owner `~/.ssh/config` alias parsing, host-key approval & pinning,
//! remote daemon bootstrap/version handshake, monotonic reconnect epochs, fail-closed remote
//! `Machine` operations enforcing `Work` rules, and authenticated `/_ultron-roam/ssh/*` HTTP routes.

pub mod config;
pub mod http;
pub mod manager;
pub mod transport;
pub mod types;

pub use config::{build_ssh_command_args, parse_ssh_config_aliases, validate_jump_host};
pub use http::{
    SSH_ALIASES_PATH, SSH_APPROVE_PATH, SSH_CONNECT_PATH, SSH_DISCONNECT_PATH, SSH_HOSTS_PATH, SSH_PROBE_PATH,
    SSH_RECONNECT_PATH, SSH_STAT_PATH, register_ssh_routes,
};
pub use manager::{SshMachineHandle, SshMachineManager};
pub use transport::{DaemonHandshake, DisposableSshTransport, PresentedHostKey, SshTransport};
pub use types::{
    BootstrapStage, CURRENT_DAEMON_VERSION, PinnedHostKey, SSH_HOST_KIND, SUPPORTED_DAEMON_PROTOCOL_MAX,
    SUPPORTED_DAEMON_PROTOCOL_MIN, SshBootstrapResult, SshConfigAlias, SshDiscoveryResult, SshError, SshHost,
    SshHostState, SshKeyRef, SshProbeResult,
};
