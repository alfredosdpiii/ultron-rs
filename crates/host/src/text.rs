//! Output text handling shared by the blocking bash and shell jobs, ported from utils/ansi.ts
//! (`stripAnsi`), utils/shell.ts (`sanitizeBinaryOutput`), core/tools/truncate.ts (`truncateTail`),
//! and the streaming TextDecoder.

const ESC: char = '\u{1b}';
const CSI: char = '\u{9b}';

/// Streaming UTF-8 decoder with WHATWG replacement (one U+FFFD per maximal invalid subpart).
#[derive(Default)]
pub struct Decoder {
    pending: Vec<u8>,
}

impl Decoder {
    pub fn decode(&mut self, data: &[u8], stream: bool) -> String {
        self.pending.extend_from_slice(data);
        let bytes = std::mem::take(&mut self.pending);
        let mut out = String::new();
        let mut rest = &bytes[..];

        loop {
            let Err(error) = std::str::from_utf8(rest) else {
                out.push_str(std::str::from_utf8(rest).unwrap_or_default());
                break;
            };
            let (valid, after) = rest.split_at(error.valid_up_to());
            out.push_str(std::str::from_utf8(valid).unwrap_or_default());
            if let Some(len) = error.error_len() {
                out.push('\u{fffd}');
                rest = &after[len..];
                continue;
            }
            if stream {
                self.pending = after.to_vec();
            } else {
                out.push('\u{fffd}');
            }
            break;
        }
        out
    }
}

/// Chunk text as both TS paths write it: `sanitizeBinaryOutput(stripAnsi(text)).replace(/\r/g, "")`.
pub fn clean(text: &str) -> String {
    strip_ansi(text)
        .chars()
        .filter(|&ch| {
            let code = ch as u32;
            let is_ctrl = code <= 0x1f && !matches!(code, 0x09 | 0x0a);
            let is_interlinear = (0xfff9..=0xfffb).contains(&code);
            !(is_ctrl || is_interlinear)
        })
        .collect()
}

pub fn strip_ansi(text: &str) -> String {
    if !text.contains(ESC) && !text.contains(CSI) {
        return text.to_owned();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;

    while index < chars.len() {
        match osc_end(&chars, index).or_else(|| csi_end(&chars, index)) {
            Some(end) => index = end,
            None => {
                out.push(chars[index]);
                index += 1;
            }
        }
    }
    out
}

/// `\u001B\][\s\S]*?(?:\u0007|\u001B\\|\u009C)`
fn osc_end(chars: &[char], start: usize) -> Option<usize> {
    if chars.get(start) != Some(&ESC) || chars.get(start + 1) != Some(&']') {
        return None;
    }
    let mut cursor = start + 2;
    while cursor < chars.len() {
        match chars[cursor] {
            '\u{7}' | '\u{9c}' => return Some(cursor + 1),
            ESC if chars.get(cursor + 1) == Some(&'\\') => return Some(cursor + 2),
            _ => cursor += 1,
        }
    }
    None
}

/// `[\u001B\u009B][[\]()#;?]*(?:\d{1,4}(?:[;:]\d{0,4})*)?[\dA-PR-TZcf-nq-uy=><~]`, with regex backtracking.
fn csi_end(chars: &[char], start: usize) -> Option<usize> {
    if !matches!(chars.get(start), Some(&ESC) | Some(&CSI)) {
        return None;
    }
    let body = start + 1;
    let mut most = 0;
    while chars.get(body + most).is_some_and(|ch| "[]()#;?".contains(*ch)) {
        most += 1;
    }
    for intermediates in (0..=most).rev() {
        let param_start = body + intermediates;
        let mut ends = Vec::new();
        param_ends(chars, param_start, &mut ends);
        ends.push(param_start);
        for end in ends {
            if chars.get(end).is_some_and(|&ch| is_final(ch)) {
                return Some(end + 1);
            }
        }
    }
    None
}

fn digits(chars: &[char], at: usize, max: usize) -> usize {
    let mut count = 0;
    while count < max && chars.get(at + count).is_some_and(char::is_ascii_digit) {
        count += 1;
    }
    count
}

/// End positions of `\d{1,4}(?:[;:]\d{0,4})*` at `pos`, greedy first.
fn param_ends(chars: &[char], pos: usize, ends: &mut Vec<usize>) {
    for count in (1..=digits(chars, pos, 4)).rev() {
        separators(chars, pos + count, ends);
    }
}

fn separators(chars: &[char], at: usize, ends: &mut Vec<usize>) {
    if chars.get(at).is_some_and(|&ch| ch == ';' || ch == ':') {
        for count in (0..=digits(chars, at + 1, 4)).rev() {
            separators(chars, at + 1 + count, ends);
        }
    }
    ends.push(at);
}

fn is_final(ch: char) -> bool {
    ch.is_ascii_digit()
        || ('A'..='P').contains(&ch)
        || ('R'..='T').contains(&ch)
        || ch == 'Z'
        || ch == 'c'
        || ('f'..='n').contains(&ch)
        || ('q'..='u').contains(&ch)
        || matches!(ch, 'y' | '=' | '>' | '<' | '~')
}

pub const DEFAULT_MAX_BYTES: usize = 50 * 1024;
pub const DEFAULT_MAX_LINES: usize = 2000;

/// Keeps the last lines that fit within default limits, else the end of the last line; `None` when it fits.
pub fn truncate_tail(content: &str) -> Option<String> {
    let mut lines: Vec<&str> = if content.is_empty() {
        Vec::new()
    } else {
        content.split('\n').collect()
    };
    if content.ends_with('\n') {
        lines.pop();
    }
    if lines.len() <= DEFAULT_MAX_LINES && content.len() <= DEFAULT_MAX_BYTES {
        return None;
    }

    let mut kept: Vec<String> = Vec::new();
    let mut bytes = 0;
    for line in lines.iter().rev() {
        if kept.len() >= DEFAULT_MAX_LINES {
            break;
        }
        let size = line.len() + usize::from(!kept.is_empty());
        if bytes + size > DEFAULT_MAX_BYTES {
            if kept.is_empty() {
                kept.push(tail_bytes(line, DEFAULT_MAX_BYTES).to_owned());
            }
            break;
        }
        kept.push((*line).to_owned());
        bytes += size;
    }

    kept.reverse();
    Some(kept.join("\n"))
}

/// The last `max` bytes of `text`, starting at a character boundary.
pub fn tail_bytes(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}
