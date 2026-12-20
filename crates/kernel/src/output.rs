//! Bounded output: per-cell stream limits, raw fd 1/fd 2 capture, orphan output, and stderr tail.
//! Lengths are JavaScript string lengths (UTF-16 code units); cuts never split a character.

use std::collections::VecDeque;

use jsrt::utf16;

/// Maximum wire bytes per protocol frame (including JSON overhead).
pub(crate) const MAX_FRAME_BYTES: usize = 1024 * 1024;
/// Maximum stdout or stderr kept for one cell, in UTF-16 code units.
pub(crate) const MAX_REQUEST_STREAM_CHARS: usize = 4 * MAX_FRAME_BYTES;
const REQUEST_STREAM_MARKER: &str =
    "\n[... further output dropped: over the RLM kernel's 4 MiB per-cell output limit ...]\n";
/// Maximum raw stderr tail kept for diagnostics.
pub(crate) const STDERR_TAIL_CHARS: usize = 8000;
/// Maximum raw output kept from outside any cell.
pub(crate) const MAX_ORPHAN_CHARS: usize = 64 * 1024;

/// Appends `text` to `current` within the per-cell limit, adding the truncation marker once.
pub(crate) fn append_bounded(current: &mut String, text: &str) {
    let used = utf16::len(current);
    if used > MAX_REQUEST_STREAM_CHARS {
        return;
    }
    let room = MAX_REQUEST_STREAM_CHARS - used;
    if utf16::len(text) <= room {
        current.push_str(text);
        return;
    }
    current.push_str(utf16::head(text, room));
    current.push_str(REQUEST_STREAM_MARKER);
}

/// Appends the tail of `text` to `tail`, keeping at most `STDERR_TAIL_CHARS` code units.
pub(crate) fn keep_tail(tail: &mut String, text: &str) {
    if text.is_empty() {
        return;
    }
    tail.push_str(utf16::tail(text, STDERR_TAIL_CHARS));
    let kept = utf16::tail(tail, STDERR_TAIL_CHARS).len();
    tail.drain(..tail.len() - kept);
}

/// Streaming UTF-8 decoder replacing invalid sequences with U+FFFD.
#[derive(Debug, Default)]
pub(crate) struct Utf8Stream {
    pending: Vec<u8>,
}

impl Utf8Stream {
    pub(crate) fn decode(&mut self, bytes: &[u8]) -> String {
        let mut data = std::mem::take(&mut self.pending);
        data.extend_from_slice(bytes);
        let mut text = String::new();
        let mut rest = &data[..];

        while !rest.is_empty() {
            let Err(error) = std::str::from_utf8(rest) else {
                text.push_str(std::str::from_utf8(rest).unwrap_or_default());
                break;
            };
            let (valid, after) = rest.split_at(error.valid_up_to());
            text.push_str(std::str::from_utf8(valid).unwrap_or_default());
            let Some(length) = error.error_len() else {
                self.pending = after.to_vec();
                break;
            };
            text.push('\u{fffd}');
            rest = &after[length..];
        }

        text
    }
}

/// Raw fd 1 or fd 2 output for one cell: head and tail within the per-cell limit.
#[derive(Debug, Default)]
pub(crate) struct RawCapture {
    head: String,
    head_len: usize,
    tail: VecDeque<(String, usize)>,
    tail_len: usize,
    dropped: usize,
    pub(crate) marker_seen: bool,
}

impl RawCapture {
    pub(crate) fn push(&mut self, mut text: &str) {
        let half = MAX_REQUEST_STREAM_CHARS / 2;
        if self.head_len < half {
            let split = utf16::head(text, half - self.head_len).len();
            let taken = &text[..split];
            self.head.push_str(taken);
            self.head_len += utf16::len(taken);
            text = &text[split..];
        }
        if text.is_empty() {
            return;
        }
        let length = utf16::len(text);
        self.tail.push_back((text.to_string(), length));
        self.tail_len += length;
        while self.tail.len() > 1 && self.tail_len - self.tail[0].1 >= half {
            if let Some((_, first)) = self.tail.pop_front() {
                self.tail_len -= first;
                self.dropped += first;
            }
        }
    }

    pub(crate) fn text(&self, fd: u8) -> String {
        let half = MAX_REQUEST_STREAM_CHARS / 2;
        let joined: String = self.tail.iter().map(|(text, _)| text.as_str()).collect();
        let mut dropped = self.dropped;
        let mut tail = joined.as_str();
        if self.tail_len > half {
            tail = utf16::tail(tail, half);
            dropped += self.tail_len - utf16::len(tail);
        }
        if dropped == 0 {
            return format!("{}{tail}", self.head);
        }
        let head = &self.head;
        format!(
            "{head}\n[... {dropped} characters of raw fd {fd} output cut from the middle: \
             over the RLM kernel's 4 MiB per-cell output limit ...]\n{tail}"
        )
    }
}

/// Formats output that arrived while no cell owned a stream.
pub(crate) fn orphan_text(text: &str, dropped: bool) -> String {
    if text.is_empty() {
        return String::new();
    }
    let cut = if dropped {
        format!(
            "\n[... further output dropped: over the {} KiB limit ...]",
            MAX_ORPHAN_CHARS / 1024
        )
    } else {
        String::new()
    };
    let end = if !cut.is_empty() || !text.ends_with('\n') {
        "\n"
    } else {
        ""
    };
    format!(
        "[kernel output written outside a cell, before this one (a background thread or \
         process):]\n{text}{cut}{end}[end of output from outside a cell]\n"
    )
}

/// Flush marker written by `runtime.py` to fd 1 and fd 2 after a cell's output.
pub(crate) fn flush_marker(request_id: &str) -> Vec<u8> {
    format!("\x1eultron-rlm-flush:{request_id}\x1e").into_bytes()
}

/// Length of the longest tail of `data` that is a proper prefix of `marker`.
pub(crate) fn marker_prefix_len(data: &[u8], marker: &[u8]) -> usize {
    let from = data.len().saturating_sub(marker.len() - 1);
    (from..data.len())
        .find(|&start| marker.starts_with(&data[start..]))
        .map_or(0, |start| data.len() - start)
}

pub(crate) fn find(data: &[u8], needle: &[u8]) -> Option<usize> {
    data.windows(needle.len()).position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_stream_handles_splits_and_bad() {
        let mut stream = Utf8Stream::default();
        let euro = "€".as_bytes();
        assert_eq!(stream.decode(&euro[..1]), "");
        assert_eq!(stream.decode(&euro[1..]), "€");
        assert_eq!(stream.decode(b"a\xffb\xe2\x82"), "a\u{fffd}b");
        assert_eq!(stream.decode(b"x"), "\u{fffd}x");
    }

    #[test]
    fn marker_prefix_finds_longest_tail() {
        let marker = b"\x1eab\x1e";
        assert_eq!(marker_prefix_len(b"xx\x1ea", marker), 2);
        assert_eq!(marker_prefix_len(b"xx\x1eab", marker), 3);
        assert_eq!(marker_prefix_len(b"xx\x1eab\x1e", marker), 1);
        assert_eq!(marker_prefix_len(b"xx\x1eab\x1ey", marker), 0);
        assert_eq!(marker_prefix_len(b"xx\x1e", marker), 1);
        assert_eq!(marker_prefix_len(b"xxa", marker), 0);
    }

    #[test]
    fn stderr_tail_keeps_last_8000_units() {
        let mut tail = String::new();
        keep_tail(&mut tail, &"a".repeat(7990));
        keep_tail(&mut tail, &"b".repeat(20));
        assert_eq!(tail, format!("{}{}", "a".repeat(7980), "b".repeat(20)));
        keep_tail(&mut tail, &format!("{}c", "d".repeat(9000)));
        assert_eq!(tail, format!("{}c", "d".repeat(7999)));
    }

    #[test]
    fn orphan_text_wraps_and_marks_drops() {
        assert_eq!(orphan_text("", true), "");
        let header = "[kernel output written outside a cell, before this one \
                      (a background thread or process):]\n";
        let footer = "[end of output from outside a cell]\n";
        assert_eq!(orphan_text("late\n", false), format!("{header}late\n{footer}"));
        assert_eq!(
            orphan_text("late", true),
            format!(
                "{header}late\n[... further output dropped: over the 64 KiB limit ...]\n{footer}"
            )
        );
    }
}
