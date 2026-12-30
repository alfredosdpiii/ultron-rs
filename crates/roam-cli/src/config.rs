//! `ultron roam config [--json]` and `ultron roam config check [--json]` (online via `server.sock`,
//! offline base check when the server is stopped), strictly redacted with zero secret leakage.

use crate::CliOutput;
use crate::paths::{InstancePaths, InstanceSelector, PathEnv};
use crate::start::resolve_verified_paths;
use crate::status::block_on_local;
use roam_core::config::TrustStatus;
pub use roam_server::ConfigCommandReport;
use roam_server::{
    ConfigEnv, ConfigFileSpec, ConfigPublisher, DEFAULT_CHECK_TIMEOUT, LocalAnswer, LocalReply, LocalRequest,
    ask_socket,
};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const DEVICE_POLICY_DIR_ENV: &str = "ULTRON_ROAM_DEVICE_POLICY_DIR";
pub const DEVICE_POLICY_TRUSTED_OWNERS_ENV: &str = "ULTRON_ROAM_DEVICE_POLICY_TRUSTED_OWNERS";

const CONFIG_ASK_EXTRA: Duration = Duration::from_secs(2);

/// Builds the `ConfigEnv` for an instance, honoring hermetic device-policy injection for non-system paths
/// while strictly keeping root-only ownership on real system policy roots (`/etc/...`, `/Library/...`).
pub fn config_env_for_instance(paths: &InstancePaths, env: &PathEnv) -> ConfigEnv {
    let mut cfg = match env.var(DEVICE_POLICY_DIR_ENV).map(PathBuf::from) {
        Some(custom_root) if custom_root.is_absolute() => {
            let trusted_owners = if is_system_policy_path(&custom_root) {
                vec![0]
            } else {
                parse_trusted_owners(env.var(DEVICE_POLICY_TRUSTED_OWNERS_ENV))
            };
            ConfigEnv::with_device_policy(
                paths.config_dir.clone(),
                custom_root,
                env.uid,
                env.gid,
                env.private_group,
                trusted_owners,
            )
        }
        _ => ConfigEnv::production(paths.config_dir.clone(), env.uid, env.gid, env.private_group),
    };
    cfg.private_dirs_to_verify = vec![paths.data_dir.clone(), paths.state_dir.clone()];
    cfg
}

/// Executes `config [--json]` or `config check [--json]`.
///
/// Queries the running server over `<data>/server.sock` when alive (waiting for all registered owners
/// to ACK the latest revision on `check`), or runs an offline base check when the server is stopped.
pub fn run_roam_config(selector: &InstanceSelector, check: bool, json: bool, env: &PathEnv) -> CliOutput {
    let paths = match resolve_verified_paths(selector, env) {
        Ok(paths) => paths,
        Err(out) => return out,
    };

    let report = match query_live_config(&paths, check, env) {
        Ok(Some(report)) => report,
        Ok(None) => run_offline_config(&paths, env),
        Err(msg) => return CliOutput::err(1, format!("ultron-roam: {msg}")),
    };

    let exit_code = i32::from(!report.ok);
    if json {
        CliOutput::from_json_with_code(exit_code, &report, "config")
    } else {
        CliOutput {
            exit_code,
            stdout: format_config_text(&report),
            stderr: String::new(),
        }
    }
}

/// Queries the running server over `server.sock`; returns `Ok(None)` when no server is running.
pub fn query_live_config(
    paths: &InstancePaths,
    check: bool,
    env: &PathEnv,
) -> Result<Option<ConfigCommandReport>, String> {
    let cmd_name = if check { "config-check" } else { "config" }.to_owned();
    let sock = paths.socket_path.clone();
    let rt = paths.runtime_dir.clone();
    let max_sun = env.platform.max_sun_path_bytes();
    let timeout = DEFAULT_CHECK_TIMEOUT + CONFIG_ASK_EXTRA;

    let reply = block_on_local(async move {
        ask_socket(
            &sock,
            rt.as_deref(),
            max_sun,
            &LocalRequest::Command {
                name: cmd_name,
                args: None,
            },
            timeout,
        )
        .await
    })?;

    match reply.map_err(|err| err.to_string())? {
        LocalReply::None => Ok(None),
        LocalReply::Answered(answer) => decode_live_answer(*answer),
        LocalReply::Silent => Err(format!(
            "server at {} is silent while querying config",
            paths.data_dir.display()
        )),
        LocalReply::Unproven => Err(format!(
            "server peer credentials at {} could not be verified",
            paths.data_dir.display()
        )),
    }
}

fn decode_live_answer(answer: LocalAnswer) -> Result<Option<ConfigCommandReport>, String> {
    match answer {
        LocalAnswer::Answer { value } => serde_json::from_value::<ConfigCommandReport>(value)
            .map(Some)
            .map_err(|err| format!("invalid config report from server: {err}")),
        LocalAnswer::Stopped => Ok(None),
        LocalAnswer::Error { message, .. } => Err(message),
        other => Err(format!("unexpected server reply to config command: {other:?}")),
    }
}

/// Runs an offline base check when no server is running, marking server-only owners as unchecked.
pub fn run_offline_config(paths: &InstancePaths, env: &PathEnv) -> ConfigCommandReport {
    let cfg_env = config_env_for_instance(paths, env);
    let mut primary = ConfigFileSpec::primary_roam();
    primary.server_only_owners = vec!["plugins".to_owned()];
    ConfigPublisher::offline_check(cfg_env, vec![primary])
}

/// Formats a strictly redacted human-readable summary of a `ConfigCommandReport`.
pub fn format_config_text(report: &ConfigCommandReport) -> String {
    let mut out = String::new();
    let mode = ["offline", "online"][usize::from(report.online)];
    let status = ["error", "ok"][usize::from(report.ok)];
    let _ = writeln!(&mut out, "config    {status} ({mode}, revision {})", report.revision);
    for snap in &report.snapshots {
        let trust = ["untrusted", "trusted"][usize::from(matches!(snap.trust, TrustStatus::Trusted))];
        let _ = writeln!(&mut out, "file      {} (owner {}, {trust})", snap.name, snap.owner);
        for entry in &snap.entries {
            let lock_tag = ["", " [locked]"][usize::from(entry.locked)];
            let val_str = entry
                .shown_value
                .as_ref()
                .map_or_else(|| "(present)".to_owned(), ToString::to_string);
            let _ = writeln!(
                &mut out,
                "  {:<28} {:<14} {val_str}{lock_tag}",
                entry.pointer,
                entry.origin.layer.as_str(),
            );
        }
    }
    if !report.unchecked_owners.is_empty() {
        let _ = writeln!(&mut out, "unchecked {}", report.unchecked_owners.join(", "));
    }
    for diag in &report.diagnostics {
        let loc = diag.pointer.as_deref().or(diag.path.as_deref()).unwrap_or("/");
        let _ = writeln!(&mut out, "problem   {loc}: {}", diag.message);
    }
    out
}

fn is_system_policy_path(path: &Path) -> bool {
    path.starts_with("/etc") || path.starts_with("/Library")
}

fn parse_trusted_owners(raw: Option<&str>) -> Vec<u32> {
    let mut owners = vec![0u32];
    if let Some(text) = raw {
        for part in text.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if let Ok(uid) = part.parse::<u32>()
                && !owners.contains(&uid)
            {
                owners.push(uid);
            }
        }
    }
    owners
}
