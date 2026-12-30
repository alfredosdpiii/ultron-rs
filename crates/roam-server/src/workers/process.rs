//! Real OS child process launcher, JSON-line handshake, and process-group reaping for session workers.

use rustix::process::{Pid, Signal, kill_process_group, test_kill_process};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};

/// Default POSIX shell worker script: responds to `hello` with `ready`, exits cleanly on `drain`.
pub const DEFAULT_SHELL_WORKER_SCRIPT: &str = r#"
while IFS= read -r line; do
  case "$line" in
    *'"op":"hello"'*)
      printf '{"op":"ready","pid":%d,"epoch":%s,"gen_id":%s,"lease_token":"%s"}\n' \
        "$$" "$ROAM_WORKER_EPOCH" "$ROAM_WORKER_GEN_ID" "$ROAM_WORKER_LEASE_TOKEN"
      ;;
    *'"op":"drain"'*)
      exit 0
      ;;
  esac
done
"#;

/// Command template used by `WorkerSupervisor` to spawn per-session worker processes.
#[derive(Clone, Debug)]
pub struct WorkerCommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

impl Default for WorkerCommandSpec {
    fn default() -> Self {
        Self::default_shell_worker()
    }
}

impl WorkerCommandSpec {
    pub fn default_shell_worker() -> Self {
        Self {
            program: "/bin/sh".to_owned(),
            args: vec!["-c".to_owned(), DEFAULT_SHELL_WORKER_SCRIPT.to_owned()],
            env: BTreeMap::new(),
        }
    }

    pub fn custom(program: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            program: program.into(),
            args,
            env: BTreeMap::new(),
        }
    }
}

/// Measured cold-worker handshake trace emitted on every successful spawn.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HandshakeTrace {
    pub session_id: String,
    pub epoch: u64,
    pub pid: u32,
    pub gen_id: u64,
    pub request_to_ready_ms: f64,
}

#[derive(Deserialize)]
struct ReadyReply {
    op: String,
    epoch: u64,
    gen_id: u64,
    lease_token: String,
}

/// Running worker child process after completing its initial `hello` -> `ready` handshake.
pub struct HandshakenChild {
    pub child: Child,
    pub stdin: ChildStdin,
    pub pid: u32,
    pub pgid: i32,
    pub handshake_ms: f64,
}

/// Spawns a worker child in its own process group and completes the `hello` -> `ready` handshake.
pub async fn spawn_and_handshake(
    spec: &WorkerCommandSpec,
    session_id: &str,
    epoch: u64,
    gen_id: u64,
    lease_token: &str,
    startup_timeout: Duration,
) -> Result<HandshakenChild, String> {
    let started = Instant::now();
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .env("ROAM_WORKER_SESSION_ID", session_id)
        .env("ROAM_WORKER_EPOCH", epoch.to_string())
        .env("ROAM_WORKER_GEN_ID", gen_id.to_string())
        .env("ROAM_WORKER_LEASE_TOKEN", lease_token);
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd.spawn().map_err(|err| format!("spawn worker failed: {err}"))?;
    let Some(pid) = child.id() else {
        return Err("spawned worker exited before pid was read".to_owned());
    };
    let pgid = i32::try_from(pid).map_err(|_| format!("worker pid {pid} overflows i32"))?;

    let Some(mut stdin) = child.stdin.take() else {
        terminate_pgid_best_effort(pgid, Signal::KILL);
        let _ = child.wait().await;
        return Err("worker child missing piped stdin".to_owned());
    };
    let Some(stdout) = child.stdout.take() else {
        terminate_pgid_best_effort(pgid, Signal::KILL);
        let _ = child.wait().await;
        return Err("worker child missing piped stdout".to_owned());
    };

    let hello = serde_json::json!({
        "op": "hello",
        "session_id": session_id,
        "epoch": epoch,
        "gen_id": gen_id,
        "lease_token": lease_token,
    });
    let mut hello_line = serde_json::to_string(&hello).map_err(|err| format!("encode hello failed: {err}"))?;
    hello_line.push('\n');

    let handshake_fut = async {
        stdin
            .write_all(hello_line.as_bytes())
            .await
            .map_err(|err| format!("write hello failed: {err}"))?;
        stdin
            .flush()
            .await
            .map_err(|err| format!("flush hello failed: {err}"))?;
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(|err| format!("read ready failed: {err}"))?;
        if n == 0 {
            return Err("worker closed stdout before ready handshake".to_owned());
        }
        let reply: ReadyReply =
            serde_json::from_str(line.trim()).map_err(|err| format!("invalid ready handshake json: {err}"))?;
        if reply.op != "ready" || reply.epoch != epoch || reply.gen_id != gen_id || reply.lease_token != lease_token {
            return Err("worker ready handshake mismatched expected epoch/lease".to_owned());
        }
        Ok(())
    };

    match tokio::time::timeout(startup_timeout, handshake_fut).await {
        Ok(Ok(())) => {
            let handshake_ms = started.elapsed().as_secs_f64() * 1000.0;
            Ok(HandshakenChild {
                child,
                stdin,
                pid,
                pgid,
                handshake_ms,
            })
        }
        Ok(Err(msg)) => {
            terminate_pgid_best_effort(pgid, Signal::KILL);
            let _ = child.wait().await;
            Err(msg)
        }
        Err(_) => {
            terminate_pgid_best_effort(pgid, Signal::KILL);
            let _ = child.wait().await;
            Err(format!(
                "worker handshake timed out after {} ms",
                startup_timeout.as_millis()
            ))
        }
    }
}

/// Sends a signal to the worker's entire process group without `unsafe`.
pub fn terminate_pgid_best_effort(pgid: i32, signal: Signal) {
    if let Some(pid) = Pid::from_raw(pgid) {
        let _ = kill_process_group(pid, signal);
    }
}

/// Returns `true` if the OS process `pid` still exists.
pub fn is_pid_alive(pid: u32) -> bool {
    let Ok(raw) = i32::try_from(pid) else {
        return false;
    };
    let Some(rpid) = Pid::from_raw(raw) else {
        return false;
    };
    matches!(test_kill_process(rpid), Ok(()) | Err(rustix::io::Errno::PERM))
}

/// Drains a child via stdin `drain`, then escalates `SIGTERM` -> `SIGKILL` across its process group.
pub async fn drain_and_reap_child(
    child: &mut Child,
    stdin: &mut Option<ChildStdin>,
    pgid: i32,
    wait_budget: Duration,
) -> String {
    if let Some(mut s) = stdin.take() {
        let _ = s.write_all(b"{\"op\":\"drain\"}\n").await;
        let _ = s.flush().await;
        drop(s);
    }

    let soft_budget = wait_budget.min(Duration::from_millis(250));
    if let Ok(Ok(status)) = tokio::time::timeout(soft_budget, child.wait()).await {
        return format!("drained ({status})");
    }

    terminate_pgid_best_effort(pgid, Signal::TERM);
    let term_budget = wait_budget.saturating_sub(soft_budget).max(Duration::from_millis(50));
    if let Ok(Ok(status)) = tokio::time::timeout(term_budget, child.wait()).await {
        return format!("terminated ({status})");
    }

    terminate_pgid_best_effort(pgid, Signal::KILL);
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
    "killed (SIGKILL)".to_owned()
}
