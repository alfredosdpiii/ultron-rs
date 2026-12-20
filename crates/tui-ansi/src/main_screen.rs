//! Main-screen TUI lifecycle: raw mode, differential rendering, and hardware cursor row
//! tracking so stopping leaves the cursor below the last drawn line.

use std::io::{Stdout, Write};

use crate::renderer::Renderer;
use crate::terminal::{Terminal, size};

pub struct MainScreen {
    terminal: Terminal<Stdout>,
    renderer: Renderer,
    /// Current hardware cursor row within the rendered document.
    cursor_row: i64,
}

impl MainScreen {
    /// Enter raw mode on the process terminal and hide the cursor.
    pub fn start() -> std::io::Result<MainScreen> {
        let mut terminal = Terminal::new(std::io::stdout());
        terminal.start(true)?;
        terminal.hide_cursor()?;
        Ok(MainScreen {
            terminal,
            renderer: Renderer::new(),
            cursor_row: 0,
        })
    }

    /// Terminal dimensions, clamped to at least 1x1.
    pub fn size() -> (usize, usize) {
        let (width, height) = size();
        (width.max(1) as usize, height.max(1) as usize)
    }

    /// Paint `lines` using the current terminal dimensions.
    pub fn paint(&mut self, lines: Vec<String>) {
        let (width, height) = Self::size();
        if let Ok(out) = self.renderer.render(lines, width, height) {
            track(&mut self.cursor_row, &out);
            let _ = self.terminal.write(&out);
        }
    }

    /// Move below the last line, restore cursor visibility, and leave raw mode.
    pub fn stop(&mut self) {
        let len = self.renderer.previous_lines().len() as i64;
        if len > 0 {
            let mut out = String::from(" ");
            let diff = len - self.cursor_row;
            if diff > 0 {
                out.push_str(&format!("\x1b[{diff}B"));
            } else if diff < 0 {
                out.push_str(&format!("\x1b[{}A", -diff));
            }
            out.push_str("\r\n");
            let _ = self.terminal.write(&out);
        }
        let _ = self.terminal.show_cursor();
        let _ = self.terminal.stop();
        let _ = std::io::stdout().flush();
    }
}

fn step_csi_move(row: &mut i64, out: &str, start: usize) -> usize {
    let bytes = out.as_bytes();
    let mut end = start + 2;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    if end > start + 2 && end < bytes.len() {
        let count: i64 = out[start + 2..end].parse().unwrap_or(0);
        match bytes[end] {
            b'A' => *row -= count,
            b'B' => *row += count,
            _ => {}
        }
    }
    end
}

/// Advance `row` across vertical cursor moves (`\x1b[nA`, `\x1b[nB`, newlines, clear-to-home).
fn track(row: &mut i64, out: &str) {
    let bytes = out.as_bytes();
    let mut pos = 0;
    while pos < bytes.len() {
        if bytes[pos] == b'\n' {
            *row += 1;
            pos += 1;
            continue;
        }
        if bytes[pos..].starts_with(b"\x1b[2J\x1b[H") {
            *row = 0;
            pos += 7;
            continue;
        }
        if bytes[pos] == 0x1b && bytes.get(pos + 1) == Some(&b'[') {
            pos = step_csi_move(row, out, pos);
            continue;
        }
        pos += 1;
    }
}
