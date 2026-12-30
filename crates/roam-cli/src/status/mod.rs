//! Read-only instance status inspection (`status`) and shared async runner for `roam-cli`.

pub mod worker;

use crate::paths::{InstancePaths, PathEnv};
use roam_server::WorkerStatusEntry;
use roam_server::{
    ASK_TIMEOUT, ApplyingStatus, FailedStartEntry, KeptFailure, ListenConfig, LocalAnswer, LocalReply, LocalRequest,
    ask_socket, load_listen_config, load_start_failure,
};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::future::Future;
use std::path::PathBuf;
use std::time::Duration;

/// Effective runtime state of an instance as observed on `<data>/server.sock`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceRunState {
    #[default]
    Stopped,
    Starting,
    Running,
    Stopping,
    Silent,
    Unproven,
}

impl InstanceRunState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Stopping => "stopping",
            Self::Silent => "silent",
            Self::Unproven => "unproven",
        }
    }
}

/// Structured status output for `ultron-roam status [--json]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StatusReport {
    pub state: InstanceRunState,
    pub instance: String,
    pub data_dir: PathBuf,
    pub socket_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub public_hosts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub cli_version: String,
    pub version_mismatch: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervisor_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applying: Option<ApplyingStatus>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_starts: Vec<FailedStartEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failing: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<KeptFailure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_listen: Option<ListenConfig>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workers: Vec<WorkerStatusEntry>,
}

/// Returns the CLI's version string (honoring `ULTRON_ROAM_VERSION` from `env` when set).
pub fn cli_version(env: &PathEnv) -> String {
    env.var("ULTRON_ROAM_VERSION")
        .filter(|v| !v.is_empty())
        .map_or_else(|| env!("CARGO_PKG_VERSION").to_owned(), str::to_owned)
}

/// Runs an async future cleanly whether or not a Tokio runtime is already active on this thread.
pub(crate) fn block_on_local<F, T>(future: F) -> Result<T, String>
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|err| format!("failed to build local async runtime: {err}"))?;
            Ok(rt.block_on(future))
        })
        .join()
        .map_err(|_| "local async worker thread failed".to_owned())?
    } else {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|err| format!("failed to build local async runtime: {err}"))?;
        Ok(rt.block_on(future))
    }
}

/// Probes `<data>/server.sock` strictly read-only without creating any directory or socket link.
pub fn query_status(paths: &InstancePaths, env: &PathEnv) -> Result<StatusReport, String> {
    query_status_with_timeout(paths, env, ASK_TIMEOUT)
}

/// Same as `query_status`, with an explicit timeout (useful for `list` scans).
pub fn query_status_with_timeout(
    paths: &InstancePaths,
    env: &PathEnv,
    timeout: Duration,
) -> Result<StatusReport, String> {
    let instance = paths.instance_name.clone().unwrap_or_else(|| "portable".to_owned());
    let cli_ver = cli_version(env);
    let saved_listen = load_listen_config(&paths.state_dir).ok().flatten();
    let last_failure = load_start_failure(&paths.state_dir).ok().flatten();

    let mut report = StatusReport {
        state: InstanceRunState::Stopped,
        instance,
        data_dir: paths.data_dir.clone(),
        socket_path: paths.socket_path.clone(),
        pid: None,
        epoch: None,
        port: None,
        host: None,
        public_hosts: Vec::new(),
        version: None,
        cli_version: cli_ver.clone(),
        version_mismatch: false,
        build: None,
        started_at_ms: None,
        step: None,
        supervisor_pid: None,
        applying: None,
        failed_starts: Vec::new(),
        failing: Vec::new(),
        last_failure: None,
        saved_listen,
        workers: Vec::new(),
    };

    if !paths.data_dir.exists() {
        report.last_failure = last_failure;
        return Ok(report);
    }

    let socket_path = paths.socket_path.clone();
    let runtime_dir = paths.runtime_dir.clone();
    let max_sun = env.platform.max_sun_path_bytes();
    let reply = block_on_local(async move {
        ask_socket(
            &socket_path,
            runtime_dir.as_deref(),
            max_sun,
            &LocalRequest::Status,
            timeout,
        )
        .await
    })?
    .map_err(|err| err.to_string())?;

    apply_reply_to_report(&mut report, reply, &cli_ver, last_failure);
    if report.state == InstanceRunState::Running {
        let sock = paths.socket_path.clone();
        let rdir = paths.runtime_dir.clone();
        if let Ok(Ok(LocalReply::Answered(ans))) = block_on_local(async move {
            ask_socket(
                &sock,
                rdir.as_deref(),
                max_sun,
                &LocalRequest::Command {
                    name: "workers.status".to_owned(),
                    args: None,
                },
                timeout,
            )
            .await
        }) && let LocalAnswer::Answer { value } = *ans
            && let Some(raw_workers) = value.get("workers")
            && let Ok(parsed) = serde_json::from_value::<Vec<WorkerStatusEntry>>(raw_workers.clone())
        {
            report.workers = parsed;
        }
    }
    Ok(report)
}

fn apply_reply_to_report(
    report: &mut StatusReport,
    reply: LocalReply,
    cli_ver: &str,
    last_failure: Option<KeptFailure>,
) {
    match reply {
        LocalReply::None => {
            report.state = InstanceRunState::Stopped;
            report.last_failure = last_failure;
        }
        LocalReply::Silent => {
            report.state = InstanceRunState::Silent;
        }
        LocalReply::Unproven => {
            report.state = InstanceRunState::Unproven;
        }
        LocalReply::Answered(answer) => match *answer {
            LocalAnswer::Starting {
                pid,
                epoch,
                started_at_ms,
                step,
            } => {
                report.state = InstanceRunState::Starting;
                report.pid = Some(pid);
                report.epoch = Some(epoch);
                report.started_at_ms = Some(started_at_ms);
                report.step = step;
            }
            LocalAnswer::Running {
                pid,
                epoch,
                port,
                host,
                public_hosts,
                version,
                build,
                started_at_ms,
                supervisor_pid,
                applying,
                failed_starts,
                failing,
                ..
            } => {
                report.state = InstanceRunState::Running;
                report.pid = Some(pid);
                report.epoch = Some(epoch);
                report.port = Some(port);
                report.host = Some(host);
                report.public_hosts = public_hosts;
                report.version_mismatch = version != cli_ver;
                report.version = Some(version);
                report.build = build;
                report.started_at_ms = Some(started_at_ms);
                report.supervisor_pid = supervisor_pid;
                report.applying = applying;
                report.failed_starts = failed_starts;
                report.failing = failing;
            }
            LocalAnswer::Stopping { pid, epoch } => {
                report.state = InstanceRunState::Stopping;
                report.pid = Some(pid);
                report.epoch = Some(epoch);
            }
            LocalAnswer::Stopped | LocalAnswer::Answer { .. } | LocalAnswer::Error { .. } => {
                report.state = InstanceRunState::Stopped;
                report.last_failure = last_failure;
            }
        },
    }
}

fn write_opt_row(out: &mut String, label: &str, val: Option<String>) {
    if let Some(v) = val {
        let _ = writeln!(out, "  {label:<16}{v}");
    }
}

/// Formats a `StatusReport` for terminal display.
pub fn format_status_text(report: &StatusReport) -> String {
    let mut out = String::new();
    let _ = writeln!(&mut out, "{}", report.state.as_str());
    write_opt_row(&mut out, "instance", Some(report.instance.clone()));
    write_opt_row(&mut out, "data directory", Some(report.data_dir.display().to_string()));
    write_opt_row(&mut out, "pid", report.pid.map(|p| p.to_string()));
    write_opt_row(&mut out, "epoch", report.epoch.map(|e| e.to_string()));
    write_opt_row(&mut out, "port", report.port.map(|p| p.to_string()));
    write_opt_row(&mut out, "host", report.host.clone());
    if !report.public_hosts.is_empty() {
        write_opt_row(&mut out, "public hosts", Some(report.public_hosts.join(" ")));
    }
    write_opt_row(&mut out, "step", report.step.clone());
    write_opt_row(&mut out, "version", report.version.clone());
    write_opt_row(&mut out, "build", report.build.clone());
    if report.version_mismatch
        && let Some(version) = &report.version
    {
        write_opt_row(
            &mut out,
            "warning",
            Some(format!(
                "version mismatch (server {version}, cli {})",
                report.cli_version
            )),
        );
    }
    if let Some(kept) = &report.last_failure {
        let _ = writeln!(&mut out, "  last failure    {:?} at {}", kept.failure.code, kept.at_ms);
        for problem in &kept.failure.problems {
            let _ = writeln!(&mut out, "    {}", problem.text);
        }
    }
    if !report.workers.is_empty() {
        let _ = writeln!(&mut out, "  workers:");
        for w in &report.workers {
            let pid_str = w.pid.map_or_else(|| "-".to_owned(), |p| p.to_string());
            let epoch_str = w.epoch.map_or_else(|| "-".to_owned(), |e| e.to_string());
            let reason_str = w.reason.as_deref().map_or_else(String::new, |r| format!(" reason={r}"));
            let _ = writeln!(
                &mut out,
                "    {} state={} pid={} epoch={}{}",
                w.session_id, w.state, pid_str, epoch_str, reason_str
            );
        }
    }
    out
}
