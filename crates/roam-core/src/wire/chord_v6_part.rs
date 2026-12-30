use crate::wire::codec_error::{ChordErrorCode, ChordErrorReason, WireCodecError};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use std::io::{Read, Write};

pub const COMPRESS_ABOVE_BYTES: usize = 16 * 1024;
pub const DEFAULT_PART_WIRE_LIMIT: usize = 16 * 1024 * 1024;
pub const DEFAULT_PART_DECODED_LIMIT: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PartLimits {
    pub wire: usize,
    pub decoded: usize,
}

impl Default for PartLimits {
    fn default() -> Self {
        Self {
            wire: DEFAULT_PART_WIRE_LIMIT,
            decoded: DEFAULT_PART_DECODED_LIMIT,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WirePart {
    Plain(Vec<u8>),
    Deflated(Vec<u8>),
}

impl WirePart {
    pub fn plain_text(text: impl Into<String>) -> Self {
        Self::Plain(text.into().into_bytes())
    }

    pub fn from_json_value(value: &Value, compress: bool) -> Result<Self, WireCodecError> {
        let bytes = serde_json::to_vec(value).map_err(|err| {
            WireCodecError::invalid_args("invalid_json", format!("failed to serialize JSON part: {err}"))
        })?;
        if compress && bytes.len() > COMPRESS_ABOVE_BYTES {
            let deflated = deflate_raw(&bytes)?;
            if deflated.len() < bytes.len() {
                return Ok(Self::Deflated(deflated));
            }
        }
        Ok(Self::Plain(bytes))
    }

    pub fn wire_len(&self) -> usize {
        match self {
            Self::Plain(b) | Self::Deflated(b) => b.len(),
        }
    }

    pub fn is_deflated(&self) -> bool {
        matches!(self, Self::Deflated(_))
    }

    pub fn open_bytes(&self, limits: PartLimits) -> Result<Vec<u8>, WireCodecError> {
        if self.wire_len() > limits.wire {
            return Err(WireCodecError::too_large(
                "limit_exceeded",
                format!("part wire size {} exceeds limit {}", self.wire_len(), limits.wire),
            ));
        }
        match self {
            Self::Plain(bytes) => {
                if bytes.len() > limits.decoded {
                    return Err(WireCodecError::too_large(
                        "limit_exceeded",
                        format!("part decoded size {} exceeds limit {}", bytes.len(), limits.decoded),
                    ));
                }
                Ok(bytes.clone())
            }
            Self::Deflated(bytes) => inflate_raw_bounded(bytes, limits.decoded),
        }
    }

    pub fn open_json(&self, limits: PartLimits) -> Result<Value, WireCodecError> {
        let bytes = self.open_bytes(limits)?;
        let text = std::str::from_utf8(&bytes)
            .map_err(|err| WireCodecError::invalid_args("invalid_utf8", format!("part is not valid UTF-8: {err}")))?;
        serde_json::from_str(text)
            .map_err(|err| WireCodecError::invalid_args("invalid_json", format!("part is not valid JSON: {err}")))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "codec", rename_all = "snake_case")]
enum WirePartSerde {
    Plain {
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        base64: Option<String>,
    },
    Deflated {
        base64: String,
    },
}

impl Serialize for WirePart {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let repr = match self {
            Self::Plain(bytes) => match std::str::from_utf8(bytes) {
                Ok(text) => WirePartSerde::Plain {
                    text: Some(text.to_owned()),
                    base64: None,
                },
                Err(_) => WirePartSerde::Plain {
                    text: None,
                    base64: Some(BASE64_STANDARD.encode(bytes)),
                },
            },
            Self::Deflated(bytes) => WirePartSerde::Deflated {
                base64: BASE64_STANDARD.encode(bytes),
            },
        };
        repr.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for WirePart {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let repr = WirePartSerde::deserialize(deserializer)?;
        match repr {
            WirePartSerde::Plain {
                text: Some(t),
                base64: None,
            } => Ok(Self::Plain(t.into_bytes())),
            WirePartSerde::Plain {
                text: None,
                base64: Some(b64),
            } => BASE64_STANDARD
                .decode(b64)
                .map(Self::Plain)
                .map_err(serde::de::Error::custom),
            WirePartSerde::Plain { .. } => Err(serde::de::Error::custom(
                "plain wire part must set exactly one of 'text' or 'base64'",
            )),
            WirePartSerde::Deflated { base64 } => BASE64_STANDARD
                .decode(base64)
                .map(Self::Deflated)
                .map_err(serde::de::Error::custom),
        }
    }
}

pub fn deflate_raw(bytes: &[u8]) -> Result<Vec<u8>, WireCodecError> {
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::fast());
    encoder
        .write_all(bytes)
        .map_err(|err| WireCodecError::invalid_args("invalid_deflate", format!("deflate write failed: {err}")))?;
    encoder
        .finish()
        .map_err(|err| WireCodecError::invalid_args("invalid_deflate", format!("deflate finish failed: {err}")))
}

pub fn inflate_raw_bounded(bytes: &[u8], limit: usize) -> Result<Vec<u8>, WireCodecError> {
    let mut decoder = DeflateDecoder::new(bytes);
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let read = decoder
            .read(&mut buf)
            .map_err(|err| WireCodecError::invalid_args("invalid_deflate", format!("raw deflate corrupt: {err}")))?;
        if read == 0 {
            break;
        }
        if out.len().saturating_add(read) > limit {
            return Err(WireCodecError::too_large(
                "limit_exceeded",
                format!("inflated part exceeds decoded limit {limit}"),
            ));
        }
        out.extend_from_slice(&buf[..read]);
    }
    Ok(out)
}

pub fn validate_segment_refs(value: &Value, segment_count: usize) -> Result<(), WireCodecError> {
    match value {
        Value::Array(items) => items
            .iter()
            .try_for_each(|item| validate_segment_refs(item, segment_count)),
        Value::Object(map) => validate_object_segment_refs(map, segment_count),
        _ => Ok(()),
    }
}

fn validate_object_segment_refs(map: &Map<String, Value>, segment_count: usize) -> Result<(), WireCodecError> {
    if let Some(marker) = map.get("$bytes") {
        if map.len() != 1 {
            return Err(WireCodecError::new(
                ChordErrorCode::Invalid,
                Some(ChordErrorReason::Args),
                "malformed_segment_ref",
                "$bytes object must contain only the '$bytes' key",
            ));
        }
        let valid_idx = marker
            .as_u64()
            .and_then(|idx| usize::try_from(idx).ok())
            .is_some_and(|i| i < segment_count);
        if !valid_idx {
            return Err(WireCodecError::new(
                ChordErrorCode::Invalid,
                Some(ChordErrorReason::Args),
                "malformed_segment_ref",
                format!("$bytes index out of range for {segment_count} segment(s)"),
            ));
        }
        return Ok(());
    }
    map.values()
        .try_for_each(|child| validate_segment_refs(child, segment_count))
}
