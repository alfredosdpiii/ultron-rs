//! Ordered Ultron Roam server lifecycle: reserve `<data>/server.sock` FIRST, bind TCP listener,
//! persist listen config, advertise `Running`, handle `stop` and `SIGINT`/`SIGTERM`, and release
//! `InstanceLease` LAST (never touching `<data>/supervisor.sock`).

use crate::agent_broker::{AgentBrokerManager, register_agent_network_routes};
use crate::apply::{ApplyEngine, mount_control_routes};
use crate::backup::{BackupService, register_backup_routes};
use crate::boot_local::{
    LocalLoopContext, build_config_publisher, spawn_local_accept_loop, unlink_socket_if_same_inode,
};
use crate::children::{ChildDelegationManager, register_children_routes};
use crate::config::{ConfigEnv, ConfigPublisher, DEFAULT_WATCH_INTERVAL};
use crate::doc_index::{PromptDocsService, register_prompt_docs_routes};
use crate::forward::{PortForwardManager, register_port_routes};
use crate::generation::{GenerationManager, SqliteFacetStore};
use crate::git::{GitReviewService, register_git_review_routes};
use crate::http::HttpRouter;
use crate::identity::IdentityStore;
use crate::js::{ThirdPartyNodeHost, mount_third_party_routes, trusted_plugin_dirs_from_env};
use crate::lease::{
    ElectionOutcome, InstanceLease, LeaseError, PeerAuthPolicy, SocketIdentity, SocketRole, ensure_private_0700,
};
use crate::local::{
    DEFAULT_HOST, ListenConfig, LocalAnswer, LocalError, StartFailure, StartFailureCode, StartProblem,
    clear_start_failure, epoch_now_ms, next_epoch, save_listen_config, save_start_failure,
};
use crate::machine::ssh::{SshMachineManager, register_ssh_routes};
use crate::mcp::{McpManager, register_mcp_routes};
use crate::mentions::{MentionService, register_mention_routes};
use crate::model_calls::{ModelCallService, register_model_call_routes};
use crate::oauth::OAuthReturnRegistry;
use crate::origin::{HostPolicy, SharedHostPolicy, SignInLinks};
use crate::providers::{ProviderRegistry, register_provider_routes};
use crate::radius::{RadiusService, RetrySchedule, register_radius_routes};
use crate::search_jobs::{SearchJobsService, register_search_context_routes};
use crate::session::{SessionWorkspaceDeps, SessionWorkspaceManager, register_session_routes};
use crate::sources::SourceManager;
use crate::terminal_attach::{TerminalManager, register_terminal_routes};
use crate::things_admin::{ThingsAdminStore, register_things_admin_routes};
use crate::transfers::{TransferService, register_transfer_routes};
use crate::turn::{ThingHarness, mount_harness_routes};
use crate::widget_route::{WidgetRouteService, register_widget_routes};
use crate::workers::{WorkerSupervisor, mount_worker_routes};
use roam_core::plugin::BaseBuildFingerprint;
use roam_core::source::DevicePluginPolicy;
use roam_data::link::WsConfig;
use roam_data::reactor::{ChordReactor, ReactorConfig};
use std::collections::BTreeMap;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_millis(300);

/// Resolved directory layout passed into `BootedServer::boot`.
///
/// Only `data_dir` and `state_dir` are created/enforced as `0o700`; user `config_dir` is never `chmod`-ed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerPaths {
    pub data_dir: PathBuf,
    pub state_dir: PathBuf,
    pub runtime_dir: Option<PathBuf>,
    pub max_sun_path_bytes: usize,
}

/// Requested TCP listener configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListenSpec {
    pub host: String,
    pub port: u16,
    pub public_hosts: Vec<String>,
}

impl Default for ListenSpec {
    fn default() -> Self {
        Self {
            host: DEFAULT_HOST.to_owned(),
            port: 0,
            public_hosts: Vec::new(),
        }
    }
}

/// Configuration for booting a single-owner `BootedServer`.
#[derive(Clone, Debug)]
pub struct ServerBootConfig {
    pub paths: ServerPaths,
    pub listen: ListenSpec,
    pub no_open: bool,
    pub epoch: Option<u64>,
    pub version: String,
    pub build: Option<String>,
    pub auth: PeerAuthPolicy,
    pub supervisor_pid: Option<u32>,
    pub config: Option<ConfigEnv>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BootError {
    AlreadyHeld,
    PreResetData(String),
    Lease(LeaseError),
    BindPort { host: String, port: u16, message: String },
    StateIo(String),
}

impl fmt::Display for BootError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyHeld => f.write_str("instance is already held by a live server"),
            Self::PreResetData(msg) => f.write_str(msg),
            Self::Lease(err) => write!(f, "{err}"),
            Self::BindPort { host, port, message } => {
                write!(f, "failed to bind TCP listener on {host}:{port}: {message}")
            }
            Self::StateIo(msg) => write!(f, "state i/o error: {msg}"),
        }
    }
}

impl std::error::Error for BootError {}

impl From<LeaseError> for BootError {
    fn from(value: LeaseError) -> Self {
        Self::Lease(value)
    }
}

impl From<LocalError> for BootError {
    fn from(value: LocalError) -> Self {
        Self::StateIo(value.to_string())
    }
}

/// Cloneable trigger to initiate graceful shutdown of a running `BootedServer`.
#[derive(Clone, Debug)]
pub struct ShutdownHandle {
    stop_tx: watch::Sender<bool>,
}

impl ShutdownHandle {
    pub fn trigger(&self) {
        let _ = self.stop_tx.send(true);
    }
}

/// Live single-owner server holding `<data>/server.sock` and a bound TCP listener.
pub struct BootedServer {
    pid: u32,
    epoch: u64,
    port: u16,
    host: String,
    public_hosts: Vec<String>,
    data_dir: PathBuf,
    state_dir: PathBuf,
    socket_path: PathBuf,
    socket_identity: SocketIdentity,
    version: String,
    build: Option<String>,
    started_at_ms: u64,
    status: Arc<RwLock<LocalAnswer>>,
    stop_requested_tx: watch::Sender<bool>,
    stop_requested_rx: watch::Receiver<bool>,
    config_publisher: ConfigPublisher,
    generations: Arc<GenerationManager>,
    third_party_host: Option<Arc<ThirdPartyNodeHost>>,
    apply_engine: Arc<ApplyEngine>,
    identity: Arc<IdentityStore>,
    oauth: Arc<OAuthReturnRegistry>,
    providers: Arc<ProviderRegistry>,
    backup: Arc<BackupService>,
    radius: Arc<RadiusService>,
    things_admin: Arc<ThingsAdminStore>,
    transfers: Arc<TransferService>,
    preferences: Arc<crate::preferences::PreferencesStore>,
    mentions: Arc<MentionService>,
    model_calls: Arc<ModelCallService>,
    prompt_docs: Arc<PromptDocsService>,
    sessions: Arc<SessionWorkspaceManager>,
    children: Arc<ChildDelegationManager>,
    agent_broker: Arc<AgentBrokerManager>,
    search_jobs: Arc<SearchJobsService>,
    widgets: Arc<WidgetRouteService>,
    ssh_machines: Arc<SshMachineManager>,
    mcp: Arc<McpManager>,
    port_forwards: Arc<PortForwardManager>,
    terminals: Arc<TerminalManager>,
    harness: Arc<ThingHarness>,
    workers: Arc<WorkerSupervisor>,
    router: Arc<HttpRouter>,
    tcp_shutdown_tx: watch::Sender<bool>,
    local_shutdown_tx: watch::Sender<bool>,
    tcp_task: Option<JoinHandle<()>>,
    config_watch_task: Option<JoinHandle<()>>,
    local_task: Option<JoinHandle<()>>,
    cleaned_up: bool,
}

impl BootedServer {
    /// Boots the server in strict lifecycle order:
    /// 1. Ensure `data_dir` and `state_dir` are private `0o700`.
    /// 2. Acquire `InstanceLease` on `<data>/server.sock` FIRST.
    /// 3. Advertise `Starting` on the local socket while binding TCP.
    /// 4. Bind TCP listener (`host:port`), persist `listen.json`, clear `start.json`.
    /// 5. Advertise `Running` with exact bound port, PID, and monotonic epoch.
    pub async fn boot(config: ServerBootConfig) -> Result<Self, BootError> {
        let store = SqliteFacetStore::open_in_memory().map_err(|err| BootError::StateIo(err.to_string()))?;
        let build_hash = config
            .build
            .clone()
            .unwrap_or_else(|| format!("build-{}", config.version));
        let build_fp = BaseBuildFingerprint::new(build_hash, config.version.clone(), BTreeMap::new());
        let generations = Arc::new(GenerationManager::new(Arc::new(store), build_fp));
        Self::boot_with_generations(config, generations).await
    }

    pub async fn boot_with_generations(
        config: ServerBootConfig,
        generations: Arc<GenerationManager>,
    ) -> Result<Self, BootError> {
        crate::import::refuse_pre_reset_data(&config.paths.data_dir)
            .map_err(|err| BootError::PreResetData(err.to_string()))?;
        ensure_private_0700(&config.paths.data_dir)?;
        ensure_private_0700(&config.paths.state_dir)?;

        let lease = match InstanceLease::acquire(
            SocketRole::Server,
            &config.paths.data_dir,
            config.paths.runtime_dir.as_deref(),
            config.paths.max_sun_path_bytes,
        )
        .await?
        {
            ElectionOutcome::Held => return Err(BootError::AlreadyHeld),
            ElectionOutcome::Acquired(lease) => lease,
        };

        let socket_path = lease.socket_path().to_path_buf();
        let socket_identity = lease.identity();
        let pid = std::process::id();
        let started_at_ms = epoch_now_ms();
        let epoch = match next_epoch(&config.paths.state_dir, config.epoch) {
            Ok(epoch) => epoch,
            Err(err) => {
                drop(lease);
                return Err(BootError::from(err));
            }
        };

        let status = Arc::new(RwLock::new(LocalAnswer::Starting {
            pid,
            epoch,
            started_at_ms,
            step: Some("binding listener".to_owned()),
        }));
        let (stop_requested_tx, stop_requested_rx) = watch::channel(false);
        let (tcp_shutdown_tx, tcp_shutdown_rx) = watch::channel(false);
        let (local_shutdown_tx, local_shutdown_rx) = watch::channel(false);

        let identity = Arc::new(
            IdentityStore::open_path(&config.paths.data_dir.join("identity.sqlite"))
                .map_err(|err| BootError::StateIo(err.to_string()))?,
        );
        let preferences = Arc::new(
            crate::preferences::PreferencesStore::open_path(&config.paths.data_dir.join("preferences.sqlite"))
                .map_err(|err| BootError::StateIo(err.to_string()))?,
        );
        let config_publisher = build_config_publisher(&config);
        let config_watch_task = config_publisher.spawn_watcher(DEFAULT_WATCH_INTERVAL, tcp_shutdown_rx.clone());

        let sources = SourceManager::new(&config.paths.data_dir, DevicePluginPolicy::default_with_base());
        let workers = WorkerSupervisor::with_defaults();
        let backup = Arc::new(BackupService::new(
            config.paths.data_dir.clone(),
            config.paths.state_dir.join("backups"),
            "roam-local-device",
        ));
        let radius = Arc::new(RadiusService::new(
            Some(Arc::clone(&identity)),
            RetrySchedule::default(),
        ));
        let apply_engine_slot: Arc<std::sync::OnceLock<Arc<ApplyEngine>>> = Arc::new(std::sync::OnceLock::new());
        let local_ctx = LocalLoopContext {
            auth: config.auth.clone(),
            status: Arc::clone(&status),
            config_publisher: config_publisher.clone(),
            generations: Arc::clone(&generations),
            identity: Arc::clone(&identity),
            backup: Arc::clone(&backup),
            radius: Arc::clone(&radius),
            sources,
            workers: Arc::clone(&workers),
            apply_engine: Arc::clone(&apply_engine_slot),
            stop_requested_tx: stop_requested_tx.clone(),
            pid,
            epoch,
        };
        let local_task = spawn_local_accept_loop(lease, local_ctx, local_shutdown_rx);

        let tcp_listener =
            match bind_tcp_or_record_failure(&config, &local_shutdown_tx, local_task, &socket_path, socket_identity)
                .await
            {
                Ok((listener, local_task)) => (listener, local_task),
                Err(err) => return Err(err),
            };
        let (tcp_listener, local_task) = tcp_listener;

        let bound_addr = match tcp_listener.local_addr() {
            Ok(addr) => addr,
            Err(err) => {
                drop(tcp_listener);
                abort_local_and_unlink(&local_shutdown_tx, local_task, &socket_path, socket_identity).await;
                return Err(BootError::BindPort {
                    host: config.listen.host,
                    port: config.listen.port,
                    message: err.to_string(),
                });
            }
        };
        let bound_port = bound_addr.port();

        let listen_cfg = ListenConfig {
            port: bound_port,
            host: config.listen.host.clone(),
            public_hosts: config.listen.public_hosts.clone(),
            epoch,
        };
        if let Err(err) = save_listen_config(&config.paths.state_dir, &listen_cfg) {
            drop(tcp_listener);
            abort_local_and_unlink(&local_shutdown_tx, local_task, &socket_path, socket_identity).await;
            return Err(BootError::from(err));
        }
        let _ = clear_start_failure(&config.paths.state_dir);

        let router = build_server_router(
            &config.listen.public_hosts,
            Arc::clone(&identity),
            Arc::clone(&preferences),
        );
        let oauth = OAuthReturnRegistry::open_with_file_vault(&config.paths.data_dir, router.host_policy().clone())
            .map_err(|err| BootError::StateIo(err.to_string()))?;
        router
            .attach_oauth(Arc::clone(&oauth))
            .map_err(|err| BootError::StateIo(format!("register oauth routes failed: {err}")))?;
        let transfers = Arc::new(TransferService::from_server_dirs(
            &config.paths.data_dir,
            &config.paths.state_dir,
        ));
        register_transfer_routes(&router, Arc::clone(&transfers));
        let mentions = Arc::new(MentionService::new(Arc::clone(&transfers)));
        register_mention_routes(&router, Arc::clone(&mentions));
        let prompt_docs = Arc::new(PromptDocsService::default());
        register_prompt_docs_routes(&router, Arc::clone(&identity), Arc::clone(&prompt_docs));
        let model_calls = Arc::new(
            ModelCallService::open(&config.paths.data_dir.join("server"))
                .map_err(|err| BootError::StateIo(format!("model calls init failed: {err}")))?,
        );
        register_model_call_routes(&router, Arc::clone(&identity), Arc::clone(&model_calls));
        let things_admin = Arc::new(ThingsAdminStore::new());
        register_things_admin_routes(&router, Arc::clone(&identity), Arc::clone(&things_admin))
            .map_err(|err| BootError::StateIo(format!("register things_admin routes failed: {err}")))?;
        register_radius_routes(&router, Arc::clone(&identity), Arc::clone(&radius))
            .map_err(|err| BootError::StateIo(format!("register radius routes failed: {err}")))?;
        register_backup_routes(&router, Arc::clone(&identity), Arc::clone(&backup))
            .map_err(|err| BootError::StateIo(format!("register backup routes failed: {err}")))?;
        let ssh_machines = Arc::new(SshMachineManager::new());
        register_ssh_routes(&router, Arc::clone(&identity), Arc::clone(&ssh_machines))
            .map_err(|err| BootError::StateIo(format!("register ssh routes failed: {err}")))?;
        let mcp = Arc::new(McpManager::new(Arc::clone(oauth.vault())));
        register_mcp_routes(&router, Arc::clone(&identity), Arc::clone(&mcp))
            .map_err(|err| BootError::StateIo(format!("register mcp routes failed: {err}")))?;
        let port_forwards = PortForwardManager::with_default_carriers(Arc::clone(&identity), Arc::clone(&ssh_machines));
        router.attach_port_forwards(Arc::clone(&port_forwards));
        register_port_routes(&router, Arc::clone(&identity), Arc::clone(&port_forwards))
            .map_err(|err| BootError::StateIo(format!("register port routes failed: {err}")))?;
        let terminals = Arc::new(TerminalManager::open(
            config.paths.state_dir.clone(),
            Some(Arc::clone(&ssh_machines)),
        ));
        register_terminal_routes(&router, Arc::clone(&identity), Arc::clone(&terminals))
            .map_err(|err| BootError::StateIo(format!("register terminal routes failed: {err}")))?;
        let trusted_dirs = trusted_plugin_dirs_from_env();
        let third_party_host = if trusted_dirs.is_empty() {
            None
        } else {
            let host = Arc::new(
                ThirdPartyNodeHost::discover()
                    .map_err(|err| BootError::StateIo(format!("third-party js host init failed: {err}")))?,
            );
            for dir in &trusted_dirs {
                host.load_plugin_dir(dir).await.map_err(|err| {
                    BootError::StateIo(format!("failed to load trusted plugin {}: {err}", dir.display()))
                })?;
            }
            mount_third_party_routes(&router, Arc::clone(&host)).await;
            Some(host)
        };
        let apply_engine = Arc::new(ApplyEngine::new(
            config.paths.data_dir.clone(),
            config.version.clone(),
            third_party_host.clone(),
            Some(ShutdownHandle {
                stop_tx: stop_requested_tx.clone(),
            }),
        ));
        if !trusted_dirs.is_empty() {
            apply_engine
                .register_plugin_dirs(&trusted_dirs)
                .map_err(|err| BootError::StateIo(format!("apply engine plugin scan failed: {err}")))?;
        }
        mount_control_routes(&router, Arc::clone(&apply_engine));
        mount_worker_routes(&router, Arc::clone(&workers), Arc::clone(&identity));
        let providers = ProviderRegistry::open(&config.paths.data_dir, Arc::clone(oauth.vault()))
            .map_err(|err| BootError::StateIo(format!("provider registry init failed: {err}")))?;
        register_provider_routes(&router, Arc::clone(&identity), Arc::clone(&providers));
        let harness = Arc::new(ThingHarness::with_providers(
            config.paths.data_dir.clone(),
            Arc::clone(&providers),
        ));
        router.attach_harness(Arc::clone(&harness));
        mount_harness_routes(&router, Arc::clone(&harness), Arc::clone(&identity));
        let session_storage = SessionWorkspaceManager::open_storage(&config.paths.data_dir)
            .map_err(|err| BootError::StateIo(format!("session workspace db init failed: {err}")))?;
        let sessions = Arc::new(SessionWorkspaceManager::new(SessionWorkspaceDeps {
            storage: session_storage,
            identity: Arc::clone(&identity),
            things_admin: Arc::clone(&things_admin),
            providers: Arc::clone(&providers),
            preferences: Arc::clone(&preferences),
            mentions: Arc::clone(&mentions),
            workers: Arc::clone(&workers),
            harness: Arc::clone(&harness),
            apply_engine: Some(Arc::clone(&apply_engine)),
        }));
        router.attach_sessions(Arc::clone(&sessions));
        register_session_routes(&router, Arc::clone(&sessions));
        let children = Arc::new(
            ChildDelegationManager::open(&config.paths.data_dir, Some(Arc::clone(&sessions)))
                .map_err(|e| BootError::StateIo(format!("children init: {e}")))?,
        );
        register_children_routes(&router, Arc::clone(&children), Arc::clone(&identity));
        let agent_broker = Arc::new(
            AgentBrokerManager::open(&config.paths.data_dir, Arc::clone(&workers))
                .map_err(|e| BootError::StateIo(format!("agent broker init: {e}")))?,
        );
        let _ = agent_broker.reconcile_redelivery().await;
        register_agent_network_routes(&router, Arc::clone(&agent_broker), Arc::clone(&identity));
        let search_jobs = Arc::new(
            SearchJobsService::open(Arc::clone(&sessions), &config.paths.data_dir.join("server"))
                .map_err(|err| BootError::StateIo(format!("search index init failed: {err}")))?,
        );
        register_search_context_routes(&router, Arc::clone(&search_jobs));
        let git_review = Arc::new(GitReviewService::from_server_dirs(&config.paths.data_dir));
        register_git_review_routes(&router, Arc::clone(&identity), git_review);
        let widgets = Arc::new(WidgetRouteService::new());
        register_widget_routes(&router, Arc::clone(&widgets));
        let _ = apply_engine_slot.set(Arc::clone(&apply_engine));
        let tcp_task = spawn_tcp_accept_loop(tcp_listener, bound_addr, Arc::clone(&router), tcp_shutdown_rx);

        let running_answer = LocalAnswer::Running {
            pid,
            epoch,
            port: bound_port,
            host: config.listen.host.clone(),
            public_hosts: config.listen.public_hosts.clone(),
            data_dir: config.paths.data_dir.clone(),
            version: config.version.clone(),
            build: config.build.clone(),
            started_at_ms,
            supervisor_pid: config.supervisor_pid,
            applying: None,
            failed_starts: Vec::new(),
            failing: Vec::new(),
        };
        if let Ok(mut guard) = status.write() {
            *guard = running_answer;
        }

        Ok(Self {
            pid,
            epoch,
            port: bound_port,
            host: config.listen.host,
            public_hosts: config.listen.public_hosts,
            data_dir: config.paths.data_dir,
            state_dir: config.paths.state_dir,
            socket_path,
            socket_identity,
            version: config.version,
            build: config.build,
            started_at_ms,
            status,
            stop_requested_tx,
            stop_requested_rx,
            config_publisher,
            generations,
            third_party_host,
            apply_engine,
            identity,
            oauth,
            providers,
            backup,
            radius,
            things_admin,
            transfers,
            preferences,
            mentions,
            model_calls,
            prompt_docs,
            sessions,
            children,
            agent_broker,
            search_jobs,
            widgets,
            ssh_machines,
            mcp,
            port_forwards,
            terminals,
            harness,
            workers,
            router,
            tcp_shutdown_tx,
            local_shutdown_tx,
            tcp_task: Some(tcp_task),
            config_watch_task: Some(config_watch_task),
            local_task: Some(local_task),
            cleaned_up: false,
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn public_hosts(&self) -> &[String] {
        &self.public_hosts
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn socket_identity(&self) -> SocketIdentity {
        self.socket_identity
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn build(&self) -> Option<&str> {
        self.build.as_deref()
    }

    pub fn started_at_ms(&self) -> u64 {
        self.started_at_ms
    }

    pub fn status_snapshot(&self) -> LocalAnswer {
        self.status.read().map_or(LocalAnswer::Stopped, |guard| guard.clone())
    }

    pub fn config_publisher(&self) -> &ConfigPublisher {
        &self.config_publisher
    }

    pub fn generations(&self) -> &Arc<GenerationManager> {
        &self.generations
    }

    pub fn router(&self) -> &Arc<HttpRouter> {
        &self.router
    }

    pub fn third_party_host(&self) -> Option<&Arc<ThirdPartyNodeHost>> {
        self.third_party_host.as_ref()
    }

    pub fn apply_engine(&self) -> &Arc<ApplyEngine> {
        &self.apply_engine
    }

    pub fn identity(&self) -> &Arc<IdentityStore> {
        &self.identity
    }

    pub fn oauth(&self) -> &Arc<OAuthReturnRegistry> {
        &self.oauth
    }

    pub fn providers(&self) -> &Arc<ProviderRegistry> {
        &self.providers
    }

    pub fn backup(&self) -> &Arc<BackupService> {
        &self.backup
    }

    pub fn radius(&self) -> &Arc<RadiusService> {
        &self.radius
    }

    pub fn vault(&self) -> &Arc<crate::vault::SecretVault> {
        self.oauth.vault()
    }

    pub fn things_admin(&self) -> &Arc<ThingsAdminStore> {
        &self.things_admin
    }

    pub fn transfers(&self) -> &Arc<TransferService> {
        &self.transfers
    }

    pub fn preferences(&self) -> &Arc<crate::preferences::PreferencesStore> {
        &self.preferences
    }

    pub fn mentions(&self) -> &Arc<MentionService> {
        &self.mentions
    }

    pub fn prompt_docs(&self) -> &Arc<PromptDocsService> {
        &self.prompt_docs
    }

    pub fn sessions(&self) -> &Arc<SessionWorkspaceManager> {
        &self.sessions
    }

    pub fn model_calls(&self) -> &Arc<ModelCallService> {
        &self.model_calls
    }

    pub fn search_jobs(&self) -> &Arc<SearchJobsService> {
        &self.search_jobs
    }

    pub fn widgets(&self) -> &Arc<WidgetRouteService> {
        &self.widgets
    }

    pub fn ssh_machines(&self) -> &Arc<SshMachineManager> {
        &self.ssh_machines
    }

    pub fn mcp(&self) -> &Arc<McpManager> {
        &self.mcp
    }

    pub fn port_forwards(&self) -> &Arc<PortForwardManager> {
        &self.port_forwards
    }

    pub fn terminals(&self) -> &Arc<TerminalManager> {
        &self.terminals
    }

    pub fn harness(&self) -> &Arc<ThingHarness> {
        &self.harness
    }

    pub fn workers(&self) -> &Arc<WorkerSupervisor> {
        &self.workers
    }

    pub fn children(&self) -> &Arc<ChildDelegationManager> {
        &self.children
    }

    pub fn agent_broker(&self) -> &Arc<AgentBrokerManager> {
        &self.agent_broker
    }

    pub fn host_policy(&self) -> &SharedHostPolicy {
        self.router.host_policy()
    }

    pub fn sign_in_links(&self) -> &Arc<SignInLinks> {
        self.router.host_policy().links()
    }

    pub fn chord_reactor(&self) -> &ChordReactor {
        self.router.chord_reactor()
    }

    pub fn shutdown_handle(&self) -> ShutdownHandle {
        ShutdownHandle {
            stop_tx: self.stop_requested_tx.clone(),
        }
    }

    /// Waits for a local `stop` command or `SIGINT`/`SIGTERM`, then executes ordered shutdown.
    pub async fn serve_until_signal(self) -> Result<(), BootError> {
        let mut rx = self.stop_requested_rx.clone();
        let wait_stop = async {
            while !*rx.borrow() {
                if rx.changed().await.is_err() {
                    break;
                }
            }
        };

        #[cfg(unix)]
        {
            let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .map_err(|err| BootError::StateIo(format!("register SIGTERM failed ({err})")))?;
            let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
                .map_err(|err| BootError::StateIo(format!("register SIGINT failed ({err})")))?;
            tokio::select! {
                () = wait_stop => {}
                _ = sigterm.recv() => {}
                _ = sigint.recv() => {}
            }
        }
        #[cfg(not(unix))]
        {
            tokio::select! {
                () = wait_stop => {}
                _ = tokio::signal::ctrl_c() => {}
            }
        }

        self.shutdown().await;
        Ok(())
    }

    /// Two-stage ordered shutdown:
    /// 1. Mark `Stopping`, stop TCP accept loop, and await `TcpListener` drop (port is now free).
    /// 2. Stop local accept loop, drain in-flight local responses, and release `InstanceLease` LAST.
    pub async fn shutdown(mut self) {
        self.mark_stopping();
        self.agent_broker.shutdown();
        self.children.shutdown_all().await;
        self.mcp.shutdown_all().await;
        let _ = self.oauth.shutdown();
        self.router.host_policy().clear_temp_hosts();
        self.router.host_policy().links().close_all();
        self.port_forwards.shutdown();
        self.router.chord_reactor().shutdown_all();
        let _ = self.workers.stop_all(Duration::from_secs(2)).await;
        let _ = self.tcp_shutdown_tx.send(true);
        if let Some(tcp_task) = self.tcp_task.take() {
            let _ = tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, tcp_task).await;
        }
        if let Some(watch_task) = self.config_watch_task.take() {
            let _ = tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, watch_task).await;
        }

        let _ = self.local_shutdown_tx.send(true);
        if let Some(local_task) = self.local_task.take() {
            let _ = tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, local_task).await;
        }
        if let Some(ref js_host) = self.third_party_host {
            js_host.dispose_all().await;
        }
        let _ = self.generations.dispose_active();

        unlink_socket_if_same_inode(&self.socket_path, self.socket_identity);
        self.cleaned_up = true;
    }

    fn mark_stopping(&self) {
        if let Ok(mut guard) = self.status.write() {
            *guard = LocalAnswer::Stopping {
                pid: self.pid,
                epoch: self.epoch,
            };
        }
    }
}

impl Drop for BootedServer {
    fn drop(&mut self) {
        let _ = self.tcp_shutdown_tx.send(true);
        let _ = self.local_shutdown_tx.send(true);
        if let Some(tcp_task) = self.tcp_task.take() {
            tcp_task.abort();
        }
        if let Some(watch_task) = self.config_watch_task.take() {
            watch_task.abort();
        }
        if let Some(local_task) = self.local_task.take() {
            local_task.abort();
        }
        if !self.cleaned_up {
            unlink_socket_if_same_inode(&self.socket_path, self.socket_identity);
            self.cleaned_up = true;
        }
    }
}

async fn bind_tcp_or_record_failure(
    config: &ServerBootConfig,
    local_shutdown_tx: &watch::Sender<bool>,
    local_task: JoinHandle<()>,
    socket_path: &Path,
    socket_identity: SocketIdentity,
) -> Result<(TcpListener, JoinHandle<()>), BootError> {
    let bind_addr = format!("{}:{}", config.listen.host, config.listen.port);
    match TcpListener::bind(&bind_addr).await {
        Ok(listener) => Ok((listener, local_task)),
        Err(err) => {
            let message = err.to_string();
            let _ = save_start_failure(
                &config.paths.state_dir,
                StartFailure {
                    code: StartFailureCode::Port,
                    problems: vec![StartProblem {
                        path: None,
                        at: None,
                        text: format!(
                            "cannot listen on {}:{}: {message}",
                            config.listen.host, config.listen.port
                        ),
                    }],
                },
            );
            abort_local_and_unlink(local_shutdown_tx, local_task, socket_path, socket_identity).await;
            Err(BootError::BindPort {
                host: config.listen.host.clone(),
                port: config.listen.port,
                message,
            })
        }
    }
}

async fn abort_local_and_unlink(
    local_shutdown_tx: &watch::Sender<bool>,
    local_task: JoinHandle<()>,
    socket_path: &Path,
    socket_identity: SocketIdentity,
) {
    let _ = local_shutdown_tx.send(true);
    let _ = tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, local_task).await;
    unlink_socket_if_same_inode(socket_path, socket_identity);
}

fn build_server_router(
    start_public_hosts: &[String],
    identity: Arc<IdentityStore>,
    preferences: Arc<crate::preferences::PreferencesStore>,
) -> Arc<HttpRouter> {
    let mut policy = HostPolicy::new();
    for raw in start_public_hosts {
        let _ = policy.add_temp_host(raw, None);
    }
    let links = Arc::new(SignInLinks::new());
    let shared_policy = SharedHostPolicy::new(policy, links);
    let reactor = ChordReactor::new(ReactorConfig::standard());
    let fixture_contract = roam_data::reactor::ContractDeclaration::remote(
        "pi.fixture.status",
        1,
        serde_json::json!({ "type": "object" }),
    )
    .with_state(
        "status",
        serde_json::json!({ "type": "object" }),
        serde_json::json!({ "ready": true, "generation": 1 }),
    );
    let fixture_fp = fixture_contract.fingerprint();
    reactor.register_contract(fixture_contract);
    let router = Arc::new(HttpRouter::new_with_stores(
        shared_policy,
        reactor,
        WsConfig::chord(),
        identity,
        preferences,
    ));
    router.allow_trusted_relay_peer(IpAddr::V4(Ipv4Addr::LOCALHOST));
    router.allow_trusted_relay_peer(IpAddr::V6(Ipv6Addr::LOCALHOST));
    let mut meta = router.web_base_meta();
    meta.fixture_fingerprint = Some(fixture_fp);
    router.set_web_base_meta(meta);
    if let Some(path) = resolve_web_dist_dir() {
        router.set_web_dist_dir(Some(path));
    }
    router
}

pub fn resolve_web_dist_dir() -> Option<PathBuf> {
    let env_dir = std::env::var_os("ROAM_WEB_DIST_DIR").map(PathBuf::from);
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    resolve_web_dist_dir_from(env_dir.as_deref(), exe_dir.as_deref())
}

pub fn resolve_web_dist_dir_from(env_dir: Option<&Path>, exe_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = env_dir
        && dir.is_dir()
    {
        return Some(dir.to_path_buf());
    }
    if let Some(exe_dir) = exe_dir {
        for rel in ["../share/ultron-roam/web-dist", "share/ultron-roam/web-dist"] {
            let candidate = exe_dir.join(rel);
            if candidate.is_dir() {
                return Some(candidate);
            }
        }
    }
    None
}

fn spawn_tcp_accept_loop(
    listener: TcpListener,
    bound_addr: std::net::SocketAddr,
    router: Arc<HttpRouter>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, peer_addr)) => {
                            let local_addr = stream.local_addr().unwrap_or(bound_addr);
                            let router = Arc::clone(&router);
                            tokio::spawn(router.handle_connection(stream, peer_addr, local_addr));
                        }
                        Err(_) => {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                    }
                }
            }
        }
        drop(listener);
    })
}
