use crate::tables;
use unicode_segmentation::UnicodeSegmentation;

use super::ansi::{ansi_len, strip_terminal_sequences};

fn in_table(table: &[(u32, u32)], cp: char) -> bool {
    let cp = cp as u32;
    table
        .binary_search_by(|&(lo, hi)| {
            if hi < cp {
                std::cmp::Ordering::Less
            } else if lo > cp {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

pub fn is_cjk_break(c: char) -> bool {
    !c.is_ascii() && in_table(tables::CJK_BREAK, c)
}

pub fn is_cjk_punctuation(c: char) -> bool {
    !c.is_ascii() && in_table(tables::CJK_PUNCT, c)
}

/// East Asian Width as reported by get-east-asian-width (2 for wide/fullwidth, else 1).
fn east_asian_width(c: char) -> usize {
    if !c.is_ascii() && in_table(tables::WIDE, c) {
        2
    } else {
        1
    }
}

pub(super) fn is_printable_ascii(s: &str) -> bool {
    s.bytes().all(|b| (0x20..=0x7e).contains(&b))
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

fn is_regional(c: char) -> bool {
    ('\u{1F1E6}'..='\u{1F1FF}').contains(&c)
}

fn is_skin_tone(c: char) -> bool {
    ('\u{1F3FB}'..='\u{1F3FF}').contains(&c)
}

fn is_rgi_tag_sequence(chars: &[char]) -> bool {
    let Some(rest) = chars.strip_prefix(&['\u{1F3F4}']) else {
        return false;
    };
    rest.last() == Some(&'\u{E007F}')
        && rest[..rest.len() - 1]
            .iter()
            .all(|c| ('\u{E0020}'..='\u{E007E}').contains(c))
}

fn is_rgi_zwj_part(part: &str) -> bool {
    let p: Vec<char> = part.chars().collect();
    match p.as_slice() {
        [c] => in_table(tables::EXTENDED_PICTOGRAPHIC, *c) || in_table(tables::RGI_SINGLE, *c),
        [c, '\u{FE0F}'] => in_table(tables::EXTENDED_PICTOGRAPHIC, *c),
        [c, m] if is_skin_tone(*m) => in_table(tables::RGI_MODIFIER_BASE, *c),
        _ => false,
    }
}

fn is_rgi_zwj_sequence(segment: &str) -> bool {
    segment.split('\u{200D}').all(is_rgi_zwj_part)
}

fn is_rgi_simple_emoji(chars: &[char]) -> bool {
    match chars {
        [c] => in_table(tables::RGI_SINGLE, *c),
        [c, '\u{FE0F}'] => in_table(tables::RGI_WITH_VS16, *c),
        [c, m] if is_skin_tone(*m) => in_table(tables::RGI_MODIFIER_BASE, *c),
        [c, '\u{FE0F}', '\u{20E3}'] => matches!(c, '#' | '*' | '0'..='9'),
        [a, b] if is_regional(*a) && is_regional(*b) => true,
        _ => false,
    }
}

/// `^\p{RGI_Emoji}$`: exact for single code points, VS16 and skin-tone forms (tables generated from Node);
/// keycaps, flags, tag and ZWJ sequences are recognised structurally.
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
    for c in chars {
        if in_table(tables::TERMINAL_SPACING_MARK, c) {
            width += 1;
            follows_mark = false;
        } else if in_table(tables::MARK, c) {
            follows_mark = true;
        } else if !in_table(tables::NON_PRINTING, c) {
            if follows_mark || ('\u{FF00}'..='\u{FFEF}').contains(&c) {
                width += east_asian_width(c);
            } else if c == '\u{0E33}' || c == '\u{0EB3}' {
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
pub(crate) fn grapheme_width(segment: &str) -> usize {
    let bytes = segment.as_bytes();
    if bytes.len() == 1 {
        return ascii_byte_width(bytes[0]);
    }
    let Some(first) = segment.chars().next() else {
        return 0;
    };
    if segment.chars().all(|c| in_table(tables::TERMINAL_SPACING_MARK, c)) {
        return segment.chars().count();
    }
    if segment.chars().all(|c| in_table(tables::ZERO_WIDTH, c)) {
        return 0;
    }
    if could_be_emoji(segment, first) && is_rgi_emoji(segment) {
        return 2;
    }
    let base = segment.trim_start_matches(|c| in_table(tables::NON_PRINTING, c));
    let mut chars = base.chars();
    let Some(cp) = chars.next() else {
        return 0;
    };
    if is_regional(cp) {
        return 2;
    }
    east_asian_width(cp) + trailing_grapheme_width(chars)
}

fn is_standalone_ascii(b: &[u8], i: usize) -> bool {
    b[i] < 0x80 && b.get(i + 1).is_none_or(|&next| next < 0x80)
}

/// Sums grapheme widths over escape-free text, fast-skipping ASCII bytes not followed by non-ASCII.
fn clean_visible_width(clean: &str) -> usize {
    let b = clean.as_bytes();
    let (mut i, mut width) = (0, 0);
    while i < b.len() {
        if is_standalone_ascii(b, i) {
            width += ascii_byte_width(b[i]);
            i += 1;
            continue;
        }
        let start = i;
        i += 1;
        while i < b.len() && !is_standalone_ascii(b, i) {
            i += 1;
        }
        width += clean[start..i].graphemes(true).map(grapheme_width).sum::<usize>();
    }
    width
}

fn visible_width_unicode(s: &str) -> usize {
    if !s.contains('\x1b') {
        return clean_visible_width(s);
    }
    clean_visible_width(&strip_terminal_sequences(s))
}

/// Visible width of a string in terminal columns (tabs count 3, escape sequences 0).
pub fn visible_width(s: &str) -> usize {
    let b = s.as_bytes();
    let (mut i, mut width) = (0, 0);
    while i < b.len() {
        let byte = b[i];
        if byte == 0x1b {
            i += ansi_len(s, i).unwrap_or(1);
        } else if byte < 0x80 {
            width += ascii_byte_width(byte);
            i += 1;
        } else {
            return visible_width_unicode(s);
        }
    }
    width
}
