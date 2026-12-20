//! The root lane every prompted mode runs on (print mode, `--mode json`, `--mode rpc`): the model, its key and the
//! native worker's system prompt (`session-worker.ts`), the single `rlm` tool whose cells run in a persistent kernel
//! (crates/kernel) over the host stack the composition root builds ([`crate::compose`]), the provider call, and the
//! clock lines (`ultron/clock-context.ts`) and REPL result footers a request carries.

use crate::json_ext::JsonExt;
mod rlm_tool;

pub(crate) use rlm_tool::rlm_over;
pub use rlm_tool::{Lane, Rlm, cell_yield_after, detached_note, yielded_note};

use crate::{ModelFlags, RunEnv as Env};
use agent::StreamFn;
use ai::http::{BoxFuture, ReqwestTransport};
use ai::model_registry::ModelRegistry;
use ai::{
    AbortSignal, AssistantMessage, EventSink, Message, Model, SimpleStreamOptions, StopReason, TextContent, Tool,
    TranscriptContext, Transport, UserContent, UserMessage, UserMessageContent,
};
use ultron_json::{JsonValue as Value};
use std::path::Path;
use std::sync::{Arc, Mutex};

pub const CLOCK_CONTEXT_ENV: &str = "ULTRON_CLOCK_CONTEXT";

/// `RLM_TOOL_DESCRIPTION` and `RLM_TOOL_SNIPPET` from ultron/rlm/prompt.ts.
const RLM_DESCRIPTION: &str = "Run a Python cell in your persistent REPL: variables, imports and functions persist across calls, top-level `await` works, and the last expression's value is shown with anything printed (kept as `_`).\nPre-imported: `bash`, `read`, `edit`, `write`, `view_image`, `rlm`, `agents`, `workflows`, `background`, `tools`, `mcp`, `ctx`, `skills`, `memory`, `hints`, `agent`, `Budget`, `state`, `preview`, `asyncio`; `help(obj)` shows any API's docs.";
const RLM_SNIPPET: &str = "Python REPL for files, shell (`bash`), edits (`edit`), data and subagents";

/// What an aborted `rlm` cell reports (the harness's tool abort text).
pub const ABORT_REQUESTED: &str = "Abort requested";

/// The model's only tool. Every capability is a kernel API reached from a cell; nothing adds a second tool.
pub fn rlm_tool() -> Tool {
    Tool {
        name: "rlm".into(),
        description: RLM_DESCRIPTION.into(),
        parameters: json!({
            "type": "object",
            "properties": {"code": {"type": "string", "description": "Python code for persistent RLM computation, typed agents, and data processing"}},
            "required": ["code"],
        }),
        constrained_sampling: None,
    }
}

use jsrt::date::now_ms;

pub fn text_block(text: String) -> UserContent {
    UserContent::Text(TextContent {
        text,
        text_signature: None,
    })
}

/// `formatClock`: local time with its UTC offset, to the minute ("2026-10-05 14:03 UTC+02:00"), in `zone` (the
/// session's `TZ`, else `/etc/localtime`).
pub fn format_clock(ms: i64, zone: &jsrt::localtime::Zone) -> String {
    let offset = zone.offset(ms as f64);
    let local = jsrt::localtime::fields(ms as f64, offset);
    let minutes = offset.div_euclid(60);
    let sign = if minutes >= 0 { '+' } else { '-' };
    format!(
        "{}-{:02}-{:02} {:02}:{:02} UTC{sign}{:02}:{:02}",
        local.year,
        local.month,
        local.day,
        local.hour,
        local.minute,
        minutes.abs() / 60,
        minutes.abs() % 60
    )
}

/// `CLOCK_GAP_MS`: a user message this long after the one before it gets a clock line.
pub const CLOCK_GAP_MS: i64 = 10 * 60 * 1000;

/// `formatGap`: "12 min", "3 h", "2 d".
pub fn format_gap(ms: i64) -> String {
    let minutes = ms.div_euclid(60_000);
    if minutes < 120 {
        return format!("{minutes} min");
    }
    let hours = minutes / 60;
    if hours < 48 {
        format!("{hours} h")
    } else {
        format!("{} d", hours / 24)
    }
}

/// The zone clock lines are in: the session's `TZ`, else `/etc/localtime` (`new Date(...)` of the TypeScript worker).
pub fn clock_zone(env: &Env) -> jsrt::localtime::Zone {
    jsrt::localtime::Zone::from_env((env.var)("TZ").as_deref())
}

/// `clockContextEnabled`: `ULTRON_CLOCK_CONTEXT=off|0|false` disables clock lines.
pub fn clock_enabled(env: &Env) -> bool {
    !env.flag_off(CLOCK_CONTEXT_ENV)
}

/// The clock lines of `withClockLines` as `(index, text, timestamp)`: one before each user message that opens the
/// conversation or follows a gap of `CLOCK_GAP_MS` or more; `index` is the user message the line precedes.
fn clock_texts(messages: &[Value], zone: &jsrt::localtime::Zone) -> Vec<(usize, String, i64)> {
    let mut out = Vec::new();
    let mut previous: Option<i64> = None;
    for (index, message) in messages.iter().enumerate() {
        let at = message
            .get("timestamp")
            .and_then(Value::as_f64)
            .filter(|t| t.is_finite() && *t > 0.0)
            .map(|t| t as i64);
        if let Some(at) = at
            && message.get("role").and_then(Value::as_str) == Some("user")
            && !is_compaction_summary(message)
            && previous.is_none_or(|p| at - p >= CLOCK_GAP_MS)
        {
            let gap = previous.map_or(String::new(), |p| {
                format!(", {} after the previous message", format_gap(at - p))
            });
            out.push((index, format!("[clock] {}{gap}", format_clock(at, zone)), at));
        }
        if at.is_some() {
            previous = at;
        }
    }
    out
}

/// A durable conversation's compaction summary (a user message there; `compactionSummary` in TypeScript, which
/// gets no clock line).
fn is_compaction_summary(message: &Value) -> bool {
    let text = match &message.at("content") {
        Value::String(text) => Some(text.as_str()),
        Value::Array(blocks) => blocks.first().and_then(|block| block.at("text").as_str()),
        _ => None,
    };
    text.is_some_and(|text| text.starts_with(session_journal::context::COMPACTION_SUMMARY_PREFIX))
}

/// One clock line (a user message) per [`clock_texts`] entry, with the index of the message it precedes.
pub fn clock_lines_in(messages: &[Value], zone: &jsrt::localtime::Zone) -> Vec<(usize, Message)> {
    clock_texts(messages, zone)
        .into_iter()
        .map(|(index, text, at)| {
            let line = Message::User(UserMessage {
                content: UserMessageContent::Blocks(vec![text_block(text)]),
                timestamp: at,
            });
            (index, line)
        })
        .collect()
}

/// `withClockLines`: the messages with their clock lines in place; `None` when no line was added. Lines are derived,
/// never stored.
pub fn with_clock_lines_in(messages: &[Value], zone: &jsrt::localtime::Zone) -> Option<Vec<Value>> {
    let lines = clock_texts(messages, zone);
    if lines.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(messages.len() + lines.len());
    let mut pending = lines.into_iter().peekable();
    for (index, message) in messages.iter().enumerate() {
        if let Some((_, text, at)) = pending.next_if(|(i, _, _)| *i == index) {
            out.push(json!({"role": "user", "content": [{"type": "text", "text": text}], "timestamp": at}));
        }
        out.push(message.clone());
    }
    Some(out)
}

/// `[t+12m04s ctx 41k]`: when a REPL result came back, counted from the session's start, and the context the request
/// that made the call held (its input, cached and output tokens; left out when the provider reported none).
pub fn result_footer(at_ms: i64, start_ms: i64, context_tokens: u64) -> String {
    let seconds = (at_ms - start_ms).max(0) / 1000;
    let (minutes, hours) = (seconds / 60, seconds / 3600);
    let elapsed = if seconds < 60 {
        format!("{seconds}s")
    } else if minutes < 60 {
        format!("{minutes}m{:02}s", seconds % 60)
    } else if hours < 48 {
        format!("{hours}h{:02}m", minutes % 60)
    } else {
        format!("{}d{}h", hours / 24, hours % 24)
    };
    if context_tokens == 0 {
        return format!("[t+{elapsed}]");
    }
    let context = if context_tokens < 1000 {
        context_tokens.to_string()
    } else {
        format!("{}k", (context_tokens + 500) / 1000)
    };
    format!("[t+{elapsed} ctx {context}]")
}

/// A footer ([`result_footer`]) after each tool result of a request (the `rlm.resultFooter` setting,
/// crate::compose::Config::result_footer): derived from the stored messages (the result's
/// timestamp, the usage of the response that made the call), never stored, so an earlier result's footer reads the
/// same in every request and the prompt cache keeps it.
pub fn add_result_footers(messages: &mut [Message], start_ms: i64) {
    let mut context = 0;
    for message in messages {
        match message {
            Message::Assistant(assistant) => {
                let usage = &assistant.usage;
                context = usage.input + usage.cache_read + usage.cache_write + usage.output;
            }
            Message::ToolResult(result) if result.timestamp > 0 => {
                result
                    .content
                    .push(text_block(result_footer(result.timestamp, start_ms, context)));
            }
            _ => {}
        }
    }
}

/// Session messages as the model sees them (`convertToLlm`): custom roles become user messages, excluded bash runs
/// are dropped.
pub fn to_llm(messages: &[Value]) -> Vec<Message> {
    session_journal::context::convert_to_llm(messages)
        .into_iter()
        .filter_map(|m| ultron_json::JsonDecode::from_json(&m).ok())
        .collect()
}

/// The native worker's system prompt for a lane whose only tool is `rlm`. `loki_root` is where Loki's policy is read
/// (None: Loki is off, so no policy note).
pub fn system_prompt(env: &Env, cwd: &str, loki_root: Option<&Path>) -> Result<String, String> {
    system_prompt_with_guide(env, cwd, loki_root, &Default::default())
}

/// [`system_prompt`] whose runtime guide gets `guide` (the REPL's `mcp` tool and MCP servers), in the mode the
/// global settings name ([`PromptMode`]).
pub fn system_prompt_with_guide(
    env: &Env,
    cwd: &str,
    loki_root: Option<&Path>,
    guide: &resources::runtime_guide::RuntimeGuideOptions,
) -> Result<String, String> {
    let settings = config::settings::SettingsManager::for_worker(Path::new(cwd), &env.agent_dir(), &env.home);
    let mode = PromptMode::from_settings(&settings);
    system_prompt_in_mode(env, cwd, loki_root, guide, &mode).map(|(prompt, _)| prompt)
}

/// What the settings change about the system prompt. Engineering mode (the `engineering` setting, `/engineering`,
/// `/mode`) puts the always-on skills (`alwaysSkills`) in the prompt; off, they are listed like any skill.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromptMode {
    pub engineering: bool,
    pub orchestrator: bool,
    pub always_skills: Vec<String>,
    /// `--no-skills`: no skills listed (bundled ones included), none always on.
    pub no_skills: bool,
    /// `--no-context-files`: no AGENTS.md / CLAUDE.md.
    pub no_context_files: bool,
    /// `"persona": "ultron"`: `<agent dir>/personality.md` is a section of the prompt (resources::persona), read
    /// when the prompt renders (session start, a change of the mode), never per request.
    pub persona: bool,
    /// The id of the model the prompt is for: its family's notes are a section (resources::model_notes) under the
    /// Rust guide. Empty: none.
    pub model: String,
}

impl PromptMode {
    /// `getEngineering` and `getAlwaysSkills` (the string entries of `alwaysSkills`).
    pub fn from_settings(settings: &config::settings::SettingsManager) -> PromptMode {
        let settings = settings.settings();
        PromptMode {
            engineering: config::keys::engineering(settings),
            orchestrator: config::keys::orchestrator(settings),
            always_skills: config::keys::always_skills(settings),
            persona: resources::persona::enabled(settings),
            ..PromptMode::default()
        }
    }
}

/// [`system_prompt_with_guide`] in an explicit mode, with the `alwaysSkills` problems (a skill that is not loaded,
/// cannot be read, or would pass the always-on size limit) as warnings.
pub fn system_prompt_in_mode(
    env: &Env,
    cwd: &str,
    loki_root: Option<&Path>,
    guide: &resources::runtime_guide::RuntimeGuideOptions,
    mode: &PromptMode,
) -> Result<(String, Vec<String>), String> {
    let resources = crate::session_resources::resolve_default(env);
    system_prompt_with_resources(env, cwd, loki_root, guide, mode, &resources)
}

/// [`system_prompt_in_mode`] with the session's resources (crate::session_resources): their skills are listed
/// (none with `--no-skills`), and SYSTEM.md / APPEND_SYSTEM.md shape the prompt.
pub fn system_prompt_with_resources(
    env: &Env,
    cwd: &str,
    loki_root: Option<&Path>,
    guide: &resources::runtime_guide::RuntimeGuideOptions,
    mode: &PromptMode,
    extra: &crate::session_resources::SessionResources,
) -> Result<(String, Vec<String>), String> {
    use resources::system_prompt::{BuildOptions, build_system_prompt};
    let agent_dir = env.agent_dir().display().to_string();
    let bundled = crate::session_resources::bundled_skills(&env.skills(), &*env.var);
    let mut skills = crate::session_resources::skills(cwd, &agent_dir, extra, mode.no_skills, bundled.as_deref());
    let mut warnings = Vec::new();
    if !mode.no_skills {
        warnings = resources::skills::apply_always_skills(&mut skills, &mode.always_skills)
            .into_iter()
            .map(|d| d.message)
            .collect();
    }
    let persona = load_persona_prompt(env, mode.persona, &mut warnings);
    let worker_rules = load_worker_rules(mode, guide, bundled.as_deref());
    let sections = build_prompt_sections(env, loki_root, guide, mode, worker_rules);
    let context_files = if mode.no_context_files {
        Vec::new()
    } else {
        resources::context_files::load_project_context_files(cwd, &agent_dir, &env.home.display().to_string())
    };
    let is_subagent = matches!(guide.reader, resources::runtime_guide::GuideReader::Subagent { .. });
    let orchestrator = !is_subagent
        && config::keys::orchestrator_override((env.var)(config::keys::ORCHESTRATOR_ENV).as_deref())
            .unwrap_or(mode.orchestrator);
    let workstream_dir = orchestrator.then(|| {
        host::orchestrator_guard::workstream_dir_for(Path::new(cwd))
            .display()
            .to_string()
    });
    let rigor_dir = orchestrator
        .then(|| {
            bundled
                .as_deref()
                .map(|dir| Path::new(dir).join("pstack/rigor").display().to_string())
        })
        .flatten();
    let options = BuildOptions {
        selected_tools: vec!["rlm".into()],
        tool_snippets: vec![("rlm".into(), RLM_SNIPPET.into())],
        tool_guidelines: vec![("rlm".into(), resources::runtime_guide::rlm_tool_guidelines(&["rlm"]))],
        include_harness_docs: false,
        context_files,
        skills,
        bundled_skills_dir: bundled,
        custom_prompt: extra.system_prompt.clone(),
        append_system_prompt: extra.append_system_prompt.join("\n\n"),
        sections,
        engineering: mode.engineering || orchestrator,
        orchestrator,
        workstream_dir,
        rigor_dir,
        persona,
        proactive_skills: (mode.engineering || orchestrator) && guide.durable_apis,
        ..BuildOptions::new(cwd)
    };
    Ok((build_system_prompt(&options, None)?, warnings))
}

fn load_persona_prompt(env: &Env, enabled: bool, warnings: &mut Vec<String>) -> Option<String> {
    if !enabled {
        return None;
    }
    match resources::persona::read_personality(&env.agent_dir()) {
        Ok(text) => text,
        Err(warning) => {
            warnings.push(warning);
            None
        }
    }
}

fn load_worker_rules(
    mode: &PromptMode,
    guide: &resources::runtime_guide::RuntimeGuideOptions,
    bundled: Option<&str>,
) -> Option<String> {
    let is_subagent = matches!(guide.reader, resources::runtime_guide::GuideReader::Subagent { .. });
    if !(mode.engineering && guide.durable_apis && is_subagent) {
        return None;
    }
    let dir = bundled?;
    let text = std::fs::read_to_string(std::path::Path::new(dir).join("pstack/rigor/worker.md")).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn build_prompt_sections(
    env: &Env,
    loki_root: Option<&Path>,
    guide: &resources::runtime_guide::RuntimeGuideOptions,
    mode: &PromptMode,
    worker_rules: Option<String>,
) -> Vec<(String, String)> {
    let runtime = resources::runtime_guide::rlm_runtime_prompt(&["rlm"], guide).unwrap_or_default();
    let loki_note = loki_root.and_then(loki::session_note);
    [("runtime".to_string(), runtime)]
        .into_iter()
        .chain(loki_note.map(|note| ("loki".to_string(), note)))
        .chain(
            herdr::session_note(&*env.var)
                .filter(|_| guide.durable_apis)
                .map(|note| ("herdr".to_string(), note)),
        )
        .chain(
            resources::model_notes::model_notes(&mode.model)
                .filter(|_| guide.durable_apis)
                .map(|notes| ("model_notes".to_string(), notes)),
        )
        .chain(worker_rules.map(|rules| ("worker_rules".to_string(), rules)))
        .collect()
}

/// The profile's models.json over the built-in catalog (custom providers and models, overrides, keys, headers).
/// The registry also restores stored catalogs (models-store.json beside models.json) and imports a Radius provider's
/// legacy credential catalog on first sight (`ModelRuntime.create`'s offline refresh).
pub fn registry(env: &Env) -> ModelRegistry {
    let paths = config::paths::AgentPaths::new(env.agent_dir());
    let models = paths.models();
    let mut registry = ModelRegistry::load(&models, &env.home);
    if let Some(credentials) = std::fs::read_to_string(paths.auth())
        .ok()
        .and_then(|text| config::json::parse(&text).ok())
    {
        let store = config::models_store::ModelsStore::beside(&models);
        registry.import_legacy_radius(&credentials, &store, now_ms());
    }
    registry
}

/// The model `provider`/`id` (built-in or from models.json), ready for requests.
pub fn catalog_model(provider: &str, id: &str, env: &Env) -> Result<Model, String> {
    let registry = registry(env);
    let model = registry
        .find(provider, id)
        .or_else(|| dynamic_custom_provider_model(&registry, provider, id))
        .ok_or_else(|| format!("Model \"{provider}/{id}\" not found"))?;
    Ok(for_requests(&registry, model, env))
}

fn dynamic_custom_provider_model(registry: &ModelRegistry, provider: &str, id: &str) -> Option<Model> {
    let trimmed = id.trim();
    if trimmed.is_empty() || registry.config().provider(provider).is_none() {
        return None;
    }
    let mut template = registry
        .models(provider)
        .into_iter()
        .find(|m| matches!(m.api.as_str(), "openai-completions" | "openai-responses"))?;
    template.id = trimmed.to_string();
    template.name = trimmed.to_string();
    Some(template)
}

/// `model` ready for requests: models.json headers resolved per request, and the base URL of the provider's stored
/// OAuth credential (GitHub Copilot's token endpoint) read per request, over the catalog's or models.json's.
pub fn for_requests(registry: &ModelRegistry, model: Model, env: &Env) -> Model {
    prepare(registry, model, env)
}

/// The providers whose requests run on a subscription, so their costs are notional (`/usage`'s
/// `subscriptionProviders`, session-worker.ts: every provider of the runtime's models that
/// `modelRuntime.isUsingSubscription`): Claude Code when it is configured, a provider signed in with an OAuth login
/// that is a subscription (Anthropic Pro/Max, OpenAI Codex, GitHub Copilot, ...), and always `claude-subscription`
/// (the Claude Code login; TypeScript has no such provider).
pub fn subscription_providers(env: &Env) -> Vec<String> {
    let registry = registry(env);
    let options = crate::stored_auth::OAuthOptions::for_env(env);
    let mut providers: Vec<String> = registry
        .provider_ids()
        .into_iter()
        .filter(|p| {
            if p == ai::claude_code::PROVIDER {
                return registry.auth_configured(p, &*env.var, false);
            }
            stored_oauth(env, p)
                && crate::stored_auth::oauth_handler_with(env, p, &options).is_some_and(|oauth| oauth.is_subscription())
        })
        .collect();
    let dynamic = ai::claude_subscription::PROVIDER.to_string();
    if !providers.contains(&dynamic) {
        providers.push(dynamic);
    }
    providers
}

/// Whether the provider's stored credential is an OAuth one.
fn stored_oauth(env: &Env, provider: &str) -> bool {
    let auth = config::paths::AgentPaths::new(env.agent_dir()).auth();
    config::auth::read_stored_credential(&auth, provider)
        .is_some_and(|c| c.get("type").and_then(Value::as_str) == Some("oauth"))
}

/// The stored credential's request auth (an OAuth credential's base URL and headers, an api-key credential's env) is
/// resolved for each request, whatever was stored when the model was chosen: a `/login` while the session runs
/// (Kimi For Coding's OAuth over `KIMI_API_KEY`, Copilot's endpoint) applies to the current model's next request,
/// as TypeScript's `getAuth` per request does.
fn prepare(registry: &ModelRegistry, model: Model, env: &Env) -> Model {
    let mut model = registry.for_requests(model, env.var.clone());
    if [
        ai::claude_code::PROVIDER,
        ai::claude_subscription::PROVIDER,
        ai::models::ANTIGRAVITY_PROVIDER,
    ]
    .contains(&model.provider.as_str())
    {
        return model;
    }
    let (env, provider) = (env.clone(), model.provider.clone());
    model.request.get_or_insert_default().stored_auth = Some(Arc::new(move || {
        crate::stored_auth::has_request_auth(&env, &provider)
            .then(|| crate::stored_auth::request_auth(&env, &provider))
            .flatten()
    }));
    model
}

/// `--provider`/`--model` against the built-in catalog and models.json (`resolveCliModel`: fuzzy ids, `provider/`
/// prefixes, `<pattern>:<thinking>`, the custom-id fallback), ready for requests; without `--model`, the initial
/// model of a new session.
pub fn resolve_model(flags: &ModelFlags, env: &Env) -> Result<Model, String> {
    resolve_choice(flags, env, false).map(|choice| choice.model)
}

/// The model a session starts on and the thinking level its choice names explicitly (a `:<thinking>` suffix, a
/// scoped pattern's level); `None` leaves the level to the settings (sdk.ts: per-model level, default, medium).
#[derive(Clone, Debug)]
pub struct ModelChoice {
    pub model: Model,
    pub thinking: Option<String>,
    /// `resolveCliModel`'s warning (an invalid suffix, a custom model id).
    pub warning: Option<String>,
}

/// `resolveCliModel({cliProvider, cliModel, modelRuntime})` over the profile's models; the model as listed, not
/// prepared for requests. With `authenticated`, the providers that have configured credentials break ties
/// (`hasConfiguredAuth`); without, none do (a runtime created without its first refresh has no configured providers
/// yet, as `ultron auth check`'s).
pub fn resolve_cli_model(
    env: &Env,
    provider: Option<&str>,
    model: &str,
    authenticated: bool,
) -> ai::model_resolver::CliModel {
    let registry = registry(env);
    let configured = if authenticated {
        configured_providers(env, &registry)
    } else {
        Vec::new()
    };
    registry.resolve_cli(provider, model, None, &|p: &str| configured.iter().any(|c| c == p))
}

/// [`resolve_model`] with the thinking level the choice carries. `continuing`: the session already has history,
/// so scoped models (`--models`, `enabledModels`) do not pick its model.
pub fn resolve_choice(flags: &ModelFlags, env: &Env, continuing: bool) -> Result<ModelChoice, String> {
    let Some(spec) = flags.model.as_deref() else {
        if let Some(choice) = durable_choice(flags, env) {
            return Ok(choice);
        }
        return initial_choice(flags, env, continuing)
            .ok_or_else(|| "No model selected: pass --model <provider>/<id>".to_string());
    };
    let registry = registry(env);
    let configured = configured_providers(env, &registry);
    let has_auth = |p: &str| configured.iter().any(|c| c == p);
    let resolved = registry.resolve_cli(flags.provider.as_deref(), spec, flags.thinking.as_deref(), &has_auth);
    let model = match (resolved.model, resolved.error) {
        (Some(model), _) => model,
        (None, error) => return Err(error.unwrap_or_else(|| format!("Model \"{spec}\" not found"))),
    };
    Ok(ModelChoice {
        model: for_requests(&registry, model, env),
        thinking: resolved.thinking_level,
        warning: resolved.warning,
    })
}

/// Whether this run belongs to the durable instance: one of its session workers (config::settings
/// `is_durable_process`) or a client of it (`ultron durable ...`, `ultron-s`: [`config::settings::DURABLE_CLIENT_ENV`]).
pub fn is_durable(env: &Env) -> bool {
    config::settings::is_durable_process() || (env.var)(config::settings::DURABLE_CLIENT_ENV).as_deref() == Some("1")
}

/// A new session of the durable instance with no `--model`, `--provider` or `--models` starts on `durable.model`
/// (default `claude-code/claude-opus-5-5`, the Claude subscription), ahead of `defaultProvider`/`defaultModel`; a
/// resumed one keeps its stored lane (crate::core `lane_config` resolves no model for it without flags). Resolved as an explicit choice would be, so a missing `claude` login fails on the subscription with its own
/// error instead of moving the session to the global default's provider. A `durable.model` that does not resolve
/// leaves the session to the global defaults.
fn durable_choice(flags: &ModelFlags, env: &Env) -> Option<ModelChoice> {
    if flags.provider.is_some() || flags.models.is_some() || !is_durable(env) {
        return None;
    }
    let spec = config::settings::SettingsManager::for_worker(&env.cwd, &env.agent_dir(), &env.home).durable_model();
    let registry = registry(env);
    let configured = configured_providers(env, &registry);
    let resolved = registry.resolve_cli(None, &spec, None, &|p: &str| configured.iter().any(|c| c == p));
    let model = resolved.model.filter(|_| resolved.error.is_none())?;
    Some(ModelChoice {
        model: for_requests(&registry, model, env),
        thinking: resolved.thinking_level,
        warning: resolved.warning,
    })
}

fn initial_choice(flags: &ModelFlags, env: &Env, continuing: bool) -> Option<ModelChoice> {
    let settings = config::settings::SettingsManager::for_worker(&env.cwd, &env.agent_dir(), &env.home);
    let all = settings.settings();
    let text = |v: Option<Value>| v.and_then(|v| v.as_str().map(str::to_string));
    let registry = registry(env);
    let available = available_models(env);
    let patterns: Vec<String> = match &flags.models {
        Some(patterns) => patterns.clone(),
        None => config::keys::enabled_models(all),
    };
    let (default_provider, default_model) = (text(settings.default_provider()), text(settings.default_model()));
    let choice = |model: Model, thinking: Option<String>| ModelChoice {
        model: for_requests(&registry, model, env),
        thinking,
        warning: None,
    };
    if !continuing && !patterns.is_empty() {
        let (scoped, _) = ai::model_resolver::resolve_model_scope(&patterns, &available);
        let saved = scoped.iter().find(|s| {
            default_provider.as_deref() == Some(s.model.provider.as_str())
                && default_model.as_deref() == Some(s.model.id.as_str())
        });
        if let Some(pick) = saved.or(scoped.first()) {
            return Some(choice(pick.model.clone(), pick.thinking_level.clone()));
        }
    }
    let levels = config::keys::model_thinking_levels(all);
    let initial = ai::model_resolver::InitialSettings {
        default_provider,
        default_model_id: default_model,
        default_thinking_level: config::keys::default_thinking_level(all),
        model_thinking_levels: levels,
    };
    let has_agy =
        (env.var)("PATH").is_some_and(|path| ai::antigravity::catalog::resolve_agy(&path, Some(&env.home)).is_some());
    let configured: Vec<String> = available.iter().map(|m| m.provider.clone()).collect();
    let has_auth = |p: &str| configured.iter().any(|c| c == p) || (p == config::providers::ANTIGRAVITY_CLI && has_agy);
    let mut models = registry.all_models();
    if let (Some(p), Some(id)) = (&initial.default_provider, &initial.default_model_id)
        && let Some(found) = registry.find(p, id)
        && !models.iter().any(|m| m.provider == found.provider && m.id == found.id)
    {
        models.push(found);
    }
    let (model, _) = ai::model_resolver::find_initial_model(&[], continuing, &initial, &models, &available, &has_auth);
    model.map(|model| choice(model, None))
}

/// The thinking level a session starts with when nothing names one: the settings' level for `model`
/// (`modelThinkingLevels`), else `defaultThinkingLevel`, else medium.
fn initial_level(all: &ultron_json::JsonMap, model: &Model) -> String {
    config::keys::model_thinking_level(all, &model.provider, &model.id)
        .unwrap_or_else(|| model_scope::DEFAULT_THINKING_LEVEL.to_string())
}

/// The thinking level a session starts with when `--thinking` is not given: the settings' level for `model`
/// (`modelThinkingLevels`), else `defaultThinkingLevel`, else medium. Stored as chosen, like TS: requests clamp it
/// to what the model supports.
pub fn initial_thinking(model: &Model, env: &Env) -> String {
    let settings = config::settings::SettingsManager::for_worker(&env.cwd, &env.agent_dir(), &env.home);
    initial_level(settings.settings(), model)
}

fn stored_credentials(env: &Env) -> Option<config::auth::AuthData> {
    let auth = config::paths::AgentPaths::new(env.agent_dir()).auth();
    config::auth::read_stored_credentials(&auth)
}

fn configured_providers_with(
    env: &Env,
    registry: &ModelRegistry,
    stored: Option<&config::auth::AuthData>,
) -> Vec<String> {
    registry
        .provider_ids()
        .into_iter()
        .filter(|p| {
            stored.is_some_and(|map| map.contains_key(p))
                || registry.auth_configured(p, &*env.var, env_api_key_with(env, registry, p).is_some())
        })
        .collect()
}

/// The providers with credentials (`hasConfiguredAuth`): a stored credential, the models.json key, or the built-in
/// provider's environment key.
fn configured_providers(env: &Env, registry: &ModelRegistry) -> Vec<String> {
    let stored = stored_credentials(env);
    configured_providers_with(env, registry, stored.as_ref())
}

/// The model runtime's available snapshot: the models of providers with credentials (a stored credential, the
/// models.json key, or the built-in provider's environment key), ready for requests.
pub fn available_models(env: &Env) -> Vec<Model> {
    let registry = registry(env);
    let stored = stored_credentials(env);
    let mut models: Vec<Model> = configured_providers_with(env, &registry, stored.as_ref())
        .into_iter()
        .flat_map(|p| {
            let registry = &registry;
            let stored_cred = stored.as_ref().and_then(|map| map.get(&p));
            provider_models(registry, &p, stored_cred)
                .into_iter()
                .map(move |m| prepare(registry, m, env))
        })
        .collect();
    models.extend(subscription_models(env, &registry, &models));
    if let Some(path) = (env.var)("PATH") {
        let cache_dir = env.agent_dir().join("cache");
        for model in ai::antigravity::catalog::discover_cached(&path, &env.home, &cache_dir) {
            if !models
                .iter()
                .any(|listed| listed.provider == model.provider && listed.id == model.id)
            {
                models.push(prepare(&registry, model, env));
            }
        }
    }
    models
}

/// A configured provider's models as `getAvailable` lists them: [`ai::auth::filter_models`] with its stored
/// credential.
fn provider_models(registry: &ModelRegistry, provider: &str, stored: Option<&Value>) -> Vec<Model> {
    let models = registry.models(provider);
    let credential = || stored.and_then(ai::auth::Credential::from_json);
    ai::auth::filter_models(provider, &models, |m| m.id.as_str(), credential)
        .into_iter()
        .cloned()
        .collect()
}

/// The Claude subscription's pinned models, when Claude Code is installed. Its catalog takes any id, so the registry
/// lists none of them; without this they are reachable only as `--model claude-subscription/<id>`. Models already
/// listed (a models.json entry for the provider) are not repeated.
fn subscription_models(env: &Env, registry: &ModelRegistry, listed: &[Model]) -> Vec<Model> {
    use ai::claude_subscription::{PROVIDER, catalog, process};
    let mut lookup: ai::claude_subscription::Env = [
        process::COMMAND_ENV,
        ai::claude_code_cli::CLAUDE_CODE_BIN_ENV,
        "PATH",
        "HOME",
    ]
    .into_iter()
    .filter_map(|k| (env.var)(k).map(|v| (k.to_string(), v)))
    .collect();
    lookup
        .entry("HOME".into())
        .or_insert_with(|| env.home.to_string_lossy().into_owned());
    if process::resolve_claude(None, &lookup).is_none() {
        return Vec::new();
    }
    catalog::pinned_routes()
        .into_iter()
        .filter(|(_, id, _)| !listed.iter().any(|m| m.provider == PROVIDER && m.id == *id))
        .filter_map(|(_, id, _)| registry.find(PROVIDER, id))
        .map(|m| prepare(registry, m, env))
        .collect()
}

/// The key a request of `provider` carries (`ModelRuntime.getAuth`): `--api-key` (a runtime key: pass it only for
/// the provider it was given for, the starting model's; a session's lanes use [`crate::request_keys::Keys`]), else the auth.json
/// credential (an api key, or an OAuth access token; a stored credential owns the provider), else the models.json
/// key, else the environment; `None` when there is none or the configured one does not resolve.
pub fn api_key(flags: &ModelFlags, env: &Env, provider: &str) -> Option<String> {
    request_key(flags, env, provider).ok().flatten()
}

/// [`api_key`] with the error of a key that does not resolve (a models.json `$VAR` unset, `!command` failing, an
/// unreadable auth.json, a failed OAuth refresh).
pub fn request_key(flags: &ModelFlags, env: &Env, provider: &str) -> Result<Option<String>, String> {
    if let Some(key) = flags.api_key.as_deref() {
        return Ok(Some(key.to_string()));
    }
    if let Some(key) = crate::stored_auth::resolved_key(env, provider)? {
        return Ok(key);
    }
    match crate::stored_auth::stored_key(env, provider)? {
        crate::stored_auth::Stored::Owns(key) => Ok(key),
        crate::stored_auth::Stored::Nothing => {
            let registry = registry(env);
            let inherited = env_api_key_with(env, &registry, provider);
            registry.api_key(provider, None, &*env.var, inherited)
        }
    }
}

/// Whether `provider` authenticates requests by headers alone: a stored OAuth credential's (Kimi For Coding's
/// `Authorization: Bearer`, `toAuth` with no key), `ANTHROPIC_AUTH_TOKEN`, the AI Gateway (`getAuth` resolves, so a
/// request needs no API key).
pub fn header_auth(env: &Env, provider: &str) -> bool {
    crate::stored_auth::oauth_request_auth(env, provider).is_some_and(|auth| auth.headers.is_some())
        || crate::stored_auth::header_owned(env, provider)
}

/// The provider's key from the environment and the profile's credential files. A models.json Radius provider
/// inherits the built-in Radius key (`RADIUS_API_KEY`).
pub fn env_api_key(env: &Env, provider: &str) -> Option<String> {
    env_api_key_with(env, &registry(env), provider)
}

/// [`env_api_key`] with `stored` (a stored credential's `env`) read before the environment.
pub(crate) fn env_api_key_over(
    env: &Env,
    provider: &str,
    stored: &std::collections::HashMap<String, String>,
) -> Option<String> {
    let lookup = |name: &str| stored.get(name).cloned().or_else(|| (env.var)(name));
    env_api_key_in(env, &registry(env), provider, &lookup)
}

fn env_api_key_with(env: &Env, registry: &ModelRegistry, provider: &str) -> Option<String> {
    env_api_key_in(env, registry, provider, &*env.var)
}

fn env_api_key_in(
    env: &Env,
    registry: &ModelRegistry,
    provider: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    let provider = if registry.radius_gateway(provider).is_some() {
        "radius"
    } else {
        provider
    };
    let source = ai::env::EnvSource {
        lookup,
        exists: &|p: &Path| p.exists(),
        home: Some(env.home.clone()),
    };
    ai::env::env_api_key_in(provider, &source)
}

/// Whether the Rust providers stream this API: every API of `ai::dispatch` (the TypeScript API registry).
pub fn api_supported(api: &str) -> bool {
    ai::dispatch::APIS.contains(&api)
}

/// A client with this process's proxy variables as Pi's HTTP stack reads them (`EnvHttpProxyAgent` over
/// `process.env`): a session worker's environment carries the run's `HTTP_PROXY`/`HTTPS_PROXY`/`NO_PROXY`.
pub fn process_transport() -> ReqwestTransport {
    ReqwestTransport::for_env(&|key| std::env::var(key).ok(), None)
}

/// Reads the worker's settings as they are now ([`crate::compose::Config::settings_reader`]).
pub type SettingsReader = Arc<dyn Fn() -> config::settings::SettingsManager + Send + Sync>;

/// A transport whose idle timeout follows `httpIdleTimeoutMs` as it is now (TS reconfigures its process dispatcher
/// when the setting changes): rebuilt when the setting changes.
struct LiveTransport {
    current: Mutex<(Option<std::time::Duration>, Arc<dyn Transport>)>,
}

/// The model call for every API the Rust providers cover. A request whose signal is already aborted is not sent:
/// it ends as an empty aborted message. `api_key` fills requests that carry none (a subagent's loop).
pub struct Provider {
    transport: Arc<dyn Transport>,
    api_key: Option<String>,
    /// Routes `claude-subscription` calls (subscription first, API credits when out of usage); `None`: the
    /// process's router.
    router: Option<Arc<ai::claude_subscription::fallback::Router>>,
    /// What the settings fill into every request (`thinkingBudgets`, `websocketConnectTimeoutMs`, the stream
    /// options and `transport`).
    request: crate::request_settings::RequestSettings,
    /// Read before each request instead of `request` (see [`Provider::with_live_settings`]).
    live: Option<SettingsReader>,
    /// With `live`: the process transport at the idle timeout the settings name now.
    live_transport: Option<LiveTransport>,
}

impl Provider {
    pub fn new() -> Self {
        Provider {
            transport: Arc::new(process_transport().with_idle_timeout(None)),
            api_key: None,
            router: None,
            request: Default::default(),
            live: None,
            live_transport: None,
        }
    }

    /// Requests take `request`'s settings where they set none (crate::request_settings).
    pub fn with_request_settings(mut self, request: crate::request_settings::RequestSettings) -> Self {
        self.request = request;
        self
    }

    /// Requests take the settings as `settings` reads them before each request, so a `/settings` change of
    /// `transport`, `httpIdleTimeoutMs` (the request timeout and the transport's idle timeout) or `retry.provider`
    /// applies to the next request (TS `harness.setStreamOptions`). The process transport follows `httpIdleTimeoutMs`
    /// too, until [`with_transport`](Self::with_transport) replaces it.
    pub fn with_live_settings(mut self, settings: SettingsReader) -> Self {
        let idle = ai::http::http_idle_timeout(settings().settings().get("httpIdleTimeoutMs"));
        let transport: Arc<dyn Transport> = Arc::new(process_transport().with_idle_timeout(idle));
        self.transport = transport.clone();
        self.live_transport = Some(LiveTransport {
            current: Mutex::new((idle, transport)),
        });
        self.live = Some(settings);
        self
    }

    /// Requests go over `transport` (tests and embedders), whatever `httpIdleTimeoutMs` says.
    pub fn with_transport(mut self, transport: Arc<dyn Transport>) -> Self {
        self.transport = transport;
        self.live_transport = None;
        self
    }

    /// The request settings now, and the transport to send on.
    fn current(
        &self,
    ) -> (
        std::borrow::Cow<'_, crate::request_settings::RequestSettings>,
        Arc<dyn Transport>,
    ) {
        let Some(read) = &self.live else {
            return (std::borrow::Cow::Borrowed(&self.request), self.transport.clone());
        };
        let settings = read();
        let request = crate::request_settings::RequestSettings::from_manager(&settings);
        let transport = match &self.live_transport {
            Some(live) => {
                let idle = ai::http::http_idle_timeout(settings.settings().get("httpIdleTimeoutMs"));
                let mut current = jsrt::sync::lock(&live.current);
                if current.0 != idle {
                    *current = (idle, Arc::new(process_transport().with_idle_timeout(idle)));
                }
                current.1.clone()
            }
            None => self.transport.clone(),
        };
        (std::borrow::Cow::Owned(request), transport)
    }

    /// The stream options requests carry now (an operation's `streamOptions` in the session journal).
    pub fn stream_options(&self) -> Option<Value> {
        self.current().0.stream_options()
    }

    /// [`Provider::with_transport`] whose Claude subscription calls go through `router`.
    pub fn with_router(router: Arc<ai::claude_subscription::fallback::Router>, transport: Arc<dyn Transport>) -> Self {
        Provider {
            router: Some(router),
            ..Provider::new()
        }
        .with_transport(transport)
    }

    pub fn with_key(api_key: Option<String>) -> Self {
        Provider {
            api_key,
            ..Provider::new()
        }
    }

    /// A provider whose requests fail when headers or the stream stall for `idle` (`httpIdleTimeoutMs`).
    pub fn with_idle_timeout(idle: Option<std::time::Duration>) -> Self {
        Provider {
            transport: Arc::new(process_transport().with_idle_timeout(idle)),
            ..Provider::new()
        }
    }
}

impl Default for Provider {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamFn for Provider {
    fn stream<'a>(
        &'a self,
        model: &'a Model,
        context: &'a TranscriptContext,
        options: &'a SimpleStreamOptions,
        sink: &'a mut EventSink<'_>,
    ) -> BoxFuture<'a, AssistantMessage> {
        Box::pin(async move {
            if options.base.signal.as_ref().is_some_and(AbortSignal::aborted) {
                let mut message = error_message(model, String::new());
                message.stop_reason = StopReason::Aborted;
                message.error_message = None;
                return message;
            }
            let mut keyed = options.clone();
            if keyed.base.api_key.is_none() && self.api_key.is_some() {
                keyed.base.api_key = self.api_key.clone();
            }
            let (request, transport) = self.current();
            if let Err(error) = request.apply(&mut keyed) {
                return error_message(model, error);
            }
            let options = &keyed;
            let (routed, prepared) = match ai::model_registry::prepare_request(model, options) {
                Ok(prepared) => prepared,
                Err(error) => return error_message(model, error),
            };
            let model = routed.as_ref().unwrap_or(model);
            let options = prepared.as_ref().unwrap_or(options);
            match &self.router {
                Some(router) => {
                    ai::dispatch::stream_simple_routed(router, model, context, options, &*transport, sink).await
                }
                None => ai::dispatch::stream_simple(model, context, options, &*transport, sink).await,
            }
            .unwrap_or_else(|e| error_message(model, e))
        })
    }
}

pub fn error_message(model: &Model, error: String) -> AssistantMessage {
    let mut message: AssistantMessage = ultron_json::JsonDecode::from_json(&json!({
        "role": "assistant",
        "content": [], "api": model.api, "provider": model.provider, "model": model.id,
        "usage": ai::Usage::default(), "stopReason": "stop", "timestamp": now_ms(),
    }))
    .expect("an empty assistant message deserializes");
    message.stop_reason = StopReason::Error;
    message.error_message = Some(error);
    message
}
