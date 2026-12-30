//! Local socket `ultron-roam apply [--json]` command.

use crate::CliOutput;
use crate::paths::{InstanceSelector, PathEnv};
use crate::start::resolve_verified_paths;
use crate::status::block_on_local;
use roam_server::{ASK_TIMEOUT, ApplyOutcome, LocalAnswer, LocalReply, LocalRequest, ask_socket};
use std::fmt::Write as _;

pub fn run_apply(selector: &InstanceSelector, json: bool, env: &PathEnv) -> CliOutput {
    let paths = match resolve_verified_paths(selector, env) {
        Ok(paths) => paths,
        Err(out) => return out,
    };
    let sock = paths.socket_path;
    let rt = paths.runtime_dir;
    let max_sun = env.platform.max_sun_path_bytes();
    let req = LocalRequest::Command {
        name: "apply".to_owned(),
        args: None,
    };
    let reply = match block_on_local(async move { ask_socket(&sock, rt.as_deref(), max_sun, &req, ASK_TIMEOUT).await })
    {
        Ok(Ok(reply)) => reply,
        Ok(Err(err)) => return CliOutput::err(1, format!("ultron-roam apply: {err}")),
        Err(err) => return CliOutput::err(1, format!("ultron-roam apply: {err}")),
    };

    match reply {
        LocalReply::Answered(ans) => match *ans {
            LocalAnswer::Answer { value } => render_apply_answer(value, json),
            LocalAnswer::Error { code, message } => {
                if json {
                    CliOutput::from_json_with_code(
                        1,
                        &serde_json::json!({ "ok": false, "code": code, "error": message }),
                        "apply",
                    )
                } else {
                    CliOutput::err(1, format!("ultron-roam apply ({code}): {message}"))
                }
            }
            LocalAnswer::Stopped => CliOutput::err(1, "ultron-roam apply: server is not running".to_owned()),
            other => CliOutput::err(1, format!("ultron-roam apply: unexpected server response ({other:?})")),
        },
        LocalReply::None => CliOutput::err(1, "ultron-roam apply: server is not running".to_owned()),
        LocalReply::Silent => CliOutput::err(1, "ultron-roam apply: timed out waiting for server".to_owned()),
        LocalReply::Unproven => CliOutput::err(
            1,
            "ultron-roam apply: server socket peer could not be verified".to_owned(),
        ),
    }
}

fn render_apply_answer(value: serde_json::Value, json: bool) -> CliOutput {
    if json {
        return CliOutput::from_json(&value, "apply");
    }
    let Ok(outcome) = serde_json::from_value::<ApplyOutcome>(value.clone()) else {
        return CliOutput::ok(format!("{value}\n"));
    };
    let mut out = String::new();
    let _ = writeln!(
        &mut out,
        "status      {}\ngeneration  {} (pid {})",
        outcome.status, outcome.generation_id, outcome.server_pid
    );
    if !outcome.affected_plugins.is_empty() {
        let _ = writeln!(&mut out, "reloaded    {}", outcome.affected_plugins.join(", "));
    }
    if !outcome.restart_needed.is_empty() {
        let _ = writeln!(&mut out, "restart     {}", outcome.restart_needed.join(", "));
    }
    CliOutput::ok(out)
}
