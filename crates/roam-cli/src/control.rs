//! PID-reuse-safe `stop` (`--wait`) and guarded `restart` (`--replacing <pid>`, retained listen flags).

use crate::CliOutput;
use crate::args::ListenFlags;
use crate::paths::{InstancePaths, InstanceSelector, PathEnv};
use crate::start::{SpawnTarget, resolve_verified_paths, run_start_background};
use crate::status::{InstanceRunState, StatusReport, block_on_local, query_status, query_status_with_timeout};
use roam_server::{
    ASK_TIMEOUT, LocalRequest, ask_socket, clear_listen_override, load_listen_config, probe_socket_peer_pid,
};
use rustix::fs::lstat;
use rustix::process::{Pid, Signal, kill_process, test_kill_process};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

const STOP_POLL_INTERVAL: Duration = Duration::from_millis(25);
const SOFT_RPC_GRACE: Duration = Duration::from_millis(500);
const POST_SIGKILL_WAIT: Duration = Duration::from_secs(2);
const PROBE_TIMEOUT: Duration = Duration::from_millis(500);

/// Parameters for `run_restart`.
#[derive(Clone, Debug)]
pub struct RestartOptions<'a> {
    pub selector: &'a InstanceSelector,
    pub listen: &'a ListenFlags,
    pub wait_secs: f64,
    pub replacing: Option<u32>,
    pub no_open: bool,
    pub json: bool,
}

/// Structured output for `ultron-roam stop [--json]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopReport {
    pub state: InstanceRunState,
    pub instance: String,
    pub data_dir: std::path::PathBuf,
    pub already_stopped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escalated_signal: Option<String>,
}

struct StopTarget {
    pid: u32,
    epoch: Option<u64>,
    starttime: Option<u64>,
    socket_ino: Option<(u64, u64)>,
    was_silent: bool,
}

/// Captures a process's kernel start-time ticks from `/proc/<pid>/stat` (Linux) for PID-reuse detection.
pub fn capture_proc_starttime(pid: u32) -> Option<u64> {
    let stat_text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_comm = stat_text.rsplit_once(')')?.1;
    // Field 22 (`starttime`) is index 19 after the closing `)` of field 2 (`comm`).
    after_comm.split_whitespace().nth(19)?.parse::<u64>().ok()
}

/// Returns `true` only if `pid` is alive AND (when `expected_starttime` is known) has not been recycled.
pub fn is_same_process_alive(pid: u32, expected_starttime: Option<u64>) -> bool {
    let Ok(raw_pid) = i32::try_from(pid) else {
        return false;
    };
    let Some(rpid) = Pid::from_raw(raw_pid) else {
        return false;
    };
    match test_kill_process(rpid) {
        Ok(()) | Err(rustix::io::Errno::PERM) => {}
        Err(_) => return false,
    }
    if let Some(orig) = expected_starttime
        && let Some(now) = capture_proc_starttime(pid)
        && now != orig
    {
        return false;
    }
    true
}

/// Executes `ultron-roam stop`.
pub fn run_stop(selector: &InstanceSelector, wait_secs: f64, json: bool, env: &PathEnv) -> CliOutput {
    let paths = match resolve_verified_paths(selector, env) {
        Ok(paths) => paths,
        Err(out) => return out,
    };

    match stop_instance(&paths, wait_secs, true, env) {
        Ok(report) => render_stop_output(&report, json),
        Err(err) => CliOutput::err(1, format!("ultron-roam: {err}")),
    }
}

/// Executes `ultron-roam restart`, enforcing `--replacing <pid>` and retaining prior listen flags when omitted.
pub fn run_restart(opts: &RestartOptions<'_>, env: &PathEnv, spawn_target: &SpawnTarget) -> CliOutput {
    let paths = match resolve_verified_paths(opts.selector, env) {
        Ok(paths) => paths,
        Err(out) => return out,
    };

    let current = match query_status(&paths, env) {
        Ok(status) => status,
        Err(err) => return CliOutput::err(1, format!("ultron-roam: {err}")),
    };

    if let Some(expected_pid) = opts.replacing
        && let Err(msg) = validate_replacing(&current, expected_pid)
    {
        return CliOutput::err(1, format!("ultron-roam: {msg}"));
    }

    let effective_listen = resolve_restart_listen(&paths, &current, opts.listen);

    if current.state != InstanceRunState::Stopped
        && let Err(err) = stop_instance(&paths, opts.wait_secs, false, env)
    {
        return CliOutput::err(1, format!("ultron-roam: {err}"));
    }

    run_start_background(
        opts.selector,
        &effective_listen,
        opts.no_open,
        opts.json,
        env,
        spawn_target,
    )
}

fn validate_replacing(current: &StatusReport, expected_pid: u32) -> Result<(), String> {
    match current.state {
        InstanceRunState::Stopped => Err(format!(
            "cannot restart: instance is stopped; --replacing {expected_pid} requires that running process"
        )),
        InstanceRunState::Silent => Err(format!(
            "cannot restart: server on {} is silent; cannot verify --replacing {expected_pid}",
            current.data_dir.display()
        )),
        InstanceRunState::Unproven => Err(format!(
            "cannot restart: socket peer on {} failed UID verification",
            current.data_dir.display()
        )),
        InstanceRunState::Running | InstanceRunState::Starting | InstanceRunState::Stopping => match current.pid {
            Some(actual) if actual == expected_pid => Ok(()),
            Some(actual) => Err(format!(
                "cannot restart: running pid {actual} does not match --replacing {expected_pid}"
            )),
            None => Err(format!(
                "cannot restart: unable to verify running pid for --replacing {expected_pid}"
            )),
        },
    }
}

fn resolve_restart_listen(paths: &InstancePaths, current: &StatusReport, asked: &ListenFlags) -> ListenFlags {
    if !asked.is_empty() {
        return asked.clone();
    }
    if current.state == InstanceRunState::Running
        && let Some(port) = current.port
    {
        return ListenFlags {
            port: Some(port),
            host: current.host.clone(),
            public_hosts: current.public_hosts.clone(),
        };
    }
    if let Ok(Some(saved)) = load_listen_config(&paths.state_dir) {
        return ListenFlags {
            port: Some(saved.port),
            host: Some(saved.host),
            public_hosts: saved.public_hosts,
        };
    }
    ListenFlags::default()
}

/// Stops the instance cleanly, guarding against PID reuse before every signal escalation.
pub fn stop_instance(
    paths: &InstancePaths,
    wait_secs: f64,
    clear_overrides: bool,
    env: &PathEnv,
) -> Result<StopReport, String> {
    let instance = paths.instance_name.clone().unwrap_or_else(|| "portable".to_owned());
    let status = query_status(paths, env)?;

    if status.state == InstanceRunState::Stopped {
        if clear_overrides {
            let _ = clear_listen_override(&paths.state_dir);
        }
        return Ok(StopReport {
            state: InstanceRunState::Stopped,
            instance,
            data_dir: paths.data_dir.clone(),
            already_stopped: true,
            pid: None,
            epoch: None,
            escalated_signal: None,
        });
    }
    if status.state == InstanceRunState::Unproven {
        return Err(format!(
            "refusing to stop {}: socket peer failed UID verification",
            paths.data_dir.display()
        ));
    }

    let target = StopTarget {
        pid: resolve_target_pid(paths, &status, env)?,
        epoch: status.epoch,
        starttime: capture_proc_starttime(resolve_target_pid(paths, &status, env)?),
        socket_ino: socket_inode(&paths.socket_path),
        was_silent: status.state == InstanceRunState::Silent,
    };

    if !target.was_silent {
        send_local_stop(paths, env);
    }

    let escalated = wait_and_escalate_stop(paths, env, &target, wait_secs)?;

    if clear_overrides {
        let _ = clear_listen_override(&paths.state_dir);
    }

    Ok(StopReport {
        state: InstanceRunState::Stopped,
        instance,
        data_dir: paths.data_dir.clone(),
        already_stopped: false,
        pid: Some(target.pid),
        epoch: target.epoch,
        escalated_signal: escalated,
    })
}

fn send_local_stop(paths: &InstancePaths, env: &PathEnv) {
    let sock = paths.socket_path.clone();
    let rt = paths.runtime_dir.clone();
    let max_sun = env.platform.max_sun_path_bytes();
    let _ = block_on_local(async move {
        ask_socket(
            &sock,
            rt.as_deref(),
            max_sun,
            &LocalRequest::Command {
                name: "stop".to_owned(),
                args: None,
            },
            ASK_TIMEOUT,
        )
        .await
    });
}

fn resolve_target_pid(paths: &InstancePaths, status: &StatusReport, env: &PathEnv) -> Result<u32, String> {
    if let Some(pid) = status.pid {
        return Ok(pid);
    }
    let sock = paths.socket_path.clone();
    let rt = paths.runtime_dir.clone();
    let max_sun = env.platform.max_sun_path_bytes();
    let probed =
        block_on_local(async move { probe_socket_peer_pid(&sock, rt.as_deref(), max_sun, PROBE_TIMEOUT).await })?
            .map_err(|err| err.to_string())?;
    probed.ok_or_else(|| {
        format!(
            "server on {} is silent and its PID could not be verified via peer_cred",
            paths.data_dir.display()
        )
    })
}

fn wait_and_escalate_stop(
    paths: &InstancePaths,
    env: &PathEnv,
    target: &StopTarget,
    wait_secs: f64,
) -> Result<Option<String>, String> {
    let start = Instant::now();
    let deadline = start + Duration::from_secs_f64(wait_secs.max(1.0));
    let term_at = if target.was_silent {
        start
    } else {
        start + SOFT_RPC_GRACE
    };

    let mut sent_term = false;
    let mut escalated: Option<String> = None;

    while Instant::now() < deadline {
        if has_target_stopped(paths, env, target) {
            return Ok(escalated);
        }
        if !sent_term && Instant::now() >= term_at {
            sent_term = true;
            if send_signal_if_same(target.pid, target.starttime, Signal::TERM) {
                escalated = Some("SIGTERM".to_owned());
            }
        }
        std::thread::sleep(STOP_POLL_INTERVAL);
    }

    if has_target_stopped(paths, env, target) {
        return Ok(escalated);
    }

    if send_signal_if_same(target.pid, target.starttime, Signal::KILL) {
        escalated = Some("SIGKILL".to_owned());
    }
    let kill_deadline = Instant::now() + POST_SIGKILL_WAIT;
    while Instant::now() < kill_deadline {
        if !is_same_process_alive(target.pid, target.starttime) {
            return Ok(escalated);
        }
        std::thread::sleep(STOP_POLL_INTERVAL);
    }

    Err(format!(
        "server pid {} on {} did not exit after SIGKILL",
        target.pid,
        paths.data_dir.display()
    ))
}

fn has_target_stopped(paths: &InstancePaths, env: &PathEnv, target: &StopTarget) -> bool {
    if is_same_process_alive(target.pid, target.starttime) {
        return false;
    }
    let current_ino = socket_inode(&paths.socket_path);
    if current_ino.is_none() || current_ino != target.socket_ino {
        return true;
    }
    match query_status_with_timeout(paths, env, PROBE_TIMEOUT) {
        Ok(st) => st.state == InstanceRunState::Stopped || st.pid != Some(target.pid) || st.epoch != target.epoch,
        Err(_) => true,
    }
}

fn send_signal_if_same(pid: u32, expected_starttime: Option<u64>, sig: Signal) -> bool {
    if !is_same_process_alive(pid, expected_starttime) {
        return false;
    }
    let Some(rpid) = i32::try_from(pid).ok().and_then(Pid::from_raw) else {
        return false;
    };
    kill_process(rpid, sig).is_ok()
}

fn socket_inode(socket_path: &Path) -> Option<(u64, u64)> {
    let st = lstat(socket_path).ok()?;
    Some((st.st_dev, st.st_ino))
}

fn render_stop_output(report: &StopReport, json: bool) -> CliOutput {
    if json {
        return CliOutput::from_json(report, "stop");
    }
    let mut out = String::new();
    if report.already_stopped {
        let _ = writeln!(&mut out, "already stopped ({})", report.instance);
    } else {
        let _ = writeln!(&mut out, "stopped ({})", report.instance);
        if let Some(pid) = report.pid {
            let _ = writeln!(&mut out, "  pid             {pid}");
        }
        if let Some(sig) = &report.escalated_signal {
            let _ = writeln!(&mut out, "  signal          {sig}");
        }
    }
    CliOutput::ok(out)
}
