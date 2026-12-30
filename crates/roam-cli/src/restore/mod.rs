//! `ultron roam restore` / `ultron-roam restore`:
//! offline staged restore from a local folder (`--from`) or Radius twin (`--radius-url`)
//! with interactive device selection, explicit carry-over hooks, conflict preview, and atomic activation.

pub mod args;
pub mod prompt;

pub use args::{RestoreCommand, parse_restore_args};
pub use prompt::{confirm_replace, format_preview_text, format_report_text, select_device_interactive};

use crate::CliOutput;
use crate::paths::{InstanceSelector, PathEnv, resolve_instance_paths};
use roam_server::backup::{
    StagedRestoreOptions, download_radius_device_bundle, execute_staged_restore, list_device_backups_in_dir,
    list_radius_device_backups, preview_restore_conflicts, resolve_device_archive_dir,
};
use roam_server::identity::wall_now_ms;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

pub fn run_restore(cmd: &RestoreCommand, env: &PathEnv) -> CliOutput {
    let stdin = io::stdin();
    let mut locked_in = stdin.lock();
    let mut stdout = io::stdout();
    run_restore_with_io(cmd, env, &mut locked_in, &mut stdout)
}

pub fn prepare_archive_source(
    cmd: &RestoreCommand,
    dest_dir: &Path,
    stdin: &mut dyn BufRead,
    prompt_out: &mut dyn Write,
) -> Result<(PathBuf, Option<PathBuf>), String> {
    if let Some(ref folder) = cmd.from {
        let device_id = match cmd.device.as_deref() {
            Some(id) => id.to_owned(),
            None => {
                let devices = list_device_backups_in_dir(folder).map_err(|e| e.to_string())?;
                select_device_interactive(&devices, stdin, prompt_out)?
            }
        };
        let dir = resolve_device_archive_dir(folder, &device_id).map_err(|e| e.to_string())?;
        return Ok((dir, None));
    }
    let url = cmd
        .radius_url
        .as_deref()
        .ok_or_else(|| "restore requires either --from <folder> or --radius-url <url>".to_owned())?;
    let token = cmd.radius_token.as_deref();
    let device_id = match cmd.device.as_deref() {
        Some(id) => id.to_owned(),
        None => {
            let devices = list_radius_device_backups(url, token).map_err(|e| e.to_string())?;
            select_device_interactive(&devices, stdin, prompt_out)?
        }
    };
    let parent = dest_dir.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| format!("create parent dir failed: {e}"))?;
    let dl_dir = parent.join(format!(".roam-radius-dl-{}-{}", std::process::id(), wall_now_ms()));
    let dir = download_radius_device_bundle(url, &device_id, token, &dl_dir).map_err(|e| e.to_string())?;
    Ok((dir.clone(), Some(dir)))
}

pub fn run_restore_with_io(
    cmd: &RestoreCommand,
    env: &PathEnv,
    stdin: &mut dyn BufRead,
    prompt_out: &mut dyn Write,
) -> CliOutput {
    let dest_dir = match &cmd.selector {
        InstanceSelector::PortableDir(path) => path.clone(),
        other => match resolve_instance_paths(other, env) {
            Ok(p) => p.data_dir,
            Err(err) => return CliOutput::err(1, format!("ultron-roam restore: {err}")),
        },
    };
    let (archive_dir, cleanup_dir) = match prepare_archive_source(cmd, &dest_dir, stdin, prompt_out) {
        Ok(pair) => pair,
        Err(msg) => return CliOutput::err(1, format!("ultron-roam restore: {msg}")),
    };
    let output = execute_or_preview(cmd, &archive_dir, &dest_dir, stdin, prompt_out);
    if let Some(tmp) = cleanup_dir {
        // Best-effort cleanup of downloaded Radius bundle temp directory.
        let _ = fs::remove_dir_all(tmp);
    }
    output
}

fn execute_or_preview(
    cmd: &RestoreCommand,
    archive_dir: &Path,
    dest_dir: &Path,
    stdin: &mut dyn BufRead,
    prompt_out: &mut dyn Write,
) -> CliOutput {
    let preview =
        match preview_restore_conflicts(archive_dir, dest_dir, &cmd.carry_over, cmd.key_fingerprint.as_deref()) {
            Ok(p) => p,
            Err(err) => return CliOutput::err(1, format!("ultron-roam restore: {err}")),
        };
    if cmd.preview {
        return if cmd.json {
            CliOutput::from_json(&preview, "restore-preview")
        } else {
            CliOutput::ok(format_preview_text(&preview))
        };
    }
    if !cmd.yes
        && dest_dir.read_dir().ok().and_then(|mut it| it.next()).is_some()
        && let Err(msg) = confirm_replace(&preview, dest_dir, stdin, prompt_out)
    {
        return CliOutput::err(1, format!("ultron-roam restore: {msg}"));
    }
    let opts = StagedRestoreOptions {
        expected_key_fingerprint: cmd.key_fingerprint.clone(),
        carry_over_hooks: cmd.carry_over.clone(),
        max_total_bytes: None,
        now_ms: wall_now_ms(),
        simulate_swap_failure: false,
    };
    match execute_staged_restore(archive_dir, dest_dir, &opts) {
        Ok(report) if cmd.json => CliOutput::from_json(&report, "restore"),
        Ok(report) => CliOutput::ok(format_report_text(&report)),
        Err(err) => CliOutput::err(1, format!("ultron-roam restore: {err}")),
    }
}
