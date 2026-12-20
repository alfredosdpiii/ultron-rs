//! `ultron sandbox doctor`: the session sandbox's mode, mechanism and isolation for this directory and profile
//! (`sandbox.*` settings), and the self-check that tries the escapes it must stop (crates/sandbox `doctor`).
//! Prints the report as JSON; exits 0 when isolation holds (or the sandbox is off), 1 otherwise.

use crate::json_ext::JsonExt;
use crate::Env;
use sandbox::launcher::{Launcher, Policy};
use session_core::compose::Config;
use std::io::Write;

pub const USAGE: &str = "Usage: ultron sandbox doctor\n\nChecks the shell sandbox a session in this directory gets: which mechanism runs commands (bubblewrap,\nunshare or Docker), what it isolates, and a self-check that tries to write outside the project, read hidden\ncredentials and reach the host's /tmp. Prints a JSON report; exits 1 when isolation does not hold.\n";

/// The launcher a session in `env.cwd` gets (as `Host::sandboxed` builds it, without session directories). Its
/// `policy.tmp` is a fresh directory the caller removes.
pub fn launcher(env: &Env) -> Launcher {
    let config = Config::from_env(env);
    let settings = sandbox::Settings::from_settings(&config.settings);
    let host_env = config.child_env();
    let policy = Policy::new(&settings, &config.cwd, &config.home, &[], None, &host_env);
    Launcher::new(settings.mode, policy)
}

pub fn run(argv: &[String], env: &Env, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32, String> {
    let io = |e: std::io::Error| e.to_string();
    match argv.first().map(String::as_str) {
        Some("doctor") if argv.len() == 1 => {
            let launcher = launcher(env);
            let report = sandbox::doctor::doctor(&launcher);
            let _ = std::fs::remove_dir_all(&launcher.policy.tmp);
            let text = ultron_json::to_json_string_pretty(&report);
            writeln!(out, "{text}").map_err(io)?;
            Ok(i32::from(report.at("ok").as_bool() != Some(true)))
        }
        Some("--help" | "-h") | None => {
            out.write_all(USAGE.as_bytes()).map_err(io)?;
            Ok(i32::from(argv.is_empty()))
        }
        Some(other) => {
            writeln!(err, "Error: unknown sandbox command: {other}").map_err(io)?;
            err.write_all(USAGE.as_bytes()).map_err(io)?;
            Ok(1)
        }
    }
}
