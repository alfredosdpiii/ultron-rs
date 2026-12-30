//! `ultron roam`: delegates directly to `roam_cli` so `ultron roam` and `ultron-roam` share one parser,
//! one path resolver, one trust walker, one server election/control path, and byte-identical JSON output.

use crate::Env;
use roam_cli::paths::PathEnv;
use roam_cli::start::SpawnTarget;
use std::io::Write;

pub fn run(args: &[String], env: &Env, out: &mut dyn Write, err: &mut dyn Write) -> Result<i32, String> {
    let lookup = |key: &str| (env.var)(key);
    let path_env = PathEnv::from_env_lookup(env.home.clone(), env.cwd.clone(), &lookup);
    let target = std::env::current_exe().ok().map(SpawnTarget::ultron_subcommand);
    let output = roam_cli::run_cli_with_target(args, &path_env, target.as_ref());
    if !output.stdout.is_empty() {
        out.write_all(output.stdout.as_bytes()).map_err(|e| e.to_string())?;
    }
    if !output.stderr.is_empty() {
        err.write_all(output.stderr.as_bytes()).map_err(|e| e.to_string())?;
    }
    Ok(output.exit_code)
}
