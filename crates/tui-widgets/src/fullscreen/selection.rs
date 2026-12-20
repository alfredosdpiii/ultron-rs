use std::time::Instant;

use jsrt::string;
use tui_ansi::frame::is_image_line;
use tui_ansi::utils::{extract_ansi_code, strip_terminal_sequences, visible_width};
use tui_input::mouse::MouseEventType;
use ultron_unicode::word_bounds;

use crate::scroll_view::{grapheme_cell_range, slice_by_column};

use super::{
    AUTO_SCROLL_INTERVAL, Click, DOUBLE_CLICK_INTERVAL, FullscreenViewport, Granularity,
    MouseTargets, Point, Range, ScreenPoint, Sgr, ViewportInput, links,
};

fn is_primary_or_release(ev: Sgr) -> bool {
    let button = ev.button & 3;
    button == 0 || (ev.release && button == 3)
}

fn is_anchor_click(anchor: Option<Point>, point: Point, dragged: bool) -> bool {
    !dragged
        && anchor.is_some_and(|anc| {
            anc.scroll == point.scroll && anc.row == point.row && anc.col == point.col
        })
}

fn press_granularity(word: Option<Range>, line: Range, count: u32) -> (Option<Range>, Granularity) {
    match count {
        2 => (
            word,
            if word.is_some() {
                Granularity::Word
            } else {
                Granularity::Character
            },
        ),
        3 => (Some(line), Granularity::Line),
        _ => (None, Granularity::Character),
    }
}

impl FullscreenViewport {
    /// Returns the plain text currently highlighted by the active selection, if non-empty.
    pub fn selection_text(&self) -> Option<String> {
        let (start, end) = self.bounds()?;
        let source: &[String] = if start.scroll {
            self.rect?;
            &self.content
        } else {
            &self.screen
        };

        let mut lines = Vec::new();
        for row in start.row..=end.row {
            let line = source.get(row).map_or("", String::as_str);
            let (col_start, col_end) = selection_columns(
                line,
                row as i64,
                to_screen(start, 0),
                to_screen(end, 0),
                0,
                visible_width(line),
            );
            let text = slice_by_column(line, col_start, col_end.saturating_sub(col_start));
            lines.push(
                strip_terminal_sequences(&text)
                    .trim_end_matches(string::is_space)
                    .to_string(),
            );
        }

        let text = lines.join("\n");
        (!text.is_empty()).then_some(text)
    }

    pub(super) fn clear_text_selection(&mut self) {
        self.stop_auto_scroll();
        self.press_active = false;
        self.anchor = None;
        self.focus = None;
        self.granularity = Granularity::Character;
        self.initial = None;
        self.pressed_url = None;
        self.dragged = false;
    }

    fn scroll_point(&self, col: i64, row: i64) -> Option<Point> {
        let rect = self.rect?;
        if rect.height == 0 {
            return None;
        }
        let top = rect.y as i64;
        let bottom = (self.rows as i64 - 1).min((rect.y + rect.height) as i64 - 1);
        if bottom < top {
            return None;
        }
        let pointer = row.clamp(top, bottom);
        let max_row = self.content.len().max(1) as i64 - 1;
        Some(Point {
            row: (self.view.scroll_top() as i64 + pointer - top).clamp(0, max_row) as usize,
            col: (col - rect.x as i64).clamp(0, rect.width as i64 - 1) as usize,
            scroll: true,
            boundary: false,
        })
    }

    fn point(&self, col: i64, row: i64, scroll: bool) -> Point {
        if scroll && let Some(pt) = self.scroll_point(col, row) {
            return pt;
        }
        Point {
            row: row.clamp(0, (self.rows as i64 - 1).max(0)) as usize,
            col: col.clamp(0, (self.cols as i64 - 1).max(0)) as usize,
            scroll: false,
            boundary: false,
        }
    }

    fn source_line(&self, pt: Point) -> &str {
        let lines = if pt.scroll && self.rect.is_some() {
            &self.content
        } else {
            &self.screen
        };
        lines.get(pt.row).map_or("", String::as_str)
    }

    fn word(&self, pt: Point) -> Option<Range> {
        let (from, to) = word_selection(&strip_terminal_sequences(self.source_line(pt)), pt.col)?;
        Some(Range {
            start: Point { col: from, ..pt },
            end: Point {
                col: to,
                boundary: true,
                ..pt
            },
        })
    }

    fn line(&self, pt: Point) -> Range {
        Range {
            start: Point { col: 0, ..pt },
            end: Point {
                col: visible_width(self.source_line(pt)),
                boundary: true,
                ..pt
            },
        }
    }

    fn update_focus(&mut self, pt: Point) {
        let Some(initial) = self
            .initial
            .filter(|_| self.granularity != Granularity::Character)
        else {
            self.focus = Some(pt);
            return;
        };
        let range = if self.granularity == Granularity::Word {
            self.word(pt)
        } else {
            Some(self.line(pt))
        };
        let Some(range) = range else {
            return;
        };
        let before = range.start.row < initial.start.row
            || (range.start.row == initial.start.row && range.start.col < initial.start.col);
        if before {
            self.anchor = Some(initial.end);
            self.focus = Some(range.start);
        } else {
            self.anchor = Some(initial.start);
            self.focus = Some(range.end);
        }
    }

    fn is_repeat_click(prev: Click, pt: Point, range: Range, now: Instant) -> bool {
        now.saturating_duration_since(prev.at) <= DOUBLE_CLICK_INTERVAL
            && prev.row == pt.row
            && prev.scroll == pt.scroll
            && prev.word_start == range.start.col
            && prev.word_end == range.end.col
    }

    fn click_count(&mut self, pt: Point, word: Option<Range>, now: Instant) -> u32 {
        let count = match (word, self.last_click) {
            (Some(range), Some(prev)) if Self::is_repeat_click(prev, pt, range, now) => {
                prev.count % 3 + 1
            }
            _ => 1,
        };
        self.last_click = word.map(|range| Click {
            at: now,
            count,
            row: pt.row,
            scroll: pt.scroll,
            word_start: range.start.col,
            word_end: range.end.col,
        });
        count
    }

    fn update_auto_scroll(&mut self, ev: Sgr, now: Instant) {
        let scroll = self.anchor.is_some_and(|anc| anc.scroll);
        let Some(rect) = self.rect.filter(|rect| scroll && rect.height > 0) else {
            self.stop_auto_scroll();
            return;
        };
        let top = rect.y as i64;
        let bottom = (self.rows as i64 - 1).min((rect.y + rect.height) as i64 - 1);
        self.drag_pointer = Some((ev.x, ev.y));
        self.auto_direction = if ev.y <= top {
            -1
        } else {
            i64::from(ev.y >= bottom)
        };
        if self.auto_direction == 0 {
            self.stop_auto_scroll();
            return;
        }
        if self.auto_next.is_none() {
            self.auto_next = Some(now + AUTO_SCROLL_INTERVAL);
        }
    }

    /// Advances a held drag's edge auto-scroll by one tick; returns true when it scrolled.
    pub fn auto_scroll_tick(&mut self) -> bool {
        let scroll = self.anchor.is_some_and(|anc| anc.scroll);
        let (Some((col, row)), true) = (self.drag_pointer, scroll) else {
            self.stop_auto_scroll();
            return false;
        };
        let direction = self.auto_direction;
        if direction == 0 {
            self.stop_auto_scroll();
            return false;
        }
        if self.view.scroll_by(direction) == direction {
            self.stop_auto_scroll();
            return false;
        }
        if let Some(pt) = self.scroll_point(col, row) {
            self.update_focus(pt);
        }
        true
    }

    pub fn is_auto_scrolling(&self) -> bool {
        self.auto_next.is_some()
    }

    pub(super) fn stop_auto_scroll(&mut self) {
        self.auto_next = None;
        self.auto_direction = 0;
        self.drag_pointer = None;
    }

    fn open_clicked_url(&mut self, is_click: bool) -> bool {
        let clicked = self
            .pressed_url
            .take()
            .filter(|url| is_click && links::openable_url(url));
        let (Some(url), Some(open)) = (clicked, self.open_url.clone()) else {
            return false;
        };
        self.anchor = None;
        self.focus = None;
        open(&url);
        true
    }

    fn dispatch_selection_click(&mut self, ev: Sgr, targets: &mut dyn MouseTargets) -> bool {
        let count = self.last_click.map_or(1, |click| click.count);
        let click = self.mouse_event(MouseEventType::Click, ev.button, ev.x, ev.y, Some(count));
        let Some(dispatch) = targets.dispatch_at(&click) else {
            return false;
        };
        self.apply_dispatch(dispatch);
        self.clear_text_selection();
        true
    }

    fn selection_release(
        &mut self,
        ev: Sgr,
        point: Point,
        targets: &mut dyn MouseTargets,
    ) -> ViewportInput {
        if !self.press_active {
            return ViewportInput::Consumed;
        }
        self.press_active = false;
        self.stop_auto_scroll();
        if self.anchor.is_none() {
            return ViewportInput::Consumed;
        }
        self.update_focus(point);
        let is_click = is_anchor_click(self.anchor, point, self.dragged);
        if self.open_clicked_url(is_click) {
            return ViewportInput::Consumed;
        }
        if is_click && self.dispatch_selection_click(ev, targets) {
            return ViewportInput::Consumed;
        }
        if self.copy_on_select
            && let Some(text) = self.selection_text()
        {
            return ViewportInput::Copy(text);
        }
        ViewportInput::Consumed
    }

    fn selection_drag(&mut self, ev: Sgr, point: Point, now: Instant) -> ViewportInput {
        if !self.press_active || self.anchor.is_none() {
            return ViewportInput::Consumed;
        }
        self.dragged = true;
        self.last_click = None;
        self.pressed_url = None;
        self.update_focus(point);
        self.update_auto_scroll(ev, now);
        ViewportInput::Consumed
    }

    fn hovered_url_at(&self, ev: Sgr, has_range: bool) -> Option<String> {
        if has_range {
            return None;
        }
        let row = ev.y.clamp(0, (self.rows as i64 - 1).max(0)) as usize;
        let col = ev.x.clamp(0, (self.cols as i64 - 1).max(0)) as usize;
        links::link_at(self.screen.get(row)?, col, ev.button & 8 != 0).map(|link| link.url)
    }

    fn selection_press(&mut self, ev: Sgr, now: Instant) -> ViewportInput {
        self.stop_auto_scroll();
        self.press_active = true;
        let in_view = self.rect.is_some_and(|rect| rect.contains(ev.x, ev.y));
        let anchor = self.point(ev.x, ev.y, in_view);
        let word = self.word(anchor);
        let count = self.click_count(anchor, word, now);
        let (range, granularity) = press_granularity(word, self.line(anchor), count);
        self.granularity = granularity;
        self.initial = range;
        self.anchor = Some(range.map_or(anchor, |span| span.start));
        self.focus = Some(range.map_or(anchor, |span| span.end));
        self.dragged = false;
        self.pressed_url = self.hovered_url_at(ev, range.is_some());
        ViewportInput::Consumed
    }

    pub(super) fn selection_mouse(
        &mut self,
        ev: Sgr,
        now: Instant,
        targets: &mut dyn MouseTargets,
    ) -> ViewportInput {
        if !is_primary_or_release(ev) {
            return ViewportInput::Consumed;
        }
        let anchor_scroll = self.anchor.is_some_and(|anc| anc.scroll);
        let point = self.point(ev.x, ev.y, anchor_scroll);
        if ev.release {
            return self.selection_release(ev, point, targets);
        }
        if ev.button & 32 != 0 {
            return self.selection_drag(ev, point, now);
        }
        self.selection_press(ev, now)
    }

    fn bounds(&self) -> Option<(Point, Point)> {
        let (anc, foc) = (self.anchor?, self.focus?);
        if anc.scroll != foc.scroll || (anc.row == foc.row && anc.col == foc.col) {
            return None;
        }
        let anc_first = anc.row < foc.row || (anc.row == foc.row && anc.col < foc.col);
        Some(if anc_first { (anc, foc) } else { (foc, anc) })
    }

    pub(super) fn apply_selection(&self, screen: Vec<String>) -> Vec<String> {
        let Some((start, end)) = self.bounds() else {
            return screen;
        };
        let (mut min_row, mut max_row) = (0i64, screen.len() as i64 - 1);
        let (mut min_col, mut max_col) = (0, self.cols);
        let (mut sel_start, mut sel_end) = (to_screen(start, 0), to_screen(end, 0));

        if start.scroll {
            let Some(rect) = self.rect else {
                return screen;
            };
            min_row = rect.y as i64;
            max_row = max_row.min((rect.y + rect.height) as i64 - 1);
            min_col = rect.x;
            max_col = self.cols.min(rect.x + rect.width);
            let shift = rect.y as i64 - self.view.scroll_top() as i64;
            sel_start = ScreenPoint {
                row: start.row as i64 + shift,
                col: rect.x + start.col,
                boundary: start.boundary,
            };
            sel_end = ScreenPoint {
                row: end.row as i64 + shift,
                col: rect.x + end.col,
                boundary: end.boundary,
            };
        }

        let clip = HighlightClip {
            min_row,
            max_row,
            sel_start,
            sel_end,
            min_col,
            max_col,
        };
        let mut out = Vec::with_capacity(screen.len());
        for (row, line) in screen.into_iter().enumerate() {
            out.push(highlight_row(line, row as i64, clip));
        }
        out
    }
}

fn word_selection_segments(line: &str) -> Vec<(usize, usize, bool, bool)> {
    let mut segments: Vec<(usize, usize, bool, bool)> = Vec::new();
    let mut start = 0;
    for segment in word_bounds(line) {
        let word_like = segment.chars().any(|ch| ch.is_alphanumeric() || ch == '_');
        let end = start + visible_width(segment);
        let joiner = segment == "/" || segment == "-";
        segments.push((start, end, word_like || joiner, joiner));
        start = end;
    }
    segments
}

fn segments_join(
    left: (usize, usize, bool, bool),
    right: (usize, usize, bool, bool),
) -> bool {
    left.2 && right.2 && (left.3 || right.3)
}

fn expand_word_left(segments: &[(usize, usize, bool, bool)], mut index: usize) -> usize {
    while index > 0 && segments_join(segments[index - 1], segments[index]) {
        index -= 1;
    }
    segments[index].0
}

fn expand_word_right(segments: &[(usize, usize, bool, bool)], mut index: usize) -> usize {
    while index + 1 < segments.len() && segments_join(segments[index], segments[index + 1]) {
        index += 1;
    }
    segments[index].1
}

/// Returns `[start, end)` columns of the word under `col` (`/` and `-` join neighbours).
pub fn word_selection(line: &str, col: usize) -> Option<(usize, usize)> {
    let segments = word_selection_segments(line);
    let clicked = segments
        .iter()
        .position(|seg| col >= seg.0 && col < seg.1)?;
    Some((
        expand_word_left(&segments, clicked),
        expand_word_right(&segments, clicked),
    ))
}

fn to_screen(pt: Point, shift: i64) -> ScreenPoint {
    ScreenPoint {
        row: pt.row as i64 + shift,
        col: pt.col,
        boundary: pt.boundary,
    }
}

fn selection_columns(
    line: &str,
    row: i64,
    sel_start: ScreenPoint,
    sel_end: ScreenPoint,
    min_col: usize,
    max_col: usize,
) -> (usize, usize) {
    let width = visible_width(line);
    let mut start = min_col;
    let mut end = width.min(max_col);
    if row == sel_start.row {
        start = grapheme_cell_range(line, sel_start.col)
            .map_or(sel_start.col.min(width), |span| span.0);
    }
    if row == sel_end.row {
        end = if sel_end.boundary {
            sel_end.col.min(width)
        } else {
            grapheme_cell_range(line, sel_end.col)
                .map_or((sel_end.col + 1).min(width), |span| span.1)
        };
    }
    (start.max(min_col), end.min(max_col))
}

#[derive(Clone, Copy)]
struct HighlightClip {
    min_row: i64,
    max_row: i64,
    sel_start: ScreenPoint,
    sel_end: ScreenPoint,
    min_col: usize,
    max_col: usize,
}

fn highlight_row(line: String, row: i64, clip: HighlightClip) -> String {
    let out_of_range = row < clip.min_row
        || row > clip.max_row
        || row < clip.sel_start.row
        || row > clip.sel_end.row
        || is_image_line(&line);
    if out_of_range {
        return line;
    }
    let width = visible_width(&line);
    let (col_a, col_b) = selection_columns(
        &line,
        row,
        clip.sel_start,
        clip.sel_end,
        clip.min_col,
        clip.max_col,
    );
    if col_b <= col_a {
        return line;
    }
    let before = slice_by_column(&line, 0, col_a);
    let selected = slice_by_column(&line, col_a, col_b - col_a);
    let after = slice_by_column(&line, col_b, width.saturating_sub(col_b));
    format!("{before}{}{after}", selection_highlight(&selected))
}

fn selection_highlight(text: &str) -> String {
    let mut out = String::from("\x1b[7m");
    let mut idx = 0;

    while idx < text.len() {
        if let Some(code) = extract_ansi_code(text, idx) {
            out.push_str(code);
            if code.ends_with('m') {
                out.push_str("\x1b[7m");
            }
            idx += code.len();
            continue;
        }
        let ch = text[idx..].chars().next().unwrap_or('\0');
        out.push(ch);
        idx += ch.len_utf8().max(1);
    }

    out.push_str("\x1b[27m");
    out
}
