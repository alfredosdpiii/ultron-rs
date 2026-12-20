//! Python-compatible line splitting, diff opcodes, glob matching, and JSON serialization.

use std::collections::HashMap;
use std::hash::Hash;
use ultron_json::JsonValue;

pub fn is_space(ch: char) -> bool {
    ch.is_whitespace()
}

pub fn strip(text: &str) -> &str {
    text.trim()
}

pub fn splitlines(text: &str, keepends: bool) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }

    let bytes = text.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0;
    let mut cursor = 0;

    while cursor < bytes.len() {
        let byte = bytes[cursor];
        if byte == b'\r' {
            let step = usize::from(bytes.get(cursor + 1) == Some(&b'\n')) + 1;
            let end = cursor + step;
            lines.push(if keepends { &text[start..end] } else { &text[start..cursor] });
            start = end;
            cursor = end;
            continue;
        }
        if byte == b'\n' {
            let end = cursor + 1;
            lines.push(if keepends { &text[start..end] } else { &text[start..cursor] });
            start = end;
            cursor = end;
            continue;
        }
        cursor += 1;
    }

    if start < bytes.len() {
        lines.push(&text[start..]);
    }

    lines
}

pub fn dumps(value: &JsonValue) -> String {
    ultron_json::stringify(value)
}

pub fn os_error(error: &std::io::Error, filename: Option<&str>) -> String {
    match filename {
        Some(name) => format!("{error}: '{name}'"),
        None => error.to_string(),
    }
}

/// Computes `difflib.SequenceMatcher`-style opcodes: `(tag, i1, i2, j1, j2)`.
pub fn opcodes<T: Eq + Hash>(
    old: &[T],
    new: &[T],
) -> Vec<(&'static str, usize, usize, usize, usize)> {
    let mut b_indices: HashMap<&T, Vec<usize>> = HashMap::new();
    for (idx, item) in new.iter().enumerate() {
        b_indices.entry(item).or_default().push(idx);
    }

    let mut matching_blocks = Vec::new();
    let mut queue = vec![(0, old.len(), 0, new.len())];

    while let Some((alo, ahi, blo, bhi)) = queue.pop() {
        let (match_a, match_b, size) = find_longest_match(old, new, &b_indices, alo, ahi, blo, bhi);
        if size == 0 {
            continue;
        }
        matching_blocks.push((match_a, match_b, size));
        if alo < match_a && blo < match_b {
            queue.push((alo, match_a, blo, match_b));
        }
        if match_a + size < ahi && match_b + size < bhi {
            queue.push((match_a + size, ahi, match_b + size, bhi));
        }
    }

    matching_blocks.sort_unstable();
    matching_blocks.push((old.len(), new.len(), 0));

    let mut result = Vec::new();
    let (mut old_pos, mut new_pos) = (0, 0);

    for (block_a, block_b, size) in matching_blocks {
        let tag = match (old_pos < block_a, new_pos < block_b) {
            (true, true) => Some("replace"),
            (true, false) => Some("delete"),
            (false, true) => Some("insert"),
            (false, false) => None,
        };
        if let Some(kind) = tag {
            result.push((kind, old_pos, block_a, new_pos, block_b));
        }
        if size > 0 {
            result.push(("equal", block_a, block_a + size, block_b, block_b + size));
        }
        old_pos = block_a + size;
        new_pos = block_b + size;
    }

    result
}

fn find_longest_match<T: Eq + Hash>(
    old: &[T],
    new: &[T],
    b_indices: &HashMap<&T, Vec<usize>>,
    alo: usize,
    ahi: usize,
    blo: usize,
    bhi: usize,
) -> (usize, usize, usize) {
    let mut best = (alo, blo, 0usize);
    let mut runs: HashMap<usize, usize> = HashMap::new();

    for (offset, item) in old[alo..ahi].iter().enumerate() {
        let idx_a = alo + offset;
        let mut next_runs = HashMap::new();
        let Some(positions) = b_indices.get(item) else {
            runs = next_runs;
            continue;
        };

        for &idx_b in positions {
            if idx_b < blo {
                continue;
            }
            if idx_b >= bhi {
                break;
            }
            let len = runs.get(&idx_b.wrapping_sub(1)).copied().unwrap_or(0) + 1;
            next_runs.insert(idx_b, len);
            if len > best.2 {
                best = (idx_a + 1 - len, idx_b + 1 - len, len);
            }
        }
        runs = next_runs;
    }

    let _ = new;
    best
}

pub fn fnmatch(name: &str, pattern: &str) -> bool {
    let name_chars: Vec<char> = name.chars().collect();
    let pat_chars: Vec<char> = pattern.chars().collect();
    glob_match(&name_chars, &pat_chars)
}

fn glob_match(name: &[char], pat: &[char]) -> bool {
    let (mut n_idx, mut p_idx) = (0, 0);
    let mut star_p: Option<usize> = None;
    let mut star_n = 0;

    while n_idx < name.len() {
        if p_idx < pat.len() && (pat[p_idx] == '?' || pat[p_idx] == name[n_idx]) {
            n_idx += 1;
            p_idx += 1;
            continue;
        }
        if p_idx < pat.len() && pat[p_idx] == '*' {
            star_p = Some(p_idx);
            star_n = n_idx;
            p_idx += 1;
            continue;
        }
        if let Some(prev_star) = star_p {
            star_n += 1;
            n_idx = star_n;
            p_idx = prev_star + 1;
            continue;
        }
        return false;
    }

    while p_idx < pat.len() && pat[p_idx] == '*' {
        p_idx += 1;
    }
    p_idx == pat.len()
}
