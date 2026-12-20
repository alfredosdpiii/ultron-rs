//! `/autoreview [on|off]` (`setAutoreview` of client-tui-pi-commands.ts): automatic pull-request reviews. `on` saves
//! `autoreview.enabled` and the account the TUI's picker chose (`autoreview.accounts`), writes the user service and
//! starts it (systemd or launchd; elsewhere it says to run `ultron autoreview run`). `off` saves the setting (the
//! loop and the service then review nothing), stops the service and removes its file. Alone: the status.

use interactive::lane::{AutoreviewRequest, LaneEvent};
use ultron_json::JsonValue as Value;

use crate::Env;
use crate::autoreview_cli::user_service;

const APP_NAME: &str = "ultron";

pub struct Ran {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Runs a command; `Err` when it could not be started (`runCommand`'s `error`).
pub type Runner<'a> = &'a dyn Fn(&str, &[&str]) -> Result<Ran, String>;

/// The real runner: the command with no stdin, its output captured.
pub fn run_command(command: &str, args: &[&str]) -> Result<Ran, String> {
    let output = proc_shim::command::Command::new(command)
        .args(args)
        .stdin(proc_shim::command::Stdio::null())
        .output()
        .map_err(|error| error.to_string())?;
    Ok(Ran {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// One service line (`systemctl --user daemon-reload`): `None` when it succeeded, else why it failed.
fn run_line(run: Runner, line: &str) -> Option<String> {
    let mut parts = line.split_whitespace();
    let command = parts.next()?;
    let args: Vec<&str> = parts.collect();
    match run(command, &args) {
        Err(error) => Some(error),
        Ok(ran) if ran.code == 0 => None,
        Ok(ran) => Some(
            [ran.stderr.trim(), ran.stdout.trim()]
                .into_iter()
                .find(|text| !text.is_empty())
                .map_or_else(|| format!("exit {}", ran.code), str::to_string),
        ),
    }
}

/// `/autoreview ban|unban <login> [--account <login>]`: what changed, or why nothing did.
fn ban(env: &Env, login: &str, account: Option<&str>, add: bool) -> LaneEvent {
    use crate::autoreview_ban::Refused;
    LaneEvent::Status(match crate::autoreview_ban::change(env, login, account, add) {
        Ok(message) => message,
        Err(Refused::Usage(message) | Refused::Error(message)) => format!("Error: {message}"),
    })
}

fn status_event(
    settings: &config::settings::SettingsManager,
    service: Option<&review::service::ServiceFile>,
) -> LaneEvent {
    let saved = review::settings::saved(settings.global_settings());
    let accounts: Vec<&str> = saved
        .get("accounts")
        .and_then(Value::as_array)
        .map_or_else(Default::default, |accounts| accounts.iter().filter_map(Value::as_str).collect());
    let reviewing_as = if accounts.is_empty() {
        "every logged-in gh account".to_string()
    } else {
        accounts.join(", ")
    };
    let installed = match service {
        Some(file) if std::path::Path::new(&file.path).exists() => format!("installed ({})", file.path),
        _ => "not installed".into(),
    };
    let on = saved.get("enabled") != Some(&Value::Bool(false));
    let bans = crate::autoreview_ban::summary(&review::ban::BanList::from_value(saved.get("ban")));
    LaneEvent::Status(format!(
        "Autoreview is {}: reviewing as {reviewing_as}; service {installed}; {bans}. /autoreview on|off, ban|unban <login>",
        if on { "on" } else { "off" }
    ))
}

fn accounts_event(run: Runner) -> LaneEvent {
    match run("gh", &["auth", "status", "--json", "hosts"]) {
        Err(_) => LaneEvent::Status(
            "Autoreview needs the GitHub CLI (gh): install it and run gh auth login, then /autoreview on".into(),
        ),
        Ok(ran) => LaneEvent::AutoreviewAccounts(
            review::accounts::parse_auth_status(&ran.stdout, &ran.stderr)
                .into_iter()
                .map(|account| (account.login, account.host))
                .collect(),
        ),
    }
}

fn disable_autoreview(
    settings: &mut config::settings::SettingsManager,
    service: Option<review::service::ServiceFile>,
    run: Runner,
) -> LaneEvent {
    settings.patch_global_object(review::settings::KEY, &[("enabled", Some(Value::Bool(false)))]);
    let mut notes = Vec::new();
    if let Some(file) = service.filter(|file| std::path::Path::new(&file.path).exists()) {
        for line in &file.disable {
            if let Some(failed) = run_line(run, line) {
                notes.push(format!("`{line}` failed: {failed}"));
            }
        }
        review::service::uninstall_service(&file);
        notes.insert(0, format!("service removed ({})", file.path));
    }
    let notes = if notes.is_empty() {
        String::new()
    } else {
        format!("; {}", notes.join("; "))
    };
    LaneEvent::Status(format!(
        "Autoreview off: {APP_NAME} autoreview run and its service review nothing{notes}"
    ))
}

fn enable_autoreview(
    settings: &mut config::settings::SettingsManager,
    service: Option<review::service::ServiceFile>,
    platform: &str,
    run: Runner,
    accounts: Option<Vec<String>>,
    reviewing_as: String,
) -> LaneEvent {
    settings.patch_global_object(
        review::settings::KEY,
        &[
            ("enabled", Some(Value::Bool(true))),
            ("accounts", accounts.map(|accounts| json!(accounts))),
        ],
    );
    let Some(file) = service else {
        return LaneEvent::Status(format!(
            "Autoreview on, reviewing as {reviewing_as}. No user service on {platform}: run {APP_NAME} autoreview run under your own supervisor"
        ));
    };
    if let Err(error) = review::service::install_service(&file) {
        return LaneEvent::Status(format!("Error: {error}"));
    }
    let failures: Vec<String> = file
        .enable
        .iter()
        .filter_map(|line| run_line(run, line).map(|failed| format!("`{line}` failed: {failed}")))
        .collect();
    LaneEvent::Status(if failures.is_empty() {
        format!(
            "Autoreview on, reviewing as {reviewing_as}: the service is started ({}); it reviews pull requests that request or mention the account",
            file.path
        )
    } else {
        format!(
            "Autoreview on, reviewing as {reviewing_as}; the service file is written ({}) but could not be started: {}. Start it by hand: {}",
            file.path,
            failures.join("; "),
            file.enable.join(" && ")
        )
    })
}

/// Answers one `/autoreview` request; `platform` is upstream's (`linux`, `darwin`, ...).
pub fn autoreview(request: AutoreviewRequest, env: &Env, platform: &str, run: Runner) -> LaneEvent {
    let service = user_service(env, platform).ok().flatten();
    let mut settings = config::settings::SettingsManager::create(&env.cwd, &env.agent_dir(), false);
    match request {
        AutoreviewRequest::Status => status_event(&settings, service.as_ref()),
        AutoreviewRequest::Ban { login, account } => ban(env, &login, account.as_deref(), true),
        AutoreviewRequest::Unban { login, account } => ban(env, &login, account.as_deref(), false),
        AutoreviewRequest::Accounts => accounts_event(run),
        AutoreviewRequest::Off => disable_autoreview(&mut settings, service, run),
        AutoreviewRequest::On { accounts, reviewing_as } => {
            enable_autoreview(&mut settings, service, platform, run, accounts, reviewing_as)
        }
    }
}
