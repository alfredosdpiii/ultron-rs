//! Raw-deflate compression and bounded part opening matching `packages/chord/src/link/part.ts` (`d5c6ac06`).

use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use roam_core::wire::{COMPRESS_ABOVE_BYTES, ChordErrorCode, ChordErrorReason, PartLimits, WireCodecError, WirePart};
use serde_json::Value;
use std::io::{Read, Write};

/// Outcome of inflating a raw-deflate part with a strict decoded byte cap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inflated {
    Bytes(Vec<u8>),
    TooLarge,
    Corrupt(String),
}

/// Synchronous compressor matching upstream `Compression` (`deflateRawSync` level 1 / bounded `inflateRawSync`).
pub trait Compression: Send + Sync {
    fn deflate_raw(&self, bytes: &[u8]) -> Result<Vec<u8>, WireCodecError>;
    fn inflate_raw(&self, bytes: &[u8], max_output_bytes: usize) -> Inflated;
}

/// Level-1 raw-deflate compressor using `flate2` with streaming decoded-size enforcement.
#[derive(Clone, Copy, Debug, Default)]
pub struct RawDeflateCompression;

impl Compression for RawDeflateCompression {
    fn deflate_raw(&self, bytes: &[u8]) -> Result<Vec<u8>, WireCodecError> {
        let mut encoder = DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder
            .write_all(bytes)
            .map_err(|err| WireCodecError::invalid_args("invalid_deflate", format!("deflate write failed: {err}")))?;
        encoder
            .finish()
            .map_err(|err| WireCodecError::invalid_args("invalid_deflate", format!("deflate finish failed: {err}")))
    }

    fn inflate_raw(&self, bytes: &[u8], max_output_bytes: usize) -> Inflated {
        let mut decoder = DeflateDecoder::new(bytes);
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match decoder.read(&mut buf) {
                Ok(0) => {
                    if decoder.total_in() == 0 && !bytes.is_empty() {
                        return Inflated::Corrupt("raw deflate stream produced no input progress".to_owned());
                    }
                    return Inflated::Bytes(out);
                }
                Ok(n) => {
                    if out.len().saturating_add(n) > max_output_bytes {
                        return Inflated::TooLarge;
                    }
                    out.extend_from_slice(&buf[..n]);
                }
                Err(err) => return Inflated::Corrupt(err.to_string()),
            }
        }
    }
}

/// Build a [`WirePart`] from JSON text, compressing with raw deflate only when `compression` is enabled,
/// UTF-8 length exceeds [`COMPRESS_ABOVE_BYTES`], and compression actually shrinks the payload.
pub fn origin_part_text(json: &str, compression: Option<&dyn Compression>) -> Result<WirePart, WireCodecError> {
    let bytes = json.as_bytes();
    if let Some(comp) = compression
        && bytes.len() > COMPRESS_ABOVE_BYTES
    {
        let deflated = comp.deflate_raw(bytes)?;
        if deflated.len() < bytes.len() {
            return Ok(WirePart::Deflated(deflated));
        }
    }
    Ok(WirePart::Plain(bytes.to_vec()))
}

/// Serialize a JSON [`Value`] into a [`WirePart`] applying [`origin_part_text`] compression rules.
pub fn origin_part_value(value: &Value, compression: Option<&dyn Compression>) -> Result<WirePart, WireCodecError> {
    let json = serde_json::to_string(value)
        .map_err(|err| WireCodecError::invalid_args("invalid_json", format!("failed to serialize JSON part: {err}")))?;
    origin_part_text(&json, compression)
}

/// Enforce wire + decoded limits and inflate a [`WirePart`] to raw bytes using `compression`.
pub fn open_part_bytes(
    part: &WirePart,
    limits: PartLimits,
    compression: &dyn Compression,
) -> Result<Vec<u8>, WireCodecError> {
    if part.wire_len() > limits.wire {
        return Err(WireCodecError::too_large(
            "limit_exceeded",
            format!("part wire size {} exceeds limit {}", part.wire_len(), limits.wire),
        ));
    }
    match part {
        WirePart::Plain(bytes) => {
            if bytes.len() > limits.decoded {
                return Err(WireCodecError::too_large(
                    "limit_exceeded",
                    format!("part decoded size {} exceeds limit {}", bytes.len(), limits.decoded),
                ));
            }
            Ok(bytes.clone())
        }
        WirePart::Deflated(bytes) => match compression.inflate_raw(bytes, limits.decoded) {
            Inflated::Bytes(decoded) => Ok(decoded),
            Inflated::TooLarge => Err(WireCodecError::too_large(
                "limit_exceeded",
                format!("inflated part exceeds decoded limit {}", limits.decoded),
            )),
            Inflated::Corrupt(reason) => Err(WireCodecError::new(
                ChordErrorCode::Invalid,
                Some(ChordErrorReason::Args),
                "invalid_deflate",
                format!("raw deflate corrupt: {reason}"),
            )),
        },
    }
}

/// Open and parse a [`WirePart`] into JSON while enforcing `limits`.
pub fn open_part_json(
    part: &WirePart,
    limits: PartLimits,
    compression: &dyn Compression,
) -> Result<Value, WireCodecError> {
    let bytes = open_part_bytes(part, limits, compression)?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|err| WireCodecError::invalid_args("invalid_utf8", format!("part is not valid UTF-8: {err}")))?;
    serde_json::from_str(text)
        .map_err(|err| WireCodecError::invalid_args("invalid_json", format!("part is not valid JSON: {err}")))
}
