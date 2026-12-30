//! Foreground `server` runner and detached background `start` launcher with race convergence.

use crate::CliOutput;
use crate::args::ListenFlags;
use crate::listen::render_access_urls;
use crate::paths::{InstancePaths, InstanceSelector, PathEnv, resolve_instance_paths, verify_paths_readonly};
use crate::status::{InstanceRunState, StatusReport, block_on_local, cli_version, query_status_with_timeout};
use roam_server::{
    BootError, BootedServer, DEFAULT_HOST, ListenSpec, PeerAuthPolicy, ServerBootConfig, ServerPaths,
    ensure_private_0700, load_listen_config, load_start_failure,
};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::{Child, Command as ProcessCommand, Stdio};
use std::time::{Duration, Instant};

const START_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const START_POLL_INTERVAL: Duration = Duration::from_millis(25);
const POST_EXIT_RACE_WINDOW: Duration = Duration::from_secs(2);
const STATUS_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Executable + leading subcommands used to spawn the detached `server` child.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpawnTarget {
    pub program: PathBuf,
    pub prefix_args: Vec<String>,
}

impl SpawnTarget {
    /// Target for standalone `ultron-roam` (`<exe> server ...`).
    pub fn direct_roam(program: PathBuf) -> Self {
        Self {
            program,
            prefix_args: vec!["server".to_owned()],
        }
    }

    /// Target for `ultron roam` (`<exe> roam server ...`).
    pub fn ultron_subcommand(program: PathBuf) -> Self {
        Self {
            program,
            prefix_args: vec!["roam".to_owned(), "server".to_owned()],
        }
    }

    /// Infers the right spawn target from `std::env::current_exe()`.
    pub fn infer_from_current_exe() -> Result<Self, String> {
        let exe = std::env::current_exe().map_err(|err| format!("cannot locate current executable: {err}"))?;
        let is_ultron = exe.file_stem().and_then(|s| s.to_str()) == Some("ultron");
        Ok(if is_ultron {
            Self::ultron_subcommand(exe)
        } else {
            Self::direct_roam(exe)
        })
    }
}

/// Structured output for `start` and `restart` (`--json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartReport {
    pub state: InstanceRunState,
    pub instance: String,
    pub data_dir: PathBuf,
    pub pid: u32,
    pub epoch: u64,
    pub port: u16,
    pub host: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub public_hosts: Vec<String>,
    pub url: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    pub started_at_ms: u64,
    pub already_running: bool,
    pub no_open: bool,
}

impl StartReport {
    fn from_running(status: &StatusReport, already_running: bool, no_open: bool) -> Option<Self> {
        if status.state != InstanceRunState::Running {
            return None;
        }
        let pid = status.pid?;
        let epoch = status.epoch?;
        let port = status.port?;
        let host = status.host.clone().unwrap_or_else(|| DEFAULT_HOST.to_owned());
        let url = render_access_urls(&host, port, &status.public_hosts).primary_url;
        Some(Self {
            state: InstanceRunState::Running,
            instance: status.instance.clone(),
            data_dir: status.data_dir.clone(),
            pid,
            epoch,
            port,
            host,
            public_hosts: status.public_hosts.clone(),
            url,
            version: status.version.clone().unwrap_or_default(),
            build: status.build.clone(),
            started_at_ms: status.started_at_ms.unwrap_or(0),
            already_running,
            no_open,
        })
    }
}

pub(crate) fn resolve_verified_paths(selector: &InstanceSelector, env: &PathEnv) -> Result<InstancePaths, CliOutput> {
    resolve_instance_paths(selector, env)
        .and_then(|resolved| verify_paths_readonly(&resolved, env).map(|()| resolved))
        .map_err(|err| CliOutput::err(1, format!("ultron-roam: {err}")))
}

/// Runs the server in the foreground (`ultron-roam server`), handling `SIGINT`, `SIGTERM`, and local `stop`.
pub fn run_server_foreground(
    selector: &InstanceSelector,
    listen: &ListenFlags,
    no_open: bool,
    env: &PathEnv,
) -> CliOutput {
    let paths = match resolve_verified_paths(selector, env) {
        Ok(paths) => paths,
        Err(out) => return out,
    };

    let spec = resolve_listen_spec(&paths, listen);
    let boot_config = ServerBootConfig {
        paths: ServerPaths {
            data_dir: paths.data_dir.clone(),
            state_dir: paths.state_dir.clone(),
            runtime_dir: paths.runtime_dir.clone(),
            max_sun_path_bytes: env.platform.max_sun_path_bytes(),
        },
        listen: spec,
        no_open,
        epoch: None,
        version: cli_version(env),
        build: option_env!("ULTRON_ROAM_BUILD").map(str::to_owned),
        auth: PeerAuthPolicy::same_uid(env.uid),
        supervisor_pid: None,
        config: Some(crate::config::config_env_for_instance(&paths, env)),
    };

    let res = block_on_local(async move {
        let server = BootedServer::boot(boot_config).await?;
        server.serve_until_signal().await
    });

    match res {
        Ok(Ok(())) => CliOutput::ok(String::new()),
        Ok(Err(BootError::AlreadyHeld)) => CliOutput::err(
            1,
            format!("ultron-roam: server already running on {}", paths.data_dir.display()),
        ),
        Ok(Err(err)) => CliOutput::err(1, format!("ultron-roam: {err}")),
        Err(err) => CliOutput::err(1, format!("ultron-roam: {err}")),
    }
}

/// Starts the instance in the background (`ultron-roam start`) and waits until it reports `Running`.
pub fn run_start_background(
    selector: &InstanceSelector,
    listen: &ListenFlags,
    no_open: bool,
    json: bool,
    env: &PathEnv,
    spawn_target: &SpawnTarget,
) -> CliOutput {
    let paths = match resolve_verified_paths(selector, env) {
        Ok(paths) => paths,
        Err(out) => return out,
    };

    if let Ok(existing) = query_status_with_timeout(&paths, env, STATUS_PROBE_TIMEOUT)
        && let Some(report) = StartReport::from_running(&existing, true, no_open)
    {
        return render_start_output(&report, json);
    }

    let mut child = match spawn_detached_server(selector, &paths, listen, no_open, env, spawn_target) {
        Ok(child) => child,
        Err(err) => return CliOutput::err(1, format!("ultron-roam: {err}")),
    };

    match wait_for_running(&paths, env, &mut child, no_open) {
        Ok(report) => render_start_output(&report, json),
        Err(err) => CliOutput::err(1, format!("ultron-roam: {err}")),
    }
}

fn resolve_listen_spec(paths: &InstancePaths, listen: &ListenFlags) -> ListenSpec {
    let saved = load_listen_config(&paths.state_dir).ok().flatten();
    if listen.is_empty()
        && let Some(cfg) = saved
    {
        return ListenSpec {
            host: cfg.host,
            port: cfg.port,
            public_hosts: cfg.public_hosts,
        };
    }
    ListenSpec {
        host: listen.host.clone().unwrap_or_else(|| DEFAULT_HOST.to_owned()),
        port: listen.port.unwrap_or(0),
        public_hosts: listen.public_hosts.clone(),
    }
}

fn spawn_detached_server(
    selector: &InstanceSelector,
    paths: &InstancePaths,
    listen: &ListenFlags,
    no_open: bool,
    env: &PathEnv,
    target: &SpawnTarget,
) -> Result<Child, String> {
    let log_dir = paths.log_path.parent().unwrap_or(&paths.state_dir);
    ensure_private_0700(&paths.state_dir).map_err(|err| err.to_string())?;
    ensure_private_0700(log_dir).map_err(|err| err.to_string())?;

    let (stdout_cfg, stderr_cfg) = open_log_stdio(&paths.log_path);

    let mut cmd = ProcessCommand::new(&target.program);
    cmd.args(&target.prefix_args);
    match selector {
        InstanceSelector::Default => {}
        InstanceSelector::Named(name) => {
            cmd.arg("--pi").arg(name.as_str());
        }
        InstanceSelector::PortableDir(_) => {
            cmd.arg("--dir").arg(&paths.data_dir);
        }
    }
    if let Some(port) = listen.port {
        cmd.arg("--port").arg(port.to_string());
    }
    if let Some(host) = &listen.host {
        cmd.arg("--host").arg(host);
    }
    for ph in &listen.public_hosts {
        cmd.arg("--public-host").arg(ph);
    }
    if no_open {
        cmd.arg("--no-open");
    }

    cmd.stdin(Stdio::null())
        .stdout(stdout_cfg)
        .stderr(stderr_cfg)
        .current_dir(&env.cwd)
        .env("HOME", &env.home);
    for (k, v) in &env.vars {
        cmd.env(k, v);
    }

    cmd.spawn()
        .map_err(|err| format!("failed to spawn server `{}`: {err}", target.program.display()))
}

fn open_log_stdio(log_path: &std::path::Path) -> (Stdio, Stdio) {
    let opened = OpenOptions::new().create(true).append(true).mode(0o600).open(log_path);
    match opened {
        Ok(file) => match file.try_clone() {
            Ok(err_file) => (Stdio::from(file), Stdio::from(err_file)),
            Err(_) => (Stdio::from(file), Stdio::null()),
        },
        Err(_) => (Stdio::null(), Stdio::null()),
    }
}

fn wait_for_running(
    paths: &InstancePaths,
    env: &PathEnv,
    child: &mut Child,
    no_open: bool,
) -> Result<StartReport, String> {
    let mut idle_deadline = Instant::now() + START_IDLE_TIMEOUT;
    let mut child_exit: Option<(std::process::ExitStatus, Instant)> = None;

    loop {
        if let Ok(status) = query_status_with_timeout(paths, env, STATUS_PROBE_TIMEOUT) {
            if let Some(report) = StartReport::from_running(&status, false, no_open) {
                return Ok(report);
            }
            if status.state == InstanceRunState::Starting {
                idle_deadline = Instant::now() + START_IDLE_TIMEOUT;
            }
        }

        if child_exit.is_none()
            && let Some(exit_status) = child
                .try_wait()
                .map_err(|err| format!("failed checking spawned server process: {err}"))?
        {
            child_exit = Some((exit_status, Instant::now() + POST_EXIT_RACE_WINDOW));
        }

        if let Some((exit_status, post_deadline)) = child_exit {
            let still_starting = query_status_with_timeout(paths, env, STATUS_PROBE_TIMEOUT)
                .ok()
                .is_some_and(|st| st.state == InstanceRunState::Starting);
            if !still_starting || Instant::now() >= post_deadline {
                return Err(format_start_exit_error(paths, exit_status));
            }
        } else if Instant::now() >= idle_deadline {
            return Err(format!(
                "timed out waiting for server on {} to become ready (see {})",
                paths.data_dir.display(),
                paths.log_path.display()
            ));
        }

        std::thread::sleep(START_POLL_INTERVAL);
    }
}

fn format_start_exit_error(paths: &InstancePaths, exit_status: std::process::ExitStatus) -> String {
    if let Ok(Some(kept)) = load_start_failure(&paths.state_dir) {
        let details: Vec<&str> = kept.failure.problems.iter().map(|p| p.text.as_str()).collect();
        if !details.is_empty() {
            return format!(
                "server failed to start ({:?}): {}",
                kept.failure.code,
                details.join("; ")
            );
        }
    }
    format!(
        "server exited before ready ({exit_status}); see {}",
        paths.log_path.display()
    )
}

fn render_start_output(report: &StartReport, json: bool) -> CliOutput {
    if json {
        return CliOutput::from_json(report, "start");
    }
    let mut out = String::new();
    let label = if report.already_running {
        "already running"
    } else {
        "started"
    };
    let _ = writeln!(&mut out, "{label}");
    let _ = writeln!(&mut out, "  instance        {}", report.instance);
    let _ = writeln!(&mut out, "  data directory  {}", report.data_dir.display());
    let _ = writeln!(&mut out, "  pid             {}", report.pid);
    let _ = writeln!(&mut out, "  epoch           {}", report.epoch);
    let _ = writeln!(&mut out, "  port            {}", report.port);
    let _ = writeln!(&mut out, "  host            {}", report.host);
    if !report.public_hosts.is_empty() {
        let _ = writeln!(&mut out, "  public hosts    {}", report.public_hosts.join(" "));
    }
    let _ = writeln!(&mut out, "  url             {}", report.url);
    CliOutput::ok(out)
}
