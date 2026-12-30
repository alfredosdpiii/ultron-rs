//! `ultron-roam plugin sources|check-updates|update` CLI subcommands.

use crate::CliOutput;
use crate::paths::{InstanceSelector, PathEnv};
use crate::plugin::install::{dispatch_source_command, format_command_error};
use roam_core::source::SourceState;
use roam_server::sources::{SourcesListReport, UpdateCheckEntry, UpdateReport};
use serde_json::json;
use std::fmt::Write as _;

pub fn run_plugin_sources(selector: &InstanceSelector, json_mode: bool, env: &PathEnv) -> CliOutput {
    match dispatch_source_command(selector, env, "plugin.sources", json!({})) {
        Ok(val) => {
            if json_mode {
                return CliOutput::from_json(&val, "plugin sources");
            }
            match serde_json::from_value::<SourcesListReport>(val) {
                Ok(report) => format_sources_text(&report),
                Err(e) => CliOutput::err(1, format!("ultron-roam: invalid sources report: {e}")),
            }
        }
        Err((code, msg)) => format_command_error("plugin sources", &code, &msg, json_mode),
    }
}

fn format_sources_text(report: &SourcesListReport) -> CliOutput {
    if report.sources.is_empty() {
        return CliOutput::ok("no plugin sources installed\n".to_owned());
    }
    let mut out = String::new();
    for src in &report.sources {
        let state = match &src.state {
            SourceState::Active => "active".to_owned(),
            SourceState::Staging => "staging".to_owned(),
            SourceState::Failed { reason } => format!("failed ({reason})"),
            SourceState::Removed => "removed".to_owned(),
        };
        let ver = src.resolved_version.as_deref().unwrap_or("-");
        let _ = writeln!(&mut out, "{:<40} {:<16} {state}", src.key, ver);
    }
    CliOutput::ok(out)
}

pub fn run_plugin_check_updates(
    source: Option<&str>,
    selector: &InstanceSelector,
    json_mode: bool,
    env: &PathEnv,
) -> CliOutput {
    let args = json!({
        "source": source,
        "baseDir": env.cwd.to_string_lossy(),
    });
    match dispatch_source_command(selector, env, "plugin.check-updates", args) {
        Ok(val) => {
            if json_mode {
                return CliOutput::from_json(&val, "plugin check-updates");
            }
            match serde_json::from_value::<Vec<UpdateCheckEntry>>(val) {
                Ok(entries) => format_check_updates_text(&entries),
                Err(e) => CliOutput::err(1, format!("ultron-roam: invalid check-updates report: {e}")),
            }
        }
        Err((code, msg)) => format_command_error("plugin check-updates", &code, &msg, json_mode),
    }
}

fn format_check_updates_text(entries: &[UpdateCheckEntry]) -> CliOutput {
    if entries.is_empty() {
        return CliOutput::ok("no sources to check\n".to_owned());
    }
    let mut out = String::new();
    for item in entries {
        let status = if let Some(err) = &item.error {
            format!("error ({err})")
        } else if item.update_available {
            format!(
                "update {} -> {}",
                item.current_version.as_deref().unwrap_or("-"),
                item.latest_version.as_deref().unwrap_or("-"),
            )
        } else {
            format!("up-to-date ({})", item.current_version.as_deref().unwrap_or("-"))
        };
        let _ = writeln!(&mut out, "{:<40} {status}", item.key);
    }
    CliOutput::ok(out)
}

pub fn run_plugin_update(
    source: Option<&str>,
    selector: &InstanceSelector,
    json_mode: bool,
    env: &PathEnv,
) -> CliOutput {
    let args = json!({
        "source": source,
        "baseDir": env.cwd.to_string_lossy(),
    });
    match dispatch_source_command(selector, env, "plugin.update", args) {
        Ok(val) => {
            if json_mode {
                let ok = val.get("ok").and_then(serde_json::Value::as_bool).unwrap_or(true);
                return CliOutput::from_json_with_code(i32::from(!ok), &val, "plugin update");
            }
            match serde_json::from_value::<UpdateReport>(val) {
                Ok(report) => {
                    let code = i32::from(!report.ok);
                    CliOutput {
                        exit_code: code,
                        stdout: format!(
                            "updated: {}, unchanged: {}, failed: {}\n",
                            report.updated.len(),
                            report.unchanged.len(),
                            report.failed.len(),
                        ),
                        stderr: String::new(),
                    }
                }
                Err(e) => CliOutput::err(1, format!("ultron-roam: invalid update report: {e}")),
            }
        }
        Err((code, msg)) => format_command_error("plugin update", &code, &msg, json_mode),
    }
}
