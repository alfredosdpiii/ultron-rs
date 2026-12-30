//! Shared CLI argument parser for both `ultron roam` and `ultron-roam`.

use crate::listen::{normalize_public_host, validate_listen_host};
use crate::paths::InstanceSelector;
use crate::plugin::{PluginCommand, parse_plugin_args};
use crate::status::worker::{WorkerCommand, parse_worker_args};
use roam_core::{IdError, PiName};
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

pub const DEFAULT_WAIT_SECS: f64 = 10.0;
pub const MIN_WAIT_SECS: f64 = 1.0;

pub const USAGE_TEXT: &str = "\
Usage: ultron roam|ultron-roam <command> [options]

Commands:
  start   [--pi <name> | --dir <path>] [--port <n>] [--host <addr>] [--public-host <name>]... [--no-open] [--json]
  server  [--pi <name> | --dir <path>] [--port <n>] [--host <addr>] [--public-host <name>]... [--no-open]
  status  [--pi <name> | --dir <path>] [--json]
  stop    [--pi <name> | --dir <path>] [--wait <s>] [--json]
  apply   [--pi <name> | --dir <path>] [--json]
  restart [--pi <name> | --dir <path>] [--replacing <pid>] [--wait <s>] [--port <n>] [--host <addr>] [--public-host <name>]... [--no-open] [--json]
  login   [--radius | --local | --link] [--radius-url <url>] [--pi <name> | --dir <path>] [--public-host <name>] [--json]
  logout  [--pi <name> | --dir <path>] [--json]
  restore [--pi <name> | --dir <path>] [--from <folder> | --radius-url <url>] [--device <id>] [--carry-over <hooks>] [--preview] [--yes] [--json]
  migrate [--pi <name> | --dir <path>] [--from <path>] [--dry-run] [--json]
  config  [check] [--pi <name> | --dir <path>] [--json]
  paths   [--pi <name> | --dir <path>] [--json]
  list    [--json]
  plugin  new <dir> [--name <name>] [--title <title>] [--description <desc>] [--json]
  plugin  check [<dir>] [--json]
  worker  status|stop|retry [session] [--pi <name> | --dir <path>] [--wait <s>] [--json]
  help

Options:
  --pi <name>           Select named instance (default: \"default\")
  --dir <path>          Select self-contained portable instance directory
  --port <n>            TCP listen port (0 for an ephemeral free port)
  --host <addr>         TCP listen address (default: 127.0.0.1)
  --public-host <name>  Public host name admitted behind a proxy (repeatable)
  --wait <s>            Stop/restart shutdown wait in seconds (minimum 1, default 10)
  --replacing <pid>     Restart only while this exact PID runs the instance
  --radius              Sign the installation in to Radius (login)
  --local, --link       Mint a one-time local owner sign-in link and terminal QR (login)
  --radius-url <url>    Override Radius gateway URL (login --radius)
  --no-open             Do not open a browser window on start/restart
  --json                Emit structured JSON output
  -h, --help            Show this help
";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListenFlags {
    pub port: Option<u16>,
    pub host: Option<String>,
    pub public_hosts: Vec<String>,
}

impl ListenFlags {
    pub fn is_empty(&self) -> bool {
        self.port.is_none() && self.host.is_none() && self.public_hosts.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Start {
        selector: InstanceSelector,
        listen: ListenFlags,
        no_open: bool,
        json: bool,
    },
    Server {
        selector: InstanceSelector,
        listen: ListenFlags,
        no_open: bool,
    },
    Status {
        selector: InstanceSelector,
        json: bool,
    },
    Stop {
        selector: InstanceSelector,
        wait_secs: f64,
        json: bool,
    },
    Apply {
        selector: InstanceSelector,
        json: bool,
    },
    Restart {
        selector: InstanceSelector,
        listen: ListenFlags,
        wait_secs: f64,
        replacing: Option<u32>,
        no_open: bool,
        json: bool,
    },
    Login {
        selector: InstanceSelector,
        link: bool,
        radius: bool,
        radius_url: Option<String>,
        public_host: Option<String>,
        json: bool,
    },
    Logout {
        selector: InstanceSelector,
        json: bool,
    },
    Config {
        selector: InstanceSelector,
        check: bool,
        json: bool,
    },
    Paths {
        selector: InstanceSelector,
        json: bool,
    },
    List {
        json: bool,
    },
    Plugin(PluginCommand),
    Worker(WorkerCommand),
    Restore(crate::restore::RestoreCommand),
    Migrate(crate::migrate::MigrateCommand),
    Help,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArgsError {
    MissingCommand,
    UnknownCommand(String),
    UnknownFlag(String),
    MissingFlagValue(&'static str),
    DuplicateFlag(&'static str),
    EmptyDir,
    ConflictingSelectors,
    SelectorNotAllowedForList,
    FlagNotAllowed { flag: &'static str, command: String },
    InvalidPiName { raw: String, source: IdError },
    InvalidPort(String),
    InvalidHost(String),
    InvalidPublicHost(String),
    InvalidWait(String),
    InvalidReplacing(String),
    UnexpectedPositional(String),
}

impl fmt::Display for ArgsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingCommand => {
                f.write_str("missing command (expected `start`, `server`, `status`, `stop`, `restart`, `config`, `paths`, `list`, or `--help`)")
            }
            Self::UnknownCommand(cmd) => {
                write!(f, "unknown command `{cmd}` (expected `start`, `server`, `status`, `stop`, `restart`, `config`, `paths`, or `list`)")
            }
            Self::UnknownFlag(flag) => write!(f, "unknown option `{flag}`"),
            Self::MissingFlagValue(flag) => write!(f, "option `{flag}` requires a value"),
            Self::DuplicateFlag(flag) => write!(f, "option `{flag}` specified more than once"),
            Self::EmptyDir => f.write_str("option `--dir` requires a non-empty path"),
            Self::ConflictingSelectors => f.write_str("cannot combine `--pi` and `--dir`"),
            Self::SelectorNotAllowedForList => f.write_str("`list` does not accept `--pi` or `--dir`"),
            Self::FlagNotAllowed { flag, command } => {
                write!(f, "option `{flag}` is not valid for `{command}`")
            }
            Self::InvalidPiName { raw, source } => write!(f, "invalid instance name `{raw}`: {source}"),
            Self::InvalidPort(raw) => write!(f, "invalid `--port` value `{raw}` (expected 0..=65535)"),
            Self::InvalidHost(raw) => write!(f, "invalid `--host` address `{raw}`"),
            Self::InvalidPublicHost(raw) => write!(f, "invalid `--public-host` value `{raw}`"),
            Self::InvalidWait(raw) => write!(f, "invalid `--wait` value `{raw}` (must be at least 1 second)"),
            Self::InvalidReplacing(raw) => {
                write!(f, "invalid `--replacing` PID `{raw}` (expected positive integer)")
            }
            Self::UnexpectedPositional(arg) => write!(f, "unexpected positional argument `{arg}`"),
        }
    }
}

impl std::error::Error for ArgsError {}

#[derive(Default)]
struct RawArgs<'a> {
    subcommand: Option<&'a str>,
    action: Option<&'a str>,
    pi: Option<String>,
    dir: Option<String>,
    port: Option<String>,
    host: Option<String>,
    public_hosts: Vec<String>,
    wait: Option<String>,
    replacing: Option<String>,
    link: bool,
    radius: bool,
    radius_url: Option<String>,
    no_open: bool,
    json: bool,
    help: bool,
}

fn assign_unique(slot: &mut Option<String>, flag: &'static str, value: String) -> Result<(), ArgsError> {
    if slot.is_some() {
        return Err(ArgsError::DuplicateFlag(flag));
    }
    *slot = Some(value);
    Ok(())
}

fn take_opt_value(args: &[String], index: &mut usize, flag: &'static str) -> Result<String, ArgsError> {
    let Some(val) = args.get(*index + 1) else {
        return Err(ArgsError::MissingFlagValue(flag));
    };
    *index += 1;
    Ok(val.clone())
}

fn scan_raw_args(args: &[String]) -> Result<RawArgs<'_>, ArgsError> {
    let mut raw = RawArgs::default();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if matches!(arg, "-h" | "--help") {
            raw.help = true;
            return Ok(raw);
        }
        match arg {
            "--json" => raw.json = true,
            "--link" | "--local" => raw.link = true,
            "--radius" => raw.radius = true,
            "--radius-url" => {
                let val = take_opt_value(args, &mut i, "--radius-url")?;
                assign_unique(&mut raw.radius_url, "--radius-url", val)?;
            }
            "--no-open" => raw.no_open = true,
            "--pi" => {
                let val = take_opt_value(args, &mut i, "--pi")?;
                assign_unique(&mut raw.pi, "--pi", val)?;
            }
            "--dir" => {
                let val = take_opt_value(args, &mut i, "--dir")?;
                assign_unique(&mut raw.dir, "--dir", val)?;
            }
            "--port" => {
                let val = take_opt_value(args, &mut i, "--port")?;
                assign_unique(&mut raw.port, "--port", val)?;
            }
            "--host" => {
                let val = take_opt_value(args, &mut i, "--host")?;
                assign_unique(&mut raw.host, "--host", val)?;
            }
            "--public-host" => {
                let val = take_opt_value(args, &mut i, "--public-host")?;
                raw.public_hosts.push(val);
            }
            "--wait" => {
                let val = take_opt_value(args, &mut i, "--wait")?;
                assign_unique(&mut raw.wait, "--wait", val)?;
            }
            "--replacing" => {
                let val = take_opt_value(args, &mut i, "--replacing")?;
                assign_unique(&mut raw.replacing, "--replacing", val)?;
            }
            _ => parse_equals_or_positional(arg, &mut raw)?,
        }
        i += 1;
    }
    Ok(raw)
}

fn parse_equals_or_positional<'a>(arg: &'a str, raw: &mut RawArgs<'a>) -> Result<(), ArgsError> {
    if let Some((flag, val)) = arg.split_once('=') {
        return match flag {
            "--pi" => assign_unique(&mut raw.pi, "--pi", val.to_owned()),
            "--dir" => assign_unique(&mut raw.dir, "--dir", val.to_owned()),
            "--port" => assign_unique(&mut raw.port, "--port", val.to_owned()),
            "--host" => assign_unique(&mut raw.host, "--host", val.to_owned()),
            "--public-host" => {
                raw.public_hosts.push(val.to_owned());
                Ok(())
            }
            "--wait" => assign_unique(&mut raw.wait, "--wait", val.to_owned()),
            "--replacing" => assign_unique(&mut raw.replacing, "--replacing", val.to_owned()),
            "--radius-url" => assign_unique(&mut raw.radius_url, "--radius-url", val.to_owned()),
            _ => Err(ArgsError::UnknownFlag(arg.to_owned())),
        };
    }
    if arg.starts_with('-') {
        Err(ArgsError::UnknownFlag(arg.to_owned()))
    } else if raw.subcommand.is_none() {
        if arg == "help" {
            raw.help = true;
        } else {
            raw.subcommand = Some(arg);
        }
        Ok(())
    } else if raw.subcommand == Some("config") && raw.action.is_none() && arg == "check" {
        raw.action = Some(arg);
        Ok(())
    } else {
        Err(ArgsError::UnexpectedPositional(arg.to_owned()))
    }
}

pub(crate) fn build_selector(pi: Option<String>, dir: Option<String>) -> Result<InstanceSelector, ArgsError> {
    match (pi, dir) {
        (Some(_), Some(_)) => Err(ArgsError::ConflictingSelectors),
        (None, None) => Ok(InstanceSelector::Default),
        (Some(raw), None) => {
            let name = PiName::from_str(&raw).map_err(|source| ArgsError::InvalidPiName { raw, source })?;
            Ok(InstanceSelector::Named(name))
        }
        (None, Some(raw)) => {
            if raw.is_empty() {
                return Err(ArgsError::EmptyDir);
            }
            Ok(InstanceSelector::PortableDir(PathBuf::from(raw)))
        }
    }
}

fn parse_listen_flags(raw: &RawArgs<'_>) -> Result<ListenFlags, ArgsError> {
    let port = match &raw.port {
        Some(val) => {
            let parsed = val.parse::<u16>().map_err(|_| ArgsError::InvalidPort(val.clone()))?;
            Some(parsed)
        }
        None => None,
    };
    let host = match &raw.host {
        Some(val) => {
            let parsed = validate_listen_host(val).map_err(|_| ArgsError::InvalidHost(val.clone()))?;
            Some(parsed.as_str().to_owned())
        }
        None => None,
    };
    let mut public_hosts = Vec::with_capacity(raw.public_hosts.len());
    for entry in &raw.public_hosts {
        let normalized = normalize_public_host(entry).map_err(|_| ArgsError::InvalidPublicHost(entry.clone()))?;
        if !public_hosts.iter().any(|h| h == &normalized) {
            public_hosts.push(normalized);
        }
    }
    Ok(ListenFlags {
        port,
        host,
        public_hosts,
    })
}

fn parse_wait(raw: Option<&str>) -> Result<f64, ArgsError> {
    let Some(val) = raw else {
        return Ok(DEFAULT_WAIT_SECS);
    };
    let secs = val.parse::<f64>().map_err(|_| ArgsError::InvalidWait(val.to_owned()))?;
    if !secs.is_finite() || secs < MIN_WAIT_SECS {
        return Err(ArgsError::InvalidWait(val.to_owned()));
    }
    Ok(secs)
}

fn parse_replacing(raw: Option<&str>) -> Result<Option<u32>, ArgsError> {
    let Some(val) = raw else {
        return Ok(None);
    };
    let pid = val
        .parse::<u32>()
        .map_err(|_| ArgsError::InvalidReplacing(val.to_owned()))?;
    if pid == 0 {
        return Err(ArgsError::InvalidReplacing(val.to_owned()));
    }
    Ok(Some(pid))
}

fn forbid_flag(present: bool, flag: &'static str, cmd: &str) -> Result<(), ArgsError> {
    if present {
        return Err(ArgsError::FlagNotAllowed {
            flag,
            command: cmd.to_owned(),
        });
    }
    Ok(())
}

fn forbid_listen_flags(raw: &RawArgs<'_>, cmd: &str) -> Result<(), ArgsError> {
    forbid_flag(raw.port.is_some(), "--port", cmd)?;
    forbid_flag(raw.host.is_some(), "--host", cmd)?;
    forbid_flag(!raw.public_hosts.is_empty(), "--public-host", cmd)?;
    forbid_flag(raw.no_open, "--no-open", cmd)?;
    forbid_flag(raw.link, "--link", cmd)
}

/// Parses Ultron Roam CLI arguments shared by `ultron roam` and `ultron-roam`.
pub fn parse_roam_args(args: &[String]) -> Result<Command, ArgsError> {
    if args.is_empty() {
        return Err(ArgsError::MissingCommand);
    }
    if args[0] == "plugin" {
        return parse_plugin_args(&args[1..]).map(Command::Plugin);
    }
    if args[0] == "worker" {
        return parse_worker_args(&args[1..]).map(Command::Worker);
    }
    if args[0] == "restore" {
        return crate::restore::parse_restore_args(&args[1..]).map(Command::Restore);
    }
    if args[0] == "migrate" {
        return crate::migrate::parse_migrate_args(&args[1..]).map(Command::Migrate);
    }
    let raw = scan_raw_args(args)?;
    if raw.help {
        return Ok(Command::Help);
    }
    let Some(cmd) = raw.subcommand else {
        return Err(ArgsError::MissingCommand);
    };
    match cmd {
        "login" => parse_login_command(raw, cmd),
        "logout" => parse_logout_command(raw, cmd),
        "start" => {
            forbid_flag(raw.link, "--link", cmd)?;
            forbid_flag(raw.wait.is_some(), "--wait", cmd)?;
            forbid_flag(raw.replacing.is_some(), "--replacing", cmd)?;
            let listen = parse_listen_flags(&raw)?;
            let selector = build_selector(raw.pi, raw.dir)?;
            Ok(Command::Start {
                selector,
                listen,
                no_open: raw.no_open,
                json: raw.json,
            })
        }
        "server" => {
            forbid_flag(raw.wait.is_some(), "--wait", cmd)?;
            forbid_flag(raw.replacing.is_some(), "--replacing", cmd)?;
            forbid_flag(raw.json, "--json", cmd)?;
            let listen = parse_listen_flags(&raw)?;
            let selector = build_selector(raw.pi, raw.dir)?;
            Ok(Command::Server {
                selector,
                listen,
                no_open: raw.no_open,
            })
        }
        "status" => {
            forbid_listen_flags(&raw, cmd)?;
            forbid_flag(raw.wait.is_some(), "--wait", cmd)?;
            forbid_flag(raw.replacing.is_some(), "--replacing", cmd)?;
            let selector = build_selector(raw.pi, raw.dir)?;
            Ok(Command::Status {
                selector,
                json: raw.json,
            })
        }
        "apply" => {
            forbid_listen_flags(&raw, cmd)?;
            forbid_flag(raw.wait.is_some(), "--wait", cmd)?;
            forbid_flag(raw.replacing.is_some(), "--replacing", cmd)?;
            let selector = build_selector(raw.pi, raw.dir)?;
            Ok(Command::Apply {
                selector,
                json: raw.json,
            })
        }
        "stop" => {
            forbid_listen_flags(&raw, cmd)?;
            forbid_flag(raw.replacing.is_some(), "--replacing", cmd)?;
            let wait_secs = parse_wait(raw.wait.as_deref())?;
            let selector = build_selector(raw.pi, raw.dir)?;
            Ok(Command::Stop {
                selector,
                wait_secs,
                json: raw.json,
            })
        }
        "restart" => {
            let listen = parse_listen_flags(&raw)?;
            let wait_secs = parse_wait(raw.wait.as_deref())?;
            let replacing = parse_replacing(raw.replacing.as_deref())?;
            let selector = build_selector(raw.pi, raw.dir)?;
            Ok(Command::Restart {
                selector,
                listen,
                wait_secs,
                replacing,
                no_open: raw.no_open,
                json: raw.json,
            })
        }
        "config" => {
            forbid_listen_flags(&raw, cmd)?;
            forbid_flag(raw.wait.is_some(), "--wait", cmd)?;
            forbid_flag(raw.replacing.is_some(), "--replacing", cmd)?;
            let selector = build_selector(raw.pi, raw.dir)?;
            Ok(Command::Config {
                selector,
                check: raw.action == Some("check"),
                json: raw.json,
            })
        }
        "paths" => {
            forbid_listen_flags(&raw, cmd)?;
            forbid_flag(raw.wait.is_some(), "--wait", cmd)?;
            forbid_flag(raw.replacing.is_some(), "--replacing", cmd)?;
            let selector = build_selector(raw.pi, raw.dir)?;
            Ok(Command::Paths {
                selector,
                json: raw.json,
            })
        }
        "list" => {
            if raw.pi.is_some() || raw.dir.is_some() {
                return Err(ArgsError::SelectorNotAllowedForList);
            }
            forbid_listen_flags(&raw, cmd)?;
            forbid_flag(raw.wait.is_some(), "--wait", cmd)?;
            forbid_flag(raw.replacing.is_some(), "--replacing", cmd)?;
            Ok(Command::List { json: raw.json })
        }
        other => Err(ArgsError::UnknownCommand(other.to_owned())),
    }
}

fn parse_login_command(raw: RawArgs<'_>, cmd: &str) -> Result<Command, ArgsError> {
    forbid_flag(raw.port.is_some(), "--port", cmd)?;
    forbid_flag(raw.host.is_some(), "--host", cmd)?;
    forbid_flag(raw.no_open, "--no-open", cmd)?;
    forbid_flag(raw.wait.is_some(), "--wait", cmd)?;
    forbid_flag(raw.replacing.is_some(), "--replacing", cmd)?;
    if raw.radius && raw.link {
        return Err(ArgsError::FlagNotAllowed {
            flag: "--radius",
            command: "login --local/--link".to_owned(),
        });
    }
    if raw.link && raw.radius_url.is_some() {
        return Err(ArgsError::FlagNotAllowed {
            flag: "--radius-url",
            command: "login --local/--link".to_owned(),
        });
    }
    let public_host = match raw.public_hosts.first() {
        Some(first) => Some(normalize_public_host(first).map_err(|_| ArgsError::InvalidPublicHost(first.clone()))?),
        None => None,
    };
    let selector = build_selector(raw.pi, raw.dir)?;
    Ok(Command::Login {
        selector,
        link: raw.link,
        radius: raw.radius || raw.radius_url.is_some(),
        radius_url: raw.radius_url,
        public_host,
        json: raw.json,
    })
}

fn parse_logout_command(raw: RawArgs<'_>, cmd: &str) -> Result<Command, ArgsError> {
    forbid_listen_flags(&raw, cmd)?;
    forbid_flag(raw.link, "--link", cmd)?;
    forbid_flag(raw.radius, "--radius", cmd)?;
    forbid_flag(raw.radius_url.is_some(), "--radius-url", cmd)?;
    forbid_flag(raw.wait.is_some(), "--wait", cmd)?;
    forbid_flag(raw.replacing.is_some(), "--replacing", cmd)?;
    let selector = build_selector(raw.pi, raw.dir)?;
    Ok(Command::Logout {
        selector,
        json: raw.json,
    })
}
