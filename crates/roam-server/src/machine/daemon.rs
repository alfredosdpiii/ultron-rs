use super::fs_ops::{list_files, read_file, resolve_safe_path, search_files, stat_path, write_file};
use super::http_proxy::{HttpProxyParams, execute_http_proxy};
use super::process::{ExecParams, ProcessRegistry, run_exec};
use super::protocol::{LeaseGrant, MachineError, MachineLeaseId, MachineRequest, MachineResponse};
use super::pty::PtyManager;
use super::sandbox_adapter::SandboxAdapter;
use super::shell_env::ShellEnvFollower;
use super::watch::WatchManager;
use crate::lease::PeerAuthPolicy;
use crate::local::{MAX_FRAME_BYTES, encode_frame, read_bounded_line};
use roam_core::access::Audience;
use roam_core::machine::{MachineAccessError, MachineRule, ProtectedPaths};
use sandbox::settings::Mode;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;

#[derive(Clone)]
struct ActiveLease {
    grant: LeaseGrant,
    revoked_tx: watch::Sender<bool>,
}

/// Configuration for a local peer-credential verified [`MachineDaemon`].
#[derive(Clone, Debug)]
pub struct MachineDaemonConfig {
    pub socket_path: PathBuf,
    pub root_dir: PathBuf,
    pub home_dir: PathBuf,
    pub protected: ProtectedPaths,
    pub auth: PeerAuthPolicy,
    pub sandbox_mode: Mode,
    pub force_sandbox_unavailable: bool,
    pub shell_path: Option<PathBuf>,
    pub env_poll_interval: Duration,
}

impl MachineDaemonConfig {
    pub fn new(socket_path: PathBuf, root_dir: PathBuf, home_dir: PathBuf, protected: ProtectedPaths) -> Self {
        Self {
            socket_path,
            root_dir,
            home_dir,
            protected,
            auth: PeerAuthPolicy::current_user(),
            sandbox_mode: Mode::Auto,
            force_sandbox_unavailable: false,
            shell_path: None,
            env_poll_interval: Duration::from_millis(150),
        }
    }
}

struct DaemonState {
    root_dir: PathBuf,
    protected: ProtectedPaths,
    leases: RwLock<HashMap<MachineLeaseId, ActiveLease>>,
    processes: ProcessRegistry,
    watches: WatchManager,
    ptys: PtyManager,
    shell_env: ShellEnvFollower,
    sandbox: SandboxAdapter,
}

impl DaemonState {
    fn check_read(&self, lease_id: &MachineLeaseId) -> Result<(), MachineError> {
        let lease = self.lookup_live_lease(lease_id)?;
        let ticks: Vec<&str> = lease.grant.ticks.iter().map(String::as_str).collect();
        MachineRule::authorize_read(lease.grant.audience, Some(&ticks)).map_err(map_access_error)?;
        Ok(())
    }

    fn check_exec(&self, lease_id: &MachineLeaseId) -> Result<watch::Receiver<bool>, MachineError> {
        let lease = self.lookup_live_lease(lease_id)?;
        let ticks: Vec<&str> = lease.grant.ticks.iter().map(String::as_str).collect();
        MachineRule::authorize_exec(lease.grant.audience, Some(&ticks)).map_err(map_access_error)?;
        Ok(lease.revoked_tx.subscribe())
    }

    fn lookup_live_lease(&self, lease_id: &MachineLeaseId) -> Result<ActiveLease, MachineError> {
        let guard = self.leases.read().map_err(|_| MachineError::Io {
            message: "lease table poisoned".to_owned(),
        })?;
        let lease = guard.get(lease_id).ok_or_else(|| MachineError::InvalidLease {
            lease_id: lease_id.0.clone(),
        })?;
        if *lease.revoked_tx.borrow() {
            return Err(MachineError::InvalidLease {
                lease_id: lease_id.0.clone(),
            });
        }
        Ok(lease.clone())
    }

    fn merged_env(&self, extra: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        let mut env = self.shell_env.snapshot();
        for (k, v) in extra {
            env.insert(k.clone(), v.clone());
        }
        env
    }

    fn resolve_cwd(&self, cwd: Option<&str>) -> Result<PathBuf, MachineError> {
        resolve_safe_path(&self.root_dir, &self.protected, cwd.unwrap_or("."))
    }

    async fn dispatch(&self, req: MachineRequest) -> MachineResponse {
        match self.dispatch_inner(req).await {
            Ok(resp) => resp,
            Err(error) => MachineResponse::Error { error },
        }
    }

    async fn dispatch_inner(&self, req: MachineRequest) -> Result<MachineResponse, MachineError> {
        match req {
            MachineRequest::Stat { .. }
            | MachineRequest::ListFiles { .. }
            | MachineRequest::ReadFile { .. }
            | MachineRequest::WriteFile { .. }
            | MachineRequest::Search { .. } => self.dispatch_fs(req),
            MachineRequest::WatchRegister { .. }
            | MachineRequest::WatchPoll { .. }
            | MachineRequest::WatchClose { .. } => self.dispatch_watch(req),
            MachineRequest::PtyOpen { .. }
            | MachineRequest::PtyWrite { .. }
            | MachineRequest::PtyRead { .. }
            | MachineRequest::PtyClose { .. } => self.dispatch_pty(req).await,
            MachineRequest::Exec { .. } => self.dispatch_exec(req).await,
            MachineRequest::HttpProxy { .. } => self.dispatch_http_proxy(req).await,
            MachineRequest::ShellEnvSnapshot { lease_id } => {
                self.check_read(&lease_id)?;
                Ok(MachineResponse::ShellEnv {
                    vars: self.shell_env.snapshot(),
                })
            }
        }
    }

    fn dispatch_fs(&self, req: MachineRequest) -> Result<MachineResponse, MachineError> {
        match req {
            MachineRequest::Stat { lease_id, path } => {
                self.check_read(&lease_id)?;
                Ok(MachineResponse::Stat {
                    entry: stat_path(&self.root_dir, &self.protected, &path)?,
                })
            }
            MachineRequest::ListFiles {
                lease_id,
                path,
                max_entries,
            } => {
                self.check_read(&lease_id)?;
                Ok(MachineResponse::ListFiles {
                    entries: list_files(&self.root_dir, &self.protected, &path, max_entries)?,
                })
            }
            MachineRequest::ReadFile {
                lease_id,
                path,
                max_bytes,
            } => {
                self.check_read(&lease_id)?;
                let (content, truncated) = read_file(&self.root_dir, &self.protected, &path, max_bytes)?;
                Ok(MachineResponse::ReadFile { content, truncated })
            }
            MachineRequest::WriteFile {
                lease_id,
                path,
                content,
            } => {
                self.check_exec(&lease_id)?;
                let bytes_written = write_file(&self.root_dir, &self.protected, &path, &content)?;
                Ok(MachineResponse::WriteFile { bytes_written })
            }
            MachineRequest::Search {
                lease_id,
                path,
                query,
                is_regex,
                max_matches,
            } => {
                self.check_read(&lease_id)?;
                let matches = search_files(&self.root_dir, &self.protected, &path, &query, is_regex, max_matches)?;
                Ok(MachineResponse::Search { matches })
            }
            _ => Err(MachineError::InvalidRequest {
                message: "unexpected fs request".to_owned(),
            }),
        }
    }

    fn dispatch_watch(&self, req: MachineRequest) -> Result<MachineResponse, MachineError> {
        match req {
            MachineRequest::WatchRegister { lease_id, path } => {
                self.check_read(&lease_id)?;
                let safe = resolve_safe_path(&self.root_dir, &self.protected, &path)?;
                let watch_id = self.watches.register(&lease_id, safe, &self.protected)?;
                Ok(MachineResponse::WatchRegistered { watch_id })
            }
            MachineRequest::WatchPoll { lease_id, watch_id } => {
                self.check_read(&lease_id)?;
                let events = self.watches.poll(&lease_id, watch_id, &self.protected)?;
                Ok(MachineResponse::WatchEvents { events })
            }
            MachineRequest::WatchClose { lease_id, watch_id } => {
                self.check_read(&lease_id)?;
                let closed = self.watches.close(&lease_id, watch_id)?;
                Ok(MachineResponse::WatchClosed { closed })
            }
            _ => Err(MachineError::InvalidRequest {
                message: "unexpected watch request".to_owned(),
            }),
        }
    }

    async fn dispatch_pty(&self, req: MachineRequest) -> Result<MachineResponse, MachineError> {
        match req {
            MachineRequest::PtyOpen {
                lease_id,
                program,
                args,
                cwd,
                env,
            } => {
                self.check_exec(&lease_id)?;
                let work_dir = self.resolve_cwd(cwd.as_deref())?;
                let merged = self.merged_env(&env);
                let (pty_id, pid) = self.ptys.open(&lease_id, &program, &args, &work_dir, &merged)?;
                Ok(MachineResponse::PtyOpened { pty_id, pid })
            }
            MachineRequest::PtyWrite { lease_id, pty_id, data } => {
                self.check_exec(&lease_id)?;
                let bytes_written = self.ptys.write(&lease_id, pty_id, &data).await?;
                Ok(MachineResponse::PtyWritten { bytes_written })
            }
            MachineRequest::PtyRead { lease_id, pty_id } => {
                self.check_exec(&lease_id)?;
                let (output, alive) = self.ptys.read(&lease_id, pty_id)?;
                Ok(MachineResponse::PtyOutput { output, alive })
            }
            MachineRequest::PtyClose { lease_id, pty_id } => {
                self.check_exec(&lease_id)?;
                let closed = self.ptys.close(&lease_id, pty_id)?;
                Ok(MachineResponse::PtyClosed { closed })
            }
            _ => Err(MachineError::InvalidRequest {
                message: "unexpected pty request".to_owned(),
            }),
        }
    }

    async fn dispatch_exec(&self, req: MachineRequest) -> Result<MachineResponse, MachineError> {
        let MachineRequest::Exec {
            lease_id,
            program,
            args,
            cwd,
            env,
            timeout_ms,
        } = req
        else {
            return Err(MachineError::InvalidRequest {
                message: "unexpected exec request".to_owned(),
            });
        };
        let revoke_rx = self.check_exec(&lease_id)?;
        let work_dir = self.resolve_cwd(cwd.as_deref())?;
        let merged = self.merged_env(&env);
        let result = run_exec(
            &self.sandbox,
            &self.processes,
            revoke_rx,
            ExecParams {
                lease_id: &lease_id,
                program: &program,
                args: &args,
                cwd: &work_dir,
                env: &merged,
                timeout_ms,
            },
        )
        .await?;
        Ok(MachineResponse::Exec { result })
    }

    async fn dispatch_http_proxy(&self, req: MachineRequest) -> Result<MachineResponse, MachineError> {
        let MachineRequest::HttpProxy {
            lease_id,
            method,
            url,
            headers,
            body,
            max_response_bytes,
            timeout_ms,
        } = req
        else {
            return Err(MachineError::InvalidRequest {
                message: "unexpected http_proxy request".to_owned(),
            });
        };
        self.check_exec(&lease_id)?;
        let response = execute_http_proxy(HttpProxyParams {
            method: &method,
            url: &url,
            headers: &headers,
            body: body.as_deref(),
            max_response_bytes,
            timeout_ms,
        })
        .await?;
        Ok(MachineResponse::HttpProxy { response })
    }
}

fn map_access_error(err: MachineAccessError) -> MachineError {
    match err {
        MachineAccessError::AccessDenied {
            required,
            actual,
            denial,
        } => MachineError::AccessDenied {
            required,
            actual,
            message: denial.text,
        },
    }
}

fn prepare_socket_listener(socket_path: &Path) -> Result<UnixListener, MachineError> {
    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| MachineError::Io {
            message: format!("create socket parent dir failed: {err}"),
        })?;
    }
    if socket_path.exists() {
        std::fs::remove_file(socket_path).map_err(|err| MachineError::Io {
            message: format!("remove stale socket {} failed: {err}", socket_path.display()),
        })?;
    }
    let listener = UnixListener::bind(socket_path).map_err(|err| MachineError::Io {
        message: format!("bind machine socket {} failed: {err}", socket_path.display()),
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600)).map_err(|err| {
            MachineError::Io {
                message: format!("chmod 0600 socket failed: {err}"),
            }
        })?;
    }
    Ok(listener)
}

fn remove_socket_if_present(socket_path: &Path) {
    if socket_path.exists() {
        let _removed = std::fs::remove_file(socket_path).ok();
    }
}

/// Summary of resources torn down when a lease is revoked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RevokeReport {
    pub killed_processes: usize,
    pub killed_ptys: usize,
    pub closed_watches: usize,
}

/// Local peer-credential authenticated machine daemon whose lifetime is independent of sessions.
pub struct MachineDaemon {
    socket_path: PathBuf,
    state: Arc<DaemonState>,
    shutdown_tx: watch::Sender<bool>,
    accept_task: tokio::task::JoinHandle<()>,
    env_task: tokio::task::JoinHandle<()>,
}

impl MachineDaemon {
    pub async fn start(config: MachineDaemonConfig) -> Result<Self, MachineError> {
        let listener = prepare_socket_listener(&config.socket_path)?;
        let shell_env = ShellEnvFollower::new(config.home_dir.clone(), config.shell_path.clone())?;
        let env_task = shell_env.spawn_watcher(config.env_poll_interval);
        let sandbox = SandboxAdapter::new(config.sandbox_mode, config.home_dir)
            .with_force_unavailable(config.force_sandbox_unavailable);

        let state = Arc::new(DaemonState {
            root_dir: config.root_dir,
            protected: config.protected,
            leases: RwLock::new(HashMap::new()),
            processes: ProcessRegistry::new(),
            watches: WatchManager::new(),
            ptys: PtyManager::new(),
            shell_env,
            sandbox,
        });

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let accept_task = spawn_accept_loop(listener, config.auth, Arc::clone(&state), shutdown_rx);
        Ok(Self {
            socket_path: config.socket_path,
            state,
            shutdown_tx,
            accept_task,
            env_task,
        })
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn grant_lease(&self, lease_id: impl Into<String>, audience: Audience, ticks: &[&str]) -> MachineLeaseId {
        let id = MachineLeaseId(lease_id.into());
        let (revoked_tx, _) = watch::channel(false);
        let lease = ActiveLease {
            grant: LeaseGrant {
                lease_id: id.clone(),
                audience,
                ticks: ticks.iter().map(|t| (*t).to_owned()).collect(),
            },
            revoked_tx,
        };
        if let Ok(mut guard) = self.state.leases.write() {
            guard.insert(id.clone(), lease);
        }
        id
    }

    /// Immediately revokes `lease_id`, cancelling in-flight execs, killing process groups and
    /// retained PTYs, and tearing down owned watches.
    pub fn revoke_lease(&self, lease_id: &MachineLeaseId) -> RevokeReport {
        if let Ok(mut guard) = self.state.leases.write()
            && let Some(lease) = guard.remove(lease_id)
        {
            // Receivers may already be dropped if no exec is currently running.
            let _notified = lease.revoked_tx.send(true).ok();
        }
        let killed_processes = self.state.processes.kill_lease_processes(lease_id);
        let killed_ptys = self.state.ptys.revoke_lease(lease_id);
        let closed_watches = self.state.watches.revoke_lease(lease_id);
        RevokeReport {
            killed_processes,
            killed_ptys,
            closed_watches,
        }
    }

    pub fn active_process_count(&self, lease_id: &MachineLeaseId) -> usize {
        self.state.processes.active_count(lease_id)
    }

    pub fn active_watch_count(&self, lease_id: &MachineLeaseId) -> usize {
        self.state.watches.active_count(lease_id)
    }

    pub fn active_pty_count(&self, lease_id: &MachineLeaseId) -> usize {
        self.state.ptys.active_count(lease_id)
    }

    pub fn refresh_shell_env(&self) -> Result<bool, MachineError> {
        self.state.shell_env.refresh_if_changed()
    }

    pub async fn shutdown(self) {
        let _notified = self.shutdown_tx.send(true).ok();
        let lease_ids: Vec<MachineLeaseId> = self
            .state
            .leases
            .read()
            .map_or_else(|_| Vec::new(), |g| g.keys().cloned().collect());
        for id in &lease_ids {
            let _report = self.revoke_lease(id);
        }
        self.accept_task.abort();
        self.env_task.abort();
        remove_socket_if_present(&self.socket_path);
    }
}

fn spawn_accept_loop(
    listener: UnixListener,
    auth: PeerAuthPolicy,
    state: Arc<DaemonState>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else {
                        continue;
                    };
                    if auth.verify_stream(&stream).is_err() {
                        continue;
                    }
                    let st = Arc::clone(&state);
                    tokio::spawn(async move {
                        handle_client_connection(stream, st).await;
                    });
                }
            }
        }
    })
}

async fn handle_client_connection(stream: UnixStream, state: Arc<DaemonState>) {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    loop {
        let line = match read_bounded_line(&mut reader, MAX_FRAME_BYTES).await {
            Ok(Some(line)) => line,
            Ok(None) | Err(_) => break,
        };
        let req: MachineRequest = match serde_json::from_slice(&line) {
            Ok(r) => r,
            Err(err) => {
                let resp = MachineResponse::Error {
                    error: MachineError::Protocol {
                        message: format!("invalid request json: {err}"),
                    },
                };
                if write_response(&mut write_half, &resp).await.is_err() {
                    break;
                }
                continue;
            }
        };
        let resp = state.dispatch(req).await;
        if write_response(&mut write_half, &resp).await.is_err() {
            break;
        }
    }
}

async fn write_response(
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    resp: &MachineResponse,
) -> Result<(), MachineError> {
    let frame = encode_frame(resp).map_err(|err| MachineError::Protocol {
        message: format!("encode response failed: {err}"),
    })?;
    writer.write_all(&frame).await.map_err(|err| MachineError::Io {
        message: format!("write response failed: {err}"),
    })?;
    writer.flush().await.map_err(|err| MachineError::Io {
        message: format!("flush response failed: {err}"),
    })?;
    Ok(())
}

/// Persistent client connection to a local [`MachineDaemon`] over a peer-cred verified Unix socket.
pub struct MachineClient {
    reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    writer: tokio::net::unix::OwnedWriteHalf,
}

impl MachineClient {
    pub async fn connect(socket_path: &Path) -> Result<Self, MachineError> {
        Self::connect_with_auth(socket_path, &PeerAuthPolicy::current_user()).await
    }

    pub async fn connect_with_auth(socket_path: &Path, auth: &PeerAuthPolicy) -> Result<Self, MachineError> {
        let stream = UnixStream::connect(socket_path).await.map_err(|err| MachineError::Io {
            message: format!("connect {} failed: {err}", socket_path.display()),
        })?;
        auth.verify_stream(&stream).map_err(|err| MachineError::Protocol {
            message: format!("peer auth failed: {err}"),
        })?;
        let (read_half, write_half) = stream.into_split();
        Ok(Self {
            reader: BufReader::new(read_half),
            writer: write_half,
        })
    }

    pub async fn call(&mut self, req: &MachineRequest) -> Result<MachineResponse, MachineError> {
        let frame = encode_frame(req).map_err(|err| MachineError::Protocol {
            message: format!("encode request failed: {err}"),
        })?;
        self.writer.write_all(&frame).await.map_err(|err| MachineError::Io {
            message: format!("send request failed: {err}"),
        })?;
        self.writer.flush().await.map_err(|err| MachineError::Io {
            message: format!("flush request failed: {err}"),
        })?;
        let line = read_bounded_line(&mut self.reader, MAX_FRAME_BYTES)
            .await
            .map_err(|err| MachineError::Protocol {
                message: format!("read response failed: {err}"),
            })?
            .ok_or_else(|| MachineError::Protocol {
                message: "machine daemon closed connection".to_owned(),
            })?;
        serde_json::from_slice(&line).map_err(|err| MachineError::Protocol {
            message: format!("decode response failed: {err}"),
        })
    }
}
