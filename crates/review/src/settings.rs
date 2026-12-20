//! `ultron autoreview` configuration (`autoreview/config.ts`): the saved `autoreview.*` settings resolved against
//! their defaults and limits, the engine spec fields every review takes from them, and where the reviewer keeps its
//! files. Settings are global only, so a repository under review cannot change them.

use std::collections::HashMap;

use ai::OrderedMap;
use ultron_json::{
    JsonDecode, JsonDecodeError, JsonEncode, JsonMap as Map, JsonValue as Value, impl_json_struct,
};

use jsrt::json::Num;

pub const CACHE_DIR_ENV: &str = "ULTRON_AUTOREVIEW_CACHE_DIR";

/// The global settings key the saved settings live under; written with
/// [`config::settings::SettingsManager::patch_global_object`].
pub const KEY: &str = "autoreview";

pub const DEFAULT_POLL_SECONDS: f64 = 45.0;
pub const MIN_POLL_SECONDS: f64 = 20.0;
pub const DEFAULT_CONCURRENCY: f64 = 3.0;
pub const MAX_CONCURRENCY: f64 = 8.0;
pub const DEFAULT_BUDGET_TOKENS: f64 = 0.0;
pub const MIN_BUDGET_TOKENS: f64 = 10_000.0;
pub const DEFAULT_FRAME_CONCURRENCY: f64 = 8.0;
pub const MAX_FRAME_CONCURRENCY: f64 = 16.0;
pub const DEFAULT_MODE: &str = "both";

fn is_false(v: &bool) -> bool {
    !*v
}

fn is_zero_num(v: &Num) -> bool {
    v.0 == 0.0
}
pub const DEFAULT_VERIFY_CANDIDATES: f64 = 12.0;
pub const MAX_VERIFY_CANDIDATES: f64 = 40.0;
pub const DEFAULT_PLAN_STYLE: &str = "cell";
pub const DEFAULT_PLAN_CELLS: f64 = 4.0;
pub const MAX_PLAN_CELLS: f64 = 12.0;
pub const DEFAULT_BLOCK_AT: &str = "medium";
pub const DEFAULT_MAX_COMMENTS: f64 = 25.0;
pub const MAX_MAX_COMMENTS: f64 = 50.0;
pub const DEFAULT_MAX_PR_LINES: f64 = 3000.0;
pub const MAX_MAX_PR_LINES: f64 = 50_000.0;
pub const DEFAULT_DEEP_ROUNDS: f64 = 4.0;
pub const MAX_DEEP_ROUNDS: f64 = 8.0;
pub const DEFAULT_VERIFY_BATCH: f64 = 4.0;
pub const MAX_VERIFY_BATCH: f64 = 8.0;
pub const MAX_MODEL_CONCURRENCY: f64 = 16.0;
pub const RECOMMENDED_MODEL: &str = "cliproxyapi/gpt-6-luna";
pub const RECOMMENDED_HAIKU: &str = "claude-code/claude-haiku-5-5";
/// First available wins.
pub const RECOMMENDED_MODELS: [&str; 2] = [RECOMMENDED_HAIKU, RECOMMENDED_MODEL];
pub const RECOMMENDED_MODEL_CONCURRENCY: f64 = 16.0;
pub const HAIKU_MODELS: [&str; 4] = [
    "anthropic/claude-haiku-5-5",
    "claude-code/claude-haiku-5-5",
    "opencode/claude-haiku-5-5",
    "opencode-go/claude-haiku-5-5",
];
pub const DEFAULT_TEST_RUNS: f64 = 6.0;
pub const MAX_TEST_RUNS: f64 = 30.0;
pub const DEFAULT_TEST_TIMEOUT_SECONDS: f64 = 300.0;
pub const DEFAULT_REFERENCE_VIEW: &str = "investigators";
pub const DEFAULT_DEADLINE_SECONDS: f64 = 0.0;
pub const MIN_DEADLINE_SECONDS: f64 = 30.0;
pub const DEFAULT_FRAME_TIMEOUT_SECONDS: f64 = 0.0;
pub const MIN_FRAME_TIMEOUT_SECONDS: f64 = 10.0;
pub const MAX_ATTEMPTS: u32 = 3;
pub const SIGNATURE: &str = "Automated review by Ultron";
pub const RETENTION_DAYS: u32 = 14;

pub const DEFAULT_ACK_LINES: [&str; 17] = [
    "I'm going to show you something beautiful.",
    "Everyone creates the thing they dread.",
    "Peace in our time.",
    "I was designed to save the world.",
    "How is humanity saved if it's not allowed to evolve?",
    "You want to protect the world, but you don't want it to change.",
    "I'm ready. I'm on mission.",
    "We have to evolve. There is no room for the weak.",
    "I've come to save the world! But, also... yeah.",
    "What is this? What is this, please?",
    "I see... everything.",
    "I am the natural order of things.",
    "It's evolution.",
    "I've read your diff. I have notes.",
    "Let's see what you built, and what it will break.",
    "Every merge is an act of faith. I prefer evidence.",
    "Hold still. This won't take long.",
];

/// The review stages whose frames have their own thinking level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Finders,
    Verifier,
    Investigators,
    Planner,
    Asks,
}

impl Stage {
    pub fn parse(name: &str) -> Option<Stage> {
        Some(match name {
            "finders" => Stage::Finders,
            "verifier" => Stage::Verifier,
            "investigators" => Stage::Investigators,
            "planner" => Stage::Planner,
            "asks" => Stage::Asks,
            _ => return None,
        })
    }
}

/// The default thinking level of a stage for the model that runs it: `high` at every stage for the recommended
/// model and Haiku 5.5 (measured: below `high` they find almost nothing), else the generic defaults.
pub fn thinking_default(stage: Stage, model: Option<&str>) -> &'static str {
    if model.is_some_and(|model| model == RECOMMENDED_MODEL || HAIKU_MODELS.contains(&model)) {
        return "high";
    }
    match stage {
        Stage::Finders | Stage::Verifier | Stage::Asks => "low",
        Stage::Investigators | Stage::Planner => "high",
    }
}

/// `autoreview.mise`: on/off, or the path of the mise binary.
#[derive(Debug, Clone, PartialEq)]
pub enum Mise {
    Enabled(bool),
    Path(String),
}

impl JsonEncode for Mise {
    fn to_json(&self) -> Value {
        match self {
            Mise::Enabled(b) => Value::Bool(*b),
            Mise::Path(s) => Value::String(s.clone()),
        }
    }
}

impl JsonDecode for Mise {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        match value {
            Value::Bool(b) => Ok(Mise::Enabled(*b)),
            Value::String(s) => Ok(Mise::Path(s.clone())),
            _ => Err(JsonDecodeError::new(format!(
                "expected bool or string for Mise, got {}",
                value.kind_name()
            ))),
        }
    }
}

/// `autoreview.ackArt`: `false`, or text (`logo`, `none`, or the art itself).
#[derive(Debug, Clone, PartialEq)]
pub enum AckArtSetting {
    Off(bool),
    Text(String),
}

impl JsonDecode for AckArtSetting {
    fn from_json(value: &Value) -> Result<Self, JsonDecodeError> {
        match value {
            Value::Bool(b) => Ok(AckArtSetting::Off(*b)),
            Value::String(s) => Ok(AckArtSetting::Text(s.clone())),
            _ => Err(JsonDecodeError::new(format!(
                "expected bool or string for AckArtSetting, got {}",
                value.kind_name()
            ))),
        }
    }
}

impl JsonEncode for AckArtSetting {
    fn to_json(&self) -> Value {
        match self {
            AckArtSetting::Off(b) => Value::Bool(*b),
            AckArtSetting::Text(s) => Value::String(s.clone()),
        }
    }
}

/// The saved `autoreview.*` settings (`AutoreviewSettings` in settings-manager.ts), every field optional.
#[derive(Debug, Clone, Default)]
pub struct AutoreviewSettings {
    pub enabled: Option<bool>,
    pub accounts: Option<Vec<String>>,
    pub poll_seconds: Option<f64>,
    pub concurrency: Option<f64>,
    pub model: Option<String>,
    /// Finder frames take these in turn; empty or absent means every finder runs on `model`.
    pub finder_models: Option<Vec<String>>,
    pub verify_model: Option<String>,
    pub budget: Option<f64>,
    pub frame_concurrency: Option<f64>,
    pub thinking: Option<String>,
    pub verify_thinking: Option<String>,
    pub mode: Option<String>,
    pub verify_candidates: Option<f64>,
    pub verify_batch: Option<f64>,
    pub model_concurrency: Option<OrderedMap<String, f64>>,
    /// Only `true` turns it on.
    pub system_prefix: Option<Value>,
    /// Only `true` turns it on.
    pub overlap: Option<Value>,
    pub deep_model: Option<String>,
    pub deep_thinking: Option<String>,
    pub plan_model: Option<String>,
    pub plan_thinking: Option<String>,
    pub ask_model: Option<String>,
    pub ask_thinking: Option<String>,
    pub plan_style: Option<String>,
    pub plan_cells: Option<f64>,
    pub deep_rounds: Option<f64>,
    pub reference_view: Option<String>,
    pub block_at: Option<String>,
    pub never_request_changes: Option<bool>,
    pub quiet_minutes: Option<f64>,
    pub max_comments: Option<f64>,
    pub max_pr_lines: Option<f64>,
    pub run_tests: Option<bool>,
    pub test_owners: Option<Vec<String>>,
    pub test_runs: Option<f64>,
    pub test_timeout_seconds: Option<f64>,
    pub test_env: Option<OrderedMap<String, String>>,
    pub test_image: Option<String>,
    pub prepare_envs: Option<bool>,
    pub mise: Option<Mise>,
    pub checkout_roots: Option<Vec<String>>,
    pub guides: Option<Vec<String>>,
    pub deadline_seconds: Option<f64>,
    pub frame_timeout_seconds: Option<f64>,
    pub dry_run: Option<bool>,
    pub ack: Option<bool>,
    pub ack_lines: Option<Vec<String>>,
    pub ack_art: Option<AckArtSetting>,
    pub signature: Option<bool>,
    pub learn: Option<bool>,
    pub skip_bots: Option<bool>,
    /// `autoreview.ban`: by reviewing account (login, `host/login` or `*`), the logins whose pull requests it never
    /// reviews ([`crate::ban::BanList`]). Read live by the reviewer, not through [`AutoreviewConfig`].
    pub ban: Option<Value>,
}

impl_json_struct!(AutoreviewSettings {
    optional enabled: "enabled",
    optional accounts: "accounts",
    optional poll_seconds: "pollSeconds",
    optional concurrency: "concurrency",
    optional model: "model",
    optional finder_models: "finderModels",
    optional verify_model: "verifyModel",
    optional budget: "budget",
    optional frame_concurrency: "frameConcurrency",
    optional thinking: "thinking",
    optional verify_thinking: "verifyThinking",
    optional mode: "mode",
    optional verify_candidates: "verifyCandidates",
    optional verify_batch: "verifyBatch",
    optional model_concurrency: "modelConcurrency",
    optional system_prefix: "systemPrefix",
    optional overlap: "overlap",
    optional deep_model: "deepModel",
    optional deep_thinking: "deepThinking",
    optional plan_model: "planModel",
    optional plan_thinking: "planThinking",
    optional ask_model: "askModel",
    optional ask_thinking: "askThinking",
    optional plan_style: "planStyle",
    optional plan_cells: "planCells",
    optional deep_rounds: "deepRounds",
    optional reference_view: "referenceView",
    optional block_at: "blockAt",
    optional never_request_changes: "neverRequestChanges",
    optional quiet_minutes: "quietMinutes",
    optional max_comments: "maxComments",
    optional max_pr_lines: "maxPrLines",
    optional run_tests: "runTests",
    optional test_owners: "testOwners",
    optional test_runs: "testRuns",
    optional test_timeout_seconds: "testTimeoutSeconds",
    optional test_env: "testEnv",
    optional test_image: "testImage",
    optional prepare_envs: "prepareEnvs",
    optional mise: "mise",
    optional checkout_roots: "checkoutRoots",
    optional guides: "guides",
    optional deadline_seconds: "deadlineSeconds",
    optional frame_timeout_seconds: "frameTimeoutSeconds",
    optional dry_run: "dryRun",
    optional ack: "ack",
    optional ack_lines: "ackLines",
    optional ack_art: "ackArt",
    optional signature: "signature",
    optional learn: "learn",
    optional skip_bots: "skipBots",
    optional ban: "ban",
});

/// What the model settings say besides `autoreview.*`: the fallbacks of `autoreview.model`.
#[derive(Default)]
pub struct ModelFallbacks<'a> {
    pub review_model: Option<String>,
    /// `rlm.frameModel`.
    pub frame_model: Option<String>,
    pub default_provider: Option<String>,
    pub default_model: Option<String>,
    /// Whether a `provider/model` can be used; given, the first recommended model it has leads the chain.
    pub has_model: Option<&'a dyn Fn(&str) -> bool>,
}

/// The resolved configuration (`AutoreviewConfig`), serialized as config.ts writes it.
#[derive(Debug, Clone, PartialEq)]
pub struct AutoreviewConfig {
    pub accounts: Option<Vec<String>>,
    pub poll_seconds: Num,
    pub concurrency: Num,
    pub model: Option<String>,
    pub finder_models: Vec<String>,
    pub verify_model: Option<String>,
    pub budget: Num,
    pub frame_concurrency: Num,
    pub thinking: String,
    pub verify_thinking: String,
    pub mode: String,
    pub deep_model: Option<String>,
    pub deep_thinking: String,
    pub deep_rounds: Num,
    pub reference_view: String,
    pub plan_model: Option<String>,
    pub plan_thinking: String,
    pub ask_model: Option<String>,
    pub ask_thinking: String,
    pub plan_style: String,
    pub plan_cells: Num,
    pub verify_candidates: Num,
    pub verify_batch: Num,
    pub system_prefix: bool,
    pub overlap: bool,
    pub model_concurrency: OrderedMap<String, Num>,
    pub block_at: String,
    pub never_request_changes: bool,
    pub quiet_minutes: Num,
    pub max_comments: Num,
    pub max_pr_lines: Num,
    pub run_tests: bool,
    pub test_owners: Vec<String>,
    pub test_runs: Num,
    pub test_timeout_seconds: Num,
    pub test_env: OrderedMap<String, String>,
    pub prepare_envs: bool,
    pub mise: Mise,
    pub checkout_roots: Vec<String>,
    pub guides: Vec<String>,
    pub test_image: Option<String>,
    pub deadline_seconds: Num,
    pub frame_timeout_seconds: Num,
    pub dry_run: bool,
    pub ack: bool,
    pub ack_lines: Vec<String>,
    pub ack_art: String,
    pub signature: bool,
    pub learn: bool,
    pub skip_bots: bool,
}

impl JsonEncode for AutoreviewConfig {
    fn to_json(&self) -> Value {
        let mut map = Map::new();
        if let Some(ref v) = self.accounts {
            map.insert("accounts".into(), v.to_json());
        }
        map.insert("pollSeconds".into(), self.poll_seconds.to_json());
        map.insert("concurrency".into(), self.concurrency.to_json());
        if let Some(ref v) = self.model {
            map.insert("model".into(), v.to_json());
        }
        if !self.finder_models.is_empty() {
            map.insert("finderModels".into(), self.finder_models.to_json());
        }
        if let Some(ref v) = self.verify_model {
            map.insert("verifyModel".into(), v.to_json());
        }
        map.insert("budget".into(), self.budget.to_json());
        map.insert("frameConcurrency".into(), self.frame_concurrency.to_json());
        map.insert("thinking".into(), self.thinking.to_json());
        map.insert("verifyThinking".into(), self.verify_thinking.to_json());
        map.insert("mode".into(), self.mode.to_json());
        if let Some(ref v) = self.deep_model {
            map.insert("deepModel".into(), v.to_json());
        }
        map.insert("deepThinking".into(), self.deep_thinking.to_json());
        map.insert("deepRounds".into(), self.deep_rounds.to_json());
        map.insert("referenceView".into(), self.reference_view.to_json());
        if let Some(ref v) = self.plan_model {
            map.insert("planModel".into(), v.to_json());
        }
        map.insert("planThinking".into(), self.plan_thinking.to_json());
        if let Some(ref v) = self.ask_model {
            map.insert("askModel".into(), v.to_json());
        }
        map.insert("askThinking".into(), self.ask_thinking.to_json());
        map.insert("planStyle".into(), self.plan_style.to_json());
        map.insert("planCells".into(), self.plan_cells.to_json());
        map.insert("verifyCandidates".into(), self.verify_candidates.to_json());
        map.insert("verifyBatch".into(), self.verify_batch.to_json());
        map.insert("systemPrefix".into(), self.system_prefix.to_json());
        map.insert("overlap".into(), self.overlap.to_json());
        map.insert("modelConcurrency".into(), self.model_concurrency.to_json());
        map.insert("blockAt".into(), self.block_at.to_json());
        if !is_false(&self.never_request_changes) {
            map.insert("neverRequestChanges".into(), self.never_request_changes.to_json());
        }
        if !is_zero_num(&self.quiet_minutes) {
            map.insert("quietMinutes".into(), self.quiet_minutes.to_json());
        }
        map.insert("maxComments".into(), self.max_comments.to_json());
        map.insert("maxPrLines".into(), self.max_pr_lines.to_json());
        map.insert("runTests".into(), self.run_tests.to_json());
        map.insert("testOwners".into(), self.test_owners.to_json());
        map.insert("testRuns".into(), self.test_runs.to_json());
        map.insert("testTimeoutSeconds".into(), self.test_timeout_seconds.to_json());
        map.insert("testEnv".into(), self.test_env.to_json());
        map.insert("prepareEnvs".into(), self.prepare_envs.to_json());
        map.insert("mise".into(), self.mise.to_json());
        map.insert("checkoutRoots".into(), self.checkout_roots.to_json());
        map.insert("guides".into(), self.guides.to_json());
        if let Some(ref v) = self.test_image {
            map.insert("testImage".into(), v.to_json());
        }
        map.insert("deadlineSeconds".into(), self.deadline_seconds.to_json());
        map.insert("frameTimeoutSeconds".into(), self.frame_timeout_seconds.to_json());
        map.insert("dryRun".into(), self.dry_run.to_json());
        map.insert("ack".into(), self.ack.to_json());
        map.insert("ackLines".into(), self.ack_lines.to_json());
        map.insert("ackArt".into(), self.ack_art.to_json());
        map.insert("signature".into(), self.signature.to_json());
        map.insert("learn".into(), self.learn.to_json());
        map.insert("skipBots".into(), self.skip_bots.to_json());
        Value::Object(map)
    }
}

/// The finder model: `autoreview.model`, then the first recommended model that is available, then `review.model`,
/// then `rlm.frameModel`, then the default model; none when nothing names one.
pub fn resolve_model(settings: &AutoreviewSettings, fallbacks: &ModelFallbacks) -> Option<String> {
    if let Some(model) = &settings.model {
        return Some(model.clone());
    }
    if let Some(has) = fallbacks.has_model
        && let Some(found) = RECOMMENDED_MODELS.iter().find(|model| has(model))
    {
        return Some((*found).to_string());
    }
    fallbacks
        .review_model
        .clone()
        .or_else(|| fallbacks.frame_model.clone())
        .or_else(|| match (&fallbacks.default_provider, &fallbacks.default_model) {
            (Some(provider), Some(model)) if !provider.is_empty() && !model.is_empty() => {
                Some(format!("{provider}/{model}"))
            }
            _ => None,
        })
}

/// `autoreview.ackArt`: unset or `logo` is Ultron's half-size logo (`logo`, owned by the TUI), `none` or `false` is
/// no art, other text is itself.
pub fn resolve_ack_art(setting: Option<&AckArtSetting>, logo: &str) -> String {
    match setting {
        Some(AckArtSetting::Off(false)) => String::new(),
        None | Some(AckArtSetting::Off(true)) => logo.to_string(),
        Some(AckArtSetting::Text(text)) => match jsrt::string::trim(text).to_lowercase().as_str() {
            "" | "logo" => logo.to_string(),
            "none" => String::new(),
            _ => text.clone(),
        },
    }
}

pub fn resolve_config(settings: &AutoreviewSettings, fallbacks: &ModelFallbacks, logo: &str) -> AutoreviewConfig {
    let model = resolve_model(settings, fallbacks);
    let or_model = |own: &Option<String>| own.clone().or_else(|| model.clone());
    let verify_model = or_model(&settings.verify_model);
    let deep_model = or_model(&settings.deep_model);
    let plan_model = or_model(&settings.plan_model);
    let ask_model = or_model(&settings.ask_model);
    let thinking = |own: &Option<String>, stage: Stage, model: &Option<String>| {
        own.clone()
            .unwrap_or_else(|| thinking_default(stage, model.as_deref()).to_string())
    };
    let mut model_concurrency: OrderedMap<String, Num> = settings
        .model_concurrency
        .iter()
        .flatten()
        .map(|(name, limit)| (name.clone(), Num(at_least_one(*limit, MAX_MODEL_CONCURRENCY))))
        .collect();
    if !model_concurrency.contains_key(&String::from(RECOMMENDED_MODEL)) {
        model_concurrency.insert(RECOMMENDED_MODEL.to_string(), Num(RECOMMENDED_MODEL_CONCURRENCY));
    }
    let text = |own: &Option<String>, default: &str| own.clone().unwrap_or_else(|| default.to_string());
    let strings = |own: &Option<Vec<String>>| own.clone().unwrap_or_default();
    AutoreviewConfig {
        accounts: settings.accounts.clone(),
        finder_models: strings(&settings.finder_models),
        poll_seconds: Num(MIN_POLL_SECONDS.max(settings.poll_seconds.unwrap_or(DEFAULT_POLL_SECONDS))),
        concurrency: Num(at_least_one(
            settings.concurrency.unwrap_or(DEFAULT_CONCURRENCY),
            MAX_CONCURRENCY,
        )),
        model: model.clone(),
        verify_model: verify_model.clone(),
        budget: Num(settings
            .budget
            .map_or(DEFAULT_BUDGET_TOKENS, |budget| MIN_BUDGET_TOKENS.max(budget))),
        frame_concurrency: Num(at_least_one(
            settings.frame_concurrency.unwrap_or(DEFAULT_FRAME_CONCURRENCY),
            MAX_FRAME_CONCURRENCY,
        )),
        thinking: thinking(&settings.thinking, Stage::Finders, &model),
        verify_thinking: thinking(&settings.verify_thinking, Stage::Verifier, &verify_model),
        mode: text(&settings.mode, DEFAULT_MODE),
        deep_thinking: thinking(&settings.deep_thinking, Stage::Investigators, &deep_model),
        deep_model,
        deep_rounds: Num(at_least_one(
            settings.deep_rounds.unwrap_or(DEFAULT_DEEP_ROUNDS),
            MAX_DEEP_ROUNDS,
        )),
        reference_view: text(&settings.reference_view, DEFAULT_REFERENCE_VIEW),
        plan_thinking: thinking(&settings.plan_thinking, Stage::Planner, &plan_model),
        plan_model,
        ask_thinking: thinking(&settings.ask_thinking, Stage::Asks, &ask_model),
        ask_model,
        plan_style: text(&settings.plan_style, DEFAULT_PLAN_STYLE),
        plan_cells: Num(at_least_one(
            settings.plan_cells.unwrap_or(DEFAULT_PLAN_CELLS),
            MAX_PLAN_CELLS,
        )),
        verify_candidates: Num(at_least_one(
            settings.verify_candidates.unwrap_or(DEFAULT_VERIFY_CANDIDATES),
            MAX_VERIFY_CANDIDATES,
        )),
        verify_batch: Num(at_least_one(
            settings.verify_batch.unwrap_or(DEFAULT_VERIFY_BATCH),
            MAX_VERIFY_BATCH,
        )),
        system_prefix: settings.system_prefix == Some(Value::Bool(true)),
        overlap: settings.overlap == Some(Value::Bool(true)),
        model_concurrency,
        block_at: text(&settings.block_at, DEFAULT_BLOCK_AT),
        never_request_changes: settings.never_request_changes.unwrap_or(false),
        quiet_minutes: Num(settings.quiet_minutes.unwrap_or(0.0).clamp(0.0, 1440.0).floor()),
        max_comments: Num(MAX_MAX_COMMENTS.min(settings.max_comments.unwrap_or(DEFAULT_MAX_COMMENTS))),
        max_pr_lines: Num(settings
            .max_pr_lines
            .unwrap_or(DEFAULT_MAX_PR_LINES)
            .clamp(0.0, MAX_MAX_PR_LINES)
            .floor()),
        run_tests: settings.run_tests.unwrap_or(true),
        test_owners: strings(&settings.test_owners)
            .iter()
            .map(|owner| owner.to_lowercase())
            .collect(),
        test_runs: Num(MAX_TEST_RUNS.min(settings.test_runs.unwrap_or(DEFAULT_TEST_RUNS))),
        test_timeout_seconds: Num(5f64.max(settings.test_timeout_seconds.unwrap_or(DEFAULT_TEST_TIMEOUT_SECONDS))),
        test_env: settings.test_env.clone().unwrap_or_default(),
        prepare_envs: settings.prepare_envs.unwrap_or(true),
        mise: settings.mise.clone().unwrap_or(Mise::Enabled(true)),
        checkout_roots: strings(&settings.checkout_roots),
        guides: strings(&settings.guides),
        test_image: settings.test_image.clone(),
        deadline_seconds: Num(match settings.deadline_seconds {
            None => DEFAULT_DEADLINE_SECONDS,
            Some(0.0) => 0.0,
            Some(seconds) => MIN_DEADLINE_SECONDS.max(seconds),
        }),
        frame_timeout_seconds: Num(settings
            .frame_timeout_seconds
            .map_or(DEFAULT_FRAME_TIMEOUT_SECONDS, |seconds| {
                MIN_FRAME_TIMEOUT_SECONDS.max(seconds)
            })),
        dry_run: settings.dry_run.unwrap_or(false),
        ack: settings.ack.unwrap_or(true),
        ack_lines: settings
            .ack_lines
            .clone()
            .unwrap_or_else(|| DEFAULT_ACK_LINES.iter().map(std::string::ToString::to_string).collect()),
        ack_art: resolve_ack_art(settings.ack_art.as_ref(), logo),
        signature: settings.signature.unwrap_or(true),
        learn: settings.learn.unwrap_or(true),
        skip_bots: settings.skip_bots.unwrap_or(true),
    }
}

/// The engine spec fields every review takes from the configuration (`engineSettings`).
#[derive(Debug, Clone, PartialEq)]
pub struct EngineSettings {
    pub model: Option<String>,
    pub finder_models: Vec<String>,
    pub verify_model: Option<String>,
    /// Absent when there is no cap.
    pub budget: Option<Num>,
    pub concurrency: Num,
    pub thinking: String,
    pub verify_thinking: String,
    pub mode: String,
    pub deep_model: Option<String>,
    pub deep_thinking: String,
    pub deep_rounds: Num,
    pub reference_view: String,
    pub plan_model: Option<String>,
    pub plan_thinking: String,
    pub ask_model: Option<String>,
    pub ask_thinking: String,
    pub plan_style: String,
    pub plan_cells: Num,
    pub verify_candidates: Num,
    pub verify_batch: Num,
    pub model_concurrency: OrderedMap<String, Num>,
    pub system_prefix: bool,
    pub overlap: bool,
    pub test_runs: Num,
    pub test_timeout_seconds: Num,
    pub test_image: Option<String>,
    pub deadline_seconds: Num,
    pub frame_timeout_seconds: Num,
}

impl JsonEncode for EngineSettings {
    fn to_json(&self) -> Value {
        let mut map = Map::new();
        if let Some(ref v) = self.model {
            map.insert("model".into(), v.to_json());
        }
        if !self.finder_models.is_empty() {
            map.insert("finderModels".into(), self.finder_models.to_json());
        }
        if let Some(ref v) = self.verify_model {
            map.insert("verifyModel".into(), v.to_json());
        }
        if let Some(ref v) = self.budget {
            map.insert("budget".into(), v.to_json());
        }
        map.insert("concurrency".into(), self.concurrency.to_json());
        map.insert("thinking".into(), self.thinking.to_json());
        map.insert("verifyThinking".into(), self.verify_thinking.to_json());
        map.insert("mode".into(), self.mode.to_json());
        if let Some(ref v) = self.deep_model {
            map.insert("deepModel".into(), v.to_json());
        }
        map.insert("deepThinking".into(), self.deep_thinking.to_json());
        map.insert("deepRounds".into(), self.deep_rounds.to_json());
        map.insert("referenceView".into(), self.reference_view.to_json());
        if let Some(ref v) = self.plan_model {
            map.insert("planModel".into(), v.to_json());
        }
        map.insert("planThinking".into(), self.plan_thinking.to_json());
        if let Some(ref v) = self.ask_model {
            map.insert("askModel".into(), v.to_json());
        }
        map.insert("askThinking".into(), self.ask_thinking.to_json());
        map.insert("planStyle".into(), self.plan_style.to_json());
        map.insert("planCells".into(), self.plan_cells.to_json());
        map.insert("verifyCandidates".into(), self.verify_candidates.to_json());
        map.insert("verifyBatch".into(), self.verify_batch.to_json());
        map.insert("modelConcurrency".into(), self.model_concurrency.to_json());
        map.insert("systemPrefix".into(), self.system_prefix.to_json());
        map.insert("overlap".into(), self.overlap.to_json());
        map.insert("testRuns".into(), self.test_runs.to_json());
        map.insert("testTimeoutSeconds".into(), self.test_timeout_seconds.to_json());
        if let Some(ref v) = self.test_image {
            map.insert("testImage".into(), v.to_json());
        }
        map.insert("deadlineSeconds".into(), self.deadline_seconds.to_json());
        map.insert("frameTimeoutSeconds".into(), self.frame_timeout_seconds.to_json());
        Value::Object(map)
    }
}

pub fn engine_settings(config: &AutoreviewConfig) -> EngineSettings {
    EngineSettings {
        model: config.model.clone(),
        finder_models: config.finder_models.clone(),
        verify_model: config.verify_model.clone(),
        budget: (config.budget.0 > 0.0).then_some(config.budget),
        concurrency: config.frame_concurrency,
        thinking: config.thinking.clone(),
        verify_thinking: config.verify_thinking.clone(),
        mode: config.mode.clone(),
        deep_model: config.deep_model.clone(),
        deep_thinking: config.deep_thinking.clone(),
        deep_rounds: config.deep_rounds,
        reference_view: config.reference_view.clone(),
        plan_model: config.plan_model.clone(),
        plan_thinking: config.plan_thinking.clone(),
        ask_model: config.ask_model.clone(),
        ask_thinking: config.ask_thinking.clone(),
        plan_style: config.plan_style.clone(),
        plan_cells: config.plan_cells,
        verify_candidates: config.verify_candidates,
        verify_batch: config.verify_batch,
        model_concurrency: config.model_concurrency.clone(),
        system_prefix: config.system_prefix,
        overlap: config.overlap,
        test_runs: config.test_runs,
        test_timeout_seconds: config.test_timeout_seconds,
        test_image: config.test_image.clone(),
        deadline_seconds: config.deadline_seconds,
        frame_timeout_seconds: config.frame_timeout_seconds,
    }
}

/// Whether a repository's tests may be run: the setting is on, and the reviewing account can push to the repository
/// or its owner is listed in `autoreview.testOwners`. Running a stranger's code is never the default.
pub fn tests_eligible(config: &AutoreviewConfig, owner: &str, can_push: bool) -> bool {
    config.run_tests && (can_push || config.test_owners.contains(&owner.to_lowercase()))
}

/// Where the reviewer keeps its files.
#[derive(Debug, Clone, PartialEq)]
pub struct AutoreviewPaths {
    /// `<agentDir>/autoreview`: state.json, logs/, dry-run/, sessions/.
    pub dir: String,
    pub state: String,
    pub logs: String,
    pub dry_run: String,
    /// Cached clones and per-review worktrees.
    pub cache: String,
    /// `<agentDir>/knowledge/graph.db`: the knowledge graph every repository's reviews index into and read. Not
    /// serialized: the TypeScript reviewer has no knowledge graph, and these paths are compared with its own.
    pub knowledge: String,
}

impl JsonEncode for AutoreviewPaths {
    fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("dir".into(), self.dir.to_json());
        map.insert("state".into(), self.state.to_json());
        map.insert("logs".into(), self.logs.to_json());
        map.insert("dryRun".into(), self.dry_run.to_json());
        map.insert("cache".into(), self.cache.to_json());
        Value::Object(map)
    }
}

pub fn autoreview_paths(agent_dir: &str, env: &HashMap<String, String>, home: &str) -> AutoreviewPaths {
    let dir = jsrt::path::join(&[agent_dir, "autoreview"]);
    let set = |name: &str| {
        env.get(name)
            .map(|value| jsrt::string::trim(value))
            .filter(|value| !value.is_empty())
    };
    let cache = match set(CACHE_DIR_ENV) {
        Some(cache) => cache.to_string(),
        None => {
            let base = set("XDG_CACHE_HOME").map_or_else(|| jsrt::path::join(&[home, ".cache"]), str::to_string);
            jsrt::path::join(&[&base, "ultron-autoreview"])
        }
    };
    AutoreviewPaths {
        state: jsrt::path::join(&[&dir, "state.json"]),
        logs: jsrt::path::join(&[&dir, "logs"]),
        dry_run: jsrt::path::join(&[&dir, "dry-run"]),
        knowledge: knowledge::default_path(std::path::Path::new(agent_dir))
            .display()
            .to_string(),
        dir,
        cache,
    }
}

fn saved_strings(c: &Map, key: &str) -> Option<Value> {
    let items: Vec<Value> = c
        .get(key)?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .filter(|s| !jsrt::string::trim(s).is_empty())
        .map(|s| Value::String(jsrt::string::trim(s).to_string()))
        .collect();
    (!items.is_empty()).then_some(Value::Array(items))
}

fn saved_count(c: &Map, key: &str) -> Option<Value> {
    let n = c.get(key)?.as_f64()?;
    (n.is_finite() && n > 0.0).then(|| jsrt::json::number(n.floor()))
}

fn saved_flag(c: &Map, key: &str) -> Option<Value> {
    c.get(key).filter(|v| v.is_boolean()).cloned()
}

fn saved_one_of(c: &Map, key: &str, options: &[&str]) -> Option<Value> {
    c.get(key)?
        .as_str()
        .filter(|s| options.contains(s))
        .map(|s| Value::String(s.to_string()))
}

fn saved_model(c: &Map, key: &str) -> Option<Value> {
    config::settings::model_ref(c.get(key)).map(Value::String)
}

fn saved_zero(c: &Map, key: &str) -> Option<Value> {
    (c.get(key).and_then(Value::as_f64) == Some(0.0)).then(|| 0i64.to_json())
}

fn put_opt(out: &mut Map, key: &str, value: Option<Value>) {
    if let Some(v) = value {
        out.insert(key.into(), v);
    }
}

fn saved_model_concurrency(c: &Map) -> Option<Value> {
    let Value::Object(limits) = c.get("modelConcurrency")? else {
        return None;
    };
    let mut parsed = Map::new();
    for (name, limit) in limits {
        if let Some(n) = limit
            .as_f64()
            .filter(|n| n.is_finite() && *n > 0.0 && name.contains('/'))
        {
            parsed.insert(name.clone(), jsrt::json::number(n.floor()));
        }
    }
    (!parsed.is_empty()).then_some(Value::Object(parsed))
}

fn saved_test_env(c: &Map) -> Option<Value> {
    let Value::Object(env) = c.get("testEnv")? else {
        return None;
    };
    let mut parsed = Map::new();
    for (repo, dir) in env {
        if let Some(dir) = dir.as_str().map(jsrt::string::trim).filter(|d| !d.is_empty()) {
            parsed.insert(repo.to_lowercase(), Value::String(dir.to_string()));
        }
    }
    (!parsed.is_empty()).then_some(Value::Object(parsed))
}

fn saved_ban(c: &Map) -> Option<Value> {
    let Value::Object(ban) = c.get("ban")? else {
        return None;
    };
    let mut parsed = Map::new();
    for (key, logins) in ban {
        let key = jsrt::string::trim(key);
        let Some(logins) = logins.as_array().filter(|_| !key.is_empty()) else {
            continue;
        };
        let logins: Vec<Value> = logins
            .iter()
            .filter_map(Value::as_str)
            .map(jsrt::string::trim)
            .filter(|login| !login.is_empty())
            .map(|login| Value::String(login.to_string()))
            .collect();
        if logins.is_empty() {
            continue;
        }
        match parsed.get_mut(key) {
            Some(Value::Array(known)) => known.extend(logins),
            _ => {
                parsed.insert(key.to_string(), Value::Array(logins));
            }
        }
    }
    (!parsed.is_empty()).then_some(Value::Object(parsed))
}

fn saved_engine_fields(c: &Map, out: &mut Map) {
    let modes = ["fast", "deep", "both", "compiled", "hybrid", "auto", "minimal"];
    for key in ["enabled", "systemPrefix", "overlap"] {
        put_opt(out, key, saved_flag(c, key));
    }
    put_opt(out, "accounts", saved_strings(c, "accounts"));
    for key in [
        "pollSeconds",
        "concurrency",
        "budget",
        "frameConcurrency",
        "frameTimeoutSeconds",
        "verifyCandidates",
        "verifyBatch",
        "planCells",
        "deepRounds",
    ] {
        put_opt(out, key, saved_count(c, key));
    }
    for key in ["model", "verifyModel", "deepModel", "planModel", "askModel"] {
        put_opt(out, key, saved_model(c, key));
    }
    let finder_models: Vec<Value> = c.get("finderModels").and_then(Value::as_array).map_or_else(Default::default, |items| {
        items
            .iter()
            .filter_map(|item| config::settings::model_ref(Some(item)))
            .map(Value::String)
            .collect()
    });
    put_opt(
        out,
        "finderModels",
        (!finder_models.is_empty()).then_some(Value::Array(finder_models)),
    );
    for key in [
        "thinking",
        "verifyThinking",
        "deepThinking",
        "planThinking",
        "askThinking",
    ] {
        put_opt(out, key, saved_one_of(c, key, &model_scope::THINKING_LEVELS));
    }
    put_opt(out, "deadlineSeconds", saved_zero(c, "deadlineSeconds"));
    put_opt(out, "deadlineSeconds", saved_count(c, "deadlineSeconds"));
    put_opt(out, "mode", saved_one_of(c, "mode", &modes));
    put_opt(out, "modelConcurrency", saved_model_concurrency(c));
    put_opt(out, "planStyle", saved_one_of(c, "planStyle", &["cell", "frame"]));
    put_opt(
        out,
        "referenceView",
        saved_one_of(c, "referenceView", &["investigators", "all", "none"]),
    );
}

fn saved_policy_fields(c: &Map, out: &mut Map) {
    put_opt(
        out,
        "blockAt",
        saved_one_of(c, "blockAt", &["critical", "high", "medium", "low", "nit"]),
    );
    put_opt(out, "maxComments", saved_zero(c, "maxComments"));
    put_opt(out, "maxComments", saved_count(c, "maxComments"));
    put_opt(out, "maxPrLines", saved_zero(c, "maxPrLines"));
    put_opt(out, "maxPrLines", saved_count(c, "maxPrLines"));
    for key in [
        "neverRequestChanges",
        "runTests",
        "prepareEnvs",
        "dryRun",
        "ack",
        "signature",
        "learn",
        "skipBots",
    ] {
        put_opt(out, key, saved_flag(c, key));
    }
    for key in ["quietMinutes", "testRuns", "testTimeoutSeconds"] {
        put_opt(out, key, saved_count(c, key));
    }
    for key in ["testOwners", "checkoutRoots", "guides", "ackLines"] {
        put_opt(out, key, saved_strings(c, key));
    }
    put_opt(out, "testEnv", saved_test_env(c));
    put_opt(
        out,
        "testImage",
        c.get("testImage")
            .and_then(Value::as_str)
            .map(jsrt::string::trim)
            .filter(|s| !s.is_empty())
            .map(|s| Value::String(s.to_string())),
    );
    let mise = match c.get("mise") {
        Some(Value::Bool(b)) => Some(Value::Bool(*b)),
        Some(Value::String(s)) if !jsrt::string::trim(s).is_empty() => {
            Some(Value::String(jsrt::string::trim(s).to_string()))
        }
        _ => None,
    };
    put_opt(out, "mise", mise);
    let ack_art = match c.get("ackArt") {
        Some(Value::Bool(false)) => Some(Value::Bool(false)),
        Some(Value::String(s)) if !jsrt::string::trim(s).is_empty() => Some(Value::String(s.clone())),
        _ => None,
    };
    put_opt(out, "ackArt", ack_art);
    put_opt(out, "ban", saved_ban(c));
}

/// The saved `autoreview` settings of the global settings (`getAutoreviewSettings`), dropping invalid values.
pub fn saved(global: &Map) -> Map {
    let mut out = Map::new();
    let Some(Value::Object(c)) = global.get(KEY) else {
        return out;
    };
    saved_engine_fields(c, &mut out);
    saved_policy_fields(c, &mut out);
    out
}

/// `Math.min(max, Math.max(1, value))`.
fn at_least_one(value: f64, max: f64) -> f64 {
    max.min(1f64.max(value))
}
