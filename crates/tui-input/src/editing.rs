//! Editing primitives shared by Input and Editor: kill ring, word navigation, and grapheme steps.
//! All offsets are UTF-8 byte offsets.

use ultron_unicode::{graphemes, word_bounds};

/// Emacs-style kill ring; consecutive kills accumulate into one entry.
#[derive(Clone, Debug, Default)]
pub struct KillRing {
    ring: Vec<String>,
}

impl KillRing {
    pub fn push(&mut self, text: &str, prepend: bool, accumulate: bool) {
        if text.is_empty() {
            return;
        }
        if !accumulate {
            self.ring.push(text.to_string());
            return;
        }
        let Some(last) = self.ring.last_mut() else {
            self.ring.push(text.to_string());
            return;
        };
        if prepend {
            last.insert_str(0, text);
        } else {
            last.push_str(text);
        }
    }

    pub fn peek(&self) -> Option<&str> {
        self.ring.last().map(String::as_str)
    }

    pub fn rotate(&mut self) {
        if self.ring.len() > 1 {
            self.ring.rotate_right(1);
        }
    }

    pub fn len(&self) -> usize {
        self.ring.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ring.is_empty()
    }
}

/// ASCII punctuation set used for word-navigation stops.
pub fn is_punctuation(ch: char) -> bool {
    "(){}[]<>.,;:'\"!?+-=*/\\|&%^$#@~`".contains(ch)
}

fn is_whitespace(segment: &str) -> bool {
    segment.chars().any(char::is_whitespace)
}

fn word_like(segment: &str) -> bool {
    segment.chars().any(char::is_alphanumeric)
}

fn is_han(segment: &str) -> bool {
    segment.chars().all(|ch| {
        matches!(
            ch as u32,
            0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x3FFFF
        )
    })
}

/// UAX #29 word segments with runs of Han ideographs merged into one word.
fn word_segments(text: &str) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    let mut start = 0;
    for seg in word_bounds(text) {
        let end = start + seg.len();
        match out.last_mut() {
            Some(last) if is_han(last) && is_han(seg) => {
                *last = &text[end - seg.len() - last.len()..end];
            }
            _ => out.push(&text[start..end]),
        }
        start = end;
    }
    out
}

/// Skip whitespace, then a word (stopping after its last punctuation) or a punctuation run.
pub fn find_word_backward(text: &str, cursor: usize) -> usize {
    if cursor == 0 {
        return 0;
    }
    let mut segs = word_segments(&text[..cursor]);
    let mut pos = cursor;
    while segs.last().is_some_and(|seg| is_whitespace(seg)) {
        pos -= segs.pop().map_or(0, str::len);
    }
    let Some(last) = segs.last() else {
        return pos;
    };
    if word_like(last) {
        match last.rfind(is_punctuation) {
            Some(punct_pos) => {
                let punct_len = last[punct_pos..].chars().next().map_or(1, char::len_utf8);
                pos - (last.len() - punct_pos - punct_len)
            }
            None => pos - last.len(),
        }
    } else {
        while segs
            .last()
            .is_some_and(|seg| !word_like(seg) && !is_whitespace(seg))
        {
            pos -= segs.pop().map_or(0, str::len);
        }
        pos
    }
}

/// Skip whitespace, then a word (up to its first punctuation) or a punctuation run.
pub fn find_word_forward(text: &str, cursor: usize) -> usize {
    if cursor >= text.len() {
        return text.len();
    }
    let mut segs = word_segments(&text[cursor..]).into_iter().peekable();
    let mut pos = cursor;
    while let Some(seg) = segs.next_if(|seg| is_whitespace(seg)) {
        pos += seg.len();
    }
    let Some(first) = segs.peek() else {
        return pos;
    };
    if word_like(first) {
        return pos + first.find(is_punctuation).unwrap_or(first.len());
    }
    while let Some(seg) = segs.next_if(|seg| !word_like(seg) && !is_whitespace(seg)) {
        pos += seg.len();
    }
    pos
}

/// Byte length of the extended grapheme cluster immediately before `cursor`.
pub fn prev_grapheme_len(text: &str, cursor: usize) -> usize {
    graphemes(&text[..cursor]).last().map_or(0, str::len)
}

/// Byte length of the extended grapheme cluster starting at `cursor`.
pub fn next_grapheme_len(text: &str, cursor: usize) -> usize {
    graphemes(&text[cursor..]).next().map_or(0, str::len)
}
