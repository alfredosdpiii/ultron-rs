/// Stateful UTF-8 boundary decoder that buffers incomplete trailing multi-byte sequences
/// across arbitrary PTY read chunks so valid UTF-8 glyphs never corrupt at chunk boundaries.
#[derive(Debug, Default, Clone)]
pub struct Utf8ChunkDecoder {
    pending: Vec<u8>,
}

impl Utf8ChunkDecoder {
    pub fn push(&mut self, bytes: &[u8]) -> String {
        if bytes.is_empty() {
            return String::new();
        }
        self.pending.extend_from_slice(bytes);
        let mut out = String::new();
        loop {
            match std::str::from_utf8(&self.pending) {
                Ok(valid) => {
                    out.push_str(valid);
                    self.pending.clear();
                    break;
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if valid_up_to > 0
                        && let Ok(prefix) = std::str::from_utf8(&self.pending[..valid_up_to])
                    {
                        out.push_str(prefix);
                    }
                    match err.error_len() {
                        Some(bad_len) => {
                            out.push('\u{FFFD}');
                            self.pending.drain(..valid_up_to + bad_len);
                        }
                        None => {
                            self.pending.drain(..valid_up_to);
                            break;
                        }
                    }
                }
            }
        }
        out
    }

    pub fn flush(&mut self) -> String {
        if self.pending.is_empty() {
            return String::new();
        }
        let flushed = String::from_utf8_lossy(&self.pending).into_owned();
        self.pending.clear();
        flushed
    }
}

/// Advances past an ST-terminated (`ESC \`) or BEL-terminated (`0x07`) escape string.
pub fn skip_string_sequence(bytes: &[u8], start: usize, allow_bel: bool) -> usize {
    let mut i = start;
    while i < bytes.len() {
        if allow_bel && bytes[i] == 0x07 {
            return i + 1;
        }
        if bytes.get(i..i + 2) == Some(&[0x1b, b'\\']) {
            return i + 2;
        }
        i += 1;
    }
    bytes.len()
}

/// Parses one CSI sequence starting at `ESC [` and returns `(next_index, allowed)`.
pub fn parse_csi_escape(bytes: &[u8], start: usize) -> (usize, bool) {
    let tail = &bytes[start + 2..];
    let Some(rel) = tail.iter().position(|b| !(0x20..=0x3f).contains(b)) else {
        return (bytes.len(), false);
    };
    let final_byte = tail[rel];
    let keep = b"mABCDEFGHfJKST hl".contains(&final_byte) && final_byte != b' ';
    (start + 2 + rel + 1, keep)
}

/// Strips hostile escape/clipboard/query sequences while preserving safe SGR colors,
/// cursor movement, and printable UTF-8 text.
pub fn sanitize_terminal_output(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            i = match bytes.get(i + 1).copied() {
                None => bytes.len(),
                Some(b']') => skip_string_sequence(bytes, i + 2, true),
                Some(b'P' | b'X' | b'^' | b'_') => skip_string_sequence(bytes, i + 2, false),
                Some(b'[') => {
                    let (next_i, keep) = parse_csi_escape(bytes, i);
                    if keep && let Ok(seq) = std::str::from_utf8(&bytes[i..next_i]) {
                        out.push_str(seq);
                    }
                    next_i
                }
                Some(_) => i + 2,
            };
            continue;
        }
        let Some(c) = input[i..].chars().next() else {
            break;
        };
        let code = c as u32;
        if (code >= 0x20 && code != 0x7f) || matches!(c, '\n' | '\r' | '\t' | '\x08') {
            out.push(c);
        }
        i += c.len_utf8();
    }
    out
}
