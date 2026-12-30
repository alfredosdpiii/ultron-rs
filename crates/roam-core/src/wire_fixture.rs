use crate::id::{
    ConversationId, DocumentId, ForwardId, IdError, InviteId, KindId, MAX_SAFE_JS_INT, MachineId, PiName, PluginId,
    PrincipalId, Revision, SecretId, Sequence, SessionId, SubmissionId, TaskId, TerminalId, ThingId, TokenId, WidgetId,
    WorkspaceId, is_reserved_segment,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use std::fmt;

pub const CHORD_PROTOCOL_VERSION: u32 = 6;
pub const DURABLE_FORMAT_VERSION: u32 = 1;
pub const ROAM_API_VERSION: u32 = 1;
pub const DEFAULT_MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
pub const DEFAULT_MAX_NESTING_DEPTH: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameLimits {
    pub max_frame_bytes: usize,
    pub max_nesting_depth: usize,
}

impl Default for FrameLimits {
    fn default() -> Self {
        Self {
            max_frame_bytes: DEFAULT_MAX_FRAME_BYTES,
            max_nesting_depth: DEFAULT_MAX_NESTING_DEPTH,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireTag {
    ServerDeclaration,
    ChordHello,
    ChordHold,
    ChordFollow,
    ChordRelease,
    ChordBound,
    ChordState,
    ChordPresence,
    ChordEvent,
    ChordCall,
    ChordResult,
    ChordError,
    ChordRefusal,
    DurableCommit,
    DurableRecord,
}

impl WireTag {
    pub fn parse_tag(raw: &str) -> Result<Self, WireValidationError> {
        match raw {
            "server_declaration" => Ok(Self::ServerDeclaration),
            "chord_hello" => Ok(Self::ChordHello),
            "chord_hold" => Ok(Self::ChordHold),
            "chord_follow" => Ok(Self::ChordFollow),
            "chord_release" => Ok(Self::ChordRelease),
            "chord_bound" => Ok(Self::ChordBound),
            "chord_state" => Ok(Self::ChordState),
            "chord_presence" => Ok(Self::ChordPresence),
            "chord_event" => Ok(Self::ChordEvent),
            "chord_call" => Ok(Self::ChordCall),
            "chord_result" => Ok(Self::ChordResult),
            "chord_error" => Ok(Self::ChordError),
            "chord_refusal" => Ok(Self::ChordRefusal),
            "durable_commit" => Ok(Self::DurableCommit),
            "durable_record" => Ok(Self::DurableRecord),
            other => Err(WireValidationError::UnknownTag(other.to_owned())),
        }
    }

    pub const fn expected_version(self) -> u32 {
        match self {
            Self::ServerDeclaration => ROAM_API_VERSION,
            Self::DurableCommit | Self::DurableRecord => DURABLE_FORMAT_VERSION,
            Self::ChordHello
            | Self::ChordHold
            | Self::ChordFollow
            | Self::ChordRelease
            | Self::ChordBound
            | Self::ChordState
            | Self::ChordPresence
            | Self::ChordEvent
            | Self::ChordCall
            | Self::ChordResult
            | Self::ChordError
            | Self::ChordRefusal => CHORD_PROTOCOL_VERSION,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldState<'a> {
    Missing,
    Null,
    Present(&'a Value),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum NullableField<T> {
    #[default]
    Missing,
    Null,
    Value(T),
}

impl<T> NullableField<T> {
    pub const fn is_missing(&self) -> bool {
        matches!(self, Self::Missing)
    }
}

impl<T: Serialize> Serialize for NullableField<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Missing | Self::Null => serializer.serialize_none(),
            Self::Value(v) => v.serialize(serializer),
        }
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for NullableField<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match Option::<T>::deserialize(deserializer)? {
            None => Ok(Self::Null),
            Some(v) => Ok(Self::Value(v)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WireValidationError {
    EmptyFrame,
    FrameTooLarge {
        len: usize,
        max: usize,
    },
    InvalidJson(String),
    NotAnObject,
    MissingField(&'static str),
    InvalidFieldType {
        field: &'static str,
        expected: &'static str,
    },
    UnknownTag(String),
    UnsupportedVersion {
        tag: WireTag,
        version: u32,
        expected: u32,
    },
    MalformedLength {
        declared: u64,
        actual: usize,
    },
    ReservedSegment {
        path: String,
        segment: String,
    },
    NestingTooDeep {
        depth: usize,
        max: usize,
    },
    InvalidId {
        field: String,
        source: IdError,
    },
    InvalidTimestamp {
        path: String,
        detail: String,
    },
    InvalidBase64 {
        path: String,
        detail: String,
    },
}

impl fmt::Display for WireValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyFrame => f.write_str("wire frame is empty"),
            Self::FrameTooLarge { len, max } => {
                write!(f, "wire frame size {len} exceeds maximum {max}")
            }
            Self::InvalidJson(msg) => write!(f, "invalid wire JSON: {msg}"),
            Self::NotAnObject => f.write_str("wire envelope must be a JSON object"),
            Self::MissingField(field) => write!(f, "missing required wire field {field:?}"),
            Self::InvalidFieldType { field, expected } => {
                write!(f, "wire field {field:?} must be {expected}")
            }
            Self::UnknownTag(tag) => write!(f, "unknown wire tag {tag:?}"),
            Self::UnsupportedVersion { tag, version, expected } => write!(
                f,
                "unsupported wire version {version} for {tag:?} (expected {expected})"
            ),
            Self::MalformedLength { declared, actual } => write!(
                f,
                "declared frame_length {declared} does not match payload byte length {actual}"
            ),
            Self::ReservedSegment { path, segment } => {
                write!(f, "reserved segment {segment:?} at {path}")
            }
            Self::NestingTooDeep { depth, max } => {
                write!(f, "payload nesting depth {depth} exceeds maximum {max}")
            }
            Self::InvalidId { field, source } => {
                write!(f, "invalid id in field {field:?}: {source}")
            }
            Self::InvalidTimestamp { path, detail } => {
                write!(f, "invalid timestamp at {path}: {detail}")
            }
            Self::InvalidBase64 { path, detail } => {
                write!(f, "invalid base64 at {path}: {detail}")
            }
        }
    }
}

impl std::error::Error for WireValidationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidId { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvelopeIds {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pi_name: Option<PiName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<WorkspaceId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thing_id: Option<ThingId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind_id: Option<KindId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<PluginId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal_id: Option<PrincipalId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<ConversationId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document_id: Option<DocumentId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<TaskId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission_id: Option<SubmissionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<MachineId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_id: Option<TerminalId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward_id: Option<ForwardId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_id: Option<SecretId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub widget_id: Option<WidgetId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_id: Option<InviteId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_id: Option<TokenId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<Revision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequence: Option<Sequence>,
}

impl EnvelopeIds {
    pub fn parse_map(map: &Map<String, Value>) -> Result<Self, WireValidationError> {
        if let Some(key) = map.keys().find(|k| is_reserved_segment(k)) {
            return Err(WireValidationError::ReservedSegment {
                path: format!("ids.{key}"),
                segment: key.clone(),
            });
        }
        serde_json::from_value::<Self>(Value::Object(map.clone())).map_err(|err| WireValidationError::InvalidId {
            field: "ids".to_owned(),
            source: IdError::InvalidFormat {
                expected: classify_id_parse_error(&err.to_string()),
            },
        })
    }
}

fn classify_id_parse_error(msg: &str) -> &'static str {
    if msg.contains("disallowed prefix") {
        "allowed prefix"
    } else if msg.contains("reserved segment") {
        "non-reserved segment"
    } else if msg.contains("path separator") {
        "identifier without path traversal"
    } else if msg.contains("control character") {
        "identifier without control characters"
    } else {
        "valid branded identifier"
    }
}

fn parse_version_for_tag(obj: &Map<String, Value>, tag: WireTag) -> Result<u32, WireValidationError> {
    let raw = obj
        .get("version")
        .ok_or(WireValidationError::MissingField("version"))?
        .as_u64()
        .ok_or(WireValidationError::InvalidFieldType {
            field: "version",
            expected: "non-negative integer",
        })?;
    let expected = tag.expected_version();
    let version = u32::try_from(raw).unwrap_or(u32::MAX);
    if version != expected {
        return Err(WireValidationError::UnsupportedVersion { tag, version, expected });
    }
    Ok(version)
}

fn verify_declared_length(
    payload_val: &Value,
    frame_length: &NullableField<u64>,
    limits: FrameLimits,
) -> Result<(), WireValidationError> {
    let NullableField::Value(declared) = *frame_length else {
        return Ok(());
    };
    let actual = serde_json::to_vec(payload_val)
        .map_err(|err| WireValidationError::InvalidJson(err.to_string()))?
        .len();
    if declared != actual as u64 {
        return Err(WireValidationError::MalformedLength { declared, actual });
    }
    if actual > limits.max_frame_bytes {
        return Err(WireValidationError::FrameTooLarge {
            len: actual,
            max: limits.max_frame_bytes,
        });
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RawWireEnvelope {
    pub version: u32,
    pub tag: WireTag,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_commit: Option<String>,
    #[serde(skip_serializing_if = "NullableField::is_missing")]
    pub frame_length: NullableField<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ids: Option<EnvelopeIds>,
    pub payload: Map<String, Value>,
}

impl RawWireEnvelope {
    pub fn field_state(&self, key: &str) -> FieldState<'_> {
        match self.payload.get(key) {
            None => FieldState::Missing,
            Some(Value::Null) => FieldState::Null,
            Some(value) => FieldState::Present(value),
        }
    }

    pub fn parse_and_validate(raw: &[u8], limits: FrameLimits) -> Result<Self, WireValidationError> {
        if raw.is_empty() {
            return Err(WireValidationError::EmptyFrame);
        }
        if raw.len() > limits.max_frame_bytes {
            return Err(WireValidationError::FrameTooLarge {
                len: raw.len(),
                max: limits.max_frame_bytes,
            });
        }
        let root: Value =
            serde_json::from_slice(raw).map_err(|err| WireValidationError::InvalidJson(err.to_string()))?;
        let obj = root.as_object().ok_or(WireValidationError::NotAnObject)?;
        if let Some(key) = obj.keys().find(|k| is_reserved_segment(k)) {
            return Err(WireValidationError::ReservedSegment {
                path: key.clone(),
                segment: key.clone(),
            });
        }
        Self::from_object(obj, limits)
    }

    pub fn from_object(obj: &Map<String, Value>, limits: FrameLimits) -> Result<Self, WireValidationError> {
        let tag = WireTag::parse_tag(
            obj.get("tag")
                .ok_or(WireValidationError::MissingField("tag"))?
                .as_str()
                .ok_or(WireValidationError::InvalidFieldType {
                    field: "tag",
                    expected: "string",
                })?,
        )?;
        let frame_length = match obj.get("frame_length") {
            None => NullableField::Missing,
            Some(Value::Null) => NullableField::Null,
            Some(val) => val
                .as_u64()
                .map(NullableField::Value)
                .ok_or(WireValidationError::InvalidFieldType {
                    field: "frame_length",
                    expected: "non-negative integer or null",
                })?,
        };
        let payload_val = obj.get("payload").ok_or(WireValidationError::MissingField("payload"))?;
        verify_declared_length(payload_val, &frame_length, limits)?;
        validate_json_tree(payload_val, "payload", 0, limits.max_nesting_depth)?;
        Ok(Self {
            version: parse_version_for_tag(obj, tag)?,
            tag,
            source_commit: match obj.get("source_commit") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => Some(s.clone()),
                Some(_) => {
                    return Err(WireValidationError::InvalidFieldType {
                        field: "source_commit",
                        expected: "string",
                    });
                }
            },
            frame_length,
            ids: match obj.get("ids") {
                None | Some(Value::Null) => None,
                Some(Value::Object(map)) => Some(EnvelopeIds::parse_map(map)?),
                Some(_) => {
                    return Err(WireValidationError::InvalidFieldType {
                        field: "ids",
                        expected: "object",
                    });
                }
            },
            payload: payload_val
                .as_object()
                .ok_or(WireValidationError::InvalidFieldType {
                    field: "payload",
                    expected: "object",
                })?
                .clone(),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ValidatedEnvelope {
    envelope: RawWireEnvelope,
}

impl ValidatedEnvelope {
    pub fn envelope(&self) -> &RawWireEnvelope {
        &self.envelope
    }

    pub fn into_envelope(self) -> RawWireEnvelope {
        self.envelope
    }
}

pub fn validate_raw_frame(raw: &[u8], limits: FrameLimits) -> Result<ValidatedEnvelope, WireValidationError> {
    let envelope = RawWireEnvelope::parse_and_validate(raw, limits)?;
    Ok(ValidatedEnvelope { envelope })
}

pub fn validate_before_dispatch<S, E, F>(
    raw: &[u8],
    limits: FrameLimits,
    state: &mut S,
    dispatch: F,
) -> Result<E, WireValidationError>
where
    F: FnOnce(&ValidatedEnvelope, &mut S) -> E,
{
    let validated = validate_raw_frame(raw, limits)?;
    Ok(dispatch(&validated, state))
}

pub fn validate_json_tree(
    value: &Value,
    path: &str,
    depth: usize,
    max_depth: usize,
) -> Result<(), WireValidationError> {
    if depth > max_depth {
        return Err(WireValidationError::NestingTooDeep { depth, max: max_depth });
    }
    match value {
        Value::Object(map) => validate_json_object(map, path, depth, max_depth),
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                validate_json_tree(item, &format!("{path}[{idx}]"), depth + 1, max_depth)?;
            }
            Ok(())
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => Ok(()),
    }
}

fn validate_json_object(
    map: &Map<String, Value>,
    path: &str,
    depth: usize,
    max_depth: usize,
) -> Result<(), WireValidationError> {
    if map.get("encoding").and_then(Value::as_str) == Some("base64")
        && let Some(data) = map.get("data").and_then(Value::as_str)
    {
        decode_base64_strict(data).map_err(|detail| WireValidationError::InvalidBase64 {
            path: format!("{path}.data"),
            detail,
        })?;
    }
    for (key, child) in map {
        if is_reserved_segment(key) {
            return Err(WireValidationError::ReservedSegment {
                path: format!("{path}.{key}"),
                segment: key.clone(),
            });
        }
        let child_path = format!("{path}.{key}");
        validate_named_field(key, child, &child_path)?;
        validate_json_tree(child, &child_path, depth + 1, max_depth)?;
    }
    Ok(())
}

fn validate_named_field(key: &str, child: &Value, child_path: &str) -> Result<(), WireValidationError> {
    if child.is_null() {
        return Ok(());
    }
    match key {
        "at" | "startedAt" | "joinedAt" | "timestampMs" => validate_epoch_ms(child, child_path),
        "isoDate" => validate_iso_utc_date(child, child_path),
        "ops" => validate_delta_ops(child, child_path),
        _ => Ok(()),
    }
}

fn validate_delta_ops(ops_val: &Value, path: &str) -> Result<(), WireValidationError> {
    let Some(ops) = ops_val.as_array() else {
        return Ok(());
    };
    for (idx, op) in ops.iter().enumerate() {
        let Some(parts) = op.as_array() else {
            continue;
        };
        let path_slot = match parts.first().and_then(Value::as_str) {
            Some("#") => parts.get(2),
            Some("s" | "d" | "p" | "m" | "t") => parts.get(1),
            _ => None,
        };
        if let Some(Value::Array(segments)) = path_slot
            && let Some((seg_idx, text)) = segments
                .iter()
                .enumerate()
                .filter_map(|(i, v)| v.as_str().map(|s| (i, s)))
                .find(|&(_, s)| is_reserved_segment(s))
        {
            return Err(WireValidationError::ReservedSegment {
                path: format!("{path}[{idx}].path[{seg_idx}]"),
                segment: text.to_owned(),
            });
        }
    }
    Ok(())
}

fn validate_epoch_ms(value: &Value, path: &str) -> Result<(), WireValidationError> {
    let Some(ms) = value.as_u64() else {
        return Err(WireValidationError::InvalidTimestamp {
            path: path.to_owned(),
            detail: "expected non-negative integer epoch milliseconds".to_owned(),
        });
    };
    if ms > MAX_SAFE_JS_INT {
        return Err(WireValidationError::InvalidTimestamp {
            path: path.to_owned(),
            detail: "epoch milliseconds exceeds MAX_SAFE_INTEGER".to_owned(),
        });
    }
    Ok(())
}

fn matches_pattern(bytes: &[u8], pattern: &[u8]) -> bool {
    bytes.len() == pattern.len()
        && bytes.iter().zip(pattern).all(|(&b, &p)| match p {
            b'd' => b.is_ascii_digit(),
            lit => b == lit,
        })
}

fn validate_iso_utc_date(value: &Value, path: &str) -> Result<(), WireValidationError> {
    let Some(text) = value.as_str() else {
        return Err(WireValidationError::InvalidTimestamp {
            path: path.to_owned(),
            detail: "expected ISO-8601 UTC string".to_owned(),
        });
    };
    let bytes = text.as_bytes();
    let ok = matches_pattern(bytes, b"dddd-dd-ddTdd:dd:ddZ") || matches_pattern(bytes, b"dddd-dd-ddTdd:dd:dd.dddZ");
    if !ok {
        return Err(WireValidationError::InvalidTimestamp {
            path: path.to_owned(),
            detail: "expected YYYY-MM-DDTHH:MM:SS[.sss]Z".to_owned(),
        });
    }
    Ok(())
}

fn decode_b64_chunk(chunk: &[u8; 4], is_last: bool, out: &mut Vec<u8>) -> Result<(), String> {
    let a = b64_val(chunk[0])?;
    let b = b64_val(chunk[1])?;
    if chunk[2] == b'=' {
        if !is_last || chunk[3] != b'=' {
            return Err("misplaced base64 padding".to_owned());
        }
        if b & 0x0f != 0 {
            return Err("non-canonical trailing base64 bits".to_owned());
        }
        out.push((a << 2) | (b >> 4));
        return Ok(());
    }
    let c = b64_val(chunk[2])?;
    if chunk[3] == b'=' {
        if !is_last {
            return Err("misplaced base64 padding".to_owned());
        }
        if c & 0x03 != 0 {
            return Err("non-canonical trailing base64 bits".to_owned());
        }
        out.push((a << 2) | (b >> 4));
        out.push((b << 4) | (c >> 2));
        return Ok(());
    }
    let d = b64_val(chunk[3])?;
    out.push((a << 2) | (b >> 4));
    out.push((b << 4) | (c >> 2));
    out.push((c << 6) | d);
    Ok(())
}

pub fn decode_base64_strict(input: &str) -> Result<Vec<u8>, String> {
    let bytes = input.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return Err(format!("base64 length {} is not a multiple of 4", bytes.len()));
    }
    let (chunks, remainder) = bytes.as_chunks::<4>();
    if !remainder.is_empty() {
        return Err(format!("base64 length {} is not a multiple of 4", bytes.len()));
    }
    let mut out = Vec::with_capacity(chunks.len() * 3);
    let last_idx = chunks.len().saturating_sub(1);
    for (idx, chunk) in chunks.iter().enumerate() {
        decode_b64_chunk(chunk, idx == last_idx, &mut out)?;
    }
    Ok(out)
}

fn b64_val(byte: u8) -> Result<u8, String> {
    match byte {
        b'A'..=b'Z' => Ok(byte - b'A'),
        b'a'..=b'z' => Ok(byte - b'a' + 26),
        b'0'..=b'9' => Ok(byte - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(format!("invalid base64 byte 0x{byte:02x}")),
    }
}
