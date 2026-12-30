use super::types::{FileChangeStatus, FileDiff, VcsDiffHunk, VcsDiffLine, VcsDiffLineKind};

pub fn hash_line_content(line: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in line.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn parse_range_pair(spec: &str) -> Option<(u32, u32)> {
    match spec.split_once(',') {
        Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
        None => Some((spec.parse().ok()?, 1)),
    }
}

fn parse_hunk_header(line: &str) -> Option<(u32, u32, u32, u32)> {
    let range_part = line.strip_prefix("@@ -")?.split(" @@").next()?;
    let (old_part, new_part) = range_part.split_once(" +")?;
    let (old_start, old_count) = parse_range_pair(old_part)?;
    let (new_start, new_count) = parse_range_pair(new_part)?;
    Some((old_start, old_count, new_start, new_count))
}

fn strip_diff_prefix(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"');
    for prefix in ["a/", "b/", "i/", "w/", "c/", "o/"] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return rest.to_owned();
        }
    }
    trimmed.to_owned()
}

fn parse_git_diff_header_paths(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("diff --git ")?;
    if let Some((left, right)) = rest.split_once(" b/") {
        return Some((strip_diff_prefix(left), strip_diff_prefix(right)));
    }
    let mut parts = rest.split_whitespace();
    Some((strip_diff_prefix(parts.next()?), strip_diff_prefix(parts.next()?)))
}

fn compact_lines_of_kind(hunks: &[VcsDiffHunk], target: VcsDiffLineKind) -> (bool, String) {
    let mut saw = false;
    let mut out = String::new();
    for line in hunks.iter().flat_map(|h| &h.lines).filter(|l| l.kind == target) {
        saw = true;
        out.extend(line.content.chars().filter(|c| !c.is_whitespace()));
    }
    (saw, out)
}

fn check_whitespace_only(hunks: &[VcsDiffHunk]) -> bool {
    let (saw_rm, removed) = compact_lines_of_kind(hunks, VcsDiffLineKind::Removed);
    let (saw_add, added) = compact_lines_of_kind(hunks, VcsDiffLineKind::Added);
    (saw_rm || saw_add) && removed == added
}

struct FileDiffBuilder {
    path: String,
    old_path: Option<String>,
    status: FileChangeStatus,
    is_binary: bool,
    truncated: bool,
    truncation_reason: Option<String>,
    total_bytes: usize,
    total_lines: usize,
    hunks: Vec<VcsDiffHunk>,
    current_hunk: Option<VcsDiffHunk>,
    old_cursor: u32,
    new_cursor: u32,
    revision_id: String,
}

impl FileDiffBuilder {
    fn new(old_p: String, new_p: String, revision_id: &str) -> Self {
        let old_path = (old_p != new_p).then_some(old_p);
        Self {
            path: new_p,
            old_path,
            status: FileChangeStatus::Modified,
            is_binary: false,
            truncated: false,
            truncation_reason: None,
            total_bytes: 0,
            total_lines: 0,
            hunks: Vec::new(),
            current_hunk: None,
            old_cursor: 0,
            new_cursor: 0,
            revision_id: revision_id.to_owned(),
        }
    }

    fn flush_hunk(&mut self) {
        if let Some(hunk) = self.current_hunk.take() {
            self.hunks.push(hunk);
        }
    }

    fn apply_header_meta(&mut self, line: &str) -> bool {
        if let Some(old_name) = line.strip_prefix("rename from ") {
            self.status = FileChangeStatus::Renamed;
            self.old_path = Some(old_name.trim().to_owned());
        } else if let Some(new_name) = line.strip_prefix("rename to ") {
            self.status = FileChangeStatus::Renamed;
            self.path = new_name.trim().to_owned();
        } else if let Some(old_name) = line.strip_prefix("copy from ") {
            self.status = FileChangeStatus::Copied;
            self.old_path = Some(old_name.trim().to_owned());
        } else if let Some(new_name) = line.strip_prefix("copy to ") {
            self.status = FileChangeStatus::Copied;
            self.path = new_name.trim().to_owned();
        } else if line.starts_with("new file mode ") {
            self.status = FileChangeStatus::Added;
        } else if line.starts_with("deleted file mode ") {
            self.status = FileChangeStatus::Deleted;
        } else if (line.starts_with("Binary files ") && line.ends_with(" differ")) || line == "GIT binary patch" {
            self.is_binary = true;
        } else {
            return line.starts_with("--- ") || line.starts_with("+++ ") || line.starts_with("index ");
        }
        true
    }

    fn start_hunk(&mut self, line: &str) {
        self.flush_hunk();
        let Some((old_start, old_count, new_start, new_count)) = parse_hunk_header(line) else {
            return;
        };
        self.old_cursor = old_start;
        self.new_cursor = new_start;
        self.current_hunk = Some(VcsDiffHunk {
            header: line.to_owned(),
            old_start,
            old_count,
            new_start,
            new_count,
            lines: Vec::new(),
        });
    }

    fn next_diff_line(&mut self, line: &str) -> Option<VcsDiffLine> {
        if let Some(rest) = line.strip_prefix('+') {
            let n = self.new_cursor;
            self.new_cursor = self.new_cursor.saturating_add(1);
            return Some(make_diff_line(VcsDiffLineKind::Added, rest, None, Some(n)));
        }
        if let Some(rest) = line.strip_prefix('-') {
            let o = self.old_cursor;
            self.old_cursor = self.old_cursor.saturating_add(1);
            return Some(make_diff_line(VcsDiffLineKind::Removed, rest, Some(o), None));
        }
        let rest = line.strip_prefix(' ')?;
        let o = self.old_cursor;
        let n = self.new_cursor;
        self.old_cursor = self.old_cursor.saturating_add(1);
        self.new_cursor = self.new_cursor.saturating_add(1);
        Some(make_diff_line(VcsDiffLineKind::Context, rest, Some(o), Some(n)))
    }

    fn push_line(&mut self, line: &str, max_bytes: usize, max_lines: usize) {
        self.total_bytes = self.total_bytes.saturating_add(line.len().saturating_add(1));
        if self.apply_header_meta(line) || self.is_binary {
            return;
        }
        if line.starts_with("@@ ") {
            self.start_hunk(line);
            return;
        }
        if self.current_hunk.is_none() {
            return;
        }
        self.total_lines = self.total_lines.saturating_add(1);
        if self.total_bytes > max_bytes || self.total_lines > max_lines {
            if !self.truncated {
                self.truncated = true;
                self.truncation_reason = Some(format!(
                    "patch exceeded limit (max_bytes={max_bytes}, max_lines={max_lines})"
                ));
            }
            return;
        }
        if let Some(entry) = self.next_diff_line(line)
            && let Some(hunk) = self.current_hunk.as_mut()
        {
            hunk.lines.push(entry);
        }
    }

    fn finish(mut self) -> FileDiff {
        self.flush_hunk();
        let is_whitespace_only = !self.is_binary && !self.truncated && check_whitespace_only(&self.hunks);
        FileDiff {
            path: self.path,
            old_path: self.old_path,
            status: self.status,
            is_binary: self.is_binary,
            is_whitespace_only,
            truncated: self.truncated,
            truncation_reason: self.truncation_reason,
            total_bytes: self.total_bytes,
            total_lines: self.total_lines,
            hunks: self.hunks,
            revision_id: self.revision_id,
        }
    }
}

pub fn parse_unified_diff(raw: &str, revision_id: &str, max_bytes: usize, max_lines: usize) -> Vec<FileDiff> {
    let mut files = Vec::new();
    let mut current: Option<FileDiffBuilder> = None;

    for line in raw.lines() {
        if line.starts_with("diff --git ") {
            if let Some(builder) = current.take() {
                files.push(builder.finish());
            }
            let (old_p, new_p) =
                parse_git_diff_header_paths(line).unwrap_or_else(|| (String::from("unknown"), String::from("unknown")));
            current = Some(FileDiffBuilder::new(old_p, new_p, revision_id));
            continue;
        }
        if let Some(builder) = current.as_mut() {
            builder.push_line(line, max_bytes, max_lines);
        }
    }

    if let Some(builder) = current {
        files.push(builder.finish());
    }
    files
}

fn make_diff_line(kind: VcsDiffLineKind, content: &str, old_line: Option<u32>, new_line: Option<u32>) -> VcsDiffLine {
    VcsDiffLine {
        old_line,
        new_line,
        kind,
        content: content.to_owned(),
        line_hash: hash_line_content(content),
    }
}

fn collect_untracked_lines(text: &str, max_bytes: usize, max_lines: usize) -> (Vec<VcsDiffLine>, usize, bool) {
    let mut lines = Vec::new();
    let mut seen_bytes = 0usize;
    let mut truncated = false;
    let mut total_lines = 0usize;
    for line in text.lines() {
        total_lines = total_lines.saturating_add(1);
        seen_bytes = seen_bytes.saturating_add(line.len().saturating_add(1));
        if seen_bytes > max_bytes || total_lines > max_lines {
            truncated = true;
        } else {
            let line_no = u32::try_from(total_lines).unwrap_or(u32::MAX);
            lines.push(make_diff_line(VcsDiffLineKind::Added, line, None, Some(line_no)));
        }
    }
    (lines, total_lines, truncated)
}

pub fn synthesize_untracked_file_diff(
    rel_path: &str,
    bytes: &[u8],
    revision_id: &str,
    max_bytes: usize,
    max_lines: usize,
) -> FileDiff {
    let is_binary = bytes.iter().take(8192).any(|&b| b == 0);
    if is_binary {
        return FileDiff {
            path: rel_path.to_owned(),
            old_path: None,
            status: FileChangeStatus::Untracked,
            is_binary: true,
            is_whitespace_only: false,
            truncated: false,
            truncation_reason: None,
            total_bytes: bytes.len(),
            total_lines: 0,
            hunks: Vec::new(),
            revision_id: revision_id.to_owned(),
        };
    }

    let text = String::from_utf8_lossy(bytes);
    let (lines, total_lines, truncated) = collect_untracked_lines(&text, max_bytes, max_lines);
    let new_count = u32::try_from(lines.len()).unwrap_or(u32::MAX);
    let hunks = if lines.is_empty() {
        Vec::new()
    } else {
        vec![VcsDiffHunk {
            header: format!("@@ -0,0 +1,{new_count} @@"),
            old_start: 0,
            old_count: 0,
            new_start: 1,
            new_count,
            lines,
        }]
    };

    FileDiff {
        path: rel_path.to_owned(),
        old_path: None,
        status: FileChangeStatus::Untracked,
        is_binary: false,
        is_whitespace_only: false,
        truncated,
        truncation_reason: truncated
            .then(|| format!("untracked file exceeded limit (max_bytes={max_bytes}, max_lines={max_lines})")),
        total_bytes: bytes.len(),
        total_lines,
        hunks,
        revision_id: revision_id.to_owned(),
    }
}
