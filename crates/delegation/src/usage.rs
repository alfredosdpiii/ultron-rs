//! The usage ledger of `ultron/usage.ts` (`NativeUsageLedger`): reservations and settled calls per usage root (a
//! root turn and every task it admitted), admission against the admitted-task cap and the root wall deadline (a
//! child's deadline is capped by what remains of its root's), the per-tree turn, token and cost limits, unknown usage
//! kept unknown, crash reconciliation of open reservations, and folding of idle old roots into a bounded history.
//!
//! The document is the TS one (`ultron.usage/root`), with its key order, so either implementation reads the other's.
//! Every change is one serialized step that writes the whole document; a failed write poisons the ledger.

use crate::json_ext::JsonExt;
use jsrt::{json, sync};
use kernel::store::{DocumentStore, MemoryDocumentStore};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use ultron_json::{JsonMap as Map, JsonValue as Value};

mod history;
mod validation;

use history::{call_from, fold_root, last_activity, normalize_measurement};
use validation::{finite_integer, invalid, validate_document};

pub const MAX_ADMITTED_TASKS_ENV: &str = "ULTRON_MAX_ADMITTED_TASKS";
pub const MAX_COST_USD_ENV: &str = "ULTRON_MAX_COST_USD";
pub const MAX_TOTAL_TOKENS_ENV: &str = "ULTRON_MAX_TOTAL_TOKENS";
pub const MAX_TOTAL_TURNS_ENV: &str = "ULTRON_MAX_TOTAL_TURNS";
pub const MAX_WALL_MS_ENV: &str = "ULTRON_MAX_WALL_MS";
/// Per-kind call ceilings: `ULTRON_MAX_TASK_CALLS`, `ULTRON_MAX_MODEL_CALLS` (a positive integer, or off).
pub const MAX_TASK_CALLS_ENV: &str = "ULTRON_MAX_TASK_CALLS";
pub const MAX_MODEL_CALLS_ENV: &str = "ULTRON_MAX_MODEL_CALLS";

/// Kinds a stored ledger may hold (`jev` calls of older sessions still count as calls).
const STORED_KINDS: [&str; 3] = ["task", "model", "jev"];
/// Kinds a reservation may have, with the variable of each one's call ceiling.
const RESERVABLE_KINDS: [(&str, &str); 2] =
    [("task", MAX_TASK_CALLS_ENV), ("model", MAX_MODEL_CALLS_ENV)];
const STATUSES: [&str; 4] = ["succeeded", "failed", "cancelled", "unknown"];
pub const DEFAULT_ROOT_ID: &str = "ultron-root";
pub const DEFAULT_DETAILED_ROOTS: usize = 50;
/// Tokens a root turn's tree may use when no token cap is set.
pub const DEFAULT_MAX_TOTAL_TOKENS: u64 = 10_000_000;
/// Usage roots of session goals: no wall deadline, no admitted-task cap, exempt from the default token cap.
pub const GOAL_USAGE_ROOT_PREFIX: &str = "goal:";
/// Worker defaults: 24 unfinished tasks and a 30-minute wall budget per root.
pub const DEFAULT_MAX_ADMITTED_TASKS: u64 = 24;
pub const DEFAULT_MAX_WALL_MS: u64 = 30 * 60 * 1000;
const DURABILITY: &str = "Usage ledger durability is uncertain; reopen the owner";

/// `NativeUsageLimits` (`None`: no limit).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageLimits {
    pub max_admitted_tasks: Option<u64>,
    pub max_wall_ms: Option<u64>,
    pub max_cost_usd: Option<f64>,
    pub max_total_tokens: Option<u64>,
    pub max_total_turns: Option<u64>,
    pub default_max_total_tokens: Option<u64>,
    /// Per-kind call ceilings of a root (kind -> calls admitted, open or settled); a kind not listed has none.
    pub max_calls: BTreeMap<String, u64>,
}

fn is_unlimited_text(raw: &str) -> bool {
    ["none", "off", "unlimited"].contains(&raw.to_lowercase().as_str())
}

fn parse_env_integer(
    var: &dyn Fn(&str) -> Option<String>,
    name: &str,
    fallback: Option<u64>,
    minimum: u64,
) -> Option<u64> {
    let text = var(name).map_or_else(Default::default, |t| t.trim().to_string());
    if text.is_empty() {
        return fallback;
    }
    if is_unlimited_text(&text) {
        return None;
    }
    match text.parse::<f64>() {
        Ok(n) if jsrt::number::is_safe_integer(n) && n >= minimum as f64 => Some(n as u64),
        _ => fallback,
    }
}

fn parse_positive_setting(settings: &Value, key: &str) -> Option<u64> {
    settings
        .get(key)
        .and_then(Value::as_f64)
        .filter(|n| n.fract() == 0.0 && *n >= 1.0)
        .map(|n| n as u64)
}

/// `nativeUsageLimitsFromEnv(env, settings)`: `settings` is `rootBudget` ({maxTotalTokens?, maxTotalTurns?}). Rust
/// adds `maxTotalTokens: "off"` (any case, or none/unlimited): no token cap, as `ULTRON_MAX_TOTAL_TOKENS=off`; a set
/// variable still wins. Unset is TypeScript's default cap; the app passes `"off"` for it ([`root_budget_settings`]).
/// Rust adds per-kind call ceilings: `maxCalls: {task?, model?}` (positive integers), each overridden by its variable
/// ([`MAX_TASK_CALLS_ENV`], [`MAX_MODEL_CALLS_ENV`]; `off` removes it).
pub fn limits_from_env(var: &dyn Fn(&str) -> Option<String>, settings: &Value) -> UsageLimits {
    let mut limits = UsageLimits {
        max_admitted_tasks: parse_env_integer(
            var,
            MAX_ADMITTED_TASKS_ENV,
            Some(DEFAULT_MAX_ADMITTED_TASKS),
            0,
        ),
        max_wall_ms: parse_env_integer(var, MAX_WALL_MS_ENV, Some(DEFAULT_MAX_WALL_MS), 1),
        ..UsageLimits::default()
    };
    let cost = var(MAX_COST_USD_ENV)
        .map(|t| t.trim().trim_start_matches('$').to_string())
        .filter(|t| !t.is_empty())
        .and_then(|t| t.parse::<f64>().ok());
    if let Some(cost) = cost.filter(|c| c.is_finite() && *c >= 0.0) {
        limits.max_cost_usd = Some(cost);
    }
    let tokens_off = settings
        .get("maxTotalTokens")
        .and_then(Value::as_str)
        .is_some_and(is_unlimited_text);
    let tokens = parse_env_integer(
        var,
        MAX_TOTAL_TOKENS_ENV,
        (!tokens_off).then(|| parse_positive_setting(settings, "maxTotalTokens").unwrap_or(0)),
        1,
    );
    let turns = parse_env_integer(
        var,
        MAX_TOTAL_TURNS_ENV,
        Some(parse_positive_setting(settings, "maxTotalTurns").unwrap_or(0)),
        1,
    );
    match tokens {
        Some(0) => limits.default_max_total_tokens = Some(DEFAULT_MAX_TOTAL_TOKENS),
        Some(n) => limits.max_total_tokens = Some(n),
        None => {}
    }
    if let Some(n) = turns.filter(|n| *n > 0) {
        limits.max_total_turns = Some(n);
    }
    for (kind, name) in RESERVABLE_KINDS {
        let set = settings
            .at("maxCalls")
            .at(kind)
            .as_f64()
            .filter(|n| jsrt::number::is_safe_integer(*n) && *n >= 1.0)
            .map(|n| n as u64);
        if let Some(ceiling) = parse_env_integer(var, name, set, 1) {
            limits.max_calls.insert(kind.into(), ceiling);
        }
    }
    limits
}

/// The `rootBudget` settings the app reads: Ultron's token cap is off unless `maxTotalTokens` sets one (TypeScript's
/// default is [`DEFAULT_MAX_TOTAL_TOKENS`]), so a value that is not a positive integer becomes `"off"`.
pub fn root_budget_settings(root_budget: &Value) -> Value {
    let mut budget = root_budget.as_object().cloned().unwrap_or_default();
    let capped = budget
        .get("maxTotalTokens")
        .and_then(Value::as_f64)
        .is_some_and(|n| n.fract() == 0.0 && n >= 1.0);
    if !capped {
        budget.insert("maxTotalTokens".into(), "off".into());
    }
    Value::Object(budget)
}

/// `budgetLine(remaining, explicitTokenCap)`: the budget note on a cell result, if any.
pub fn budget_line(remaining: &Remaining, explicit_token_cap: bool) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(turns) = remaining.turns_left {
        parts.push(format!("{turns} model turns"));
    }
    if let (Some(tokens), Some(cap)) = (remaining.tokens_left, remaining.token_cap)
        && (explicit_token_cap || tokens as f64 <= cap as f64 / 2.0)
    {
        parts.push(format!("{} tokens", grouped(tokens)));
    }
    (!parts.is_empty()).then(|| format!("[budget left for this request: {}]", parts.join(", ")))
}

/// `toLocaleString("en-US")` of a nonnegative integer.
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// What a root has left under its turn and token caps (`None`: no cap).
#[derive(Clone, Debug, PartialEq)]
pub struct Remaining {
    pub turns_left: Option<u64>,
    pub tokens_left: Option<u64>,
    pub token_cap: Option<u64>,
}

/// Which limit a spent root reached, with its error text.
#[derive(Clone, Debug, PartialEq)]
pub struct Exhaustion {
    pub reason: String,
    /// "turns" | "tokens" | "cost".
    pub kind: &'static str,
}

/// `NativeUsageReservationRequest`.
#[derive(Clone, Debug, Default)]
pub struct ReserveRequest {
    /// "task" | "model".
    pub kind: String,
    pub root_id: Option<String>,
    pub task_id: Option<String>,
    pub parent_task_id: Option<String>,
    pub request_key: Option<String>,
    pub budget_id: Option<String>,
    /// A positive safe integer when given.
    pub timeout_ms: Option<f64>,
    pub deadline_at: Option<f64>,
    /// Whether admitted work calls a model (the cost cap applies); tasks default to true.
    pub model_backed: Option<bool>,
    /// What the unit is expected to cost (`budget.estimate`): with a cost cap, the unit is refused when the root's
    /// spend plus this would cross it (the stop-line). None: only the spent cap applies.
    pub estimated_cost_usd: Option<f64>,
}

impl ReserveRequest {
    pub fn task(request_key: impl Into<String>) -> Self {
        ReserveRequest {
            kind: "task".into(),
            request_key: Some(request_key.into()),
            ..ReserveRequest::default()
        }
    }
    pub fn model(request_key: impl Into<String>) -> Self {
        ReserveRequest {
            kind: "model".into(),
            request_key: Some(request_key.into()),
            ..ReserveRequest::default()
        }
    }
}

/// A reservation as stored (`NativeUsageReservation`).
#[derive(Clone, Debug, PartialEq)]
pub struct Reservation(pub Value);

impl Reservation {
    pub fn id(&self) -> &str {
        self.0.at("id").as_str().unwrap_or_default()
    }
    pub fn root_id(&self) -> &str {
        self.0.at("rootId").as_str().unwrap_or_default()
    }
    pub fn admitted_at(&self) -> f64 {
        self.0.at("admittedAt").as_f64().unwrap_or(0.0)
    }
    pub fn deadline_at(&self) -> Option<f64> {
        self.0.at("deadlineAt").as_f64()
    }
}

/// Provider-reported usage of a call (`NativeUsageMeasurement`); `None` fields stay unknown.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Measurement {
    pub input_tokens: Option<f64>,
    pub output_tokens: Option<f64>,
    pub total_tokens: Option<f64>,
    pub cost: Option<f64>,
    pub wall_ms: Option<f64>,
}

fn known(n: Option<f64>) -> Value {
    n.map_or(Value::Null, json::number)
}

/// Told when a reservation is refused because a limit was reached.
pub type Refused = Arc<dyn Fn(&str) + Send + Sync>;

/// The clock (`Date.now()`), injected so fixtures can fix it.
pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;
/// Mints ids for reservations and calls (`crypto.randomUUID()`).
pub type IdSource = Box<dyn FnMut() -> String + Send>;

pub struct UsageOptions {
    pub limits: UsageLimits,
    pub root_id: Option<String>,
    pub now: Clock,
    pub detailed_roots: usize,
    /// Told when a reservation is refused because a limit was reached.
    pub on_refused: Option<Refused>,
    pub ids: IdSource,
    /// Persist each root's turn count even while no limit is enforced. TypeScript persists only while one is, which
    /// with its default token cap is always; Ultron has no default cap and keeps the count for `/usage` anyway.
    pub keep_turns: bool,
}

impl Default for UsageOptions {
    fn default() -> Self {
        UsageOptions {
            limits: UsageLimits::default(),
            root_id: None,
            now: Arc::new(|| jsrt::date::now_ms() as f64),
            detailed_roots: DEFAULT_DETAILED_ROOTS,
            on_refused: None,
            ids: Box::new(jsrt::random::uuid_v4),
            keep_turns: false,
        }
    }
}

struct State {
    store: Box<dyn DocumentStore>,
    document: Value,
    loaded: Option<Result<(), String>>,
    broken: bool,
    ids: IdSource,
}

/// `NativeUsageLedger`; clones share it.
#[derive(Clone)]
pub struct UsageLedger {
    state: Arc<Mutex<State>>,
    limits: UsageLimits,
    root_id: String,
    now: Clock,
    detailed_roots: usize,
    on_refused: Option<Refused>,
    keep_turns: bool,
}

fn empty_document() -> Value {
    json!({ "version": 1, "roots": {} })
}

fn empty_root(root_id: &str) -> Value {
    json!({ "rootId": root_id, "startedAt": null, "deadlineAt": null, "reservations": [], "calls": [] })
}

fn finite_limit(limit: Option<u64>) -> f64 {
    limit.map_or(f64::INFINITY, |n| n as f64)
}

/// Totals of settled calls (`NativeUsageTotals`); a null token or cost sum means a call did not report it.
pub fn totals(calls: &[Value]) -> Value {
    let count = |kind: &str| {
        calls
            .iter()
            .filter(|call| call.at("kind").as_str() == Some(kind))
            .count()
    };
    let sum = |key: &str| -> Value {
        let mut total = 0.0;
        for call in calls {
            match call.at("usage").at(key).as_f64() {
                Some(n) => total += n,
                None => return Value::Null,
            }
        }
        json::number(total)
    };
    let wall: f64 = calls
        .iter()
        .filter_map(|call| call.at("usage").at("wallMs").as_f64())
        .sum();
    let unknown = calls
        .iter()
        .filter(|call| {
            ["inputTokens", "outputTokens", "totalTokens", "cost"]
                .iter()
                .any(|key| call.at("usage").at(key).is_null())
        })
        .count();
    json!({
        "calls": calls.len(), "taskCalls": count("task"), "modelCalls": count("model"), "wallMs": json::number(wall),
        "inputTokens": sum("inputTokens"), "outputTokens": sum("outputTokens"), "totalTokens": sum("totalTokens"),
        "cost": sum("cost"), "unknownCalls": unknown,
    })
}

/// `mergeTotals`: any unknown makes the sum unknown.
fn merge_totals(target: &Value, source: &Value) -> Value {
    let add = |key: &str| {
        json::number(
            target.at(key).as_f64().unwrap_or(0.0) + source.at(key).as_f64().unwrap_or(0.0),
        )
    };
    let known = |key: &str| match (target.at(key).as_f64(), source.at(key).as_f64()) {
        (Some(a), Some(b)) => json::number(a + b),
        _ => Value::Null,
    };
    json!({
        "calls": add("calls"), "taskCalls": add("taskCalls"), "modelCalls": add("modelCalls"),
        "wallMs": add("wallMs"), "inputTokens": known("inputTokens"), "outputTokens": known("outputTokens"),
        "totalTokens": known("totalTokens"), "cost": known("cost"), "unknownCalls": add("unknownCalls"),
    })
}

fn empty_history() -> Value {
    json!({
        "roots": 0, "firstStartedAt": null, "lastSettledAt": null, "usage": totals(&[]),
        "byKind": { "task": totals(&[]), "model": totals(&[]) }, "spentUsd": 0, "unknownPricedCalls": 0,
        "taskAdmissions": { "succeeded": 0, "failed": 0, "cancelled": 0, "unknown": 0 }, "importedRoots": 0,
    })
}

fn calls_of(root: &Value) -> &[Value] {
    root.at("calls").as_array().map_or(&[], Vec::as_slice)
}

fn reservations_of(root: &Value) -> &[Value] {
    root.at("reservations")
        .as_array()
        .map_or(&[], Vec::as_slice)
}

/// Reservations and calls of `kind` in `root`.
fn calls_of_kind(root: &Value, kind: &str) -> u64 {
    let of_kind = |list: &[Value]| {
        list.iter()
            .filter(|item| item.at("kind").as_str() == Some(kind))
            .count() as u64
    };
    of_kind(reservations_of(root)) + of_kind(calls_of(root))
}

impl UsageLedger {
    /// A ledger over the session value `ultron.usage/root` (any [`DocumentStore`]).
    pub fn new(store: Box<dyn DocumentStore>, options: UsageOptions) -> Result<Self, String> {
        if options.detailed_roots < 1 {
            return Err(invalid("detailedRoots"));
        }
        if let Some(root) = &options.root_id
            && (root.trim().is_empty() || root.contains('\0'))
        {
            return Err("Usage rootId must be a nonempty string without NUL".into());
        }
        let limits = &options.limits;
        if limits
            .max_cost_usd
            .is_some_and(|c| !c.is_finite() || c < 0.0)
        {
            return Err(invalid("maxCostUsd"));
        }
        for (value, name) in [
            (limits.default_max_total_tokens, "defaultMaxTotalTokens"),
            (limits.max_total_tokens, "maxTotalTokens"),
            (limits.max_total_turns, "maxTotalTurns"),
            (limits.max_wall_ms, "maxWallMs"),
        ] {
            if value == Some(0) {
                return Err(invalid(name));
            }
        }
        Ok(UsageLedger {
            state: Arc::new(Mutex::new(State {
                store,
                document: empty_document(),
                loaded: None,
                broken: false,
                ids: options.ids,
            })),
            limits: options.limits,
            root_id: options.root_id.unwrap_or_else(|| DEFAULT_ROOT_ID.into()),
            now: options.now,
            detailed_roots: options.detailed_roots,
            on_refused: options.on_refused,
            keep_turns: options.keep_turns,
        })
    }

    pub fn in_memory(limits: UsageLimits) -> Self {
        UsageLedger::new(
            Box::new(MemoryDocumentStore::default()),
            UsageOptions {
                limits,
                ..UsageOptions::default()
            },
        )
        .expect("valid limits")
    }

    pub fn limits(&self) -> &UsageLimits {
        &self.limits
    }

    /// One serialized step over the loaded document (`enqueue`).
    fn step<T>(&self, change: impl FnOnce(&mut State) -> Result<T, String>) -> Result<T, String> {
        let mut state = sync::lock(&self.state);
        if state.broken {
            return Err(DURABILITY.into());
        }
        if state.loaded.is_none() {
            let loaded = Self::load(&mut state);
            state.loaded = Some(loaded);
        }
        state.loaded.clone().unwrap_or(Ok(()))?;
        if state.broken {
            return Err(DURABILITY.into());
        }
        change(&mut state)
    }

    fn load(state: &mut State) -> Result<(), String> {
        let saved = state
            .store
            .read()
            .map_err(|_| "Usage ledger could not be read".to_string())?;
        state.document = match saved {
            None => empty_document(),
            Some(saved) => {
                let saved = kernel_apis::store::read_versioned(
                    "ultron.usage/root",
                    Some(saved),
                    "version",
                )?
                .unwrap_or(Value::Null);
                validate_document(&saved)?;
                saved
            }
        };
        Ok(())
    }

    fn write(&self, state: &mut State) -> Result<(), String> {
        let mut document = state.document.clone();
        self.fold(&mut document);
        if state.store.write(&document).is_err() {
            state.broken = true;
            return Err(DURABILITY.into());
        }
        state.document = document;
        Ok(())
    }

    /// `ready()`: loads the document once.
    pub fn ready(&self) -> Result<(), String> {
        self.step(|_| Ok(()))
    }

    fn refused(&self, message: String) -> String {
        if let Some(observer) = &self.on_refused {
            observer(&message);
        }
        message
    }

    fn token_cap(&self, root: &Value) -> f64 {
        if self.limits.max_total_tokens.is_some() {
            return finite_limit(self.limits.max_total_tokens);
        }
        if root
            .at("rootId")
            .as_str()
            .is_some_and(|id| id.starts_with(GOAL_USAGE_ROOT_PREFIX))
        {
            f64::INFINITY
        } else {
            finite_limit(self.limits.default_max_total_tokens)
        }
    }

    fn spend(&self, root: &Value, with_limits: bool) -> Value {
        let (spent, unknown) = match root.at("turns").get("cost").and_then(Value::as_f64) {
            Some(cost) => (
                cost,
                root.at("turns").at("unpriced").as_f64().unwrap_or(0.0),
            ),
            None => {
                let models: Vec<&Value> = calls_of(root)
                    .iter()
                    .filter(|c| c.at("kind").as_str() == Some("model"))
                    .collect();
                (
                    models
                        .iter()
                        .filter_map(|c| c.at("usage").at("cost").as_f64())
                        .sum(),
                    models
                        .iter()
                        .filter(|c| c.at("usage").at("cost").is_null())
                        .count() as f64,
                )
            }
        };
        let cap = self.limits.max_cost_usd.filter(|_| with_limits);
        json!({
            "maxCostUsd": cap.map_or(Value::Null, json::number),
            "spentUsd": json::number(spent),
            "unknownPricedCalls": json::number(unknown),
            "remainingUsd": cap.map_or(Value::Null, |cap| json::number((cap - spent).max(0.0))),
        })
    }

    /// `rootExhaustion`.
    fn exhaustion(&self, root: &Value) -> Option<Exhaustion> {
        let root_id = root.at("rootId").as_str().unwrap_or_default();
        let count = root.at("turns").at("count").as_f64().unwrap_or(0.0);
        let tokens = root.at("turns").at("tokens").as_f64().unwrap_or(0.0);
        let cap = self.token_cap(root);
        let advice = "No further model work is admitted for this root; answer with what you have.";
        let max_turns = finite_limit(self.limits.max_total_turns);
        if count >= max_turns {
            return Some(Exhaustion {
                kind: "turns",
                reason: format!(
                    "Usage turn limit reached for root {root_id}: {} of {} model turns used (max_total_turns, ULTRON_MAX_TOTAL_TURNS). {advice}",
                    jsrt::number::to_string(count),
                    jsrt::number::to_string(max_turns)
                ),
            });
        }
        if tokens >= cap {
            return Some(Exhaustion {
                kind: "tokens",
                reason: format!(
                    "Usage token limit reached for root {root_id}: {} of {} tokens used (max_total_tokens, ULTRON_MAX_TOTAL_TOKENS). {advice}",
                    jsrt::number::to_string(tokens),
                    jsrt::number::to_string(cap)
                ),
            });
        }
        if let Some(max_cost) = self.limits.max_cost_usd {
            let cost = self.spend(root, true);
            let unknown = cost.at("unknownPricedCalls").as_f64().unwrap_or(0.0);
            let spent = cost.at("spentUsd").as_f64().unwrap_or(0.0);
            if unknown > 0.0 {
                return Some(Exhaustion {
                    kind: "cost",
                    reason: format!(
                        "Usage pricing unknown; cannot enforce cost cap of ${} for root {root_id} ({} model call(s) reported no cost). {advice}",
                        jsrt::number::to_string(max_cost),
                        jsrt::number::to_string(unknown)
                    ),
                });
            }
            if spent >= max_cost {
                return Some(Exhaustion {
                    kind: "cost",
                    reason: format!(
                        "Usage cost cap reached for root {root_id}: spent ${} of ${} (ULTRON_MAX_COST_USD). {advice}",
                        jsrt::number::to_string((spent * 1e6).round() / 1e6),
                        jsrt::number::to_string(max_cost)
                    ),
                });
            }
        }
        None
    }

    /// The kind's call ceiling, when `root` has reached it: every reservation and call of the kind counts.
    fn call_ceiling(&self, root: &Value, kind: &str) -> Option<String> {
        let ceiling = *self.limits.max_calls.get(kind)?;
        let used = calls_of_kind(root, kind);
        let variable = RESERVABLE_KINDS
            .iter()
            .find(|(k, _)| *k == kind)
            .map_or("", |(_, v)| v);
        (used >= ceiling).then(|| {
            format!(
                "Usage call ceiling reached for root {}: {used} of {ceiling} {kind} calls admitted (rootBudget.maxCalls.{kind}, {variable}). No further {kind} calls are admitted for this root; answer with what you have.",
                root.at("rootId").as_str().unwrap_or_default()
            )
        })
    }

    /// The stop-line: with a cost cap, a unit expected to cost `estimate` is refused when the root's spend plus the
    /// estimate would cross the cap. The refusal is the unit's receipt: its estimate, the spend, the cap, what is left.
    fn crosses(&self, root: &Value, estimate: Option<f64>, unit: &str) -> Option<String> {
        let cap = self.limits.max_cost_usd?;
        let estimate = estimate.filter(|e| e.is_finite() && *e > 0.0)?;
        let spent = self
            .spend(root, true)
            .at("spentUsd")
            .as_f64()
            .unwrap_or(0.0);
        let usd = |n: f64| jsrt::number::to_string((n * 1e6).round() / 1e6);
        (spent + estimate > cap).then(|| {
            format!(
                "Usage cost stop-line for root {}: {unit} is estimated at ${}, and ${} of the ${} cap is spent (${} left), so it would cross the cap (ULTRON_MAX_COST_USD); it was not started. Plan smaller work or ask the user to raise the cap.",
                root.at("rootId").as_str().unwrap_or_default(),
                usd(estimate),
                usd(spent),
                usd(cap),
                usd((cap - spent).max(0.0))
            )
        })
    }

    /// The stop-line for work admitted outside this ledger (a workflow's subagent node): the refusal text when
    /// `estimate` would cross the cost cap of `root_id`. A refusal is reported like a refused reservation.
    pub fn stop_line(
        &self,
        root_id: Option<&str>,
        estimate: f64,
        unit: &str,
    ) -> Result<Option<String>, String> {
        let id = root_id.unwrap_or(&self.root_id).to_string();
        let crossing = self.step(|state| {
            let root = state
                .document
                .at("roots")
                .get(&id)
                .cloned()
                .unwrap_or_else(|| empty_root(&id));
            Ok(self.crosses(&root, Some(estimate), unit))
        })?;
        Ok(crossing.map(|reason| self.refused(reason)))
    }

    fn mint(state: &mut State, prefix: &str) -> String {
        format!("{prefix}{}", (state.ids)())
    }

    fn validate_reserve_timing(request: &ReserveRequest) -> Result<(), String> {
        if let Some(timeout) = request.timeout_ms {
            finite_integer(&json::number(timeout), "timeoutMs", 1.0)?;
        }
        if request.deadline_at.is_some_and(|d| !d.is_finite()) {
            return Err(invalid("deadlineAt"));
        }
        Ok(())
    }

    fn validate_reserve_request(
        &self,
        state: &State,
        request: &ReserveRequest,
    ) -> Result<String, String> {
        let root_id = request
            .root_id
            .clone()
            .unwrap_or_else(|| self.root_id.clone());
        if root_id.trim().is_empty() || root_id.contains('\0') {
            return Err("Usage rootId must be a nonempty string without NUL".into());
        }
        if !state
            .document
            .at("roots")
            .at(&root_id)
            .at("imported")
            .is_null()
        {
            return Err(format!("Usage root {root_id} is an imported history root"));
        }
        if !RESERVABLE_KINDS
            .iter()
            .any(|(kind, _)| *kind == request.kind)
        {
            return Err("Invalid usage kind".into());
        }
        if request
            .request_key
            .as_ref()
            .is_some_and(|k| k.trim().is_empty())
        {
            return Err("Usage requestKey is empty".into());
        }
        if request
            .budget_id
            .as_ref()
            .is_some_and(|k| k.trim().is_empty())
        {
            return Err("Usage budgetId is empty".into());
        }
        Self::validate_reserve_timing(request)?;
        Ok(root_id)
    }

    fn ensure_root_started(
        &self,
        state: &mut State,
        root_id: &str,
        root: &mut Value,
        now: f64,
        goal: bool,
    ) {
        if !root.at("startedAt").is_null() {
            return;
        }
        root.set("startedAt", json::number(now));
        let deadline = match self.limits.max_wall_ms.filter(|_| !goal) {
            Some(wall) => json::number(now + wall as f64),
            None => Value::Null,
        };
        root.set("deadlineAt", deadline);
        if state.document.at("roots").get(root_id).is_some()
            && let Some(roots) = state.document.get_mut("roots")
        {
            roots.set(root_id, root.clone());
        }
    }

    fn check_model_quotas(&self, root: &Value, request: &ReserveRequest) -> Result<(), String> {
        let model_work = request.kind == "model" || request.model_backed != Some(false);
        if model_work && let Some(exhausted) = self.exhaustion(root) {
            return Err(self.refused(exhausted.reason));
        }
        if let Some(reached) = self.call_ceiling(root, &request.kind) {
            return Err(self.refused(reached));
        }
        let unit = format!("this {}", request.kind);
        if model_work && let Some(crossing) = self.crosses(root, request.estimated_cost_usd, &unit)
        {
            return Err(self.refused(crossing));
        }
        Ok(())
    }

    fn check_reserve_limits(
        &self,
        root_id: &str,
        root: &Value,
        request: &ReserveRequest,
        now: f64,
        goal: bool,
    ) -> Result<Option<f64>, String> {
        let root_deadline = root.at("deadlineAt").as_f64();
        if root_deadline.is_some_and(|d| now >= d) {
            return Err(self.refused(format!("Usage wall deadline exceeded for root {root_id}")));
        }
        let admitted = reservations_of(root)
            .iter()
            .filter(|r| r.at("kind").as_str() == Some("task"))
            .count() as f64;
        if !goal
            && request.kind == "task"
            && admitted >= finite_limit(self.limits.max_admitted_tasks)
        {
            return Err(self.refused(format!(
                "Usage admitted-task limit exceeded for root {root_id}"
            )));
        }
        self.check_model_quotas(root, request)?;
        let asked = request
            .deadline_at
            .or_else(|| request.timeout_ms.map(|t| now + t));
        let deadline = match (asked, root_deadline) {
            (None, root) => root,
            (Some(asked), None) => Some(asked),
            (Some(asked), Some(root)) => Some(asked.min(root)),
        };
        if deadline.is_some_and(|d| d <= now) {
            return Err(self.refused(format!("Usage deadline has expired for root {root_id}")));
        }
        Ok(deadline)
    }

    fn build_reservation_entry(
        state: &mut State,
        root_id: &str,
        request: &ReserveRequest,
        now: f64,
        deadline: Option<f64>,
    ) -> Value {
        let mut reservation = Map::new();
        reservation.insert(
            "id".into(),
            Value::String(Self::mint(state, "ultron-usage-")),
        );
        reservation.insert("rootId".into(), Value::String(root_id.to_string()));
        reservation.insert("kind".into(), Value::String(request.kind.clone()));
        for (key, value) in [
            ("taskId", &request.task_id),
            ("parentTaskId", &request.parent_task_id),
            ("requestKey", &request.request_key),
            ("budgetId", &request.budget_id),
        ] {
            if let Some(value) = value {
                reservation.insert(key.into(), Value::String(value.clone()));
            }
        }
        reservation.insert("admittedAt".into(), json::number(now));
        reservation.insert("deadlineAt".into(), known(deadline));
        Value::Object(reservation)
    }

    /// `reserve(request)`: admission. A known request key returns its open reservation.
    pub fn reserve(&self, request: &ReserveRequest) -> Result<Reservation, String> {
        self.step(|state| {
            let root_id = self.validate_reserve_request(state, request)?;
            let mut root = state
                .document
                .at("roots")
                .get(&root_id)
                .cloned()
                .unwrap_or_else(|| empty_root(&root_id));
            if let Some(key) = &request.request_key
                && let Some(existing) = reservations_of(&root)
                    .iter()
                    .find(|r| r.at("requestKey").as_str() == Some(key.as_str()))
            {
                return Ok(Reservation(existing.clone()));
            }
            let now = (self.now)();
            let goal = root_id.starts_with(GOAL_USAGE_ROOT_PREFIX);
            self.ensure_root_started(state, &root_id, &mut root, now, goal);
            let deadline = self.check_reserve_limits(&root_id, &root, request, now, goal)?;
            let reservation =
                Self::build_reservation_entry(state, &root_id, request, now, deadline);
            if let Some(list) = root.get_mut("reservations").and_then(Value::as_array_mut) {
                list.push(reservation.clone());
            }
            if let Some(roots) = state.document.get_mut("roots") {
                roots.set(&root_id, root);
            }
            self.write(state)?;
            Ok(Reservation(reservation))
        })
    }

    /// `settle(reservation, settlement)`: the reservation becomes a call; settling twice is a no-op.
    pub fn settle(
        &self,
        reservation: &Reservation,
        status: Option<&str>,
        usage: Option<&Measurement>,
    ) -> Result<(), String> {
        self.step(|state| {
            let root_id = reservation.root_id().to_string();
            let Some(root) = state
                .document
                .get_mut("roots")
                .and_then(|r| r.get_mut(&root_id))
            else {
                return Err("Unknown usage root".into());
            };
            let index = reservations_of(root)
                .iter()
                .position(|r| r.at("id").as_str() == Some(reservation.id()));
            let Some(index) = index else {
                if calls_of(root)
                    .iter()
                    .any(|c| c.at("reservationId").as_str() == Some(reservation.id()))
                {
                    return Ok(());
                }
                return Err("Unknown usage reservation".into());
            };
            let status = status.unwrap_or("unknown");
            if !STATUSES.contains(&status) {
                return Err("Invalid usage settlement status".into());
            }
            let now = (self.now)();
            let active = reservations_of(root)[index].clone();
            let admitted = active.at("admittedAt").as_f64().unwrap_or(0.0);
            let measured = normalize_measurement(usage, (now - admitted).max(0.0))?;
            let id = Self::mint(state, "ultron-usage-call-");
            let call = call_from(&active, id, now, status, measured, true);
            if let Some(root) = state
                .document
                .get_mut("roots")
                .and_then(|r| r.get_mut(&root_id))
            {
                if let Some(list) = root.get_mut("reservations").and_then(Value::as_array_mut) {
                    list.remove(index);
                }
                if let Some(list) = root.get_mut("calls").and_then(Value::as_array_mut) {
                    list.push(call);
                }
            }
            self.write(state)
        })
    }

    pub fn status(&self, root_id: Option<&str>) -> Result<Value, String> {
        let root_id = root_id.unwrap_or(&self.root_id).to_string();
        self.step(|state| {
            let root = state.document.at("roots")
                .get(&root_id)
                .cloned()
                .unwrap_or_else(|| empty_root(&root_id));
            let now = (self.now)();
            let deadline = root.at("deadlineAt").as_f64();
            let cap = self.token_cap(&root);
            let limit = |n: Option<u64>| n.map_or(Value::Null, |n| json::number(n as f64));
            let mut status = json!({
                "rootId": root_id,
                "limits": {
                    "maxAdmittedTasks": limit(self.limits.max_admitted_tasks),
                    "maxWallMs": limit(self.limits.max_wall_ms),
                    "maxCostUsd": self.limits.max_cost_usd.map_or(Value::Null, json::number),
                    "maxTotalTokens": limit(self.limits.max_total_tokens),
                    "maxTotalTurns": limit(self.limits.max_total_turns),
                },
                "cost": self.spend(&root, true),
                "turns": {
                    "turns": json::number(root.at("turns").at("count").as_f64().unwrap_or(0.0)),
                    "tokens": json::number(root.at("turns").at("tokens").as_f64().unwrap_or(0.0)),
                    "maxTotalTurns": limit(self.limits.max_total_turns),
                    "maxTotalTokens": if cap.is_finite() { json::number(cap) } else { Value::Null },
                },
                "admittedTasks": reservations_of(&root).iter().filter(|r| r.at("kind").as_str() == Some("task")).count(),
                "activeReservations": reservations_of(&root).len(),
                "startedAt": root.at("startedAt"),
                "deadlineAt": root.at("deadlineAt"),
                "remainingWallMs": deadline.map_or(Value::Null, |d| json::number((d - now).max(0.0))),
                "usage": totals(calls_of(&root)),
                "reservations": root.at("reservations"),
                "session": self.session_totals(&state.document),
            });
            if !self.limits.max_calls.is_empty() {
                if let Some(limits_obj) = status.get_mut("limits") {
                    limits_obj.set("maxCalls", json!(self.limits.max_calls));
                }
                let calls: Map = RESERVABLE_KINDS
                    .iter()
                    .map(|(kind, _)| (kind.to_string(), json!(calls_of_kind(&root, kind))))
                    .collect();
                status.set("calls", Value::Object(calls));
            }
            Ok(status)
        })
    }

    fn enforces_tree(&self) -> bool {
        self.limits.max_total_turns.is_some()
            || self.limits.max_total_tokens.is_some()
            || self.limits.default_max_total_tokens.is_some()
            || self.limits.max_cost_usd.is_some()
    }

    /// `recordTurn(rootId, measurement)`: one model response of the root's tree.
    pub fn record_turn(
        &self,
        root_id: Option<&str>,
        total_tokens: Option<f64>,
        cost: Option<f64>,
    ) -> Result<(), String> {
        let id = root_id.unwrap_or(&self.root_id).to_string();
        self.step(|state| {
            let mut root = state.document.at("roots")
                .get(&id)
                .cloned()
                .unwrap_or_else(|| empty_root(&id));
            if !root.at("imported").is_null() {
                return Ok(());
            }
            let ok = |n: Option<f64>| n.filter(|n| n.is_finite() && *n >= 0.0);
            let turns = &root.at("turns");
            let next = json!({
                "count": json::number(turns.at("count").as_f64().unwrap_or(0.0) + 1.0),
                "tokens": json::number(turns.at("tokens").as_f64().unwrap_or(0.0) + ok(total_tokens).unwrap_or(0.0)),
                "lastAt": json::number((self.now)()),
                "cost": json::number(turns.at("cost").as_f64().unwrap_or(0.0) + ok(cost).unwrap_or(0.0)),
                "unpriced": json::number(turns.at("unpriced").as_f64().unwrap_or(0.0) + if ok(cost).is_some() { 0.0 } else { 1.0 }),
            });
            root.set("turns", next);
            if let Some(roots) = state.document.get_mut("roots") {
                roots.set(&id, root);
            }
            if self.keep_turns || self.enforces_tree() {
                self.write(state)?;
            }
            Ok(())
        })
    }

    pub fn turn_budget_exhausted(&self, root_id: Option<&str>) -> Result<Option<String>, String> {
        Ok(self.budget_exhaustion(root_id)?.map(|e| e.reason))
    }

    pub fn budget_exhaustion(&self, root_id: Option<&str>) -> Result<Option<Exhaustion>, String> {
        if !self.enforces_tree() {
            return Ok(None);
        }
        let id = root_id.unwrap_or(&self.root_id).to_string();
        self.step(|state| {
            Ok(state
                .document
                .at("roots")
                .get(&id)
                .and_then(|root| self.exhaustion(root)))
        })
    }

    /// Why a completion may not re-invoke `root_id` (the async-event dispatcher's `refuse` in session-worker.ts): a
    /// spent turn, token or cost limit, or a cost cap that is reached or cannot be enforced. A used-up wall budget
    /// does not refuse: a task's deadline is capped by its root's, so work that times out always ends past it, and
    /// its end must still reach the model.
    pub fn reinvoke_refusal(&self, root_id: &str) -> Result<Option<String>, String> {
        if let Some(exhausted) = self.turn_budget_exhausted(Some(root_id))? {
            return Ok(Some(exhausted));
        }
        let status = self.status(Some(root_id))?;
        if let Some(cap) = status.at("cost").at("maxCostUsd").as_f64() {
            let spent = status.at("cost").at("spentUsd").as_f64().unwrap_or(0.0);
            let unknown = status
                .at("cost")
                .at("unknownPricedCalls")
                .as_f64()
                .unwrap_or(0.0);
            if spent >= cap || unknown > 0.0 {
                return Ok(Some(format!(
                    "cost cap of {root_id} reached or unenforceable"
                )));
            }
        }
        Ok(None)
    }

    pub fn remaining(&self, root_id: Option<&str>) -> Result<Remaining, String> {
        let id = root_id.unwrap_or(&self.root_id).to_string();
        self.step(|state| {
            let root = state
                .document
                .at("roots")
                .get(&id)
                .cloned()
                .unwrap_or_else(|| empty_root(&id));
            let cap = self.token_cap(&root);
            let turns = root.at("turns").at("count").as_f64().unwrap_or(0.0);
            let tokens = root.at("turns").at("tokens").as_f64().unwrap_or(0.0);
            Ok(Remaining {
                turns_left: self
                    .limits
                    .max_total_turns
                    .map(|max| (max as f64 - turns).max(0.0) as u64),
                tokens_left: cap.is_finite().then(|| (cap - tokens).max(0.0) as u64),
                token_cap: cap.is_finite().then_some(cap as u64),
            })
        })
    }

    fn session_totals(&self, document: &Value) -> Value {
        let history = document.get("history");
        let mut usage = history.map_or_else(|| totals(&[]), |h| h.at("usage").clone());
        let mut spent = history
            .and_then(|h| h.at("spentUsd").as_f64())
            .unwrap_or(0.0);
        let mut unknown = history
            .and_then(|h| h.at("unknownPricedCalls").as_f64())
            .unwrap_or(0.0);
        let roots = document
            .at("roots")
            .as_object()
            .cloned()
            .unwrap_or_default();
        for root in roots.values() {
            usage = merge_totals(&usage, &totals(calls_of(root)));
            let cost = self.spend(root, true);
            spent += cost.at("spentUsd").as_f64().unwrap_or(0.0);
            unknown += cost.at("unknownPricedCalls").as_f64().unwrap_or(0.0);
        }
        json!({
            "roots": roots.len(),
            "foldedRoots": history.and_then(|h| h.at("roots").as_f64()).map_or(json!(0), json::number),
            "usage": usage,
            "spentUsd": json::number(spent),
            "unknownPricedCalls": json::number(unknown),
        })
    }

    /// `importHistory(rootId, source, calls)`: a historical root that never admits work; idempotent per root.
    pub fn import_history(
        &self,
        root_id: &str,
        source: &str,
        calls: &[(f64, Measurement, Option<String>)],
    ) -> Result<(), String> {
        self.step(|state| {
            if root_id.trim().is_empty() || root_id.contains('\0') {
                return Err("Usage rootId must be a nonempty string without NUL".into());
            }
            if state.document.at("roots").get(root_id).is_some() {
                return Ok(());
            }
            let mut stored = Vec::new();
            for (index, (at, usage, status)) in calls.iter().enumerate() {
                let measured = normalize_measurement(Some(usage), 0.0)?;
                stored.push(json!({
                    "id": format!("ultron-usage-call-{root_id}-{index}"),
                    "reservationId": format!("ultron-usage-{root_id}-{index}"),
                    "rootId": root_id, "kind": "model", "admittedAt": json::number(*at), "settledAt": json::number(*at),
                    "status": status.clone().unwrap_or_else(|| "succeeded".into()), "usage": measured,
                }));
            }
            let started = calls.iter().map(|(at, _, _)| *at).reduce(f64::min);
            if let Some(roots) = state.document.get_mut("roots") {
                roots.set(
                    root_id,
                    json!({
                        "rootId": root_id, "startedAt": known(started), "deadlineAt": known(started),
                        "reservations": [], "calls": stored, "imported": { "source": source, "entries": calls.len() },
                    }),
                );
            }
            self.write(state)
        })
    }

    /// `reconcile(activeTaskIds)`: open reservations of tasks that are not live settle as unknown.
    pub fn reconcile(&self, active: &[String]) -> Result<(), String> {
        self.step(|state| {
            let now = (self.now)();
            let mut changed = false;
            let ids: Vec<String> = state
                .document
                .at("roots")
                .as_object()
                .map_or_else(Default::default, |roots| roots.keys().cloned().collect());
            for root_id in ids {
                let abandoned: Vec<Value> =
                    reservations_of(state.document.at("roots").at(&root_id))
                        .iter()
                        .filter(|r| {
                            let owner = if r.at("kind").as_str() == Some("task") {
                                r.at("taskId")
                            } else {
                                r.at("parentTaskId")
                            };
                            owner
                                .as_str()
                                .is_none_or(|id| !active.iter().any(|a| a == id))
                        })
                        .cloned()
                        .collect();
                for reservation in abandoned {
                    let admitted = reservation.at("admittedAt").as_f64().unwrap_or(0.0);
                    let id = Self::mint(state, "ultron-usage-call-");
                    let call = call_from(
                        &reservation,
                        id,
                        now,
                        "unknown",
                        normalize_measurement(None, (now - admitted).max(0.0))?,
                        false,
                    );
                    if let Some(root) = state
                        .document
                        .get_mut("roots")
                        .and_then(|r| r.get_mut(&root_id))
                    {
                        if let Some(list) =
                            root.get_mut("reservations").and_then(Value::as_array_mut)
                        {
                            list.retain(|r| r.at("id") != reservation.at("id"));
                        }
                        if let Some(list) = root.get_mut("calls").and_then(Value::as_array_mut) {
                            list.push(call);
                        }
                    }
                    changed = true;
                }
            }
            let mut document = state.document.clone();
            if self.fold(&mut document) || changed {
                self.write(state)?;
            }
            Ok(())
        })
    }

    /// `fold`: idle roots outside the most recently active `detailed_roots` move into `history`.
    fn fold(&self, document: &mut Value) -> bool {
        let roots: Vec<Value> = document
            .at("roots")
            .as_object()
            .map_or_else(Default::default, |roots| roots.values().cloned().collect());
        if roots.len() <= self.detailed_roots {
            return false;
        }
        let now = (self.now)();
        let mut ranked: Vec<(f64, usize)> = roots
            .iter()
            .enumerate()
            .map(|(i, root)| (last_activity(root), i))
            .collect();
        ranked.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        let recent: Vec<&str> = ranked
            .iter()
            .take(self.detailed_roots)
            .filter_map(|(_, i)| roots[*i].at("rootId").as_str())
            .collect();
        let mut folded = false;
        for root in &roots {
            let id = root.at("rootId").as_str().unwrap_or_default();
            if recent.contains(&id) || id == self.root_id || !reservations_of(root).is_empty() {
                continue;
            }
            if root.at("imported").is_null()
                && root.at("deadlineAt").as_f64().is_some_and(|d| now < d)
            {
                continue;
            }
            if document.get("history").is_none() {
                document.set("history", empty_history());
            }
            let spend = self.spend(root, false);
            if let Some(history) = document.get_mut("history") {
                fold_root(history, root, &spend);
            }
            if let Some(map) = document.get_mut("roots").and_then(Value::as_object_mut) {
                map.remove(id);
            }
            folded = true;
        }
        folded
    }

    /// The stored document as it is now (for reconciliation and inspection).
    pub fn document(&self) -> Result<Value, String> {
        self.step(|state| Ok(state.document.clone()))
    }
}
