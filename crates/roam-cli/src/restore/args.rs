use crate::args::ArgsError;
use crate::paths::InstanceSelector;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoreCommand {
    pub selector: InstanceSelector,
    pub from: Option<PathBuf>,
    pub device: Option<String>,
    pub radius_url: Option<String>,
    pub radius_token: Option<String>,
    pub carry_over: Vec<String>,
    pub key_fingerprint: Option<String>,
    pub preview: bool,
    pub yes: bool,
    pub json: bool,
}

#[derive(Default)]
struct RawRestoreFlags {
    pi: Option<String>,
    dir: Option<String>,
    from: Option<PathBuf>,
    device: Option<String>,
    radius_url: Option<String>,
    radius_token: Option<String>,
    carry_over: Vec<String>,
    key_fingerprint: Option<String>,
    preview: bool,
    yes: bool,
    json: bool,
}

fn take_flag_value(
    args: &[String],
    i: &mut usize,
    flag: &'static str,
    inline: Option<&str>,
) -> Result<String, ArgsError> {
    if let Some(v) = inline {
        return Ok(v.to_owned());
    }
    let Some(val) = args.get(*i + 1) else {
        return Err(ArgsError::MissingFlagValue(flag));
    };
    *i += 1;
    Ok(val.clone())
}

fn apply_restore_flag(raw: &mut RawRestoreFlags, args: &[String], i: &mut usize) -> Result<(), ArgsError> {
    let (flag, inline) = match args[*i].split_once('=') {
        Some((k, v)) => (k, Some(v)),
        None => (args[*i].as_str(), None),
    };
    match flag {
        "--pi" => raw.pi = Some(take_flag_value(args, i, "--pi", inline)?),
        "--dir" => raw.dir = Some(take_flag_value(args, i, "--dir", inline)?),
        "--from" => raw.from = Some(PathBuf::from(take_flag_value(args, i, "--from", inline)?)),
        "--device" => raw.device = Some(take_flag_value(args, i, "--device", inline)?),
        "--radius-url" => raw.radius_url = Some(take_flag_value(args, i, "--radius-url", inline)?),
        "--radius-token" => raw.radius_token = Some(take_flag_value(args, i, "--radius-token", inline)?),
        "--key-fingerprint" => raw.key_fingerprint = Some(take_flag_value(args, i, "--key-fingerprint", inline)?),
        "--carry-over" => {
            let val = take_flag_value(args, i, "--carry-over", inline)?;
            for item in val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                raw.carry_over.push(item.to_owned());
            }
        }
        "--preview" | "--dry-run" => raw.preview = true,
        "--yes" | "-y" => raw.yes = true,
        "--json" => raw.json = true,
        other => return Err(ArgsError::UnknownFlag(other.to_owned())),
    }
    Ok(())
}

pub fn parse_restore_args(args: &[String]) -> Result<RestoreCommand, ArgsError> {
    let mut raw = RawRestoreFlags::default();
    let mut i = 0;
    while i < args.len() {
        apply_restore_flag(&mut raw, args, &mut i)?;
        i += 1;
    }
    let selector = crate::args::build_selector(raw.pi, raw.dir)?;
    Ok(RestoreCommand {
        selector,
        from: raw.from,
        device: raw.device,
        radius_url: raw.radius_url,
        radius_token: raw.radius_token,
        carry_over: raw.carry_over,
        key_fingerprint: raw.key_fingerprint,
        preview: raw.preview,
        yes: raw.yes,
        json: raw.json,
    })
}
