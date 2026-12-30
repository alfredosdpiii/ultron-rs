//! Argument parser for `ultron roam migrate` and `ultron-roam migrate`.

use crate::args::ArgsError;
use crate::paths::InstanceSelector;
use std::path::PathBuf;

/// Parsed arguments for the `migrate` subcommand.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrateCommand {
    pub selector: InstanceSelector,
    pub from: Option<PathBuf>,
    pub dry_run: bool,
    pub json: bool,
    pub ultron_branding: bool,
}

#[derive(Default)]
struct RawMigrateFlags {
    pi: Option<String>,
    dir: Option<String>,
    from: Option<PathBuf>,
    dry_run: bool,
    json: bool,
    ultron_branding: bool,
}

fn take_value(args: &[String], idx: &mut usize, flag: &'static str, inline: Option<&str>) -> Result<String, ArgsError> {
    if let Some(v) = inline {
        return Ok(v.to_owned());
    }
    let Some(val) = args.get(*idx + 1) else {
        return Err(ArgsError::MissingFlagValue(flag));
    };
    *idx += 1;
    Ok(val.clone())
}

fn apply_flag(raw: &mut RawMigrateFlags, args: &[String], idx: &mut usize) -> Result<(), ArgsError> {
    let (flag, inline) = match args[*idx].split_once('=') {
        Some((k, v)) => (k, Some(v)),
        None => (args[*idx].as_str(), None),
    };
    match flag {
        "--pi" => raw.pi = Some(take_value(args, idx, "--pi", inline)?),
        "--dir" => raw.dir = Some(take_value(args, idx, "--dir", inline)?),
        "--from" => raw.from = Some(PathBuf::from(take_value(args, idx, "--from", inline)?)),
        "--dry-run" => raw.dry_run = true,
        "--json" => raw.json = true,
        "--ultron-branding" => raw.ultron_branding = true,
        other => return Err(ArgsError::UnknownFlag(other.to_owned())),
    }
    Ok(())
}

/// Parses arguments following the `migrate` subcommand token.
pub fn parse_migrate_args(args: &[String]) -> Result<MigrateCommand, ArgsError> {
    let mut raw = RawMigrateFlags::default();
    let mut idx = 0;
    while idx < args.len() {
        apply_flag(&mut raw, args, &mut idx)?;
        idx += 1;
    }
    let selector = crate::args::build_selector(raw.pi, raw.dir)?;
    Ok(MigrateCommand {
        selector,
        from: raw.from,
        dry_run: raw.dry_run,
        json: raw.json,
        ultron_branding: raw.ultron_branding,
    })
}
