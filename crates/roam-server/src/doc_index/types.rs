use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;

pub const DEFAULT_MAX_DOC_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocScope {
    BuiltinTopic,
    BuiltinRecipe,
    PluginReadme,
    PluginTopic,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocSummary {
    pub id: String,
    pub scope: DocScope,
    pub title: String,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<String>,
    pub active: bool,
    pub bytes: u64,
    pub revision: String,
    pub oversized: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutlineHeading {
    pub key: String,
    pub level: u8,
    pub title: String,
    pub slug: String,
    pub line: usize,
    pub byte_offset: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocOutline {
    pub id: String,
    pub title: String,
    pub revision: String,
    pub headings: Vec<OutlineHeading>,
    pub total_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocReadResult {
    pub id: String,
    pub title: String,
    pub revision: String,
    pub content: String,
    pub bytes: usize,
    pub total_bytes: u64,
    pub truncated: bool,
    pub cache_hit: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocSectionResult {
    pub id: String,
    pub heading: OutlineHeading,
    pub revision: String,
    pub content: String,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginDocSource {
    pub plugin_id: String,
    pub title: String,
    pub description: String,
    pub root_dir: PathBuf,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum DocError {
    InvalidTopicPath {
        topic: String,
        reason: String,
    },
    NotFound {
        id: String,
    },
    MissingHeading {
        id: String,
        section: String,
        available: Vec<String>,
    },
    ExcessiveSize {
        id: String,
        bytes: u64,
        max_bytes: usize,
    },
    NonUtf8 {
        id: String,
    },
    Unreadable {
        id: String,
        detail: String,
    },
}

impl fmt::Display for DocError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTopicPath { topic, reason } => write!(f, "invalid doc topic `{topic}`: {reason}"),
            Self::NotFound { id } => write!(f, "doc not found: `{id}`"),
            Self::MissingHeading { id, section, .. } => {
                write!(f, "missing heading `{section}` in doc `{id}`")
            }
            Self::ExcessiveSize { id, bytes, max_bytes } => {
                write!(f, "doc `{id}` size {bytes} exceeds limit {max_bytes}")
            }
            Self::NonUtf8 { id } => write!(f, "doc `{id}` is not valid UTF-8"),
            Self::Unreadable { id, detail } => write!(f, "doc `{id}` unreadable: {detail}"),
        }
    }
}

impl std::error::Error for DocError {}
