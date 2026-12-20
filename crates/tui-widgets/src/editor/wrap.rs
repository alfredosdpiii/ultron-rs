use jsrt::string;
use tui_ansi::utils::{is_cjk_break, visible_width};
use ultron_unicode::{grapheme_indices, graphemes};

use super::Editor;

const MIN_PASTE_MARKER_LEN: usize = 10;

/// One visual chunk of a wrapped logical line; `start`/`end` are byte offsets into the line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextChunk {
    pub text: String,
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Copy)]
pub(super) struct VisualLine {
    pub(super) logical: usize,
    pub(super) start: usize,
    pub(super) len: usize,
}

pub(super) fn is_ws(text: &str) -> bool {
    text.chars().any(string::is_space)
}

fn is_cjk(text: &str) -> bool {
    text.chars().any(is_cjk_break)
}

/// Byte offset of the first character starting at or after UTF-16 offset `target_u16`.
pub(super) fn byte_of_u16(text: &str, target_u16: usize) -> usize {
    let mut acc = 0;
    for (byte_idx, ch) in text.char_indices() {
        if acc >= target_u16 {
            return byte_idx;
        }
        acc += ch.len_utf16();
    }
    text.len()
}

/// A `[paste #N( +L lines| C chars)?]` match.
pub(super) struct Marker<'a> {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) id: &'a str,
    pub(super) suffix: &'a str,
}

pub(super) fn digits_at(text: &str, start: usize) -> usize {
    text[start..]
        .bytes()
        .take_while(u8::is_ascii_digit)
        .count()
}

fn marker_suffix_len(text: &str, after: usize) -> Option<usize> {
    let rest = text[after..].strip_prefix(' ')?;
    let (plus, unit) = if rest.starts_with('+') {
        (1, " lines")
    } else {
        (0, " chars")
    };
    let digits = digits_at(rest, plus);
    (digits > 0 && rest[plus + digits..].starts_with(unit)).then_some(1 + plus + digits + unit.len())
}

pub(super) fn marker_at(text: &str, start: usize) -> Option<Marker<'_>> {
    let id_start = start + "[paste #".len();
    if !text[start..].starts_with("[paste #") {
        return None;
    }
    let digits = digits_at(text, id_start);
    if digits == 0 {
        return None;
    }
    let after = id_start + digits;
    if let Some(len) = marker_suffix_len(text, after)
        && text[after + len..].starts_with(']')
    {
        return Some(Marker {
            start,
            end: after + len + 1,
            id: &text[id_start..after],
            suffix: &text[after..after + len],
        });
    }
    text[after..].starts_with(']').then(|| Marker {
        start,
        end: after + 1,
        id: &text[id_start..after],
        suffix: "",
    })
}

pub(super) fn find_markers(text: &str) -> Vec<Marker<'_>> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(offset) = text[pos..].find("[paste #") {
        let start = pos + offset;
        match marker_at(text, start) {
            Some(marker) => {
                pos = marker.end;
                out.push(marker);
            }
            None => pos = start + 1,
        }
    }
    out
}

fn is_paste_marker(text: &str) -> bool {
    text.len() >= MIN_PASTE_MARKER_LEN && marker_at(text, 0).is_some_and(|marker| marker.end == text.len())
}

/// Grapheme segments with valid paste markers merged into atomic segments.
pub(super) fn graphemes_with_markers<'a>(text: &'a str, valid: &[u64]) -> Vec<(usize, &'a str)> {
    let spans: Vec<(usize, usize)> = if valid.is_empty() || !text.contains("[paste #") {
        Vec::new()
    } else {
        find_markers(text)
            .into_iter()
            .filter(|marker| marker.id.parse::<u64>().is_ok_and(|id| valid.contains(&id)))
            .map(|marker| (marker.start, marker.end))
            .collect()
    };

    let mut out = Vec::new();
    let mut marker_idx = 0;
    for (idx, cluster) in grapheme_indices(text) {
        while marker_idx < spans.len() && spans[marker_idx].1 <= idx {
            marker_idx += 1;
        }
        if let Some(&(start, end)) = spans.get(marker_idx)
            && idx >= start
            && idx < end
        {
            if idx == start {
                out.push((start, &text[start..end]));
            }
            continue;
        }
        out.push((idx, cluster));
    }
    out
}

/// Wraps `line` at word and CJK boundaries, force-breaking words wider than `max_width`.
pub fn word_wrap_line(line: &str, max_width: usize) -> Vec<TextChunk> {
    wrap_segments(line, max_width, &graphemes_with_markers(line, &[]))
}

struct WrapState<'a> {
    line: &'a str,
    max_width: usize,
    chunks: Vec<TextChunk>,
    current_width: usize,
    chunk_start: usize,
    wrap_opp: Option<(usize, usize)>,
}

impl<'a> WrapState<'a> {
    fn make_chunk(line: &str, start: usize, end: usize) -> TextChunk {
        TextChunk {
            text: line[start..end].to_string(),
            start,
            end,
        }
    }

    fn flush_before(&mut self, char_index: usize, seg_width: usize) {
        if self.current_width + seg_width <= self.max_width {
            return;
        }
        match self.wrap_opp {
            Some((idx, opp_width)) if self.current_width - opp_width + seg_width <= self.max_width => {
                self.chunks
                    .push(Self::make_chunk(self.line, self.chunk_start, idx));
                self.chunk_start = idx;
                self.current_width -= opp_width;
            }
            _ if self.chunk_start < char_index => {
                self.chunks
                    .push(Self::make_chunk(self.line, self.chunk_start, char_index));
                self.chunk_start = char_index;
                self.current_width = 0;
            }
            _ => {}
        }
        self.wrap_opp = None;
    }

    fn push_oversized(&mut self, char_index: usize, segment: &str) {
        let sub = word_wrap_line(segment, self.max_width);
        let (last, init) = sub
            .split_last()
            .expect("word_wrap_line always returns at least one chunk");
        for sub_chunk in init {
            self.chunks.push(Self::make_chunk(
                self.line,
                char_index + sub_chunk.start,
                char_index + sub_chunk.end,
            ));
        }
        self.chunk_start = char_index + last.start;
        self.current_width = visible_width(&last.text);
        self.wrap_opp = None;
    }

    fn record_wrap_opp(
        &mut self,
        segments: &[(usize, &str)],
        idx: usize,
        segment: &str,
        marker: bool,
        whitespace: bool,
    ) {
        let Some(&(next_index, next)) = segments.get(idx + 1) else {
            return;
        };
        let next_marker = is_paste_marker(next);
        let ws_break = whitespace && (next_marker || !is_ws(next));
        let cjk_break = !whitespace
            && !is_ws(next)
            && ((!marker && is_cjk(segment)) || (!next_marker && is_cjk(next)));
        if ws_break || cjk_break {
            self.wrap_opp = Some((next_index, self.current_width));
        }
    }
}

pub(super) fn wrap_segments(
    line: &str,
    max_width: usize,
    segments: &[(usize, &str)],
) -> Vec<TextChunk> {
    if line.is_empty() || max_width == 0 {
        return vec![WrapState::make_chunk(line, 0, 0)];
    }
    if visible_width(line) <= max_width {
        return vec![WrapState::make_chunk(line, 0, line.len())];
    }

    let mut state = WrapState {
        line,
        max_width,
        chunks: Vec::new(),
        current_width: 0,
        chunk_start: 0,
        wrap_opp: None,
    };

    for (idx, &(char_index, segment)) in segments.iter().enumerate() {
        let seg_width = visible_width(segment);
        let marker = is_paste_marker(segment);
        let whitespace = !marker && is_ws(segment);
        state.flush_before(char_index, seg_width);
        if seg_width > max_width && graphemes(segment).nth(1).is_some() {
            state.push_oversized(char_index, segment);
            continue;
        }
        state.current_width += seg_width;
        state.record_wrap_opp(segments, idx, segment, marker, whitespace);
    }

    state
        .chunks
        .push(WrapState::make_chunk(line, state.chunk_start, line.len()));
    state.chunks
}

pub(super) fn find_visual_line_at(vls: &[VisualLine], line: usize, col: usize) -> usize {
    for (idx, visual) in vls.iter().enumerate() {
        if visual.logical != line || col < visual.start {
            continue;
        }
        let offset = col - visual.start;
        let is_last = idx == vls.len() - 1 || vls[idx + 1].logical != visual.logical;
        if offset < visual.len || (is_last && offset == visual.len) {
            return idx;
        }
    }
    vls.len().saturating_sub(1)
}

impl Editor {
    fn push_line_visuals(&self, out: &mut Vec<VisualLine>, logical: usize, line: &str, width: usize) {
        if line.is_empty() || visible_width(line) <= width {
            out.push(VisualLine {
                logical,
                start: 0,
                len: line.len(),
            });
            return;
        }
        for chunk in wrap_segments(line, width, &self.graphemes(line)) {
            out.push(VisualLine {
                logical,
                start: chunk.start,
                len: chunk.end - chunk.start,
            });
        }
    }

    pub(super) fn build_visual_line_map(&self, width: usize) -> Vec<VisualLine> {
        let mut out = Vec::new();
        for (logical, line) in self.lines.iter().enumerate() {
            self.push_line_visuals(&mut out, logical, line, width);
        }
        out
    }

    pub(super) fn current_visual_line(&self) -> (usize, Vec<VisualLine>) {
        let vls = self.build_visual_line_map(self.last_width);
        (find_visual_line_at(&vls, self.cursor_line, self.cursor_col), vls)
    }

    pub(super) fn layout_text(&self, width: usize) -> Vec<(String, Option<usize>)> {
        if self.is_editor_empty() {
            return vec![(String::new(), Some(0))];
        }
        let mut out = Vec::new();
        for (idx, line) in self.lines.iter().enumerate() {
            let current = idx == self.cursor_line;
            if visible_width(line) <= width {
                out.push((line.clone(), current.then_some(self.cursor_col)));
                continue;
            }
            let chunks = wrap_segments(line, width, &self.graphemes(line));
            let count = chunks.len();
            for (chunk_idx, chunk) in chunks.into_iter().enumerate() {
                let col = self.cursor_col;
                let has_cursor =
                    current && col >= chunk.start && (chunk_idx == count - 1 || col < chunk.end);
                let pos = has_cursor.then(|| (col - chunk.start).min(chunk.text.len()));
                out.push((chunk.text, pos));
            }
        }
        out
    }
}
