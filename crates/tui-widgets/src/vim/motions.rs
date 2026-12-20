use ultron_unicode::{grapheme_indices, graphemes};

use super::{
    Desired, FindSpec, Motion, Operator, Pos, VimBuffer, VimState, first_non_blank, is_space_at,
    next_grapheme_start, pos, prev_grapheme_start,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum NavKind {
    Whitespace,
    Word,
    Delimiter,
    Cjk,
    Other,
}

fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1100..=0x11ff
            | 0x3040..=0x309f
            | 0x30a0..=0x30ff
            | 0x3130..=0x318f
            | 0x31f0..=0x31ff
            | 0x3400..=0x4dbf
            | 0x4e00..=0x9fff
            | 0xac00..=0xd7af
            | 0xf900..=0xfaff
            | 0x20000..=0x2ebef
    )
}

fn is_unicode_punct_or_symbol(ch: char) -> bool {
    if ch.is_ascii_punctuation() {
        return true;
    }
    matches!(
        ch as u32,
        0x00a1..=0x00bf
            | 0x00d7
            | 0x00f7
            | 0x2000..=0x206f
            | 0x20a0..=0x2bff
            | 0x3000..=0x303f
            | 0xff01..=0xff0f
            | 0xff1a..=0xff20
            | 0xff3b..=0xff40
            | 0xff5b..=0xff65
    )
}

fn nav_kind(cluster: &str) -> NavKind {
    let Some(ch) = cluster.chars().next() else {
        return NavKind::Other;
    };
    if ch.is_whitespace() {
        NavKind::Whitespace
    } else if ch == '_' {
        NavKind::Word
    } else if is_unicode_punct_or_symbol(ch) {
        NavKind::Delimiter
    } else if is_cjk_char(ch) {
        NavKind::Cjk
    } else if ch.is_alphanumeric() {
        NavKind::Word
    } else {
        NavKind::Other
    }
}

fn is_joiner(cluster: &str) -> bool {
    matches!(cluster.chars().next(), Some('\'' | '’' | '-' | '‐' | '‑'))
}

fn skip_left_kind(clusters: &mut Vec<&str>, byte_idx: &mut usize, kind: NavKind) {
    while clusters.last().is_some_and(|seg| nav_kind(seg) == kind) {
        *byte_idx -= clusters.pop().map_or(0, str::len);
    }
}

fn is_left_word_joiner(
    clusters: &[&str],
    cluster: &str,
    kind: NavKind,
    has_right_word: bool,
) -> bool {
    has_right_word
        && kind == NavKind::Delimiter
        && is_joiner(cluster)
        && clusters.len() >= 2
        && nav_kind(clusters[clusters.len() - 2]) == NavKind::Word
}

fn skip_left_word(clusters: &mut Vec<&str>, mut byte_idx: usize) -> usize {
    let mut has_right_word = false;
    while let Some(cluster) = clusters.last().copied() {
        let kind = nav_kind(cluster);
        if kind == NavKind::Word {
            has_right_word = true;
            byte_idx -= clusters.pop().map_or(0, str::len);
            continue;
        }
        if is_left_word_joiner(clusters, cluster, kind, has_right_word) {
            byte_idx -= clusters.pop().map_or(0, str::len);
            continue;
        }
        break;
    }
    byte_idx
}

pub(super) fn move_word_left(text: &str, cursor: usize) -> usize {
    let mut byte_idx = cursor.min(text.len());
    if byte_idx == 0 {
        return 0;
    }
    let mut clusters: Vec<&str> = graphemes(&text[..byte_idx]).collect();
    skip_left_kind(&mut clusters, &mut byte_idx, NavKind::Whitespace);
    let Some(last) = clusters.last() else {
        return byte_idx;
    };
    let kind = nav_kind(last);
    if kind == NavKind::Delimiter || kind == NavKind::Cjk {
        skip_left_kind(&mut clusters, &mut byte_idx, kind);
        return byte_idx;
    }
    if kind == NavKind::Word {
        return skip_left_word(&mut clusters, byte_idx);
    }
    byte_idx.saturating_sub(clusters.pop().map_or(0, str::len))
}

fn skip_right_kind(
    clusters: &[&str],
    mut idx: usize,
    mut byte_idx: usize,
    kind: NavKind,
) -> (usize, usize) {
    while idx < clusters.len() && nav_kind(clusters[idx]) == kind {
        byte_idx += clusters[idx].len();
        idx += 1;
    }
    (idx, byte_idx)
}

fn is_right_word_joiner(
    clusters: &[&str],
    idx: usize,
    kind: NavKind,
    has_left_word: bool,
) -> bool {
    has_left_word
        && kind == NavKind::Delimiter
        && is_joiner(clusters[idx])
        && clusters
            .get(idx + 1)
            .is_some_and(|next| nav_kind(next) == NavKind::Word)
}

fn skip_right_word(clusters: &[&str], mut idx: usize, mut byte_idx: usize) -> usize {
    let mut has_left_word = false;
    while idx < clusters.len() {
        let kind = nav_kind(clusters[idx]);
        if kind == NavKind::Word {
            has_left_word = true;
            byte_idx += clusters[idx].len();
            idx += 1;
            continue;
        }
        if is_right_word_joiner(clusters, idx, kind, has_left_word) {
            byte_idx += clusters[idx].len();
            idx += 1;
            continue;
        }
        break;
    }
    byte_idx
}

pub(super) fn move_word_right(text: &str, cursor: usize) -> usize {
    let byte_idx = cursor.min(text.len());
    if byte_idx == text.len() {
        return byte_idx;
    }
    let clusters: Vec<&str> = graphemes(&text[byte_idx..]).collect();
    let (idx, byte_idx) = skip_right_kind(&clusters, 0, byte_idx, NavKind::Whitespace);
    if idx == clusters.len() {
        return byte_idx;
    }
    let first = nav_kind(clusters[idx]);
    if first == NavKind::Delimiter || first == NavKind::Cjk {
        return skip_right_kind(&clusters, idx, byte_idx, first).1;
    }
    if first == NavKind::Word {
        return skip_right_word(&clusters, idx, byte_idx);
    }
    byte_idx + clusters[idx].len()
}

fn word_forward(text: &str, col: usize) -> usize {
    let mut next = move_word_right(text, col);
    while next < text.len() && is_space_at(text, next) {
        next += text[next..].chars().next().map_or(1, char::len_utf8);
    }
    next
}

fn word_end(text: &str, col: usize) -> usize {
    let mut from = next_grapheme_start(text, col);
    while from < text.len() && is_space_at(text, from) {
        from += text[from..].chars().next().map_or(1, char::len_utf8);
    }
    let end = move_word_right(text, from);
    col.max(prev_grapheme_start(text, end))
}

pub(super) fn quote_marks(text: &str, quote: char) -> Vec<usize> {
    let mut marks = Vec::new();
    let mut iter = text.char_indices();
    while let Some((idx, ch)) = iter.next() {
        if ch == '\\' {
            iter.next();
        } else if ch == quote {
            marks.push(idx);
        }
    }
    marks
}

pub(super) fn flatten(buf: &VimBuffer<'_>) -> (String, usize) {
    let prior_bytes: usize = (0..buf.cursor_line)
        .map(|idx| buf.line(idx).len() + 1)
        .sum();
    (buf.lines.join("\n"), buf.cursor_col + prior_bytes)
}

pub(super) fn offset_to_pos(lines: &[String], offset: usize) -> Pos {
    let mut remaining = offset;
    for (line, text) in lines.iter().enumerate() {
        if remaining <= text.len() {
            return pos(line, remaining);
        }
        remaining -= text.len() + 1;
    }
    let line = lines.len().saturating_sub(1);
    pos(line, lines.get(line).map_or(0, String::len))
}

fn bracket_match(byte: u8) -> Option<(u8, bool)> {
    Some(match byte {
        b'(' => (b')', true),
        b')' => (b'(', false),
        b'[' => (b']', true),
        b']' => (b'[', false),
        b'{' => (b'}', true),
        b'}' => (b'{', false),
        _ => return None,
    })
}

fn quote_mate(marks: &[usize], col: usize) -> Option<usize> {
    for pair in marks.as_chunks::<2>().0 {
        if col == pair[0] {
            return Some(pair[1]);
        }
        if col == pair[1] {
            return Some(pair[0]);
        }
    }
    None
}

fn find_quote_marks_at<'a>(
    double_quotes: &'a [usize],
    single_quotes: &'a [usize],
    col: usize,
) -> Option<&'a [usize]> {
    if double_quotes.contains(&col) {
        Some(double_quotes)
    } else if single_quotes.contains(&col) {
        Some(single_quotes)
    } else {
        None
    }
}

fn find_next_delimiter(
    line_bytes: &[u8],
    double_quotes: &[usize],
    single_quotes: &[usize],
    mut col: usize,
) -> usize {
    while col < line_bytes.len()
        && bracket_match(line_bytes[col]).is_none()
        && find_quote_marks_at(double_quotes, single_quotes, col).is_none()
    {
        col += 1;
    }
    col
}

fn scan_bracket_forward(
    lines: &[String],
    bytes: &[u8],
    cursor: usize,
    open: u8,
    close: u8,
) -> Option<Pos> {
    let mut depth = 0usize;
    for (idx, &byte) in bytes.iter().enumerate().skip(cursor + 1) {
        if byte == open {
            depth += 1;
        } else if byte == close {
            if depth == 0 {
                return Some(offset_to_pos(lines, idx));
            }
            depth -= 1;
        }
    }
    None
}

fn scan_bracket_backward(
    lines: &[String],
    bytes: &[u8],
    cursor: usize,
    open: u8,
    close: u8,
) -> Option<Pos> {
    let mut depth = 0usize;
    for idx in (0..cursor).rev() {
        let byte = bytes[idx];
        if byte == close {
            depth += 1;
        } else if byte == open {
            if depth == 0 {
                return Some(offset_to_pos(lines, idx));
            }
            depth -= 1;
        }
    }
    None
}

fn match_delimiter(buf: &VimBuffer<'_>) -> Option<Pos> {
    let line = buf.line(buf.cursor_line);
    let line_bytes = line.as_bytes();
    let double_quotes = quote_marks(line, '"');
    let single_quotes = quote_marks(line, '\'');
    let col = find_next_delimiter(line_bytes, &double_quotes, &single_quotes, buf.cursor_col);

    if let Some(marks) = find_quote_marks_at(&double_quotes, &single_quotes, col) {
        return quote_mate(marks, col).map(|mate_col| pos(buf.cursor_line, mate_col));
    }

    let (mate, forward) = bracket_match(*line_bytes.get(col)?)?;
    let (text, cursor) = flatten(&VimBuffer {
        lines: buf.lines,
        cursor_line: buf.cursor_line,
        cursor_col: col,
    });
    let bytes = text.as_bytes();
    if forward {
        scan_bracket_forward(buf.lines, bytes, cursor, line_bytes[col], mate)
    } else {
        scan_bracket_backward(buf.lines, bytes, cursor, mate, line_bytes[col])
    }
}

fn is_line_blank(lines: &[String], line_idx: usize) -> bool {
    lines[line_idx].trim().is_empty()
}

fn next_paragraph_line(lines: &[String], mut idx: usize, last: usize) -> usize {
    if idx < last && !is_line_blank(lines, idx) {
        while idx < last && !is_line_blank(lines, idx + 1) {
            idx += 1;
        }
        return if idx < last { idx + 1 } else { last };
    }
    while idx < last && is_line_blank(lines, idx) {
        idx += 1;
    }
    while idx < last && !is_line_blank(lines, idx) {
        idx += 1;
    }
    idx
}

fn prev_paragraph_line(lines: &[String], mut idx: usize) -> usize {
    if idx > 0 && !is_line_blank(lines, idx) {
        while idx > 0 && !is_line_blank(lines, idx - 1) {
            idx -= 1;
        }
        return idx.saturating_sub(1);
    }
    while idx > 0 && is_line_blank(lines, idx) {
        idx -= 1;
    }
    while idx > 0 && !is_line_blank(lines, idx - 1) {
        idx -= 1;
    }
    idx.saturating_sub(1)
}

fn paragraph_boundary(lines: &[String], line: usize, forward: bool) -> usize {
    if lines.is_empty() {
        return 0;
    }
    let last = lines.len() - 1;
    let clamped = line.min(last);
    if forward {
        next_paragraph_line(lines, clamped, last)
    } else {
        prev_paragraph_line(lines, clamped)
    }
}

fn nth_matching_grapheme<'a>(
    iter: impl Iterator<Item = &'a (usize, &'a str)>,
    target: &str,
    count: usize,
) -> Option<usize> {
    let mut seen = 0;
    for (idx, cluster) in iter {
        if *cluster == target {
            seen += 1;
            if seen == count {
                return Some(*idx);
            }
        }
    }
    None
}

fn find_grapheme(
    text: &str,
    from: usize,
    target: &str,
    forward: bool,
    count: usize,
) -> Option<usize> {
    if count < 1 || target.is_empty() {
        return None;
    }
    let segs: Vec<(usize, &str)> = grapheme_indices(text).collect();
    let here = segs.iter().rposition(|(idx, _)| *idx <= from);
    if forward {
        let start = here.map_or(0, |pos| pos + 1);
        nth_matching_grapheme(segs[start.min(segs.len())..].iter(), target, count)
    } else {
        let pos = here?;
        nth_matching_grapheme(segs[..pos].iter().rev(), target, count)
    }
}

fn charwise_motion(to: Pos) -> Motion {
    Motion {
        to,
        inclusive: false,
        linewise: false,
    }
}

impl VimState {
    fn vertical_motion(&mut self, key: &str, buf: &VimBuffer<'_>, count: usize) -> Motion {
        let target = if key == "j" {
            (buf.cursor_line + count).min(buf.lines.len().saturating_sub(1))
        } else {
            buf.cursor_line.saturating_sub(count)
        };
        let desired = *self.desired.get_or_insert(Desired::Col(buf.cursor_col));
        let col = match desired {
            Desired::Col(col) => col,
            Desired::Eol => usize::MAX,
        };
        Motion {
            to: pos(target, col),
            inclusive: false,
            linewise: true,
        }
    }

    fn word_forward_motion(&self, line: &str, buf: &VimBuffer<'_>, count: usize) -> Motion {
        let mut col = buf.cursor_col;
        if self.operator == Some(Operator::Change) && !is_space_at(line, col) {
            for _ in 0..count {
                col = word_end(line, col);
            }
            return Motion {
                to: pos(buf.cursor_line, col),
                inclusive: true,
                linewise: false,
            };
        }
        for _ in 0..count {
            col = word_forward(line, col);
        }
        charwise_motion(pos(buf.cursor_line, col))
    }

    fn percent_motion(&self, buf: &VimBuffer<'_>, count: usize) -> Option<Motion> {
        if !self.count.is_empty() {
            if count > 100 {
                return None;
            }
            let target = (count * buf.lines.len()).div_ceil(100).saturating_sub(1);
            return Some(Motion {
                to: pos(target, first_non_blank(buf.line(target))),
                inclusive: false,
                linewise: true,
            });
        }
        Some(Motion {
            to: match_delimiter(buf)?,
            inclusive: true,
            linewise: false,
        })
    }

    fn paragraph_motion(key: &str, buf: &VimBuffer<'_>, count: usize) -> Motion {
        let mut line_idx = buf.cursor_line;
        for _ in 0..count {
            let next = paragraph_boundary(buf.lines, line_idx, key == "}");
            if next == line_idx {
                break;
            }
            line_idx = next;
        }
        let text = buf.line(line_idx);
        let at_end = key == "}" && line_idx + 1 == buf.lines.len() && !text.trim().is_empty();
        charwise_motion(pos(line_idx, if at_end { text.len() } else { 0 }))
    }

    fn goto_line_motion(&self, buf: &VimBuffer<'_>, count: usize) -> Motion {
        let last = buf.lines.len().saturating_sub(1);
        let target = if self.count.is_empty() {
            last
        } else {
            count - 1
        };
        Motion {
            to: pos(target.min(last), 0),
            inclusive: false,
            linewise: true,
        }
    }

    fn resolve_col_motion(
        &mut self,
        key: &str,
        line: &str,
        buf: &VimBuffer<'_>,
        count: usize,
    ) -> Option<Motion> {
        let col = match key {
            "h" => (0..count).fold(buf.cursor_col, |col, _| prev_grapheme_start(line, col)),
            "l" => (0..count).fold(buf.cursor_col, |col, _| next_grapheme_start(line, col)),
            "0" => 0,
            "^" => first_non_blank(line),
            "$" => {
                self.desired = Some(Desired::Eol);
                line.len()
            }
            _ => return None,
        };
        Some(charwise_motion(pos(buf.cursor_line, col)))
    }

    fn resolve_word_motion(
        &self,
        key: &str,
        line: &str,
        buf: &VimBuffer<'_>,
        count: usize,
    ) -> Option<Motion> {
        match key {
            "w" => Some(self.word_forward_motion(line, buf, count)),
            "b" => {
                let col = (0..count).fold(buf.cursor_col, |col, _| move_word_left(line, col));
                Some(charwise_motion(pos(buf.cursor_line, col)))
            }
            "e" => Some(Motion {
                to: pos(
                    buf.cursor_line,
                    (0..count).fold(buf.cursor_col, |col, _| word_end(line, col)),
                ),
                inclusive: true,
                linewise: false,
            }),
            _ => None,
        }
    }

    fn resolve_structural_motion(
        &mut self,
        key: &str,
        buf: &VimBuffer<'_>,
        count: usize,
    ) -> Option<Motion> {
        match key {
            "j" | "k" => Some(self.vertical_motion(key, buf, count)),
            "%" => self.percent_motion(buf, count),
            "{" | "}" => Some(Self::paragraph_motion(key, buf, count)),
            "G" => Some(self.goto_line_motion(buf, count)),
            ";" | "," => self.repeat_find(key == ";", buf, count),
            _ => None,
        }
    }

    pub(super) fn resolve_motion(&mut self, key: &str, buf: &VimBuffer<'_>) -> Option<Motion> {
        let count = self.peek_count();
        let line = buf.line(buf.cursor_line);
        let key = if key == " " { "l" } else { key };
        if let Some(motion) = self.resolve_col_motion(key, line, buf, count) {
            return Some(motion);
        }
        if let Some(motion) = self.resolve_word_motion(key, line, buf, count) {
            return Some(motion);
        }
        self.resolve_structural_motion(key, buf, count)
    }

    fn repeat_find(&self, same: bool, buf: &VimBuffer<'_>, count: usize) -> Option<Motion> {
        let (spec, target) = self.last_find.clone()?;
        let forward = if same { spec.forward } else { !spec.forward };
        let text = buf.line(buf.cursor_line);
        let from = if spec.till {
            if forward {
                next_grapheme_start(text, buf.cursor_col)
            } else {
                prev_grapheme_start(text, buf.cursor_col)
            }
        } else {
            buf.cursor_col
        };
        self.seek(
            &target,
            buf,
            FindSpec {
                forward,
                till: spec.till,
            },
            count,
            from,
        )
    }

    pub(super) fn seek(
        &self,
        target: &str,
        buf: &VimBuffer<'_>,
        spec: FindSpec,
        count: usize,
        from: usize,
    ) -> Option<Motion> {
        let text = buf.line(buf.cursor_line);
        let found = find_grapheme(text, from, target, spec.forward, count)?;
        let land = match (spec.till, spec.forward) {
            (true, true) => prev_grapheme_start(text, found),
            (true, false) => next_grapheme_start(text, found),
            _ => found,
        };
        (land != buf.cursor_col).then_some(Motion {
            to: pos(buf.cursor_line, land),
            inclusive: true,
            linewise: false,
        })
    }
}
