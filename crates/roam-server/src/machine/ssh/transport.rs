use super::config::validate_jump_host;
use super::types::{
    BootstrapStage, CURRENT_DAEMON_VERSION, SUPPORTED_DAEMON_PROTOCOL_MAX, SUPPORTED_DAEMON_PROTOCOL_MIN, SshError,
    SshHost,
};
use crate::machine::fs_ops::{list_files, read_file, resolve_safe_path, search_files, stat_path, write_file};
use crate::machine::process::{ExecParams, ProcessRegistry, run_exec};
use crate::machine::protocol::{MachineError, MachineRequest, MachineResponse};
use crate::machine::sandbox_adapter::SandboxAdapter;
use roam_core::machine::ProtectedPaths;
use roam_core::ports::machine::MachinePlatform;
use roam_core::ports::plugins::BoxFuture;
use sandbox::settings::Mode;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::watch;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresentedHostKey {
    pub algorithm: String,
    pub fingerprint: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DaemonHandshake {
    pub daemon_version: String,
    pub protocol_version: u32,
    pub remote_home: PathBuf,
    pub platform: MachinePlatform,
}

/// Transport abstraction for an SSH host connection and its remote daemon channel.
pub trait SshTransport: Send + Sync {
    fn present_host_key(&self) -> Result<PresentedHostKey, SshError>;
    fn is_link_up(&self) -> bool;
    fn bootstrap_daemon<'a>(&'a self, host: &'a SshHost) -> BoxFuture<'a, Result<DaemonHandshake, SshError>>;
    fn cleanup_staging(&self) -> Result<(), SshError>;
    fn drop_link(&self);
    fn dispatch<'a>(&'a self, req: MachineRequest) -> BoxFuture<'a, Result<MachineResponse, SshError>>;
    fn remote_root(&self) -> PathBuf;
    fn remote_home(&self) -> PathBuf;
    fn protected_paths(&self) -> ProtectedPaths;
}

struct DisposableState {
    host_key: PresentedHostKey,
    link_up: bool,
    binary_available: bool,
    daemon_version: String,
    protocol_version: u32,
    denied_users: BTreeSet<String>,
    fail_bootstrap_at: Option<BootstrapStage>,
    staging_dirty: bool,
    staging_cleanups: u64,
    rtt: Duration,
    recorded_jump_hops: Vec<String>,
    remote_env: BTreeMap<String, String>,
    ops_executed: u64,
}

/// Isolated disposable SSH transport/daemon fixture backed by a dedicated remote root directory
/// (strictly disjoint from any local workspace root) with controllable fault injection and RTT.
pub struct DisposableSshTransport {
    remote_root: PathBuf,
    remote_home: PathBuf,
    protected: ProtectedPaths,
    platform: MachinePlatform,
    sandbox: SandboxAdapter,
    processes: ProcessRegistry,
    state: Arc<RwLock<DisposableState>>,
}

impl DisposableSshTransport {
    pub fn new(
        remote_root: PathBuf,
        remote_home: PathBuf,
        protected: ProtectedPaths,
        fingerprint: impl Into<String>,
    ) -> Self {
        let mut remote_env = BTreeMap::new();
        remote_env.insert("HOME".to_owned(), remote_home.to_string_lossy().into_owned());
        remote_env.insert("ROAM_REMOTE_SSH".to_owned(), "1".to_owned());
        let sandbox = SandboxAdapter::new(Mode::Off, remote_home.clone());
        Self {
            remote_root,
            remote_home,
            protected,
            platform: MachinePlatform::Posix,
            sandbox,
            processes: ProcessRegistry::new(),
            state: Arc::new(RwLock::new(DisposableState {
                host_key: PresentedHostKey {
                    algorithm: "ssh-ed25519".to_owned(),
                    fingerprint: fingerprint.into(),
                },
                link_up: true,
                binary_available: true,
                daemon_version: CURRENT_DAEMON_VERSION.to_owned(),
                protocol_version: SUPPORTED_DAEMON_PROTOCOL_MIN,
                denied_users: BTreeSet::new(),
                fail_bootstrap_at: None,
                staging_dirty: false,
                staging_cleanups: 0,
                rtt: Duration::ZERO,
                recorded_jump_hops: Vec::new(),
                remote_env,
                ops_executed: 0,
            })),
        }
    }

    pub fn rotate_host_key(&self, new_fingerprint: impl Into<String>) {
        if let Ok(mut guard) = self.state.write() {
            guard.host_key.fingerprint = new_fingerprint.into();
        }
    }

    pub fn drop_transport(&self) {
        if let Ok(mut guard) = self.state.write() {
            guard.link_up = false;
        }
    }

    pub fn restore_transport(&self) {
        if let Ok(mut guard) = self.state.write() {
            guard.link_up = true;
        }
    }

    pub fn set_binary_available(&self, available: bool) {
        if let Ok(mut guard) = self.state.write() {
            guard.binary_available = available;
        }
    }

    pub fn set_daemon_version(&self, version: impl Into<String>, protocol_version: u32) {
        if let Ok(mut guard) = self.state.write() {
            guard.daemon_version = version.into();
            guard.protocol_version = protocol_version;
        }
    }

    pub fn deny_user(&self, user: impl Into<String>) {
        if let Ok(mut guard) = self.state.write() {
            guard.denied_users.insert(user.into());
        }
    }

    pub fn set_fail_bootstrap_at(&self, stage: Option<BootstrapStage>) {
        if let Ok(mut guard) = self.state.write() {
            guard.fail_bootstrap_at = stage;
        }
    }

    pub fn set_rtt(&self, rtt: Duration) {
        if let Ok(mut guard) = self.state.write() {
            guard.rtt = rtt;
        }
    }

    pub fn set_remote_env(&self, key: impl Into<String>, value: impl Into<String>) {
        if let Ok(mut guard) = self.state.write() {
            guard.remote_env.insert(key.into(), value.into());
        }
    }

    pub fn staging_dirty(&self) -> bool {
        self.state.read().is_ok_and(|g| g.staging_dirty)
    }

    pub fn staging_cleanups(&self) -> u64 {
        self.state.read().map_or(0, |g| g.staging_cleanups)
    }

    pub fn recorded_jump_hops(&self) -> Vec<String> {
        self.state.read().map_or_default(|g| g.recorded_jump_hops.clone())
    }

    pub fn ops_executed(&self) -> u64 {
        self.state.read().map_or(0, |g| g.ops_executed)
    }

    fn current_rtt(&self) -> Duration {
        self.state.read().map_or(Duration::ZERO, |g| g.rtt)
    }

    fn validate_bootstrap_preconditions(&self, host: &SshHost) -> Result<DaemonHandshake, SshError> {
        let mut guard = self.state.write().map_err(|_| SshError::Transport {
            message: "transport state poisoned".to_owned(),
        })?;
        if !guard.link_up {
            return Err(SshError::Disconnected {
                host_id: host.id.as_str().to_owned(),
                reason: "remote transport unreachable".to_owned(),
            });
        }
        if guard.denied_users.contains(&host.user) {
            return Err(SshError::AuthDenied {
                host_id: host.id.as_str().to_owned(),
                user: host.user.clone(),
                reason: "permission denied (publickey)".to_owned(),
            });
        }
        if let Some(jump) = host.jump_host.as_deref() {
            guard.recorded_jump_hops = validate_jump_host(jump)?;
        }
        if !guard.binary_available {
            return Err(SshError::MissingRemoteBinary {
                host_id: host.id.as_str().to_owned(),
                binary: "roam-env-daemon".to_owned(),
            });
        }
        if let Some(stage) = guard.fail_bootstrap_at {
            guard.staging_dirty = true;
            return Err(SshError::BootstrapInterrupted {
                host_id: host.id.as_str().to_owned(),
                stage,
                cleaned_up: false,
            });
        }
        let pv = guard.protocol_version;
        if !(SUPPORTED_DAEMON_PROTOCOL_MIN..=SUPPORTED_DAEMON_PROTOCOL_MAX).contains(&pv) {
            return Err(SshError::IncompatibleDaemonVersion {
                host_id: host.id.as_str().to_owned(),
                remote_version: guard.daemon_version.clone(),
                supported_min: SUPPORTED_DAEMON_PROTOCOL_MIN,
                supported_max: SUPPORTED_DAEMON_PROTOCOL_MAX,
            });
        }
        Ok(DaemonHandshake {
            daemon_version: guard.daemon_version.clone(),
            protocol_version: pv,
            remote_home: self.remote_home.clone(),
            platform: self.platform,
        })
    }

    async fn execute_request(&self, req: MachineRequest) -> Result<MachineResponse, SshError> {
        let rtt = self.current_rtt();
        if !rtt.is_zero() {
            tokio::time::sleep(rtt).await;
        }
        let env_snapshot = {
            let mut guard = self.state.write().map_err(|_| SshError::Transport {
                message: "transport state poisoned".to_owned(),
            })?;
            if !guard.link_up {
                return Err(SshError::Transport {
                    message: "ssh transport disconnected".to_owned(),
                });
            }
            guard.ops_executed = guard.ops_executed.saturating_add(1);
            guard.remote_env.clone()
        };

        let result = self.dispatch_fs_or_exec(req, env_snapshot).await;
        result.map_err(|err| match err {
            MachineError::ProtectedPath { path } => SshError::ProtectedPath { path },
            other => SshError::Machine { error: other },
        })
    }

    async fn dispatch_fs_or_exec(
        &self,
        req: MachineRequest,
        env_snapshot: BTreeMap<String, String>,
    ) -> Result<MachineResponse, MachineError> {
        match req {
            MachineRequest::Stat { path, .. } => {
                let entry = stat_path(&self.remote_root, &self.protected, &path)?;
                Ok(MachineResponse::Stat { entry })
            }
            MachineRequest::ListFiles { path, max_entries, .. } => {
                let entries = list_files(&self.remote_root, &self.protected, &path, max_entries)?;
                Ok(MachineResponse::ListFiles { entries })
            }
            MachineRequest::ReadFile { path, max_bytes, .. } => {
                let (content, truncated) = read_file(&self.remote_root, &self.protected, &path, max_bytes)?;
                Ok(MachineResponse::ReadFile { content, truncated })
            }
            MachineRequest::WriteFile { path, content, .. } => {
                let bytes_written = write_file(&self.remote_root, &self.protected, &path, &content)?;
                Ok(MachineResponse::WriteFile { bytes_written })
            }
            MachineRequest::Search {
                path,
                query,
                is_regex,
                max_matches,
                ..
            } => {
                let matches = search_files(&self.remote_root, &self.protected, &path, &query, is_regex, max_matches)?;
                Ok(MachineResponse::Search { matches })
            }
            MachineRequest::Exec {
                lease_id,
                program,
                args,
                cwd,
                env,
                timeout_ms,
            } => {
                let mut merged = env_snapshot;
                merged.extend(env);
                self.dispatch_exec(ExecParams {
                    lease_id: &lease_id,
                    program: &program,
                    args: &args,
                    cwd: std::path::Path::new(cwd.as_deref().unwrap_or(".")),
                    env: &merged,
                    timeout_ms,
                })
                .await
            }
            MachineRequest::ShellEnvSnapshot { .. } => Ok(MachineResponse::ShellEnv { vars: env_snapshot }),
            other => Err(MachineError::InvalidRequest {
                message: format!("unsupported remote ssh machine op: {other:?}"),
            }),
        }
    }

    async fn dispatch_exec(&self, mut params: ExecParams<'_>) -> Result<MachineResponse, MachineError> {
        let raw_cwd = params.cwd.to_string_lossy();
        let resolved_cwd = resolve_safe_path(&self.remote_root, &self.protected, &raw_cwd)?;
        params.cwd = &resolved_cwd;
        let (_tx, revoke_rx) = watch::channel(false);
        let result = run_exec(&self.sandbox, &self.processes, revoke_rx, params).await?;
        Ok(MachineResponse::Exec { result })
    }
}

impl SshTransport for DisposableSshTransport {
    fn present_host_key(&self) -> Result<PresentedHostKey, SshError> {
        let guard = self.state.read().map_err(|_| SshError::Transport {
            message: "transport state poisoned".to_owned(),
        })?;
        Ok(guard.host_key.clone())
    }

    fn is_link_up(&self) -> bool {
        self.state.read().is_ok_and(|g| g.link_up)
    }

    fn bootstrap_daemon<'a>(&'a self, host: &'a SshHost) -> BoxFuture<'a, Result<DaemonHandshake, SshError>> {
        Box::pin(async move {
            let rtt = self.current_rtt();
            if !rtt.is_zero() {
                tokio::time::sleep(rtt).await;
            }
            self.validate_bootstrap_preconditions(host)
        })
    }

    fn cleanup_staging(&self) -> Result<(), SshError> {
        let mut guard = self.state.write().map_err(|_| SshError::Transport {
            message: "transport state poisoned".to_owned(),
        })?;
        guard.staging_dirty = false;
        guard.staging_cleanups = guard.staging_cleanups.saturating_add(1);
        Ok(())
    }

    fn drop_link(&self) {
        self.drop_transport();
    }

    fn dispatch<'a>(&'a self, req: MachineRequest) -> BoxFuture<'a, Result<MachineResponse, SshError>> {
        Box::pin(async move { self.execute_request(req).await })
    }

    fn remote_root(&self) -> PathBuf {
        self.remote_root.clone()
    }

    fn remote_home(&self) -> PathBuf {
        self.remote_home.clone()
    }

    fn protected_paths(&self) -> ProtectedPaths {
        self.protected.clone()
    }
}
