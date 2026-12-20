//! Server generations (experimental/server.ts): `startServer` (profile, coordinator, endpoint, worker manager,
//! lifetime), `startForegroundServer` (the `ultron` process's own generation), `activateServer` (start-on-demand of a
//! detached server process) and `runServerProcess`, plus the server error log (server-log.ts).

use crate::coord_client::{self, CoordinatorConnection, RegistrationRejected};
use crate::instance::{self, Sockets};
use crate::paths;
use crate::process::{self, Role};
use crate::routed::Hub;
use crate::sockets;
use crate::workers::{Manager, WorkerModel};
use protocol::Route;
use ultron_json::JsonValue as Value;
use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub const DREAM_ENV: &str = "ULTRON_DREAM";

const AUTO_SERVER_STARTUP_GRACE: Duration = Duration::from_millis(10_000);
const AUTO_SERVER_IDLE_GRACE: Duration = Duration::from_millis(1_000);
const ACTIVATION_TIMEOUT: Duration = Duration::from_millis(10_000);
const ACTIVATION_RETRY: Duration = Duration::from_millis(10);
const MAX_SERVER_LOG_BYTES: u64 = 1024 * 1024;
/// Set on a spawned server process to hold it open without demand (`ultron durable`).
pub const KEEP_ALIVE_ENV: &str = "__ULTRON_SERVER_KEEP_ALIVE";
/// A test knob: the idle grace of an automatically activated server in ms (default 1000). Never set in the product.
pub const IDLE_GRACE_ENV: &str = "__ULTRON_SERVER_IDLE_GRACE_MS";
/// Carries a spawned server's `ServerOptions::root` from the activating client.
const ROOT_ENV: &str = "__ULTRON_SERVER_ROOT";

/// Whether `directory` is the durable instance's (`~/.ultron/server` of this process's HOME).
pub fn is_durable_directory(directory: &Path) -> bool {
    std::env::var_os("HOME").is_some_and(|home| {
        config::paths::normalize(directory)
            == config::paths::normalize(&instance::ultron_home(Path::new(&home)).join("server"))
    })
}

/// The durable instance's nightly dream schedule, reconciled to the user's settings before the timer reads the
/// journals (crate::dream). A failure is logged and leaves the schedule as it was.
fn keep_dreaming(options: &ServerOptions, log: &dyn Fn(&str)) {
    if std::env::var(DREAM_ENV).is_ok_and(|v| matches!(v.as_str(), "off" | "0" | "false")) {
        return;
    }
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    let agent_dir = config::paths::agent_dir(|key| std::env::var(key).ok(), &home);
    let settings = config::settings::SettingsManager::create(&home, &agent_dir, false);
    let settings = Value::Object(settings.global_settings().clone());
    let result = crate::dream::ensure(
        &options.directory,
        &options.session_dir,
        &home,
        &settings,
        kernel_apis::prompt_schedule::clock_for(&|key| std::env::var(key).ok()),
        &jsrt::localtime::Zone::from_env(std::env::var("TZ").ok().as_deref()),
    );
    if let Err(error) = result {
        log(&format!("dream schedule: {error}"));
    }
}

/// A server process of the durable instance moves to the home directory.
fn durable_home(directory: &Path) {
    if is_durable_directory(directory)
        && let Some(home) = std::env::var_os("HOME")
    {
        let _ = std::env::set_current_dir(home);
    }
}

/// The idle grace a server process uses: [`IDLE_GRACE_ENV`] when it holds a number of ms, else the default.
pub fn idle_grace(var: &dyn Fn(&str) -> Option<String>) -> Duration {
    var(IDLE_GRACE_ENV)
        .and_then(|ms| ms.trim().parse::<u64>().ok())
        .map_or(AUTO_SERVER_IDLE_GRACE, Duration::from_millis)
}

/// `serverErrorLogPath`.
pub fn error_log_path(directory: &Path, server_id: &str) -> PathBuf {
    directory.join(format!("server-{server_id}.log"))
}

/// `recordServerError`: append to the server log, rotating it past 1 MiB. Never fails.
pub fn record_error(path: &Path, label: &str, message: &str) {
    if std::env::var(config::env::DEBUG_INTERNAL_ENV).as_deref() == Ok("1") {
        eprintln!("{label} {message}");
    }
    if std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_SERVER_LOG_BYTES) {
        let _ = std::fs::rename(path, format!("{}.1", path.display()));
    }
    use std::os::unix::fs::OpenOptionsExt;
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
    {
        let time = jsrt::date::iso_string(jsrt::date::now_ms());
        let _ = writeln!(file, "{time} {label} {message}");
    }
}

#[derive(Default)]
struct LifetimeState {
    connections: usize,
    workers: usize,
    /// The schedule timer holds a pending schedule (crate::prompt_schedules).
    schedules: bool,
    startup_held: bool,
    stopped: bool,
    timer: u64,
    /// The idle retirement whose grace runs, by its token; only that timer's thread clears it.
    armed: Option<u64>,
}

/// `ServerLifetime`: retires an automatically activated server once it has had no connection, no worker and no
/// pending scheduled prompt for the idle grace (after the startup grace, or the first connection).
pub struct Lifetime {
    keep_alive: bool,
    startup_grace: Duration,
    idle_grace: Duration,
    state: Mutex<LifetimeState>,
    retire: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    me: std::sync::OnceLock<std::sync::Weak<Lifetime>>,
}

impl Lifetime {
    pub fn new(keep_alive: bool) -> Arc<Lifetime> {
        Self::with_graces(keep_alive, AUTO_SERVER_STARTUP_GRACE, AUTO_SERVER_IDLE_GRACE)
    }

    pub fn with_graces(keep_alive: bool, startup_grace: Duration, idle_grace: Duration) -> Arc<Lifetime> {
        let lifetime = Arc::new(Lifetime {
            keep_alive,
            startup_grace,
            idle_grace,
            state: Mutex::new(LifetimeState {
                startup_held: !keep_alive,
                ..Default::default()
            }),
            retire: Mutex::new(None),
            me: std::sync::OnceLock::new(),
        });
        let _ = lifetime.me.set(Arc::downgrade(&lifetime));
        lifetime
    }

    fn me(&self) -> std::sync::Weak<Lifetime> {
        self.me.get().cloned().unwrap_or_default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, LifetimeState> {
        jsrt::sync::lock(&self.state)
    }

    pub fn start(&self, retire: Box<dyn Fn() + Send + Sync>) {
        *self.retire.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(retire);
        if self.lock().startup_held {
            let me = self.me();
            std::thread::spawn(move || {
                let Some(grace) = me.upgrade().map(|m| m.startup_grace) else {
                    return;
                };
                std::thread::sleep(grace);
                if let Some(me) = me.upgrade() {
                    me.lock().startup_held = false;
                    me.reconcile();
                }
            });
        }
        self.reconcile();
    }

    pub fn set_connections(&self, count: usize) {
        {
            let mut state = self.lock();
            state.connections = count;
            if count > 0 {
                state.startup_held = false;
            }
        }
        self.reconcile();
    }

    pub fn set_workers(&self, count: usize) {
        self.lock().workers = count;
        self.reconcile();
    }

    /// Whether the server's schedule timer holds a pending schedule: while it does the server never retires on idle.
    pub fn set_schedules(&self, pending: bool) {
        self.lock().schedules = pending;
        self.reconcile();
    }

    /// Whether an idle retirement is armed (its grace running).
    pub fn retiring(&self) -> bool {
        self.lock().armed.is_some()
    }

    pub fn stop(&self) {
        let mut state = self.lock();
        state.stopped = true;
        state.timer += 1;
    }

    fn idle(state: &LifetimeState) -> bool {
        !state.stopped && !state.startup_held && state.connections == 0 && state.workers == 0 && !state.schedules
    }

    fn reconcile(&self) {
        let mut state = self.lock();
        if self.keep_alive || !Self::idle(&state) {
            state.timer += 1;
            state.armed = None;
            return;
        }
        if state.armed.is_some()
            || self
                .retire
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_none()
        {
            return;
        }
        let token = state.timer;
        state.armed = Some(token);
        let (me, grace) = (self.me(), self.idle_grace);
        std::thread::spawn(move || {
            std::thread::sleep(grace);
            let Some(me) = me.upgrade() else { return };
            let fire = {
                let mut state = me.lock();
                if state.armed != Some(token) {
                    return;
                }
                state.armed = None;
                state.timer == token && Self::idle(&state)
            };
            if fire && let Some(retire) = &*me.retire.lock().unwrap_or_else(std::sync::PoisonError::into_inner) {
                retire();
            }
        });
    }
}

#[derive(Debug, Clone)]
pub struct ServerOptions {
    /// The instance directory: profile, locks, generation records and the server log.
    pub directory: PathBuf,
    pub session_dir: PathBuf,
    pub server_id: Option<String>,
    pub model: WorkerModel,
    /// Hold the server open without client or session demand (foreground servers).
    pub keep_alive: bool,
    /// The project root, recorded for `ultron instances`.
    pub root: Option<PathBuf>,
    /// The Radius relay host each generation runs (`startServerGeneration`'s `RadiusRelayHost`); `None` runs none.
    pub relay: Option<server::radius_relay::RelayConfig>,
}

/// The logical server ID a command asks for (server.ts `ENV_SERVER_ID`), else the directory's default one.
pub const SERVER_ID_ENV: &str = "ULTRON_SERVER_ID";

impl ServerOptions {
    /// The server of `instance` (prepared: created, its project root recorded) on `session_dir`, whose workers start
    /// on `model`: held open, the server ID `ULTRON_SERVER_ID` asks for, no Radius relay.
    pub fn for_instance(
        instance: &instance::Instance,
        session_dir: PathBuf,
        var: &dyn Fn(&str) -> Option<String>,
        model: WorkerModel,
    ) -> io::Result<ServerOptions> {
        instance.prepare()?;
        Ok(ServerOptions {
            directory: instance.dir.clone(),
            session_dir,
            server_id: var(SERVER_ID_ENV),
            model,
            keep_alive: true,
            root: instance.root().map(Path::to_path_buf),
            relay: None,
        })
    }
}

struct Closed {
    done: Mutex<bool>,
    changed: Condvar,
}

pub struct RunningServer {
    pub server_id: String,
    /// The coordinator's public socket: it reaches the newest generation of this server ID.
    pub socket_path: PathBuf,
    /// This generation's own endpoint.
    pub endpoint_path: PathBuf,
    hub: Arc<Hub>,
    manager: Arc<Manager>,
    coordinator: Arc<CoordinatorConnection>,
    lifetime: Arc<Lifetime>,
    record: PathBuf,
    closed: Arc<Closed>,
    closing: Mutex<bool>,
    relay: Mutex<Option<server::radius_relay::RadiusRelayHost>>,
    /// The timer of the sessions' scheduled prompts (crate::prompt_schedules).
    pub schedules: Arc<crate::prompt_schedules::Scheduler>,
}

impl RunningServer {
    pub fn worker_pids(&self) -> HashMap<String, u32> {
        self.manager.worker_pids()
    }

    /// Close this generation: busy workers are released (they keep running detached), idle ones exit.
    pub fn close(&self) {
        if std::mem::replace(
            &mut *self.closing.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
            true,
        ) {
            return self.wait_closed();
        }
        self.lifetime.stop();
        self.schedules.stop();
        let relay = self
            .relay
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(relay) = relay {
            relay.close();
        }
        let lost = self.coordinator.was_lost();
        if !lost {
            self.manager.prepare_shutdown();
        }
        self.hub.close();
        if lost {
            self.manager.detach();
        } else {
            self.manager.shutdown();
        }
        self.coordinator.close();
        let _ = sockets::cleanup_socket(&self.endpoint_path);
        let _ = std::fs::remove_file(&self.record);
        *self
            .closed
            .done
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        self.closed.changed.notify_all();
    }

    pub fn wait_closed(&self) {
        let mut done = self
            .closed
            .done
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while !*done {
            done = self
                .closed
                .changed
                .wait(done)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

/// `startServer`: a generation of the directory's logical server, beside any others behind its coordinator.
pub fn start_server(options: &ServerOptions) -> io::Result<Arc<RunningServer>> {
    paths::ensure_private_directory(&options.directory)?;
    let profile = paths::acquire_profile(&options.directory, options.server_id.as_deref())?;
    match start_generation(options, &profile.server_id) {
        Err(Ok(RegistrationRejected(_))) => start_generation(options, &paths::fallback_server_id(&profile.server_id))
            .map_err(|e| match e {
                Ok(RegistrationRejected(path)) => {
                    io::Error::other(format!("Coordinator at {path} rejected the server registration"))
                }
                Err(e) => e,
            }),
        Err(Err(e)) => Err(e),
        Ok(server) => Ok(server),
    }
}

/// How often a generation registers again when the coordinator it leased exited before accepting it.
const COORDINATOR_REGISTRATION_ATTEMPTS: u32 = 5;

/// A hard-killed server leaves its endpoint socket behind: remove this ID's endpoints that refuse connections.
fn remove_dead_endpoints(directory: &Path, server_id: &str) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if protocol::sockets::is_generation_of(&name, server_id) && !sockets::is_live(&entry.path()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn build_schedule_manager(
    options: &ServerOptions,
    server_id: &str,
    hub: &Arc<Hub>,
    manager: &Arc<Manager>,
    lifetime: &Arc<Lifetime>,
) -> Arc<crate::prompt_schedules::Scheduler> {
    let schedule_log = error_log_path(&options.directory, server_id);
    let schedule_clock = kernel_apis::prompt_schedule::clock_for(&|key| std::env::var(key).ok());
    let home = std::env::var_os("HOME").map_or_else(PathBuf::new, PathBuf::from);
    let schedules = crate::prompt_schedules::Scheduler::new(
        schedule_clock.clone(),
        Arc::new(crate::dream::QuietDreams {
            inner: Arc::new(crate::prompt_schedules::HubDeliver(Arc::downgrade(hub))),
            instance_dir: options.directory.clone(),
            session_dir: options.session_dir.clone(),
            agent_dir: config::paths::agent_dir(|key| std::env::var(key).ok(), &home),
            home,
            clock: schedule_clock,
            zone: jsrt::localtime::Zone::from_env(std::env::var("TZ").ok().as_deref()),
        }),
        Some(Box::new(move |message| {
            record_error(&schedule_log, "[ultron server warning]", message);
        })),
    );
    let reports = schedules.clone();
    manager.on_schedules(Box::new(move |meta, active| reports.update(meta, active)));
    schedules.record_errors(options.directory.join(crate::prompt_schedules::ERRORS_FILE));
    let held = lifetime.clone();
    schedules.on_hold(Box::new(move |pending| held.set_schedules(pending)));
    schedules
}

/// Register with the coordinator at `joined`, holding `lease`. When that coordinator goes away first, or `joined` is
/// an older binary's that will not take this generation, register at `own` instead, starting its coordinator: an
/// older binary's sockets are only ever connected to. Returns the connection and where its coordinator listens.
fn connect_coordinator(
    own: &Sockets,
    mut joined: Sockets,
    server_id: &str,
    endpoint_path: &Path,
    hub: &Arc<Hub>,
    manager: &Arc<Manager>,
    mut lease: coord_client::StartupLease,
) -> Result<(Arc<CoordinatorConnection>, Sockets), io::Result<RegistrationRejected>> {
    let mut attempts = 0;
    loop {
        let events = manager.clone();
        let control_path = joined.control(server_id);
        let result = CoordinatorConnection::connect(
            &control_path,
            endpoint_path,
            Box::new(move |event| events.handle_event(event)),
        );
        let exited = match &result {
            Err(Err(error)) => matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused),
            Err(Ok(_)) => !sockets::is_live(&control_path),
            Ok(_) => false,
        };
        let legacy = &joined != own;
        attempts += 1;
        if result.is_err() && (legacy || (exited && attempts < COORDINATOR_REGISTRATION_ATTEMPTS)) {
            joined = own.clone();
            match coord_client::ensure_coordinator(&own.endpoint(server_id), &own.control(server_id)) {
                Ok(next) => {
                    lease = next;
                    continue;
                }
                Err(error) => {
                    hub.close();
                    let _ = sockets::cleanup_socket(endpoint_path);
                    return Err(Err(error));
                }
            }
        }
        drop(lease);
        return result.map(|connection| (connection, joined)).inspect_err(|_| {
            hub.close();
            let _ = sockets::cleanup_socket(endpoint_path);
        });
    }
}

fn spawn_server_watchers(
    running: &Arc<RunningServer>,
    coordinator: Arc<CoordinatorConnection>,
    lifetime: Arc<Lifetime>,
) {
    let lost = Arc::downgrade(running);
    std::thread::spawn(move || {
        coordinator.wait_lost();
        if let Some(running) = lost.upgrade() {
            running.close();
        }
    });
    let retiring = Arc::downgrade(running);
    lifetime.start(Box::new(move || {
        if let Some(running) = retiring.upgrade() {
            std::thread::spawn(move || running.close());
        }
    }));
}

fn start_generation(
    options: &ServerOptions,
    server_id: &str,
) -> Result<Arc<RunningServer>, io::Result<RegistrationRejected>> {
    let own = instance::ensure_sockets(&options.directory).map_err(Err)?;
    let nonce = &jsrt::random::uuid_v4().replace('-', "")[..protocol::sockets::NONCE_LEN];
    let endpoint_path = own.generation(server_id, nonce);
    remove_dead_endpoints(&own.dir, server_id);
    crate::process::trace_startup("server.coordinator");
    let legacy = instance::legacy_sockets(&options.directory)
        .into_iter()
        .find_map(|legacy| Some((coord_client::join_coordinator(&legacy.control(server_id))?, legacy)));
    let (lease, joined) = match legacy {
        Some(found) => found,
        None => (
            coord_client::ensure_coordinator(&own.endpoint(server_id), &own.control(server_id)).map_err(Err)?,
            own.clone(),
        ),
    };
    crate::process::trace_startup("server.coordinator-ready");
    let lifetime = Lifetime::with_graces(
        options.keep_alive,
        AUTO_SERVER_STARTUP_GRACE,
        idle_grace(&|key| std::env::var(key).ok()),
    );
    let workers_lifetime = lifetime.clone();
    let manager = Manager::new(
        options.session_dir.clone(),
        options.model.clone(),
        Box::new(move |count| workers_lifetime.set_workers(count)),
    );
    let connections_lifetime = lifetime.clone();
    let hub = Hub::new(
        server_id.to_string(),
        options.session_dir.clone(),
        manager.clone(),
        error_log_path(&options.directory, server_id),
        Box::new(move |count| connections_lifetime.set_connections(count)),
    );
    if is_durable_directory(&options.directory) {
        manager.set_settings_defaults(json!({config::keys::PERSONA_KEY: config::keys::PERSONA_ULTRON}));
        manager.set_durable();
    }
    let log_path = error_log_path(&options.directory, server_id);
    manager.set_logger(Box::new(move |label, message| record_error(&log_path, label, message)));
    let schedules = build_schedule_manager(options, server_id, &hub, &manager, &lifetime);
    let listener = sockets::listen(&endpoint_path).map_err(Err)?;
    hub.serve(listener);
    let (coordinator, joined) = connect_coordinator(&own, joined, server_id, &endpoint_path, &hub, &manager, lease)?;
    let socket_path = joined.endpoint(server_id);
    manager.set_coordinator(coordinator.clone());
    crate::process::trace_startup("server.connected");
    manager.discover();
    hub.refresh();
    if is_durable_directory(&options.directory) {
        keep_dreaming(options, &|message| {
            record_error(
                &error_log_path(&options.directory, server_id),
                "[ultron server warning]",
                message,
            );
        });
    }
    schedules.start(options.session_dir.clone());
    let record = options
        .directory
        .join(format!("generation-{}.json", coordinator.server_connection_id));
    let record_value = json!({
        "pid": std::process::id(), "serverId": server_id, "endpoint": endpoint_path.display().to_string(),
        "socket": socket_path.display().to_string(),
        "root": options.root.as_ref().map(|r| r.display().to_string()),
        "sessionDir": options.session_dir.display().to_string(),
    });
    let _ = std::fs::write(&record, format!("{record_value}\n"));
    let relay = options
        .relay
        .as_ref()
        .map(|relay| relay.start(server_id, endpoint_path.clone()));
    let running = Arc::new(RunningServer {
        server_id: server_id.to_string(),
        socket_path,
        endpoint_path,
        hub,
        manager,
        coordinator: coordinator.clone(),
        lifetime: lifetime.clone(),
        record,
        closed: Arc::new(Closed {
            done: Mutex::new(false),
            changed: Condvar::new(),
        }),
        closing: Mutex::new(false),
        relay: Mutex::new(relay),
        schedules,
    });
    spawn_server_watchers(&running, coordinator, lifetime);
    Ok(running)
}

/// `startForegroundServer`: this process's own generation, held open, serialized against cold activation.
pub fn start_foreground_server(options: &ServerOptions) -> io::Result<Arc<RunningServer>> {
    paths::ensure_private_directory(&options.directory)?;
    let server_id = paths::acquire_profile(&options.directory, options.server_id.as_deref())?.server_id;
    let _activation = paths::acquire_activation(&options.directory, &server_id)?;
    start_server(&ServerOptions {
        server_id: Some(server_id),
        keep_alive: true,
        ..options.clone()
    })
}

fn reachable(route: &Route) -> bool {
    let Ok(Some(stream)) = sockets::try_connect(&route.path) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1_000)));
    let mut stream = stream;
    protocol::handshake::hello(&mut stream, &route.server_id).is_ok()
}

fn activation_command(
    options: &ServerOptions,
    server_id: String,
    keep_alive: bool,
) -> (Vec<String>, Vec<(String, String)>) {
    let mut args = vec![
        options.directory.display().to_string(),
        server_id,
        options.session_dir.display().to_string(),
    ];
    if let Some(model) = &options.model.model {
        let selection = match &options.model.provider {
            Some(provider) => json!({"provider": provider, "model": model}),
            None => json!({"model": model}),
        };
        args.push(selection.to_string());
    }
    let mut env = options.model.env.clone();
    if keep_alive {
        env.push((KEEP_ALIVE_ENV.to_string(), "1".to_string()));
    }
    if let Some(root) = &options.root {
        env.push((ROOT_ENV.to_string(), root.display().to_string()));
    }
    (args, env)
}

fn wait_for_activation(
    routes: &[Route],
    pid: u32,
    exited: std::sync::mpsc::Receiver<Option<proc_shim::command::ExitStatus>>,
) -> io::Result<Route> {
    let deadline = Instant::now() + ACTIVATION_TIMEOUT;
    loop {
        if let Some(route) = routes.iter().find(|r| reachable(r)) {
            return Ok(route.clone());
        }
        let failure = if exited.try_recv().is_ok() {
            Some("Automatically activated server exited during startup")
        } else if Instant::now() >= deadline {
            Some("Timed out waiting for automatically activated server")
        } else {
            None
        };
        if let Some(message) = failure {
            process::kill(pid, crate::process::Signal::KILL);
            return Err(io::Error::other(message));
        }
        std::thread::sleep(ACTIVATION_RETRY);
    }
}

/// `activateServer`: make the directory's logical server reachable, launching a detached server process if needed.
pub fn activate_server(options: &ServerOptions, keep_alive: bool) -> io::Result<Route> {
    paths::ensure_private_directory(&options.directory)?;
    let server_id = paths::acquire_profile(&options.directory, options.server_id.as_deref())?.server_id;
    let mut routes = vec![Route {
        path: instance::socket_path(&options.directory, &server_id),
        server_id: server_id.clone(),
    }];
    routes.extend(
        instance::legacy_sockets(&options.directory)
            .into_iter()
            .map(|legacy| Route {
                path: legacy.endpoint(&server_id),
                server_id: server_id.clone(),
            }),
    );
    let _activation = paths::acquire_activation(&options.directory, &server_id)?;
    if let Some(route) = routes.iter().find(|r| reachable(r)) {
        return Ok(route.clone());
    }
    let (args, env) = activation_command(options, server_id, keep_alive);
    let child = process::spawn(Role::Server, &args, &env)?;
    let pid = child.id();
    let exited = process::watch(child);
    wait_for_activation(&routes, pid, exited)
}

fn parse_model(value: Option<&String>) -> Result<WorkerModel, String> {
    let Some(value) = value else {
        return Ok(WorkerModel::default());
    };
    let invalid = || "Internal server received invalid model options".to_string();
    let parsed: Value = ultron_json::parse(value).map_err(|_| invalid())?;
    let map = parsed.as_object().ok_or_else(invalid)?;
    if map.keys().any(|k| k != "provider" && k != "model") {
        return Err(invalid());
    }
    let model = map
        .get("model")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
        .ok_or_else(invalid)?;
    let provider = match map.get("provider") {
        None => None,
        Some(p) => Some(p.as_str().filter(|p| !p.is_empty()).ok_or_else(invalid)?.to_string()),
    };
    Ok(WorkerModel {
        provider,
        model: Some(model.to_string()),
        ..Default::default()
    })
}

/// `runServerProcess`: an automatically activated server, until its client and session demand disappears. Its
/// generations run `relay` (`startServerGeneration`'s `RadiusRelayHost` with the stored credential), which the
/// composition root builds from this process's environment.
pub fn run_server_process(args: &[String], relay: Option<server::radius_relay::RelayConfig>) -> Result<(), String> {
    if args.len() > 4 {
        return Err("Internal server received unexpected arguments".into());
    }
    let directory = args.first().filter(|d| Path::new(d).is_absolute());
    let directory = directory.ok_or("Internal server requires an absolute server directory")?;
    let server_id = args.get(1).filter(|id| protocol::is_server_id(id));
    let server_id = server_id.ok_or("Internal server requires a canonical server ID")?;
    let session_dir = args.get(2).filter(|d| Path::new(d).is_absolute());
    let session_dir = session_dir.ok_or("Internal server requires an absolute Session directory")?;
    let model = parse_model(args.get(3))?;
    durable_home(Path::new(directory));
    let server = start_server(&ServerOptions {
        directory: PathBuf::from(directory),
        session_dir: PathBuf::from(session_dir),
        server_id: Some(server_id.clone()),
        model,
        keep_alive: std::env::var(KEEP_ALIVE_ENV).as_deref() == Ok("1"),
        root: std::env::var_os(ROOT_ENV).map(PathBuf::from),
        relay,
    })
    .map_err(|e| e.to_string())?;
    let signalled = server.clone();
    signals::set_handler(Arc::new(move |_| {
        signalled.close();
        std::process::exit(0);
    }));
    server.wait_closed();
    Ok(())
}

/// `ultron service run`: the durable instance's server in this process, held open (a supervised service), until a
/// signal. Serialized against cold activation as a foreground server is.
pub fn serve(options: &ServerOptions) -> Result<(), String> {
    durable_home(&options.directory);
    let server = start_foreground_server(options).map_err(|e| e.to_string())?;
    let signalled = server.clone();
    signals::set_handler(Arc::new(move |_| {
        signalled.close();
        std::process::exit(0);
    }));
    server.wait_closed();
    Ok(())
}
