//! Claude models: the subscription first, Anthropic API credits second.
//!
//! Problem: a Max plan's five-hour or weekly window runs out mid-session, and every later `claude -p` call fails
//! until the reset. Max plans also carry monthly API credits on a linked Console organization; a key from that
//! organization bills those credits (and stops with a billing error once they are gone, never charging the plan).
//!
//! Every `claude-subscription` call goes through [`Router::stream`] (`dispatch`, the session lane and inference
//! frames all call it), so no path can skip it. `claude-code/<id>` requests with tools also run on the subscription
//! ([`Router::stream_claude_code`]) but never fall back: that provider never billed an API key. The model's tool list is untouched: this is host-side routing
//! of one Messages call, the transcript and its `[rlm]` tool list go to the API exactly as they went to the CLI.
//!
//! Trace: turn 1 runs `claude -p`; it fails with the plan's usage limit ([`super::limit`]) before any content
//! reached the sink, so the same model id and context stream from `anthropic/<id>` with the configured key, and
//! the message carries one [`ROUTE_DIAGNOSTIC`] ("Claude subscription limit reached; using API credits until
//! <reset>"). Turns 2..n go straight to the API until the reset (or [`DEFAULT_HOLD_MS`] when none was reported),
//! with no CLI spawned. The first turn after the reset tries the subscription again and, unless it is still out of
//! usage, carries a route diagnostic naming the switch back. A failed API call ends the hold too (a revoked key, the
//! credits gone, an outage): the next turn tries the subscription again rather than failing on the API until the
//! reset, and a plan still out of usage starts a new hold. A transient 429/529, an error after streamed content,
//! fallback turned off (`claude.apiFallback: false`) or no API key leave the subscription's error as it was (no
//! key adds [`KEY_HINT`]). The hold lives in this process only.
//!
//! With no API key, an `agy` on the router's `PATH`/`HOME` takes the API's place: the same hold, the call on
//! `antigravity-cli/<id>` ([`antigravity_fallback_model`]) and a route diagnostic naming `antigravity`.

use super::{Config, ERROR_DIAGNOSTIC, catalog};
use crate::http::Transport;
use crate::options::SimpleStreamOptions;
use crate::types::{
    AssistantMessage, AssistantMessageDiagnostic, AssistantMessageEvent, EventSink, Model, StopReason,
    TranscriptContext,
};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

/// The diagnostic on the message where routing switched; `details.route` is `api` or `subscription`, and
/// `details.notice` is the line a UI shows.
pub const ROUTE_DIAGNOSTIC: &str = "claude_subscription_route";
/// How long calls stay on the API when the subscription named no reset time.
pub const DEFAULT_HOLD_MS: i64 = 60 * 60 * 1000;
/// Appended to an out-of-usage error when no API key is configured.
pub const KEY_HINT: &str = "To continue on API credits until the limit resets, set ANTHROPIC_API_KEY (or store an `anthropic` api_key credential in auth.json) to a key from the Console organization that receives your plan's monthly API credits; Claude Code itself never sees that key.";
/// Starts the error when the API credits are exhausted too.
pub const BOTH_EXHAUSTED: &str = "Claude subscription usage limit reached and the Anthropic API credits are exhausted";

pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;
pub type Lookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
/// Stands in for the `agy` call in tests: the Antigravity model, the transcript and the request.
pub type AntigravityRunner =
    Arc<dyn Fn(&Model, &TranscriptContext, &SimpleStreamOptions) -> Result<AssistantMessage, String> + Send + Sync>;

/// Where the router reads time, keys and settings, and (tests) how it runs the subscription.
#[derive(Clone)]
pub struct RouterOptions {
    /// Epoch milliseconds.
    pub clock: Clock,
    /// The process environment (`ANTHROPIC_API_KEY`, `ULTRON_CODING_AGENT_DIR`, `HOME`).
    pub env: Lookup,
    /// The agent directory holding `auth.json` and `settings.json`; else resolved from `env`.
    pub agent_dir: Option<PathBuf>,
    /// The subscription's config; else [`super::config_for`] per call.
    pub subscription: Option<Config>,
    /// The API's base URL; else `providers.anthropic.baseUrl` of the agent directory's models.json; else the
    /// Anthropic model's.
    pub api_base_url: Option<String>,
}

impl Default for RouterOptions {
    fn default() -> Self {
        RouterOptions {
            clock: Arc::new(jsrt::date::now_ms),
            env: Arc::new(|name| std::env::var(name).ok().filter(|v| !v.is_empty())),
            agent_dir: None,
            subscription: None,
            api_base_url: None,
        }
    }
}

/// The routing state of one process: until when calls skip the subscription. It changes only under its lock, by
/// [`Router::start_hold`] and [`Router::end_hold`]; ending names the hold it ends, so a call that read an old hold
/// never clears a newer one another call started meanwhile.
pub struct Router {
    options: RouterOptions,
    hold: Mutex<Option<i64>>,
    antigravity: Option<AntigravityRunner>,
}

static GLOBAL: LazyLock<Arc<Router>> = LazyLock::new(|| Arc::new(Router::new(RouterOptions::default())));

/// The process's router.
pub fn global() -> Arc<Router> {
    GLOBAL.clone()
}

/// Holds `Start` until content arrives and the terminal event until the call is decided, so a call that failed
/// before any output can be replaced without the sink seeing it, and the terminal event carries the final message.
struct Gate<'s, 'e> {
    sink: &'s mut EventSink<'e>,
    start: Option<AssistantMessageEvent>,
    committed: bool,
}

impl<'s, 'e> Gate<'s, 'e> {
    fn new(sink: &'s mut EventSink<'e>) -> Self {
        Gate {
            sink,
            start: None,
            committed: false,
        }
    }

    fn event(&mut self, event: &AssistantMessageEvent) {
        match event {
            AssistantMessageEvent::Start { .. } if !self.committed => self.start = Some(event.clone()),
            AssistantMessageEvent::Done { .. } | AssistantMessageEvent::Error { .. } => {}
            _ => {
                self.commit();
                (self.sink)(event);
            }
        }
    }

    fn commit(&mut self) {
        self.committed = true;
        if let Some(start) = self.start.take() {
            (self.sink)(&start);
        }
    }

    /// Flush what was held and end the stream with `message`.
    fn finish(mut self, message: &AssistantMessage) {
        self.commit();
        let reason = message.stop_reason;
        let event = if matches!(reason, StopReason::Error | StopReason::Aborted) {
            AssistantMessageEvent::Error {
                reason,
                error: message.clone(),
            }
        } else {
            AssistantMessageEvent::Done {
                reason,
                message: message.clone(),
            }
        };
        (self.sink)(&event);
    }
}

/// `Some(reset)` when the subscription's message failed with the plan's usage limit ([`super::limit`]).
pub fn usage_limit_of(message: &AssistantMessage) -> Option<Option<i64>> {
    let details = message
        .diagnostics
        .iter()
        .flatten()
        .find(|d| d.kind == ERROR_DIAGNOSTIC)?
        .details
        .as_ref()?;
    (details.get("usage_limit") == Some(&Value::Bool(true))).then(|| details.get("resets_at").and_then(Value::as_i64))
}

/// Anthropic's answer once the credits are gone: `Your credit balance is too low ... Plans & Billing` (400) or a
/// `billing_error` (402); the recorded native text is `Credit balance is too low`.
fn billing_exhausted(text: &str) -> bool {
    let text = text.to_lowercase();
    text.contains("credit balance") || text.contains("billing")
}

/// `isAnthropicAdaptiveThinkingModel` of `packages/ai/scripts/generate-models.ts`: families that think adaptively.
fn adaptive_family(id: &str) -> bool {
    [
        "opus-4-6",
        "opus-4.6",
        "opus-4-7",
        "opus-4.7",
        "opus-4-8",
        "opus-4.8",
        "opus-5",
        "opus.5",
        "sonnet-4-6",
        "sonnet-4.6",
        "sonnet-5",
        "sonnet.5",
        "fable-5",
        "mythos-5",
        "haiku-5",
        "haiku.5",
    ]
    .iter()
    .any(|family| id.contains(family))
}

/// The newest older release of `id`'s family in the generated catalog: `claude-sonnet-5-5` -> `claude-sonnet-5`.
fn family_template(id: &str) -> Option<&'static Model> {
    let mut stem = id;
    while let Some((head, version)) = stem.rsplit_once('-') {
        if version.is_empty() || !version.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        if let Some(model) = crate::models::builtin_model("anthropic", head) {
            return Some(model);
        }
        stem = head;
    }
    None
}

/// `anthropic/<id>` for `claude-subscription/<id>`: aliases and `[1m]` resolved to the canonical id.
///
/// The catalog is generated (models.dev through `packages/ai/scripts/generate-models.ts`, then
/// `data/generate-models.mjs`) and may lag a release the subscription already serves (`claude-sonnet-5-5`). Such
/// an id takes the family's newest catalog entry as its template (limits, cost, compat), with the flags the
/// generator gives the family: `forceAdaptiveThinking` for adaptive families, and no `off` thinking level where
/// the API rejects `thinking: disabled` ([`catalog::MANDATORY_THINKING`]).
pub fn api_model(model: &Model) -> Model {
    let id = catalog::canonical(&model.id);
    if let Some(known) = crate::models::builtin_model("anthropic", id) {
        return known.clone();
    }
    let mut api = family_template(id).cloned().unwrap_or_else(|| {
        let mut api = model.clone();
        api.api = "anthropic-messages".into();
        api.provider = "anthropic".into();
        api
    });
    api.id = id.to_string();
    api.name = model.name.clone();
    api.base_url = catalog::UPSTREAM.into();
    if adaptive_family(id) {
        api.reasoning = true;
        api.compat
            .get_or_insert_default()
            .insert("forceAdaptiveThinking".into(), Value::Bool(true));
    }
    if catalog::MANDATORY_THINKING.iter().any(|family| id.starts_with(family)) {
        let levels = api.thinking_level_map.get_or_insert_default();
        levels.insert("off".into(), None);
        levels.insert("minimal".into(), None);
    }
    api
}

fn route(route: &str, notice: String, extra: Map<String, Value>) -> AssistantMessageDiagnostic {
    let mut details = Map::new();
    details.insert("route".into(), route.into());
    details.insert("notice".into(), notice.into());
    details.extend(extra);
    AssistantMessageDiagnostic {
        kind: ROUTE_DIAGNOSTIC.into(),
        timestamp: jsrt::date::now_ms(),
        error: None,
        details: Some(details),
    }
}

/// Text `notice` of the switch to the API.
pub fn api_notice(until: i64) -> String {
    format!(
        "Claude subscription limit reached; using API credits until {}",
        jsrt::date::iso_string(until)
    )
}

/// Text `notice` of the switch to Antigravity.
pub fn antigravity_notice(until: i64) -> String {
    format!(
        "Claude subscription limit reached; using Antigravity until {}",
        jsrt::date::iso_string(until)
    )
}

fn errored(model: &Model, error: String) -> AssistantMessage {
    let mut message = AssistantMessage::pending(model, jsrt::date::now_ms());
    message.stop_reason = StopReason::Error;
    message.error_message = Some(error);
    message
}

/// `antigravity-cli/<id>` serving `model` (`claude-*-5-6` and `claude-*-5-5`, aliases and `[1m]` resolved), tiered by
/// `reasoning`. Antigravity serves no 5.6 models, so they run on their 5.5 counterparts, and no Haiku 5.5, so Haiku
/// runs on Sonnet's low tier. Other models have no counterpart.
pub fn antigravity_fallback_model(model: &Model, reasoning: Option<&str>) -> Option<Model> {
    let tier = match reasoning {
        Some("minimal" | "low") => "low",
        Some("high" | "xhigh") => "high",
        _ => "medium",
    };
    let id = match catalog::canonical(&model.id) {
        "claude-opus-5-6" | "claude-opus-5-5" => format!("claude-opus-5-5-{tier}"),
        "claude-sonnet-5-6" | "claude-sonnet-5-5" => format!("claude-sonnet-5-5-{tier}"),
        "claude-haiku-5-5" => "claude-sonnet-5-5-low".to_string(),
        _ => return None,
    };
    crate::models::antigravity_model(&id)
}

const AGY_HOME_PREFIXES: &[&str] = &[".gemini/antigravity-cli/bin", ".local/bin", "bin"];
const AGY_SYSTEM_PREFIXES: &[&str] = &["/opt/homebrew/bin", "/usr/local/bin"];

pub const SUBSCRIPTION_NOTICE: &str = "Claude subscription available again; back on the subscription";

impl Router {
    pub fn new(options: RouterOptions) -> Self {
        Router {
            options,
            hold: Mutex::new(None),
            antigravity: None,
        }
    }

    /// Answer Antigravity calls with `runner` instead of spawning `agy`; availability still follows `env`.
    #[must_use]
    pub fn with_antigravity_runner(mut self, runner: AntigravityRunner) -> Self {
        self.antigravity = Some(runner);
        self
    }

    fn env_var(&self, name: &str, options: &SimpleStreamOptions) -> Option<String> {
        let own = options
            .base
            .env
            .as_ref()
            .and_then(|e| e.get(name))
            .filter(|v| !v.is_empty());
        own.cloned().or_else(|| (self.options.env)(name))
    }

    /// `agy` on the request's or router's `PATH`, or in its standard install directories. System prefixes count
    /// only with a non-empty `PATH`, so an empty synthetic environment never finds a machine-wide `agy`.
    fn resolve_agy(&self, options: &SimpleStreamOptions) -> Option<PathBuf> {
        let path = self.env_var("PATH", options).unwrap_or_default();
        if !path.is_empty()
            && let Some(found) = jsrt::process::which("agy", &path)
        {
            return Some(found);
        }
        let home = self
            .env_var("HOME", options)
            .map(PathBuf::from)
            .filter(|h| h.is_absolute());
        let mut prefixes: Vec<String> = home
            .iter()
            .flat_map(|h| AGY_HOME_PREFIXES.iter().map(move |p| h.join(p).display().to_string()))
            .collect();
        if !path.is_empty() {
            prefixes.extend(AGY_SYSTEM_PREFIXES.iter().map(|p| (*p).to_string()));
        }
        jsrt::process::which("agy", &prefixes.join(":"))
    }

    /// The Antigravity model that serves `model` and the `agy` that will run it.
    fn antigravity_target(&self, model: &Model, options: &SimpleStreamOptions) -> Option<(Model, PathBuf)> {
        let agy_bin = self.resolve_agy(options)?;
        Some((
            antigravity_fallback_model(model, options.reasoning.as_deref())?,
            agy_bin,
        ))
    }

    /// The fallback's call while held until `until`; a failed one ends the hold.
    #[expect(
        clippy::too_many_arguments,
        reason = "internal wiring helper; parameters match distinct caller inputs"
    )]
    async fn fallback_held(
        &self,
        switch: &Switch,
        fallback: Fallback,
        model: &Model,
        context: &TranscriptContext,
        options: &SimpleStreamOptions,
        transport: &dyn Transport,
        sink: &mut EventSink<'_>,
    ) -> AssistantMessage {
        let message = match fallback {
            Fallback::Api(key) => self.api(model, context, options, transport, sink, &key, switch).await,
            Fallback::Antigravity(target) => {
                let (agy_model, agy_bin) = *target;
                self.antigravity(&agy_model, &agy_bin, context, options, sink, switch)
                    .await
            }
        };
        if message.stop_reason == StopReason::Error {
            self.end_hold(switch.until);
        }
        message
    }

    /// Where an out-of-usage call goes: API credits when a key exists, else Antigravity when `agy` serves it.
    fn fallback(&self, model: &Model, options: &SimpleStreamOptions, agent_dir: &std::path::Path) -> Option<Fallback> {
        if let Some(key) = self.api_key(options, agent_dir) {
            return Some(Fallback::Api(key));
        }
        self.antigravity_target(model, options)
            .map(|target| Fallback::Antigravity(Box::new(target)))
    }

    async fn antigravity(
        &self,
        agy_model: &Model,
        agy_bin: &Path,
        context: &TranscriptContext,
        options: &SimpleStreamOptions,
        sink: &mut EventSink<'_>,
        switch: &Switch,
    ) -> AssistantMessage {
        let mut request = options.clone();
        request.base.api_key = Some(crate::models::ANTIGRAVITY_REQUEST_KEY.into());
        self.pin_agy(&mut request, agy_bin);
        let mut gate = Gate::new(sink);
        let result = match &self.antigravity {
            Some(run) => run(agy_model, context, &request),
            None => {
                let mut forward = |event: &AssistantMessageEvent| gate.event(event);
                crate::antigravity::stream_simple(agy_model, context, &request, &mut forward).await
            }
        };
        let mut message = result.unwrap_or_else(|error| errored(agy_model, error));
        if let Some(reason) = &switch.reason {
            let mut extra = Map::new();
            extra.insert("provider".into(), agy_model.provider.clone().into());
            extra.insert("model".into(), agy_model.id.clone().into());
            extra.insert("until".into(), switch.until.into());
            extra.insert("reason".into(), reason.clone().into());
            message
                .diagnostics
                .get_or_insert_default()
                .insert(0, route("antigravity", antigravity_notice(switch.until), extra));
        }
        gate.finish(&message);
        message
    }

    /// Puts `agy_bin`'s directory first on the request's `PATH` (and keeps `HOME`), so the client runs the `agy` that
    /// was detected.
    fn pin_agy(&self, request: &mut SimpleStreamOptions, agy_bin: &Path) {
        let inherited = self.env_var("PATH", request);
        let home = self.env_var("HOME", request);
        let dir = agy_bin.parent().map_or_default(|d| d.display().to_string());
        let path = match inherited {
            Some(rest) if !dir.is_empty() => format!("{dir}:{rest}"),
            Some(rest) => rest,
            None => dir,
        };
        let env = request.base.env.get_or_insert_default();
        env.insert("PATH".into(), path);
        if let Some(home) = home {
            env.insert("HOME".into(), home);
        }
    }

    /// Until when calls go straight to the API (epoch ms), if they do.
    pub fn held_until(&self) -> Option<i64> {
        *jsrt::sync::lock(&self.hold)
    }

    /// The plan is out of usage until `until`: calls go to the API until then (or until a later hold's end).
    fn start_hold(&self, until: i64) {
        let mut hold = jsrt::sync::lock(&self.hold);
        *hold = Some(hold.map_or(until, |held| held.max(until)));
    }

    /// End the hold until `until`, unless another call replaced it since it was read.
    fn end_hold(&self, until: i64) {
        let mut hold = jsrt::sync::lock(&self.hold);
        if *hold == Some(until) {
            *hold = None;
        }
    }

    fn agent_dir(&self) -> PathBuf {
        self.options.agent_dir.clone().unwrap_or_else(|| {
            let env = &self.options.env;
            let home = env("HOME").map_or_default(PathBuf::from);
            config::paths::agent_dir(|name| env(name), &home)
        })
    }

    /// `providers.anthropic.baseUrl` of the agent directory's models.json: the fallback goes where every other
    /// `anthropic` call goes (a proxy, a gateway, a test's stub), never past that override to the public API.
    fn configured_base_url(&self) -> Option<String> {
        let path = config::paths::AgentPaths::new(self.agent_dir()).models();
        crate::model_config::ModelConfig::load(Some(&path.to_string_lossy()))
            .provider("anthropic")?
            .get("baseUrl")?
            .as_str()
            .filter(|url| !url.trim().is_empty())
            .map(str::to_string)
    }

    /// `claude.apiFallback` of the global settings (default on).
    fn enabled(&self, agent_dir: &std::path::Path) -> bool {
        config::settings::SettingsManager::create(agent_dir, agent_dir, false).claude_api_fallback()
    }

    /// The fallback's API key: `ANTHROPIC_API_KEY` (the request's env, then the process's), else the auth store's
    /// `anthropic` api_key credential. Never an OAuth token: that is the subscription again.
    fn api_key(&self, options: &SimpleStreamOptions, agent_dir: &std::path::Path) -> Option<String> {
        let usable = |key: &String| !key.trim().is_empty() && !crate::anthropic::is_oauth_token(key);
        let name = crate::env::ANTHROPIC_API_KEY_ENV;
        let request = options.base.env.as_ref().and_then(|env| env.get(name)).cloned();
        if let Some(key) = request.or_else(|| (self.options.env)(name)).filter(usable) {
            return Some(key);
        }
        let path = config::paths::AgentPaths::new(agent_dir).auth();
        let stored = config::auth::read_stored_credential(&path, "anthropic")?;
        if stored.get("type").and_then(Value::as_str) != Some("api_key") {
            return None;
        }
        let resolved = config::auth::AuthStorage::create(path).read("anthropic").ok()??;
        resolved
            .get("key")
            .and_then(Value::as_str)
            .map(str::to_string)
            .filter(usable)
    }

    async fn subscription(
        &self,
        model: &Model,
        context: &TranscriptContext,
        options: &SimpleStreamOptions,
        sink: &mut EventSink<'_>,
    ) -> AssistantMessage {
        match &self.options.subscription {
            Some(config) => super::stream_with(model, context, options, config.clone(), sink).await,
            None => super::stream_simple(model, context, options, sink).await,
        }
    }

    /// A `claude-code/<id>` request with tools, on the subscription only (never API credits: `claude-code` never
    /// used a key), or refused while a backend override is set ([`super::claude_code_lane`]); `None` for a request
    /// that stays on `claude -p`.
    pub async fn stream_claude_code(
        &self,
        model: &Model,
        context: &TranscriptContext,
        options: &SimpleStreamOptions,
        sink: &mut EventSink<'_>,
    ) -> Option<AssistantMessage> {
        use super::claude_code_lane::{Route, refuse, route};
        let env = || {
            let config = self.options.subscription.clone().unwrap_or_default();
            super::process::base_env(&config, options.base.env.as_ref())
        };
        let subscription = match route(model, context, env)? {
            Route::Refused(error) => return Some(refuse(model, error, sink)),
            Route::Subscription(subscription) => subscription,
        };
        if self.options.subscription.is_some() {
            return Some(self.subscription(&subscription, context, options, sink).await);
        }
        let config = super::config_for(&subscription, options).and_then(|(mut config, _)| {
            let cli_env = crate::claude_code_cli::child_env(&options.base);
            let bin = crate::claude_code_cli::resolve_claude_cli(&cli_env).map_err(super::ClaudeError::Missing)?;
            config.command = Some(vec![bin]);
            Ok(config)
        });
        Some(match config {
            Ok(config) => super::stream_with(&subscription, context, options, config, sink).await,
            Err(error) => refuse(model, error.to_string(), sink),
        })
    }

    /// One `claude-subscription` call: the subscription, or the API while the plan is out of usage.
    pub async fn stream(
        &self,
        model: &Model,
        context: &TranscriptContext,
        options: &SimpleStreamOptions,
        transport: &dyn Transport,
        sink: &mut EventSink<'_>,
    ) -> AssistantMessage {
        let agent_dir = self.agent_dir();
        if !self.enabled(&agent_dir) {
            *jsrt::sync::lock(&self.hold) = None;
            return self.subscription(model, context, options, sink).await;
        }
        let now = (self.options.clock)();
        let mut expired = false;
        if let Some(until) = self.held_until() {
            if now < until {
                if let Some(fallback) = self.fallback(model, options, &agent_dir) {
                    return self
                        .fallback_held(
                            &Switch { until, reason: None },
                            fallback,
                            model,
                            context,
                            options,
                            transport,
                            sink,
                        )
                        .await;
                }
            } else {
                expired = true;
            }
            self.end_hold(until);
        }
        let mut gate = Gate::new(sink);
        let mut message = {
            let mut forward = |event: &AssistantMessageEvent| gate.event(event);
            self.subscription(model, context, options, &mut forward).await
        };
        let limit = usage_limit_of(&message);
        match limit {
            Some(resets_at) if !gate.committed => match self.fallback(model, options, &agent_dir) {
                Some(fallback) => {
                    let until = resets_at.filter(|r| *r > now).unwrap_or(now + DEFAULT_HOLD_MS);
                    self.start_hold(until);
                    let switch = Switch {
                        until,
                        reason: Some(message.error_message.clone().unwrap_or_default()),
                    };
                    return self
                        .fallback_held(&switch, fallback, model, context, options, transport, gate.sink)
                        .await;
                }
                None => {
                    let error = message.error_message.get_or_insert_default();
                    error.push_str(&format!(" ({KEY_HINT})"));
                }
            },
            _ if expired => {
                let mut extra = Map::new();
                extra.insert("provider".into(), super::PROVIDER.into());
                message
                    .diagnostics
                    .get_or_insert_default()
                    .insert(0, route("subscription", SUBSCRIPTION_NOTICE.into(), extra));
            }
            _ => {}
        }
        gate.finish(&message);
        message
    }

    /// The call on API credits: same model id, same context, the fallback key.
    #[expect(
        clippy::too_many_arguments,
        reason = "internal wiring helper; parameters match distinct caller inputs"
    )]
    async fn api(
        &self,
        model: &Model,
        context: &TranscriptContext,
        options: &SimpleStreamOptions,
        transport: &dyn Transport,
        sink: &mut EventSink<'_>,
        key: &str,
        switch: &Switch,
    ) -> AssistantMessage {
        let mut api_model = api_model(model);
        if let Some(base) = self.options.api_base_url.clone().or_else(|| self.configured_base_url()) {
            api_model.base_url = base;
        }
        let mut request = options.clone();
        request.base.api_key = Some(key.to_string());
        let mut gate = Gate::new(sink);
        let result = {
            let mut forward = |event: &AssistantMessageEvent| gate.event(event);
            crate::anthropic::stream_simple(&api_model, context, &request, transport, &mut forward).await
        };
        let mut message = result.unwrap_or_else(|error| errored(&api_model, error));
        if message.stop_reason == StopReason::Error
            && let Some(error) = message.error_message.clone().filter(|e| billing_exhausted(e))
        {
            let until = self
                .held_until()
                .map_or_default(|u| format!(" until {}", jsrt::date::iso_string(u)));
            message.error_message = Some(format!(
                "{BOTH_EXHAUSTED}: the subscription is out of usage{until}, and the API answered: {error}"
            ));
        }
        if let Some(reason) = &switch.reason {
            let mut extra = Map::new();
            extra.insert("provider".into(), "anthropic".into());
            extra.insert("model".into(), api_model.id.clone().into());
            extra.insert("until".into(), switch.until.into());
            extra.insert("reason".into(), reason.clone().into());
            message
                .diagnostics
                .get_or_insert_default()
                .insert(0, route("api", api_notice(switch.until), extra));
        }
        gate.finish(&message);
        message
    }
}

enum Fallback {
    Api(String),
    Antigravity(Box<(Model, PathBuf)>),
}

/// An active hold; `reason` is set on the call that switched, which then carries the route diagnostic.
struct Switch {
    until: i64,
    reason: Option<String>,
}
