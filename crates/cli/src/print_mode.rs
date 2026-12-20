//! Print mode (`-p`) and `--mode json` through the native architecture (native-command.ts): this process starts its
//! own server generation for the instance (crates/daemon), the session runs in a session worker process (the
//! session actor of crates/session-core: the lane, its host stack, the format-4 journal), and the client runtime
//! (crates/client) creates or attaches the session, prompts it and follows its transcript. There is no in-process
//! mode, as TypeScript has none.

use crate::json_ext::JsonExt;
use crate::Env;
use crate::args::Args;
use crate::client::runtime::{ClientCommand, ClientResult, RunOptions, run_client_with};
use crate::client::session::{Start, Started};
use daemon::server::{ServerOptions, start_foreground_server};
use daemon::workers::WorkerModel;
use protocol::Route;

use session_core::ModelFlags;
use session_journal::repo::Metadata;
use std::sync::Arc;

/// `traceStartup(label)` with the run's `ULTRON_STARTUP_TRACE` (crate::startup_trace's format).
pub fn trace_startup(env: &Env, label: &str) {
    session_core::startup_trace::trace_startup((env.var)(session_core::startup_trace::TRACE_ENV).as_deref(), label);
}

/// Which session a prompted run uses.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// A new session (with this id when given).
    New { id: Option<String> },
    /// An existing session, continued.
    Open(Metadata),
    /// A copy of an existing session's whole tree, continued.
    Fork(Metadata),
    /// `--no-session`: the session is removed when the run ends.
    Ephemeral,
}

/// What a prompted run produced: the final assistant text, its server and its session, and the route notices of
/// its answers (shown on stderr).
pub struct Prompted {
    pub text: String,
    pub server_id: String,
    pub session_id: String,
    pub notices: Vec<String>,
}

/// The Claude subscription route notices (`details.notice` of a `claude_subscription_route` diagnostic: "Claude
/// subscription limit reached; using API credits until <time>", or the switch back) on the assistant messages a
/// session file gained after `offset` bytes.
pub fn route_notices(path: &std::path::Path, offset: u64) -> Vec<String> {
    let mut notices = Vec::new();
    for write in session_journal::io::writes_after(path, offset) {
        if write.at("type").as_str() == Some("message")
            && let Some(notice) = interactive::lane::route_notice(write.at("message"))
            && !notices.contains(&notice)
        {
            notices.push(notice);
        }
    }
    notices
}

/// The model flags of the command line.
pub fn flags(parsed: &Args) -> ModelFlags {
    ModelFlags {
        provider: parsed.provider.clone(),
        model: parsed.model.clone(),
        api_key: parsed.api_key.clone(),
        thinking: parsed.thinking.clone(),
        models: parsed.models.clone(),
    }
}

/// `--provider`/`--model` against the built-in catalog and models.json.
pub fn resolve_model(parsed: &Args, env: &Env) -> Result<ai::Model, String> {
    session_core::lane::resolve_model(&flags(parsed), env)
}

/// The checks the TypeScript worker would fail on, made before a server starts so their messages stay direct: a
/// new session needs a model, and the model named on the command line needs a key.
fn preflight(parsed: &Args, env: &Env, target: &Target) -> Result<(), String> {
    let model = match resolve_model(parsed, env) {
        Ok(model) => model,
        Err(error) if matches!(target, Target::New { .. } | Target::Ephemeral) => return Err(error),
        Err(_) => return Ok(()),
    };
    if session_core::lane::request_key(&flags(parsed), env, &model.provider)?.is_none()
        && !session_core::lane::header_auth(env, &model.provider)
    {
        return Err(format!("No API key found for {}", model.provider));
    }
    Ok(())
}

/// The server options of a run in this instance (`extension_mode`: the worker's mode, Pi's `extensionMode`).
pub fn server_options(parsed: &Args, env: &Env, extension_mode: &str) -> Result<ServerOptions, String> {
    let instance = crate::instance(env, false);
    let session_dir = crate::session::session_directory_of(parsed.session_dir.as_deref(), env, &instance);
    let model = WorkerModel {
        provider: parsed.provider.clone(),
        model: parsed.model.clone(),
        api_key: parsed.api_key.clone(),
        thinking: parsed.thinking.clone(),
        extension_mode: Some(extension_mode.into()),
        no_naming: parsed.no_session,
        models: parsed.models.clone(),
        session: session_flags(parsed, env),
        env: crate::startup::worker_env(env),
        project_trust: parsed.project_trust_override,
    };
    Ok(ServerOptions {
        relay: Some(crate::radius_relay::relay_config(env)),
        ..ServerOptions::for_instance(&instance, session_dir, &*env.var, model).map_err(|e| e.to_string())?
    })
}

/// The session's resource flags (native-command.ts `startForegroundServer` options). `-e`/`--extension` and
/// `--no-extensions` are not among them: Pi extensions are not supported by ultron-rs (the CLI warns and ignores
/// them). `--skill` paths and `--append-system-prompt` files are resolved here, in the CLI's directory (`~` is the
/// home directory for a skill).
pub fn session_flags(parsed: &Args, env: &Env) -> session_core::session_flags::SessionFlags {
    session_core::session_flags::SessionFlags {
        system_prompt: parsed.system_prompt.clone(),
        append_system_prompt: parsed.append_system_prompt.as_ref().map(|inputs| {
            inputs
                .iter()
                .filter(|input| !input.is_empty())
                .filter_map(|input| {
                    let path = env.cwd.join(input);
                    match path.exists() {
                        true => resources::prompt_files::resolve_prompt_input(Some(&path.display().to_string())),
                        false => Some(input.clone()),
                    }
                })
                .collect()
        }),
        no_skills: parsed.no_skills,
        no_context_files: parsed.no_context_files,
        skill_paths: parsed
            .skills
            .iter()
            .flatten()
            .map(|path| caller_path(path, env).display().to_string())
            .collect(),
    }
}

/// A path the user typed, against the caller's directory: `~` and `~/...` are under the home directory.
pub fn caller_path(path: &str, env: &Env) -> std::path::PathBuf {
    let path = path.trim();
    let resolved = match path.strip_prefix('~') {
        Some("") => env.home.clone(),
        Some(rest) if rest.starts_with('/') => env.home.join(&rest[1..]),
        _ => env.cwd.join(path),
    };
    config::paths::normalize(&resolved)
}

/// What one prompted run sends: the prompt text and its images.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Prompt {
    pub text: String,
    pub images: Vec<ultron_json::JsonValue>,
}

/// The client command a target selects: an existing session by id, a fork of one, a new one (with its id), or
/// one removed when the run ends.
pub fn client_command(parsed: &Args, target: &Target, prompt: Option<String>) -> ClientCommand {
    let mut command = ClientCommand {
        session_id: None,
        name: parsed.name.clone(),
        continue_: false,
        prompt,
        fork_from_session_id: None,
        no_session: false,
        images: None,
    };
    match target {
        Target::New { id } => command.session_id = id.clone(),
        Target::Open(metadata) => command.session_id = Some(metadata.id.clone()),
        Target::Fork(metadata) => command.fork_from_session_id = Some(metadata.id.clone()),
        Target::Ephemeral => command.no_session = true,
    }
    command
}

/// How a run brings its server up, and up again whenever it went away: a foreground generation of this process; a
/// client of the durable instance activates the durable server instead (never stopped by this run).
pub fn server_start(env: &Env, options: &ServerOptions) -> Start {
    let options = options.clone();
    let durable = crate::durable_client::is_client(env);
    Arc::new(move || {
        if durable {
            let route = crate::durable_client::activate(&options)?;
            return Ok(Started { route, stop: None });
        }
        let server = start_foreground_server(&options).map_err(|e| e.to_string())?;
        let route = Route {
            server_id: server.server_id.clone(),
            path: server.endpoint_path.clone(),
        };
        Ok(Started {
            route,
            stop: Some(Arc::new(move || server.close())),
        })
    })
}

/// The run's first [`server_start`].
pub fn open_route(env: &Env, start: &Start) -> Result<Started, String> {
    let started = start()?;
    let label = match crate::durable_client::is_client(env) {
        true => "cli.server-attached",
        false => "cli.server-started",
    };
    trace_startup(env, label);
    Ok(started)
}

/// The session options every attach of a client of the durable instance carries (crate::durable_client): its own
/// model flags, which a foreground server's workers already start on.
pub fn session_options(env: &Env, options: &ServerOptions) -> Option<ultron_json::JsonValue> {
    crate::durable_client::is_client(env)
        .then(|| options.model.session_options())
        .flatten()
}

/// How long a signalled run waits for its mode to end before it exits anyway (`PROMPT_ABORT_WAIT_MS`).
const PROMPT_ABORT_WAIT: std::time::Duration = std::time::Duration::from_millis(5_000);

/// Handles the signals from now on: `notify` gets the signal's exit code (the mode ends its run with it), herdr's
/// agent is released, and the process exits with that code after [`PROMPT_ABORT_WAIT`] if it is still running.
pub fn exit_on_signal(notify: impl Fn(i32) + Send + Sync + 'static) {
    signals::set_handler(Arc::new(move |signal| {
        let code = signals::exit_code(signal);
        notify(code);
        herdr::release_active();
        std::thread::sleep(PROMPT_ABORT_WAIT);
        std::process::exit(code);
    }));
}

fn prompt_notices(result: &Result<ClientResult, String>, session_dir: &std::path::Path, offset: u64) -> Vec<String> {
    let Ok(ClientResult::Prompted { session_id, .. }) = result else {
        return Vec::new();
    };
    session_journal::catalog::find(session_dir, session_id)
        .ok()
        .flatten()
        .map(|m| m.path)
        .map_or_else(Default::default, |path| route_notices(&path, offset))
}

fn remove_ephemeral_session(ephemeral: bool, result: &Result<ClientResult, String>, route: &Route) {
    if !ephemeral {
        return;
    }
    let Ok(ClientResult::Prompted { session_id, .. }) = result else {
        return;
    };
    let Ok(connection) = crate::client::runtime::Connection::connect(&route.path, &route.server_id) else {
        return;
    };
    let target = connection.server_target();
    let _ = connection.call(
        target,
        protocol::names::SESSION_MANAGEMENT,
        "remove",
        json!([session_id]),
    );
    connection.disconnect();
}

fn target_offset(target: &Target) -> u64 {
    match target {
        Target::Open(metadata) => std::fs::metadata(&metadata.path).map_or(0, |m| m.len()),
        _ => 0,
    }
}

fn finish_prompted(result: Result<ClientResult, String>, notices: Vec<String>) -> Result<Prompted, String> {
    match result? {
        ClientResult::Prompted {
            server_id,
            session_id,
            text,
        } => Ok(Prompted {
            text,
            server_id,
            session_id,
            notices,
        }),
        _ => Err("the client did not prompt".into()),
    }
}

/// Run one prompted turn through this process's own server generation. A signal aborts the turn and exits with the
/// signal's code once it ended; a lost worker or server is rejoined (the server restarted) and the turn's session
/// followed to its end.
pub fn run_prompt(
    parsed: &Args,
    env: &Env,
    prompt: Prompt,
    target: Target,
    on_event: Option<crate::client::runtime::EventListener>,
) -> Result<Prompted, String> {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
    preflight(parsed, env, &target)?;
    let mode = if parsed.mode.as_deref() == Some("json") {
        "json"
    } else {
        "print"
    };
    let options = server_options(parsed, env, mode)?;
    let start = server_start(env, &options);
    let Started { route, stop } = open_route(env, &start)?;
    let servers = Arc::new(Mutex::new(stop.into_iter().collect::<Vec<_>>()));
    let interrupt = Arc::new(AtomicBool::new(false));
    let code = Arc::new(AtomicI32::new(0));
    let (flag, signalled) = (interrupt.clone(), code.clone());
    exit_on_signal(move |exit| {
        signalled.store(exit, Ordering::SeqCst);
        flag.store(true, Ordering::SeqCst);
    });
    let restarted = servers.clone();
    let run_options = RunOptions {
        session_options: session_options(env, &options),
        on_event,
        interrupt: Some(interrupt.clone()),
        reconnect: Some(Arc::new(move || {
            let started = start()?;
            jsrt::sync::lock(&restarted).extend(started.stop);
            Ok(started.route)
        })),
    };
    let offset = target_offset(&target);
    let mut command = client_command(parsed, &target, Some(prompt.text));
    command.images = (!prompt.images.is_empty()).then_some(prompt.images);
    let ephemeral = std::mem::replace(&mut command.no_session, false);
    let result = run_client_with(&command, &route, &run_options);
    let notices = prompt_notices(&result, &options.session_dir, offset);
    remove_ephemeral_session(ephemeral, &result, &route);
    for stop in jsrt::sync::lock(&servers).drain(..) {
        stop();
    }
    if interrupt.load(Ordering::SeqCst) {
        std::process::exit(code.load(Ordering::SeqCst));
    }
    signals::clear_handler();
    finish_prompted(result, notices)
}

/// What a prompted run prints: the text for `-p`, the "prompted" result as one JSON line for `--mode json`.
pub fn render(json_mode: bool, prompted: &Prompted) -> String {
    if json_mode {
        let result = json!({"kind": "prompted", "serverId": prompted.server_id, "sessionId": prompted.session_id, "text": prompted.text});
        format!("{result}\n")
    } else {
        format!("{}\n", prompted.text)
    }
}

/// A run without a prompt and without the TUI (`runClient` with no prompt): the session a selector names is
/// attached (`<server>\t<session>\tattached`), else the server's sessions are listed (`<server>\t<session>` each).
pub fn run_unprompted(parsed: &Args, env: &Env, target: Target) -> Result<String, String> {
    let mode = if parsed.mode.as_deref() == Some("json") {
        "json"
    } else {
        "print"
    };
    let options = server_options(parsed, env, mode)?;
    let Started { route, stop } = open_route(env, &server_start(env, &options))?;
    let command = client_command(parsed, &target, None);
    let result = run_client_with(&command, &route, &RunOptions::default());
    if let Some(stop) = stop {
        stop();
    }
    Ok(render_unprompted(&result?))
}

/// What a run without a prompt prints for its client result.
pub fn render_unprompted(result: &ClientResult) -> String {
    match result {
        ClientResult::Attached { server_id, session_id } => format!("{server_id}\t{session_id}\tattached\n"),
        ClientResult::List(sessions) => sessions
            .iter()
            .map(|(server, session)| format!("{server}\t{session}\n"))
            .collect(),
        ClientResult::Prompted { text, .. } => format!("{text}\n"),
    }
}
