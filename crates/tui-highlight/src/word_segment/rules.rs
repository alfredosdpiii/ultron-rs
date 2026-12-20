//! Pure-Rust UAX #29 tailored word-break rules (ICU `word.txt` semantics).

use super::dict::{Script, is_sa, script};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum WordBreak {
    Other,
    CR,
    LF,
    Newline,
    Extend,
    Zwj,
    RegionalIndicator,
    Format,
    Katakana,
    HebrewLetter,
    ALetter,
    SingleQuote,
    DoubleQuote,
    MidNumLet,
    MidLetter,
    MidNum,
    Numeric,
    ExtendNumLet,
    WSegSpace,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Class {
    pub(super) wb: WordBreak,
    /// `$ALetterPlus | $Hebrew_Letter`.
    pub(super) ah: bool,
    pub(super) hebrew: bool,
    pub(super) kana_kanji: bool,
    pub(super) hangul: bool,
    pub(super) ex_fm: bool,
    pub(super) ext_pict: bool,
    /// Single-character rule status: `(with_trailing_ex_fm, alone)`.
    pub(super) single: (u16, u16),
}

fn word_break_property(ch: char) -> WordBreak {
    match ch {
        '\r' => return WordBreak::CR,
        '\n' => return WordBreak::LF,
        '\u{000B}' | '\u{000C}' | '\u{0085}' | '\u{2028}' | '\u{2029}' => {
            return WordBreak::Newline;
        }
        '\u{200D}' => return WordBreak::Zwj,
        '\'' => return WordBreak::SingleQuote,
        '"' => return WordBreak::DoubleQuote,
        '.' | '\u{2018}' | '\u{2019}' | '\u{2024}' | '\u{FE52}' | '\u{FF07}' | '\u{FF0E}' => {
            return WordBreak::MidNumLet;
        }
        ':' | '\u{00B7}' | '\u{0387}' | '\u{05F4}' | '\u{2027}' | '\u{FE13}' | '\u{FE55}'
        | '\u{FF1A}' => return WordBreak::MidLetter,
        ',' | ';' | '\u{037E}' | '\u{0589}' | '\u{060C}' | '\u{060D}' | '\u{066C}' | '\u{07F8}'
        | '\u{2044}' | '\u{FE10}' | '\u{FE14}' | '\u{FE50}' | '\u{FE54}' | '\u{FF0C}'
        | '\u{FF1B}' => return WordBreak::MidNum,
        '_' | '\u{203F}' | '\u{2040}' | '\u{2054}' | '\u{FE33}' | '\u{FE34}' | '\u{FE4D}'
        | '\u{FE4E}' | '\u{FE4F}' | '\u{FF3F}' => return WordBreak::ExtendNumLet,
        ' '
        | '\u{1680}'
        | '\u{2000}'..='\u{2006}'
        | '\u{2008}'..='\u{200A}'
        | '\u{205F}'
        | '\u{3000}' => return WordBreak::WSegSpace,
        _ => {}
    }

    classify_non_punctuation_wb(ch)
}

fn classify_non_punctuation_wb(ch: char) -> WordBreak {
    let code = ch as u32;
    if (0x1F1E6..=0x1F1FF).contains(&code) {
        return WordBreak::RegionalIndicator;
    }
    if is_extend_char(code) {
        return WordBreak::Extend;
    }
    if is_format_char(code) {
        return WordBreak::Format;
    }
    if script(ch) == Script::Katakana
        || matches!(ch, '\u{3031}'..='\u{3035}' | '\u{309B}'..='\u{309C}' | '\u{30A0}' | '\u{30FC}')
    {
        return WordBreak::Katakana;
    }
    if (0x05D0..=0x05EA).contains(&code) || (0x05EF..=0x05F2).contains(&code) {
        return WordBreak::HebrewLetter;
    }
    if ch.is_numeric() && !is_ideographic_char(ch) {
        return WordBreak::Numeric;
    }
    if ch.is_alphabetic() {
        return WordBreak::ALetter;
    }
    WordBreak::Other
}

fn is_extend_char(code: u32) -> bool {
    matches!(
        code,
        0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x0591..=0x05BD
            | 0x05BF
            | 0x05C1..=0x05C2
            | 0x05C4..=0x05C5
            | 0x05C7
            | 0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x0E31
            | 0x0E34..=0x0E3A
            | 0x0E47..=0x0E4E
            | 0x0EB1
            | 0x0EB4..=0x0EBC
            | 0x0EC8..=0x0ECD
            | 0x102B..=0x103E
            | 0x17B4..=0x17D3
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x200C
            | 0x20D0..=0x20FF
            | 0x3099..=0x309A
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
            | 0xE0100..=0xE01EF
    )
}

fn is_format_char(code: u32) -> bool {
    matches!(
        code,
        0x00AD
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x180E
            | 0x200B
            | 0x200E..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
    )
}

fn is_control_gcb(ch: char) -> bool {
    let code = ch as u32;
    (code <= 0x001F && !matches!(ch, '\r' | '\n')) || (0x007F..=0x009F).contains(&code)
}

fn is_ideographic_char(ch: char) -> bool {
    let code = ch as u32;
    matches!(
        code,
        0x3006..=0x3007
            | 0x3021..=0x3029
            | 0x3038..=0x303A
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2A6DF
            | 0x2A700..=0x2EBEF
            | 0x30000..=0x323AF
    )
}

fn is_extended_pictographic(ch: char) -> bool {
    let code = ch as u32;
    matches!(
        code,
        0x2600..=0x27BF
            | 0x2B00..=0x2BFF
            | 0x1F000..=0x1FAFF
            | 0x1FC00..=0x1FFFD
    )
}

fn is_ah_class(ch: char, wb: WordBreak, kana_kanji: bool, hangul: bool) -> bool {
    wb == WordBreak::HebrewLetter
        || (wb == WordBreak::ALetter && !kana_kanji && !hangul)
        || (is_sa(ch) && wb != WordBreak::Extend && !is_control_gcb(ch))
}

fn single_status(ch: char, wb: WordBreak, sc: Script, ah: bool, hangul: bool) -> (u16, u16) {
    let ideographic = is_ideographic_char(ch);
    let single_ex = if ideographic || sc == Script::Hiragana || wb == WordBreak::Katakana {
        400
    } else if ah {
        200
    } else if wb == WordBreak::Numeric {
        100
    } else {
        0
    };
    (single_ex, if hangul { 200 } else { single_ex })
}

pub(super) fn class(ch: char) -> Class {
    let wb = word_break_property(ch);
    let sc = script(ch);
    let hangul = ('\u{AC00}'..='\u{D7A3}').contains(&ch);
    let kana_kanji = sc == Script::Han || sc == Script::Hiragana || wb == WordBreak::Katakana;
    let ex_fm = matches!(wb, WordBreak::Extend | WordBreak::Format | WordBreak::Zwj);
    let ah = is_ah_class(ch, wb, kana_kanji, hangul);
    Class {
        wb,
        ah,
        hebrew: wb == WordBreak::HebrewLetter,
        kana_kanji,
        hangul,
        ex_fm,
        ext_pict: is_extended_pictographic(ch),
        single: single_status(ch, wb, sc, ah, hangul),
    }
}

fn is_mid_letter(info: &Class) -> bool {
    info.wb == WordBreak::MidLetter
        || matches!(info.wb, WordBreak::MidNumLet | WordBreak::SingleQuote)
}

fn is_mid_num(info: &Class) -> bool {
    matches!(
        info.wb,
        WordBreak::MidNum | WordBreak::MidNumLet | WordBreak::SingleQuote
    )
}

fn is_num(info: &Class) -> bool {
    info.wb == WordBreak::Numeric
}

fn join_direct(left: &Class, right: &Class, direct: bool) -> Option<u16> {
    if !direct {
        return None;
    }
    if (right.ext_pict && left.wb == WordBreak::Zwj)
        || (left.wb == WordBreak::WSegSpace && right.wb == WordBreak::WSegSpace)
    {
        return Some(0);
    }
    if left.hangul && right.hangul {
        return Some(200);
    }
    (left.kana_kanji && right.kana_kanji).then_some(400)
}

fn join_aletter(
    classes: &[Class],
    left_idx: usize,
    right_idx: usize,
    before: Option<usize>,
    after: Option<usize>,
) -> Option<u16> {
    let (left, right) = (&classes[left_idx], &classes[right_idx]);
    if left.ah && right.ah {
        return Some(200);
    }
    if left.ah && is_mid_letter(right) && after.is_some_and(|idx| classes[idx].ah) {
        return Some(200);
    }
    if is_mid_letter(left) && right.ah && before.is_some_and(|idx| classes[idx].ah) {
        return Some(200);
    }
    None
}

fn join_hebrew(
    classes: &[Class],
    left_idx: usize,
    right_idx: usize,
    before: Option<usize>,
    after: Option<usize>,
) -> Option<u16> {
    let (left, right) = (&classes[left_idx], &classes[right_idx]);
    if left.hebrew && right.wb == WordBreak::SingleQuote {
        return Some(200);
    }
    if left.hebrew
        && right.wb == WordBreak::DoubleQuote
        && after.is_some_and(|idx| classes[idx].hebrew)
    {
        return Some(200);
    }
    if left.wb == WordBreak::DoubleQuote
        && right.hebrew
        && before.is_some_and(|idx| classes[idx].hebrew)
    {
        return Some(200);
    }
    None
}

fn join_mid_numeric(
    classes: &[Class],
    left_idx: usize,
    right_idx: usize,
    before: Option<usize>,
    after: Option<usize>,
) -> Option<u16> {
    let (left, right) = (&classes[left_idx], &classes[right_idx]);
    if is_num(left) && is_mid_num(right) && after.is_some_and(|idx| is_num(&classes[idx])) {
        return Some(100);
    }
    if is_mid_num(left) && is_num(right) && before.is_some_and(|idx| is_num(&classes[idx])) {
        return Some(100);
    }
    None
}

fn join_numeric(
    classes: &[Class],
    left_idx: usize,
    right_idx: usize,
    before: Option<usize>,
    after: Option<usize>,
) -> Option<u16> {
    let (left, right) = (&classes[left_idx], &classes[right_idx]);
    if is_num(left) && is_num(right) {
        return Some(100);
    }
    if (left.ah && is_num(right)) || (is_num(left) && right.ah) {
        return Some(200);
    }
    join_mid_numeric(classes, left_idx, right_idx, before, after)
}

fn enl_partner_status(other: &Class) -> Option<u16> {
    if other.ah {
        Some(200)
    } else if is_num(other) {
        Some(100)
    } else if other.wb == WordBreak::Katakana {
        Some(400)
    } else {
        None
    }
}

fn join_kata_enl_ri(left: &Class, right: &Class, ri_odd: bool) -> Option<u16> {
    if left.wb == WordBreak::Katakana && right.wb == WordBreak::Katakana {
        return Some(400);
    }
    if right.wb == WordBreak::ExtendNumLet {
        if left.wb == WordBreak::ExtendNumLet {
            return Some(200);
        }
        if let Some(status) = enl_partner_status(left) {
            return Some(status);
        }
    }
    if left.wb == WordBreak::ExtendNumLet
        && let Some(status) = enl_partner_status(right)
    {
        return Some(status);
    }
    (ri_odd && left.wb == WordBreak::RegionalIndicator && right.wb == WordBreak::RegionalIndicator)
        .then_some(0)
}

fn join(
    classes: &[Class],
    left_idx: usize,
    right_idx: usize,
    before: Option<usize>,
    after: Option<usize>,
    ri_odd: bool,
) -> Option<u16> {
    let (left, right) = (&classes[left_idx], &classes[right_idx]);
    let direct = right_idx == left_idx + 1;
    join_direct(left, right, direct)
        .filter(|_| right.ext_pict && left.wb == WordBreak::Zwj || left.wb == WordBreak::WSegSpace)
        .or_else(|| join_aletter(classes, left_idx, right_idx, before, after))
        .or_else(|| join_hebrew(classes, left_idx, right_idx, before, after))
        .or_else(|| join_numeric(classes, left_idx, right_idx, before, after))
        .or_else(|| join_kata_enl_ri(left, right, ri_odd))
        .or_else(|| join_direct(left, right, direct))
}

fn is_newline_class(info: &Class) -> bool {
    matches!(info.wb, WordBreak::CR | WordBreak::LF | WordBreak::Newline)
}

fn consume_newline_segment(classes: &[Class], start: usize) -> usize {
    let mut cursor = start + 1;
    if classes[start].wb == WordBreak::CR
        && cursor < classes.len()
        && classes[cursor].wb == WordBreak::LF
    {
        cursor += 1;
    }
    cursor
}

fn consume_leading_ex_fm(classes: &[Class], start: usize) -> (usize, bool) {
    let total = classes.len();
    let mut cursor = start;
    while cursor < total
        && classes[cursor].ex_fm
        && !(cursor > start && classes[cursor - 1].wb == WordBreak::Zwj && classes[cursor].ext_pict)
    {
        cursor += 1;
    }
    let zwj_pict = cursor < total
        && cursor > start
        && classes[cursor - 1].wb == WordBreak::Zwj
        && classes[cursor].ext_pict;
    (cursor, zwj_pict)
}

fn next_join_step(
    classes: &[Class],
    base: usize,
    next: usize,
    prev_base: Option<usize>,
    ri_count: usize,
    trailing: usize,
) -> Option<u16> {
    let total = classes.len();
    let mut after = next + 1;
    while after < total && classes[after].ex_fm {
        after += 1;
    }
    let after = (after < total).then_some(after);
    if trailing > 0 && classes[next - 1].wb == WordBreak::Zwj && classes[next].ext_pict {
        join(classes, next - 1, next, None, None, false)
    } else {
        join(classes, base, next, prev_base, after, ri_count % 2 == 1)
    }
}

fn advance_segment_body(
    classes: &[Class],
    mut base: usize,
    init_joined: Option<u16>,
) -> (usize, u16) {
    let total = classes.len();
    let mut prev_base: Option<usize> = None;
    let mut ri_count = usize::from(classes[base].wb == WordBreak::RegionalIndicator);
    let mut joined = init_joined;
    let mut cursor = base + 1;
    let mut trailing = 0;

    loop {
        while cursor < total
            && classes[cursor].ex_fm
            && !(classes[cursor - 1].wb == WordBreak::Zwj && classes[cursor].ext_pict)
        {
            cursor += 1;
            trailing += 1;
        }
        if cursor >= total || is_newline_class(&classes[cursor]) {
            break;
        }
        let Some(status) = next_join_step(classes, base, cursor, prev_base, ri_count, trailing)
        else {
            break;
        };
        prev_base = Some(base);
        base = cursor;
        ri_count = if classes[cursor].wb == WordBreak::RegionalIndicator {
            ri_count + 1
        } else {
            0
        };
        joined = Some(status);
        trailing = 0;
        cursor += 1;
    }

    let status = if trailing > 0 {
        classes[base].single.0
    } else {
        classes[base].single.1.max(joined.unwrap_or(0))
    };
    (cursor, status)
}

/// Tailored UAX #29 rule segments of `chars` as `(start, end, status)`.
pub(super) fn rule_segments(chars: &[char]) -> Vec<(usize, usize, u16)> {
    let classes: Vec<Class> = chars.iter().map(|&ch| class(ch)).collect();
    let total = chars.len();
    let mut out = Vec::new();
    let mut start = 0;

    while start < total {
        if is_newline_class(&classes[start]) {
            let end = consume_newline_segment(&classes, start);
            out.push((start, end, 0));
            start = end;
            continue;
        }
        let (base, init_joined) = if classes[start].ex_fm {
            let (cursor, zwj_pict) = consume_leading_ex_fm(&classes, start);
            if !zwj_pict {
                out.push((start, cursor, 0));
                start = cursor;
                continue;
            }
            (cursor, Some(0))
        } else {
            (start, None)
        };
        let (end, status) = advance_segment_body(&classes, base, init_joined);
        out.push((start, end, status));
        start = end;
    }

    out
}
