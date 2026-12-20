//! CLI resolution, capability probing (`--version`, `--help`, `auth status --json`), and empty
//! working directory.

use super::{
    CLAUDE_CODE_ALLOW_THIRD_PARTY_ENV,
    CLAUDE_CODE_BIN_ENV,
    Env,
    PROBE_FAILURE_TTL,
    PROBE_TIMEOUT,
    REQUIRED_FLAGS,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use proc_shim::command::{Command, Stdio};
use std::sync::{LazyLock, Mutex};
use std::time::Instant;
use ultron_json::JsonValue;

static RESOLVED_CLI: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static PROBES: LazyLock<Mutex<HashMap<String, ProbeEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static WORK_DIR: LazyLock<Mutex<Option<PathBuf>>> = LazyLock::new(|| Mutex::new(None));

fn is_executable(file: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(file)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// Resolves `ULTRON_CLAUDE_CODE_BIN`, else the first `claude` on `PATH`. Only a found CLI is
/// cached.
pub fn resolve_claude_cli(env: &Env) -> Result<String, String> {
    let configured = env
        .get(CLAUDE_CODE_BIN_ENV)
        .map(|val| val.trim().to_string())
        .filter(|val| !val.is_empty());
    let path_var = env.get("PATH").map_or("", String::as_str);
    let key = format!("{}\0{path_var}", configured.as_deref().unwrap_or_default());

    if let Some(found) = jsrt::sync::lock(&RESOLVED_CLI).get(&key) {
        return Ok(found.clone());
    }

    let found = match &configured {
        Some(path) => is_executable(Path::new(path)).then(|| path.clone()),
        None => path_var
            .split(':')
            .filter(|dir| !dir.is_empty())
            .map(|dir| Path::new(dir).join("claude"))
            .find(|candidate| is_executable(candidate))
            .map(|path| path.to_string_lossy().into_owned()),
    };

    match found {
        Some(found) => {
            jsrt::sync::lock(&RESOLVED_CLI).insert(key, found.clone());
            Ok(found)
        }
        None => Err(match configured {
            Some(path) => format!(
                "claude-code provider: {CLAUDE_CODE_BIN_ENV}={path} is not an executable file."
            ),
            None => concat!(
                "claude-code provider: the Claude Code CLI (`claude`) was not found on PATH. ",
                "Install Claude Code and run `claude auth login`, or set ULTRON_CLAUDE_CODE_BIN.",
            )
            .into(),
        }),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ClaudeCliCapabilities {
    pub version: String,
    pub flags: HashSet<String>,
    pub warnings: Vec<String>,
}

struct ProbeEntry {
    result: Result<ClaudeCliCapabilities, String>,
    at: Instant,
}

struct ExecResult {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn exec_cli(bin: &str, args: &[&str], env: &Env, cwd: &Path) -> Result<ExecResult, String> {
    let bound = signals::child::Bound {
        timeout: Some(PROBE_TIMEOUT),
        ..Default::default()
    };
    let output = signals::child::run(
        Command::new(bin)
            .args(args)
            .env_clear()
            .envs(env)
            .current_dir(cwd)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
        None,
        bound,
    )
    .map_err(|err| format!("claude-code provider: could not run {bin} {}: {err}", args.join(" ")))?;

    Ok(ExecResult {
        code: output.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

fn is_flag_start(chars: &[char], index: usize) -> bool {
    let boundary = index == 0 || chars[index - 1].is_whitespace() || chars[index - 1] == ',';
    boundary
        && chars.get(index) == Some(&'-')
        && chars.get(index + 1) == Some(&'-')
        && chars.get(index + 2).is_some_and(char::is_ascii_alphabetic)
}

fn scan_flag_chars(chars: &[char], mut pos: usize) -> usize {
    while chars
        .get(pos)
        .is_some_and(|ch| ch.is_ascii_alphanumeric() || *ch == '-')
    {
        pos += 1;
    }
    pos
}

fn parse_optional_suffix(chars: &[char], start: usize, flag: &str) -> Option<(String, usize)> {
    if chars.get(start) != Some(&'[') || chars.get(start + 1) != Some(&'-') {
        return None;
    }
    let end = scan_flag_chars(chars, start + 2);
    if end > start + 2 && chars.get(end) == Some(&']') {
        let suffix = chars[start + 1..end]
            .iter()
            .collect::<String>()
            .to_lowercase();
        return Some((format!("{flag}{suffix}"), end + 1));
    }
    None
}

fn push_unique(flags: &mut Vec<String>, flag: String) {
    if !flags.contains(&flag) {
        flags.push(flag);
    }
}

/// Extracts long `--flag` names from `claude --help` output, lower-cased.
pub fn parse_help_flags(help: &str) -> Vec<String> {
    let mut flags = Vec::new();
    let chars: Vec<char> = help.chars().collect();
    let mut index = 0;

    while index + 2 < chars.len() + 1 {
        if !is_flag_start(&chars, index) {
            index += 1;
            continue;
        }
        let mut end = scan_flag_chars(&chars, index + 3);
        let flag = chars[index..end].iter().collect::<String>().to_lowercase();
        push_unique(&mut flags, flag.clone());
        if let Some((expanded, next)) = parse_optional_suffix(&chars, end, &flag) {
            push_unique(&mut flags, expanded);
            end = next;
        }
        index = end;
    }

    flags
}

pub(super) fn tail(text: &str, limit: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() > limit {
        String::from_utf16_lossy(&units[units.len() - limit..])
    } else {
        text.to_string()
    }
}

fn extract_version(stdout: &str) -> String {
    stdout
        .lines()
        .rfind(|line| !line.trim().is_empty())
        .and_then(|line| line.split_whitespace().next())
        .filter(|ver| !ver.is_empty())
        .unwrap_or("unknown")
        .to_string()
}

fn parse_auth_status(auth_run: &ExecResult) -> Result<JsonValue, String> {
    let auth_text = auth_run.stdout.trim();
    let auth = ultron_json::parse(auth_text)
        .ok()
        .or_else(|| {
            let offset = auth_text.find("\n{")?;
            ultron_json::parse(&auth_text[offset..]).ok()
        })
        .filter(|val| val.get("loggedIn").is_some_and(JsonValue::is_boolean));

    let Some(auth) = auth else {
        let text = if auth_run.stderr.is_empty() {
            &auth_run.stdout
        } else {
            &auth_run.stderr
        };
        let code = auth_run
            .code
            .map_or_else(|| "null".to_string(), |num| num.to_string());
        let preview = tail(text, 500);
        return Err(format!(
            concat!(
                "claude-code provider: `claude auth status --json` did not report ",
                "a login state (exit {}): {}",
            ),
            code, preview,
        ));
    };

    if auth.get("loggedIn") != Some(&JsonValue::Bool(true)) {
        return Err(concat!(
            "claude-code provider: the Claude Code CLI is not logged in. ",
            "Run `claude auth login` (or `claude` and /login) and try again.",
        )
        .into());
    }
    Ok(auth)
}

fn check_auth_warnings(auth: &JsonValue, env: &Env) -> Result<Vec<String>, String> {
    let mut warnings = Vec::new();
    if let Some(provider) = auth
        .get("apiProvider")
        .and_then(JsonValue::as_str)
        .filter(|prov| !prov.is_empty() && *prov != "firstParty")
    {
        let message = format!(
            "the Claude Code CLI is configured for {provider}, not a first-party Anthropic login"
        );
        let allowed = env
            .get(CLAUDE_CODE_ALLOW_THIRD_PARTY_ENV)
            .map(String::as_str)
            == Some("1");
        if !allowed {
            return Err(format!(
                concat!(
                    "claude-code provider: {}. ",
                    "Set {}=1 to use it anyway.",
                ),
                message, CLAUDE_CODE_ALLOW_THIRD_PARTY_ENV,
            ));
        }
        warnings.push(message);
    }

    if let Some(method) = auth
        .get("authMethod")
        .and_then(JsonValue::as_str)
        .filter(|item| !item.is_empty() && *item != "claude.ai")
    {
        warnings.push(format!(
            concat!(
                "the Claude Code CLI authenticates with {}, not a claude.ai ",
                "subscription login; calls may be billed to that account",
            ),
            method,
        ));
    }

    Ok(warnings)
}

fn probe_cli(bin: &str, env: &Env, cwd: &Path) -> Result<ClaudeCliCapabilities, String> {
    let version_run = exec_cli(bin, &["--version"], env, cwd)?;
    let help_run = exec_cli(bin, &["--help"], env, cwd)?;
    let auth_run = exec_cli(bin, &["auth", "status", "--json"], env, cwd)?;
    let version = extract_version(&version_run.stdout);
    let flags: HashSet<String> = parse_help_flags(&help_run.stdout).into_iter().collect();

    let missing: Vec<&str> = REQUIRED_FLAGS
        .iter()
        .copied()
        .filter(|flag| !flags.contains(*flag))
        .collect();
    if !missing.is_empty() {
        let missing_list = missing.join(", ");
        return Err(format!(
            concat!(
                "claude-code provider: the installed Claude Code CLI ({}, version {}) ",
                "does not support {} (not listed in `claude --help`). ",
                "Update Claude Code (`claude update`).",
            ),
            bin, version, missing_list,
        ));
    }

    let auth = parse_auth_status(&auth_run)?;
    let warnings = check_auth_warnings(&auth, env)?;
    Ok(ClaudeCliCapabilities {
        version,
        flags,
        warnings,
    })
}

/// Probes once per CLI binary and config dir; failures retry after a short TTL.
pub async fn ensure_claude_cli(
    bin: &str,
    env: &Env,
    cwd: &Path,
) -> Result<ClaudeCliCapabilities, String> {
    let config_dir = env.get("CLAUDE_CONFIG_DIR").map_or("", String::as_str);
    let key = format!("{bin}\0{config_dir}");
    if let Some(entry) = jsrt::sync::lock(&PROBES).get(&key)
        && (entry.result.is_ok() || entry.at.elapsed() < PROBE_FAILURE_TTL)
    {
        return entry.result.clone();
    }

    let bin_owned = bin.to_string();
    let env_owned = env.clone();
    let cwd_owned = cwd.to_path_buf();
    let result = ultron_async::spawn_blocking(move || probe_cli(&bin_owned, &env_owned, &cwd_owned))
        .await
        .ok_or_else(|| "claude-code provider: CLI probe task failed unexpectedly".to_string())?;

    jsrt::sync::lock(&PROBES).insert(
        key,
        ProbeEntry {
            result: result.clone(),
            at: Instant::now(),
        },
    );
    result
}

/// One empty directory per user so no project `CLAUDE.md` or settings sit near the call.
pub fn empty_work_dir() -> Result<PathBuf, String> {
    let mut guard = jsrt::sync::lock(&WORK_DIR);
    if let Some(dir) = guard.as_ref() {
        return Ok(dir.clone());
    }

    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let user = std::fs::metadata("/proc/self")
        .map_or_else(|_| "user".into(), |meta| meta.uid().to_string());
    let dir = jsrt::fs::temp_dir().join(format!("ultron-claude-code-{user}"));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(|err| err.to_string())?;
    *guard = Some(dir.clone());
    Ok(dir)
}

pub(super) fn reset_probe_state() {
    jsrt::sync::lock(&RESOLVED_CLI).clear();
    jsrt::sync::lock(&PROBES).clear();
    *jsrt::sync::lock(&WORK_DIR) = None;
}
