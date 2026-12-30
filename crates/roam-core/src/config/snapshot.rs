//! Redacted configuration snapshot, layer trust, policy locks, display allowlists, and owner ACKs.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Configuration layers ordered from highest precedence to lowest precedence.
pub const CONFIG_LAYERS: [ConfigLayer; 3] = [ConfigLayer::Organization, ConfigLayer::DevicePolicy, ConfigLayer::User];

const DEFAULT_VALUE_PATTERNS: &[&str] = &[
    "/listen/host",
    "/listen/port",
    "/listen/public_hosts",
    "/listen/publicHosts",
    "/plugins/on",
    "/plugins/off",
    "/plugins/allow",
    "/plugins/deny",
    "/plugins/locked",
    "/plugins/sources",
    "/kinds/*/lock",
    "/kinds/*/allow",
    "/kinds/*/deny",
    "/policy/locked",
    "/policy/mode",
    "/policy/allow",
    "/policy/deny",
    "/telemetry/enabled",
    "/updates/channel",
];

const DEFAULT_PRESENT_PATTERNS: &[&str] = &["/kinds/*/value", "/kinds/*/value/*"];

/// Precedence layer for a configuration source (`Organization` > `DevicePolicy` > `User`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigLayer {
    Organization,
    DevicePolicy,
    User,
}

impl ConfigLayer {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Organization => "organization",
            Self::DevicePolicy => "device_policy",
            Self::User => "user",
        }
    }

    pub const fn is_policy(self) -> bool {
        matches!(self, Self::Organization | Self::DevicePolicy)
    }
}

/// Provenance of one configuration file or policy store entry within a layer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigSource {
    pub layer: ConfigLayer,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// Winning provenance of a resolved configuration pointer or snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigOrigin {
    pub layer: ConfigLayer,
    pub source: ConfigSource,
}

/// Symlink-ancestor and ownership trust verdict for a configuration snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TrustStatus {
    Trusted,
    Untrusted { reason: String },
}

impl TrustStatus {
    pub const fn is_trusted(&self) -> bool {
        matches!(self, Self::Trusted)
    }
}

/// Severity of a value-free configuration diagnostic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticSeverity {
    Error,
    Warning,
}

/// Strictly value-free diagnostic attached to a config snapshot or owner acknowledgment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigDiagnostic {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pointer: Option<String>,
    pub message: String,
    pub severity: DiagnosticSeverity,
}

impl ConfigDiagnostic {
    pub fn error(path: Option<String>, pointer: Option<String>, message: impl Into<String>) -> Self {
        Self {
            path,
            pointer,
            message: message.into(),
            severity: DiagnosticSeverity::Error,
        }
    }

    pub fn warning(path: Option<String>, pointer: Option<String>, message: impl Into<String>) -> Self {
        Self {
            path,
            pointer,
            message: message.into(),
            severity: DiagnosticSeverity::Warning,
        }
    }
}

/// Record of a pointer locked by a higher-precedence policy layer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyLock {
    pub pointer: String,
    pub locked_by: ConfigOrigin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overridden_layer: Option<ConfigLayer>,
}

/// Redacted view of a single resolved configuration entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigEntry {
    pub pointer: String,
    pub origin: ConfigOrigin,
    pub locked: bool,
    pub present: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown_value: Option<Value>,
}

/// Acknowledgment from a registered config owner for a specific monotonic revision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerAck {
    pub owner: String,
    pub revision: u64,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<ConfigDiagnostic>,
}

/// One parsed source contributing to a single config layer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerSourceValue {
    pub source: ConfigSource,
    pub value: Value,
}

/// Merged effective JSON value and ordered source contributions for a single layer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerApplied {
    pub value: Value,
    pub sources: Vec<LayerSourceValue>,
}

/// Read outcome for one layer: absent, valid, or unreadable (optionally holding the last valid value).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LayerRead {
    #[default]
    Absent,
    Read(LayerApplied),
    Unreadable {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        held: Option<LayerApplied>,
        diagnostic: ConfigDiagnostic,
    },
}

impl LayerRead {
    /// Returns the applied value currently active for this layer (live read or held prior value).
    pub fn applied(&self) -> Option<&LayerApplied> {
        match self {
            Self::Absent => None,
            Self::Read(applied) => Some(applied),
            Self::Unreadable { held, .. } => held.as_ref(),
        }
    }

    pub fn diagnostic(&self) -> Option<&ConfigDiagnostic> {
        match self {
            Self::Unreadable { diagnostic, .. } => Some(diagnostic),
            Self::Absent | Self::Read(_) => None,
        }
    }
}

/// Redacted configuration snapshot safe for serialization over `server.sock` and CLI output.
///
/// Raw unredacted values are never stored on `ConfigSnapshot`; every `ConfigEntry::shown_value`
/// is filtered through `ConfigDisplay` before construction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigSnapshot {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<ConfigOrigin>,
    pub trust: TrustStatus,
    #[serde(default)]
    pub entries: Vec<ConfigEntry>,
    pub owner: String,
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<ConfigDiagnostic>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub policy_locks: Vec<PolicyLock>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acks: Vec<OwnerAck>,
}

impl ConfigSnapshot {
    /// True when trust holds, no error diagnostics exist, and every recorded owner ACK matches `revision` with `ok`.
    pub fn is_healthy(&self) -> bool {
        self.trust.is_trusted()
            && !self.diagnostics.iter().any(|d| d.severity == DiagnosticSeverity::Error)
            && self.acks.iter().all(|ack| ack.ok && ack.revision == self.revision)
    }
}

/// Display allowlist rule for a JSON pointer pattern (`*` matches one segment).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayRule {
    Value,
    Present,
}

/// Pointer-pattern allowlist governing what of a config file may be shown in snapshots or diagnostics.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigDisplay {
    rules: BTreeMap<String, DisplayRule>,
}

impl ConfigDisplay {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn allow_value(mut self, pattern: impl Into<String>) -> Self {
        self.rules.insert(pattern.into(), DisplayRule::Value);
        self
    }

    pub fn allow_present(mut self, pattern: impl Into<String>) -> Self {
        self.rules.insert(pattern.into(), DisplayRule::Present);
        self
    }

    pub fn insert(&mut self, pattern: impl Into<String>, rule: DisplayRule) {
        self.rules.insert(pattern.into(), rule);
    }

    pub fn rules(&self) -> &BTreeMap<String, DisplayRule> {
        &self.rules
    }

    /// Default allowlist for `ultron-roam.json` / compatibility `pi.json`.
    ///
    /// Permits only known non-secret structural keys; arbitrary user keys, tokens, and credentials
    /// remain hidden unless explicitly declared.
    pub fn default_roam() -> Self {
        let mut display = Self::new();
        for pat in DEFAULT_VALUE_PATTERNS {
            display.insert(*pat, DisplayRule::Value);
        }
        for pat in DEFAULT_PRESENT_PATTERNS {
            display.insert(*pat, DisplayRule::Present);
        }
        display
    }

    /// Evaluates whether `pointer` may be shown as a value, presence-only, or hidden (`None`).
    pub fn rule_for(&self, pointer: &str) -> Option<DisplayRule> {
        let segments = crate::config::origin::segments_of(pointer);
        let mut best: Option<(usize, DisplayRule)> = None;
        for (pattern, &rule) in &self.rules {
            let pat_segments = crate::config::origin::segments_of(pattern);
            if !rule_covers(&pat_segments, &segments, rule) {
                continue;
            }
            let specificity = pat_segments.iter().filter(|s| s.as_str() != "*").count();
            if is_more_specific(best, specificity, rule) {
                best = Some((specificity, rule));
            }
        }
        best.map(|(_, rule)| rule)
    }

    /// Returns the redacted value for `pointer` according to this allowlist.
    pub fn redact_value(&self, pointer: &str, value: &Value) -> (bool, Option<Value>) {
        match self.rule_for(pointer) {
            Some(DisplayRule::Value) => (true, Some(value.clone())),
            Some(DisplayRule::Present) => (true, None),
            None => (false, None),
        }
    }

    /// Trims `pointer` back to the deepest prefix covered by this allowlist (or `"/"`), preventing
    /// secret key names from leaking through diagnostics.
    pub fn shown_pointer(&self, pointer: &str) -> String {
        let segments = crate::config::origin::segments_of(pointer);
        for len in (1..=segments.len()).rev() {
            let prefix = &segments[..len];
            let covered = self.rules.iter().any(|(pattern, &rule)| {
                let pat = crate::config::origin::segments_of(pattern);
                prefix_covered(&pat, prefix, rule)
            });
            if covered {
                return crate::config::origin::pointer_of(prefix);
            }
        }
        "/".to_owned()
    }
}

fn rule_covers(pat_segments: &[String], segments: &[String], rule: DisplayRule) -> bool {
    if pat_segments.len() == segments.len() {
        return pattern_matches(pat_segments, segments);
    }
    rule == DisplayRule::Value
        && pat_segments.len() < segments.len()
        && pattern_matches(pat_segments, &segments[..pat_segments.len()])
}

fn prefix_covered(pat: &[String], prefix: &[String], rule: DisplayRule) -> bool {
    if pat.len() >= prefix.len() {
        return pattern_matches(&pat[..prefix.len()], prefix);
    }
    rule == DisplayRule::Value && pattern_matches(pat, &prefix[..pat.len()])
}

fn is_more_specific(best: Option<(usize, DisplayRule)>, specificity: usize, rule: DisplayRule) -> bool {
    match best {
        None => true,
        Some((best_spec, best_rule)) => {
            specificity > best_spec
                || (specificity == best_spec && rule == DisplayRule::Value && best_rule != DisplayRule::Value)
        }
    }
}

fn pattern_matches(pattern: &[String], segments: &[String]) -> bool {
    pattern.len() == segments.len() && pattern.iter().zip(segments.iter()).all(|(p, s)| p == "*" || p == s)
}
