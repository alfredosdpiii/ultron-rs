//! Small JavaScript runtime semantics the ported providers depend on: `TextDecoder` streaming
//! UTF-8 decoding and the Latin-1 binary string of `atob`. (`atob` / `btoa`, `trim` and V8's
//! `JSON.parse` messages live in `jsrt::base64`, `jsrt::string` and `jsrt::json::parse`.)

/// `new TextDecoder()` used with `{ stream: true }`: invalid sequences become U+FFFD, while an
/// incomplete sequence at the end of a chunk waits for the next one.
#[derive(Debug, Default)]
pub struct Utf8Stream {
    pending: Vec<u8>,
}

impl Utf8Stream {
    pub fn push(&mut self, bytes: &[u8]) -> String {
        self.pending.extend_from_slice(bytes);
        let mut out = String::new();
        let mut rest: &[u8] = &self.pending;

        loop {
            let Err(error) = std::str::from_utf8(rest) else {
                out.push_str(std::str::from_utf8(rest).unwrap_or_default());
                rest = &[];
                break;
            };

            let (valid, after) = rest.split_at(error.valid_up_to());
            out.push_str(std::str::from_utf8(valid).unwrap_or_default());
            let Some(invalid_len) = error.error_len() else {
                rest = after;
                break;
            };
            out.push('\u{FFFD}');
            rest = &after[invalid_len..];
        }

        self.pending = rest.to_vec();
        out
    }

    /// `decoder.decode()`: flush what is left, lossily.
    pub fn finish(&mut self) -> String {
        let out = String::from_utf8_lossy(&self.pending).into_owned();
        self.pending.clear();
        out
    }
}

/// The Latin-1 "binary string" `atob` returns, as JavaScript sees it.
pub fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&byte| byte as char).collect()
}

/// `/first.?second/i`: `first`, at most one character, then `second`, case-insensitively.
pub fn loose_match(text: &str, first: &str, second: &str) -> bool {
    let lower: Vec<char> = text.to_lowercase().chars().collect();
    let first_chars: Vec<char> = first.chars().collect();
    let second_chars: Vec<char> = second.chars().collect();

    let matches_at = |offset: usize, pattern: &[char]| {
        lower.get(offset..offset + pattern.len()) == Some(pattern)
    };

    (0..lower.len()).any(|offset| {
        let after_first = offset + first_chars.len();
        matches_at(offset, &first_chars)
            && (matches_at(after_first, &second_chars)
                || matches_at(after_first + 1, &second_chars))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_stream_split_and_invalid() {
        let mut stream = Utf8Stream::default();
        let crab = "🦀".as_bytes();
        assert_eq!(stream.push(&crab[..2]), "");
        assert_eq!(stream.push(&crab[2..]), "🦀");
        assert_eq!(stream.push(&[0xff, b'a']), "\u{FFFD}a");
        assert_eq!(stream.push(&[0xe2, 0x82]), "");
        assert_eq!(stream.finish(), "\u{FFFD}");
    }

    #[test]
    fn latin1_and_loose_match_work() {
        assert_eq!(latin1(&[0x41, 0xff]), "A\u{00ff}");
        assert!(loose_match("Rate-Limit exceeded", "rate", "limit"));
        assert!(loose_match("ratelimit", "rate", "limit"));
        assert!(!loose_match("rate  limit", "rate", "limit"));
    }
}
