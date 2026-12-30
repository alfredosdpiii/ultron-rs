use crate::id::MAX_SAFE_JS_INT;
use crate::wire::chord_v6::{FailedMember, PAYLOAD_PRESENT, PAYLOAD_SEGMENTS, WirePart};
use crate::wire::codec_error::WireCodecError;
use serde::Serialize;
use serde::de::DeserializeOwned;

pub(crate) const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";
pub(crate) type DecodedPayload = (Option<WirePart>, Option<Vec<Vec<u8>>>);

pub fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX_DIGITS[(b >> 4) as usize] as char);
        out.push(HEX_DIGITS[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn decode_hex(hex: &str) -> Result<Vec<u8>, WireCodecError> {
    let trimmed = hex.trim();
    if trimmed.len() % 2 != 0 {
        return Err(WireCodecError::invalid_args(
            "invalid_hex",
            "hex input must have even length",
        ));
    }
    let mut out = Vec::with_capacity(trimmed.len() / 2);
    for pair in trimmed.as_bytes().as_chunks::<2>().0 {
        let hi = decode_hex_nibble(pair[0])?;
        let lo = decode_hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

pub(crate) struct BinaryWriter {
    buf: Vec<u8>,
}

impl BinaryWriter {
    pub(crate) fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    pub(crate) fn push_byte(&mut self, byte: u8) {
        self.buf.push(byte);
    }

    pub(crate) fn write_list<T, F>(&mut self, items: &[T], mut f: F) -> Result<(), WireCodecError>
    where
        F: FnMut(&T, &mut Self) -> Result<(), WireCodecError>,
    {
        self.write_varint(items.len() as u64)?;
        for item in items {
            f(item, self)?;
        }
        Ok(())
    }

    pub(crate) fn write_varint(&mut self, mut value: u64) -> Result<(), WireCodecError> {
        if value > MAX_SAFE_JS_INT {
            return Err(WireCodecError::invalid_args(
                "malformed_varint",
                format!("varint {value} exceeds MAX_SAFE_JS_INT"),
            ));
        }
        while value >= 0x80 {
            self.buf.push(((value as u8) & 0x7f) | 0x80);
            value >>= 7;
        }
        self.buf.push(value as u8);
        Ok(())
    }

    pub(crate) fn write_str(&mut self, text: &str) -> Result<(), WireCodecError> {
        self.write_varint(text.len() as u64)?;
        self.buf.extend_from_slice(text.as_bytes());
        Ok(())
    }

    pub(crate) fn write_json<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), WireCodecError> {
        let bytes = serde_json::to_vec(value)
            .map_err(|err| WireCodecError::invalid_args("invalid_json", format!("JSON encode error: {err}")))?;
        self.write_varint(bytes.len() as u64)?;
        self.buf.extend_from_slice(&bytes);
        Ok(())
    }

    pub(crate) fn write_part(&mut self, part: &WirePart) -> Result<(), WireCodecError> {
        let (bytes, deflated_bit) = match part {
            WirePart::Plain(b) => (b.as_slice(), 0u64),
            WirePart::Deflated(b) => (b.as_slice(), 1u64),
        };
        let prefix = (bytes.len() as u64)
            .checked_mul(2)
            .and_then(|v| v.checked_add(deflated_bit))
            .ok_or_else(|| WireCodecError::too_large("limit_exceeded", "part length overflow"))?;
        self.write_varint(prefix)?;
        self.buf.extend_from_slice(bytes);
        Ok(())
    }

    pub(crate) fn write_payload(
        &mut self,
        part: Option<&WirePart>,
        segments: Option<&[Vec<u8>]>,
    ) -> Result<(), WireCodecError> {
        let Some(part) = part else {
            return self.write_varint(0);
        };
        let flags = if segments.is_some() {
            PAYLOAD_PRESENT | PAYLOAD_SEGMENTS
        } else {
            PAYLOAD_PRESENT
        };
        self.write_varint(flags)?;
        self.write_part(part)?;
        if let Some(segs) = segments {
            self.write_varint(segs.len() as u64)?;
            for seg in segs {
                self.write_varint(seg.len() as u64)?;
            }
            for seg in segs {
                self.buf.extend_from_slice(seg);
            }
        }
        Ok(())
    }

    pub(crate) fn write_indexes(&mut self, indexes: &[u64]) -> Result<(), WireCodecError> {
        self.write_varint(indexes.len() as u64)?;
        for &idx in indexes {
            self.write_varint(idx)?;
        }
        Ok(())
    }

    pub(crate) fn write_failed_entries(&mut self, failed: &[FailedMember]) -> Result<(), WireCodecError> {
        for item in failed {
            self.write_varint(item.member)?;
            self.write_json(&item.error)?;
        }
        Ok(())
    }

    pub(crate) fn write_hex_fixed(&mut self, hex: &str, byte_len: usize) -> Result<(), WireCodecError> {
        if hex.len() != byte_len * 2 {
            return Err(WireCodecError::invalid_args(
                "invalid_hex",
                format!("expected {byte_len} bytes of lowercase hex"),
            ));
        }
        for pair in hex.as_bytes().as_chunks::<2>().0 {
            let hi = decode_lower_hex_nibble(pair[0])?;
            let lo = decode_lower_hex_nibble(pair[1])?;
            self.buf.push((hi << 4) | lo);
        }
        Ok(())
    }

    pub(crate) fn write_uuid(&mut self, text: &str) -> Result<(), WireCodecError> {
        let mut digits = 0usize;
        let mut high = 0u8;
        for &b in text.as_bytes() {
            if b == b'-' {
                continue;
            }
            if digits >= 32 {
                return Err(WireCodecError::invalid_args(
                    "invalid_uuid",
                    "UUID has too many hex digits",
                ));
            }
            let nibble = decode_lower_hex_nibble(b)?;
            if digits % 2 == 0 {
                high = nibble;
            } else {
                self.buf.push((high << 4) | nibble);
            }
            digits += 1;
        }
        if digits != 32 {
            return Err(WireCodecError::invalid_args(
                "invalid_uuid",
                "UUID must have 32 hex digits",
            ));
        }
        Ok(())
    }
}

pub(crate) struct BinaryReader<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> BinaryReader<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    pub(crate) fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.offset)
    }

    pub(crate) fn read_byte(&mut self) -> Result<u8, WireCodecError> {
        let Some(&byte) = self.bytes.get(self.offset) else {
            return Err(truncated_err("unexpected end of Chord frame"));
        };
        self.offset += 1;
        Ok(byte)
    }

    pub(crate) fn read_varint(&mut self) -> Result<u64, WireCodecError> {
        let mut value: u64 = 0;
        let mut shift: u32 = 0;
        for step in 0..8 {
            let byte = self.read_byte()?;
            let shifted = u64::from(byte & 0x7f)
                .checked_shl(shift)
                .ok_or_else(|| WireCodecError::invalid_args("malformed_varint", "varint shift overflow"))?;
            value = value
                .checked_add(shifted)
                .filter(|&v| v <= MAX_SAFE_JS_INT)
                .ok_or_else(|| WireCodecError::invalid_args("malformed_varint", "varint exceeds MAX_SAFE_JS_INT"))?;
            if byte < 0x80 {
                return Ok(value);
            }
            if step == 7 {
                return Err(WireCodecError::invalid_args(
                    "malformed_varint",
                    "varint exceeds 8-byte limit",
                ));
            }
            shift += 7;
        }
        Err(WireCodecError::invalid_args(
            "malformed_varint",
            "varint exceeds 8-byte limit",
        ))
    }

    pub(crate) fn checked_count(&self, count: u64) -> Result<usize, WireCodecError> {
        usize::try_from(count)
            .ok()
            .filter(|&n| n <= self.remaining())
            .ok_or_else(|| truncated_err("list or slice length exceeds remaining bytes"))
    }

    pub(crate) fn read_count(&mut self) -> Result<usize, WireCodecError> {
        let raw = self.read_varint()?;
        self.checked_count(raw)
    }

    pub(crate) fn read_raw(&mut self, len: usize) -> Result<&'a [u8], WireCodecError> {
        if len > self.remaining() {
            return Err(truncated_err("slice exceeds remaining frame bytes"));
        }
        let start = self.offset;
        self.offset += len;
        Ok(&self.bytes[start..self.offset])
    }

    pub(crate) fn read_list<T, F>(&mut self, mut f: F) -> Result<Vec<T>, WireCodecError>
    where
        F: FnMut(&mut Self) -> Result<T, WireCodecError>,
    {
        let count = self.read_count()?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(f(self)?);
        }
        Ok(out)
    }

    pub(crate) fn read_string(&mut self) -> Result<String, WireCodecError> {
        let len = self.read_count()?;
        let slice = self.read_raw(len)?;
        std::str::from_utf8(slice)
            .map(str::to_owned)
            .map_err(|err| WireCodecError::invalid_args("invalid_utf8", format!("invalid UTF-8 string: {err}")))
    }

    pub(crate) fn read_json<T: DeserializeOwned>(&mut self) -> Result<T, WireCodecError> {
        let len = self.read_count()?;
        let slice = self.read_raw(len)?;
        let text = std::str::from_utf8(slice).map_err(|err| {
            WireCodecError::invalid_args("invalid_utf8", format!("invalid UTF-8 in JSON field: {err}"))
        })?;
        serde_json::from_str(text)
            .map_err(|err| WireCodecError::invalid_args("invalid_json", format!("invalid JSON field: {err}")))
    }

    pub(crate) fn read_part(&mut self) -> Result<WirePart, WireCodecError> {
        let prefix = self.read_varint()?;
        let len = self.checked_count(prefix / 2)?;
        let bytes = self.read_raw(len)?.to_vec();
        if (prefix & 1) == 1 {
            Ok(WirePart::Deflated(bytes))
        } else {
            Ok(WirePart::Plain(bytes))
        }
    }

    pub(crate) fn read_varint_list(&mut self) -> Result<Vec<u64>, WireCodecError> {
        self.read_list(Self::read_varint)
    }

    pub(crate) fn read_fingerprint(&mut self) -> Result<String, WireCodecError> {
        let raw = self.read_raw(8)?;
        Ok(encode_hex(raw))
    }

    pub(crate) fn read_uuid(&mut self) -> Result<String, WireCodecError> {
        let raw = self.read_raw(16)?;
        let mut out = String::with_capacity(36);
        for (i, &b) in raw.iter().enumerate() {
            if matches!(i, 4 | 6 | 8 | 10) {
                out.push('-');
            }
            out.push(HEX_DIGITS[(b >> 4) as usize] as char);
            out.push(HEX_DIGITS[(b & 0x0f) as usize] as char);
        }
        Ok(out)
    }

    pub(crate) fn read_payload(&mut self) -> Result<DecodedPayload, WireCodecError> {
        let flags = self.read_varint()?;
        if flags == 0 {
            return Ok((None, None));
        }
        if flags != PAYLOAD_PRESENT && flags != (PAYLOAD_PRESENT | PAYLOAD_SEGMENTS) {
            return Err(WireCodecError::invalid_args(
                "invalid_flags",
                format!("unknown payload flags {flags}"),
            ));
        }
        let part = self.read_part()?;
        if flags == PAYLOAD_PRESENT {
            return Ok((Some(part), None));
        }
        let lengths = self.read_varint_list()?;
        let mut segments = Vec::with_capacity(lengths.len());
        for raw_len in lengths {
            let len = self.checked_count(raw_len)?;
            segments.push(self.read_raw(len)?.to_vec());
        }
        Ok((Some(part), Some(segments)))
    }

    pub(crate) fn read_failed_entries(&mut self, count: usize) -> Result<Vec<FailedMember>, WireCodecError> {
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(FailedMember {
                member: self.read_varint()?,
                error: self.read_json()?,
            });
        }
        Ok(out)
    }

    pub(crate) fn expect_end(&self) -> Result<(), WireCodecError> {
        if self.offset != self.bytes.len() {
            return Err(WireCodecError::invalid_args(
                "trailing_bytes",
                format!("{} trailing byte(s) after Chord frame", self.bytes.len() - self.offset),
            ));
        }
        Ok(())
    }
}

fn truncated_err(msg: &str) -> WireCodecError {
    WireCodecError::invalid_args("truncated_frame", msg)
}

fn decode_lower_hex_nibble(byte: u8) -> Result<u8, WireCodecError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        _ => Err(WireCodecError::invalid_args(
            "invalid_hex",
            format!("invalid lowercase hex byte 0x{byte:02x}"),
        )),
    }
}

fn decode_hex_nibble(byte: u8) -> Result<u8, WireCodecError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(WireCodecError::invalid_args(
            "invalid_hex",
            format!("invalid hex character byte 0x{byte:02x}"),
        )),
    }
}
