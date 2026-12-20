//! Vertical scroll view over rendered rows and its track/thumb scrollbar painter.
//!
//! Keeps scroll position, end-following state, and transient visibility of an `auto` scrollbar.
//! Callers advance time via [`ScrollView::poll`].

use std::time::{Duration, Instant};

use jsrt::number;
use tui_ansi::utils::{
    ansi_len, get_active_background_ansi, grapheme_width, slice_with_width, visible_width,
};
use ultron_unicode::graphemes;

const AUTO_HIDE_DELAY_MS: u64 = 1000;
const MIN_THUMB_ROWS: usize = 2;

/// Scrollbar visibility policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scrollbar {
    #[default]
    Hidden,
    Auto,
    Always,
}

impl Scrollbar {
    /// Parses `"hidden"`, `"auto"`, or `"always"`.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "hidden" => Some(Self::Hidden),
            "auto" => Some(Self::Auto),
            "always" => Some(Self::Always),
            _ => None,
        }
    }
}

/// Styles a scrollbar glyph.
pub type GlyphStyle = Box<dyn Fn(&str) -> String>;

/// Vertical scroll view state.
pub struct ScrollView {
    follow_end: bool,
    scrollbar: Scrollbar,
    scroll_top: usize,
    content_height: usize,
    viewport_height: usize,
    following_end: bool,
    follow_suppressed_at_end: bool,
    transient_visible: bool,
    active: bool,
    hide_at: Option<Instant>,
    hide_delay: Duration,
    pub track_style: GlyphStyle,
    pub thumb_style: GlyphStyle,
}

impl ScrollView {
    /// Creates a scroll view with default track/thumb styles and a 1000 ms auto-hide delay.
    pub fn new(follow_end: bool, scrollbar: Scrollbar) -> Self {
        Self {
            follow_end,
            scrollbar,
            scroll_top: 0,
            content_height: 0,
            viewport_height: 0,
            following_end: follow_end,
            follow_suppressed_at_end: false,
            transient_visible: false,
            active: false,
            hide_at: None,
            hide_delay: Duration::from_millis(AUTO_HIDE_DELAY_MS),
            track_style: Box::new(|glyph| format!("\x1b[90m{glyph}\x1b[39m")),
            thumb_style: Box::new(|glyph| format!("\x1b[37m{glyph}\x1b[39m")),
        }
    }

    pub fn scroll_top(&self) -> usize {
        self.scroll_top
    }

    pub fn is_following_end(&self) -> bool {
        self.following_end
    }

    pub fn follows_end(&self) -> bool {
        self.follow_end
    }

    pub fn viewport_height(&self) -> usize {
        self.viewport_height
    }

    pub fn content_height(&self) -> usize {
        self.content_height
    }

    pub fn scrollbar(&self) -> Scrollbar {
        self.scrollbar
    }

    fn max_scroll_top(&self) -> usize {
        self.content_height.saturating_sub(self.viewport_height)
    }

    pub fn is_scrollbar_visible(&self) -> bool {
        match self.scrollbar {
            Scrollbar::Always => self.viewport_height > 0,
            Scrollbar::Auto => self.content_height > self.viewport_height && self.transient_visible,
            Scrollbar::Hidden => false,
        }
    }

    /// Reserves the last column when the scrollbar is always visible.
    pub fn content_width(&self, width: usize) -> usize {
        if self.scrollbar == Scrollbar::Always && width > 1 {
            width - 1
        } else {
            width
        }
    }

    fn mark_activity(&mut self) {
        if self.scrollbar != Scrollbar::Auto || self.content_height <= self.viewport_height {
            return;
        }
        self.transient_visible = true;
        self.hide_at = None;
        if self.active {
            return;
        }
        self.hide_at = Some(Instant::now() + self.hide_delay);
    }

    fn hide_transient(&mut self) {
        self.transient_visible = false;
        self.hide_at = None;
    }

    /// Expires the transient auto-hide timer at `now`, returning true when visibility changed.
    pub fn poll(&mut self, now: Instant) -> bool {
        match self.hide_at {
            Some(at) if at <= now => {
                self.hide_at = None;
                self.transient_visible = false;
                true
            }
            _ => false,
        }
    }

    /// Next deadline at which the transient scrollbar hides, if scheduled.
    pub fn deadline(&self) -> Option<Instant> {
        self.hide_at
    }

    /// Marks the scrollbar track as hovered or dragged.
    pub fn set_scrollbar_active(&mut self, active: bool) {
        if active == self.active {
            return;
        }
        self.active = active;
        self.mark_activity();
    }

    /// Scrolls to `scroll_top`; `disable_follow` keeps end-following off even at the bottom.
    pub fn scroll_to(&mut self, scroll_top: i64, disable_follow: bool) {
        let max = self.max_scroll_top();
        let next = scroll_top.clamp(0, max as i64) as usize;
        let suppressed = disable_follow && next == max;
        let following = !suppressed && self.follow_end && next == max;

        let unchanged = next == self.scroll_top
            && following == self.following_end
            && suppressed == self.follow_suppressed_at_end;
        if unchanged {
            return;
        }

        let moved = next != self.scroll_top;
        self.scroll_top = next;
        self.following_end = following;
        self.follow_suppressed_at_end = suppressed;
        if moved {
            self.mark_activity();
        }
    }

    /// Scrolls by `lines`, returning any unconsumed remainder.
    pub fn scroll_by(&mut self, lines: i64) -> i64 {
        if lines == 0 {
            return 0;
        }

        let max = self.max_scroll_top() as i64;
        let start = if self.following_end {
            max
        } else {
            self.scroll_top as i64
        };
        let next = (start + lines).clamp(0, max);
        let moved = next - start;

        self.scroll_top = next as usize;
        self.following_end = self.follow_end && next == max;
        self.follow_suppressed_at_end = false;
        if moved != 0 {
            self.mark_activity();
        }
        lines - moved
    }

    pub fn scroll_to_start(&mut self) {
        let following = self.follow_end && self.content_height <= self.viewport_height;
        let changed = self.scroll_top != 0 || self.following_end != following;
        self.scroll_top = 0;
        self.following_end = following;
        self.follow_suppressed_at_end = false;
        if changed {
            self.mark_activity();
        }
    }

    pub fn scroll_to_end(&mut self) {
        let next = self.max_scroll_top();
        let changed = self.scroll_top != next || self.following_end != self.follow_end;
        self.scroll_top = next;
        self.following_end = self.follow_end;
        self.follow_suppressed_at_end = false;
        if changed {
            self.mark_activity();
        }
    }

    /// Updates content and viewport heights for the current frame.
    pub fn update_layout(&mut self, content_height: usize, viewport_height: usize) {
        self.content_height = content_height;
        self.viewport_height = viewport_height;

        let max = self.max_scroll_top();
        self.scroll_top = if self.following_end {
            max
        } else {
            self.scroll_top.min(max)
        };

        if self.scroll_top < max {
            self.follow_suppressed_at_end = false;
        }
        if self.follow_end && self.scroll_top == max && !self.follow_suppressed_at_end {
            self.following_end = true;
        }
        if self.content_height <= self.viewport_height {
            self.hide_transient();
        }
    }
}

/// Screen rectangle occupied by a view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

impl Rect {
    pub fn contains(&self, col: i64, row: i64) -> bool {
        col >= self.x as i64
            && col < (self.x + self.width) as i64
            && row >= self.y as i64
            && row < (self.y + self.height) as i64
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollbarGeometry {
    pub column: usize,
    pub track_top: usize,
    pub track_height: usize,
    pub thumb_top: usize,
    pub thumb_height: usize,
    pub max_scroll_top: usize,
}

/// Computes scrollbar track and thumb geometry for `rect` over `content_height` rows.
/// When `include_hidden_auto` is true, also returns geometry for a currently hidden `Auto` bar.
pub fn scrollbar_geometry(
    view: &ScrollView,
    rect: Rect,
    content_height: usize,
    include_hidden_auto: bool,
) -> Option<ScrollbarGeometry> {
    if rect.width == 0 || rect.height == 0 {
        return None;
    }

    let track = rect.height;
    let reveal = include_hidden_auto && view.scrollbar == Scrollbar::Auto && content_height > track;
    if !view.is_scrollbar_visible() && !reveal {
        return None;
    }

    let min_thumb = track.min(MIN_THUMB_ROWS);
    let thumb = if content_height == 0 {
        track
    } else {
        let ratio = (track * track) as f64 / content_height as f64;
        min_thumb.max(track.min(number::round(ratio) as usize))
    };

    let max_scroll_top = content_height.saturating_sub(track);
    let max_thumb_top = track - thumb;
    let offset = if max_scroll_top == 0 {
        0
    } else {
        let progress = view.scroll_top as f64 / max_scroll_top as f64;
        number::round(progress * max_thumb_top as f64) as usize
    };

    Some(ScrollbarGeometry {
        column: rect.x + rect.width - 1,
        track_top: rect.y,
        track_height: track,
        thumb_top: rect.y + offset,
        thumb_height: thumb,
        max_scroll_top,
    })
}

/// Returns the `(start_col, end_col)` cell span of the visible grapheme covering `column`.
pub fn grapheme_cell_range(line: &str, column: usize) -> Option<(usize, usize)> {
    let mut col = 0;
    let mut index = 0;

    while index < line.len() {
        if let Some(len) = ansi_len(line, index) {
            index += len;
            continue;
        }

        let mut end = index;
        while end < line.len() && ansi_len(line, end).is_none() {
            end += line[end..].chars().next().map_or(1, char::len_utf8);
        }

        for cluster in graphemes(&line[index..end]) {
            let width = grapheme_width(cluster);
            if width > 0 && column >= col && column < col + width {
                return Some((col, col + width));
            }
            col += width;
        }
        index = end;
    }

    None
}

pub fn slice_by_column(line: &str, start: usize, length: usize) -> String {
    slice_with_width(line, start, length, true).0
}

/// Replaces `column` in `line` (`total_width` columns) with `replacement`, resetting styles before it.
pub fn compose_scrollbar_cell(
    line: &str,
    column: usize,
    total_width: usize,
    replacement: &str,
    preserve_background: bool,
) -> String {
    let (start, end) = grapheme_cell_range(line, column).unwrap_or((column, column + 1));
    let before = slice_by_column(line, 0, start);
    let target = slice_by_column(line, start, end - start);
    let after = slice_by_column(line, end, total_width.saturating_sub(end));

    let mut prefix_end = 0;
    while let Some(len) = ansi_len(&target, prefix_end) {
        prefix_end += len;
    }
    let target_prefix = &target[..prefix_end];

    let before_padding = " ".repeat(start.saturating_sub(visible_width(&before)));
    let cell_before = " ".repeat(column.saturating_sub(start));
    let cell_after = " ".repeat((end - column).saturating_sub(1));
    let background = if preserve_background {
        get_active_background_ansi(target_prefix)
    } else {
        String::new()
    };

    let reset = "\x1b[0m\x1b]8;;\x07";
    format!("{before}{before_padding}{reset}{background}{cell_before}{replacement}{cell_after}{after}")
}

/// Paints the track and thumb of `view` onto `screen`.
pub fn paint_scrollbar(
    view: &ScrollView,
    rect: Rect,
    content_height: usize,
    screen: &mut [String],
    total_width: usize,
) {
    let Some(geom) = scrollbar_geometry(view, rect, content_height, false) else {
        return;
    };

    for row in geom.track_top..geom.track_top + geom.track_height {
        if row >= screen.len() {
            continue;
        }
        let is_thumb = row >= geom.thumb_top && row < geom.thumb_top + geom.thumb_height;
        let replacement = if is_thumb {
            (view.thumb_style)(if view.active { "█" } else { "┃" })
        } else {
            (view.track_style)("│")
        };
        screen[row] = compose_scrollbar_cell(
            &screen[row],
            geom.column,
            total_width,
            &replacement,
            view.scrollbar != Scrollbar::Always,
        );
    }
}
