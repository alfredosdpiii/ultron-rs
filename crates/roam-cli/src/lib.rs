//! Shared CLI, private instance path resolution, symlink-ancestor trust walker, read-only inventory,
//! and local server control for Ultron Roam (`ultron roam` and `ultron-roam`).

pub mod apply;
pub mod args;
pub mod config;
pub mod control;
pub mod list;
pub mod listen;
pub mod login;
pub mod migrate;
pub mod paths;
pub mod plugin;
pub mod restore;
pub mod start;
pub mod status;
pub mod trust;

use apply::run_apply;
use args::{Command, USAGE_TEXT, parse_roam_args};
use config::run_roam_config;
use control::{RestartOptions, run_restart, run_stop};
use list::{InstanceTrustStatus, ListInventory, list_instances};
use login::{LoginMode, run_login, run_logout};
use paths::{InstancePaths, PathEnv, resolve_instance_paths, verify_paths_readonly};
use serde::Serialize;
use start::{SpawnTarget, run_server_foreground, run_start_background};
use status::{InstanceRunState, format_status_text, query_status};
use std::fmt::Write as _;

/// Structured result of invoking the shared Ultron Roam CLI entrypoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CliOutput {
    pub(crate) fn ok(stdout: String) -> Self {
        Self {
            exit_code: 0,
            stdout,
            stderr: String::new(),
        }
    }

    pub(crate) fn err(exit_code: i32, message: impl Into<String>) -> Self {
        let mut stderr = message.into();
        if !stderr.ends_with('\n') {
            stderr.push('\n');
        }
        Self {
            exit_code,
            stdout: String::new(),
            stderr,
        }
    }

    pub(crate) fn from_json<T: Serialize>(value: &T, label: &str) -> Self {
        Self::from_json_with_code(0, value, label)
    }

    pub(crate) fn from_json_with_code<T: Serialize>(exit_code: i32, value: &T, label: &str) -> Self {
        match serde_json::to_string(value) {
            Ok(mut body) => {
                body.push('\n');
                Self {
                    exit_code,
                    stdout: body,
                    stderr: String::new(),
                }
            }
            Err(err) => Self::err(1, format!("ultron-roam: failed to serialize {label}: {err}")),
        }
    }
}

/// Runs the shared Ultron Roam CLI deterministically against `env`, inferring the detached server binary
/// from `std::env::current_exe()`.
pub fn run_cli(args: &[String], env: &PathEnv) -> CliOutput {
    run_cli_with_target(args, env, None)
}

/// Runs the shared Ultron Roam CLI with an explicit `SpawnTarget` for `start` / `restart`.
///
/// Both `ultron roam` and `ultron-roam` delegate here directly so JSON and text output are byte-identical.
pub fn run_cli_with_target(args: &[String], env: &PathEnv, spawn_target: Option<&SpawnTarget>) -> CliOutput {
    let command = match parse_roam_args(args) {
        Ok(cmd) => cmd,
        Err(err) => return CliOutput::err(2, format!("ultron-roam: {err}\n{USAGE_TEXT}")),
    };

    match command {
        Command::Help => CliOutput::ok(USAGE_TEXT.to_owned()),
        Command::Login {
            selector,
            link,
            radius,
            radius_url,
            public_host,
            json,
        } => {
            let mode = if radius {
                LoginMode::Radius
            } else if link {
                LoginMode::Local
            } else {
                LoginMode::Auto
            };
            run_login(
                &selector,
                mode,
                radius_url.as_deref(),
                public_host.as_deref(),
                json,
                env,
            )
        }
        Command::Logout { selector, json } => run_logout(&selector, json, env),
        Command::Config { selector, check, json } => run_roam_config(&selector, check, json, env),
        Command::Paths { selector, json } => run_paths(&selector, json, env),
        Command::List { json } => run_list(json, env),
        Command::Plugin(plugin_cmd) => plugin::run_plugin_command(plugin_cmd, env),
        Command::Worker(worker_cmd) => status::worker::run_worker_command(worker_cmd, env),
        Command::Restore(restore_cmd) => restore::run_restore(&restore_cmd, env),
        Command::Migrate(migrate_cmd) => migrate::run_migrate(&migrate_cmd, env),
        Command::Status { selector, json } => run_status(&selector, json, env),
        Command::Apply { selector, json } => run_apply(&selector, json, env),
        Command::Server {
            selector,
            listen,
            no_open,
        } => run_server_foreground(&selector, &listen, no_open, env),
        Command::Start {
            selector,
            listen,
            no_open,
            json,
        } => {
            let resolved_target = match resolve_target(spawn_target) {
                Ok(t) => t,
                Err(msg) => return CliOutput::err(1, format!("ultron-roam: {msg}")),
            };
            run_start_background(&selector, &listen, no_open, json, env, &resolved_target)
        }
        Command::Stop {
            selector,
            wait_secs,
            json,
        } => run_stop(&selector, wait_secs, json, env),
        Command::Restart {
            selector,
            listen,
            wait_secs,
            replacing,
            no_open,
            json,
        } => {
            let resolved_target = match resolve_target(spawn_target) {
                Ok(t) => t,
                Err(msg) => return CliOutput::err(1, format!("ultron-roam: {msg}")),
            };
            let opts = RestartOptions {
                selector: &selector,
                listen: &listen,
                wait_secs,
                replacing,
                no_open,
                json,
            };
            run_restart(&opts, env, &resolved_target)
        }
    }
}

fn resolve_target(explicit: Option<&SpawnTarget>) -> Result<SpawnTarget, String> {
    match explicit {
        Some(target) => Ok(target.clone()),
        None => SpawnTarget::infer_from_current_exe(),
    }
}

fn run_paths(selector: &paths::InstanceSelector, json: bool, env: &PathEnv) -> CliOutput {
    let resolved = match resolve_instance_paths(selector, env)
        .and_then(|resolved| verify_paths_readonly(&resolved, env).map(|()| resolved))
    {
        Ok(paths) => paths,
        Err(err) => return CliOutput::err(1, format!("ultron-roam: {err}")),
    };
    if json {
        CliOutput::from_json(&resolved, "paths")
    } else {
        CliOutput::ok(format_paths_text(&resolved))
    }
}

fn run_status(selector: &paths::InstanceSelector, json: bool, env: &PathEnv) -> CliOutput {
    let resolved = match resolve_instance_paths(selector, env)
        .and_then(|resolved| verify_paths_readonly(&resolved, env).map(|()| resolved))
    {
        Ok(paths) => paths,
        Err(err) => return CliOutput::err(1, format!("ultron-roam: {err}")),
    };
    let report = match query_status(&resolved, env) {
        Ok(report) => report,
        Err(err) => return CliOutput::err(1, format!("ultron-roam: {err}")),
    };
    let exit_code = i32::from(report.state != InstanceRunState::Running);
    if json {
        CliOutput::from_json_with_code(exit_code, &report, "status")
    } else {
        CliOutput {
            exit_code,
            stdout: format_status_text(&report),
            stderr: String::new(),
        }
    }
}

fn run_list(json: bool, env: &PathEnv) -> CliOutput {
    let inventory = match list_instances(env) {
        Ok(inv) => inv,
        Err(err) => return CliOutput::err(1, format!("ultron-roam: {err}")),
    };
    if json {
        CliOutput::from_json(&inventory, "list")
    } else {
        CliOutput::ok(format_list_text(&inventory))
    }
}

fn format_paths_text(paths: &InstancePaths) -> String {
    let mut out = String::new();
    let name = paths.instance_name.as_deref().unwrap_or("portable");
    let _ = writeln!(&mut out, "instance  {name}");
    let _ = writeln!(&mut out, "config    {}", paths.config_dir.display());
    for root in &paths.plugin_roots {
        let _ = writeln!(&mut out, "plugins   {}", root.display());
    }
    let _ = writeln!(&mut out, "data      {}", paths.data_dir.display());
    let _ = writeln!(&mut out, "state     {}", paths.state_dir.display());
    let _ = writeln!(&mut out, "cache     {}", paths.cache_dir.display());
    let _ = writeln!(&mut out, "log       {}", paths.log_path.display());
    if let Some(rt) = &paths.runtime_dir {
        let _ = writeln!(&mut out, "runtime   {}", rt.display());
    }
    let _ = writeln!(&mut out, "socket    {}", paths.socket_path.display());
    if let Some(short) = &paths.short_socket_link {
        let _ = writeln!(&mut out, "short     {}", short.display());
    }
    let _ = writeln!(&mut out, "policy    {}", paths.device_policy_dir.display());
    out
}

fn format_list_text(inventory: &ListInventory) -> String {
    if inventory.instances.is_empty() {
        return "No Ultron Roam instances found.\n".to_owned();
    }
    let mut out = String::new();
    for inst in &inventory.instances {
        let trust_label = match inst.status {
            InstanceTrustStatus::Ready => "ready",
            InstanceTrustStatus::Uninitialized => "uninitialized",
            InstanceTrustStatus::Untrusted => "untrusted",
        };
        if let Some(err) = &inst.error {
            let _ = writeln!(&mut out, "{:<16} {:<14} {}", inst.name, trust_label, err);
            continue;
        }
        let runtime_label = match (inst.run_state, inst.pid, inst.port) {
            (InstanceRunState::Running, Some(pid), Some(port)) => format!("running (pid {pid}, port {port})"),
            (state, Some(pid), _) => format!("{} (pid {pid})", state.as_str()),
            (state, _, _) => state.as_str().to_owned(),
        };
        let _ = writeln!(
            &mut out,
            "{:<16} {:<14} {:<32} {}",
            inst.name,
            trust_label,
            runtime_label,
            inst.data_dir.display()
        );
    }
    out
}
