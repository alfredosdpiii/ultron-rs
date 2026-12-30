use super::protocol::{DEFAULT_EXEC_TIMEOUT_MS, ExecResult, MachineError, MachineLeaseId};
use super::sandbox_adapter::SandboxAdapter;
use rustix::process::{Pid, Signal, kill_process_group};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;

/// Tracks active child process groups owned by each machine lease so revocation kills entire subtrees.
#[derive(Clone, Default)]
pub struct ProcessRegistry {
    inner: Arc<Mutex<HashMap<MachineLeaseId, HashSet<i32>>>>,
}

impl ProcessRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, lease_id: &MachineLeaseId, pgid: i32) {
        if let Ok(mut map) = self.inner.lock() {
            map.entry(lease_id.clone()).or_default().insert(pgid);
        }
    }

    pub fn unregister(&self, lease_id: &MachineLeaseId, pgid: i32) {
        if let Ok(mut map) = self.inner.lock()
            && let Some(set) = map.get_mut(lease_id)
        {
            set.remove(&pgid);
            if set.is_empty() {
                map.remove(lease_id);
            }
        }
    }

    pub fn active_count(&self, lease_id: &MachineLeaseId) -> usize {
        self.inner
            .lock()
            .ok()
            .and_then(|map| map.get(lease_id).map(HashSet::len))
            .unwrap_or(0)
    }

    pub fn kill_lease_processes(&self, lease_id: &MachineLeaseId) -> usize {
        let pgids: Vec<i32> = self
            .inner
            .lock()
            .ok()
            .and_then(|mut map| map.remove(lease_id))
            .map_or_default(|set| set.into_iter().collect());
        for pgid in &pgids {
            kill_process_group_safe(*pgid);
        }
        pgids.len()
    }
}

/// Sends `SIGKILL` to the process group `pgid` without `unsafe`.
pub fn kill_process_group_safe(pgid: i32) {
    if pgid <= 0 {
        return;
    }
    if let Some(pid) = Pid::from_raw(pgid) {
        let _ = kill_process_group(pid, Signal::KILL);
    }
}

pub struct ExecParams<'a> {
    pub lease_id: &'a MachineLeaseId,
    pub program: &'a str,
    pub args: &'a [String],
    pub cwd: &'a Path,
    pub env: &'a BTreeMap<String, String>,
    pub timeout_ms: Option<u64>,
}

/// Executes a command in its own process group (`process_group(0)`), racing completion against
/// timeout and lease revocation so zero orphan child processes survive cancellation or revocation.
pub async fn run_exec(
    adapter: &SandboxAdapter,
    registry: &ProcessRegistry,
    mut revoke_rx: watch::Receiver<bool>,
    params: ExecParams<'_>,
) -> Result<ExecResult, MachineError> {
    if *revoke_rx.borrow() {
        return Err(MachineError::InvalidLease {
            lease_id: params.lease_id.0.clone(),
        });
    }
    let (mut cmd, sandbox_status) = adapter.build_command(params.program, params.args, params.cwd, params.env)?;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd.spawn().map_err(|err| MachineError::Io {
        message: format!("spawn `{}` failed: {err}", params.program),
    })?;
    let pgid = child.id().and_then(|id| i32::try_from(id).ok());
    if let Some(pg) = pgid {
        registry.register(params.lease_id, pg);
    }

    let timeout = Duration::from_millis(params.timeout_ms.unwrap_or(DEFAULT_EXEC_TIMEOUT_MS));
    let outcome = wait_or_abort(&mut child, pgid, timeout, &mut revoke_rx).await;

    if let Some(pg) = pgid {
        registry.unregister(params.lease_id, pg);
    }
    outcome.map(|mut res| {
        res.sandbox_mode = sandbox_status.label();
        res
    })
}

async fn wait_or_abort(
    child: &mut tokio::process::Child,
    pgid: Option<i32>,
    timeout: Duration,
    revoke_rx: &mut watch::Receiver<bool>,
) -> Result<ExecResult, MachineError> {
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let out_task = tokio::spawn(async move { read_pipe(&mut stdout_pipe).await });
    let err_task = tokio::spawn(async move { read_pipe(&mut stderr_pipe).await });

    let status_res = tokio::select! {
        res = child.wait() => WaitBranch::Exited(res),
        _ = tokio::time::sleep(timeout) => WaitBranch::TimedOut,
        _ = wait_until_revoked(revoke_rx) => WaitBranch::Revoked,
    };

    match status_res {
        WaitBranch::Exited(Ok(status)) => {
            let stdout = out_task.await.unwrap_or_default();
            let stderr = err_task.await.unwrap_or_default();
            Ok(ExecResult {
                exit_code: status.code().unwrap_or(-1),
                stdout,
                stderr,
                sandbox_mode: String::new(),
                cancelled: false,
            })
        }
        WaitBranch::Exited(Err(err)) => {
            abort_child(child, pgid).await;
            Err(MachineError::Io {
                message: format!("wait failed: {err}"),
            })
        }
        WaitBranch::TimedOut => {
            abort_child(child, pgid).await;
            let _ = out_task.await;
            let _ = err_task.await;
            Err(MachineError::Timeout {
                message: format!("command exceeded {} ms", timeout.as_millis()),
            })
        }
        WaitBranch::Revoked => {
            abort_child(child, pgid).await;
            let _ = out_task.await;
            let _ = err_task.await;
            Ok(ExecResult {
                exit_code: -1,
                stdout: String::new(),
                stderr: String::new(),
                sandbox_mode: String::new(),
                cancelled: true,
            })
        }
    }
}

enum WaitBranch {
    Exited(std::io::Result<std::process::ExitStatus>),
    TimedOut,
    Revoked,
}

async fn abort_child(child: &mut tokio::process::Child, pgid: Option<i32>) {
    if let Some(pg) = pgid {
        kill_process_group_safe(pg);
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}

async fn wait_until_revoked(rx: &mut watch::Receiver<bool>) {
    while !*rx.borrow() {
        if rx.changed().await.is_err() {
            break;
        }
    }
}

async fn read_pipe<R: tokio::io::AsyncRead + Unpin>(pipe: &mut Option<R>) -> String {
    use tokio::io::AsyncReadExt;
    let Some(reader) = pipe.as_mut() else {
        return String::new();
    };
    let mut buf = Vec::new();
    let _ = reader.read_to_end(&mut buf).await;
    String::from_utf8_lossy(&buf).into_owned()
}
