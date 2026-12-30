//! Work-gated `bash` coding tool with host secret environment filtering, bounded pipe
//! backpressure & truncation, hard timeouts, sandbox launch, process-group cancellation,
//! and monotonic dispatch-overhead span accounting.

use super::fs_tools::floor_char_boundary;
use super::gate::{AuthorizedWorkTarget, ToolDispatchError};
use super::{CodingToolLimits, ToolProgressEvent};
use crate::machine::process::{ProcessRegistry, kill_process_group_safe};
use crate::machine::{MachineLeaseId, SandboxAdapter};
use sandbox::settings::Mode as SandboxMode;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::sync::{broadcast, watch};

pub const DEFAULT_BASH_TIMEOUT_MS: u64 = 30_000;
const PIPE_CHUNK_BYTES: usize = 8192;

const ALLOWED_INHERITED_ENV_KEYS: &[&str] = &[
    "PATH", "LANG", "LC_ALL", "LC_CTYPE", "TERM", "TZ", "USER", "LOGNAME", "SHELL",
];

const SECRET_ENV_SUBSTRINGS: &[&str] = &[
    "SECRET",
    "TOKEN",
    "API_KEY",
    "APIKEY",
    "PRIVATE_KEY",
    "PASSWORD",
    "PASSWD",
    "CREDENTIAL",
    "AUTH",
    "COOKIE",
    "BEARER",
    "DATABASE_URL",
    "CONNECTION_STRING",
    "SESSION_ID",
    "OPENAI_",
    "ANTHROPIC_",
    "GEMINI_",
    "GITHUB_",
    "GH_",
    "AWS_",
    "GCP_",
    "AZURE_",
    "STRIPE_",
    "NPM_TOKEN",
    "CARGO_REGISTRY_TOKEN",
    "ULTRON_SECRET",
    "ROAM_SECRET",
];

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BashToolInput {
    pub command: String,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub max_bytes: Option<usize>,
    #[serde(default)]
    pub max_lines: Option<usize>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub sandbox_mode: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BashTiming {
    pub total_ms: f64,
    pub child_ms: f64,
    pub overhead_ms: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BashOutputCard {
    pub kind: String,
    pub command: String,
    pub cwd: String,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
    pub timed_out: bool,
    pub cancelled: bool,
    pub sandbox_mode: String,
    pub total_stdout_bytes: usize,
    pub total_stderr_bytes: usize,
    pub timing: BashTiming,
}

pub fn is_secret_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    SECRET_ENV_SUBSTRINGS.iter().any(|needle| upper.contains(needle))
}

/// Builds a strictly filtered child environment: only safe locale/path variables are inherited
/// from the host, `HOME` is scoped to `work_root`, and any secret-like key is scrubbed.
pub fn build_filtered_env(work_root: &Path, extra: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for key in ALLOWED_INHERITED_ENV_KEYS {
        if let Ok(val) = std::env::var(key)
            && !is_secret_env_key(key)
        {
            env.insert((*key).to_owned(), val);
        }
    }
    env.entry("PATH".to_owned())
        .or_insert_with(|| "/usr/local/bin:/usr/bin:/bin".to_owned());
    env.entry("TERM".to_owned())
        .or_insert_with(|| "xterm-256color".to_owned());
    env.insert("HOME".to_owned(), work_root.to_string_lossy().into_owned());

    for (key, val) in extra {
        if !key.is_empty() && !is_secret_env_key(key) {
            env.insert(key.clone(), val.clone());
        }
    }
    env
}

pub struct BashExecContext<'a> {
    pub call_id: &'a str,
    pub session_id: &'a str,
    pub limits: CodingToolLimits,
    pub process_registry: &'a ProcessRegistry,
    pub progress_tx: &'a broadcast::Sender<ToolProgressEvent>,
    pub force_sandbox_unavailable: bool,
}

pub async fn execute_bash(
    target: &AuthorizedWorkTarget,
    input: &BashToolInput,
    ctx: BashExecContext<'_>,
    mut cancel_rx: watch::Receiver<bool>,
    mut revoke_rx: watch::Receiver<bool>,
) -> Result<BashOutputCard, ToolDispatchError> {
    let dispatch_start = Instant::now();
    if input.command.trim().is_empty() {
        return Err(ToolDispatchError::InvalidRequest {
            message: "bash requires a non-empty `command`".to_owned(),
        });
    }
    if *cancel_rx.borrow() || *revoke_rx.borrow() {
        return Err(ToolDispatchError::Cancelled {
            message: "bash call cancelled or work grant revoked before launch".to_owned(),
        });
    }

    let mode = resolve_sandbox_mode(target.sandbox_mode, input.sandbox_mode.as_deref())?;
    let adapter =
        SandboxAdapter::new(mode, target.work_root.clone()).with_force_unavailable(ctx.force_sandbox_unavailable);
    let env = build_filtered_env(&target.work_root, &input.env);
    let args = vec!["-c".to_owned(), input.command.clone()];
    let (mut cmd, sandbox_status) = adapter
        .build_command("/bin/sh", &args, &target.resolved_path, &env)
        .map_err(|err| ToolDispatchError::SandboxUnavailable {
            message: err.to_string(),
        })?;

    cmd.env_clear()
        .envs(&env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);

    let child_start = Instant::now();
    let mut child = cmd.spawn().map_err(|err| ToolDispatchError::Io {
        message: format!("spawn bash command failed: {err}"),
    })?;

    let lease_key = MachineLeaseId(target.grant_id.clone());
    let pgid = child.id().and_then(|id| i32::try_from(id).ok());
    if let Some(pg) = pgid {
        ctx.process_registry.register(&lease_key, pg);
    }

    let max_bytes = input
        .max_bytes
        .unwrap_or(ctx.limits.max_bytes)
        .min(ctx.limits.max_bytes)
        .max(1);
    let max_lines = input
        .max_lines
        .unwrap_or(ctx.limits.max_lines)
        .min(ctx.limits.max_lines)
        .max(1);
    let timeout = Duration::from_millis(input.timeout_ms.unwrap_or(DEFAULT_BASH_TIMEOUT_MS).max(1));

    let out_pipe = child.stdout.take();
    let err_pipe = child.stderr.take();
    let out_task = spawn_pipe_drainer(
        out_pipe,
        max_bytes,
        ctx.call_id,
        ctx.session_id,
        "stdout",
        ctx.progress_tx,
    );
    let err_task = spawn_pipe_drainer(
        err_pipe,
        max_bytes,
        ctx.call_id,
        ctx.session_id,
        "stderr",
        ctx.progress_tx,
    );

    let branch = race_child(&mut child, timeout, &mut cancel_rx, &mut revoke_rx).await;
    let child_end = Instant::now();

    let (exit_code, timed_out, cancelled) = finalize_child(&mut child, pgid, branch).await?;
    if let Some(pg) = pgid {
        ctx.process_registry.unregister(&lease_key, pg);
    }

    let out_res = out_task.await.unwrap_or_default();
    let err_res = err_task.await.unwrap_or_default();
    let (stdout, stdout_line_trunc) = truncate_lines(&out_res.text, max_lines);
    let (stderr, stderr_line_trunc) = truncate_lines(&err_res.text, max_lines);

    let dispatch_end = Instant::now();
    let total_ms = dispatch_end.duration_since(dispatch_start).as_secs_f64() * 1000.0;
    let child_ms = child_end.duration_since(child_start).as_secs_f64() * 1000.0;
    let overhead_ms = (total_ms - child_ms).max(0.0);

    Ok(BashOutputCard {
        kind: "bash".to_owned(),
        command: input.command.clone(),
        cwd: target.resolved_path.to_string_lossy().into_owned(),
        exit_code,
        stdout,
        stderr,
        truncated: out_res.truncated || err_res.truncated || stdout_line_trunc || stderr_line_trunc,
        timed_out,
        cancelled,
        sandbox_mode: sandbox_status.label(),
        total_stdout_bytes: out_res.total_bytes,
        total_stderr_bytes: err_res.total_bytes,
        timing: BashTiming {
            total_ms,
            child_ms,
            overhead_ms,
        },
    })
}

fn resolve_sandbox_mode(grant_mode: SandboxMode, requested: Option<&str>) -> Result<SandboxMode, ToolDispatchError> {
    let Some(raw) = requested else {
        return Ok(grant_mode);
    };
    let parsed = match raw {
        "off" => SandboxMode::Off,
        "auto" => SandboxMode::Auto,
        "required" => SandboxMode::Required,
        other => {
            return Err(ToolDispatchError::InvalidRequest {
                message: format!("unknown sandboxMode `{other}`; expected off|auto|required"),
            });
        }
    };
    if grant_mode == SandboxMode::Required && parsed != SandboxMode::Required {
        return Err(ToolDispatchError::MachineAccessDenied {
            tool: "bash".to_owned(),
            message: "work grant requires sandboxed execution; cannot downgrade sandboxMode".to_owned(),
        });
    }
    Ok(parsed)
}

enum ChildBranch {
    Exited(std::io::Result<std::process::ExitStatus>),
    TimedOut,
    Cancelled,
}

async fn race_child(
    child: &mut tokio::process::Child,
    timeout: Duration,
    cancel_rx: &mut watch::Receiver<bool>,
    revoke_rx: &mut watch::Receiver<bool>,
) -> ChildBranch {
    tokio::select! {
        res = child.wait() => ChildBranch::Exited(res),
        () = tokio::time::sleep(timeout) => ChildBranch::TimedOut,
        () = wait_signal(cancel_rx) => ChildBranch::Cancelled,
        () = wait_signal(revoke_rx) => ChildBranch::Cancelled,
    }
}

async fn finalize_child(
    child: &mut tokio::process::Child,
    pgid: Option<i32>,
    branch: ChildBranch,
) -> Result<(i32, bool, bool), ToolDispatchError> {
    match branch {
        ChildBranch::Exited(Ok(status)) => Ok((status.code().unwrap_or(-1), false, false)),
        ChildBranch::Exited(Err(err)) => Err(ToolDispatchError::Io {
            message: format!("wait on bash child failed: {err}"),
        }),
        ChildBranch::TimedOut => {
            kill_child_tree(child, pgid).await;
            Ok((-1, true, false))
        }
        ChildBranch::Cancelled => {
            kill_child_tree(child, pgid).await;
            Ok((-1, false, true))
        }
    }
}

async fn kill_child_tree(child: &mut tokio::process::Child, pgid: Option<i32>) {
    if let Some(pg) = pgid {
        kill_process_group_safe(pg);
    }
    let _kill = child.kill().await;
    let _wait = child.wait().await;
}

async fn wait_signal(rx: &mut watch::Receiver<bool>) {
    while !*rx.borrow() {
        if rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

#[derive(Default)]
struct PipeDrainResult {
    text: String,
    total_bytes: usize,
    truncated: bool,
}

fn spawn_pipe_drainer<R: tokio::io::AsyncRead + Unpin + Send + 'static>(
    pipe: Option<R>,
    max_bytes: usize,
    call_id: &str,
    session_id: &str,
    stream: &'static str,
    progress_tx: &broadcast::Sender<ToolProgressEvent>,
) -> tokio::task::JoinHandle<PipeDrainResult> {
    let call_id = call_id.to_owned();
    let session_id = session_id.to_owned();
    let tx = progress_tx.clone();
    tokio::spawn(async move {
        let Some(mut reader) = pipe else {
            return PipeDrainResult::default();
        };
        let mut retained = Vec::with_capacity(max_bytes.min(PIPE_CHUNK_BYTES));
        let mut total_bytes = 0usize;
        let mut truncated = false;
        let mut buf = [0u8; PIPE_CHUNK_BYTES];
        loop {
            match reader.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    total_bytes += n;
                    let chunk = &buf[..n];
                    if retained.len() < max_bytes {
                        let take = (max_bytes - retained.len()).min(n);
                        retained.extend_from_slice(&chunk[..take]);
                        if take < n {
                            truncated = true;
                        }
                        let preview = String::from_utf8_lossy(&chunk[..take]).into_owned();
                        if !preview.is_empty() {
                            let _sent = tx.send(ToolProgressEvent {
                                session_id: session_id.clone(),
                                call_id: call_id.clone(),
                                tool: "bash".to_owned(),
                                stream: stream.to_owned(),
                                chunk: preview,
                                total_bytes,
                            });
                        }
                    } else {
                        truncated = true;
                    }
                }
            }
        }
        let lossy = String::from_utf8_lossy(&retained);
        let safe_end = floor_char_boundary(&lossy, lossy.len());
        PipeDrainResult {
            text: lossy[..safe_end].to_owned(),
            total_bytes,
            truncated,
        }
    })
}

fn truncate_lines(text: &str, max_lines: usize) -> (String, bool) {
    let mut out = String::new();
    for (count, line) in text.split_inclusive('\n').enumerate() {
        if count >= max_lines {
            return (out, true);
        }
        out.push_str(line);
    }
    (out, false)
}
