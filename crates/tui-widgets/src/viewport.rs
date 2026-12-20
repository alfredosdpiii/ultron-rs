//! History/viewport split renderer and adaptive frame-pacing gate.
//!
//! Finished transcript blocks are rendered once into an append-only [`HistoryBatch`], written to
//! scrollback once, acknowledged by id, and dropped from per-frame diffing. Only the mutable
//! viewport is diffed each frame, keeping frame cost bounded by the live region.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use tui_ansi::frame::{SYNC_BEGIN, SYNC_END, extract_cursor, is_image_line, kitty_command};
use tui_ansi::kitty_image::delete_kitty_image;
use tui_ansi::render_debug::RenderDump;
use tui_ansi::screen::crop_images;
use tui_ansi::tty_writer::MAX_PENDING_OUTPUT_BYTES;
use tui_ansi::utils::{normalize_terminal_output, truncate_to_width, visible_width};

const SEGMENT_RESET: &str = "\x1b[0m\x1b]8;;\x07";
const MIN_FRAME_INTERVAL_MICROS: u64 = 33_333;
const MAX_ADAPTIVE_INTERVAL_MS: u64 = 200;
const BACKLOG_RETRY_MS: u64 = 10;

/// How a history batch reaches the terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryKind {
    /// Finalized rows appended below the retained history.
    Append,
    /// Complete ledger after a destructive reset (clears screen and scrollback first).
    Replay,
}

/// Rows written to scrollback once, identified by a monotonic id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryBatch {
    pub id: u64,
    pub rows: Vec<String>,
    pub kind: HistoryKind,
}

/// One frame: optional history to append and the complete mutable viewport.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FramePlan {
    pub history: Option<HistoryBatch>,
    pub viewport: Vec<String>,
}

/// Bytes for one frame and the history id the caller must acknowledge.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Frame {
    pub bytes: String,
    pub acknowledged: Option<u64>,
}

/// Paints [`FramePlan`]s: history is appended once above the viewport, viewport rows are diffed.
#[derive(Debug, Default)]
pub struct ViewportRenderer {
    prev: Vec<String>,
    cursor_row: usize,
    drawn: usize,
    width: usize,
    height: usize,
    accepted_history: u64,
    painted: bool,
    force_repaint: bool,
    pub show_hardware_cursor: bool,
    pub clear_on_shrink: bool,
    max_rows: usize,
    pub rows_written: usize,
    pub history_rows_written: usize,
    history_images: BTreeSet<u32>,
    pub termux: bool,
    pub trace: bool,
    redraws: Vec<String>,
    dumps: Vec<RenderDump>,
}

fn kitty_header(line: &str) -> Option<(Vec<u32>, usize)> {
    let (_, controls, _) = kitty_command(line)?;
    let mut ids = Vec::new();
    let mut rows = 1;

    for param in controls.split(',') {
        let Some((key, value)) = param.split_once('=') else {
            continue;
        };
        let Some(num) = value
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|num| (1..=0xffff_ffff).contains(num))
        else {
            continue;
        };
        match key {
            "i" => ids.push(num as u32),
            "r" => rows = num as usize,
            _ => {}
        }
    }

    Some((ids, rows))
}

fn kitty_ids(line: &str) -> Vec<u32> {
    kitty_header(line).map_or_else(Vec::new, |(ids, _)| ids)
}

fn reserved_rows(lines: &[String], index: usize, max_index: usize) -> usize {
    let rows = kitty_header(&lines[index]).map_or(1, |(_, rows)| rows);
    if rows <= 1 {
        return 1;
    }

    let max = rows
        .min((max_index + 1).saturating_sub(index))
        .min(lines.len() - index);
    let mut reserved = 1;
    while reserved < max {
        let line = &lines[index + reserved];
        if is_image_line(line) || visible_width(line) > 0 {
            break;
        }
        reserved += 1;
    }
    reserved
}

fn changed_rows(prev: &[String], rows: &[String]) -> Vec<bool> {
    let count = rows.len();
    let original: Vec<bool> = (0..count).map(|idx| prev.get(idx) != Some(&rows[idx])).collect();
    let mut changed = original.clone();

    for lines in [prev, rows] {
        for idx in 0..lines.len() {
            if kitty_ids(&lines[idx]).is_empty() {
                continue;
            }
            let end = idx + reserved_rows(lines, idx, lines.len() - 1);
            if (idx..end).any(|row| original.get(row).is_none_or(|flag| *flag)) {
                for flag in changed.iter_mut().take(end).skip(idx) {
                    *flag = true;
                }
            }
        }
    }

    changed
}

fn write_rows(out: &mut String, rows: &[String], height: usize, trailing: bool) {
    let mut idx = 0;
    while idx < rows.len() {
        if idx > 0 && !trailing {
            out.push_str("\r\n");
        }
        let line = &rows[idx];
        let reserved = if is_image_line(line) {
            reserved_rows(rows, idx, rows.len() - 1)
        } else {
            1
        };
        if reserved > 1 && reserved <= height {
            let up = reserved - 1;
            out.push_str(&"\r\n".repeat(up));
            out.push_str(&format!("\x1b[{up}A{line}\x1b[{up}B"));
            idx += reserved;
        } else {
            out.push_str(line);
            idx += 1;
        }
        if trailing {
            out.push_str("\r\n");
        }
    }
}

#[derive(Clone, Copy)]
struct RenderFlags {
    width_changed: bool,
    height_changed: bool,
    shrunk: bool,
    full: bool,
}

impl ViewportRenderer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Forces a full viewport repaint on the next frame.
    pub fn invalidate(&mut self) {
        self.force_repaint = true;
    }

    /// Deletes every Kitty image this renderer drew, in scrollback and in the viewport.
    pub fn delete_images(&mut self) -> String {
        let mut ids: BTreeSet<u32> = self.prev.iter().flat_map(|line| kitty_ids(line)).collect();
        ids.append(&mut self.history_images);
        ids.into_iter().map(delete_kitty_image).collect()
    }

    /// Returns full-redraw log entries and differential render dumps collected while `trace` is set.
    pub fn take_traces(&mut self) -> (Vec<String>, Vec<RenderDump>) {
        (std::mem::take(&mut self.redraws), std::mem::take(&mut self.dumps))
    }

    /// Rows of the last painted viewport (normalized, clamped, reset-terminated).
    pub fn viewport(&self) -> &[String] {
        &self.prev
    }

    fn prepare(line: &str, width: usize) -> String {
        if is_image_line(line) {
            return line.to_string();
        }
        let line = normalize_terminal_output(line);
        let line = if visible_width(&line) > width {
            truncate_to_width(&line, width, "", false)
        } else {
            line
        };
        line + SEGMENT_RESET
    }

    fn goto(&mut self, out: &mut String, row: usize) {
        let last = self.drawn.max(1) - 1;
        if row <= last {
            let diff = row as i64 - self.cursor_row as i64;
            if diff > 0 {
                out.push_str(&format!("\x1b[{diff}B"));
            } else if diff < 0 {
                out.push_str(&format!("\x1b[{}A", -diff));
            }
        } else {
            self.goto(out, last);
            out.push_str(&"\r\n".repeat(row - last));
            self.drawn = row + 1;
        }
        self.cursor_row = row;
    }

    fn compute_geometry_flags(
        &self,
        width: usize,
        height: usize,
        rows_len: usize,
    ) -> (bool, bool, bool) {
        let width_changed = self.painted && width != self.width;
        let height_changed = self.painted && height != self.height && !self.termux;
        let shrunk = self.painted && self.clear_on_shrink && rows_len < self.max_rows;
        (width_changed, height_changed, shrunk)
    }

    fn compute_render_flags(
        &self,
        width: usize,
        height: usize,
        rows_len: usize,
        has_history: bool,
    ) -> RenderFlags {
        let (width_changed, height_changed, shrunk) =
            self.compute_geometry_flags(width, height, rows_len);
        let full = !self.painted
            || has_history
            || width_changed
            || height_changed
            || self.force_repaint
            || shrunk;
        RenderFlags {
            width_changed,
            height_changed,
            shrunk,
            full,
        }
    }

    fn full_render_reason(
        &self,
        width: usize,
        height: usize,
        flags: RenderFlags,
    ) -> Option<String> {
        if !self.painted {
            Some("first render".to_string())
        } else if self.force_repaint {
            Some(format!("terminal width changed (-1 -> {width})"))
        } else if flags.width_changed {
            Some(format!("terminal width changed ({} -> {width})", self.width))
        } else if flags.height_changed {
            Some(format!(
                "terminal height changed ({} -> {height})",
                self.height
            ))
        } else if flags.shrunk {
            Some(format!("clearOnShrink (maxLinesRendered={})", self.max_rows))
        } else {
            None
        }
    }

    fn log_full_render(
        &mut self,
        width: usize,
        height: usize,
        rows_len: usize,
        flags: RenderFlags,
    ) {
        if !self.trace {
            return;
        }
        if let Some(reason) = self.full_render_reason(width, height, flags) {
            self.redraws.push(format!(
                "fullRender: {reason} (prev={}, new={rows_len}, height={height})",
                self.prev.len()
            ));
        }
    }

    fn clear_painted(&self, out: &mut String, height: usize) {
        if !self.painted {
            return;
        }
        let up = self.cursor_row.min(height - 1);
        if up > 0 {
            out.push_str(&format!("\x1b[{up}A"));
        }
        out.push_str("\r\x1b[J");
    }

    fn write_history(
        &mut self,
        out: &mut String,
        history: &HistoryBatch,
        width: usize,
        height: usize,
    ) {
        let prepared: Vec<String> = history
            .rows
            .iter()
            .map(|row| Self::prepare(row, width))
            .collect();
        write_rows(out, &prepared, height, true);
        self.history_images
            .extend(prepared.iter().flat_map(|line| kitty_ids(line)));
        self.history_rows_written += history.rows.len();
        self.accepted_history = history.id;
    }

    fn render_full(
        &mut self,
        out: &mut String,
        rows: &[String],
        width: usize,
        height: usize,
        history: Option<&HistoryBatch>,
        replay: bool,
    ) {
        let mut deleted: BTreeSet<u32> = self.prev.iter().flat_map(|line| kitty_ids(line)).collect();
        if replay {
            deleted.append(&mut self.history_images);
        }
        for id in deleted {
            out.push_str(&delete_kitty_image(id));
        }

        if replay {
            out.push_str("\x1b[H\x1b[2J\x1b[3J");
        } else {
            self.clear_painted(out, height);
        }

        if let Some(batch) = history {
            self.write_history(out, batch, width, height);
        }
        write_rows(out, rows, height, false);
        self.rows_written += rows.len();
        self.cursor_row = rows.len().saturating_sub(1);
        self.drawn = rows.len().max(1);
        self.max_rows = rows.len();
    }

    fn build_diff_dump(
        &self,
        changed: &[bool],
        rows: &[String],
        skip: usize,
        height: usize,
        cursor: Option<(usize, usize)>,
    ) -> Option<RenderDump> {
        if !self.trace {
            return None;
        }
        let first = changed.iter().position(|flag| *flag)?;
        let last = changed.iter().rposition(|flag| *flag).unwrap_or(first);
        let before = self.cursor_row;
        Some(RenderDump {
            first_changed: first,
            viewport_top: skip,
            cursor_row: before,
            height,
            line_diff: first as i64 - before as i64,
            hardware_cursor_row: before,
            render_end: last,
            final_cursor_row: 0,
            cursor_pos: cursor,
            new_lines: rows.to_vec(),
            previous_lines: self.prev.clone(),
            written: 0,
        })
    }

    fn row_reserved(rows: &[String], idx: usize) -> usize {
        if is_image_line(&rows[idx]) {
            reserved_rows(rows, idx, rows.len() - 1)
        } else {
            1
        }
    }

    fn write_reserved_diff_row(
        &mut self,
        out: &mut String,
        idx: usize,
        reserved: usize,
        row: &str,
    ) {
        let up = reserved - 1;
        out.push_str("\r\x1b[2K");
        for offset in 1..reserved {
            self.goto(out, idx + offset);
            out.push_str("\r\x1b[2K");
        }
        out.push_str(&format!("\x1b[{up}A{row}\x1b[{up}B"));
        self.rows_written += reserved;
    }

    fn write_diff_rows(&mut self, out: &mut String, rows: &[String], changed: &[bool]) {
        let mut idx = 0;
        while idx < rows.len() {
            if !changed[idx] {
                idx += 1;
                continue;
            }
            let reserved = Self::row_reserved(rows, idx);
            self.goto(out, idx);
            if reserved > 1 {
                self.write_reserved_diff_row(out, idx, reserved, &rows[idx]);
                idx += reserved;
                continue;
            }
            out.push_str("\r\x1b[2K");
            out.push_str(&rows[idx]);
            self.rows_written += 1;
            idx += 1;
        }
    }

    fn render_diff(
        &mut self,
        out: &mut String,
        rows: &[String],
        skip: usize,
        height: usize,
        cursor: Option<(usize, usize)>,
    ) -> Option<RenderDump> {
        self.max_rows = self.max_rows.max(rows.len());
        let changed = changed_rows(&self.prev, rows);
        let deleted: BTreeSet<u32> = self
            .prev
            .iter()
            .enumerate()
            .filter(|(idx, _)| changed.get(*idx).is_none_or(|flag| *flag))
            .flat_map(|(_, line)| kitty_ids(line))
            .collect();
        for id in deleted {
            out.push_str(&delete_kitty_image(id));
        }

        let mut dump = self.build_diff_dump(&changed, rows, skip, height, cursor);
        self.write_diff_rows(out, rows, &changed);
        if rows.len() < self.prev.len() {
            self.goto(out, rows.len());
            out.push_str("\r\x1b[J");
        }
        if let Some(dump) = &mut dump {
            dump.final_cursor_row = self.cursor_row;
        }
        dump
    }

    fn finish_cursor(
        &mut self,
        out: &mut String,
        cursor: Option<(usize, usize)>,
        row_count: usize,
    ) {
        let Some((row, col)) = cursor.filter(|_| row_count > 0) else {
            out.push_str("\x1b[?25l");
            return;
        };
        self.goto(out, row.min(row_count - 1));
        out.push_str(&format!("\x1b[{}G", col + 1));
        let vis = if self.show_hardware_cursor { "\x1b[?25h" } else { "\x1b[?25l" };
        out.push_str(vis);
    }

    /// Paints `plan` on a `width` x `height` terminal.
    pub fn render(&mut self, plan: &FramePlan, width: usize, height: usize) -> Frame {
        let height = height.max(1);
        let skip = plan.viewport.len().saturating_sub(height);
        let mut rows: Vec<String> = plan.viewport[skip..].to_vec();
        crop_images(&plan.viewport, skip, &mut rows);
        let cursor = extract_cursor(&mut rows);
        let rows: Vec<String> = rows.iter().map(|row| Self::prepare(row, width)).collect();

        let history = plan
            .history
            .as_ref()
            .filter(|batch| batch.id > self.accepted_history);
        let stale_ack = plan
            .history
            .as_ref()
            .filter(|batch| batch.id <= self.accepted_history)
            .map(|batch| batch.id);
        let replay = history.is_some_and(|batch| batch.kind == HistoryKind::Replay);
        let flags = self.compute_render_flags(width, height, rows.len(), history.is_some());
        self.log_full_render(width, height, rows.len(), flags);

        let mut out = String::from(SYNC_BEGIN);
        let dump = if flags.full {
            self.render_full(&mut out, &rows, width, height, history, replay);
            None
        } else {
            self.render_diff(&mut out, &rows, skip, height, cursor)
        };
        self.finish_cursor(&mut out, cursor, rows.len());
        out.push_str(SYNC_END);

        if let Some(mut dump) = dump {
            dump.written = out.encode_utf16().count();
            self.dumps.push(dump);
        }

        self.prev = rows;
        self.width = width;
        self.height = height;
        self.painted = true;
        self.force_repaint = false;
        Frame {
            bytes: out,
            acknowledged: history.map(|batch| batch.id).or(stale_ack),
        }
    }
}

/// Decision produced by [`RenderGate::poll`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateDecision {
    /// Nothing requested.
    Idle,
    /// Compose and paint the latest state now.
    Render,
    /// Check again after this duration (cadence or output backlog).
    Wait(Duration),
}

/// Frame pacing with output backpressure.
#[derive(Clone, Debug)]
pub struct RenderGate {
    requested: bool,
    last_render: Option<Instant>,
    last_cost: Duration,
    pub min_interval: Duration,
    pub max_adaptive: Duration,
    pub max_pending: usize,
    pub backlog_retry: Duration,
    pub skipped: usize,
}

impl Default for RenderGate {
    fn default() -> Self {
        Self {
            requested: false,
            last_render: None,
            last_cost: Duration::ZERO,
            min_interval: Duration::from_micros(MIN_FRAME_INTERVAL_MICROS),
            max_adaptive: Duration::from_millis(MAX_ADAPTIVE_INTERVAL_MS),
            max_pending: MAX_PENDING_OUTPUT_BYTES,
            backlog_retry: Duration::from_millis(BACKLOG_RETRY_MS),
            skipped: 0,
        }
    }
}

impl RenderGate {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn request(&mut self) {
        self.requested = true;
    }

    pub fn requested(&self) -> bool {
        self.requested
    }

    /// Decides at `now` whether to render; `pending` is the writer's backlog if known.
    pub fn poll(&mut self, now: Instant, pending: Option<usize>) -> GateDecision {
        if !self.requested {
            return GateDecision::Idle;
        }
        if pending.is_some_and(|bytes| bytes > self.max_pending) {
            self.skipped += 1;
            return GateDecision::Wait(self.backlog_retry);
        }
        if let Some(last) = self.last_render {
            let elapsed = now.saturating_duration_since(last);
            let floor = self
                .min_interval
                .max(self.max_adaptive.min(self.last_cost * 2));
            if elapsed < floor {
                return GateDecision::Wait(floor - elapsed);
            }
        }
        self.requested = false;
        self.last_render = Some(now);
        GateDecision::Render
    }

    /// Records how long the permitted frame took to compose and enqueue.
    pub fn rendered(&mut self, cost: Duration) {
        self.last_cost = cost;
    }
}
