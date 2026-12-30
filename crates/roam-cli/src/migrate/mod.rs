//! Shared CLI execution for `ultron roam migrate` and `ultron-roam migrate`.

pub mod args;
pub mod format;

pub use args::{MigrateCommand, parse_migrate_args};
pub use format::format_migrate_report_text;

use crate::CliOutput;
use crate::paths::{InstanceSelector, PathEnv, resolve_instance_paths};
use roam_server::identity::wall_now_ms;
use roam_server::import::{MigrateOptions, migrate_data_dir, migrate_ultron_branding};

/// Runs the `migrate` subcommand against the resolved instance data directory.
pub fn run_migrate(cmd: &MigrateCommand, env: &PathEnv) -> CliOutput {
    let target_dir = match &cmd.selector {
        InstanceSelector::PortableDir(path) => path.clone(),
        other => match resolve_instance_paths(other, env) {
            Ok(resolved) => resolved.data_dir,
            Err(err) => return CliOutput::err(1, format!("ultron-roam migrate: {err}")),
        },
    };

    let options = MigrateOptions {
        dry_run: cmd.dry_run,
        from_dir: cmd.from.clone(),
        now_ms: wall_now_ms(),
        simulate_swap_failure: false,
    };

    let mut report = match migrate_data_dir(&target_dir, &options) {
        Ok(r) => r,
        Err(err) => return CliOutput::err(1, format!("ultron-roam migrate: {err}")),
    };

    if cmd.ultron_branding {
        match migrate_ultron_branding(&target_dir, cmd.dry_run) {
            Ok(brand_report) => {
                report.branding_migrated = !brand_report.migrated_files.is_empty();
            }
            Err(err) => return CliOutput::err(1, format!("ultron-roam migrate: {err}")),
        }
    }

    if cmd.json {
        CliOutput::from_json(&report, "migrate")
    } else {
        CliOutput::ok(format_migrate_report_text(&report))
    }
}
