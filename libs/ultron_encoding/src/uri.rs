//! `encodeURIComponent`, `decodeURIComponent`, WHATWG percent-decode, and `application/x-www-form-urlencoded`.

const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

fn push_percent_encoded(output: &mut String, byte: u8) {
    output.push('%');
    output.push(HEX_UPPER[usize::from(byte >> 4)] as char);
    output.push(HEX_UPPER[usize::from(byte & 0x0f)] as char);
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn escaped_byte(bytes: &[u8], offset: usize) -> Option<u8> {
    let high = bytes.get(offset + 1).copied().and_then(hex_nibble)?;
    let low = bytes.get(offset + 2).copied().and_then(hex_nibble)?;
    Some((high << 4) | low)
}

/// `encodeURIComponent`: percent-encodes every UTF-8 byte outside `A-Za-z0-9-_.!~*'()`.
pub fn encode_component(text: &str) -> String {
    let mut output = String::with_capacity(text.len());

    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            output.push(byte as char);
        } else {
            push_percent_encoded(&mut output, byte);
        }
    }

    output
}

/// WHATWG percent-decode: `%XX` becomes its byte, malformed `%` passes through verbatim,
/// and invalid UTF-8 sequences are replaced with U+FFFD.
pub fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;

    while index < bytes.len() {
        if bytes[index] == b'%'
            && let Some(decoded) = escaped_byte(bytes, index)
        {
            output.push(decoded);
            index += 3;
            continue;
        }
        output.push(bytes[index]);
        index += 1;
    }

    String::from_utf8_lossy(&output).into_owned()
}

/// `decodeURIComponent`: returns `None` on malformed `%` escapes or invalid UTF-8.
pub fn decode_component(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;

    while index < bytes.len() {
        if bytes[index] == b'%' {
            output.push(escaped_byte(bytes, index)?);
            index += 3;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }

    String::from_utf8(output).ok()
}

fn encode_form_token(text: &str, output: &mut String) {
    for byte in text.bytes() {
        if byte == b' ' {
            output.push('+');
        } else if byte.is_ascii_alphanumeric() || matches!(byte, b'*' | b'-' | b'.' | b'_') {
            output.push(byte as char);
        } else {
            push_percent_encoded(output, byte);
        }
    }
}

fn decode_form_token(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;

    while index < bytes.len() {
        if bytes[index] == b'+' {
            output.push(b' ');
            index += 1;
            continue;
        }
        if bytes[index] == b'%'
            && let Some(decoded) = escaped_byte(bytes, index)
        {
            output.push(decoded);
            index += 3;
            continue;
        }
        output.push(bytes[index]);
        index += 1;
    }

    String::from_utf8_lossy(&output).into_owned()
}

/// Serializes key-value pairs using `application/x-www-form-urlencoded` rules.
pub fn encode_query_pairs<K, V>(pairs: &[(K, V)]) -> String
where
    K: AsRef<str>,
    V: AsRef<str>,
{
    let mut output = String::new();

    for (index, (key, value)) in pairs.iter().enumerate() {
        if index > 0 {
            output.push('&');
        }
        encode_form_token(key.as_ref(), &mut output);
        output.push('=');
        encode_form_token(value.as_ref(), &mut output);
    }

    output
}

/// Parses an `application/x-www-form-urlencoded` query string into decoded `(key, value)` pairs.
pub fn parse_query_pairs(query: &str) -> Vec<(String, String)> {
    let trimmed = query.strip_prefix('?').unwrap_or(query);
    let mut pairs = Vec::new();

    for segment in trimmed.split('&') {
        if segment.is_empty() {
            continue;
        }
        let (raw_key, raw_value) = segment.split_once('=').unwrap_or((segment, ""));
        pairs.push((decode_form_token(raw_key), decode_form_token(raw_value)));
    }

    pairs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn component_round_trips() {
        assert_eq!(encode_component("a b/c?d=é!'()*~"), "a%20b%2Fc%3Fd%3D%C3%A9!'()*~");
        assert_eq!(decode("a%20b%zz%2"), "a b%zz%2");
        assert_eq!(decode("%+1"), "%+1");
        assert_eq!(decode_component("a%20%C3%A9").as_deref(), Some("a é"));
        assert_eq!(decode_component("a%zz"), None);
        assert_eq!(decode_component("%C3"), None);
    }

    #[test]
    fn form_urlencoded_round_trips() {
        let encoded = encode_query_pairs(&[("client_id", "abc 123"), ("scope", "read+write/all")]);
        assert_eq!(encoded, "client_id=abc+123&scope=read%2Bwrite%2Fall");
        assert_eq!(
            parse_query_pairs(&encoded),
            vec![
                ("client_id".to_string(), "abc 123".to_string()),
                ("scope".to_string(), "read+write/all".to_string()),
            ]
        );
        assert_eq!(
            parse_query_pairs("?flag&&key=val"),
            vec![
                ("flag".to_string(), String::new()),
                ("key".to_string(), "val".to_string()),
            ]
        );
    }
}
