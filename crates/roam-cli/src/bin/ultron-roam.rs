//! Standalone `ultron-roam` binary delegating directly to `roam_cli::run_cli_with_target`.

use roam_cli::paths::PathEnv;
use roam_cli::start::SpawnTarget;
use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let env = PathEnv::from_process();
    let target = std::env::current_exe().ok().map(SpawnTarget::direct_roam);
    let output = roam_cli::run_cli_with_target(&args, &env, target.as_ref());
    if !output.stdout.is_empty() {
        let _ = std::io::stdout().write_all(output.stdout.as_bytes());
    }
    if !output.stderr.is_empty() {
        let _ = std::io::stderr().write_all(output.stderr.as_bytes());
    }
    std::process::exit(output.exit_code);
}
