//! Claude subscription routing with automatic fallback to Anthropic API credits when the
//! subscription's usage window is exhausted.

use super::{Config, ERROR_DIAGNOSTIC, catalog};
use ai_types::http::Transport;
use ai_types::options::SimpleStreamOptions;
use ai_types::types::{
    AssistantMessage,
    AssistantMessageDiagnostic,
    AssistantMessageEvent,
    EventSink,
    Model,
    StopReason,
    TranscriptContext,
};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
use ultron_json::{JsonMap, JsonValue};

/// Diagnostic kind attached when routing switches between subscription and API credits.
pub const ROUTE_DIAGNOSTIC: &str = "claude_subscription_route";
/// Default hold duration when the subscription reports no reset timestamp.
pub const DEFAULT_HOLD_MS: i64 = 60 * 60 * 1000;
/// Appended to an out-of-usage error when no API key is configured.
pub const KEY_HINT: &str = concat!(
    "To continue on API credits until the limit resets, set ANTHROPIC_API_KEY ",
    "(or store an `anthropic` api_key credential in auth.json) to a key from the ",
    "Console organization that receives your plan's monthly API credits; ",
    "Claude Code itself never sees that key.",
);
/// Prefix when both the subscription and API credits are exhausted.
pub const BOTH_EXHAUSTED: &str =
    "Claude subscription usage limit reached and the Anthropic API credits are exhausted";

pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;
pub type Lookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Dependencies for [`Router`]: clock, env lookup, agent dir, and test overrides.
#[derive(Clone)]
pub struct RouterOptions {
    pub clock: Clock,
    pub env: Lookup,
    pub agent_dir: Option<PathBuf>,
    pub subscription: Option<Config>,
    pub api_base_url: Option<String>,
}

impl Default for RouterOptions {
    fn default() -> Self {
        RouterOptions {
            clock: Arc::new(jsrt::date::now_ms),
            env: Arc::new(|name| std::env::var(name).ok().filter(|val| !val.is_empty())),
            agent_dir: None,
            subscription: None,
            api_base_url: None,
        }
    }
}

/// Process-local routing state tracking when calls bypass the subscription for API credits.
pub struct Router {
    options: RouterOptions,
    hold: Mutex<Option<i64>>,
}

static GLOBAL: LazyLock<Arc<Router>> =
    LazyLock::new(|| Arc::new(Router::new(RouterOptions::default())));

/// Returns the process-wide router.
pub fn global() -> Arc<Router> {
    GLOBAL.clone()
}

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
            AssistantMessageEvent::Start { .. } if !self.committed => {
                self.start = Some(event.clone());
            }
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

/// Returns `Some(resets_at)` when `message` failed with the plan's usage limit.
pub fn usage_limit_of(message: &AssistantMessage) -> Option<Option<i64>> {
    let details = message
        .diagnostics
        .iter()
        .flatten()
        .find(|diag| diag.kind == ERROR_DIAGNOSTIC)?
        .details
        .as_ref()?;
    let is_limit = details.get("usage_limit") == Some(&JsonValue::Bool(true));
    is_limit.then(|| details.get("resets_at").and_then(JsonValue::as_i64))
}

fn billing_exhausted(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.contains("credit balance") || lower.contains("billing")
}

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

fn family_template(id: &str) -> Option<&'static Model> {
    let mut stem = id;
    while let Some((head, version)) = stem.rsplit_once('-') {
        if version.is_empty() || !version.chars().all(|ch| ch.is_ascii_digit()) {
            return None;
        }
        if let Some(model) = ai_catalog::models::builtin_model("anthropic", head) {
            return Some(model);
        }
        stem = head;
    }
    None
}

/// Maps `claude-subscription/<id>` to the corresponding `anthropic/<id>` API model.
pub fn api_model(model: &Model) -> Model {
    let id = catalog::canonical(&model.id);
    if let Some(known) = ai_catalog::models::builtin_model("anthropic", id) {
        return known.clone();
    }

    let mut api = family_template(id).cloned().unwrap_or_else(|| {
        let mut fallback = model.clone();
        fallback.api = "anthropic-messages".into();
        fallback.provider = "anthropic".into();
        fallback
    });
    api.id = id.to_string();
    api.name = model.name.clone();
    api.base_url = catalog::UPSTREAM.into();

    if adaptive_family(id) {
        api.reasoning = true;
        api.compat
            .get_or_insert_default()
            .insert("forceAdaptiveThinking".into(), JsonValue::Bool(true));
    }
    if catalog::MANDATORY_THINKING
        .iter()
        .any(|family| id.starts_with(family))
    {
        let levels = api.thinking_level_map.get_or_insert_default();
        levels.insert("off".into(), None);
        levels.insert("minimal".into(), None);
    }
    api
}

fn route_diagnostic(
    route: &str,
    notice: String,
    extra: JsonMap,
) -> AssistantMessageDiagnostic {
    let mut details = JsonMap::new();
    details.insert("route".into(), JsonValue::from(route));
    details.insert("notice".into(), JsonValue::from(notice));
    for (key, value) in extra {
        details.insert(key, value);
    }
    AssistantMessageDiagnostic {
        kind: ROUTE_DIAGNOSTIC.into(),
        timestamp: jsrt::date::now_ms(),
        error: None,
        details: Some(details),
    }
}

/// Human-readable notice when routing switches to API credits.
pub fn api_notice(until: i64) -> String {
    format!(
        "Claude subscription limit reached; using API credits until {}",
        jsrt::date::iso_string(until)
    )
}

pub const SUBSCRIPTION_NOTICE: &str =
    "Claude subscription available again; back on the subscription";

enum HoldState {
    None,
    Expired,
    UseApi { until: i64, key: String },
}

fn prepend_subscription_notice(message: &mut AssistantMessage) {
    let mut extra = JsonMap::new();
    extra.insert("provider".into(), JsonValue::from(super::PROVIDER));
    message.diagnostics.get_or_insert_default().insert(
        0,
        route_diagnostic("subscription", SUBSCRIPTION_NOTICE.into(), extra),
    );
}

struct UsageLimitContext<'a> {
    resets_at: Option<i64>,
    now: i64,
    agent_dir: &'a std::path::Path,
    model: &'a Model,
    context: &'a TranscriptContext,
    options: &'a SimpleStreamOptions,
    transport: &'a dyn Transport,
}

struct ApiCall<'a> {
    model: &'a Model,
    context: &'a TranscriptContext,
    options: &'a SimpleStreamOptions,
    transport: &'a dyn Transport,
    key: &'a str,
    switched: Option<Switch>,
}

struct Switch {
    until: i64,
    reason: String,
}

impl Router {
    pub fn new(options: RouterOptions) -> Self {
        Router {
            options,
            hold: Mutex::new(None),
        }
    }

    pub fn held_until(&self) -> Option<i64> {
        *jsrt::sync::lock(&self.hold)
    }

    fn start_hold(&self, until: i64) {
        let mut hold = jsrt::sync::lock(&self.hold);
        *hold = Some(hold.map_or(until, |held| held.max(until)));
    }

    fn end_hold(&self, until: i64) {
        let mut hold = jsrt::sync::lock(&self.hold);
        if *hold == Some(until) {
            *hold = None;
        }
    }

    async fn api_held(
        &self,
        until: i64,
        call: ApiCall<'_>,
        sink: &mut EventSink<'_>,
    ) -> AssistantMessage {
        let message = self.api(call, sink).await;
        if message.stop_reason == StopReason::Error {
            self.end_hold(until);
        }
        message
    }

    fn agent_dir(&self) -> PathBuf {
        self.options.agent_dir.clone().unwrap_or_else(|| {
            let env = &self.options.env;
            let home = env("HOME").map_or_else(PathBuf::new, PathBuf::from);
            config::paths::agent_dir(|name| env(name), &home)
        })
    }

    fn configured_base_url(&self) -> Option<String> {
        let path = config::paths::AgentPaths::new(self.agent_dir()).models();
        ai_catalog::model_config::ModelConfig::load(Some(&path.to_string_lossy()))
            .provider("anthropic")?
            .get("baseUrl")?
            .as_str()
            .filter(|url| !url.trim().is_empty())
            .map(str::to_string)
    }

    fn enabled(&self, agent_dir: &std::path::Path) -> bool {
        config::settings::SettingsManager::create(agent_dir, agent_dir, false).claude_api_fallback()
    }

    fn api_key(
        &self,
        options: &SimpleStreamOptions,
        agent_dir: &std::path::Path,
    ) -> Option<String> {
        let usable = |key: &String| {
            !key.trim().is_empty() && !ai_anthropic::anthropic::is_oauth_token(key)
        };
        let name = ai_types::env::ANTHROPIC_API_KEY_ENV;
        let request = options
            .base
            .env
            .as_ref()
            .and_then(|env| env.get(name))
            .cloned();
        if let Some(key) = request.or_else(|| (self.options.env)(name)).filter(usable) {
            return Some(key);
        }

        let path = config::paths::AgentPaths::new(agent_dir).auth();
        let stored = config::auth::read_stored_credential(&path, "anthropic")?;
        if stored.get("type").and_then(JsonValue::as_str) != Some("api_key") {
            return None;
        }
        let resolved = config::auth::AuthStorage::create(path)
            .read("anthropic")
            .ok()??;
        resolved
            .get("key")
            .and_then(JsonValue::as_str)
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

    /// Routes a `claude-code/<id>` request declaring tools onto the subscription (never API
    /// credits), or refuses it if a conflicting backend override is set.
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
            let bin = crate::claude_code_cli::resolve_claude_cli(&cli_env)
                .map_err(super::ClaudeError::Missing)?;
            config.command = Some(vec![bin]);
            Ok(config)
        });
        Some(match config {
            Ok(config) => super::stream_with(&subscription, context, options, config, sink).await,
            Err(error) => refuse(model, error.to_string(), sink),
        })
    }

    /// Streams one `claude-subscription` call, falling back to Anthropic API credits when the
    /// subscription hits its usage window.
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
        let hold_state = self.check_hold(now, options, &agent_dir);
        if let HoldState::UseApi { until, key } = hold_state {
            let call = ApiCall {
                model,
                context,
                options,
                transport,
                key: &key,
                switched: None,
            };
            return self.api_held(until, call, sink).await;
        }
        let expired = matches!(hold_state, HoldState::Expired);

        let mut gate = Gate::new(sink);
        let mut message = {
            let mut forward = |event: &AssistantMessageEvent| gate.event(event);
            self.subscription(model, context, options, &mut forward).await
        };

        if let Some(resets_at) = usage_limit_of(&message).filter(|_| !gate.committed) {
            let ctx = UsageLimitContext {
                resets_at,
                now,
                agent_dir: &agent_dir,
                model,
                context,
                options,
                transport,
            };
            return self.handle_usage_limit(ctx, message, gate).await;
        }

        if expired {
            prepend_subscription_notice(&mut message);
        }
        gate.finish(&message);
        message
    }

    fn check_hold(
        &self,
        now: i64,
        options: &SimpleStreamOptions,
        agent_dir: &std::path::Path,
    ) -> HoldState {
        let Some(until) = self.held_until() else {
            return HoldState::None;
        };
        if now < until
            && let Some(key) = self.api_key(options, agent_dir)
        {
            return HoldState::UseApi { until, key };
        }
        self.end_hold(until);
        if now >= until {
            HoldState::Expired
        } else {
            HoldState::None
        }
    }

    async fn handle_usage_limit(
        &self,
        ctx: UsageLimitContext<'_>,
        mut message: AssistantMessage,
        gate: Gate<'_, '_>,
    ) -> AssistantMessage {
        let Some(key) = self.api_key(ctx.options, ctx.agent_dir) else {
            let error = message.error_message.get_or_insert_default();
            error.push_str(&format!(" ({KEY_HINT})"));
            gate.finish(&message);
            return message;
        };

        let until = ctx
            .resets_at
            .filter(|reset| *reset > ctx.now)
            .unwrap_or(ctx.now + DEFAULT_HOLD_MS);
        self.start_hold(until);
        let switched = Switch {
            until,
            reason: message.error_message.clone().unwrap_or_default(),
        };
        let call = ApiCall {
            model: ctx.model,
            context: ctx.context,
            options: ctx.options,
            transport: ctx.transport,
            key: &key,
            switched: Some(switched),
        };
        self.api_held(until, call, gate.sink).await
    }

    async fn api(&self, call: ApiCall<'_>, sink: &mut EventSink<'_>) -> AssistantMessage {
        let mut target = api_model(call.model);
        if let Some(base) = self
            .options
            .api_base_url
            .clone()
            .or_else(|| self.configured_base_url())
        {
            target.base_url = base;
        }
        let mut request = call.options.clone();
        request.base.api_key = Some(call.key.to_string());

        let mut gate = Gate::new(sink);
        let result = {
            let mut forward = |event: &AssistantMessageEvent| gate.event(event);
            ai_anthropic::anthropic::stream_simple(
                &target,
                call.context,
                &request,
                call.transport,
                &mut forward,
            )
            .await
        };

        let mut message = result.unwrap_or_else(|error| {
            let mut msg = AssistantMessage::pending(&target, jsrt::date::now_ms());
            msg.stop_reason = StopReason::Error;
            msg.error_message = Some(error);
            msg
        });

        if message.stop_reason == StopReason::Error
            && let Some(error) = message
                .error_message
                .clone()
                .filter(|text| billing_exhausted(text))
        {
            let until = self
                .held_until()
                .map_or_else(String::new, |ts| format!(" until {}", jsrt::date::iso_string(ts)));
            message.error_message = Some(format!(
                "{BOTH_EXHAUSTED}: the subscription is out of usage{until}, and the API answered: {error}"
            ));
        }

        if let Some(switched) = call.switched {
            let mut extra = JsonMap::new();
            extra.insert("provider".into(), JsonValue::from("anthropic"));
            extra.insert("model".into(), JsonValue::from(target.id.as_str()));
            extra.insert("until".into(), JsonValue::from(switched.until));
            extra.insert("reason".into(), JsonValue::from(switched.reason));
            message.diagnostics.get_or_insert_default().insert(
                0,
                route_diagnostic("api", api_notice(switched.until), extra),
            );
        }

        gate.finish(&message);
        message
    }
}
