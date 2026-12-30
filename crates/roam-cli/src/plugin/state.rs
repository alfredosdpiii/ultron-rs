//! `ultron-roam plugin list|on|off` CLI subcommands.

use crate::CliOutput;
use crate::paths::{InstanceSelector, PathEnv};
use crate::plugin::install::{dispatch_source_command, format_command_error};
use roam_core::source::SelectionVerdict;
use roam_server::sources::{PluginsListReport, SwitchReport};
use serde_json::json;
use std::fmt::Write as _;

pub fn run_plugin_list(selector: &InstanceSelector, json_mode: bool, env: &PathEnv) -> CliOutput {
    match dispatch_source_command(selector, env, "plugin.list", json!({})) {
        Ok(val) => {
            if json_mode {
                return CliOutput::from_json(&val, "plugin list");
            }
            match serde_json::from_value::<PluginsListReport>(val) {
                Ok(report) => format_plugin_list_text(&report),
                Err(e) => CliOutput::err(1, format!("ultron-roam: invalid plugin list report: {e}")),
            }
        }
        Err((code, msg)) => format_command_error("plugin list", &code, &msg, json_mode),
    }
}

fn format_plugin_list_text(report: &PluginsListReport) -> CliOutput {
    if report.plugins.is_empty() {
        return CliOutput::ok("no plugins discovered\n".to_owned());
    }
    let mut out = String::new();
    for row in &report.plugins {
        let verdict = format_verdict(&row.verdict);
        let _ = writeln!(
            &mut out,
            "{:<28} {:<12} {:<24} {}",
            row.name, row.version, verdict, row.source_key
        );
    }
    CliOutput::ok(out)
}

fn format_verdict(verdict: &SelectionVerdict) -> String {
    match verdict {
        SelectionVerdict::Chosen => "active".to_owned(),
        SelectionVerdict::Shadowed { by } => format!("shadowed({by})"),
        SelectionVerdict::PolicyRefused { reason } => format!("policy-refused({reason})"),
        SelectionVerdict::BadManifest { reason } => format!("bad-manifest({reason})"),
        SelectionVerdict::ReservedName => "reserved-name".to_owned(),
        SelectionVerdict::DuplicateName => "duplicate-name".to_owned(),
        SelectionVerdict::MissingDependency { dep } => format!("missing-dep({dep})"),
        SelectionVerdict::IncompatibleApi { found, supported } => format!("incompat-api({found}!={supported})"),
        SelectionVerdict::Cycle { chain } => format!("cycle({})", chain.join("->")),
        SelectionVerdict::PathEscape { path } => format!("path-escape({path})"),
        SelectionVerdict::Disabled => "off".to_owned(),
    }
}

pub fn run_plugin_switch(
    plugin: &str,
    enable: bool,
    only: bool,
    selector: &InstanceSelector,
    json_mode: bool,
    env: &PathEnv,
) -> CliOutput {
    let cmd = if enable { "plugin.on" } else { "plugin.off" };
    let args = json!({
        "plugin": plugin,
        "only": only,
    });
    match dispatch_source_command(selector, env, cmd, args) {
        Ok(val) => {
            if json_mode {
                return CliOutput::from_json(&val, cmd);
            }
            match serde_json::from_value::<SwitchReport>(val) {
                Ok(report) => {
                    let state = if report.enabled { "on" } else { "off" };
                    let suffix = if report.only { " (only)" } else { "" };
                    CliOutput::ok(format!("plugin {} -> {state}{suffix}\n", report.plugin))
                }
                Err(e) => CliOutput::err(1, format!("ultron-roam: invalid switch report: {e}")),
            }
        }
        Err((code, msg)) => format_command_error(cmd, &code, &msg, json_mode),
    }
}
