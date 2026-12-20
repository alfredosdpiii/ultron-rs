//! Fullscreen transcript viewport: keyboard and wheel scrolling, auto scrollbar,
//! jump-to-end indicator, text selection with copy-on-select, link hover/open, and flashes.

mod links;
mod mouse;
mod selection;

pub use links::{openable_url, osc8_link_at_column, plain_url_at_column};
pub use selection::word_selection;

use std::sync::Arc;
use std::time::{Duration, Instant};

use tui_ansi::frame::is_image_line;
use tui_ansi::utils::{truncate_to_width, visible_width};
use tui_input::keybindings::KeybindingsManager;
use tui_input::keys::is_key_release;
use tui_input::mouse::{MouseButton, MouseEvent, MouseResult, parse_sgr_mouse};

use crate::overlay::composite_line;
use crate::scroll_view::{
    Rect, ScrollView, Scrollbar, paint_scrollbar, scrollbar_geometry, slice_by_column,
};

/// Rows kept from the previous page during page scrolling.
pub const PAGE_SCROLL_OVERLAP: usize = 4;
pub const ALT_WHEEL_SCROLL_MULTIPLIER: i64 = 5;
const DOUBLE_CLICK_INTERVAL: Duration = Duration::from_millis(500);
const FLASH_DURATION: Duration = Duration::from_millis(1000);
const COPY_ERROR_FLASH_DURATION: Duration = Duration::from_millis(5000);
const AUTO_SCROLL_INTERVAL: Duration = Duration::from_millis(50);
const OSC133_PROMPT: [&str; 2] = ["\x1b]133;A\x07", "\x1b]133;A\x1b\\"];

/// Clicks, wheel, drags, and focus reports (preferred inside terminal multiplexers).
pub const ENABLE_BUTTON_MOTION_MOUSE: &str = "\x1b[?1000h\x1b[?1002h\x1b[?1004h\x1b[?1006h";
/// All pointer motion including button-free hover.
pub const ENABLE_ALL_MOTION_MOUSE: &str = "\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1004h\x1b[?1006h";
pub const DISABLE_MOUSE: &str = "\x1b[?1006l\x1b[?1004l\x1b[?1003l\x1b[?1002l\x1b[?1000l";
const FOCUS_IN: &str = "\x1b[I";
const FOCUS_OUT: &str = "\x1b[O";

/// Chooses mouse tracking mode: button-motion inside multiplexers, all-motion elsewhere.
pub fn mouse_tracking(var: &dyn Fn(&str) -> Option<String>) -> &'static str {
    let term = var("TERM").unwrap_or_default().to_lowercase();
    if var("TMUX").is_some()
        || var("ZELLIJ").is_some()
        || var("STY").is_some()
        || term.starts_with("tmux")
        || term.starts_with("screen")
    {
        ENABLE_BUTTON_MOTION_MOUSE
    } else {
        ENABLE_ALL_MOTION_MOUSE
    }
}

/// Controls whether the fullscreen viewport underlines the link under the pointer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LinkHover {
    /// Enabled outside terminal multiplexers where all-motion tracking is active.
    #[default]
    Auto,
    /// Always enabled, forcing all-motion mouse tracking even inside multiplexers.
    On,
    Off,
}

impl LinkHover {
    /// Returns `(mouse_tracking_sequence, link_hover_enabled)`.
    pub fn mouse_tracking(self, var: &dyn Fn(&str) -> Option<String>) -> (&'static str, bool) {
        let tracking = match self {
            Self::On => ENABLE_ALL_MOTION_MOUSE,
            Self::Auto | Self::Off => mouse_tracking(var),
        };
        (
            tracking,
            self != Self::Off && tracking == ENABLE_ALL_MOTION_MOUSE,
        )
    }
}

/// Strips leading OSC 133 zone markers (`A`, `B`, or `C`) from `line`.
pub fn strip_zone_prefix(line: &str) -> &str {
    let mut rest = line;
    loop {
        let Some(after) = rest.strip_prefix("\x1b]133;") else {
            return rest;
        };
        let mut chars = after.chars();
        if !matches!(chars.next(), Some('A'..='C')) {
            return rest;
        }
        let tail = chars.as_str();
        if let Some(next) = tail.strip_prefix('\x07') {
            rest = next;
        } else if let Some(next) = tail.strip_prefix("\x1b\\") {
            rest = next;
        } else {
            return rest;
        }
    }
}

/// Callback invoked to open a clicked hyperlink.
pub type UrlOpener = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone, Copy)]
enum ViewportKeyAction {
    ScrollPage(i64),
    ScrollHalf(i64),
    ScrollLine(i64),
    Prompt(i64),
    Top,
    Bottom,
}

const VIEWPORT_BINDINGS: [(&str, ViewportKeyAction); 10] = [
    ("tui.altScreen.pageUp", ViewportKeyAction::ScrollPage(-1)),
    ("tui.altScreen.pageDown", ViewportKeyAction::ScrollPage(1)),
    ("tui.altScreen.halfPageUp", ViewportKeyAction::ScrollHalf(-1)),
    ("tui.altScreen.halfPageDown", ViewportKeyAction::ScrollHalf(1)),
    ("tui.altScreen.lineUp", ViewportKeyAction::ScrollLine(-1)),
    ("tui.altScreen.lineDown", ViewportKeyAction::ScrollLine(1)),
    ("tui.altScreen.previousPrompt", ViewportKeyAction::Prompt(-1)),
    ("tui.altScreen.nextPrompt", ViewportKeyAction::Prompt(1)),
    ("tui.altScreen.top", ViewportKeyAction::Top),
    ("tui.altScreen.bottom", ViewportKeyAction::Bottom),
];

/// Component that took a mouse event and its bounding box on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MouseTarget {
    pub id: usize,
    pub origin_x: i64,
    pub origin_y: i64,
    pub width: usize,
    pub height: usize,
}

/// Result of dispatching a mouse event to a component.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MouseDispatch {
    pub result: MouseResult,
    pub target: MouseTarget,
}

/// Application-supplied mouse-aware component hit testing and dispatch.
pub trait MouseTargets {
    fn dispatch_at(&mut self, event: &MouseEvent) -> Option<MouseDispatch>;
    fn dispatch_to(&mut self, target: &MouseTarget, event: &MouseEvent) -> Option<MouseDispatch>;
}

/// Empty [`MouseTargets`] implementation.
pub struct NoMouseTargets;

impl MouseTargets for NoMouseTargets {
    fn dispatch_at(&mut self, _: &MouseEvent) -> Option<MouseDispatch> {
        None
    }

    fn dispatch_to(&mut self, _: &MouseTarget, _: &MouseEvent) -> Option<MouseDispatch> {
        None
    }
}

fn decode_button(button: u32) -> MouseButton {
    match button & 3 {
        0 => MouseButton::Left,
        1 => MouseButton::Middle,
        2 => MouseButton::Right,
        _ => MouseButton::None,
    }
}

pub fn retarget_mouse_event(event: &MouseEvent, target: &MouseTarget) -> MouseEvent {
    MouseEvent {
        x: event.screen_x - target.origin_x,
        y: event.screen_y - target.origin_y,
        width: target.width,
        height: target.height,
        ..*event
    }
}

/// Outcome of routing an input chunk through [`FullscreenViewport`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewportInput {
    Pass,
    Consumed,
    Unchanged,
    Copy(String),
    RightClickPaste,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Granularity {
    Character,
    Word,
    Line,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Point {
    row: usize,
    col: usize,
    scroll: bool,
    boundary: bool,
}

#[derive(Clone, Copy, Debug)]
struct Range {
    start: Point,
    end: Point,
}

#[derive(Clone, Copy, Debug)]
struct Click {
    at: Instant,
    count: u32,
    row: usize,
    scroll: bool,
    word_start: usize,
    word_end: usize,
}

#[derive(Clone, Copy, Debug)]
struct ScreenPoint {
    row: i64,
    col: usize,
    boundary: bool,
}

#[derive(Clone, Copy, Debug)]
struct Sgr {
    button: u32,
    x: i64,
    y: i64,
    release: bool,
}

struct Flash {
    message: String,
    until: Instant,
}

/// Transcript viewport for an alternate-screen fullscreen frame.
pub struct FullscreenViewport {
    pub view: ScrollView,
    rect: Option<Rect>,
    content: Vec<String>,
    screen: Vec<String>,
    cols: usize,
    rows: usize,
    anchor: Option<Point>,
    focus: Option<Point>,
    granularity: Granularity,
    initial: Option<Range>,
    last_click: Option<Click>,
    drag_pointer: Option<(i64, i64)>,
    auto_direction: i64,
    auto_next: Option<Instant>,
    press_active: bool,
    dragged: bool,
    scrollbar_drag: Option<i64>,
    scrollbar_hover: bool,
    indicator_rect: Option<(usize, usize, usize)>,
    flashes: Vec<Flash>,
    pub wheel_lines: i64,
    pub copy_on_select: bool,
    pub indicator: Option<String>,
    pub keep_zone_marks: bool,
    pub right_click_paste: bool,
    pub open_url: Option<UrlOpener>,
    pressed_url: Option<String>,
    pub link_hover: bool,
    pointer: Option<(usize, usize)>,
    mouse_capture: Option<MouseTarget>,
    press_target: Option<MouseTarget>,
    press_point: Option<(i64, i64)>,
    press_moved: bool,
    last_component_click: Option<(Instant, u32, usize, i64, i64)>,
}

impl Default for FullscreenViewport {
    fn default() -> Self {
        Self::new(ScrollView::new(true, Scrollbar::Auto))
    }
}

impl FullscreenViewport {
    pub fn new(view: ScrollView) -> Self {
        Self {
            view,
            rect: None,
            content: Vec::new(),
            screen: Vec::new(),
            cols: 0,
            rows: 0,
            anchor: None,
            focus: None,
            granularity: Granularity::Character,
            initial: None,
            last_click: None,
            drag_pointer: None,
            auto_direction: 0,
            auto_next: None,
            press_active: false,
            dragged: false,
            scrollbar_drag: None,
            scrollbar_hover: false,
            indicator_rect: None,
            flashes: Vec::new(),
            wheel_lines: 1,
            copy_on_select: true,
            indicator: None,
            keep_zone_marks: false,
            right_click_paste: false,
            open_url: None,
            pressed_url: None,
            link_hover: false,
            pointer: None,
            mouse_capture: None,
            press_target: None,
            press_point: None,
            press_moved: false,
            last_component_click: None,
        }
    }

    pub fn set_size(&mut self, cols: usize, rows: usize) {
        self.cols = cols;
        self.rows = rows;
    }

    pub fn viewport_top(&self) -> usize {
        self.view.scroll_top()
    }

    pub fn is_following_output(&self) -> bool {
        self.view.is_following_end()
    }

    /// Resets layout, selection, and active pointer gestures.
    pub fn reset(&mut self) {
        self.stop_auto_scroll();
        self.press_active = false;
        self.set_hover(false);
        self.scrollbar_drag = None;
        self.flashes.clear();
        self.anchor = None;
        self.focus = None;
        self.granularity = Granularity::Character;
        self.initial = None;

        self.last_click = None;
        self.pressed_url = None;
        self.pointer = None;
        self.dragged = false;
        self.rect = None;
        self.screen.clear();
        self.clear_component_gesture();
        self.mouse_capture = None;
    }

    /// Reclaims the previous content buffer for reuse without reallocating.
    pub fn take_content(&mut self) -> Vec<String> {
        std::mem::take(&mut self.content)
    }

    fn format_row(&self, line: Option<&String>) -> String {
        let Some(text) = line else {
            return String::new();
        };
        if self.keep_zone_marks {
            text.clone()
        } else {
            strip_zone_prefix(text).to_string()
        }
    }

    /// Lays out `content` into `rect`, painting the scrollbar and returning the visible rows.
    pub fn layout(&mut self, content: Vec<String>, rect: Rect) -> Vec<String> {
        self.view.update_layout(content.len(), rect.height);
        let top = self.view.scroll_top();
        let mut rows: Vec<String> = (0..rect.height)
            .map(|offset| self.format_row(content.get(top + offset)))
            .collect();
        let local = Rect { x: 0, y: 0, ..rect };
        paint_scrollbar(&self.view, local, content.len(), &mut rows, rect.width);
        self.content = content;
        self.rect = Some(rect);
        rows
    }

    /// Marks the transcript layout hidden while an overlay owns the frame.
    pub fn hide_layout(&mut self) {
        self.rect = None;
        self.pointer = None;
    }

    /// Finishes a frame with jump-to-end indicator, selection highlight, flashes, and link hover.
    pub fn finish_frame(&mut self, screen: Vec<String>, width: usize, height: usize) -> Vec<String> {
        self.cols = width;
        self.rows = height;
        let mut screen = self.composite_indicator(screen, width);
        if screen.len() > height {
            screen.drain(..screen.len() - height);
        }
        let screen = self.apply_selection(screen);
        let mut screen = self.composite_flashes(screen, width, height);
        self.underline_hovered_link(&mut screen);

        self.screen = screen
            .iter()
            .map(|line| {
                if is_image_line(line) || visible_width(line) <= width {
                    line.clone()
                } else {
                    slice_by_column(line, 0, width)
                }
            })
            .collect();
        screen
    }

    /// Displays a transient top-right flash message until `now + duration`.
    pub fn flash(&mut self, message: &str, duration: Duration, now: Instant) {
        self.flashes.push(Flash {
            message: message.to_string(),
            until: now + duration,
        });
    }

    /// Reports the result of copying a selection as a flash message.
    pub fn copied(&mut self, result: Result<(), String>, now: Instant) {
        match result {
            Ok(()) => self.flash("Copied!", FLASH_DURATION, now),
            Err(err) => {
                let message = if err.is_empty() {
                    "Copy failed".to_string()
                } else {
                    err
                };
                self.flash(&message, COPY_ERROR_FLASH_DURATION, now);
            }
        }
    }

    /// Expires scrollbar, flash, and drag auto-scroll timers due by `now`.
    pub fn poll(&mut self, now: Instant) -> bool {
        let mut changed = self.view.poll(now);
        let before = self.flashes.len();
        self.flashes.retain(|flash| flash.until > now);
        changed |= self.flashes.len() != before;
        if self.auto_next.is_some_and(|at| at <= now) {
            self.auto_next = Some(now + AUTO_SCROLL_INTERVAL);
            changed |= self.auto_scroll_tick();
        }
        changed
    }

    /// Returns the earliest deadline at which [`Self::poll`] has work.
    pub fn deadline(&self) -> Option<Instant> {
        [
            self.view.deadline(),
            self.auto_next,
            self.flashes.iter().map(|flash| flash.until).min(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub fn has_active_selection(&self) -> bool {
        self.selection_text().is_some()
    }

    /// Routes input through the viewport without custom mouse targets.
    pub fn handle_input(
        &mut self,
        data: &str,
        keys: &KeybindingsManager,
        now: Instant,
    ) -> ViewportInput {
        self.handle_input_with(data, keys, now, &mut NoMouseTargets)
    }

    /// Routes input through the viewport and application-supplied mouse targets.
    pub fn handle_input_with(
        &mut self,
        data: &str,
        keys: &KeybindingsManager,
        now: Instant,
        targets: &mut dyn MouseTargets,
    ) -> ViewportInput {
        if !is_mouse_sequence(data) {
            self.pointer = None;
        }
        if data == FOCUS_OUT {
            return self.handle_focus_out();
        }
        let ignored_mouse =
            is_mouse_sequence(data) && parse_sgr_mouse(data).is_none() && parse_wheel(data).is_none();
        if data == FOCUS_IN || ignored_mouse {
            return ViewportInput::Consumed;
        }
        if let Some((direction, col, row, button)) = parse_wheel(data) {
            return self.handle_wheel(direction, col, row, button, targets);
        }
        if let Some(parsed) = parse_sgr_mouse(data) {
            return self.handle_mouse(
                Sgr {
                    button: parsed.button,
                    x: parsed.col,
                    y: parsed.row,
                    release: parsed.release,
                },
                now,
                targets,
            );
        }
        self.handle_viewport_key(data, keys)
    }

    fn apply_viewport_action(&mut self, action: ViewportKeyAction) {
        let height = self.view.viewport_height();
        let page = height.saturating_sub(PAGE_SCROLL_OVERLAP).max(1) as i64;
        let half = (height / 2).max(1) as i64;
        match action {
            ViewportKeyAction::ScrollPage(dir) => self.scroll(dir * page),
            ViewportKeyAction::ScrollHalf(dir) => self.scroll(dir * half),
            ViewportKeyAction::ScrollLine(dir) => self.scroll(dir),
            ViewportKeyAction::Prompt(dir) => self.scroll_to_prompt(dir),
            ViewportKeyAction::Top => self.view.scroll_to_start(),
            ViewportKeyAction::Bottom => self.view.scroll_to_end(),
        }
    }

    fn handle_viewport_key(&mut self, data: &str, keys: &KeybindingsManager) -> ViewportInput {
        let release = is_key_release(data);
        let matched = VIEWPORT_BINDINGS
            .iter()
            .find(|(binding, _)| keys.matches(data, binding));
        let Some(&(_, action)) = matched else {
            return ViewportInput::Pass;
        };
        if !release {
            self.apply_viewport_action(action);
        }
        ViewportInput::Consumed
    }

    fn scroll(&mut self, lines: i64) {
        self.view.scroll_by(lines);
    }

    fn scroll_to_prompt(&mut self, direction: i64) {
        if self.rect.is_none() {
            return;
        }
        let mut row = self.view.scroll_top() as i64 + direction;
        while row >= 0 && (row as usize) < self.content.len() {
            let line = &self.content[row as usize];
            if OSC133_PROMPT.iter().any(|prefix| line.starts_with(prefix)) {
                self.view.scroll_to(row, false);
                return;
            }
            row += direction;
        }
    }

    fn composite_indicator(&mut self, mut screen: Vec<String>, width: usize) -> Vec<String> {
        self.indicator_rect = None;
        let (Some(label), Some(rect)) = (self.indicator.as_deref(), self.rect) else {
            return screen;
        };
        if !self.view.follows_end()
            || self.view.is_following_end()
            || rect.width == 0
            || rect.height == 0
        {
            return screen;
        }

        let row = rect.y + rect.height - 1;
        if row >= screen.len() || is_image_line(&screen[row]) {
            return screen;
        }

        let scrollbar_col =
            scrollbar_geometry(&self.view, rect, self.content.len(), false).map(|geom| geom.column);
        let label = truncate_to_width(label, rect.width, "", false);
        let column = rect.x + (rect.width - visible_width(&label)) / 2;
        let right = scrollbar_col.unwrap_or(rect.x + rect.width);
        let text = truncate_to_width(&label, right.saturating_sub(column), "", false);
        let text_width = visible_width(&text);
        if text_width == 0 {
            return screen;
        }

        screen[row] = composite_line(&screen[row], &text, column, text_width, width);
        self.indicator_rect = Some((row, column, text_width));
        screen
    }

    fn underline_hovered_link(&self, screen: &mut [String]) {
        let Some((row, col)) = self.pointer else {
            return;
        };
        if !self.rect.is_some_and(|rect| rect.contains(col as i64, row as i64)) {
            return;
        }
        let Some(line) = screen.get_mut(row).filter(|line| !is_image_line(line)) else {
            return;
        };
        if let Some(link) = links::link_at(line, col, true) {
            *line = links::underline_columns(line, link.start, link.end);
        }
    }

    fn composite_flashes(&self, mut screen: Vec<String>, width: usize, height: usize) -> Vec<String> {
        let skip = self.flashes.len().saturating_sub(height);
        let lines: Vec<String> = self.flashes[skip..]
            .iter()
            .map(|flash| {
                let text = truncate_to_width(&format!(" {} ", flash.message), width, "", false);
                format!("\x1b[7m{text}\x1b[27m")
            })
            .collect();
        if lines.is_empty() {
            return screen;
        }
        if screen.len() < height {
            screen.resize(height, String::new());
        }
        for (row, line) in lines.iter().enumerate() {
            let line_w = visible_width(line);
            if line_w == 0 {
                continue;
            }
            screen[row] = composite_line(&screen[row], line, width - line_w, line_w, width);
        }
        screen
    }
}

fn parse_wheel(data: &str) -> Option<(i64, i64, i64, u32)> {
    if let Some(parsed) = parse_sgr_mouse(data) {
        if parsed.button & 64 == 0 {
            return None;
        }
        return match parsed.button & 3 {
            0 => Some((-1, parsed.col, parsed.row, parsed.button)),
            1 => Some((1, parsed.col, parsed.row, parsed.button)),
            _ => None,
        };
    }
    let chars: Vec<char> = data.chars().collect();
    if chars.len() == 6 && data.starts_with("\x1b[M") {
        let button = (chars[3] as u32).wrapping_sub(32);
        if button & 64 == 0 {
            return None;
        }
        let direction = match button & 3 {
            0 => -1,
            1 => 1,
            _ => return None,
        };
        return Some((direction, chars[4] as i64 - 33, chars[5] as i64 - 33, button));
    }
    None
}

pub fn is_mouse_sequence(data: &str) -> bool {
    parse_sgr_mouse(data).is_some() || (data.chars().count() == 6 && data.starts_with("\x1b[M"))
}

/// Returns true for terminal focus reports (`\x1b[I` / `\x1b[O`).
pub fn is_focus_report(data: &str) -> bool {
    data == FOCUS_IN || data == FOCUS_OUT
}

/// Returns true on Windows outside VS Code's integrated terminal.
pub fn right_click_paste_enabled(platform: &str, var: &dyn Fn(&str) -> Option<String>) -> bool {
    platform == "win32"
        && var("TERM_PROGRAM").is_none_or(|program| program.to_lowercase() != "vscode")
}

/// Returns true for an unmodified right-button press (button 2, not release).
pub fn is_right_click_press(button: u32, release: bool) -> bool {
    !release && button == 2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_zone_prefixes() {
        assert_eq!(strip_zone_prefix("\x1b]133;A\x07\x1b]133;B\x1b\\x"), "x");
        assert_eq!(strip_zone_prefix("\x1b]133;D\x07x"), "\x1b]133;D\x07x");
        assert_eq!(strip_zone_prefix("plain"), "plain");
    }
}
