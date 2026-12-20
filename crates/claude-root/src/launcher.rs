//! `ultron claude [options] [claude args...]` (launcher.ts): Claude Code as the root agent of Ultron. It finds
//! `claude`, checks the login with `claude auth status --json` (it never touches credential files), checks the flags
//! it needs, and runs Claude Code with Ultron's REPL as its one MCP server (`--strict-mcp-config --mcp-config`), no
//! built-in tools (`--tools "" --allowedTools mcp__ultron__rlm`), the Claude guide as its system prompt, no user or
//! project Claude Code settings (`--setting-sources ""`), Ultron's hooks (`--settings`) and
//! `--dangerously-skip-permissions` (see [`crate::claude_cli::skip_permissions_args`]). Other arguments go to
//! `claude` unchanged. `--print-config` prints the command instead of running it, with the configs inline.

use crate::claude_cli::{self, ClaudeAuthStatus, REQUIRED_CLAUDE_FLAGS, resolve_claude_binary};
use crate::control::socket_path_for;
use crate::guide::{
    Audience, CLAUDE_RLM_TOOL, GuideOptions, PromptResources, ResourceFlags, claude_system_prompt,
    describe_prompt_resources,
};
use crate::hooks::{HERDR_HOOKS, HookEvent, SESSION_HOOKS};
use crate::self_cmd::{SelfCommand, shell_command};
use crate::{Ctx, UsageError};
use config::providers::CLAUDE_CODE_DEFAULT_MODEL;
use jsrt::string::shell_quote;
use ultron_json::{JsonMap as Map, JsonValue as Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub const HELP: &str = "Usage: ultron claude [options] [claude args...]

Run Claude Code as the root agent of Ultron: its only tool is Ultron's REPL (rlm).

Options (before any claude args, or anywhere before --):
  --print-config         Print the claude command and its config instead of running it
  --keep-mcp             Also load your own Claude Code MCP servers (default: only Ultron's)
  --keep-settings        Load your user/project Claude Code settings and CLAUDE.md (default: none)
  --no-hooks             No Ultron hooks (no automatic memory, events only in rlm results)
  --no-context-files, -nc  Leave AGENTS.md / CLAUDE.md out of the system prompt (included by default, as in ultron)
  --no-skills, -ns       Leave your skills out of the system prompt (listed by default, as in ultron)
  --watch                Open `ultron watch` in a tmux split (inside tmux)
  --orchestrator         Top-level orchestrator mode (plan & delegate only; repo writes blocked on root lane)
  --no-orchestrator      Disable orchestrator mode for this session (hands-on founder mode)
  --frame-model <p/m>    Model of rlm.map/rlm.infer frames (default claude-code/claude-opus-5-5)
  --children <mode>      rlm.spawn subagents: claude (Claude Code processes, default) or ultron
  --child-model <alias>  Claude Code model of claude subagents (default claude-opus-5-5)
  --help                 This help

Claude Code itself runs claude-opus-5-5 unless you pass --model (or set ULTRON_CLAUDE_MODEL).
Everything else is passed to claude (for example -p \"prompt\", --model sonnet, --resume <id>).";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LauncherOptions {
    pub print_config: bool,
    pub keep_mcp: bool,
    pub keep_settings: bool,
    pub watch: bool,
    pub orchestrator: bool,
    pub no_orchestrator: bool,
    pub hooks: bool,
    pub no_context_files: bool,
    pub no_skills: bool,
    pub frame_model: Option<String>,
    pub children: Option<crate::settings::ChildrenMode>,
    pub child_model: Option<String>,
    /// Claude Code model of the root when neither `--model` nor ULTRON_CLAUDE_MODEL names one (`claudeCode.model`).
    pub root_model: Option<String>,
    pub claude_args: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CommonLauncherOptions {
    pub print_config: bool,
    pub watch: bool,
    pub orchestrator: bool,
    pub no_orchestrator: bool,
    pub hooks: bool,
    pub no_context_files: bool,
    pub no_skills: bool,
    pub frame_model: Option<String>,
    pub children: Option<crate::settings::ChildrenMode>,
    pub child_model: Option<String>,
    pub passthrough_args: Vec<String>,
}

fn next_arg_value(args: &[String], index: &mut usize, flag: &str) -> Result<String, UsageError> {
    let next = args
        .get(*index + 1)
        .ok_or_else(|| UsageError(format!("{flag} needs a value")))?;
    *index += 1;
    Ok(next.clone())
}

fn parse_children_mode(args: &[String], index: &mut usize) -> Result<crate::settings::ChildrenMode, UsageError> {
    let raw = next_arg_value(args, index, "--children")?;
    crate::settings::ChildrenMode::parse(&raw).ok_or_else(|| UsageError("--children must be claude or ultron".into()))
}

pub(crate) fn format_launch_command(bin: &str, args: &[String], env: &[(String, String)]) -> String {
    let env_prefix: String = env.iter().map(|(k, v)| format!("{k}={} ", shell_quote(v))).collect();
    let command = std::iter::once(bin)
        .chain(args.iter().map(String::as_str))
        .map(shell_quote)
        .collect::<Vec<_>>()
        .join(" ");
    format!("{env_prefix}{command}")
}

pub(crate) fn env_json_map(env: &[(String, String)]) -> Map {
    env.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect()
}

fn apply_common_bool_flag(arg: &str, options: &mut CommonLauncherOptions) -> bool {
    match arg {
        "--print-config" => options.print_config = true,
        "--watch" => options.watch = true,
        "--orchestrator" => {
            options.orchestrator = true;
            options.no_orchestrator = false;
        }
        "--no-orchestrator" => {
            options.no_orchestrator = true;
            options.orchestrator = false;
        }
        "--no-hooks" => options.hooks = false,
        "--no-context-files" | "-nc" => options.no_context_files = true,
        "--no-skills" | "-ns" => options.no_skills = true,
        _ => return false,
    }
    true
}

fn apply_common_value_flag(
    arg: &str,
    args: &[String],
    index: &mut usize,
    options: &mut CommonLauncherOptions,
) -> Result<bool, UsageError> {
    match arg {
        "--frame-model" => options.frame_model = Some(next_arg_value(args, index, arg)?),
        "--child-model" => options.child_model = Some(next_arg_value(args, index, arg)?),
        "--children" => options.children = Some(parse_children_mode(args, index)?),
        _ => return Ok(false),
    }
    Ok(true)
}

pub(crate) fn parse_common_args(
    args: &[String],
    mut handle_extra: impl FnMut(&str) -> bool,
) -> Result<Option<CommonLauncherOptions>, UsageError> {
    let mut options = CommonLauncherOptions {
        hooks: true,
        ..CommonLauncherOptions::default()
    };
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if arg == "--" {
            options.passthrough_args.extend(args[index + 1..].iter().cloned());
            break;
        }
        if matches!(arg, "--help" | "-h") {
            return Ok(None);
        }
        let handled = apply_common_bool_flag(arg, &mut options)
            || handle_extra(arg)
            || apply_common_value_flag(arg, args, &mut index, &mut options)?;
        if !handled {
            options.passthrough_args.push(arg.to_string());
        }
        index += 1;
    }
    Ok(Some(options))
}

/// Split `ultron claude` arguments into Ultron's options and claude's; `None` for `--help`.
pub fn parse_launcher_args(args: &[String]) -> Result<Option<LauncherOptions>, UsageError> {
    let mut keep_mcp = false;
    let mut keep_settings = false;
    let Some(common) = parse_common_args(args, |arg| match arg {
        "--keep-mcp" => {
            keep_mcp = true;
            true
        }
        "--keep-settings" => {
            keep_settings = true;
            true
        }
        _ => false,
    })?
    else {
        return Ok(None);
    };
    Ok(Some(LauncherOptions {
        print_config: common.print_config,
        keep_mcp,
        keep_settings,
        watch: common.watch,
        orchestrator: common.orchestrator,
        no_orchestrator: common.no_orchestrator,
        hooks: common.hooks,
        no_context_files: common.no_context_files,
        no_skills: common.no_skills,
        frame_model: common.frame_model,
        children: common.children,
        child_model: common.child_model,
        root_model: None,
        claude_args: common.passthrough_args,
    }))
}

/// Everything `claude` is started with.
#[derive(Clone, Debug, PartialEq)]
pub struct ClaudeLaunch {
    pub claude: String,
    pub args: Vec<String>,
    /// Environment added to the process's own.
    pub env: Vec<(String, String)>,
    /// Files the args refer to, by path, in the order written.
    pub files: Vec<(PathBuf, String)>,
    pub socket: String,
    pub watch_command: String,
    /// The system prompt's length in UTF-16 code units (JS `length`).
    pub prompt_chars: usize,
}

/// What [`build_claude_launch`] needs.
pub struct LaunchInput<'a> {
    pub claude: &'a str,
    pub flags: &'a BTreeSet<String>,
    pub self_cmd: &'a SelfCommand,
    pub options: &'a LauncherOptions,
    pub cwd: &'a str,
    /// The session's private temp directory (files inline when `None`).
    pub dir: Option<&'a Path>,
    pub socket: &'a str,
    pub var: &'a dyn Fn(&str) -> Option<String>,
    pub date: String,
    pub platform: &'a str,
    pub resources: &'a PromptResources,
    pub bundled_skills: Option<&'a Path>,
    pub hints: bool,
    pub skip_permissions: Vec<String>,
    /// The kernel APIs the guide names (crate::guide::runtime_apis); none: the TypeScript guide's set.
    pub apis: Option<&'a resources::runtime_guide::RuntimeGuideOptions>,
}

/// The Claude Code model the root runs on: a `--model` among the claude args (`None`: it is there, and goes to
/// `claude` as given), else ULTRON_CLAUDE_MODEL, `claudeCode.model`, the default.
fn root_model(options: &LauncherOptions, var: &dyn Fn(&str) -> Option<String>) -> (String, bool) {
    let args = &options.claude_args;
    let named = args
        .iter()
        .enumerate()
        .find_map(|(index, arg)| match arg.strip_prefix("--model=") {
            Some(value) => Some(value.to_string()),
            None => (arg == "--model").then(|| args.get(index + 1).cloned().unwrap_or_default()),
        });
    match named {
        Some(model) => (model, true),
        None => (
            var(config::env::CLAUDE_MODEL_ENV)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .or_else(|| options.root_model.clone())
                .unwrap_or_else(|| CLAUDE_CODE_DEFAULT_MODEL.into()),
            false,
        ),
    }
}

fn build_claude_mcp_config(input: &LaunchInput, root: Option<&String>, wake_hooks: bool) -> String {
    let options = input.options;
    let self_cmd = input.self_cmd;
    let mut mcp_args: Vec<String> = self_cmd.args.clone();
    mcp_args.extend(["mcp", "--no-instructions", "--socket", input.socket].map(String::from));
    let children = options.children.map(|mode| mode.as_str().to_string());
    for (flag, value) in [
        ("--frame-model", options.frame_model.as_ref()),
        ("--children", children.as_ref()),
        ("--child-model", options.child_model.as_ref()),
        ("--root-model", root),
    ] {
        if let Some(value) = value {
            mcp_args.extend([flag.to_string(), value.clone()]);
        }
    }
    if options.no_context_files {
        mcp_args.push("--no-context-files".into());
    }
    if options.no_skills {
        mcp_args.push("--no-skills".into());
    }
    if options.orchestrator {
        mcp_args.push("--orchestrator".into());
    } else if options.no_orchestrator {
        mcp_args.push("--no-orchestrator".into());
    }
    if crate::guide::wakes(input.var, wake_hooks) {
        mcp_args.push("--wake".into());
    }
    jsrt::json::stringify(&json!({
        "mcpServers": {"ultron": {"type": "stdio", "command": self_cmd.command, "args": mcp_args}}
    }))
}

fn build_claude_settings(input: &LaunchInput, wake_hooks: bool) -> String {
    let command =
        |event: HookEvent| shell_command(input.self_cmd, &["hook", event.command(), "--socket", input.socket]);
    let hook = |event: HookEvent| json!({"hooks": [{"type": "command", "command": command(event), "timeout": event.timeout_secs()}]});
    let mut settings = Map::new();
    settings.insert("permissions".into(), json!({"allow": [CLAUDE_RLM_TOOL]}));
    if input.options.hooks {
        use crate::json_ext::JsonExt;
        let mut hooks = json!({});
        for event in SESSION_HOOKS {
            hooks.set(event.claude_event(), json!([hook(event)]));
        }
        if crate::guide::wakes(input.var, wake_hooks) {
            let wait = HookEvent::WaitEvents;
            hooks.set(
                wait.claude_event(),
                json!([{"matcher": CLAUDE_RLM_TOOL, "hooks": [{
                    "type": "command",
                    "command": command(wait),
                    "async": true,
                    "asyncRewake": true,
                    "timeout": wait.timeout_secs(),
                }]}]),
            );
        }
        if herdr::detect(input.var, None).is_some() {
            for event in HERDR_HOOKS {
                hooks.set(event.claude_event(), json!([hook(event)]));
            }
        }
        settings.insert("hooks".into(), hooks);
    }
    jsrt::json::stringify(&Value::Object(settings))
}

fn build_claude_cli_args(
    input: &LaunchInput,
    mcp_arg: String,
    settings_arg: String,
    prompt_arg: Result<String, String>,
    model: Option<String>,
) -> Vec<String> {
    let options = input.options;
    let mut args: Vec<String> = Vec::new();
    if !options.keep_mcp {
        args.push("--strict-mcp-config".into());
    }
    args.extend(["--mcp-config".into(), mcp_arg]);
    args.extend(["--tools", "", "--allowedTools", CLAUDE_RLM_TOOL].map(String::from));
    match prompt_arg {
        Ok(path) => args.extend(["--system-prompt-file".into(), path]),
        Err(inline) => args.extend(["--system-prompt".into(), inline]),
    }
    args.extend(["--settings".into(), settings_arg]);
    if !options.keep_settings {
        args.extend(["--setting-sources".into(), String::new()]);
    }
    if input.flags.contains("dangerously-skip-permissions") {
        args.extend(input.skip_permissions.iter().cloned());
    }
    if let Some(model) = model {
        args.extend(["--model".into(), model]);
    }
    args.extend(options.claude_args.iter().cloned());
    args
}

fn build_claude_env(var: &dyn Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    let mut env = Vec::new();
    if var("MCP_TOOL_TIMEOUT").is_none_or(|v| v.is_empty()) {
        env.push(("MCP_TOOL_TIMEOUT".to_string(), (2 * 60 * 60 * 1000).to_string()));
    }
    if var("CLAUDE_CODE_MCP_AUTO_BACKGROUND_MS").is_none_or(|v| v.is_empty()) {
        env.push(("CLAUDE_CODE_MCP_AUTO_BACKGROUND_MS".to_string(), "0".to_string()));
    }
    env
}

/// `buildClaudeLaunch`. Unlike TypeScript, the server is told the root's model (`--root-model`, when it is not the
/// default): Ultron children that name no model run on it (crate::mcp_server::subscription_model).
pub fn build_claude_launch(input: &LaunchInput) -> ClaudeLaunch {
    let options = input.options;
    let (model, model_in_args) = root_model(options, input.var);
    let root = (model.trim() != CLAUDE_CODE_DEFAULT_MODEL).then(|| model.trim().to_string());
    let print = options.claude_args.iter().any(|a| a == "-p" || a == "--print");
    let wake_hooks = options.hooks && !print;
    let mcp_config = build_claude_mcp_config(input, root.as_ref(), wake_hooks);
    let settings = build_claude_settings(input, wake_hooks);
    let prompt = claude_system_prompt(
        Audience::Claude,
        &GuideOptions {
            cwd: Some(input.cwd.to_string()),
            platform: Some(input.platform.to_string()),
            date: Some(input.date.clone()),
            allowance: None,
            resources: Some(input.resources),
            bundled_skills: input.bundled_skills,
            wake: crate::guide::wakes(input.var, wake_hooks),
            apis: input.apis,
        },
        input.hints,
    );
    let mut files: Vec<(PathBuf, String)> = Vec::new();
    let mut file = |name: &str, content: &str| -> Option<String> {
        let path = input.dir?.join(name);
        files.push((path.clone(), content.to_string()));
        Some(path.display().to_string())
    };
    let mcp_path = file("mcp.json", &mcp_config);
    let settings_path = file("settings.json", &settings);
    let prompt_path = input
        .flags
        .contains("system-prompt-file")
        .then(|| file("system-prompt.md", &prompt))
        .flatten();
    let prompt_chars = prompt.encode_utf16().count();
    let prompt_arg = prompt_path.ok_or(prompt);
    let args = build_claude_cli_args(
        input,
        mcp_path.unwrap_or(mcp_config),
        settings_path.unwrap_or(settings),
        prompt_arg,
        (!model_in_args).then_some(model),
    );
    ClaudeLaunch {
        claude: input.claude.to_string(),
        args,
        env: build_claude_env(input.var),
        files,
        socket: input.socket.to_string(),
        watch_command: shell_command(input.self_cmd, &["watch", "--socket", input.socket]),
        prompt_chars,
    }
}

/// `requireClaude`: the binary and its flags, or why `ultron claude` cannot use it.
fn require_claude(var: &dyn Fn(&str) -> Option<String>) -> Result<(String, BTreeSet<String>), String> {
    let claude = resolve_claude_binary(var).ok_or(
        "Claude Code (`claude`) is not on PATH. Install it (https://claude.com/claude-code) or set ULTRON_CLAUDE_BIN.",
    )?;
    let flags = claude_cli::claude_flags(&claude);
    let missing: Vec<String> = REQUIRED_CLAUDE_FLAGS
        .iter()
        .filter(|f| !flags.contains(**f))
        .map(|f| format!("--{f}"))
        .collect();
    let version = claude_cli::claude_version(&claude);
    if !missing.is_empty() {
        return Err(format!(
            "{claude}{} lacks {}; update Claude Code (`claude update`).",
            version.map_or_else(String::new, |v| format!(" {v}")),
            missing.join(", ")
        ));
    }
    Ok((claude, flags))
}

/// A launch id: `L-<ms base 36>-<8 hex>`.
fn launch_id() -> String {
    format!(
        "L-{}-{}",
        base36(jsrt::date::now_ms() as u64),
        jsrt::random::random_hex(4)
    )
}

pub fn base36(mut n: u64) -> String {
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    loop {
        out.push(digits[(n % 36) as usize]);
        n /= 36;
        if n == 0 {
            break;
        }
    }
    out.reverse();
    String::from_utf8(out).expect("ascii digits")
}

fn print_claude_config(
    out: &mut dyn std::io::Write,
    claude: &str,
    auth: &ClaudeAuthStatus,
    launch: &ClaudeLaunch,
    resources: &PromptResources,
    socket: &Path,
) -> Result<i32, String> {
    let mut system_prompt = Map::new();
    system_prompt.insert("chars".into(), launch.prompt_chars.into());
    if let Value::Object(described) = describe_prompt_resources(resources) {
        for (k, v) in described {
            system_prompt.insert(k, v);
        }
    }
    let printed = json!({
        "claude": claude,
        "auth": {"loggedIn": auth.logged_in, "method": auth.describe()},
        "args": launch.args,
        "env": env_json_map(&launch.env),
        "socket": socket.display().to_string(),
        "watch": launch.watch_command,
        "systemPrompt": system_prompt,
        "command": format_launch_command(claude, &launch.args, &launch.env),
    });
    writeln!(out, "{}", ultron_json::stringify_pretty(&printed)).map_err(|e| e.to_string())?;
    Ok(0)
}

fn create_claude_launch_dir(
    var: &dyn Fn(&str) -> Option<String>,
    print_config: bool,
) -> Result<Option<PathBuf>, String> {
    if print_config {
        return Ok(None);
    }
    let base = jsrt::fs::temp_dir_for(var);
    let dir =
        config::paths::private_temp_dir(&base, "ultron-claude-").map_err(|e| format!("{}: {e}", base.display()))?;
    Ok(Some(dir))
}

fn write_files_and_exec(
    parsed: &LauncherOptions,
    self_cmd: &SelfCommand,
    launch: &ClaudeLaunch,
    dir: &Path,
    var: &dyn Fn(&str) -> Option<String>,
    out: &mut dyn std::io::Write,
    err: &mut dyn std::io::Write,
) -> Result<i32, String> {
    write_launch_files(&launch.files)?;
    let interactive = !parsed.claude_args.iter().any(|a| a == "-p" || a == "--print");
    open_watch_pane(
        parsed.watch,
        interactive,
        self_cmd,
        &launch.socket,
        &launch.watch_command,
        var,
        err,
    )?;
    let _ = err.flush();
    let _ = out.flush();
    Ok(exec_with_cleanup(
        &ExecSpec {
            label: "ultron claude",
            cleanup_name: "ultron-claude-cleanup",
            program: &launch.claude,
            args: &launch.args,
            env: &launch.env,
        },
        &[dir],
        err,
    ))
}

fn require_authenticated_claude(
    var: &dyn Fn(&str) -> Option<String>,
    print_config: bool,
) -> Result<(String, BTreeSet<String>, ClaudeAuthStatus), String> {
    let (claude, flags) = require_claude(var)?;
    let auth: ClaudeAuthStatus = claude_cli::claude_auth_status(&claude)?;
    if !auth.logged_in && !print_config {
        return Err("Claude Code is not logged in. Run `claude auth login` (or `claude`, then /login) first.".into());
    }
    Ok((claude, flags, auth))
}

/// `ultron claude ...`; returns the exit code (or replaces this process with Claude Code).
pub fn run(
    argv: &[String],
    ctx: &Ctx,
    out: &mut dyn std::io::Write,
    err: &mut dyn std::io::Write,
) -> Result<i32, String> {
    let Some(mut parsed) = parse_launcher_args(argv).map_err(|e| e.0)? else {
        writeln!(out, "{HELP}").map_err(|e| e.to_string())?;
        return Ok(0);
    };
    let var = &*ctx.env.var;
    let claude_settings = crate::settings::ClaudeCodeSettings::load(&ctx.env.cwd, &ctx.env.agent_dir());
    if parsed.root_model.is_none() {
        parsed.root_model = claude_settings.model.clone();
    }
    let (claude, flags, auth) = require_authenticated_claude(var, parsed.print_config)?;
    let self_cmd = crate::self_cmd::self_command(var)?;
    let cwd = ctx.env.cwd.display().to_string();
    let socket = socket_path_for(&launch_id(), &crate::control::control_dir(var)?);
    let bundled = ctx.bundled_skills();
    let mut resources = crate::guide::load_prompt_resources(
        &ctx.env,
        bundled.as_deref(),
        ResourceFlags {
            no_context_files: parsed.no_context_files,
            no_skills: parsed.no_skills,
        },
    );
    if parsed.orchestrator {
        resources.orchestrator = true;
    } else if parsed.no_orchestrator {
        resources.orchestrator = false;
    }
    let skip = claude_cli::skip_permissions_args(var, claude_cli::current_uid(), claude_settings.skip_permissions);
    let apis = crate::guide::runtime_apis(&ctx.env);
    let dir = create_claude_launch_dir(var, parsed.print_config)?;
    let launch = build_claude_launch(&LaunchInput {
        claude: &claude,
        flags: &flags,
        self_cmd: &self_cmd,
        options: &parsed,
        cwd: &cwd,
        dir: dir.as_deref(),
        socket: &socket.display().to_string(),
        var,
        date: crate::guide::utc_date(),
        platform: jsrt::process::platform(),
        resources: &resources,
        bundled_skills: bundled.as_deref(),
        hints: session_core::compose::hints(var),
        skip_permissions: skip,
        apis: Some(&apis),
    });
    match dir {
        None => print_claude_config(out, &claude, &auth, &launch, &resources, &socket),
        Some(dir) => write_files_and_exec(&parsed, &self_cmd, &launch, &dir, var, out, err),
    }
}

/// Opens `ultron watch` in a tmux split or `herdr-app` right pane when `--watch` is requested, else prints the watch
/// command to stderr.
pub(crate) fn open_watch_pane(
    watch: bool,
    interactive: bool,
    self_cmd: &SelfCommand,
    socket: &str,
    watch_command: &str,
    var: &dyn Fn(&str) -> Option<String>,
    err: &mut dyn std::io::Write,
) -> Result<(), String> {
    if watch && var("TMUX").is_some_and(|v| !v.is_empty()) {
        let _ = proc_shim::command::Command::new("tmux")
            .args(["split-window", "-h", "-d", watch_command])
            .stdin(proc_shim::command::Stdio::null())
            .stdout(proc_shim::command::Stdio::null())
            .stderr(proc_shim::command::Stdio::null())
            .status();
        return Ok(());
    }
    if watch && var("HC_TERMINAL_ID").is_some_and(|v| !v.trim().is_empty()) {
        let mut watch_argv = vec![self_cmd.command.clone()];
        watch_argv.extend(self_cmd.args.iter().cloned());
        watch_argv.extend(["watch".into(), "--socket".into(), socket.to_string()]);
        let argv_json = ultron_json::to_json_string(&watch_argv);
        let opened = proc_shim::command::Command::new("herdr-app")
            .args(["do", "terminal.open", "--place", "right", "--argv", &argv_json])
            .stdin(proc_shim::command::Stdio::null())
            .stdout(proc_shim::command::Stdio::null())
            .stderr(proc_shim::command::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if opened {
            return Ok(());
        }
    }
    if interactive || watch {
        writeln!(err, "Ultron RLM view: {watch_command}").map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub(crate) struct ExecSpec<'a> {
    pub label: &'a str,
    pub cleanup_name: &'a str,
    pub program: &'a str,
    pub args: &'a [String],
    pub env: &'a [(String, String)],
}

pub(crate) fn write_launch_files(files: &[(PathBuf, String)]) -> Result<(), String> {
    for (path, content) in files {
        config::paths::write_private(path, content).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}

fn remove_cleanup_paths(paths: &[&Path]) {
    for path in paths {
        if path.is_dir() {
            let _ = std::fs::remove_dir_all(path);
        } else {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Replace this process with the target CLI (so Ctrl-C and the exit status are its own), after starting a detached
/// helper that removes the session's temporary paths once this process id is gone. Returns only when exec fails.
pub(crate) fn exec_with_cleanup(spec: &ExecSpec<'_>, cleanup: &[&Path], err: &mut dyn std::io::Write) -> i32 {
    let pid = std::process::id().to_string();
    let mut shell_args = vec![
        "-c".to_string(),
        "while kill -0 \"$1\" 2>/dev/null; do sleep 1; done; shift; rm -rf -- \"$@\"".to_string(),
        spec.cleanup_name.to_string(),
        pid,
    ];
    shell_args.extend(cleanup.iter().map(|path| path.display().to_string()));
    let _ = proc_shim::command::Command::new("/bin/sh")
        .args(&shell_args)
        .stdin(proc_shim::command::Stdio::null())
        .stdout(proc_shim::command::Stdio::null())
        .stderr(proc_shim::command::Stdio::null())
        .process_group(0)
        .spawn();
    match proc_shim::command::Command::new(spec.program)
        .args(spec.args)
        .envs(spec.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .status()
    {
        Ok(status) => {
            remove_cleanup_paths(cleanup);
            status.code().unwrap_or(1)
        }
        Err(error) => {
            remove_cleanup_paths(cleanup);
            let _ = writeln!(err, "{}: {error}", spec.label);
            1
        }
    }
}
