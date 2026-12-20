//! Pure-Rust script classification and dictionary-range subdivision for word segmentation.

use super::rules::class;

/// Script buckets relevant to ICU word-break tailoring and dictionary engines.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Script {
    Han,
    Hiragana,
    Katakana,
    Thai,
    Lao,
    Myanmar,
    Khmer,
    Other,
}

/// Classifies `ch` into the script bucket used by word-break rules.
pub(super) fn script(ch: char) -> Script {
    let code = ch as u32;
    if is_han(code) {
        return Script::Han;
    }
    if is_hiragana(code) {
        return Script::Hiragana;
    }
    if is_katakana(code) {
        return Script::Katakana;
    }
    if (0x0E00..=0x0E7F).contains(&code) {
        return Script::Thai;
    }
    if (0x0E80..=0x0EFF).contains(&code) {
        return Script::Lao;
    }
    if (0x1000..=0x109F).contains(&code)
        || (0xA9E0..=0xA9FF).contains(&code)
        || (0xAA60..=0xAA7F).contains(&code)
    {
        return Script::Myanmar;
    }
    if (0x1780..=0x17FF).contains(&code) || (0x19E0..=0x19FF).contains(&code) {
        return Script::Khmer;
    }
    Script::Other
}

fn is_han(code: u32) -> bool {
    matches!(
        code,
        0x2E80..=0x2EFF
            | 0x2F00..=0x2FDF
            | 0x3005
            | 0x3007
            | 0x3021..=0x3029
            | 0x3038..=0x303B
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2A6DF
            | 0x2A700..=0x2EBEF
            | 0x30000..=0x323AF
    )
}

fn is_hiragana(code: u32) -> bool {
    matches!(code, 0x3041..=0x3096 | 0x309D..=0x309F | 0x1B001..=0x1B11F | 0x1B132 | 0x1B150..=0x1B152)
}

fn is_katakana(code: u32) -> bool {
    matches!(
        code,
        0x30A1..=0x30FA
            | 0x30FD..=0x30FF
            | 0x31F0..=0x31FF
            | 0x32D0..=0x32FE
            | 0x3300..=0x3357
            | 0xFF66..=0xFF6F
            | 0xFF71..=0xFF9D
            | 0x1B000
            | 0x1B120..=0x1B122
            | 0x1B155
            | 0x1B164..=0x1B167
    )
}

/// Returns whether `ch` has Unicode `Line_Break=Complex_Context` (SA).
pub(super) fn is_sa(ch: char) -> bool {
    let code = ch as u32;
    matches!(
        code,
        0x0E01..=0x0E3A
            | 0x0E40..=0x0E4E
            | 0x0E81..=0x0EC6
            | 0x0EC8..=0x0ECE
            | 0x0EDC..=0x0EDF
            | 0x1000..=0x103F
            | 0x1050..=0x108F
            | 0x109A..=0x109F
            | 0x1780..=0x17D3
            | 0x17D7
            | 0x17DC..=0x17DD
            | 0xA9E0..=0xA9FE
            | 0xAA60..=0xAA7F
    )
}

fn is_dictionary_char(ch: char) -> bool {
    let info = class(ch);
    is_sa(ch) || info.kana_kanji
}

fn is_katakana_run_char(ch: char) -> bool {
    script(ch) == Script::Katakana
        || matches!(ch, '\u{30FC}' | '\u{FF70}' | '\u{FF9E}' | '\u{FF9F}')
}

fn is_combining_mark(ch: char) -> bool {
    let code = ch as u32;
    matches!(
        code,
        0x0300..=0x036F
            | 0x0E31
            | 0x0E34..=0x0E3A
            | 0x0E47..=0x0E4E
            | 0x0EB1
            | 0x0EB4..=0x0EBC
            | 0x0EC8..=0x0ECD
            | 0x102B..=0x103E
            | 0x17B4..=0x17D3
            | 0x3099..=0x309A
            | 0xFE00..=0xFE0F
            | 0xE0100..=0xE01EF
    )
}

/// Subdivides a rule segment containing dictionary-script characters into word boundaries.
///
/// Without ICU's bundled multi-megabyte dictionary tries, Katakana runs stay intact and
/// Han/Hiragana/SEA script transitions emit clean boundaries while preserving combining marks
/// and trailing non-dictionary tails.
pub(super) fn populate(chars: &[char], start: usize, end: usize) -> Option<Vec<usize>> {
    if end - start <= 1 {
        return None;
    }

    let has_dict = chars[start..end].iter().any(|&ch| is_dictionary_char(ch));
    if !has_dict {
        return None;
    }

    let mut bounds = vec![start];
    let mut cursor = start;

    while cursor < end {
        let current = chars[cursor];
        let next = advance_dictionary_unit(chars, cursor, end, current);
        if next > cursor && next < end {
            bounds.push(next);
        }
        cursor = next.max(cursor + 1);
    }

    if *bounds.last().unwrap_or(&start) != end {
        bounds.push(end);
    }

    (bounds.len() > 2).then_some(bounds)
}

fn advance_dictionary_unit(chars: &[char], start: usize, end: usize, first: char) -> usize {
    if is_katakana_run_char(first) {
        let mut cursor = start + 1;
        while cursor < end
            && (is_katakana_run_char(chars[cursor]) || is_combining_mark(chars[cursor]))
        {
            cursor += 1;
        }
        return cursor;
    }

    let first_script = script(first);
    if matches!(
        first_script,
        Script::Han
            | Script::Hiragana
            | Script::Thai
            | Script::Lao
            | Script::Myanmar
            | Script::Khmer
    ) {
        let mut cursor = start + 1;
        while cursor < end && is_combining_mark(chars[cursor]) {
            cursor += 1;
        }
        return cursor;
    }

    let mut cursor = start + 1;
    while cursor < end && !is_dictionary_char(chars[cursor]) {
        cursor += 1;
    }
    cursor
}
