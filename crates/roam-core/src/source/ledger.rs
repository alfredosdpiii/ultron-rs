use crate::source::spec::{SourceKey, SourceKind};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub const SOURCE_LEDGER_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SourceState {
    Active,
    Staging,
    Failed { reason: String },
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginDiscoveryEntry {
    pub name: String,
    pub version: String,
    pub api_version: u32,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub relative_path: String,
    #[serde(default)]
    pub requires: Vec<String>,
    #[serde(default)]
    pub optional_requires: Vec<String>,
    #[serde(default)]
    pub always_on: bool,
    #[serde(default)]
    pub base_required: bool,
    #[serde(default = "default_true")]
    pub default_enabled: bool,
    #[serde(default)]
    pub permissions: Vec<String>,
}

const fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceRecord {
    pub key: SourceKey,
    pub kind: SourceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_copy_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_valid_copy_path: Option<PathBuf>,
    pub state: SourceState,
    #[serde(default)]
    pub plugins: Vec<PluginDiscoveryEntry>,
    #[serde(default)]
    pub switches: BTreeMap<String, bool>,
    #[serde(default)]
    pub updated_at_ms: u64,
    #[serde(default)]
    pub order: u64,
}

impl SourceRecord {
    /// Returns the currently usable immutable copy path (`active_copy_path` or preserved `last_valid_copy_path`).
    pub fn effective_copy_path(&self) -> Option<&PathBuf> {
        self.active_copy_path.as_ref().or(self.last_valid_copy_path.as_ref())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceLedgerSnapshot {
    pub schema_version: u32,
    pub next_order: u64,
    #[serde(default)]
    pub sources: BTreeMap<String, SourceRecord>,
    #[serde(default)]
    pub switches: BTreeMap<String, bool>,
}

impl Default for SourceLedgerSnapshot {
    fn default() -> Self {
        Self {
            schema_version: SOURCE_LEDGER_SCHEMA_VERSION,
            next_order: 1,
            sources: BTreeMap::new(),
            switches: BTreeMap::new(),
        }
    }
}
