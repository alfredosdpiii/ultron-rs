//! Full-screen (alternate screen) presentation: vertical stack size allocation,
//! follow-end viewport layout, and row-diffing alternate-screen painting.

use crate::frame::{
    CURSOR_MARKER, DISABLE_MOUSE, SYNC_BEGIN, SYNC_END, extract_cursor, is_image_line,
};
use crate::kitty_image::*;
use crate::utils::{truncate_to_width, visible_width};

/// One child of a vertical stack.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StackEntry {
    /// `None` means `"auto"` (intrinsic rendered height).
    pub basis: Option<usize>,
    pub grow: usize,
    /// `None` uses the default shrink weight of 1.
    pub shrink: Option<usize>,
    pub min_size: usize,
    pub max_size: Option<usize>,
}

fn clamp_size(size: usize, entry: &StackEntry) -> usize {
    let max = entry.max_size.unwrap_or(usize::MAX).max(entry.min_size);
    size.clamp(entry.min_size, max)
}

fn entry_eligible(size: usize, entry: &StackEntry, grow: bool) -> bool {
    if grow {
        entry.grow > 0 && size < entry.max_size.unwrap_or(usize::MAX)
    } else {
        entry.shrink.unwrap_or(1) > 0 && size > entry.min_size
    }
}

fn entry_weight(size: usize, entry: &StackEntry, grow: bool) -> usize {
    if grow {
        entry.grow
    } else {
        entry.shrink.unwrap_or(1) * size.max(1)
    }
}

fn distribution_candidates(
    sizes: &[usize],
    entries: &[StackEntry],
    grow: bool,
) -> Vec<(usize, usize)> {
    entries
        .iter()
        .enumerate()
        .filter(|&(idx, entry)| entry_eligible(sizes[idx], entry, grow))
        .map(|(idx, entry)| (idx, entry_weight(sizes[idx], entry, grow)))
        .collect()
}

fn entry_capacity(size: usize, entry: &StackEntry, grow: bool) -> usize {
    if grow {
        entry.max_size.unwrap_or(usize::MAX) - size
    } else {
        size - entry.min_size
    }
}

fn distribute_pass(
    sizes: &mut [usize],
    entries: &[StackEntry],
    candidates: &[(usize, usize)],
    remaining: &mut usize,
    total: usize,
    grow: bool,
) -> usize {
    let mut distributed = 0;
    for &(idx, weight) in candidates {
        if *remaining == 0 {
            break;
        }
        let proposed = (*remaining * weight / total).max(1);
        let capacity = entry_capacity(sizes[idx], &entries[idx], grow);
        let delta = (*remaining).min(proposed).min(capacity);
        if delta == 0 {
            continue;
        }
        if grow {
            sizes[idx] += delta;
        } else {
            sizes[idx] -= delta;
        }
        *remaining -= delta;
        distributed += delta;
    }
    distributed
}

fn distribute(sizes: &mut [usize], entries: &[StackEntry], amount: usize, grow: bool) {
    let mut remaining = amount;
    while remaining > 0 {
        let candidates = distribution_candidates(sizes, entries, grow);
        if candidates.is_empty() {
            return;
        }
        let total: usize = candidates.iter().map(|&(_, weight)| weight).sum();
        if distribute_pass(sizes, entries, &candidates, &mut remaining, total, grow) == 0 {
            return;
        }
    }
}

/// Allocate stack child heights from each entry's basis (or `intrinsic`), grown or shrunk to
/// fill `available`.
pub fn allocate_stack_sizes(
    entries: &[StackEntry],
    intrinsic: &[usize],
    available: Option<usize>,
) -> Vec<usize> {
    let mut sizes: Vec<usize> = entries
        .iter()
        .enumerate()
        .map(|(idx, entry)| {
            let base = entry
                .basis
                .unwrap_or_else(|| intrinsic.get(idx).copied().unwrap_or(0));
            clamp_size(base, entry)
        })
        .collect();
    let Some(available) = available else {
        return sizes;
    };
    let total: usize = sizes.iter().sum();
    if total < available {
        distribute(&mut sizes, entries, available - total, true);
    } else if total > available {
        distribute(&mut sizes, entries, total - available, false);
    }
    sizes
}

/// Lay out rendered `children` in `height` rows; `scroll_end[i]` keeps the tail of an
/// overflowing child instead of its head.
pub fn stack_lines(
    children: Vec<Vec<String>>,
    entries: &[StackEntry],
    scroll_end: &[bool],
    height: usize,
) -> Vec<String> {
    let intrinsic: Vec<usize> = children.iter().map(Vec::len).collect();
    let sizes = allocate_stack_sizes(entries, &intrinsic, Some(height));
    let mut lines = Vec::with_capacity(height);
    for (idx, (child, size)) in children.into_iter().zip(sizes).enumerate() {
        let skip = if scroll_end.get(idx).copied().unwrap_or(false) {
            child.len().saturating_sub(size)
        } else {
            0
        };
        let mut shown: Vec<String> = child.iter().skip(skip).take(size).cloned().collect();
        crop_images(&child, skip, &mut shown);
        let pad = size - shown.len();
        lines.extend(shown);
        lines.extend(std::iter::repeat_n(String::new(), pad));
    }
    lines
}

/// Crop Kitty images that extend past the bottom or scrolled past the top of `shown`.
pub fn crop_images(child: &[String], skip: usize, shown: &mut [String]) {
    let height = shown.len() as i64;
    for (row, line) in shown.iter_mut().enumerate() {
        if let Some(metadata) = kitty_image_metadata(line) {
            let visible = i64::from(metadata.rows).min(height - row as i64);
            if visible < i64::from(metadata.rows) {
                *line = crop_kitty_image_line(line, 0, visible);
            }
        }
    }
    if skip == 0 || shown.is_empty() {
        return;
    }
    for image_row in (0..skip).rev() {
        let line = &child[image_row];
        if let Some(metadata) = kitty_image_metadata(line) {
            let hidden = (skip - image_row) as i64;
            let rows = i64::from(metadata.rows);
            if hidden < rows {
                shown[0] = crop_kitty_image_line(line, hidden, height.min(rows - hidden));
            }
            break;
        }
        if !line.is_empty() {
            break;
        }
    }
}

const ENTER_ALT_SCREEN: &str = "\x1b[?1049h";
const EXIT_ALT_SCREEN: &str = "\x1b[?1049l";
const DISABLE_AUTOWRAP: &str = "\x1b[?7l";
const ENABLE_AUTOWRAP: &str = "\x1b[?7h";
const SEGMENT_RESET: &str = "\x1b[0m\x1b]8;;\x07";

const MAX_OFFSCREEN_IMAGES: usize = 16;
const MAX_OFFSCREEN_BYTES: usize = 32 * 1024 * 1024;
const MAX_OFFSCREEN_DECODED: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
struct Uploaded {
    generation: u64,
    transmission_bytes: usize,
    decoded_bytes: u64,
}

/// Alternate-screen painter that rewrites only changed rows and reuses uploaded Kitty images.
#[derive(Default)]
pub struct AltScreen {
    previous: Vec<String>,
    width: usize,
    height: usize,
    pub show_hardware_cursor: bool,
    pub full_redraws: usize,
    pub image_protocol: Option<ImageProtocol>,
    /// WezTerm requires clearing rows before drawing Kitty images.
    pub wezterm: bool,
    /// Uploaded Kitty images, least recently shown first.
    uploaded: Vec<(u32, Uploaded)>,
}

impl AltScreen {
    pub fn new() -> Self {
        Self::default()
    }

    fn kitty(&self) -> bool {
        self.image_protocol == Some(ImageProtocol::Kitty)
    }

    fn delete_images(&self) -> &'static str {
        if self.kitty() {
            DELETE_ALL_KITTY_IMAGES
        } else {
            ""
        }
    }

    /// Switch to the alternate screen with autowrap disabled, cleared, and cursor hidden.
    pub fn enter(&mut self) -> String {
        self.enter_with_mouse("")
    }

    /// [`AltScreen::enter`] with additional mouse-tracking enable sequences.
    pub fn enter_with_mouse(&mut self, mouse: &str) -> String {
        self.previous.clear();
        self.uploaded.clear();
        format!("{ENTER_ALT_SCREEN}{DISABLE_AUTOWRAP}{mouse}\x1b[2J\x1b[H\x1b[?25l")
    }

    /// Disable mouse tracking and restore autowrap before exiting or handing over the terminal.
    pub fn release_mouse() -> String {
        format!("{SYNC_BEGIN}{DISABLE_MOUSE}{ENABLE_AUTOWRAP}{SYNC_END}")
    }

    fn record_kitty_line(&mut self, line: &str, visible: &mut Vec<u32>) -> String {
        let Some(placement) = kitty_image_placement(line) else {
            return line.to_string();
        };
        visible.push(placement.image_id);
        let pos = self
            .uploaded
            .iter()
            .position(|(id, _)| *id == placement.image_id);
        let cached = pos.map(|idx| self.uploaded.remove(idx).1);
        let entry = Uploaded {
            generation: placement.transmission_generation,
            transmission_bytes: placement.transmission_bytes,
            decoded_bytes: placement.estimated_decoded_bytes,
        };
        self.uploaded.push((placement.image_id, entry));
        if cached.is_some_and(|item| item.generation == placement.transmission_generation) {
            placement.replacement_line
        } else {
            line.to_string()
        }
    }

    fn record_visible_kitty(&mut self, screen: &[String]) -> (Vec<String>, Vec<u32>) {
        let mut visible = Vec::new();
        let lines = screen
            .iter()
            .map(|line| self.record_kitty_line(line, &mut visible))
            .collect();
        (lines, visible)
    }

    fn evict_offscreen_kitty(&mut self, visible: &[u32]) -> String {
        let (mut count, mut transmitted, mut decoded) = self
            .uploaded
            .iter()
            .filter(|(id, _)| !visible.contains(id))
            .fold((0usize, 0usize, 0u64), |(cnt, trans, dec), (_, item)| {
                (
                    cnt + 1,
                    trans + item.transmission_bytes,
                    dec + item.decoded_bytes,
                )
            });
        let mut deletion = String::new();
        let mut idx = 0;
        while idx < self.uploaded.len() {
            let within_budget = count <= MAX_OFFSCREEN_IMAGES
                && transmitted <= MAX_OFFSCREEN_BYTES
                && decoded <= MAX_OFFSCREEN_DECODED;
            if within_budget {
                break;
            }
            let (id, cached) = self.uploaded[idx];
            if visible.contains(&id) {
                idx += 1;
                continue;
            }
            deletion.push_str(&delete_kitty_image(id));
            self.uploaded.remove(idx);
            count -= 1;
            transmitted -= cached.transmission_bytes;
            decoded -= cached.decoded_bytes;
        }
        deletion
    }

    fn prepare_kitty(&mut self, screen: &[String]) -> (Vec<String>, String) {
        let (lines, visible) = self.record_visible_kitty(screen);
        let deletion = self.evict_offscreen_kitty(&visible);
        (lines, deletion)
    }

    fn format_screen(
        lines: &[String],
        width: usize,
        height: usize,
    ) -> (Vec<String>, Option<(usize, usize)>) {
        let mut lines: Vec<String> = lines.iter().take(height).cloned().collect();
        let cursor = extract_cursor(&mut lines);
        let mut screen: Vec<String> = Vec::with_capacity(height);
        for mut line in lines {
            if is_image_line(&line) {
                screen.push(line);
                continue;
            }
            if visible_width(&line) > width {
                line = truncate_to_width(&line, width, "", false);
            }
            screen.push(format!("{line}{SEGMENT_RESET}"));
        }
        screen.resize(height, SEGMENT_RESET.to_string());
        (screen, cursor)
    }

    fn row_image_changed(before: Option<&String>, line: &str) -> bool {
        let changed = before.is_none_or(|prev| prev != line);
        changed && (is_image_line(line) || before.is_some_and(|prev| is_image_line(prev)))
    }

    fn images_changed(&self, screen: &[String]) -> bool {
        screen
            .iter()
            .enumerate()
            .any(|(row, line)| Self::row_image_changed(self.previous.get(row), line))
    }

    fn prepare_frame(&mut self, screen: &[String], redraw_images: bool) -> (Vec<String>, String) {
        if redraw_images && self.kitty() {
            self.prepare_kitty(screen)
        } else {
            (screen.to_vec(), String::new())
        }
    }

    fn emit_clear_sequences(
        &mut self,
        out: &mut String,
        full: bool,
        images_changed: bool,
        had_uploaded: bool,
    ) {
        if full {
            self.full_redraws += 1;
            out.push_str(if self.kitty() && had_uploaded {
                DELETE_ALL_KITTY_PLACEMENTS
            } else {
                self.delete_images()
            });
            out.push_str("\x1b[2J");
        } else if images_changed {
            match self.image_protocol {
                Some(ImageProtocol::Iterm2) => out.push_str("\x1b[2J"),
                Some(ImageProtocol::Kitty) => out.push_str(DELETE_ALL_KITTY_PLACEMENTS),
                None => {}
            }
        }
    }

    fn row_unchanged(&self, screen: &[String], row: usize, redraw_images: bool) -> bool {
        !redraw_images && self.previous.get(row) == Some(&screen[row])
    }

    fn should_clear_first(&self, screen: &[String], redraw_images: bool) -> bool {
        redraw_images
            && self.kitty()
            && self.wezterm
            && screen.iter().any(|line| is_image_line(line))
    }

    fn clear_changed_rows(
        &self,
        out: &mut String,
        screen: &[String],
        height: usize,
        redraw_images: bool,
    ) {
        for row in 0..height {
            if !self.row_unchanged(screen, row, redraw_images) {
                out.push_str(&format!("\x1b[{};1H\x1b[2K", row + 1));
            }
        }
    }

    fn write_screen_rows(
        &self,
        out: &mut String,
        screen: &[String],
        prepared: &[String],
        height: usize,
        redraw_images: bool,
    ) {
        let clear_first = self.should_clear_first(screen, redraw_images);
        if clear_first {
            self.clear_changed_rows(out, screen, height, redraw_images);
        }
        for (row, line) in prepared.iter().enumerate().take(height) {
            if self.row_unchanged(screen, row, redraw_images) {
                continue;
            }
            let clear = if clear_first { "" } else { "\x1b[2K" };
            out.push_str(&format!("\x1b[{};1H{clear}{line}", row + 1));
        }
    }

    fn write_cursor(&self, out: &mut String, cursor: Option<(usize, usize)>, width: usize) {
        match cursor {
            Some((row, col)) => {
                out.push_str(&format!("\x1b[{};{}H", row + 1, col.min(width) + 1));
                let visibility = if self.show_hardware_cursor {
                    "\x1b[?25h"
                } else {
                    "\x1b[?25l"
                };
                out.push_str(visibility);
            }
            None => out.push_str("\x1b[?25l"),
        }
    }

    /// Paint one frame of `height` rows; a cursor marker places the hardware cursor.
    pub fn paint(&mut self, lines: &[String], width: usize, height: usize) -> String {
        let (screen, cursor) = Self::format_screen(lines, width, height);
        let full = self.width != width || self.height != height || self.previous.is_empty();
        let images_changed = self.images_changed(&screen);
        let redraw_images = full || images_changed;
        let had_uploaded = !self.uploaded.is_empty();
        let (prepared, evicted) = self.prepare_frame(&screen, redraw_images);
        let mut out = String::from(SYNC_BEGIN);
        self.emit_clear_sequences(&mut out, full, images_changed, had_uploaded);
        out.push_str(&evicted);
        self.write_screen_rows(&mut out, &screen, &prepared, height, redraw_images);
        self.write_cursor(&mut out, cursor, width);
        out.push_str(SYNC_END);
        self.previous = screen;
        self.width = width;
        self.height = height;
        out
    }

    /// Leave the alternate screen and print `document` on the main screen.
    pub fn exit(&mut self, document: &[String], width: usize) -> String {
        let mut out = if self.kitty() {
            format!("{SYNC_BEGIN}{DELETE_ALL_KITTY_IMAGES}{SYNC_END}")
        } else {
            String::new()
        };
        self.uploaded.clear();
        out.push_str(&format!("{SYNC_BEGIN}{EXIT_ALT_SCREEN}{DISABLE_AUTOWRAP}"));
        for (row, line) in document.iter().enumerate() {
            let mut line = line.replace(CURSOR_MARKER, "");
            let image = is_image_line(&line);
            if !image && visible_width(&line) > width {
                line = truncate_to_width(&line, width, "", false);
            }
            if row > 0 {
                out.push_str("\r\n");
            }
            let suffix = if image { "" } else { SEGMENT_RESET };
            out.push_str(&format!("\r\x1b[2K{line}{suffix}"));
        }
        out.push_str(&format!("\x1b[0m{ENABLE_AUTOWRAP}\r\n\x1b[?25h{SYNC_END}"));
        self.previous.clear();
        out
    }
}
