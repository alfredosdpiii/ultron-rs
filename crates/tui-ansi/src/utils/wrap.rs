use std::borrow::Cow;

use jsrt::string;

use super::ansi::{
    AnsiCodeTracker, active_osc8_close, ansi_len, text_run_end, trailing_link_target,
};
use super::width::{grapheme_width, is_cjk_break, is_printable_ascii, visible_width};

fn js_is_blank(text: &str) -> bool {
    text.chars().all(string::is_space)
}

struct WrapToken {
    text: String,
    width: usize,
    has_ansi: bool,
    is_ws: bool,
}

#[derive(Default)]
struct TokenBuilder {
    tokens: Vec<WrapToken>,
    current: String,
    current_width: usize,
    current_has_ansi: bool,
    current_all_ascii: bool,
    current_is_space: Option<bool>,
    pending: String,
}

impl TokenBuilder {
    fn flush_current(&mut self) {
        if self.current.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.current);
        let has_ansi = self.current_has_ansi;
        let width = if has_ansi && !self.current_all_ascii {
            visible_width(&text)
        } else {
            self.current_width
        };
        let is_ws = if self.current_all_ascii {
            !has_ansi && self.current_is_space == Some(true)
        } else {
            js_is_blank(&text)
        };
        self.tokens.push(WrapToken {
            text,
            width,
            has_ansi,
            is_ws,
        });
        self.current_width = 0;
        self.current_has_ansi = false;
        self.current_all_ascii = true;
    }

    fn append_pending_to_current(&mut self) {
        if !self.pending.is_empty() {
            self.current.push_str(&self.pending);
            self.pending.clear();
            self.current_has_ansi = true;
        }
    }

    fn push_ascii_run(&mut self, run: &str) {
        let bytes = run.as_bytes();
        let mut pos = 0;
        while pos < bytes.len() {
            let is_space = bytes[pos] == b' ';
            let start = pos;
            while pos < bytes.len() && (bytes[pos] == b' ') == is_space {
                pos += 1;
            }
            let slice = &run[start..pos];
            if !self.current.is_empty() && self.current_is_space != Some(is_space) {
                self.flush_current();
            } else if self.current.is_empty() {
                self.current_all_ascii = true;
            }
            self.append_pending_to_current();
            self.current_is_space = Some(is_space);
            self.current.push_str(slice);
            self.current_width += slice.len();
        }
    }

    fn push_grapheme(&mut self, seg: &str) {
        let is_space = seg == " ";
        if !is_space && seg.chars().any(is_cjk_break) {
            self.flush_current();
            self.current_is_space = None;
            let has_ansi = !self.pending.is_empty();
            let text = std::mem::take(&mut self.pending) + seg;
            let width = grapheme_width(seg);
            self.tokens.push(WrapToken {
                is_ws: false,
                text,
                width,
                has_ansi,
            });
            return;
        }
        if !self.current.is_empty() && self.current_is_space != Some(is_space) {
            self.flush_current();
        } else if self.current.is_empty() {
            self.current_all_ascii = true;
        }
        self.append_pending_to_current();
        self.current_is_space = Some(is_space);
        self.current.push_str(seg);
        if !is_printable_ascii(seg) {
            self.current_all_ascii = false;
        }
        self.current_width += grapheme_width(seg);
    }

    fn finish(mut self) -> Vec<WrapToken> {
        if !self.pending.is_empty() {
            if !self.current.is_empty() {
                self.current.push_str(&self.pending);
                self.current_has_ansi = true;
            } else if let Some(last) = self.tokens.last_mut() {
                last.text.push_str(&self.pending);
                last.has_ansi = true;
                last.is_ws = false;
            } else {
                self.current = std::mem::take(&mut self.pending);
                self.current_has_ansi = true;
                self.current_all_ascii = true;
            }
        }
        self.flush_current();
        self.tokens
    }
}

fn split_into_tokens_with_ansi(text: &str) -> Vec<WrapToken> {
    let mut builder = TokenBuilder {
        current_all_ascii: true,
        ..TokenBuilder::default()
    };
    let mut pos = 0;
    while pos < text.len() {
        if let Some(len) = ansi_len(text, pos) {
            builder.pending.push_str(&text[pos..pos + len]);
            pos += len;
            continue;
        }
        let end = text_run_end(text, pos, false);
        let run = &text[pos..end];
        if is_printable_ascii(run) {
            builder.push_ascii_run(run);
        } else {
            for seg in ultron_unicode::graphemes(run) {
                builder.push_grapheme(seg);
            }
        }
        pos = end;
    }
    builder.finish()
}

/// Word-wrap text to `width` columns, carrying active ANSI styles across breaks. No padding.
pub fn wrap_text_with_ansi(text: &str, width: usize) -> Vec<String> {
    if text.is_empty() {
        return vec![String::new()];
    }
    let mut result: Vec<String> = Vec::new();
    let mut tracker = AnsiCodeTracker::default();
    for input_line in split_lines(text) {
        let line: Cow<'_, str> = if result.is_empty() {
            Cow::Borrowed(input_line)
        } else {
            let prefix = tracker.active_codes();
            if prefix.is_empty() {
                Cow::Borrowed(input_line)
            } else {
                Cow::Owned(prefix + input_line)
            }
        };
        result.extend(wrap_single_line(&line, width));
        if input_line.contains('\x1b') {
            tracker.update_from_text(input_line);
        }
    }
    result
}

/// Split on `\r\n`, `\r`, or `\n`.
fn split_lines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0;
    let mut pos = 0;
    while pos < bytes.len() {
        match bytes[pos] {
            b'\r' => {
                out.push(&text[start..pos]);
                let crlf = bytes.get(pos + 1) == Some(&b'\n');
                pos += if crlf { 2 } else { 1 };
                start = pos;
            }
            b'\n' => {
                out.push(&text[start..pos]);
                pos += 1;
                start = pos;
            }
            _ => pos += 1,
        }
    }
    out.push(&text[start..]);
    out
}

struct LineWrapper {
    width: usize,
    tracker: AnsiCodeTracker,
    current: String,
    current_width: usize,
    wrapped: Vec<String>,
}

impl LineWrapper {
    fn new(width: usize) -> Self {
        Self {
            width,
            tracker: AnsiCodeTracker::default(),
            current: String::new(),
            current_width: 0,
            wrapped: Vec::new(),
        }
    }

    fn push_oversized(&mut self, token: &str) {
        if !self.current.is_empty() {
            self.current.push_str(&self.tracker.line_end_reset());
            self.wrapped.push(std::mem::take(&mut self.current));
        }
        let mut broken = break_long_word(token, self.width, &mut self.tracker);
        self.current = broken.pop().unwrap_or_default();
        self.wrapped.extend(broken);
        self.current_width = visible_width(&self.current);
    }

    fn push_fitting(&mut self, token: &WrapToken) {
        if self.current_width + token.width > self.width && self.current_width > 0 {
            let mut line_to_wrap = trim_line_end(&self.current);
            line_to_wrap.push_str(&self.tracker.line_end_reset());
            self.wrapped.push(line_to_wrap);
            if token.is_ws {
                self.current = self.tracker.active_codes();
                self.current_width = 0;
            } else {
                self.current = self.tracker.active_codes() + &token.text;
                self.current_width = token.width;
            }
        } else {
            self.current.push_str(&token.text);
            self.current_width += token.width;
        }
    }
}

/// Remove trailing whitespace, preserving any trailing [`crate::link_target`] sequences.
fn trim_line_end(line: &str) -> String {
    let mut kept = Vec::new();
    let mut rest = line.trim_end_matches(string::is_space);
    while let Some(offset) = trailing_link_target(rest) {
        kept.push(&rest[offset..]);
        rest = rest[..offset].trim_end_matches(string::is_space);
    }
    let mut result = rest.to_string();
    for code in kept.into_iter().rev() {
        result.push_str(code);
    }
    result
}

fn trim_line_end_in_place(line: &mut String) {
    let trimmed_len = line.trim_end_matches(string::is_space).len();
    line.truncate(trimmed_len);
    if trailing_link_target(line).is_some() {
        *line = trim_line_end(line);
    }
}

fn wrap_single_line(line: &str, width: usize) -> Vec<String> {
    if line.is_empty() {
        return vec![String::new()];
    }
    if visible_width(line) <= width {
        return vec![line.to_string()];
    }
    let mut wrapper = LineWrapper::new(width);
    for token in split_into_tokens_with_ansi(line) {
        if token.width > width && !token.is_ws {
            wrapper.push_oversized(&token.text);
            continue;
        }
        wrapper.push_fitting(&token);
        if token.has_ansi {
            wrapper.tracker.update_from_text(&token.text);
        }
    }
    if !wrapper.current.is_empty() {
        wrapper.wrapped.push(wrapper.current);
    }
    if wrapper.wrapped.is_empty() {
        return vec![String::new()];
    }
    for row in &mut wrapper.wrapped {
        trim_line_end_in_place(row);
    }
    wrapper.wrapped
}

fn break_long_word(word: &str, width: usize, tracker: &mut AnsiCodeTracker) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = tracker.active_codes();
    let mut current_width = 0;
    let mut pos = 0;
    while pos < word.len() {
        if let Some(len) = ansi_len(word, pos) {
            let code = &word[pos..pos + len];
            current.push_str(code);
            tracker.process(code);
            pos += len;
            continue;
        }
        let end = text_run_end(word, pos, false);
        for cluster in ultron_unicode::graphemes(&word[pos..end]) {
            let cell_width = visible_width(cluster);
            if current_width + cell_width > width {
                current.push_str(&tracker.line_end_reset());
                lines.push(std::mem::replace(&mut current, tracker.active_codes()));
                current_width = 0;
            }
            current.push_str(cluster);
            current_width += cell_width;
        }
        pos = end;
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        vec![String::new()]
    } else {
        lines
    }
}

/// Pad `line` to `width` and wrap it with a background function.
pub fn apply_background_to_line(line: &str, width: usize, bg: &dyn Fn(&str) -> String) -> String {
    let pad = width.saturating_sub(visible_width(line));
    bg(&format!("{line}{}", " ".repeat(pad)))
}

fn truncate_fragment(text: &str, max_width: usize) -> (String, usize) {
    if max_width == 0 || text.is_empty() {
        return (String::new(), 0);
    }
    if is_printable_ascii(text) {
        let clipped = &text[..text.len().min(max_width)];
        return (clipped.to_string(), clipped.len());
    }
    let mut result = String::new();
    let mut width = 0;
    let mut pending = String::new();
    let mut pos = 0;
    while pos < text.len() {
        if let Some(len) = ansi_len(text, pos) {
            pending.push_str(&text[pos..pos + len]);
            pos += len;
            continue;
        }
        if text.as_bytes()[pos] == b'\t' {
            if width + 3 > max_width {
                break;
            }
            result.push_str(&std::mem::take(&mut pending));
            result.push('\t');
            width += 3;
            pos += 1;
            continue;
        }
        let end = text_run_end(text, pos, true);
        for cluster in ultron_unicode::graphemes(&text[pos..end]) {
            let cell_width = grapheme_width(cluster);
            if width + cell_width > max_width {
                return (result, width);
            }
            result.push_str(&std::mem::take(&mut pending));
            result.push_str(cluster);
            width += cell_width;
        }
        pos = end;
    }
    (result, width)
}

fn finalize_truncated(
    prefix: &str,
    prefix_width: usize,
    ellipsis: &str,
    ellipsis_width: usize,
    max: usize,
    pad: bool,
) -> String {
    let close = active_osc8_close(prefix);
    let mut out = if ellipsis.is_empty() {
        format!("{prefix}{close}\x1b[0m")
    } else {
        format!("{prefix}{close}\x1b[0m{ellipsis}\x1b[0m")
    };
    if pad {
        out.push_str(&" ".repeat(max.saturating_sub(prefix_width + ellipsis_width)));
    }
    out
}

fn pad_to_width(text: &str, width: usize, max_width: usize, pad: bool) -> String {
    if pad {
        format!("{text}{}", " ".repeat(max_width.saturating_sub(width)))
    } else {
        text.to_string()
    }
}

fn truncate_wide_ellipsis(text: &str, max_width: usize, ellipsis: &str, pad: bool) -> String {
    let text_width = visible_width(text);
    if text_width <= max_width {
        return pad_to_width(text, text_width, max_width, pad);
    }
    let (clipped, clipped_width) = truncate_fragment(ellipsis, max_width);
    if clipped_width == 0 {
        return pad_to_width("", 0, max_width, pad);
    }
    finalize_truncated("", 0, &clipped, clipped_width, max_width, pad)
}

#[derive(Default)]
struct TruncateState {
    result: String,
    pending: String,
    seen: usize,
    kept: usize,
    keep: bool,
}

impl TruncateState {
    fn new() -> Self {
        Self {
            keep: true,
            ..Self::default()
        }
    }

    fn push_unit(&mut self, unit: &str, cell_width: usize, target: usize, max_width: usize) -> bool {
        if self.keep && self.kept + cell_width <= target {
            self.result.push_str(&std::mem::take(&mut self.pending));
            self.result.push_str(unit);
            self.kept += cell_width;
        } else {
            self.keep = false;
            self.pending.clear();
        }
        self.seen += cell_width;
        self.seen > max_width
    }

    fn push_run(&mut self, run: &str, target: usize, max_width: usize) -> bool {
        for cluster in ultron_unicode::graphemes(run) {
            if self.push_unit(cluster, grapheme_width(cluster), target, max_width) {
                return true;
            }
        }
        false
    }
}

fn truncate_ascii_or_wide(
    text: &str,
    max_width: usize,
    ellipsis: &str,
    ellipsis_width: usize,
    pad: bool,
) -> String {
    if text.len() <= max_width {
        return pad_to_width(text, text.len(), max_width, pad);
    }
    let target = max_width - ellipsis_width;
    finalize_truncated(
        &text[..target],
        target,
        ellipsis,
        ellipsis_width,
        max_width,
        pad,
    )
}

/// Truncate to `max_width` columns, appending `ellipsis` when cut; optionally pad to `max_width`.
pub fn truncate_to_width(text: &str, max_width: usize, ellipsis: &str, pad: bool) -> String {
    if max_width == 0 {
        return String::new();
    }
    if text.is_empty() {
        return pad_to_width("", 0, max_width, pad);
    }
    let ellipsis_width = visible_width(ellipsis);
    if ellipsis_width >= max_width {
        return truncate_wide_ellipsis(text, max_width, ellipsis, pad);
    }
    if is_printable_ascii(text) {
        return truncate_ascii_or_wide(text, max_width, ellipsis, ellipsis_width, pad);
    }
    let target = max_width - ellipsis_width;
    let mut state = TruncateState::new();
    let mut pos = 0;
    while pos < text.len() {
        if let Some(len) = ansi_len(text, pos) {
            state.pending.push_str(&text[pos..pos + len]);
            pos += len;
            continue;
        }
        let overflowed = if text.as_bytes()[pos] == b'\t' {
            pos += 1;
            state.push_unit("\t", 3, target, max_width)
        } else {
            let end = text_run_end(text, pos, true);
            let run = &text[pos..end];
            pos = end;
            state.push_run(run, target, max_width)
        };
        if overflowed {
            return finalize_truncated(
                &state.result,
                state.kept,
                ellipsis,
                ellipsis_width,
                max_width,
                pad,
            );
        }
    }
    pad_to_width(text, state.seen, max_width, pad)
}

struct SliceState {
    result: String,
    pending: String,
    result_width: usize,
    col: usize,
}

impl SliceState {
    fn new() -> Self {
        Self {
            result: String::new(),
            pending: String::new(),
            result_width: 0,
            col: 0,
        }
    }

    fn push_ansi(&mut self, code: &str, start: usize, end_col: usize) {
        if self.col >= start && self.col < end_col {
            self.result.push_str(code);
        } else if self.col < start {
            self.pending.push_str(code);
        }
    }

    fn push_run(&mut self, run: &str, start: usize, end_col: usize, strict: bool) {
        for cluster in ultron_unicode::graphemes(run) {
            let cell_width = grapheme_width(cluster);
            let within = self.col >= start
                && self.col < end_col
                && (!strict || self.col + cell_width <= end_col);
            if within {
                self.result.push_str(&std::mem::take(&mut self.pending));
                self.result.push_str(cluster);
                self.result_width += cell_width;
            }
            self.col += cell_width;
            if self.col >= end_col {
                break;
            }
        }
    }
}

/// Visible columns `[start, start+length)` of a line, keeping escape codes.
pub fn slice_with_width(line: &str, start: usize, length: usize, strict: bool) -> (String, usize) {
    if length == 0 {
        return (String::new(), 0);
    }
    let end_col = start + length;
    let mut state = SliceState::new();
    let mut pos = 0;
    while pos < line.len() {
        if let Some(len) = ansi_len(line, pos) {
            state.push_ansi(&line[pos..pos + len], start, end_col);
            pos += len;
            continue;
        }
        let end = text_run_end(line, pos, false);
        state.push_run(&line[pos..end], start, end_col, strict);
        pos = end;
        if state.col >= end_col {
            break;
        }
    }
    (state.result, state.result_width)
}
