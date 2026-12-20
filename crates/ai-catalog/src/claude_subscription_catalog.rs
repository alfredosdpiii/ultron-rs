//! Pinned native routes and dynamic model construction for `claude-subscription`.

use ai_types::{Model, ModelCost, OrderedMap};
use std::sync::{LazyLock, Mutex, OnceLock};
use ultron_json::JsonMap;

pub const PROVIDER: &str = config::providers::CLAUDE_SUBSCRIPTION;
pub const API: &str = "claude-subscription";
pub const UPSTREAM: &str = "https://api.anthropic.com";
pub const LONG: &str = "[1m]";
pub const PLAIN_WINDOW: u64 = 200_000;
pub const LONG_WINDOW: u64 = 1_000_000;
pub const LONG_MAX_OUTPUT: u64 = 128_000;
pub const PLAIN_MAX_OUTPUT: u64 = 64_000;

const MAX_MODEL_ID_LEN: usize = 64;
const DATE_SUFFIX_LEN: usize = 8;
const MAX_INTERNED_MODELS: usize = 128;

pub const CONTEXT_WINDOWS: &[(&str, u64)] = &[
    ("claude-sonnet-5-5", LONG_WINDOW),
    ("claude-sonnet-5", LONG_WINDOW),
    ("claude-haiku-5-5", LONG_WINDOW),
    ("claude-haiku-4-5-20251001", PLAIN_WINDOW),
    ("claude-opus-5-5", LONG_WINDOW),
    ("claude-opus-5", LONG_WINDOW),
    ("claude-opus-4-8", LONG_WINDOW),
    ("claude-opus-4-7", LONG_WINDOW),
    ("claude-fable-5-2", LONG_WINDOW),
    ("claude-fable-5-1", LONG_WINDOW),
    ("claude-fable-5", LONG_WINDOW),
    ("claude-mythos-5-2", LONG_WINDOW),
    ("claude-mythos-5-1", LONG_WINDOW),
];

pub const ACCESS_GATED: &[&str] = &["claude-mythos-5-1", "claude-mythos-5-2"];

pub const ALIASES: &[(&str, &str)] = &[
    ("sonnet", "claude-sonnet-5-5"),
    ("haiku", "claude-haiku-5-5"),
    ("claude-haiku-4-5", "claude-haiku-4-5-20251001"),
    ("opus", "claude-opus-5-5"),
    ("fable", "claude-fable-5-2"),
];

pub const MANDATORY_THINKING: &[&str] = &[
    "claude-fable",
    "claude-opus-5-5",
    "claude-sonnet-5-5",
    "claude-haiku-5-5",
    "claude-mythos",
];

pub const NO_ADAPTIVE_THINKING: &[&str] = &["claude-haiku-4-5-20251001"];

pub const MIN_CLI_VERSIONS: &[(&str, &str)] = &[
    ("claude-haiku-5-5", "2.1.293"),
    ("claude-sonnet-5-5", "2.1.284"),
    ("claude-opus-5-5", "2.1.280"),
    ("claude-fable-5-2", "2.1.322"),
];

fn lookup_alias(base: &str) -> Option<&'static str> {
    ALIASES
        .iter()
        .find(|(name, _)| *name == base)
        .map(|(_, target)| *target)
}

fn lookup_window(base: &str) -> Option<(&'static str, u64)> {
    CONTEXT_WINDOWS
        .iter()
        .find(|(id, _)| *id == base)
        .map(|(id, window)| (*id, *window))
}

fn resolve_known(base: &str) -> Option<&'static str> {
    if let Some(target) = lookup_alias(base) {
        return Some(target);
    }
    if let Some((id, _)) = lookup_window(base) {
        return Some(id);
    }
    if base.contains('.') {
        return resolve_known(&base.replace('.', "-"));
    }
    if !base.starts_with("claude-") {
        let prefixed = format!("claude-{base}");
        if let Some(target) = lookup_alias(&prefixed) {
            return Some(target);
        }
        if let Some((id, _)) = lookup_window(&prefixed) {
            return Some(id);
        }
    }
    None
}

/// Canonical id of `model`: `[1m]` dropped, short/dotted names and aliases resolved.
pub fn canonical(model: &str) -> &str {
    let base = model.strip_suffix(LONG).unwrap_or(model);
    resolve_known(base).unwrap_or(base)
}

pub fn pinned_window(canonical_id: &str) -> Option<u64> {
    lookup_window(canonical_id).map(|(_, window)| window)
}

/// Returns the CLI route for `model`: pinned 1M ids gain `[1m]`, pinned 200K ids stay plain.
pub fn native_model(model: &str) -> Result<String, String> {
    let canonical_id = canonical(model);
    match pinned_window(canonical_id) {
        Some(LONG_WINDOW) => Ok(format!("{canonical_id}{LONG}")),
        Some(_) if model.ends_with(LONG) => {
            Err("Haiku 4.5 does not support a 1M context window".into())
        }
        Some(_) => Ok(canonical_id.to_string()),
        None => Ok(model.to_string()),
    }
}

pub fn accepts_thinking_disable(model: &str) -> bool {
    let canonical_id = canonical(model);
    !MANDATORY_THINKING
        .iter()
        .any(|prefix| canonical_id.starts_with(prefix))
}

pub fn supports_adaptive_thinking(model: &str) -> bool {
    !NO_ADAPTIVE_THINKING.contains(&canonical(model))
}

/// Returns the context window Ultron budgets for `model`.
pub fn context_window(model: &str) -> u64 {
    pinned_window(canonical(model)).unwrap_or(PLAIN_WINDOW)
}

fn is_date_suffix(part: &str) -> bool {
    part.len() == DATE_SUFFIX_LEN && part.bytes().all(|byte| byte.is_ascii_digit())
}

/// Formats `claude-opus-4-8` as `Opus 4.8`, dropping trailing snapshot dates.
pub fn catalog_label(model: &str) -> String {
    let mut parts: Vec<&str> = model
        .strip_prefix("claude-")
        .unwrap_or(model)
        .split('-')
        .collect();
    if parts.last().is_some_and(|part| is_date_suffix(part)) {
        parts.pop();
    }

    let Some((family_head, rest)) = parts.split_first() else {
        return String::new();
    };
    let mut family = (*family_head).to_string();
    if let Some(first) = family.get(..1) {
        family = first.to_uppercase() + &family[1..];
    }

    let version: Vec<&str> = rest
        .iter()
        .copied()
        .filter(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        .collect();
    [family, version.join(".")]
        .into_iter()
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Every generally available pinned route in catalog order.
pub fn pinned_routes() -> Vec<(String, &'static str, u64)> {
    CONTEXT_WINDOWS
        .iter()
        .filter(|(id, _)| !ACCESS_GATED.contains(id))
        .map(|(id, window)| {
            let route = native_model(id).unwrap_or_else(|_| (*id).to_string());
            (route, *id, *window)
        })
        .collect()
}

pub fn version_hint(model: &str) -> Option<String> {
    let canonical_id = canonical(model);
    MIN_CLI_VERSIONS
        .iter()
        .find(|(id, _)| *id == canonical_id)
        .map(|(id, version)| {
            format!(
                "{} needs Claude Code {version} or newer; run `claude update`",
                catalog_label(id)
            )
        })
}

pub fn valid_id(id: &str) -> bool {
    let base = id.strip_suffix(LONG).unwrap_or(id);
    !base.is_empty()
        && base.len() <= MAX_MODEL_ID_LEN
        && base
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'.')
        && base.as_bytes()[0].is_ascii_alphanumeric()
        && native_model(id).is_ok()
}

pub fn model(id: &str) -> Option<Model> {
    if !valid_id(id) {
        return None;
    }

    let canonical_id = canonical(id);
    let pinned = pinned_window(canonical_id).is_some();
    let name = if pinned {
        format!("{} (Claude subscription)", catalog_label(canonical_id))
    } else {
        format!("{id} (Claude subscription, unpinned)")
    };

    let thinking: OrderedMap<String, Option<String>> =
        [("minimal", "low"), ("xhigh", "xhigh"), ("max", "max")]
            .into_iter()
            .map(|(level, mapped)| (level.to_string(), Some(mapped.to_string())))
            .collect();
    let window = context_window(id);
    let max_tokens = if window == LONG_WINDOW {
        LONG_MAX_OUTPUT
    } else {
        PLAIN_MAX_OUTPUT
    };

    Some(Model {
        id: id.to_string(),
        name,
        api: API.into(),
        provider: PROVIDER.into(),
        base_url: UPSTREAM.into(),
        reasoning: true,
        thinking_level_map: Some(thinking),
        input: vec!["text".into(), "image".into()],
        input_limits: None,
        cost: ModelCost::default(),
        prompt_cache: None,
        context_window: window,
        max_tokens,
        sampling_params: None,
        headers: None,
        compat: None,
        request: None,
        extra: JsonMap::new(),
    })
}

static SLOTS: LazyLock<Box<[OnceLock<Model>]>> =
    LazyLock::new(|| (0..MAX_INTERNED_MODELS).map(|_| OnceLock::new()).collect());
static IDS: LazyLock<Mutex<Vec<String>>> = LazyLock::new(|| Mutex::new(Vec::new()));

/// Returns an interned `'static` [`Model`] for a valid `claude-subscription` id.
pub fn interned(id: &str) -> Option<&'static Model> {
    let mut ids = jsrt::sync::lock(&IDS);
    if let Some(idx) = ids.iter().position(|key| key == id) {
        return SLOTS[idx].get();
    }
    if ids.len() >= MAX_INTERNED_MODELS {
        return None;
    }
    let built = model(id)?;
    let idx = ids.len();
    let _ = SLOTS[idx].set(built);
    ids.push(id.to_string());
    SLOTS[idx].get()
}
