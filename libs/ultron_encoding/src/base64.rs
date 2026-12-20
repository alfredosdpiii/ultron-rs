//! Standard and URL-safe Base64, WHATWG `atob`, and Node `Buffer.from(..., "base64")`.

use std::fmt;

const STANDARD_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL_SAFE_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Errors returned by strict Base64 decoders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Base64Error {
    InvalidLength(usize),
    InvalidByte { byte: u8, index: usize },
    InvalidPadding,
}

impl fmt::Display for Base64Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLength(len) => write!(formatter, "invalid base64 length {len}"),
            Self::InvalidByte { byte, index } => {
                write!(formatter, "invalid base64 byte 0x{byte:02x} at offset {index}")
            }
            Self::InvalidPadding => write!(formatter, "invalid base64 padding"),
        }
    }
}

impl std::error::Error for Base64Error {}

fn encode_with_alphabet(bytes: &[u8], alphabet: &[u8; 64], padded: bool) -> String {
    let capacity = bytes.len().div_ceil(3) * 4;
    let mut output = Vec::with_capacity(capacity);
    let mut index = 0;

    while index + 3 <= bytes.len() {
        let triple = (u32::from(bytes[index]) << 16)
            | (u32::from(bytes[index + 1]) << 8)
            | u32::from(bytes[index + 2]);
        output.push(alphabet[((triple >> 18) & 0x3f) as usize]);
        output.push(alphabet[((triple >> 12) & 0x3f) as usize]);
        output.push(alphabet[((triple >> 6) & 0x3f) as usize]);
        output.push(alphabet[(triple & 0x3f) as usize]);
        index += 3;
    }

    let remainder = bytes.len() - index;
    if remainder == 1 {
        let value = u32::from(bytes[index]);
        output.push(alphabet[((value >> 2) & 0x3f) as usize]);
        output.push(alphabet[((value << 4) & 0x3f) as usize]);
        if padded {
            output.push(b'=');
            output.push(b'=');
        }
    } else if remainder == 2 {
        let value = (u32::from(bytes[index]) << 8) | u32::from(bytes[index + 1]);
        output.push(alphabet[((value >> 10) & 0x3f) as usize]);
        output.push(alphabet[((value >> 4) & 0x3f) as usize]);
        output.push(alphabet[((value << 2) & 0x3f) as usize]);
        if padded {
            output.push(b'=');
        }
    }

    String::from_utf8(output).unwrap_or_default()
}

/// Encodes `bytes` as standard padded Base64 (`btoa` / `Buffer.toString("base64")`).
pub fn encode(bytes: impl AsRef<[u8]>) -> String {
    encode_with_alphabet(bytes.as_ref(), STANDARD_ALPHABET, true)
}

/// Encodes `bytes` as standard Base64 without `=` padding.
pub fn encode_no_pad(bytes: impl AsRef<[u8]>) -> String {
    encode_with_alphabet(bytes.as_ref(), STANDARD_ALPHABET, false)
}

/// Encodes `bytes` as URL-safe Base64 without padding (JWT segments, PKCE).
pub fn encode_url(bytes: impl AsRef<[u8]>) -> String {
    encode_with_alphabet(bytes.as_ref(), URL_SAFE_ALPHABET, false)
}

/// Encodes `bytes` as URL-safe Base64 with `=` padding.
pub fn encode_url_padded(bytes: impl AsRef<[u8]>) -> String {
    encode_with_alphabet(bytes.as_ref(), URL_SAFE_ALPHABET, true)
}

fn decode_standard_sextet(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn decode_url_sextet(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

fn decode_strict(
    input: &[u8],
    decoder: fn(u8) -> Option<u8>,
    require_padding: bool,
) -> Result<Vec<u8>, Base64Error> {
    if input.is_empty() {
        return Ok(Vec::new());
    }

    if require_padding && !input.len().is_multiple_of(4) {
        return Err(Base64Error::InvalidLength(input.len()));
    }

    let trimmed = if input.ends_with(b"==") {
        if !input.len().is_multiple_of(4) {
            return Err(Base64Error::InvalidPadding);
        }
        &input[..input.len() - 2]
    } else if input.ends_with(b"=") {
        if !input.len().is_multiple_of(4) {
            return Err(Base64Error::InvalidPadding);
        }
        &input[..input.len() - 1]
    } else {
        input
    };

    if trimmed.len() % 4 == 1 {
        return Err(Base64Error::InvalidLength(trimmed.len()));
    }

    let mut output = Vec::with_capacity(trimmed.len() * 3 / 4);
    let mut accumulator = 0u32;
    let mut bit_count = 0u8;

    for (index, &byte) in trimmed.iter().enumerate() {
        if byte == b'=' {
            return Err(Base64Error::InvalidPadding);
        }
        let sextet = decoder(byte).ok_or(Base64Error::InvalidByte { byte, index })?;
        accumulator = (accumulator << 6) | u32::from(sextet);
        bit_count += 6;
        if bit_count >= 8 {
            bit_count -= 8;
            output.push((accumulator >> bit_count) as u8);
            accumulator &= (1u32 << bit_count) - 1;
        }
    }

    // Strict RFC 4648 rejects non-zero trailing padding bits.
    if accumulator != 0 {
        return Err(Base64Error::InvalidPadding);
    }

    Ok(output)
}

/// Strictly decodes RFC 4648 standard Base64 with canonical padding.
pub fn decode_standard(text: &str) -> Result<Vec<u8>, Base64Error> {
    decode_strict(text.as_bytes(), decode_standard_sextet, true)
}

/// Decodes RFC 4648 URL-safe Base64 with optional canonical padding.
pub fn decode_url(text: &str) -> Result<Vec<u8>, Base64Error> {
    decode_strict(text.as_bytes(), decode_url_sextet, false)
}

/// WHATWG forgiving-base64 `atob`: ignores ASCII whitespace, allows optional padding on
/// multiples of 4, permits non-zero trailing bits, and rejects non-standard bytes.
pub fn atob(text: &str) -> Option<Vec<u8>> {
    if !text.is_ascii() {
        return None;
    }

    let mut cleaned: Vec<u8> = text
        .bytes()
        .filter(|byte| !matches!(byte, b'\t' | b'\n' | b'\x0c' | b'\r' | b' '))
        .collect();

    if cleaned.len().is_multiple_of(4) {
        if cleaned.ends_with(b"==") {
            cleaned.truncate(cleaned.len() - 2);
        } else if cleaned.ends_with(b"=") {
            cleaned.truncate(cleaned.len() - 1);
        }
    }

    if cleaned.len() % 4 == 1 {
        return None;
    }

    let mut output = Vec::with_capacity(cleaned.len() * 3 / 4);
    let mut accumulator = 0u32;
    let mut bit_count = 0u8;

    for byte in cleaned {
        let sextet = decode_standard_sextet(byte)?;
        accumulator = (accumulator << 6) | u32::from(sextet);
        bit_count += 6;
        if bit_count >= 8 {
            bit_count -= 8;
            output.push((accumulator >> bit_count) as u8);
            accumulator &= (1u32 << bit_count) - 1;
        }
    }

    Some(output)
}

/// Node's lenient `Buffer.from(text, "base64")`: accepts both alphabets, skips unknown
/// characters, stops at the first `=`, and drops leftover bits.
pub fn buffer_from(text: &str) -> Vec<u8> {
    let mut output = Vec::with_capacity(text.len() * 3 / 4);
    let mut accumulator = 0u32;
    let mut bit_count = 0u8;

    for byte in text.bytes() {
        let sextet = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => continue,
        };
        accumulator = (accumulator << 6) | u32::from(sextet);
        bit_count += 6;
        if bit_count >= 8 {
            bit_count -= 8;
            output.push((accumulator >> bit_count) as u8);
            accumulator &= (1u32 << bit_count) - 1;
        }
    }

    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_standard_and_url_safe() {
        assert_eq!(encode(b""), "");
        assert_eq!(encode(b"f"), "Zg==");
        assert_eq!(encode(b"fo"), "Zm8=");
        assert_eq!(encode(b"foo"), "Zm9v");
        assert_eq!(encode(b"\xff\xfe\xfd\xfc"), "//79/A==");
        assert_eq!(encode("ü😀".as_bytes()), "w7zwn5iA");

        assert_eq!(encode_url([0xfb, 0xff]), "-_8");
        assert_eq!(encode_url(b"f"), "Zg");
        assert_eq!(encode_url(br#"{"alg":"RS256"}"#), "eyJhbGciOiJSUzI1NiJ9");
        assert_eq!(encode_url_padded(b"f"), "Zg==");
    }

    #[test]
    fn strict_decoders_validate() {
        assert_eq!(decode_standard("Zm9v").unwrap(), b"foo");
        assert_eq!(decode_standard("Zg==").unwrap(), b"f");
        assert_eq!(decode_standard("Zh=="), Err(Base64Error::InvalidPadding));
        assert_eq!(decode_standard("Zg"), Err(Base64Error::InvalidLength(2)));

        assert_eq!(decode_url("-_8").unwrap(), [0xfb, 0xff]);
        assert_eq!(decode_url("Zg==").unwrap(), b"f");
        assert_eq!(decode_url("Zg="), Err(Base64Error::InvalidPadding));
    }

    #[test]
    fn atob_and_buffer_from_compat() {
        let payload = concat!(
            "eyJodHRwczovL2FwaS5vcGVuYWkuY29tL2F1dGgiOnsi",
            "Y2hhdGdwdF9hY2NvdW50X2lkIjoiYWNjdF8xMjMifX0"
        );
        let expected = br#"{"https://api.openai.com/auth":{"chatgpt_account_id":"acct_123"}}"#;
        assert_eq!(atob(payload).as_deref(), Some(&expected[..]));
        assert_eq!(atob(&format!("{payload}=")).as_deref(), Some(&expected[..]));
        assert_eq!(atob(&format!("{payload}==")), None);
        assert_eq!(atob(" Zm9v\n\tYg ==").as_deref(), Some(&b"foob"[..]));
        assert_eq!(atob("Zh==").as_deref(), Some(&b"f"[..]));
        assert_eq!(atob("Zg="), None);
        assert_eq!(atob("Z"), None);
        assert_eq!(atob("Zg==Zg=="), None);
        assert_eq!(atob("Zm9v\u{a0}"), None);
        assert_eq!(atob("Zm9v\u{b}"), None);

        assert_eq!(buffer_from("Zm9v\r\n"), b"foo");
        assert_eq!(buffer_from("Zm*9v!"), b"foo");
        assert_eq!(buffer_from("Zg==Zm9v"), b"f");
        assert_eq!(buffer_from("-_8"), [0xfb, 0xff]);
        assert_eq!(buffer_from("+/8"), [0xfb, 0xff]);
        assert_eq!(buffer_from("Zm9"), b"fo");
        assert_eq!(buffer_from("Z"), b"");
    }
}
