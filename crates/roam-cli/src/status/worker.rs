//! CLI `worker` subcommand (`status`, `retry`, `stop --wait <secs>`) backed by the server local socket.

use crate::CliOutput;
use crate::args::{ArgsError, DEFAULT_WAIT_SECS, MIN_WAIT_SECS};
use crate::paths::{InstanceSelector, PathEnv};
use crate::start::resolve_verified_paths;
use crate::status::block_on_local;
use roam_core::PiName;
use roam_server::{ASK_TIMEOUT, LocalAnswer, LocalReply, LocalRequest, WorkerStatusEntry, ask_socket};
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
pub enum WorkerAction {
    Status,
    Stop { session_id: Option<String>, wait_secs: f64 },
    Retry { session_id: String, gen_id: u64 },
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkerCommand {
    pub selector: InstanceSelector,
    pub action: WorkerAction,
    pub json: bool,
}

pub fn parse_worker_args(args: &[String]) -> Result<WorkerCommand, ArgsError> {
    if args.is_empty() {
        return Err(ArgsError::MissingCommand);
    }
    let sub = args[0].as_str();
    let mut pi: Option<String> = None;
    let mut dir: Option<String> = None;
    let mut wait: Option<String> = None;
    let mut gen_id: u64 = 1;
    let mut json_flag = false;
    let mut positional: Vec<String> = Vec::new();

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => json_flag = true,
            "--pi" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err(ArgsError::MissingFlagValue("--pi"));
                };
                if pi.replace(val.clone()).is_some() {
                    return Err(ArgsError::DuplicateFlag("--pi"));
                }
            }
            "--dir" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err(ArgsError::MissingFlagValue("--dir"));
                };
                if dir.replace(val.clone()).is_some() {
                    return Err(ArgsError::DuplicateFlag("--dir"));
                }
            }
            "--wait" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err(ArgsError::MissingFlagValue("--wait"));
                };
                if wait.replace(val.clone()).is_some() {
                    return Err(ArgsError::DuplicateFlag("--wait"));
                }
            }
            "--gen" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Err(ArgsError::MissingFlagValue("--gen"));
                };
                gen_id = val.parse::<u64>().map_err(|_| ArgsError::UnknownFlag(val.clone()))?;
            }
            other if other.starts_with('-') => return Err(ArgsError::UnknownFlag(other.to_owned())),
            other => positional.push(other.to_owned()),
        }
        i += 1;
    }

    let selector = match (pi, dir) {
        (Some(_), Some(_)) => return Err(ArgsError::ConflictingSelectors),
        (None, None) => InstanceSelector::Default,
        (Some(raw), None) => {
            let name = PiName::from_str(&raw).map_err(|source| ArgsError::InvalidPiName { raw, source })?;
            InstanceSelector::Named(name)
        }
        (None, Some(raw)) => {
            if raw.is_empty() {
                return Err(ArgsError::EmptyDir);
            }
            InstanceSelector::PortableDir(PathBuf::from(raw))
        }
    };

    let action = match sub {
        "status" => WorkerAction::Status,
        "stop" => {
            let wait_secs = match wait {
                Some(ref raw) => {
                    let secs = raw.parse::<f64>().map_err(|_| ArgsError::InvalidWait(raw.clone()))?;
                    if !secs.is_finite() || secs < MIN_WAIT_SECS {
                        return Err(ArgsError::InvalidWait(raw.clone()));
                    }
                    secs
                }
                None => DEFAULT_WAIT_SECS,
            };
            WorkerAction::Stop {
                session_id: positional.into_iter().next(),
                wait_secs,
            }
        }
        "retry" => {
            let Some(session_id) = positional.into_iter().next() else {
                return Err(ArgsError::MissingFlagValue("<session-id>"));
            };
            WorkerAction::Retry { session_id, gen_id }
        }
        other => return Err(ArgsError::UnknownCommand(format!("worker {other}"))),
    };

    Ok(WorkerCommand {
        selector,
        action,
        json: json_flag,
    })
}

pub fn run_worker_command(cmd: WorkerCommand, env: &PathEnv) -> CliOutput {
    let paths = match resolve_verified_paths(&cmd.selector, env) {
        Ok(paths) => paths,
        Err(out) => return out,
    };

    let (rpc_name, rpc_args, timeout) = match &cmd.action {
        WorkerAction::Status => ("workers.status", None, ASK_TIMEOUT),
        WorkerAction::Stop { session_id, wait_secs } => (
            "workers.stop",
            Some(json!({ "sessionId": session_id, "waitSecs": wait_secs })),
            Duration::from_secs_f64((wait_secs + 3.0).clamp(3.0, 65.0)),
        ),
        WorkerAction::Retry { session_id, gen_id } => (
            "workers.retry",
            Some(json!({ "sessionId": session_id, "genId": gen_id })),
            Duration::from_secs(10),
        ),
    };

    let socket_path = paths.socket_path;
    let runtime_dir = paths.runtime_dir;
    let max_sun = env.platform.max_sun_path_bytes();
    let req = LocalRequest::Command {
        name: rpc_name.to_owned(),
        args: rpc_args,
    };

    let reply =
        match block_on_local(
            async move { ask_socket(&socket_path, runtime_dir.as_deref(), max_sun, &req, timeout).await },
        ) {
            Ok(Ok(r)) => r,
            Ok(Err(err)) => return CliOutput::err(1, format!("ultron-roam: {err}")),
            Err(err) => return CliOutput::err(1, format!("ultron-roam: {err}")),
        };

    match reply {
        LocalReply::Answered(ans) => match *ans {
            LocalAnswer::Answer { value } => format_worker_answer(&cmd.action, &value, cmd.json),
            LocalAnswer::Error { code, message } => {
                if cmd.json {
                    CliOutput::from_json_with_code(
                        1,
                        &json!({ "ok": false, "error": code, "message": message }),
                        "worker error",
                    )
                } else {
                    CliOutput::err(1, format!("ultron-roam worker: {code}: {message}"))
                }
            }
            other => CliOutput::err(1, format!("ultron-roam worker: unexpected reply {other:?}")),
        },
        LocalReply::None => CliOutput::err(1, "ultron-roam worker: server is not running".to_owned()),
        LocalReply::Silent => CliOutput::err(1, "ultron-roam worker: server did not answer".to_owned()),
        LocalReply::Unproven => CliOutput::err(1, "ultron-roam worker: peer credentials unproven".to_owned()),
    }
}

fn format_worker_answer(action: &WorkerAction, value: &Value, as_json: bool) -> CliOutput {
    if as_json {
        return CliOutput::from_json(value, "worker result");
    }
    match action {
        WorkerAction::Status => {
            let workers: Vec<WorkerStatusEntry> = value
                .get("workers")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            if workers.is_empty() {
                return CliOutput::ok("no session workers\n".to_owned());
            }
            let mut out = String::new();
            for w in &workers {
                let pid = w.pid.map_or_else(|| "-".to_owned(), |p| p.to_string());
                let epoch = w.epoch.map_or_else(|| "-".to_owned(), |e| e.to_string());
                let reason = w.reason.as_deref().map_or_else(String::new, |r| format!(" reason={r}"));
                let _ = writeln!(
                    &mut out,
                    "{} state={} pid={} epoch={}{}",
                    w.session_id, w.state, pid, epoch, reason
                );
            }
            CliOutput::ok(out)
        }
        WorkerAction::Stop { .. } => CliOutput::ok(format!("{value}\n")),
        WorkerAction::Retry { .. } => CliOutput::ok(format!("{value}\n")),
    }
}
