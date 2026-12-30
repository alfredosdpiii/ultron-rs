//! `ultron-roam plugin preview|install|remove|retry` CLI subcommands and online/offline dispatch.

use crate::CliOutput;
use crate::paths::{InstancePaths, InstanceSelector, PathEnv};
use crate::start::resolve_verified_paths;
use crate::status::block_on_local;
use roam_core::source::DevicePluginPolicy;
use roam_server::sources::{InstallReport, PreviewReport, RemoveReport, SourceManager};
use roam_server::{LocalAnswer, LocalReply, LocalRequest, ask_socket};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::io::{self, IsTerminal, Write};
use std::time::Duration;

const SOURCE_SOCKET_TIMEOUT: Duration = Duration::from_secs(30);

pub fn build_source_manager(paths: &InstancePaths, env: &PathEnv) -> SourceManager {
    let policy_path = paths.data_dir.join("sources").join("policy.json");
    let policy = std::fs::read_to_string(&policy_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<DevicePluginPolicy>(&raw).ok())
        .unwrap_or_else(DevicePluginPolicy::default_with_base);
    let default_registry = env
        .var("ULTRON_ROAM_NPM_REGISTRY")
        .map(ToOwned::to_owned)
        .or_else(|| std::env::var("ULTRON_ROAM_NPM_REGISTRY").ok());
    SourceManager::new(&paths.data_dir, policy).with_default_registry(default_registry)
}

/// Executes a `plugin.*` command against the live server when running, or directly against the
/// instance's local `SourceManager` when stopped.
pub fn dispatch_source_command(
    selector: &InstanceSelector,
    env: &PathEnv,
    cmd_name: &str,
    args: Value,
) -> Result<Value, (String, String)> {
    let paths =
        resolve_verified_paths(selector, env).map_err(|out| ("path_error".to_owned(), out.stderr.trim().to_owned()))?;

    if let Some(res) = try_live_socket(&paths, env, cmd_name, &args) {
        return res;
    }

    let manager = build_source_manager(&paths, env);
    let local_name = cmd_name.to_owned();
    let answer = block_on_local(async move { manager.handle_local_command(&local_name, Some(&args)).await })
        .map_err(|e| ("runtime_error".to_owned(), e))?;
    decode_answer(answer)
}

fn try_live_socket(
    paths: &InstancePaths,
    env: &PathEnv,
    cmd_name: &str,
    args: &Value,
) -> Option<Result<Value, (String, String)>> {
    let sock = paths.socket_path.clone();
    let rt = paths.runtime_dir.clone();
    let max_sun = env.platform.max_sun_path_bytes();
    let req = LocalRequest::Command {
        name: cmd_name.to_owned(),
        args: Some(args.clone()),
    };
    let live =
        block_on_local(async move { ask_socket(&sock, rt.as_deref(), max_sun, &req, SOURCE_SOCKET_TIMEOUT).await });
    let Ok(Ok(LocalReply::Answered(answer))) = live else {
        return None;
    };
    (!matches!(*answer, LocalAnswer::Stopped)).then(|| decode_answer(*answer))
}

fn decode_answer(answer: LocalAnswer) -> Result<Value, (String, String)> {
    match answer {
        LocalAnswer::Answer { value } => Ok(value),
        LocalAnswer::Error { code, message } => Err((code, message)),
        other => Err(("unexpected_reply".to_owned(), format!("unexpected reply: {other:?}"))),
    }
}

pub fn format_command_error(cmd: &str, code: &str, message: &str, json_mode: bool) -> CliOutput {
    if json_mode {
        CliOutput::from_json_with_code(1, &json!({ "ok": false, "code": code, "error": message }), cmd)
    } else {
        CliOutput::err(1, format!("ultron-roam: {message}"))
    }
}

fn run_typed_source_action<T: DeserializeOwned>(
    cmd_label: &str,
    rpc_name: &str,
    source: &str,
    selector: &InstanceSelector,
    json_mode: bool,
    env: &PathEnv,
    render: impl FnOnce(T) -> CliOutput,
) -> CliOutput {
    let args = json!({ "source": source, "baseDir": env.cwd.to_string_lossy() });
    let val = match dispatch_source_command(selector, env, rpc_name, args) {
        Ok(v) => v,
        Err((code, msg)) => return format_command_error(cmd_label, &code, &msg, json_mode),
    };
    if json_mode {
        let ok = val.get("ok").and_then(Value::as_bool).unwrap_or(true);
        return CliOutput::from_json_with_code(i32::from(!ok), &val, cmd_label);
    }
    match serde_json::from_value::<T>(val) {
        Ok(report) => render(report),
        Err(e) => CliOutput::err(1, format!("ultron-roam: invalid {cmd_label} report: {e}")),
    }
}

pub fn run_plugin_preview(source: &str, selector: &InstanceSelector, json_mode: bool, env: &PathEnv) -> CliOutput {
    run_typed_source_action::<PreviewReport>(
        "plugin preview",
        "plugin.preview",
        source,
        selector,
        json_mode,
        env,
        |report| {
            let plugins: Vec<&str> = report.plugins.iter().map(|p| p.name.as_str()).collect();
            let status = if report.policy_admitted { "admitted" } else { "refused" };
            CliOutput {
                exit_code: i32::from(!report.ok),
                stdout: format!(
                    "preview   {} ({})\nversion   {}\ndigest    {}\nplugins   {}\npolicy    {}\n",
                    report.key,
                    status,
                    report.resolved_version,
                    report.content_digest,
                    plugins.join(", "),
                    report.policy_reason.as_deref().unwrap_or("allowed"),
                ),
                stderr: String::new(),
            }
        },
    )
}

pub fn confirm_interactive_consent(preview_text: &str) -> Result<(), (&'static str, &'static str)> {
    if !io::stdin().is_terminal() {
        return Err(("not_interactive", "not interactive: add --yes"));
    }
    let mut stdout = io::stdout();
    if write!(stdout, "{preview_text}Install? [y/N] ").is_err() || stdout.flush().is_err() {
        return Err(("cancelled", "install cancelled (stdout unavailable)"));
    }
    let mut line = String::new();
    let accepted =
        io::stdin().read_line(&mut line).is_ok() && matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes");
    if accepted {
        Ok(())
    } else {
        Err(("cancelled", "install cancelled by user"))
    }
}

pub fn run_plugin_install(
    source: &str,
    yes: bool,
    selector: &InstanceSelector,
    json_mode: bool,
    env: &PathEnv,
) -> CliOutput {
    if !yes {
        if !io::stdin().is_terminal() {
            return format_command_error(
                "plugin install",
                "not_interactive",
                "not interactive: add --yes",
                json_mode,
            );
        }
        let preview_out = run_plugin_preview(source, selector, false, env);
        if preview_out.exit_code != 0 {
            return preview_out;
        }
        if let Err((code, msg)) = confirm_interactive_consent(&preview_out.stdout) {
            return format_command_error("plugin install", code, msg, json_mode);
        }
    }

    run_typed_source_action::<InstallReport>(
        "plugin install",
        "plugin.install",
        source,
        selector,
        json_mode,
        env,
        |report| {
            CliOutput::ok(format!(
                "installed {} (version {}, {} plugin(s))\n",
                report.record.key,
                report.record.resolved_version.as_deref().unwrap_or("unknown"),
                report.record.plugins.len(),
            ))
        },
    )
}

pub fn run_plugin_remove(source: &str, selector: &InstanceSelector, json_mode: bool, env: &PathEnv) -> CliOutput {
    run_typed_source_action::<RemoveReport>(
        "plugin remove",
        "plugin.remove",
        source,
        selector,
        json_mode,
        env,
        |report| CliOutput::ok(format!("removed {}\n", report.key)),
    )
}

pub fn run_plugin_retry(source: &str, selector: &InstanceSelector, json_mode: bool, env: &PathEnv) -> CliOutput {
    run_typed_source_action::<InstallReport>(
        "plugin retry",
        "plugin.retry",
        source,
        selector,
        json_mode,
        env,
        |report| {
            CliOutput::ok(format!(
                "retried {} (version {})\n",
                report.record.key,
                report.record.resolved_version.as_deref().unwrap_or("unknown"),
            ))
        },
    )
}
