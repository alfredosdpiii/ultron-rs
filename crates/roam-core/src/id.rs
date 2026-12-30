use serde::{Deserialize, Deserializer, Serialize};
use std::fmt;
use std::str::FromStr;

pub const MAX_ID_LEN: usize = 256;
pub const MAX_PLUGIN_ID_LEN: usize = 128;
pub const MAX_SAFE_JS_INT: u64 = (1u64 << 53) - 1;
pub const RESERVED_SEGMENTS: [&str; 3] = ["__proto__", "constructor", "prototype"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IdError {
    Empty,
    TooLong { len: usize, max: usize },
    InvalidChar { ch: char, index: usize },
    ReservedSegment { segment: String },
    InvalidPrefix { prefix: String },
    PathTraversal,
    NonAsciiControl { codepoint: u32, index: usize },
    InvalidFormat { expected: &'static str },
}

impl fmt::Display for IdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("identifier must not be empty"),
            Self::TooLong { len, max } => {
                write!(f, "identifier length {len} exceeds maximum {max}")
            }
            Self::InvalidChar { ch, index } => {
                write!(f, "invalid character {ch:?} at byte offset {index}")
            }
            Self::ReservedSegment { segment } => {
                write!(f, "identifier uses reserved segment {segment:?}")
            }
            Self::InvalidPrefix { prefix } => {
                write!(f, "identifier uses disallowed prefix {prefix:?}")
            }
            Self::PathTraversal => f.write_str("identifier contains path separator or traversal"),
            Self::NonAsciiControl { codepoint, index } => {
                write!(f, "control character U+{codepoint:04X} at byte offset {index}")
            }
            Self::InvalidFormat { expected } => {
                write!(f, "invalid identifier format; expected {expected}")
            }
        }
    }
}

impl std::error::Error for IdError {}

pub fn is_reserved_segment(segment: &str) -> bool {
    RESERVED_SEGMENTS.contains(&segment)
}

fn check_controls(raw: &str) -> Result<(), IdError> {
    if raw.is_empty() {
        return Err(IdError::Empty);
    }
    if let Some((index, ch)) = raw.char_indices().find(|&(_, c)| c.is_control()) {
        return Err(IdError::NonAsciiControl {
            codepoint: u32::from(ch),
            index,
        });
    }
    if raw.trim().is_empty() {
        return Err(IdError::Empty);
    }
    Ok(())
}

fn check_common_boundary(raw: &str, max_len: usize) -> Result<(), IdError> {
    check_controls(raw)?;
    if raw == "." || raw.contains("..") || raw.contains(['/', '\\']) {
        return Err(IdError::PathTraversal);
    }
    if let Some(segment) = raw.split(['.', ':']).find(|part| is_reserved_segment(part)) {
        return Err(IdError::ReservedSegment {
            segment: segment.to_owned(),
        });
    }
    if raw.len() > max_len {
        return Err(IdError::TooLong {
            len: raw.len(),
            max: max_len,
        });
    }
    Ok(())
}

fn is_kebab_part(part: &str) -> bool {
    let bytes = part.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    if !first.is_ascii_lowercase() || bytes.ends_with(b"-") {
        return false;
    }
    !bytes.windows(2).any(|w| w == b"--")
        && bytes[1..]
            .iter()
            .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn check_allowed_chars(raw: &str, allowed: impl Fn(char) -> bool) -> Result<(), IdError> {
    if let Some((index, ch)) = raw.char_indices().find(|&(_, c)| !allowed(c)) {
        return Err(IdError::InvalidChar { ch, index });
    }
    Ok(())
}

fn is_dotted_kebab_char(ch: char) -> bool {
    ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '-')
}

fn is_opaque_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-')
}

struct DottedKebabRule {
    max_len: usize,
    require_dot: bool,
    forbid_exact_pi: bool,
    forbid_mcp_prefix: bool,
    expected: &'static str,
}

fn validate_dotted_kebab(raw: &str, rule: &DottedKebabRule) -> Result<(), IdError> {
    check_common_boundary(raw, rule.max_len)?;
    check_allowed_chars(raw, is_dotted_kebab_char)?;
    if rule.forbid_exact_pi && raw == "pi" {
        return Err(IdError::InvalidPrefix {
            prefix: "pi".to_owned(),
        });
    }
    if rule.forbid_mcp_prefix && raw.split('.').next() == Some("mcp") {
        return Err(IdError::InvalidPrefix {
            prefix: "mcp".to_owned(),
        });
    }
    if (rule.require_dot && !raw.contains('.')) || !raw.split('.').all(is_kebab_part) {
        return Err(IdError::InvalidFormat {
            expected: rule.expected,
        });
    }
    Ok(())
}

fn validate_opaque_id(raw: &str) -> Result<(), IdError> {
    check_common_boundary(raw, MAX_ID_LEN)?;
    check_allowed_chars(raw, is_opaque_char)?;
    let starts_alnum = raw.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric);
    if !starts_alnum || raw.ends_with('.') {
        return Err(IdError::InvalidFormat {
            expected: "alphanumeric start with [A-Za-z0-9._-] body and no trailing dot",
        });
    }
    Ok(())
}

fn validate_pi_name(raw: &str) -> Result<(), IdError> {
    const RULE: DottedKebabRule = DottedKebabRule {
        max_len: MAX_ID_LEN,
        require_dot: false,
        forbid_exact_pi: false,
        forbid_mcp_prefix: false,
        expected: "dot-separated kebab-case segments starting with a lowercase letter",
    };
    validate_dotted_kebab(raw, &RULE)
}

fn validate_plugin_id(raw: &str) -> Result<(), IdError> {
    const RULE: DottedKebabRule = DottedKebabRule {
        max_len: MAX_PLUGIN_ID_LEN,
        require_dot: false,
        forbid_exact_pi: true,
        forbid_mcp_prefix: true,
        expected: "dot-separated kebab-case plugin name (max 128 bytes)",
    };
    validate_dotted_kebab(raw, &RULE)
}

fn validate_kind_id(raw: &str) -> Result<(), IdError> {
    const RULE: DottedKebabRule = DottedKebabRule {
        max_len: MAX_ID_LEN,
        require_dot: true,
        forbid_exact_pi: false,
        forbid_mcp_prefix: true,
        expected: "<namespace>.<short> dot-separated kebab-case kind id",
    };
    validate_dotted_kebab(raw, &RULE)
}

fn validate_principal_id(raw: &str) -> Result<(), IdError> {
    check_common_boundary(raw, MAX_ID_LEN)?;
    check_allowed_chars(raw, |ch| is_opaque_char(ch) || ch == ':')?;
    if raw == "server" {
        return Ok(());
    }
    let Some((prefix, rest)) = raw.split_once(':') else {
        return Err(IdError::InvalidFormat {
            expected: "server | person:<id> | worker:<session>",
        });
    };
    if prefix != "person" && prefix != "worker" {
        return Err(IdError::InvalidPrefix {
            prefix: prefix.to_owned(),
        });
    }
    if rest.is_empty() || rest.contains(':') {
        return Err(IdError::InvalidFormat {
            expected: "person:<id> or worker:<session>",
        });
    }
    validate_opaque_id(rest)
}

macro_rules! define_string_id {
    ($name:ident, $validator:ident) => {
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn as_str(&self) -> &str {
                &self.0
            }

            pub fn into_inner(self) -> String {
                self.0
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                self.as_str()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl TryFrom<String> for $name {
            type Error = IdError;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                $validator(&value)?;
                Ok(Self(value))
            }
        }

        impl TryFrom<&str> for $name {
            type Error = IdError;

            fn try_from(value: &str) -> Result<Self, Self::Error> {
                $validator(value)?;
                Ok(Self(value.to_owned()))
            }
        }

        impl FromStr for $name {
            type Err = IdError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Self::try_from(s)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let raw = String::deserialize(deserializer)?;
                Self::try_from(raw).map_err(serde::de::Error::custom)
            }
        }
    };
}

define_string_id!(PiName, validate_pi_name);
define_string_id!(PluginId, validate_plugin_id);
define_string_id!(KindId, validate_kind_id);
define_string_id!(PrincipalId, validate_principal_id);

define_string_id!(WorkspaceId, validate_opaque_id);
define_string_id!(ThingId, validate_opaque_id);
define_string_id!(SessionId, validate_opaque_id);
define_string_id!(ConversationId, validate_opaque_id);
define_string_id!(DocumentId, validate_opaque_id);
define_string_id!(TaskId, validate_opaque_id);
define_string_id!(SubmissionId, validate_opaque_id);
define_string_id!(MachineId, validate_opaque_id);
define_string_id!(TerminalId, validate_opaque_id);
define_string_id!(ForwardId, validate_opaque_id);
define_string_id!(SecretId, validate_opaque_id);
define_string_id!(WidgetId, validate_opaque_id);
define_string_id!(InviteId, validate_opaque_id);
define_string_id!(TokenId, validate_opaque_id);

macro_rules! define_u64_id {
    ($name:ident) => {
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
        #[serde(transparent)]
        pub struct $name(u64);

        impl $name {
            pub const ZERO: Self = Self(0);

            pub fn new(value: u64) -> Result<Self, IdError> {
                if value > MAX_SAFE_JS_INT {
                    return Err(IdError::InvalidFormat {
                        expected: "integer within JavaScript MAX_SAFE_INTEGER (2^53 - 1)",
                    });
                }
                Ok(Self(value))
            }

            pub const fn value(self) -> u64 {
                self.0
            }

            pub fn next(self) -> Result<Self, IdError> {
                Self::new(self.0.saturating_add(1))
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", self.0)
            }
        }

        impl TryFrom<u64> for $name {
            type Error = IdError;

            fn try_from(value: u64) -> Result<Self, Self::Error> {
                Self::new(value)
            }
        }

        impl FromStr for $name {
            type Err = IdError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                check_common_boundary(s, 20)?;
                let value = s.parse::<u64>().map_err(|_| IdError::InvalidFormat {
                    expected: "base-10 unsigned integer",
                })?;
                Self::new(value)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let raw = u64::deserialize(deserializer)?;
                Self::new(raw).map_err(serde::de::Error::custom)
            }
        }
    };
}

define_u64_id!(Revision);
define_u64_id!(Sequence);
