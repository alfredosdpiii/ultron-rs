use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::LazyLock;

pub const ROAM_UPSTREAM_REPO: &str = "earendil-works/pi";
pub const ROAM_UPSTREAM_SHA: &str = "d5c6ac060b2949b62a0ff274da7e27fb10ed0cbb";
pub const ULTRON_BASE_SHA: &str = "20cd82dd";

pub const REDACTED_BEARER: &str = "<REDACTED_BEARER>";
pub const REDACTED_TOKEN: &str = "<REDACTED_TOKEN>";
pub const REDACTED_SECRET: &str = "<REDACTED_SECRET>";
pub const NORMALIZED_TMP_DIR: &str = "<TMP_DIR>";
pub const NORMALIZED_TIMESTAMP: &str = "<TIMESTAMP>";
pub const NORMALIZED_UUID: &str = "<UUID>";
pub const NORMALIZED_NONCE: &str = "<NONCE>";

/// Keys whose values encode protocol or authorization outcomes and must never be redacted.
const PROTECTED_SEMANTIC_KEYS: &[&str] = &[
    "status",
    "http_status",
    "code",
    "close_code",
    "ws_close_code",
    "denial_code",
    "error_code",
    "reason_code",
    "role",
    "actor_role",
    "decision",
    "allowed",
    "denied",
    "refused",
    "ok",
    "kind",
    "type",
];

const SECRET_KEY_EXACT: &[&str] = &[
    "secret",
    "secrets",
    "token",
    "owner_token",
    "access_token",
    "refresh_token",
    "session_token",
    "vault_key",
    "vault_value",
    "api_key",
    "password",
    "passphrase",
    "authorization",
    "cookie",
    "set-cookie",
    "private_key",
    "client_secret",
    "signing_key",
];

const TIMESTAMP_KEYS: &[&str] = &[
    "timestamp",
    "created_at",
    "updated_at",
    "started_at",
    "ended_at",
    "mtime_ms",
    "ts",
];

const NONCE_KEYS: &[&str] = &["nonce", "session_nonce", "csrf_nonce", "request_nonce"];

static BEARER_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)(Bearer\s+)(?:<REDACTED_BEARER>|[A-Za-z0-9._~+/=-]{6,})").ok());

static OWNER_LINK_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"([?#&](?:token|owner_token|access_token)=)([^&\s#\x22'<>]+)").ok());

static EPHEMERAL_PORT_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(127\.0\.0\.1|localhost|0\.0\.0\.0|\[::1\]):(\d{2,5})\b").ok());

static TMP_DIR_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"/(?:tmp|var/folders|private/tmp|private/var/folders)/[^\s\x22'&?#]+").ok());

static DIR_FLAG_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(--dir(?:=|\s+))(?:<TMP_DIR>|[^\s\x22'&?#]+)").ok());

static ISO_TIMESTAMP_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\b\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})\b").ok());

static UUID_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b").ok()
});

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParityPin {
    pub upstream_repo: String,
    pub upstream_sha: String,
    pub ultron_base_sha: String,
}

impl ParityPin {
    #[must_use]
    pub fn roam_v1_12() -> Self {
        Self {
            upstream_repo: ROAM_UPSTREAM_REPO.to_owned(),
            upstream_sha: ROAM_UPSTREAM_SHA.to_owned(),
            ultron_base_sha: ULTRON_BASE_SHA.to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorRole {
    Owner,
    Member,
    Guest,
    Agent,
    System,
    Anonymous,
    Custom(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TraceEvent {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_role: Option<ActorRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ws_close_code: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denial_code: Option<String>,
    pub payload: Value,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "rule", rename_all = "snake_case")]
pub enum RedactionRule {
    BearerToken,
    OwnerLinkToken,
    SecretVaultKeys,
    EphemeralPort,
    TempDirPath,
    Timestamp,
    UuidAndNonce,
    CustomRegex {
        name: String,
        pattern: String,
        replacement: String,
    },
}

impl RedactionRule {
    #[must_use]
    pub fn default_suite() -> Vec<Self> {
        vec![
            Self::BearerToken,
            Self::OwnerLinkToken,
            Self::SecretVaultKeys,
            Self::EphemeralPort,
            Self::TempDirPath,
            Self::Timestamp,
            Self::UuidAndNonce,
        ]
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TraceCase {
    pub pin: ParityPin,
    pub seed: u64,
    pub actor: ActorRole,
    pub action: String,
    pub expected: Vec<TraceEvent>,
    pub normalizers: Vec<RedactionRule>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DivergenceKind {
    LengthMismatch,
    OrderOrKindMismatch,
    RoleMismatch,
    HttpStatusMismatch,
    WsCloseCodeMismatch,
    DenialMismatch,
    MissingKey,
    ExtraKey,
    NullVsValueMismatch,
    ValueMismatch,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Divergence {
    pub path: String,
    pub expected: String,
    pub actual: String,
    pub kind: DivergenceKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiffOutcome {
    Match,
    Diverged(Divergence),
}

impl DiffOutcome {
    #[must_use]
    pub fn is_match(&self) -> bool {
        matches!(self, Self::Match)
    }
}

fn replace_opt(re: &Option<Regex>, input: &str, rep: &str) -> String {
    re.as_ref()
        .map_or_else(|| input.to_owned(), |r| r.replace_all(input, rep).into_owned())
}

fn normalize_string_with_rule(input: &str, rule: &RedactionRule) -> String {
    match rule {
        RedactionRule::BearerToken => replace_opt(&BEARER_RE, input, "$1<REDACTED_BEARER>"),
        RedactionRule::OwnerLinkToken => replace_opt(&OWNER_LINK_RE, input, "$1<REDACTED_TOKEN>"),
        RedactionRule::EphemeralPort => replace_opt(&EPHEMERAL_PORT_RE, input, "$1:PORT"),
        RedactionRule::TempDirPath => {
            let step = replace_opt(&DIR_FLAG_RE, input, "$1<TMP_DIR>");
            replace_opt(&TMP_DIR_RE, &step, NORMALIZED_TMP_DIR)
        }
        RedactionRule::Timestamp => replace_opt(&ISO_TIMESTAMP_RE, input, NORMALIZED_TIMESTAMP),
        RedactionRule::UuidAndNonce => replace_opt(&UUID_RE, input, NORMALIZED_UUID),
        RedactionRule::CustomRegex {
            pattern, replacement, ..
        } => Regex::new(pattern).map_or_else(
            |_| input.to_owned(),
            |re| re.replace_all(input, replacement.as_str()).into_owned(),
        ),
        RedactionRule::SecretVaultKeys => input.to_owned(),
    }
}

fn normalize_object_entry(key: &str, value: &Value, rules: &[RedactionRule]) -> Value {
    let lower = key.to_ascii_lowercase();
    if PROTECTED_SEMANTIC_KEYS.contains(&lower.as_str()) {
        return value.clone();
    }
    let is_secret = SECRET_KEY_EXACT.contains(&lower.as_str())
        || lower.ends_with("_secret")
        || lower.ends_with("_token")
        || lower.starts_with("vault_");

    if rules.contains(&RedactionRule::SecretVaultKeys) && is_secret && !value.is_null() {
        return Value::String(REDACTED_SECRET.to_owned());
    }
    if rules.contains(&RedactionRule::UuidAndNonce) && NONCE_KEYS.contains(&lower.as_str()) && !value.is_null() {
        return Value::String(NORMALIZED_NONCE.to_owned());
    }
    if rules.contains(&RedactionRule::Timestamp)
        && TIMESTAMP_KEYS.contains(&lower.as_str())
        && (value.is_string() || value.is_number())
    {
        return Value::String(NORMALIZED_TIMESTAMP.to_owned());
    }
    normalize_value(value, rules)
}

fn normalize_value(value: &Value, rules: &[RedactionRule]) -> Value {
    match value {
        Value::String(text) => Value::String(
            rules
                .iter()
                .fold(text.clone(), |acc, rule| normalize_string_with_rule(&acc, rule)),
        ),
        Value::Array(items) => Value::Array(items.iter().map(|item| normalize_value(item, rules)).collect()),
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), normalize_object_entry(k, v, rules));
            }
            Value::Object(out)
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
    }
}

#[must_use]
pub fn normalize_event(event: &TraceEvent, rules: &[RedactionRule]) -> TraceEvent {
    // Structural protocol fields are copied untouched so redaction can never erase
    // a denial, status, close code, or actor role.
    TraceEvent {
        kind: event.kind.clone(),
        actor_role: event.actor_role.clone(),
        http_status: event.http_status,
        ws_close_code: event.ws_close_code,
        denial_code: event.denial_code.clone(),
        payload: normalize_value(&event.payload, rules),
    }
}

#[must_use]
pub fn normalize_trace(events: &[TraceEvent], rules: &[RedactionRule]) -> Vec<TraceEvent> {
    events.iter().map(|event| normalize_event(event, rules)).collect()
}

fn compare_json_maps(path: &str, expected: &Map<String, Value>, actual: &Map<String, Value>) -> Option<Divergence> {
    let keys: BTreeSet<&str> = expected.keys().chain(actual.keys()).map(String::as_str).collect();
    for key in keys {
        let child = format!("{path}.{key}");
        let div = match (expected.get(key), actual.get(key)) {
            (Some(ev), None) => Some(Divergence {
                path: child,
                expected: ev.to_string(),
                actual: "<missing>".to_owned(),
                kind: DivergenceKind::MissingKey,
            }),
            (None, Some(av)) => Some(Divergence {
                path: child,
                expected: "<missing>".to_owned(),
                actual: av.to_string(),
                kind: DivergenceKind::ExtraKey,
            }),
            (Some(ev), Some(av)) => compare_values(&child, ev, av),
            (None, None) => None,
        };
        if div.is_some() {
            return div;
        }
    }
    None
}

fn compare_json_slices(path: &str, expected: &[Value], actual: &[Value]) -> Option<Divergence> {
    if expected.len() != actual.len() {
        return Some(Divergence {
            path: format!("{path}.len"),
            expected: expected.len().to_string(),
            actual: actual.len().to_string(),
            kind: DivergenceKind::LengthMismatch,
        });
    }
    expected
        .iter()
        .zip(actual.iter())
        .enumerate()
        .find_map(|(idx, (ev, av))| compare_values(&format!("{path}[{idx}]"), ev, av))
}

fn compare_values(path: &str, expected: &Value, actual: &Value) -> Option<Divergence> {
    match (expected, actual) {
        (Value::Object(em), Value::Object(am)) => compare_json_maps(path, em, am),
        (Value::Array(ea), Value::Array(aa)) => compare_json_slices(path, ea, aa),
        (Value::Null, Value::Null) => None,
        (Value::Null, _) | (_, Value::Null) => Some(Divergence {
            path: path.to_owned(),
            expected: expected.to_string(),
            actual: actual.to_string(),
            kind: DivergenceKind::NullVsValueMismatch,
        }),
        _ if expected == actual => None,
        _ => Some(Divergence {
            path: path.to_owned(),
            expected: expected.to_string(),
            actual: actual.to_string(),
            kind: DivergenceKind::ValueMismatch,
        }),
    }
}

fn compare_event(idx: usize, expected: &TraceEvent, actual: &TraceEvent) -> Option<Divergence> {
    let prefix = format!("events[{idx}]");
    if expected.kind != actual.kind {
        return Some(Divergence {
            path: format!("{prefix}.kind"),
            expected: expected.kind.clone(),
            actual: actual.kind.clone(),
            kind: DivergenceKind::OrderOrKindMismatch,
        });
    }
    if expected.actor_role != actual.actor_role {
        return Some(Divergence {
            path: format!("{prefix}.actor_role"),
            expected: format!("{:?}", expected.actor_role),
            actual: format!("{:?}", actual.actor_role),
            kind: DivergenceKind::RoleMismatch,
        });
    }
    if expected.http_status != actual.http_status {
        return Some(Divergence {
            path: format!("{prefix}.http_status"),
            expected: format!("{:?}", expected.http_status),
            actual: format!("{:?}", actual.http_status),
            kind: DivergenceKind::HttpStatusMismatch,
        });
    }
    if expected.ws_close_code != actual.ws_close_code {
        return Some(Divergence {
            path: format!("{prefix}.ws_close_code"),
            expected: format!("{:?}", expected.ws_close_code),
            actual: format!("{:?}", actual.ws_close_code),
            kind: DivergenceKind::WsCloseCodeMismatch,
        });
    }
    if expected.denial_code != actual.denial_code {
        return Some(Divergence {
            path: format!("{prefix}.denial_code"),
            expected: format!("{:?}", expected.denial_code),
            actual: format!("{:?}", actual.denial_code),
            kind: DivergenceKind::DenialMismatch,
        });
    }
    compare_values(&format!("{prefix}.payload"), &expected.payload, &actual.payload)
}

#[must_use]
pub fn compare_traces(expected: &[TraceEvent], actual: &[TraceEvent], rules: &[RedactionRule]) -> DiffOutcome {
    let exp_norm = normalize_trace(expected, rules);
    let act_norm = normalize_trace(actual, rules);
    if exp_norm.len() != act_norm.len() {
        return DiffOutcome::Diverged(Divergence {
            path: "events.len".to_owned(),
            expected: exp_norm.len().to_string(),
            actual: act_norm.len().to_string(),
            kind: DivergenceKind::LengthMismatch,
        });
    }
    for (idx, (exp_ev, act_ev)) in exp_norm.iter().zip(act_norm.iter()).enumerate() {
        if let Some(div) = compare_event(idx, exp_ev, act_ev) {
            return DiffOutcome::Diverged(div);
        }
    }
    DiffOutcome::Match
}

#[must_use]
pub fn verify_case(case: &TraceCase, actual: &[TraceEvent]) -> DiffOutcome {
    compare_traces(&case.expected, actual, &case.normalizers)
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PluginFacet {
    S,
    A,
    B,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerPin {
    pub upstream_repo: String,
    pub upstream_sha: String,
    pub upstream_package_version: String,
    pub ultron_base_sha: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginEntry {
    pub slug: String,
    pub name: String,
    pub title: String,
    pub facets: Vec<PluginFacet>,
    pub requires: Vec<String>,
    pub optional: Vec<String>,
    pub parity_status: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliCommandEntry {
    pub command: String,
    pub category: String,
    pub allowed_flags: Vec<String>,
    pub parity_status: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlagOrigin {
    Upstream,
    UltronExtension,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliFlagEntry {
    pub flag: String,
    pub value_type: String,
    pub origin: FlagOrigin,
    pub applies_to: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParityLedger {
    pub schema_version: u32,
    pub pin: LedgerPin,
    pub co_located_cycle_pairs: Vec<[String; 2]>,
    pub plugins: Vec<PluginEntry>,
    pub cli_commands: Vec<CliCommandEntry>,
    pub cli_flags: Vec<CliFlagEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LedgerError {
    Io(String),
    Json(String),
    Validation(Vec<String>),
}

impl std::fmt::Display for LedgerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "ledger I/O error: {msg}"),
            Self::Json(msg) => write!(f, "ledger JSON error: {msg}"),
            Self::Validation(errs) => write!(f, "ledger validation failed: {}", errs.join("; ")),
        }
    }
}

impl std::error::Error for LedgerError {}

/// Finds cycle participants iteratively via Kahn's topological peel.
pub fn find_cycle_nodes(adj: &BTreeMap<String, Vec<String>>) -> Vec<String> {
    let mut indegree: BTreeMap<&str, usize> = adj.keys().map(|k| (k.as_str(), 0)).collect();
    for target in adj.values().flatten() {
        if let Some(deg) = indegree.get_mut(target.as_str()) {
            *deg += 1;
        }
    }
    let mut queue: Vec<&str> = indegree
        .iter()
        .filter_map(|(&node, &deg)| (deg == 0).then_some(node))
        .collect();
    let mut visited = 0usize;
    while let Some(node) = queue.pop() {
        visited += 1;
        let Some(neighbors) = adj.get(node) else {
            continue;
        };
        for target in neighbors {
            let Some(deg) = indegree.get_mut(target.as_str()) else {
                continue;
            };
            *deg -= 1;
            if *deg == 0 {
                queue.push(target.as_str());
            }
        }
    }
    if visited == adj.len() {
        return Vec::new();
    }
    indegree
        .into_iter()
        .filter(|&(_, deg)| deg > 0)
        .map(|(node, _)| node.to_owned())
        .collect()
}

fn canonical_pair(a: &str, b: &str) -> (String, String) {
    if a <= b {
        (a.to_owned(), b.to_owned())
    } else {
        (b.to_owned(), a.to_owned())
    }
}

impl ParityLedger {
    pub fn from_json_str(text: &str) -> Result<Self, LedgerError> {
        serde_json::from_str(text).map_err(|err| LedgerError::Json(err.to_string()))
    }

    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, LedgerError> {
        let text = std::fs::read_to_string(path.as_ref()).map_err(|err| LedgerError::Io(err.to_string()))?;
        Self::from_json_str(&text)
    }

    pub fn validate(&self) -> Result<(), LedgerError> {
        let mut errors = Vec::new();
        self.validate_pin(&mut errors);
        self.validate_plugin_entries(&mut errors);
        self.validate_requires_graph(&mut errors);
        self.validate_cli(&mut errors);
        if errors.is_empty() {
            Ok(())
        } else {
            Err(LedgerError::Validation(errors))
        }
    }

    fn validate_pin(&self, errors: &mut Vec<String>) {
        if self.pin.upstream_sha != ROAM_UPSTREAM_SHA {
            errors.push(format!(
                "upstream_sha mismatch: {} != {ROAM_UPSTREAM_SHA}",
                self.pin.upstream_sha
            ));
        }
        if self.pin.ultron_base_sha != ULTRON_BASE_SHA {
            errors.push(format!(
                "ultron_base_sha mismatch: {} != {ULTRON_BASE_SHA}",
                self.pin.ultron_base_sha
            ));
        }
    }

    fn validate_plugin_entries(&self, errors: &mut Vec<String>) {
        let names: BTreeSet<&str> = self.plugins.iter().map(|p| p.name.as_str()).collect();
        if self.plugins.len() != 44 || names.len() != 44 {
            errors.push(format!(
                "expected 44 unique plugins, got {} ({} unique)",
                self.plugins.len(),
                names.len()
            ));
        }
        for plugin in &self.plugins {
            if plugin.facets.is_empty() {
                errors.push(format!("plugin {} has no facets", plugin.name));
            }
            let req_set: BTreeSet<&str> = plugin.requires.iter().map(String::as_str).collect();
            let overlaps = plugin.optional.iter().filter(|opt| req_set.contains(opt.as_str()));
            for opt in overlaps {
                errors.push(format!("plugin {} overlaps requires/optional on {opt}", plugin.name));
            }
            let bad_deps = plugin
                .requires
                .iter()
                .chain(plugin.optional.iter())
                .filter(|dep| !names.contains(dep.as_str()) || dep.as_str() == plugin.name);
            for dep in bad_deps {
                errors.push(format!("plugin {} has invalid dependency {dep}", plugin.name));
            }
        }
    }

    fn validate_requires_graph(&self, errors: &mut Vec<String>) {
        let allowed_pairs: BTreeSet<(String, String)> = self
            .co_located_cycle_pairs
            .iter()
            .map(|[a, b]| canonical_pair(a, b))
            .collect();
        let req_map: BTreeMap<&str, BTreeSet<&str>> = self
            .plugins
            .iter()
            .map(|p| (p.name.as_str(), p.requires.iter().map(String::as_str).collect()))
            .collect();

        for (a, b) in &allowed_pairs {
            let mutual = req_map.get(a.as_str()).is_some_and(|s| s.contains(b.as_str()))
                && req_map.get(b.as_str()).is_some_and(|s| s.contains(a.as_str()));
            if !mutual {
                errors.push(format!("declared co-located pair {a} <-> {b} is not mutually required"));
            }
        }

        let adj: BTreeMap<String, Vec<String>> = self
            .plugins
            .iter()
            .map(|p| {
                let edges = p
                    .requires
                    .iter()
                    .filter(|dep| !allowed_pairs.contains(&canonical_pair(&p.name, dep)))
                    .cloned()
                    .collect();
                (p.name.clone(), edges)
            })
            .collect();
        let cyclic = find_cycle_nodes(&adj);
        if !cyclic.is_empty() {
            errors.push(format!("unexpected requires cycle involving: {}", cyclic.join(", ")));
        }
    }

    fn validate_cli(&self, errors: &mut Vec<String>) {
        let cmd_set: BTreeSet<&str> = self.cli_commands.iter().map(|c| c.command.as_str()).collect();
        let flag_set: BTreeSet<&str> = self.cli_flags.iter().map(|f| f.flag.as_str()).collect();

        if self.cli_commands.len() != 25 || cmd_set.len() != 25 {
            errors.push(format!(
                "expected 25 unique cli_commands, got {} ({} unique)",
                self.cli_commands.len(),
                cmd_set.len()
            ));
        }
        for required in ["migrate", "restore", "config check", "plugin install"] {
            if !cmd_set.contains(required) {
                errors.push(format!("missing required CLI command: {required}"));
            }
        }
        if self.cli_flags.len() != 22 || flag_set.len() != 22 || !flag_set.contains("--no-open") {
            errors.push(format!(
                "expected 22 unique cli_flags including --no-open, got {}",
                self.cli_flags.len()
            ));
        }
        for cmd in &self.cli_commands {
            for flag in &cmd.allowed_flags {
                if !flag_set.contains(flag.as_str()) {
                    errors.push(format!("CLI command {} references undeclared flag {flag}", cmd.command));
                }
            }
        }
    }
}
