//! Terminal cell width, East Asian wide-character classification, and ANSI stripping.

use crate::grapheme::{graphemes, is_extend, is_extended_pictographic};

/// Returns the terminal cell width (0, 1, or 2) of a single Unicode scalar value.
pub fn char_width(ch: char) -> usize {
    let code = ch as u32;
    if code == 0 || code < 0x20 || (0x7f..0xa0).contains(&code) {
        return 0;
    }
    if is_zero_width(code) {
        return 0;
    }
    if is_east_asian_wide(code) {
        return 2;
    }
    1
}

fn is_zero_width(code: u32) -> bool {
    is_extend(code)
        || matches!(
            code,
            0x00ad | 0x061c | 0x180e | 0x200b..=0x200f | 0x202a..=0x202e | 0x2060..=0x206f | 0xfeff
        )
}

fn is_east_asian_wide(code: u32) -> bool {
    matches!(
        code,
        0x1100..=0x115f
            | 0x231a..=0x231b
            | 0x2329..=0x232a
            | 0x23e9..=0x23ec
            | 0x23f0
            | 0x23f3
            | 0x25fd..=0x25fe
            | 0x2614..=0x2615
            | 0x2648..=0x2653
            | 0x267f
            | 0x2693
            | 0x26a1
            | 0x26aa..=0x26ab
            | 0x26bd..=0x26be
            | 0x26c4..=0x26c5
            | 0x26ce
            | 0x26d4
            | 0x26ea
            | 0x26f2..=0x26f3
            | 0x26f5
            | 0x26fa
            | 0x26fd
            | 0x2705
            | 0x270a..=0x270b
            | 0x2728
            | 0x274c
            | 0x274e
            | 0x2753..=0x2755
            | 0x2757
            | 0x2795..=0x2797
            | 0x27b0
            | 0x27bf
            | 0x2b1b..=0x2b1c
            | 0x2b50
            | 0x2b55
            | 0x2e80..=0x303e
            | 0x3041..=0x33ff
            | 0x3400..=0x4dbf
            | 0x4e00..=0xa4cf
            | 0xa960..=0xa97f
            | 0xac00..=0xd7a3
            | 0xf900..=0xfaff
            | 0xfe10..=0xfe19
            | 0xfe30..=0xfe6f
            | 0xff01..=0xff60
            | 0xffe0..=0xffe6
            | 0x1f004
            | 0x1f0cf
            | 0x1f18e
            | 0x1f191..=0x1f19a
            | 0x1f1e6..=0x1f1ff
            | 0x1f200..=0x1f251
            | 0x1f300..=0x1f64f
            | 0x1f680..=0x1f6ff
            | 0x1f900..=0x1faff
            | 0x20000..=0x3fffd
    )
}

/// Returns the terminal cell width of one extended grapheme cluster.
pub fn grapheme_width(cluster: &str) -> usize {
    let bytes = cluster.as_bytes();
    if bytes.len() == 1 {
        return match bytes[0] {
            0x20..=0x7e => 1,
            b'\t' => 3,
            _ => 0,
        };
    }

    let Some(first) = cluster.chars().next() else {
        return 0;
    };

    if cluster.contains('\u{200d}') || cluster.contains('\u{fe0f}') || cluster.contains('\u{20e3}') {
        if is_extended_pictographic(first as u32) || matches!(first, '#' | '*' | '0'..='9') {
            return 2;
        }
    }

    let first_code = first as u32;
    if (0x1f1e6..=0x1f1ff).contains(&first_code) {
        return 2;
    }

    char_width(first)
}

/// Returns the total terminal cell width of plain text (without stripping ANSI sequences).
pub fn display_width(text: &str) -> usize {
    graphemes(text).map(grapheme_width).sum()
}

/// Strips ANSI CSI (`ESC [ ...`), OSC (`ESC ] ... BEL/ST`), and 2-byte ESC sequences.
pub fn strip_ansi(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;

    while index < bytes.len() {
        if bytes[index] == 0x1b {
            index += ansi_sequence_len(&bytes[index..]);
            continue;
        }
        output.push(bytes[index]);
        index += 1;
    }

    String::from_utf8(output).unwrap_or_default()
}

fn ansi_sequence_len(slice: &[u8]) -> usize {
    if slice.len() < 2 {
        return slice.len();
    }

    match slice[1] {
        b'[' => csi_len(slice),
        b']' => osc_len(slice),
        _ => 2,
    }
}

fn csi_len(slice: &[u8]) -> usize {
    let mut cursor = 2;
    while cursor < slice.len() {
        if (0x40..=0x7e).contains(&slice[cursor]) {
            return cursor + 1;
        }
        cursor += 1;
    }
    slice.len()
}

fn osc_len(slice: &[u8]) -> usize {
    let mut cursor = 2;
    while cursor < slice.len() {
        if slice[cursor] == 0x07 {
            return cursor + 1;
        }
        if slice[cursor] == 0x1b && slice.get(cursor + 1) == Some(&b'\\') {
            return cursor + 2;
        }
        cursor += 1;
    }
    slice.len()
}

/// Returns the visible terminal cell width after stripping ANSI escape sequences.
pub fn visible_width(text: &str) -> usize {
    if !text.as_bytes().contains(&0x1b) {
        return display_width(text);
    }
    display_width(&strip_ansi(text))
}

/// Truncates `text` on grapheme boundaries so its cell width never exceeds `max_cells`.
pub fn truncate_to_width(text: &str, max_cells: usize) -> &str {
    let mut used = 0;
    let mut end = 0;

    for cluster in graphemes(text) {
        let cluster_cells = grapheme_width(cluster);
        if used + cluster_cells > max_cells {
            break;
        }
        used += cluster_cells;
        end += cluster.len();
    }

    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_ascii_cjk_emoji_and_ansi() {
        assert_eq!(display_width("hello"), 5);
        assert_eq!(display_width("世界"), 4);
        assert_eq!(display_width("e\u{0301}"), 1);
        assert_eq!(display_width("👨‍👩‍👧‍👦"), 2);
        assert_eq!(display_width("🇺🇸"), 2);
        assert_eq!(visible_width("\x1b[32mOK\x1b[0m 世界"), 7);
        assert_eq!(strip_ansi("\x1b]8;;https://example.com\x07link\x1b]8;;\x07"), "link");
        assert_eq!(truncate_to_width("a世b界", 4), "a世b");
        assert_eq!(truncate_to_width("a世b界", 2), "a");
    }
}
