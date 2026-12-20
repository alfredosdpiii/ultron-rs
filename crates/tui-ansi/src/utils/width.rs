use std::cmp::Ordering;

use crate::tables;

use super::ansi::{ansi_len, strip_terminal_sequences};

fn in_table(table: &[(u32, u32)], ch: char) -> bool {
    let cp = ch as u32;
    table
        .binary_search_by(|&(lo, hi)| {
            if hi < cp {
                Ordering::Less
            } else if lo > cp {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        })
        .is_ok()
}

pub fn is_cjk_break(ch: char) -> bool {
    !ch.is_ascii() && in_table(tables::CJK_BREAK, ch)
}

pub fn is_cjk_punctuation(ch: char) -> bool {
    !ch.is_ascii() && in_table(tables::CJK_PUNCT, ch)
}

/// East Asian Width (2 for wide/fullwidth, else 1).
fn east_asian_width(ch: char) -> usize {
    if !ch.is_ascii() && in_table(tables::WIDE, ch) {
        2
    } else {
        1
    }
}

pub(super) fn is_printable_ascii(text: &str) -> bool {
    text.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
}

fn could_be_emoji(segment: &str, first: char) -> bool {
    let cp = first as u32;
    (0x1f000..=0x1fbff).contains(&cp)
        || (0x2300..=0x23ff).contains(&cp)
        || (0x2600..=0x27bf).contains(&cp)
        || (0x2b50..=0x2b55).contains(&cp)
        || segment.contains('\u{FE0F}')
        || segment.encode_utf16().count() > 2
}

fn is_regional(ch: char) -> bool {
    ('\u{1F1E6}'..='\u{1F1FF}').contains(&ch)
}

fn is_skin_tone(ch: char) -> bool {
    ('\u{1F3FB}'..='\u{1F3FF}').contains(&ch)
}

fn is_rgi_tag_sequence(chars: &[char]) -> bool {
    let Some(rest) = chars.strip_prefix(&['\u{1F3F4}']) else {
        return false;
    };
    rest.last() == Some(&'\u{E007F}')
        && rest[..rest.len() - 1]
            .iter()
            .all(|ch| ('\u{E0020}'..='\u{E007E}').contains(ch))
}

fn is_rgi_zwj_part(part: &str) -> bool {
    let chars: Vec<char> = part.chars().collect();
    match chars.as_slice() {
        [ch] => in_table(tables::EXTENDED_PICTOGRAPHIC, *ch) || in_table(tables::RGI_SINGLE, *ch),
        [ch, '\u{FE0F}'] => in_table(tables::EXTENDED_PICTOGRAPHIC, *ch),
        [ch, modifier] if is_skin_tone(*modifier) => in_table(tables::RGI_MODIFIER_BASE, *ch),
        _ => false,
    }
}

fn is_rgi_zwj_sequence(segment: &str) -> bool {
    segment.split('\u{200D}').all(is_rgi_zwj_part)
}

fn is_rgi_simple_emoji(chars: &[char]) -> bool {
    match chars {
        [ch] => in_table(tables::RGI_SINGLE, *ch),
        [ch, '\u{FE0F}'] => in_table(tables::RGI_WITH_VS16, *ch),
        [ch, modifier] if is_skin_tone(*modifier) => in_table(tables::RGI_MODIFIER_BASE, *ch),
        [ch, '\u{FE0F}', '\u{20E3}'] => matches!(ch, '#' | '*' | '0'..='9'),
        [first, second] if is_regional(*first) && is_regional(*second) => true,
        _ => false,
    }
}

/// Recognizes `\p{RGI_Emoji}` structurally using generated Unicode tables.
fn is_rgi_emoji(segment: &str) -> bool {
    let chars: Vec<char> = segment.chars().collect();
    if chars.is_empty() {
        return false;
    }
    if is_rgi_simple_emoji(&chars) || is_rgi_tag_sequence(&chars) {
        return true;
    }
    chars.contains(&'\u{200D}') && is_rgi_zwj_sequence(segment)
}

fn trailing_grapheme_width(chars: std::str::Chars<'_>) -> usize {
    let mut width = 0;
    let mut follows_mark = false;
    for ch in chars {
        if in_table(tables::TERMINAL_SPACING_MARK, ch) {
            width += 1;
            follows_mark = false;
        } else if in_table(tables::MARK, ch) {
            follows_mark = true;
        } else if !in_table(tables::NON_PRINTING, ch) {
            if follows_mark || ('\u{FF00}'..='\u{FFEF}').contains(&ch) {
                width += east_asian_width(ch);
            } else if ch == '\u{0E33}' || ch == '\u{0EB3}' {
                width += 1;
            }
            follows_mark = false;
        }
    }
    width
}

fn ascii_byte_width(byte: u8) -> usize {
    match byte {
        0x20..=0x7e => 1,
        b'\t' => 3,
        _ => 0,
    }
}

/// Terminal width of one grapheme cluster.
pub fn grapheme_width(segment: &str) -> usize {
    let bytes = segment.as_bytes();
    if bytes.len() == 1 {
        return ascii_byte_width(bytes[0]);
    }
    let Some(first) = segment.chars().next() else {
        return 0;
    };
    if segment
        .chars()
        .all(|ch| in_table(tables::TERMINAL_SPACING_MARK, ch))
    {
        return segment.chars().count();
    }
    if segment.chars().all(|ch| in_table(tables::ZERO_WIDTH, ch)) {
        return 0;
    }
    if could_be_emoji(segment, first) && is_rgi_emoji(segment) {
        return 2;
    }
    let base = segment.trim_start_matches(|ch| in_table(tables::NON_PRINTING, ch));
    let mut chars = base.chars();
    let Some(cp) = chars.next() else {
        return 0;
    };
    if is_regional(cp) {
        return 2;
    }
    east_asian_width(cp) + trailing_grapheme_width(chars)
}

fn is_standalone_ascii(bytes: &[u8], idx: usize) -> bool {
    bytes[idx] < 0x80 && bytes.get(idx + 1).is_none_or(|&next| next < 0x80)
}

/// Sums grapheme widths over escape-free text, fast-skipping standalone ASCII bytes.
fn clean_visible_width(clean: &str) -> usize {
    let bytes = clean.as_bytes();
    let mut idx = 0;
    let mut width = 0;
    while idx < bytes.len() {
        if is_standalone_ascii(bytes, idx) {
            width += ascii_byte_width(bytes[idx]);
            idx += 1;
            continue;
        }
        let start = idx;
        idx += 1;
        while idx < bytes.len() && !is_standalone_ascii(bytes, idx) {
            idx += 1;
        }
        width += ultron_unicode::graphemes(&clean[start..idx])
            .map(grapheme_width)
            .sum::<usize>();
    }
    width
}

fn visible_width_unicode(text: &str) -> usize {
    if !text.contains('\x1b') {
        return clean_visible_width(text);
    }
    clean_visible_width(&strip_terminal_sequences(text))
}

/// Visible width of a string in terminal columns (tabs count 3, escape sequences 0).
pub fn visible_width(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut idx = 0;
    let mut width = 0;
    while idx < bytes.len() {
        let byte = bytes[idx];
        if byte == 0x1b {
            idx += ansi_len(text, idx).unwrap_or(1);
        } else if byte < 0x80 {
            width += ascii_byte_width(byte);
            idx += 1;
        } else {
            return visible_width_unicode(text);
        }
    }
    width
}
