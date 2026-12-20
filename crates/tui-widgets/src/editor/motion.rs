use jsrt::{string, utf16};
use tui_input::editing::{find_word_backward, find_word_forward};

use super::Editor;
use super::wrap::{VisualLine, byte_of_u16, find_markers, find_visual_line_at};

fn is_last_visual_line(vls: &[VisualLine], idx: usize) -> bool {
    idx == vls.len() - 1 || vls[idx + 1].logical != vls[idx].logical
}

fn next_visual_after_grapheme(
    vls: &[VisualLine],
    tgt_logical: usize,
    target: usize,
    seg_end: usize,
) -> Option<usize> {
    let mut next = target + 1;
    while next < vls.len() && vls[next].logical == tgt_logical && vls[next].start < seg_end {
        next += 1;
    }
    (next < vls.len()).then_some(next)
}

fn snap_marker_boundary(spans: &[(usize, usize)], pos: usize, forward: bool) -> Option<usize> {
    for &(start, end) in spans {
        if forward && start == pos {
            return Some(end);
        }
        if !forward && end == pos {
            return Some(start);
        }
    }
    None
}

impl Editor {
    fn visual_max_col(&self, vls: &[VisualLine], idx: usize) -> usize {
        let visual = vls[idx];
        let len = utf16::len(&self.lines[visual.logical][visual.start..visual.start + visual.len]);
        if is_last_visual_line(vls, idx) {
            len
        } else {
            len.saturating_sub(1)
        }
    }

    fn current_visual_col(&self, vls: &[VisualLine], cur: VisualLine) -> usize {
        let cur_line = &self.lines[cur.logical];
        match self.snapped_from {
            Some(snap) => {
                let visual =
                    vls[find_visual_line_at(vls, cur.logical, byte_of_u16(cur_line, snap))];
                snap - utf16::len(&cur_line[..visual.start])
            }
            None => utf16::len(&cur_line[cur.start..self.cursor_col]),
        }
    }

    fn snap_wide_segment(
        &mut self,
        vls: &[VisualLine],
        current: usize,
        target: usize,
        seg: (usize, usize),
        col: usize,
    ) {
        let tgt = vls[target];
        let (index, seg_len) = seg;
        if index < tgt.start && target > current {
            let next = next_visual_after_grapheme(vls, tgt.logical, target, index + seg_len);
            if let Some(next_row) = next {
                self.move_to_visual_line(vls, current, next_row);
                return;
            }
        }
        self.snapped_from = Some(col);
        self.cursor_col = index;
    }

    fn place_cursor_u16(
        &mut self,
        vls: &[VisualLine],
        current: usize,
        target: usize,
        tgt_logical: usize,
        col: usize,
    ) {
        let line = self.lines[tgt_logical].clone();
        let mut seg_u16 = 0;

        for (index, seg) in self.graphemes(&line) {
            if seg_u16 > col {
                break;
            }
            let len = utf16::len(seg);
            if len > 1 && col < seg_u16 + len {
                self.snap_wide_segment(vls, current, target, (index, seg.len()), col);
                return;
            }
            seg_u16 += len;
        }

        self.cursor_col = byte_of_u16(&line, col);
        self.snapped_from = None;
    }

    pub(super) fn move_to_visual_line(&mut self, vls: &[VisualLine], current: usize, target: usize) {
        let (Some(&cur), Some(&tgt)) = (vls.get(current), vls.get(target)) else {
            return;
        };
        let current_col = self.current_visual_col(vls, cur);
        let move_to = self.vertical_move_column(
            current_col,
            self.visual_max_col(vls, current),
            self.visual_max_col(vls, target),
        );
        self.cursor_line = tgt.logical;
        let line = &self.lines[tgt.logical];
        let col = (utf16::len(&line[..tgt.start]) + move_to).min(utf16::len(line));
        self.place_cursor_u16(vls, current, target, tgt.logical, col);
    }

    fn vertical_move_column(
        &mut self,
        current: usize,
        source_max: usize,
        target_max: usize,
    ) -> usize {
        let target_too_short = target_max < current;
        if let Some(preferred) = self.preferred_visual_col
            && current >= source_max
        {
            if target_too_short || target_max < preferred {
                return target_max;
            }
            self.preferred_visual_col = None;
            return preferred;
        }
        if target_too_short {
            self.preferred_visual_col = Some(current);
            return target_max;
        }
        self.preferred_visual_col = None;
        current
    }

    fn move_cursor_right(&mut self, vls: &[VisualLine], current: usize) {
        let line = self.line().to_string();
        if self.cursor_col < line.len() {
            let len = self
                .graphemes(&line[self.cursor_col..])
                .first()
                .map_or(1, |seg| seg.1.len());
            self.set_cursor_col(self.cursor_col + len);
        } else if self.cursor_line + 1 < self.lines.len() {
            self.cursor_line += 1;
            self.set_cursor_col(0);
        } else if let Some(visual) = vls.get(current) {
            self.preferred_visual_col = Some(utf16::len(&line[visual.start..self.cursor_col]));
        }
    }

    fn move_cursor_left(&mut self) {
        let line = self.line().to_string();
        if self.cursor_col > 0 {
            let len = self
                .graphemes(&line[..self.cursor_col])
                .last()
                .map_or(1, |seg| seg.1.len());
            self.set_cursor_col(self.cursor_col - len);
        } else if self.cursor_line > 0 {
            self.cursor_line -= 1;
            self.set_cursor_col(self.line().len());
        }
    }

    pub(super) fn move_cursor(&mut self, delta_line: isize, delta_col: isize) {
        self.last_action = None;
        let (current, vls) = self.current_visual_line();
        if delta_line != 0 {
            let target = current as isize + delta_line;
            if target >= 0 && (target as usize) < vls.len() {
                self.move_to_visual_line(&vls, current, target as usize);
            }
        }
        if delta_col > 0 {
            self.move_cursor_right(&vls, current);
        } else if delta_col < 0 {
            self.move_cursor_left();
        }
        if self.picker.is_some() {
            self.update_autocomplete();
        }
    }

    pub(super) fn page_scroll(&mut self, direction: isize) {
        self.last_action = None;
        let page = self.max_visible_lines() as isize;
        let (current, vls) = self.current_visual_line();
        let target = (current as isize + direction * page).clamp(0, vls.len() as isize - 1) as usize;
        self.move_to_visual_line(&vls, current, target);
    }

    fn marker_spans(&self) -> Vec<(usize, usize)> {
        let ids = self.valid_ids();
        find_markers(self.line())
            .into_iter()
            .filter(|marker| marker.id.parse::<u64>().is_ok_and(|id| ids.contains(&id)))
            .map(|marker| (marker.start, marker.end))
            .collect()
    }

    fn word_target(&self, forward: bool) -> usize {
        let line = self.line();
        let spans = self.marker_spans();
        let edge = if forward {
            let rest = &line[self.cursor_col..];
            self.cursor_col + rest.len() - rest.trim_start_matches(string::is_space).len()
        } else {
            line[..self.cursor_col].trim_end_matches(string::is_space).len()
        };
        if let Some(snapped) = snap_marker_boundary(&spans, edge, forward) {
            return snapped;
        }
        let target = if forward {
            find_word_forward(line, self.cursor_col)
        } else {
            find_word_backward(line, self.cursor_col)
        };
        for &(start, end) in &spans {
            if start < target && target < end {
                return if forward { start } else { end };
            }
        }
        target
    }

    pub(super) fn word_backward_target(&self) -> usize {
        self.word_target(false)
    }

    pub(super) fn word_forward_target(&self) -> usize {
        self.word_target(true)
    }

    pub(super) fn move_word_backward(&mut self) {
        self.last_action = None;
        if self.cursor_col == 0 {
            if self.cursor_line > 0 {
                self.cursor_line -= 1;
                self.set_cursor_col(self.line().len());
            }
            return;
        }
        let target = self.word_backward_target();
        self.set_cursor_col(target);
    }

    pub(super) fn move_word_forward(&mut self) {
        self.last_action = None;
        if self.cursor_col >= self.line().len() {
            if self.cursor_line + 1 < self.lines.len() {
                self.cursor_line += 1;
                self.set_cursor_col(0);
            }
            return;
        }
        let target = self.word_forward_target();
        self.set_cursor_col(target);
    }

    fn find_char_in_line(&self, idx: usize, needle: &str, forward: bool) -> Option<usize> {
        let line = &self.lines[idx];
        if idx != self.cursor_line {
            return if forward { line.find(needle) } else { line.rfind(needle) };
        }
        if forward {
            return line
                .match_indices(needle)
                .map(|(pos, _)| pos)
                .find(|&pos| pos > self.cursor_col);
        }
        line.match_indices(needle)
            .map(|(pos, _)| pos)
            .filter(|&pos| pos < self.cursor_col || pos == 0)
            .last()
    }

    pub(super) fn jump_to_char(&mut self, needle: &str, forward: bool) {
        self.last_action = None;
        let count = self.lines.len();
        let mut idx = self.cursor_line;

        loop {
            if let Some(pos) = self.find_char_in_line(idx, needle, forward) {
                self.cursor_line = idx;
                self.set_cursor_col(pos);
                return;
            }
            match (forward, idx) {
                (true, pos) if pos + 1 < count => idx += 1,
                (false, pos) if pos > 0 => idx -= 1,
                _ => return,
            }
        }
    }
}
