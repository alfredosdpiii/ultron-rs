//! Hexadecimal encoding and strict decoding.

use std::fmt;

const LOWER_DIGITS: &[u8; 16] = b"0123456789abcdef";
const UPPER_DIGITS: &[u8; 16] = b"0123456789ABCDEF";

/// Errors returned by [`decode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HexError {
    OddLength(usize),
    InvalidByte { byte: u8, index: usize },
}

impl fmt::Display for HexError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OddLength(len) => write!(formatter, "hex string has odd length {len}"),
            Self::InvalidByte { byte, index } => {
                write!(formatter, "invalid hex byte 0x{byte:02x} at offset {index}")
            }
        }
    }
}

impl std::error::Error for HexError {}

fn encode_with_table(bytes: &[u8], table: &[u8; 16]) -> String {
    let mut output = Vec::with_capacity(bytes.len() * 2);

    for &byte in bytes {
        output.push(table[usize::from(byte >> 4)]);
        output.push(table[usize::from(byte & 0x0f)]);
    }

    // Table entries are strictly ASCII hex digits, so UTF-8 validation always succeeds.
    String::from_utf8(output).unwrap_or_default()
}

/// Encodes `bytes` as lowercase hex (`Buffer.toString("hex")`).
pub fn encode(bytes: &[u8]) -> String {
    encode_with_table(bytes, LOWER_DIGITS)
}

/// Encodes `bytes` as uppercase hex.
pub fn encode_upper(bytes: &[u8]) -> String {
    encode_with_table(bytes, UPPER_DIGITS)
}

fn nibble_from_ascii(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Decodes an even-length ASCII hex string into raw bytes.
pub fn decode(text: &str) -> Result<Vec<u8>, HexError> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return Err(HexError::OddLength(bytes.len()));
    }

    let mut decoded = Vec::with_capacity(bytes.len() / 2);
    let mut index = 0;

    while index < bytes.len() {
        let high = nibble_from_ascii(bytes[index]).ok_or(HexError::InvalidByte {
            byte: bytes[index],
            index,
        })?;
        let low = nibble_from_ascii(bytes[index + 1]).ok_or(HexError::InvalidByte {
            byte: bytes[index + 1],
            index: index + 1,
        })?;
        decoded.push((high << 4) | low);
        index += 2;
    }

    Ok(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_pads_and_preserves_case() {
        assert_eq!(encode(&[0x00, 0x0a, 0xff, 0xab]), "000affab");
        assert_eq!(encode_upper(&[0x00, 0x0a, 0xff, 0xab]), "000AFFAB");
        assert_eq!(encode(&[]), "");
    }

    #[test]
    fn decode_validates_input() {
        assert_eq!(decode("000aFFab").unwrap(), vec![0x00, 0x0a, 0xff, 0xab]);
        assert_eq!(decode("").unwrap(), Vec::<u8>::new());
        assert_eq!(decode("abc"), Err(HexError::OddLength(3)));
        assert_eq!(decode("0g"), Err(HexError::InvalidByte { byte: b'g', index: 1 }));
    }
}
