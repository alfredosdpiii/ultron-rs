//! Vim modal editing layer over [`Editor`].
//!
//! Routes keys through [`VimState`] and applies [`VimCommand`] edits while treating paste markers
//! and attachment placeholders as atomic tokens.

use tui_input::keys::{decode_printable_key, parse_key};
use ultron_unicode::{grapheme_indices, graphemes};

use crate::attachments::placeholder_spans;
use crate::editor::Editor;
use crate::vim::{
    Pos, VimBuffer, VimCommand, VimMode, VimState, last_grapheme_start, next_grapheme_start,
    visual_range,
};

struct ReplaceEntry {
    line: usize,
    col: usize,
    removed: String,
    text: String,
}

/// Mode, pending prefix, and selection line count for the status bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VimIndicator {
    pub mode: VimMode,
    pub pending: String,
    pub selected_lines: usize,
}

pub type YankFn = Box<dyn FnMut(&str)>;

/// Vim modal wrapper over an [`Editor`].
pub struct VimEditor {
    pub state: VimState,
    register: Option<String>,
    replace_log: Vec<ReplaceEntry>,
    replacing: bool,
    pub on_yank: Option<YankFn>,
}

fn nav_key(canonical: &str) -> Option<&'static str> {
    Some(match canonical {
        "up" => "k",
        "down" => "j",
        "left" => "h",
        "right" => "l",
        "home" => "0",
        "end" => "$",
        "backspace" => "h",
        "delete" => "x",
        "space" => "l",
        _ => return None,
    })
}

impl Default for VimEditor {
    fn default() -> Self {
        Self::new()
    }
}

impl VimEditor {
    /// Starts in Insert mode so typing works immediately when Vim mode is enabled.
    pub fn new() -> Self {
        let mut state = VimState::new();
        state.mode = VimMode::Insert;
        Self {
            state,
            register: None,
            replace_log: Vec::new(),
            replacing: false,
            on_yank: None,
        }
    }

    pub fn mode(&self) -> VimMode {
        self.state.mode
    }

    /// Returns the unnamed register (linewise yanks end with a newline).
    pub fn register(&self) -> Option<&str> {
        self.register.as_deref()
    }

    /// Returns true if Escape belongs to Vim rather than the outer application.
    pub fn consumes_escape(&self) -> bool {
        self.state.mode != VimMode::Normal || self.state.pending()
    }

    /// Returns the active Visual selection as `(from, to, linewise)`.
    pub fn selection(&self, editor: &Editor) -> Option<(Pos, Pos, bool)> {
        let anchor = self.state.anchor.filter(|_| self.state.visual())?;
        let (line, col) = editor.cursor();
        let linewise = self.state.mode == VimMode::VisualLine;
        let buf = VimBuffer {
            lines: editor.lines(),
            cursor_line: line,
            cursor_col: col,
        };
        let (from, to) = visual_range(&buf, anchor, linewise);
        Some((from, to, linewise))
    }

    pub fn indicator(&self, editor: &Editor) -> VimIndicator {
        VimIndicator {
            mode: self.state.mode,
            pending: self.state.pending_text(),
            selected_lines: self
                .selection(editor)
                .map_or(0, |(from, to, _)| to.line - from.line + 1),
        }
    }

    fn decode_printable(data: &str) -> Option<String> {
        decode_printable_key(data).or_else(|| {
            (!data.is_empty() && !data.chars().any(char::is_control)).then(|| data.to_string())
        })
    }

    fn handle_replace_input(
        &mut self,
        editor: &mut Editor,
        canonical: Option<&str>,
        printable: Option<&str>,
    ) -> bool {
        if matches!(canonical, Some("backspace" | "shift+backspace")) {
            self.replace_backspace(editor);
            return true;
        }
        if let Some(text) = printable {
            for cluster in graphemes(text) {
                self.overwrite(editor, cluster);
            }
            return true;
        }
        false
    }

    fn handle_mapped_or_pending(
        &mut self,
        editor: &mut Editor,
        data: &str,
        canonical: Option<&str>,
    ) -> Option<bool> {
        let pending = self.state.pending_text();
        let awaiting = pending.ends_with(['f', 'F', 't', 'T', 'r']);
        if awaiting && (canonical == Some("space") || data == " ") {
            return Some(self.run(editor, " "));
        }
        let mapped = canonical.and_then(nav_key);
        if awaiting && mapped.is_some() {
            return Some(self.run(editor, "escape"));
        }
        mapped.map(|key| self.run(editor, key))
    }

    fn feed_printable(&mut self, editor: &mut Editor, printable: &str) {
        for (idx, cluster) in grapheme_indices(printable) {
            if self.state.mode == VimMode::Replace {
                self.overwrite(editor, cluster);
                continue;
            }
            if self.run(editor, cluster) {
                continue;
            }
            editor.handle_input(&printable[idx..]);
            return;
        }
    }

    /// Routes one input sequence; returns true when Vim consumed it.
    pub fn handle_input(&mut self, editor: &mut Editor, data: &str) -> bool {
        let canonical = parse_key(data, editor.key_context());
        if canonical.as_deref() == Some("escape") {
            return !editor.is_showing_autocomplete() && self.run(editor, "escape");
        }
        if self.state.mode == VimMode::Insert {
            return false;
        }

        let printable = Self::decode_printable(data);
        if self.state.mode == VimMode::Replace
            && self.handle_replace_input(editor, canonical.as_deref(), printable.as_deref())
        {
            return true;
        }
        if let Some(handled) = self.handle_mapped_or_pending(editor, data, canonical.as_deref()) {
            return handled;
        }

        let Some(printable) = printable else {
            if self.state.pending() {
                self.run(editor, "escape");
            }
            return false;
        };
        self.feed_printable(editor, &printable);
        true
    }

    fn run(&mut self, editor: &mut Editor, key: &str) -> bool {
        let before = self.state.mode;
        let (line, col) = editor.cursor();
        let cmds = {
            let buf = VimBuffer {
                lines: editor.lines(),
                cursor_line: line,
                cursor_col: col,
            };
            self.state.handle_key(key, &buf)
        };
        let Some(cmds) = cmds else {
            return false;
        };
        self.apply(editor, &cmds);
        if before != self.state.mode
            && (before == VimMode::Replace || self.state.mode == VimMode::Replace)
        {
            self.replace_log.clear();
            self.replacing = false;
        }
        true
    }

    fn atomic_tokens(editor: &Editor, line: usize) -> Vec<(usize, usize)> {
        let mut spans = editor.paste_marker_spans_on(line);
        if let Some(text) = editor.lines().get(line) {
            spans.extend(placeholder_spans(text));
        }
        spans.sort_unstable();
        spans
    }

    fn token_at(editor: &Editor, line: usize, col: usize) -> Option<(usize, usize)> {
        Self::atomic_tokens(editor, line)
            .into_iter()
            .find(|(start, end)| *start <= col && col < *end)
    }

    fn apply_yank(&mut self, editor: &mut Editor, from: Pos, to: Pos, linewise: bool) {
        let body = slice_range(editor.lines(), from, to, linewise);
        let text = if linewise {
            format!("{body}\n")
        } else {
            body
        };
        if text.is_empty() {
            return;
        }
        self.register = Some(text.clone());
        let expanded = editor.expand_markers(&text);
        if let Some(callback) = &mut self.on_yank {
            callback(&expanded);
        }
    }

    fn apply_open_line(editor: &mut Editor, below: bool) {
        let mut lines = editor.lines().to_vec();
        let insert_at = editor.cursor().0 + usize::from(below);
        lines.insert(insert_at, String::new());
        editor.apply_edit(lines, (insert_at, 0), true);
    }

    fn apply_replace(editor: &mut Editor, from: Pos, to: Pos, text: &str) {
        let line = &editor.lines()[from.line];
        let cuts_atomic = Self::atomic_tokens(editor, from.line)
            .iter()
            .any(|(start, end)| *start < to.col && *end > from.col);
        if cuts_atomic {
            return;
        }
        let updated = format!("{}{text}{}", &line[..from.col], &line[to.col..]);
        let last = grapheme_indices(text).last().map_or(0, |(idx, _)| idx);
        let mut lines = editor.lines().to_vec();
        lines[from.line] = updated;
        editor.apply_edit(lines, (from.line, from.col + last), true);
    }

    fn apply_edit_command(&mut self, editor: &mut Editor, cmd: &VimCommand) {
        match cmd {
            VimCommand::OpenLine { below } => Self::apply_open_line(editor, *below),
            VimCommand::Paste { after, count } => self.paste(editor, *after, *count),
            VimCommand::Replace { from, to, text } => {
                Self::apply_replace(editor, *from, *to, text);
            }
            VimCommand::Join { from_line, lines } => self.join(editor, *from_line, *lines),
            VimCommand::Indent {
                from_line,
                to_line,
                out,
            } => indent(editor, *from_line, *to_line, *out),
            _ => {}
        }
    }

    fn apply_command(&mut self, editor: &mut Editor, cmd: &VimCommand) {
        match cmd {
            VimCommand::Move { to } => editor.set_cursor(to.line, to.col),
            VimCommand::Mode { .. } => self.replacing = false,
            VimCommand::Yank { from, to, linewise } => {
                self.apply_yank(editor, *from, *to, *linewise);
            }
            VimCommand::Delete {
                from, to, linewise, ..
            } => self.delete_range(editor, *from, *to, *linewise),
            VimCommand::Undo => editor.undo_edit(),
            _ => self.apply_edit_command(editor, cmd),
        }
    }

    fn apply(&mut self, editor: &mut Editor, cmds: &[VimCommand]) {
        for cmd in cmds {
            if self.state.mode == VimMode::Replace
                && !matches!(
                    cmd,
                    VimCommand::Move { .. } | VimCommand::Mode { .. } | VimCommand::Yank { .. }
                )
            {
                self.replace_log.clear();
            }
            self.apply_command(editor, cmd);
        }
        if self.state.mode == VimMode::Normal {
            let (line, col) = editor.cursor();
            let last = last_grapheme_start(&editor.lines()[line]);
            if col > last {
                editor.set_cursor(line, last);
            }
        }
    }

    fn delete_linewise(
        &mut self,
        editor: &mut Editor,
        mut lines: Vec<String>,
        from: Pos,
        to: Pos,
    ) {
        let last = to.line.min(lines.len() - 1);
        let removed = slice_range(&lines, from, to, true);
        if removed.is_empty() && from.line == last && lines.len() == 1 {
            return;
        }
        self.register = Some(format!("{removed}\n"));
        lines.drain(from.line..=last);
        if lines.is_empty() {
            lines.push(String::new());
        }
        let line = from.line.min(lines.len() - 1);
        editor.apply_edit(lines, (line, 0), true);
    }

    fn expand_atomic_bounds(editor: &Editor, from: Pos, to: Pos) -> (Pos, Pos) {
        let (mut start, mut end) = (from, to);
        if let Some((tok_start, _)) =
            Self::token_at(editor, start.line, start.col).filter(|(tok_start, _)| *tok_start < start.col)
        {
            start.col = tok_start;
        }
        if end.col > 0
            && (end.line != start.line || end.col > start.col)
            && let Some((_, tok_end)) =
                Self::token_at(editor, end.line, end.col - 1).filter(|(_, tok_end)| *tok_end > end.col)
        {
            end.col = tok_end;
        }
        (start, end)
    }

    fn delete_range(&mut self, editor: &mut Editor, from: Pos, to: Pos, linewise: bool) {
        let mut lines = editor.lines().to_vec();
        if linewise {
            self.delete_linewise(editor, lines, from, to);
            return;
        }
        let (start, end) = Self::expand_atomic_bounds(editor, from, to);
        let removed = slice_range(&lines, start, end, false);
        if removed.is_empty() {
            return;
        }
        self.register = Some(removed);
        let last = end.line.min(lines.len() - 1);
        let joined = format!(
            "{}{}",
            &lines[start.line][..start.col],
            &lines[last][end.col.min(lines[last].len())..]
        );
        lines.splice(start.line..=last, [joined]);
        editor.apply_edit(lines, (start.line, start.col), true);
    }

    fn paste(&mut self, editor: &mut Editor, after: bool, count: usize) {
        let Some(entry) = self.register.clone() else {
            return;
        };
        let mut lines = editor.lines().to_vec();
        let (line, col) = editor.cursor();

        if let Some(body) = entry.strip_suffix('\n') {
            let insert_at = if after { line + 1 } else { line };
            let payload: Vec<String> = (0..count)
                .flat_map(|_| body.split('\n').map(str::to_string))
                .collect();
            lines.splice(insert_at..insert_at, payload);
            editor.apply_edit(lines, (insert_at, 0), true);
        } else {
            let text = &lines[line];
            let insert_at = if after {
                next_grapheme_start(text, col)
            } else {
                col
            };
            let payload = entry.repeat(count);
            lines[line] = format!("{}{payload}{}", &text[..insert_at], &text[insert_at..]);
            let last = grapheme_indices(&payload)
                .last()
                .map_or(0, |(idx, _)| idx);
            editor.apply_edit(lines, (line, insert_at + last), true);
        }
    }

    fn join(&mut self, editor: &mut Editor, from_line: usize, span: usize) {
        let mut lines = editor.lines().to_vec();
        let start = from_line.min(lines.len() - 1);
        let last = (start + span.max(2) - 1).min(lines.len() - 1);
        if last <= start {
            return;
        }

        let mut text = lines[start].clone();
        let mut cursor = text.len();
        for (idx, raw) in lines.iter().enumerate().take(last + 1).skip(start + 1) {
            let mut trim = raw.len() - raw.trim_start_matches([' ', '\t']).len();
            if let Some((tok_start, _)) =
                Self::token_at(editor, idx, 0).filter(|(tok_start, _)| *tok_start < trim)
            {
                trim = tok_start;
            }
            let next = &raw[trim..];
            if idx == start + 1 {
                cursor = text.len();
            }
            let gap = if text.is_empty()
                || next.is_empty()
                || text.ends_with([' ', '\t'])
                || next.starts_with(')')
            {
                ""
            } else if text.ends_with(['.', '!', '?']) {
                "  "
            } else {
                " "
            };
            text = format!("{text}{gap}{next}");
        }

        lines.splice(start..=last, [text]);
        editor.apply_edit(lines, (start, cursor), true);
    }

    fn overwrite(&mut self, editor: &mut Editor, cluster: &str) {
        let (line_idx, col) = editor.cursor();
        if Self::token_at(editor, line_idx, col).is_some() {
            return;
        }
        let line = editor.lines()[line_idx].clone();
        if !self.replacing {
            self.replace_log.clear();
        }
        let end = if col >= line.len() {
            col
        } else {
            next_grapheme_start(&line, col)
        };
        self.replace_log.push(ReplaceEntry {
            line: line_idx,
            col,
            removed: line[col..end].to_string(),
            text: cluster.to_string(),
        });

        let mut lines = editor.lines().to_vec();
        lines[line_idx] = format!("{}{cluster}{}", &line[..col], &line[end..]);
        editor.apply_edit(lines, (line_idx, col + cluster.len()), !self.replacing);
        self.replacing = true;
    }

    fn replace_backspace(&mut self, editor: &mut Editor) {
        if !self.replacing {
            self.replace_log.clear();
            return;
        }
        let Some(entry) = self.replace_log.pop() else {
            return;
        };
        let line = editor.lines()[entry.line].clone();
        let still =
            line.get(entry.col..entry.col + entry.text.len()) == Some(entry.text.as_str());
        let at_cursor = editor.cursor() == (entry.line, entry.col + entry.text.len());
        if !still {
            return;
        }
        if !at_cursor {
            self.replace_log.push(entry);
            return;
        }
        let mut lines = editor.lines().to_vec();
        lines[entry.line] = format!(
            "{}{}{}",
            &line[..entry.col],
            entry.removed,
            &line[entry.col + entry.text.len()..]
        );
        editor.apply_edit(lines, (entry.line, entry.col), false);
    }
}

fn line_at(lines: &[String], idx: usize) -> &str {
    lines.get(idx).map_or("", String::as_str)
}

fn clamp_col(text: &str, col: usize) -> usize {
    col.min(text.len())
}

fn slice_range(lines: &[String], from: Pos, to: Pos, linewise: bool) -> String {
    if linewise {
        let last = to.line.min(lines.len().saturating_sub(1));
        return lines[from.line..=last].join("\n");
    }
    if from.line == to.line {
        let line = line_at(lines, from.line);
        let start = clamp_col(line, from.col);
        return line[start..clamp_col(line, to.col).max(start)].to_string();
    }
    let first = line_at(lines, from.line);
    let mut parts = vec![first[clamp_col(first, from.col)..].to_string()];
    for idx in from.line + 1..to.line {
        parts.push(line_at(lines, idx).to_string());
    }
    let last = line_at(lines, to.line);
    parts.push(last[..clamp_col(last, to.col)].to_string());
    parts.join("\n")
}

fn indent(editor: &mut Editor, from_line: usize, to_line: usize, out: bool) {
    let mut lines = editor.lines().to_vec();
    let first = from_line.min(lines.len() - 1);
    let last = to_line.min(lines.len() - 1).max(first);
    let mut changed = false;

    for line in &mut lines[first..=last] {
        let next = if !out {
            if line.is_empty() {
                line.clone()
            } else if line.starts_with('\t') {
                format!("\t{line}")
            } else {
                format!("  {line}")
            }
        } else if let Some(rest) = line.strip_prefix('\t') {
            rest.to_string()
        } else {
            let spaces = line.len() - line.trim_start_matches(' ').len();
            line[spaces.min(2)..].to_string()
        };
        changed |= next != *line;
        *line = next;
    }

    if !changed {
        return;
    }
    let col = lines[first].len() - lines[first].trim_start().len();
    editor.apply_edit(lines, (first, col), true);
}
