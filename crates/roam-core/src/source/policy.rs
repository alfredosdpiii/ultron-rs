use crate::plugin::BASE_REQUIRED;
use crate::source::ledger::PluginDiscoveryEntry;
use crate::source::spec::{SourceKey, SourceKind};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicePluginPolicy {
    #[serde(default)]
    pub allow_sources: Vec<String>,
    #[serde(default = "default_true")]
    pub allow_folder_sources: bool,
    #[serde(default)]
    pub denied_plugins: BTreeSet<String>,
    #[serde(default)]
    pub always_on: BTreeSet<String>,
    #[serde(default)]
    pub base_required: BTreeSet<String>,
}

const fn default_true() -> bool {
    true
}

impl Default for DevicePluginPolicy {
    fn default() -> Self {
        Self::default_with_base()
    }
}

impl DevicePluginPolicy {
    pub fn default_with_base() -> Self {
        let base_required = BASE_REQUIRED.iter().map(|(name, _)| (*name).to_owned()).collect();
        Self {
            allow_sources: Vec::new(),
            allow_folder_sources: true,
            denied_plugins: BTreeSet::new(),
            always_on: BTreeSet::new(),
            base_required,
        }
    }

    pub fn is_required_on(&self, plugin_name: &str, entry: Option<&PluginDiscoveryEntry>) -> bool {
        self.always_on.contains(plugin_name)
            || self.base_required.contains(plugin_name)
            || entry.is_some_and(|e| e.always_on || e.base_required)
    }

    pub fn admits_source(&self, kind: &SourceKind, key: &SourceKey) -> Result<(), String> {
        if matches!(kind, SourceKind::Folder { .. }) && !self.allow_folder_sources {
            return Err("device policy forbids folder plugin sources".to_owned());
        }
        if self.allow_sources.is_empty() || self.allow_sources.iter().any(|p| matches_source_pattern(p, kind, key)) {
            return Ok(());
        }
        Err(format!("source `{key}` is not admitted by device allowSources policy"))
    }

    pub fn admits_plugin(&self, plugin_name: &str) -> Result<(), String> {
        if self.denied_plugins.contains(plugin_name) {
            return Err(format!("plugin `{plugin_name}` is denied by device policy"));
        }
        Ok(())
    }

    pub fn apply_switch(
        &self,
        known_plugins: &BTreeMap<String, PluginDiscoveryEntry>,
        current_switches: &BTreeMap<String, bool>,
        target: &str,
        enable: bool,
        only: bool,
    ) -> Result<BTreeMap<String, bool>, SwitchRefusal> {
        let Some(entry) = known_plugins.get(target) else {
            return Err(SwitchRefusal::UnknownPlugin(target.to_owned()));
        };
        if only && !enable {
            return Err(SwitchRefusal::InvalidOnlyWithOff);
        }
        if !enable && self.is_required_on(target, Some(entry)) {
            return Err(SwitchRefusal::RequiredPluginCannotBeDisabled {
                plugin: target.to_owned(),
            });
        }
        if enable && self.denied_plugins.contains(target) {
            return Err(SwitchRefusal::DeniedByPolicy {
                plugin: target.to_owned(),
            });
        }
        if only {
            return self.apply_only_switch(known_plugins, current_switches, target);
        }
        let mut next = current_switches.clone();
        next.insert(target.to_owned(), enable);
        Ok(next)
    }

    fn apply_only_switch(
        &self,
        known_plugins: &BTreeMap<String, PluginDiscoveryEntry>,
        current_switches: &BTreeMap<String, bool>,
        target: &str,
    ) -> Result<BTreeMap<String, bool>, SwitchRefusal> {
        let blocked: Vec<String> = known_plugins
            .iter()
            .filter(|(name, entry)| name.as_str() != target && self.is_required_on(name, Some(entry)))
            .map(|(name, _)| name.clone())
            .collect();
        if !blocked.is_empty() {
            return Err(SwitchRefusal::OnlyWouldDisableRequired {
                target: target.to_owned(),
                required: blocked,
            });
        }
        let mut next = current_switches.clone();
        for name in known_plugins.keys() {
            next.insert(name.clone(), name == target);
        }
        Ok(next)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum SwitchRefusal {
    UnknownPlugin(String),
    InvalidOnlyWithOff,
    RequiredPluginCannotBeDisabled { plugin: String },
    DeniedByPolicy { plugin: String },
    OnlyWouldDisableRequired { target: String, required: Vec<String> },
}

impl fmt::Display for SwitchRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownPlugin(p) => write!(f, "unknown plugin `{p}`"),
            Self::InvalidOnlyWithOff => f.write_str("`--only` is only valid with `plugin on`"),
            Self::RequiredPluginCannotBeDisabled { plugin } => {
                write!(
                    f,
                    "refused: plugin `{plugin}` is required (always_on/base_required) and cannot be disabled"
                )
            }
            Self::DeniedByPolicy { plugin } => write!(f, "refused: plugin `{plugin}` is denied by device policy"),
            Self::OnlyWouldDisableRequired { target, required } => write!(
                f,
                "refused: `--only {target}` would disable required plugin(s): {}",
                required.join(", ")
            ),
        }
    }
}

impl std::error::Error for SwitchRefusal {}

pub fn matches_source_pattern(pattern: &str, kind: &SourceKind, key: &SourceKey) -> bool {
    let pat = pattern.trim();
    if pat == "*" || wildcard_match(pat, key.as_str()) {
        return true;
    }
    match kind {
        SourceKind::Npm { package, .. } => pat.strip_prefix("npm:").is_some_and(|p| wildcard_match(p, package)),
        SourceKind::Git { url, .. } => pat.strip_prefix("git:").is_some_and(|p| wildcard_match(p, url)),
        SourceKind::Folder { path } => pat
            .strip_prefix("folder:")
            .is_some_and(|p| wildcard_match(p, &path.to_string_lossy())),
    }
}

pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_idx, mut match_idx) = (None, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(si) = star_idx {
            pi = si + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}
