//! `ultron-roam plugin` CLI subcommands (scaffolding, checks, source management, and switches).

pub mod check;
pub mod install;
pub mod new;
pub mod state;
pub mod update;

pub use check::{
    CheckFinding, FindingLevel, HOST_PACKAGES, check_plugin_dir, is_host_package, is_reserved_plugin_name,
};
pub use new::{ScaffoldArgs, ScaffoldReport, TRUSTED_CODE_WARNING, scaffold_plugin_dir};

use crate::CliOutput;
use crate::args::ArgsError;
use crate::paths::{InstanceSelector, PathEnv};
use crate::status::cli_version;
use roam_core::PiName;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::str::FromStr;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginCommand {
    New {
        dir: PathBuf,
        name: Option<String>,
        title: Option<String>,
        description: Option<String>,
        install: bool,
        yes: bool,
        selector: InstanceSelector,
        json: bool,
    },
    Check {
        dir: PathBuf,
        json: bool,
    },
    Preview {
        source: String,
        selector: InstanceSelector,
        json: bool,
    },
    Install {
        source: String,
        yes: bool,
        selector: InstanceSelector,
        json: bool,
    },
    Remove {
        source: String,
        selector: InstanceSelector,
        json: bool,
    },
    Retry {
        source: String,
        selector: InstanceSelector,
        json: bool,
    },
    Sources {
        selector: InstanceSelector,
        json: bool,
    },
    CheckUpdates {
        source: Option<String>,
        selector: InstanceSelector,
        json: bool,
    },
    Update {
        source: Option<String>,
        selector: InstanceSelector,
        json: bool,
    },
    List {
        selector: InstanceSelector,
        json: bool,
    },
    On {
        plugin: String,
        only: bool,
        selector: InstanceSelector,
        json: bool,
    },
    Off {
        plugin: String,
        only: bool,
        selector: InstanceSelector,
        json: bool,
    },
}

pub fn parse_plugin_args(args: &[String]) -> Result<PluginCommand, ArgsError> {
    let Some(action) = args.first().map(String::as_str) else {
        return Err(ArgsError::UnknownCommand("plugin".to_owned()));
    };
    let rest = &args[1..];
    match action {
        "new" => parse_plugin_new(rest),
        "check" => parse_plugin_check(rest),
        "preview" => parse_source_action(rest, false).map(|a| PluginCommand::Preview {
            source: a.positional.unwrap_or_default(),
            selector: a.selector,
            json: a.json,
        }),
        "install" => parse_source_action(rest, false).map(|a| PluginCommand::Install {
            source: a.positional.unwrap_or_default(),
            yes: a.yes,
            selector: a.selector,
            json: a.json,
        }),
        "remove" => parse_source_action(rest, false).map(|a| PluginCommand::Remove {
            source: a.positional.unwrap_or_default(),
            selector: a.selector,
            json: a.json,
        }),
        "retry" => parse_source_action(rest, false).map(|a| PluginCommand::Retry {
            source: a.positional.unwrap_or_default(),
            selector: a.selector,
            json: a.json,
        }),
        "sources" => parse_source_action(rest, true).map(|a| PluginCommand::Sources {
            selector: a.selector,
            json: a.json,
        }),
        "check-updates" => parse_source_action(rest, true).map(|a| PluginCommand::CheckUpdates {
            source: a.positional,
            selector: a.selector,
            json: a.json,
        }),
        "update" => parse_source_action(rest, true).map(|a| PluginCommand::Update {
            source: a.positional,
            selector: a.selector,
            json: a.json,
        }),
        "list" => parse_source_action(rest, true).map(|a| PluginCommand::List {
            selector: a.selector,
            json: a.json,
        }),
        "on" => parse_source_action(rest, false).map(|a| PluginCommand::On {
            plugin: a.positional.unwrap_or_default(),
            only: a.only,
            selector: a.selector,
            json: a.json,
        }),
        "off" => parse_source_action(rest, false).map(|a| PluginCommand::Off {
            plugin: a.positional.unwrap_or_default(),
            only: a.only,
            selector: a.selector,
            json: a.json,
        }),
        other => Err(ArgsError::UnknownCommand(format!("plugin {other}"))),
    }
}

fn take_val(args: &[String], i: &mut usize, flag: &'static str) -> Result<String, ArgsError> {
    let Some(v) = args.get(*i + 1) else {
        return Err(ArgsError::MissingFlagValue(flag));
    };
    *i += 1;
    Ok(v.clone())
}

fn parse_pi_selector(raw: &str) -> Result<InstanceSelector, ArgsError> {
    PiName::from_str(raw)
        .map(InstanceSelector::Named)
        .map_err(|source| ArgsError::InvalidPiName {
            raw: raw.to_owned(),
            source,
        })
}

struct CommonActionArgs {
    positional: Option<String>,
    selector: InstanceSelector,
    yes: bool,
    only: bool,
    json: bool,
}

fn parse_source_action(args: &[String], optional_pos: bool) -> Result<CommonActionArgs, ArgsError> {
    let mut positional: Option<String> = None;
    let mut selector = InstanceSelector::Default;
    let mut yes = false;
    let mut only = false;
    let mut json = false;
    let mut i = 0;

    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--json" => json = true,
            "--yes" | "-y" => yes = true,
            "--only" => only = true,
            "--dir" => selector = InstanceSelector::PortableDir(PathBuf::from(take_val(args, &mut i, "--dir")?)),
            "--pi" => selector = parse_pi_selector(&take_val(args, &mut i, "--pi")?)?,
            _ if arg.starts_with("--dir=") => {
                selector = InstanceSelector::PortableDir(PathBuf::from(&arg["--dir=".len()..]));
            }
            _ if arg.starts_with("--pi=") => {
                selector = parse_pi_selector(&arg["--pi=".len()..])?;
            }
            _ if arg.starts_with('-') => return Err(ArgsError::UnknownFlag(arg.to_owned())),
            _ if positional.is_some() => return Err(ArgsError::UnexpectedPositional(arg.to_owned())),
            _ => positional = Some(arg.to_owned()),
        }
        i += 1;
    }

    if !optional_pos && positional.is_none() {
        return Err(ArgsError::MissingFlagValue("<source|plugin>"));
    }

    Ok(CommonActionArgs {
        positional,
        selector,
        yes,
        only,
        json,
    })
}

#[derive(Default)]
struct NewArgAcc {
    dir: Option<PathBuf>,
    name: Option<String>,
    title: Option<String>,
    description: Option<String>,
    install: bool,
    yes: bool,
    selector: Option<InstanceSelector>,
    json: bool,
}

impl NewArgAcc {
    fn feed(&mut self, args: &[String], i: &mut usize) -> Result<(), ArgsError> {
        let arg = args[*i].as_str();
        match arg {
            "--json" => self.json = true,
            "--install" => self.install = true,
            "--yes" | "-y" => self.yes = true,
            "--name" => self.name = Some(take_val(args, i, "--name")?),
            "--title" => self.title = Some(take_val(args, i, "--title")?),
            "--description" => self.description = Some(take_val(args, i, "--description")?),
            "--pi" => self.selector = Some(parse_pi_selector(&take_val(args, i, "--pi")?)?),
            "--instance-dir" => {
                self.selector = Some(InstanceSelector::PortableDir(PathBuf::from(take_val(
                    args,
                    i,
                    "--instance-dir",
                )?)));
            }
            _ => self.feed_prefixed_or_dir(arg)?,
        }
        Ok(())
    }

    fn feed_prefixed_or_dir(&mut self, arg: &str) -> Result<(), ArgsError> {
        if let Some(v) = arg.strip_prefix("--name=") {
            self.name = Some(v.to_owned());
        } else if let Some(v) = arg.strip_prefix("--title=") {
            self.title = Some(v.to_owned());
        } else if let Some(v) = arg.strip_prefix("--description=") {
            self.description = Some(v.to_owned());
        } else if let Some(v) = arg.strip_prefix("--pi=") {
            self.selector = Some(parse_pi_selector(v)?);
        } else if let Some(v) = arg.strip_prefix("--instance-dir=") {
            self.selector = Some(InstanceSelector::PortableDir(PathBuf::from(v)));
        } else if arg.starts_with('-') {
            return Err(ArgsError::UnknownFlag(arg.to_owned()));
        } else if self.dir.is_some() {
            return Err(ArgsError::UnexpectedPositional(arg.to_owned()));
        } else {
            self.dir = Some(PathBuf::from(arg));
        }
        Ok(())
    }
}

fn parse_plugin_new(args: &[String]) -> Result<PluginCommand, ArgsError> {
    let mut acc = NewArgAcc::default();
    let mut i = 0;
    while i < args.len() {
        acc.feed(args, &mut i)?;
        i += 1;
    }
    let Some(dir) = acc.dir else {
        return Err(ArgsError::MissingFlagValue("<dir>"));
    };
    Ok(PluginCommand::New {
        dir,
        name: acc.name,
        title: acc.title,
        description: acc.description,
        install: acc.install,
        yes: acc.yes,
        selector: acc.selector.unwrap_or(InstanceSelector::Default),
        json: acc.json,
    })
}

fn parse_plugin_check(args: &[String]) -> Result<PluginCommand, ArgsError> {
    let mut dir: Option<PathBuf> = None;
    let mut json = false;
    for arg in args {
        if arg == "--json" {
            json = true;
        } else if arg.starts_with('-') {
            return Err(ArgsError::UnknownFlag(arg.clone()));
        } else if dir.is_some() {
            return Err(ArgsError::UnexpectedPositional(arg.clone()));
        } else {
            dir = Some(PathBuf::from(arg));
        }
    }
    Ok(PluginCommand::Check {
        dir: dir.unwrap_or_else(|| PathBuf::from(".")),
        json,
    })
}

pub fn run_plugin_command(cmd: PluginCommand, env: &PathEnv) -> CliOutput {
    let version = cli_version(env);
    match cmd {
        PluginCommand::New {
            dir,
            name,
            title,
            description,
            install: do_install,
            yes,
            selector,
            json,
        } => run_plugin_new(
            ScaffoldArgs {
                dir,
                name,
                title,
                description,
                roam_version: version,
            },
            do_install,
            yes,
            &selector,
            json,
            env,
        ),
        PluginCommand::Check { dir, json } => run_plugin_check(dir, json, &version),
        PluginCommand::Preview { source, selector, json } => install::run_plugin_preview(&source, &selector, json, env),
        PluginCommand::Install {
            source,
            yes,
            selector,
            json,
        } => install::run_plugin_install(&source, yes, &selector, json, env),
        PluginCommand::Remove { source, selector, json } => install::run_plugin_remove(&source, &selector, json, env),
        PluginCommand::Retry { source, selector, json } => install::run_plugin_retry(&source, &selector, json, env),
        PluginCommand::Sources { selector, json } => update::run_plugin_sources(&selector, json, env),
        PluginCommand::CheckUpdates { source, selector, json } => {
            update::run_plugin_check_updates(source.as_deref(), &selector, json, env)
        }
        PluginCommand::Update { source, selector, json } => {
            update::run_plugin_update(source.as_deref(), &selector, json, env)
        }
        PluginCommand::List { selector, json } => state::run_plugin_list(&selector, json, env),
        PluginCommand::On {
            plugin,
            only,
            selector,
            json,
        } => state::run_plugin_switch(&plugin, true, only, &selector, json, env),
        PluginCommand::Off {
            plugin,
            only,
            selector,
            json,
        } => state::run_plugin_switch(&plugin, false, only, &selector, json, env),
    }
}

fn run_plugin_new(
    args: ScaffoldArgs,
    do_install: bool,
    yes: bool,
    selector: &InstanceSelector,
    json: bool,
    env: &PathEnv,
) -> CliOutput {
    let report = match scaffold_plugin_dir(&args, env) {
        Ok(report) => report,
        Err(msg) => {
            if json {
                return CliOutput::from_json_with_code(
                    1,
                    &serde_json::json!({ "ok": false, "error": msg }),
                    "plugin new",
                );
            }
            return CliOutput::err(1, format!("ultron-roam: {msg}"));
        }
    };

    if do_install {
        let dir_str = report.dir.to_string_lossy().into_owned();
        let install_out = install::run_plugin_install(&dir_str, yes, selector, json, env);
        if install_out.exit_code != 0 || json {
            return install_out;
        }
        return CliOutput::ok(format!(
            "scaffolded {} in {}\n{}\nwarning: {}\n",
            report.name,
            report.dir.display(),
            install_out.stdout.trim_end(),
            report.warning
        ));
    }

    if json {
        CliOutput::from_json(&report, "plugin new")
    } else {
        CliOutput::ok(format!(
            "scaffolded {} in {}\nwarning: {}\n",
            report.name,
            report.dir.display(),
            report.warning
        ))
    }
}

fn run_plugin_check(dir: PathBuf, json: bool, version: &str) -> CliOutput {
    let findings = check_plugin_dir(&dir, version);
    let has_errors = findings.iter().any(|f| f.level == FindingLevel::Error);
    let code = i32::from(has_errors);
    if json {
        return CliOutput::from_json_with_code(code, &findings, "plugin check");
    }
    if findings.is_empty() {
        return CliOutput::ok(format!("{}: no findings\n", dir.display()));
    }
    let mut out = String::new();
    for f in &findings {
        let lvl = match f.level {
            FindingLevel::Error => "error  ",
            FindingLevel::Warning => "warning",
        };
        let _ = writeln!(&mut out, "{lvl} {}: {}", f.path, f.text);
    }
    CliOutput {
        exit_code: code,
        stdout: out,
        stderr: String::new(),
    }
}
