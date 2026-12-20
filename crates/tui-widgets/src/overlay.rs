//! Overlay layout and line compositing for floating panels and split panes.
//! Focus and the overlay stack stay with the owner, which passes visible overlays lowest first.

use tui_ansi::frame::is_image_line;
use tui_ansi::utils::{AnsiCodeTracker, ansi_len, grapheme_width, slice_with_width, visible_width};
use ultron_unicode::graphemes;

const SEGMENT_RESET: &str = "\x1b[0m\x1b]8;;\x07";
const DEFAULT_OVERLAY_WIDTH: i64 = 80;

/// Absolute columns/rows or a percentage of the reference size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SizeValue {
    Abs(i64),
    Percent(f64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Anchor {
    #[default]
    Center,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    TopCenter,
    BottomCenter,
    LeftCenter,
    RightCenter,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OverlayOptions {
    pub width: Option<SizeValue>,
    pub min_width: Option<i64>,
    pub max_height: Option<SizeValue>,
    pub anchor: Anchor,
    pub offset_x: i64,
    pub offset_y: i64,
    pub row: Option<SizeValue>,
    pub col: Option<SizeValue>,
    /// top, right, bottom, left
    pub margin: [i64; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverlayLayout {
    pub width: i64,
    pub row: i64,
    pub col: i64,
    pub max_height: Option<i64>,
}

fn parse_size(value: Option<SizeValue>, reference: i64) -> Option<i64> {
    value.map(|size| match size {
        SizeValue::Abs(abs) => abs,
        SizeValue::Percent(pct) => ((reference as f64 * pct) / 100.0).floor() as i64,
    })
}

fn anchor_row(anchor: Anchor, height: i64, avail: i64, top: i64) -> i64 {
    use Anchor::*;
    match anchor {
        TopLeft | TopCenter | TopRight => top,
        BottomLeft | BottomCenter | BottomRight => top + avail - height,
        LeftCenter | Center | RightCenter => top + (avail - height).div_euclid(2),
    }
}

fn anchor_col(anchor: Anchor, width: i64, avail: i64, left: i64) -> i64 {
    use Anchor::*;
    match anchor {
        TopLeft | LeftCenter | BottomLeft => left,
        TopRight | RightCenter | BottomRight => left + avail - width,
        TopCenter | Center | BottomCenter => left + (avail - width).div_euclid(2),
    }
}

/// Width, position, and height cap of an overlay of `height` rows on a `term_w` x `term_h` screen.
pub fn resolve_overlay_layout(
    opt: &OverlayOptions,
    height: i64,
    term_w: i64,
    term_h: i64,
) -> OverlayLayout {
    let [top, right, bottom, left] = opt.margin.map(|margin| margin.max(0));
    let avail_w = (term_w - left - right).max(1);
    let avail_h = (term_h - top - bottom).max(1);

    let mut width = parse_size(opt.width, term_w).unwrap_or(DEFAULT_OVERLAY_WIDTH.min(avail_w));
    if let Some(min) = opt.min_width {
        width = width.max(min);
    }
    let width = width.min(avail_w).max(1);

    let max_height = parse_size(opt.max_height, term_h).map(|cap| cap.min(avail_h).max(1));
    let eff_h = max_height.map_or(height, |cap| height.min(cap));

    let mut row = match opt.row {
        Some(SizeValue::Abs(abs_row)) => abs_row,
        Some(SizeValue::Percent(pct)) => {
            top + ((avail_h - eff_h).max(0) as f64 * (pct / 100.0)).floor() as i64
        }
        None => anchor_row(opt.anchor, eff_h, avail_h, top),
    };

    let mut col = match opt.col {
        Some(SizeValue::Abs(abs_col)) => abs_col,
        Some(SizeValue::Percent(pct)) => {
            left + ((avail_w - width).max(0) as f64 * (pct / 100.0)).floor() as i64
        }
        None => anchor_col(opt.anchor, width, avail_w, left),
    };

    row = (row + opt.offset_y).min(term_h - bottom - eff_h).max(top);
    col = (col + opt.offset_x).min(term_w - right - width).max(left);

    OverlayLayout {
        width,
        row,
        col,
        max_height,
    }
}

fn run_end(text: &str, mut index: usize) -> usize {
    while index < text.len() && ansi_len(text, index).is_none() {
        index += 1;
    }
    index
}

#[derive(Default)]
struct SegmentState {
    before: String,
    before_w: usize,
    after: String,
    after_w: usize,
    pending: String,
    after_started: bool,
    col: usize,
    tracker: AnsiCodeTracker,
}

fn segments_done(col: usize, before_end: usize, after_end: usize, after_len: usize) -> bool {
    if after_len == 0 {
        col >= before_end
    } else {
        col >= after_end
    }
}

fn push_ansi_code(
    state: &mut SegmentState,
    code: &str,
    before_end: usize,
    after_start: usize,
    after_end: usize,
) {
    state.tracker.process(code);
    if state.col < before_end {
        state.pending.push_str(code);
    } else if state.col >= after_start && state.col < after_end && state.after_started {
        state.after.push_str(code);
    }
}

fn should_append_after(
    col: usize,
    width: usize,
    after_start: usize,
    after_end: usize,
    strict_after: bool,
) -> bool {
    col >= after_start && col < after_end && (!strict_after || col + width <= after_end)
}

fn push_grapheme(
    state: &mut SegmentState,
    cluster: &str,
    before_end: usize,
    after_start: usize,
    after_end: usize,
    strict_after: bool,
) {
    let width = grapheme_width(cluster);
    if state.col < before_end && state.col + width <= before_end {
        state.before.push_str(&std::mem::take(&mut state.pending));
        state.before.push_str(cluster);
        state.before_w += width;
    } else if should_append_after(state.col, width, after_start, after_end, strict_after) {
        if !state.after_started {
            state.after.push_str(&state.tracker.active_codes());
            state.after_started = true;
        }
        state.after.push_str(cluster);
        state.after_w += width;
    }
    state.col += width;
}

fn push_grapheme_run(
    state: &mut SegmentState,
    run: &str,
    before_end: usize,
    after_start: usize,
    after_end: usize,
    after_len: usize,
    strict_after: bool,
) {
    for cluster in graphemes(run) {
        push_grapheme(state, cluster, before_end, after_start, after_end, strict_after);
        if segments_done(state.col, before_end, after_end, after_len) {
            break;
        }
    }
}

/// Content before column `before_end` and from `after_start` for `after_len` columns.
/// The trailing slice inherits styling active at `after_start`.
pub fn extract_segments(
    line: &str,
    before_end: usize,
    after_start: usize,
    after_len: usize,
    strict_after: bool,
) -> (String, usize, String, usize) {
    let mut state = SegmentState::default();
    let after_end = after_start + after_len;
    let mut index = 0;

    while index < line.len() {
        if let Some(len) = ansi_len(line, index) {
            let code = &line[index..index + len];
            push_ansi_code(&mut state, code, before_end, after_start, after_end);
            index += len;
            continue;
        }

        let end = run_end(line, index);
        push_grapheme_run(
            &mut state,
            &line[index..end],
            before_end,
            after_start,
            after_end,
            after_len,
            strict_after,
        );
        index = end;
        if segments_done(state.col, before_end, after_end, after_len) {
            break;
        }
    }

    (state.before, state.before_w, state.after, state.after_w)
}

/// Composites `overlay_line` over `base_line` at `start_col` within a `total_width` row.
pub fn composite_line(
    base_line: &str,
    overlay_line: &str,
    start_col: usize,
    overlay_width: usize,
    total_width: usize,
) -> String {
    if is_image_line(base_line) {
        return base_line.to_string();
    }

    let after_start = start_col + overlay_width;
    let after_len = total_width.saturating_sub(after_start);
    let (before, before_w, after, after_w) =
        extract_segments(base_line, start_col, after_start, after_len, true);

    let (overlay_slice, overlay_w) = slice_with_width(overlay_line, 0, overlay_width, true);
    let actual_before = start_col.max(before_w);
    let actual_overlay = overlay_width.max(overlay_w);
    let after_target = total_width.saturating_sub(actual_before + actual_overlay);

    let before_pad = " ".repeat(start_col.saturating_sub(before_w));
    let overlay_pad = " ".repeat(overlay_width.saturating_sub(overlay_w));
    let after_pad = " ".repeat(after_target.saturating_sub(after_w));
    let result = format!(
        "{before}{before_pad}{SEGMENT_RESET}{overlay_slice}{overlay_pad}{SEGMENT_RESET}{after}{after_pad}"
    );

    if visible_width(&result) <= total_width {
        result
    } else {
        slice_with_width(&result, 0, total_width, true).0
    }
}

/// Computes `(main, side)` widths for a total width; `side` is 0 while closed.
pub fn split_widths(width: usize, open: bool, side_width: usize) -> (usize, usize) {
    let total = width.max(1);
    if !open {
        return (total, 0);
    }
    let side = side_width.min(total.saturating_sub(2)).max(1);
    (total.saturating_sub(side + 1), side)
}

/// Renders `main` and `side` columns side by side with a 1-column `border` between them.
pub fn render_split(
    main: &[String],
    side: &[String],
    main_width: usize,
    side_width: usize,
    border: &str,
) -> Vec<String> {
    if side_width == 0 {
        return main.to_vec();
    }

    let total = main_width + 1 + side_width;
    let height = main.len().max(side.len());
    (0..height)
        .map(|row| {
            let main_line = main.get(row).map_or("", String::as_str);
            let side_line = side.get(row).map_or("", String::as_str);
            let line = composite_line("", main_line, 0, main_width, total);
            let line = composite_line(&line, border, main_width, 1, total);
            composite_line(&line, side_line, main_width + 1, side_width, total)
        })
        .collect()
}
