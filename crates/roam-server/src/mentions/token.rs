//! Canonical opaque mention tokens and safe XML/display escaping.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use std::fmt;

pub const TOKEN_PREFIX: &str = "@[[m1:";
pub const TOKEN_SUFFIX: &str = "]]";
pub const MAX_LABEL_CHARS: usize = 160;
pub const MAX_TARGET_ID_CHARS: usize = 256;
pub const MAX_PLUGIN_KIND_CHARS: usize = 96;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MentionKind {
    Person,
    Agent,
    Thing,
    Path,
    Plugin(String),
}

impl MentionKind {
    pub fn as_wire(&self) -> String {
        match self {
            Self::Person => "person".to_owned(),
            Self::Agent => "agent".to_owned(),
            Self::Thing => "thing".to_owned(),
            Self::Path => "path".to_owned(),
            Self::Plugin(name) => format!("plugin:{name}"),
        }
    }

    pub fn parse_wire(raw: &str) -> Result<Self, MentionTokenError> {
        let trimmed = raw.trim();
        match trimmed {
            "person" => Ok(Self::Person),
            "agent" => Ok(Self::Agent),
            "thing" => Ok(Self::Thing),
            "path" => Ok(Self::Path),
            other => {
                let ns = other.strip_prefix("plugin:").unwrap_or(other);
                if !is_valid_plugin_kind(ns) {
                    return Err(MentionTokenError::InvalidKind(raw.to_owned()));
                }
                Ok(Self::Plugin(ns.to_owned()))
            }
        }
    }

    pub fn sort_priority(&self) -> u8 {
        match self {
            Self::Person => 0,
            Self::Agent => 1,
            Self::Thing => 2,
            Self::Path => 3,
            Self::Plugin(_) => 4,
        }
    }
}

impl Serialize for MentionKind {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.as_wire())
    }
}

impl<'de> Deserialize<'de> for MentionKind {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse_wire(&raw).map_err(serde::de::Error::custom)
    }
}

pub fn is_valid_plugin_kind(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > MAX_PLUGIN_KIND_CHARS {
        return false;
    }
    raw.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MentionTokenError {
    InvalidKind(String),
    EmptyTargetId,
    TargetIdTooLong,
    MalformedToken,
    InvalidEncoding,
}

impl fmt::Display for MentionTokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidKind(k) => write!(f, "invalid mention kind: {k}"),
            Self::EmptyTargetId => write!(f, "mention target_id cannot be empty"),
            Self::TargetIdTooLong => write!(f, "mention target_id exceeds {MAX_TARGET_ID_CHARS} characters"),
            Self::MalformedToken => write!(f, "malformed opaque mention token"),
            Self::InvalidEncoding => write!(f, "invalid base64url or JSON payload in mention token"),
        }
    }
}

impl std::error::Error for MentionTokenError {}

/// Canonical opaque mention reference carrying `(kind, target_id, display_label)`.
/// Two same-named targets stay unambiguously distinct by `target_id` across edits and send.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MentionRef {
    pub kind: MentionKind,
    pub target_id: String,
    pub display_label: String,
}

#[derive(Serialize, Deserialize)]
struct WirePayload {
    k: String,
    i: String,
    l: String,
}

impl MentionRef {
    pub fn new(
        kind: MentionKind,
        target_id: impl Into<String>,
        display_label: impl Into<String>,
    ) -> Result<Self, MentionTokenError> {
        let target_id = sanitize_target_id(&target_id.into())?;
        let display_label = sanitize_display_label(&display_label.into());
        Ok(Self {
            kind,
            target_id,
            display_label,
        })
    }

    pub fn encode_token(&self) -> Result<String, MentionTokenError> {
        let payload = WirePayload {
            k: self.kind.as_wire(),
            i: self.target_id.clone(),
            l: self.display_label.clone(),
        };
        let bytes = serde_json::to_vec(&payload).map_err(|_| MentionTokenError::InvalidEncoding)?;
        let encoded = URL_SAFE_NO_PAD.encode(bytes);
        Ok(format!("{TOKEN_PREFIX}{encoded}{TOKEN_SUFFIX}"))
    }

    pub fn decode_token(token: &str) -> Result<Self, MentionTokenError> {
        let body = token
            .strip_prefix(TOKEN_PREFIX)
            .and_then(|s| s.strip_suffix(TOKEN_SUFFIX))
            .ok_or(MentionTokenError::MalformedToken)?;
        let bytes = URL_SAFE_NO_PAD
            .decode(body)
            .map_err(|_| MentionTokenError::InvalidEncoding)?;
        let payload: WirePayload = serde_json::from_slice(&bytes).map_err(|_| MentionTokenError::InvalidEncoding)?;
        let kind = MentionKind::parse_wire(&payload.k)?;
        Self::new(kind, payload.i, payload.l)
    }
}

/// Extracts all valid opaque mention tokens from a draft string in appearance order,
/// returning `(cleaned_text_with_display_mentions, extracted_refs)`.
pub fn extract_mention_tokens(draft: &str) -> (String, Vec<MentionRef>) {
    let mut rendered = String::with_capacity(draft.len());
    let mut refs = Vec::new();
    let mut cursor = 0usize;

    while let Some(rel_start) = draft[cursor..].find(TOKEN_PREFIX) {
        let start = cursor + rel_start;
        rendered.push_str(&draft[cursor..start]);
        let after_prefix = start + TOKEN_PREFIX.len();
        if let Some(rel_end) = draft[after_prefix..].find(TOKEN_SUFFIX) {
            let end = after_prefix + rel_end + TOKEN_SUFFIX.len();
            let candidate = &draft[start..end];
            if let Ok(parsed) = MentionRef::decode_token(candidate) {
                rendered.push('@');
                rendered.push_str(&parsed.display_label);
                refs.push(parsed);
                cursor = end;
                continue;
            }
        }
        rendered.push_str(TOKEN_PREFIX);
        cursor = after_prefix;
    }
    rendered.push_str(&draft[cursor..]);
    (rendered, refs)
}

pub fn sanitize_target_id(raw: &str) -> Result<String, MentionTokenError> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control() && *c != '\u{202E}' && *c != '\u{202D}')
        .collect();
    if cleaned.is_empty() {
        return Err(MentionTokenError::EmptyTargetId);
    }
    if cleaned.chars().count() > MAX_TARGET_ID_CHARS {
        return Err(MentionTokenError::TargetIdTooLong);
    }
    Ok(cleaned)
}

/// Strips control/bidi-override characters, collapses whitespace/newlines, and neutralizes
/// HTML/script tags from untrusted plugin or user labels.
pub fn sanitize_display_label(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_LABEL_CHARS));
    let mut prev_space = false;
    let mut count = 0usize;

    for ch in raw.chars() {
        if count >= MAX_LABEL_CHARS {
            break;
        }
        if matches!(
            ch,
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}'
        ) {
            continue;
        }
        if ch.is_control() {
            if matches!(ch, '\n' | '\r' | '\t') && !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
                count += 1;
            }
            continue;
        }
        if ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
                count += 1;
            }
            continue;
        }
        prev_space = false;
        out.push(ch);
        count += 1;
    }

    let trimmed = out.trim();
    if trimmed.is_empty() {
        "unnamed".to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub fn escape_xml_attr(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

pub fn escape_xml_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c if c.is_control() && !matches!(c, '\n' | '\t') => {}
            c => out.push(c),
        }
    }
    out
}

pub fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> (&str, bool) {
    if input.len() <= max_bytes {
        return (input, false);
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    (&input[..end], true)
}
