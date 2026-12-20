//! Frame-level terminal markers shared by every painter: cursor marker, image lines,
//! synchronized output, mouse-disable escape, and Kitty graphics header parsing.

use crate::utils::visible_width;

/// Marks the hardware cursor position inside a rendered line (APC, zero width).
pub const CURSOR_MARKER: &str = "\x1b_pi:c\x07";

/// Synchronized output (DEC mode 2026): the terminal displays everything between these at once.
pub const SYNC_BEGIN: &str = "\x1b[?2026h";
pub const SYNC_END: &str = "\x1b[?2026l";

/// Escape sequence turning off all SGR/button/motion mouse tracking modes and focus reporting.
pub const DISABLE_MOUSE: &str = "\x1b[?1006l\x1b[?1004l\x1b[?1003l\x1b[?1002l\x1b[?1000l";

/// Prefix of a Kitty graphics protocol APC sequence.
pub const KITTY_PREFIX: &str = "\x1b_G";

/// Returns true for lines drawing an inline Kitty or iTerm2 image rather than text.
pub fn is_image_line(line: &str) -> bool {
    line.contains(KITTY_PREFIX) || line.contains("\x1b]1337;File=")
}

/// Strip the last [`CURSOR_MARKER`] from `lines` and return its `(row, col)`.
pub fn extract_cursor(lines: &mut [String]) -> Option<(usize, usize)> {
    for (row, line) in lines.iter_mut().enumerate().rev() {
        if let Some(idx) = line.find(CURSOR_MARKER) {
            let col = visible_width(&line[..idx]);
            line.replace_range(idx..idx + CURSOR_MARKER.len(), "");
            return Some((row, col));
        }
    }
    None
}

/// Locate the first `\x1b_G<controls>;` command, returning `(start, controls, payload_start)`.
pub fn kitty_command(line: &str) -> Option<(usize, &str, usize)> {
    let at = line.find(KITTY_PREFIX)?;
    let controls_start = at + KITTY_PREFIX.len();
    let end = controls_start + line[controls_start..].find(';')?;
    Some((at, &line[controls_start..end], end + 1))
}
