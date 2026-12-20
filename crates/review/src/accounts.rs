//! The GitHub accounts autoreview reviews as (`autoreview/accounts.ts`): every account `gh` is logged in to, on
//! every host. A token is read with `gh auth token`, kept in memory, handed to the secret-masking list (a callback
//! here: the host's masking registry), and given to child `gh`/`git` processes only through their environment.
//!
//! Known differences, outside recorded behaviour: object keys of `gh auth status --json` are visited in the
//! file's order (JavaScript visits integer-like host keys first).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ultron_json::{JsonEncode, JsonMap, JsonValue};
use ultron_regex::Regex;

use crate::github::Error;
use crate::runner::{Env, RunOptions, Runner, argv};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Account {
    pub login: String,
    pub host: String,
    /// The account `gh` uses by default on this host.
    pub active: bool,
}

impl JsonEncode for Account {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("login".into(), JsonValue::String(self.login.clone()));
        map.insert("host".into(), JsonValue::String(self.host.clone()));
        if self.active {
            map.insert("active".into(), JsonValue::Bool(true));
        }
        JsonValue::Object(map)
    }
}

impl Account {
    pub fn new(login: &str, host: &str) -> Self {
        Self {
            login: login.into(),
            host: host.into(),
            active: false,
        }
    }
}

pub fn account_key(account: &Account) -> String {
    format!("{}/{}", account.host, account.login)
}

/// `(key, value)` pairs of a JSON value as `Object.entries` lists them (strings by character, arrays by index).
fn entries(value: &JsonValue) -> Vec<(String, JsonValue)> {
    match value {
        JsonValue::Object(map) => map.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        JsonValue::Array(items) => items
            .iter()
            .enumerate()
            .map(|(i, v)| (i.to_string(), v.clone()))
            .collect(),
        JsonValue::String(text) => text
            .chars()
            .enumerate()
            .map(|(i, c)| (i.to_string(), JsonValue::String(c.to_string())))
            .collect(),
        _ => Vec::new(),
    }
}

fn push_account(accounts: &mut Vec<Account>, login: &str, host: &str, active: bool) {
    if !login.is_empty() && !host.is_empty() && !accounts.iter().any(|a| a.login == login && a.host == host) {
        accounts.push(Account {
            login: login.into(),
            host: host.into(),
            active,
        });
    }
}

fn parse_auth_json(parsed: &JsonValue, accounts: &mut Vec<Account>) -> bool {
    let hosts = parsed.get("hosts").filter(|hosts| !hosts.is_null());
    for (host, list) in hosts.map_or_else(Default::default, entries) {
        let JsonValue::Array(list) = list else { continue };
        for entry in list {
            if entry.is_null() {
                return false;
            }
            let state = entry.get("state");
            if let Some(JsonValue::String(login)) = entry.get("login")
                && (state.is_none() || state == Some(&JsonValue::String("success".into())))
            {
                push_account(accounts, login, &host, entry.get("active") == Some(&JsonValue::Bool(true)));
            }
        }
    }
    true
}

/// Accounts from `gh auth status --json hosts`, or from its text form on a `gh` that has no `--json`.
pub fn parse_auth_status(stdout: &str, stderr: &str) -> Vec<Account> {
    let mut accounts: Vec<Account> = Vec::new();
    let parsed = ultron_json::parse(stdout).ok().filter(|v| !v.is_null());
    if let Some(parsed) = parsed
        && parse_auth_json(&parsed, &mut accounts)
    {
        return accounts;
    }
    let pattern = Regex::new(r"Logged in to (\S+) (?:account|as) (\S+)").expect("static pattern");
    for line in format!("{stdout}\n{stderr}").split('\n') {
        if let Some(found) = pattern.captures(line)
            && let (Some(host), Some(login)) = (found.get(1), found.get(2))
        {
            push_account(&mut accounts, login.as_str(), host.as_str(), false);
        }
    }
    accounts
}

/// The logged-in accounts, restricted to `only` (logins, or `host/login`) when given.
pub fn list_accounts(runner: &dyn Runner, only: Option<&[String]>) -> Result<Vec<Account>, Error> {
    let options = RunOptions::default();
    let mut result = runner.run(&argv(&["gh", "auth", "status", "--json", "hosts"]), &options);
    if result.code == 127 {
        return Err(Error::Other(
            "ultron autoreview needs the GitHub CLI (gh), which is not installed".into(),
        ));
    }
    if result.code != 0 || !jsrt::string::trim(&result.stdout).starts_with('{') {
        result = runner.run(&argv(&["gh", "auth", "status"]), &options);
    }
    let accounts = parse_auth_status(&result.stdout, &result.stderr);
    let Some(only) = only.filter(|only| !only.is_empty()) else {
        return Ok(accounts);
    };
    let wanted: Vec<String> = only.iter().map(|item| item.to_lowercase()).collect();
    Ok(accounts
        .into_iter()
        .filter(|account| {
            wanted.contains(&account.login.to_lowercase())
                || wanted.contains(&format!("{}/{}", account.host, account.login).to_lowercase())
        })
        .collect())
}

/// The environment that authenticates a child `gh` or `git` as an account.
pub fn auth_env(account: &Account, token: &str) -> Env {
    let hosted = account.host == "github.com" || account.host.ends_with(".ghe.com");
    let mut env = Env::new();
    env.insert(
        if hosted { "GH_TOKEN" } else { "GH_ENTERPRISE_TOKEN" }.into(),
        token.into(),
    );
    env.insert("GH_HOST".into(), account.host.clone());
    env
}

/// Registers a token with the secret-masking list.
pub type SecretSink = Arc<dyn Fn(&str) + Send + Sync>;

/// Tokens by account, read once and held in memory only.
pub struct TokenStore {
    runner: Arc<dyn Runner>,
    tokens: Mutex<HashMap<String, String>>,
    register: Option<SecretSink>,
}

impl TokenStore {
    pub fn new(runner: Arc<dyn Runner>) -> Self {
        Self {
            runner,
            tokens: Mutex::new(HashMap::new()),
            register: None,
        }
    }

    /// Every token read is also handed to `register` (the secret-masking list).
    pub fn with_secret_sink(mut self, register: SecretSink) -> Self {
        self.register = Some(register);
        self
    }

    pub fn env(&self, account: &Account) -> Result<Env, Error> {
        let key = account_key(account);
        let known = self
            .tokens
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .cloned();
        let token = match known {
            Some(token) => token,
            None => {
                let result = self.runner.run(
                    &argv(&[
                        "gh",
                        "auth",
                        "token",
                        "--user",
                        &account.login,
                        "--hostname",
                        &account.host,
                    ]),
                    &RunOptions::default(),
                );
                let token = jsrt::string::trim(&result.stdout).to_string();
                if result.code != 0 || token.is_empty() {
                    return Err(Error::Other(format!(
                        "gh has no token for {} on {}",
                        account.login, account.host
                    )));
                }
                if let Some(register) = &self.register {
                    register(&token);
                }
                self.tokens
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(key, token.clone());
                token
            }
        };
        Ok(auth_env(account, &token))
    }

    /// Forget a token (after an authentication failure, so the next call reads it again).
    pub fn forget(&self, account: &Account) {
        self.tokens
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&account_key(account));
    }
}
