//! Unicode Canonical Decomposition (NFD) and Canonical Composition (NFC).
//!
//! Supports full algorithmic Hangul syllable decomposition/composition (all 11,172
//! Hangul syllables), canonical combining class ordering, and common Latin accented forms.

const HANGUL_S_BASE: u32 = 0xac00;
const HANGUL_L_BASE: u32 = 0x1100;
const HANGUL_V_BASE: u32 = 0x1161;
const HANGUL_T_BASE: u32 = 0x11a7;
const HANGUL_L_COUNT: u32 = 19;
const HANGUL_V_COUNT: u32 = 21;
const HANGUL_T_COUNT: u32 = 28;
const HANGUL_N_COUNT: u32 = HANGUL_V_COUNT * HANGUL_T_COUNT;
const HANGUL_S_COUNT: u32 = HANGUL_L_COUNT * HANGUL_N_COUNT;

struct DecompPair {
    precomposed: char,
    base: char,
    mark: char,
}

const fn pair(precomposed: char, base: char, mark: char) -> DecompPair {
    DecompPair {
        precomposed,
        base,
        mark,
    }
}

/// Sorted canonical decompositions for common Latin-1 and Latin Extended-A characters.
const LATIN_DECOMP: &[DecompPair] = &[
    pair('\u{00c0}', 'A', '\u{0300}'),
    pair('\u{00c1}', 'A', '\u{0301}'),
    pair('\u{00c2}', 'A', '\u{0302}'),
    pair('\u{00c3}', 'A', '\u{0303}'),
    pair('\u{00c4}', 'A', '\u{0308}'),
    pair('\u{00c5}', 'A', '\u{030a}'),
    pair('\u{00c7}', 'C', '\u{0327}'),

    pair('\u{00c8}', 'E', '\u{0300}'),
    pair('\u{00c9}', 'E', '\u{0301}'),
    pair('\u{00ca}', 'E', '\u{0302}'),
    pair('\u{00cb}', 'E', '\u{0308}'),
    pair('\u{00cc}', 'I', '\u{0300}'),
    pair('\u{00cd}', 'I', '\u{0301}'),
    pair('\u{00ce}', 'I', '\u{0302}'),
    pair('\u{00cf}', 'I', '\u{0308}'),

    pair('\u{00d1}', 'N', '\u{0303}'),
    pair('\u{00d2}', 'O', '\u{0300}'),
    pair('\u{00d3}', 'O', '\u{0301}'),
    pair('\u{00d4}', 'O', '\u{0302}'),
    pair('\u{00d5}', 'O', '\u{0303}'),
    pair('\u{00d6}', 'O', '\u{0308}'),
    pair('\u{00d9}', 'U', '\u{0300}'),
    pair('\u{00da}', 'U', '\u{0301}'),
    pair('\u{00db}', 'U', '\u{0302}'),
    pair('\u{00dc}', 'U', '\u{0308}'),
    pair('\u{00dd}', 'Y', '\u{0301}'),

    pair('\u{00e0}', 'a', '\u{0300}'),
    pair('\u{00e1}', 'a', '\u{0301}'),
    pair('\u{00e2}', 'a', '\u{0302}'),
    pair('\u{00e3}', 'a', '\u{0303}'),
    pair('\u{00e4}', 'a', '\u{0308}'),
    pair('\u{00e5}', 'a', '\u{030a}'),
    pair('\u{00e7}', 'c', '\u{0327}'),

    pair('\u{00e8}', 'e', '\u{0300}'),
    pair('\u{00e9}', 'e', '\u{0301}'),
    pair('\u{00ea}', 'e', '\u{0302}'),
    pair('\u{00eb}', 'e', '\u{0308}'),
    pair('\u{00ec}', 'i', '\u{0300}'),
    pair('\u{00ed}', 'i', '\u{0301}'),
    pair('\u{00ee}', 'i', '\u{0302}'),
    pair('\u{00ef}', 'i', '\u{0308}'),

    pair('\u{00f1}', 'n', '\u{0303}'),
    pair('\u{00f2}', 'o', '\u{0300}'),
    pair('\u{00f3}', 'o', '\u{0301}'),
    pair('\u{00f4}', 'o', '\u{0302}'),
    pair('\u{00f5}', 'o', '\u{0303}'),
    pair('\u{00f6}', 'o', '\u{0308}'),
    pair('\u{00f9}', 'u', '\u{0300}'),
    pair('\u{00fa}', 'u', '\u{0301}'),
    pair('\u{00fb}', 'u', '\u{0302}'),
    pair('\u{00fc}', 'u', '\u{0308}'),
    pair('\u{00fd}', 'y', '\u{0301}'),
    pair('\u{00ff}', 'y', '\u{0308}'),

    pair('\u{0100}', 'A', '\u{0304}'),
    pair('\u{0101}', 'a', '\u{0304}'),
    pair('\u{0102}', 'A', '\u{0306}'),
    pair('\u{0103}', 'a', '\u{0306}'),
    pair('\u{0104}', 'A', '\u{0328}'),
    pair('\u{0105}', 'a', '\u{0328}'),
    pair('\u{0106}', 'C', '\u{0301}'),
    pair('\u{0107}', 'c', '\u{0301}'),
    pair('\u{010c}', 'C', '\u{030c}'),
    pair('\u{010d}', 'c', '\u{030c}'),
    pair('\u{010e}', 'D', '\u{030c}'),
    pair('\u{010f}', 'd', '\u{030c}'),

    pair('\u{0112}', 'E', '\u{0304}'),
    pair('\u{0113}', 'e', '\u{0304}'),
    pair('\u{011a}', 'E', '\u{030c}'),
    pair('\u{011b}', 'e', '\u{030c}'),
    pair('\u{011e}', 'G', '\u{0306}'),
    pair('\u{011f}', 'g', '\u{0306}'),
    pair('\u{0130}', 'I', '\u{0307}'),

    pair('\u{0143}', 'N', '\u{0301}'),
    pair('\u{0144}', 'n', '\u{0301}'),
    pair('\u{0147}', 'N', '\u{030c}'),
    pair('\u{0148}', 'n', '\u{030c}'),
    pair('\u{014c}', 'O', '\u{0304}'),
    pair('\u{014d}', 'o', '\u{0304}'),
    pair('\u{0158}', 'R', '\u{030c}'),
    pair('\u{0159}', 'r', '\u{030c}'),

    pair('\u{015a}', 'S', '\u{0301}'),
    pair('\u{015b}', 's', '\u{0301}'),
    pair('\u{015e}', 'S', '\u{0327}'),
    pair('\u{015f}', 's', '\u{0327}'),
    pair('\u{0160}', 'S', '\u{030c}'),
    pair('\u{0161}', 's', '\u{030c}'),
    pair('\u{0164}', 'T', '\u{030c}'),
    pair('\u{0165}', 't', '\u{030c}'),

    pair('\u{016a}', 'U', '\u{0304}'),
    pair('\u{016b}', 'u', '\u{0304}'),
    pair('\u{016e}', 'U', '\u{030a}'),
    pair('\u{016f}', 'u', '\u{030a}'),
    pair('\u{0178}', 'Y', '\u{0308}'),
    pair('\u{0179}', 'Z', '\u{0301}'),
    pair('\u{017a}', 'z', '\u{0301}'),
    pair('\u{017b}', 'Z', '\u{0307}'),
    pair('\u{017c}', 'z', '\u{0307}'),
    pair('\u{017d}', 'Z', '\u{030c}'),
    pair('\u{017e}', 'z', '\u{030c}'),
];

fn canonical_combining_class(ch: char) -> u8 {
    match ch {
        '\u{0300}'..='\u{0314}'
        | '\u{033d}'..='\u{0344}'
        | '\u{0346}'
        | '\u{034a}'..='\u{034c}' => 230,
        '\u{0316}'..='\u{0319}'
        | '\u{031c}'..='\u{0320}'
        | '\u{0323}'..='\u{0326}'
        | '\u{0329}'..='\u{0333}' => 220,
        '\u{0327}' | '\u{0328}' => 202,
        '\u{0334}'..='\u{0338}' => 1,
        '\u{031b}' | '\u{0321}' | '\u{0322}' => 216,
        _ => 0,
    }
}

fn decompose_hangul(code: u32, output: &mut Vec<char>) {
    let syllable_index = code - HANGUL_S_BASE;
    let lead = HANGUL_L_BASE + syllable_index / HANGUL_N_COUNT;
    let vowel = HANGUL_V_BASE + (syllable_index % HANGUL_N_COUNT) / HANGUL_T_COUNT;
    let trail = HANGUL_T_BASE + syllable_index % HANGUL_T_COUNT;

    if let Some(lead_ch) = char::from_u32(lead) {
        output.push(lead_ch);
    }
    if let Some(vowel_ch) = char::from_u32(vowel) {
        output.push(vowel_ch);
    }
    if trail != HANGUL_T_BASE
        && let Some(trail_ch) = char::from_u32(trail)
    {
        output.push(trail_ch);
    }
}

fn decompose_char(ch: char, output: &mut Vec<char>) {
    let code = ch as u32;
    if code >= HANGUL_S_BASE && code < HANGUL_S_BASE + HANGUL_S_COUNT {
        decompose_hangul(code, output);
        return;
    }

    if let Ok(found) = LATIN_DECOMP.binary_search_by_key(&ch, |item| item.precomposed) {
        output.push(LATIN_DECOMP[found].base);
        output.push(LATIN_DECOMP[found].mark);
        return;
    }

    output.push(ch);
}

fn canonical_order(chars: &mut [char]) {
    let mut index = 1;
    while index < chars.len() {
        let current_ccc = canonical_combining_class(chars[index]);
        if current_ccc == 0 {
            index += 1;
            continue;
        }

        let mut cursor = index;
        while cursor > 0 && canonical_combining_class(chars[cursor - 1]) > current_ccc {
            chars.swap(cursor - 1, cursor);
            cursor -= 1;
        }
        index += 1;
    }
}

fn compose_pair(first: char, second: char) -> Option<char> {
    let lhs = first as u32;
    let rhs = second as u32;

    if (HANGUL_L_BASE..HANGUL_L_BASE + HANGUL_L_COUNT).contains(&lhs)
        && (HANGUL_V_BASE..HANGUL_V_BASE + HANGUL_V_COUNT).contains(&rhs)
    {
        let lead_idx = lhs - HANGUL_L_BASE;
        let vowel_idx = rhs - HANGUL_V_BASE;
        return char::from_u32(
            HANGUL_S_BASE + (lead_idx * HANGUL_V_COUNT + vowel_idx) * HANGUL_T_COUNT,
        );
    }

    if lhs >= HANGUL_S_BASE
        && lhs < HANGUL_S_BASE + HANGUL_S_COUNT
        && (lhs - HANGUL_S_BASE).is_multiple_of(HANGUL_T_COUNT)
        && (HANGUL_T_BASE + 1..HANGUL_T_BASE + HANGUL_T_COUNT).contains(&rhs)
    {
        return char::from_u32(lhs + (rhs - HANGUL_T_BASE));
    }

    LATIN_DECOMP
        .iter()
        .find_map(|item| (item.base == first && item.mark == second).then_some(item.precomposed))
}

/// Converts `text` to Unicode Normalization Form D (canonical decomposition).
pub fn to_nfd(text: &str) -> String {
    if text.is_ascii() {
        return text.to_string();
    }

    let mut buffer = Vec::with_capacity(text.len());
    for ch in text.chars() {
        decompose_char(ch, &mut buffer);
    }
    canonical_order(&mut buffer);
    buffer.into_iter().collect()
}

/// Converts `text` to Unicode Normalization Form C (canonical decomposition + composition).
pub fn to_nfc(text: &str) -> String {
    if text.is_ascii() {
        return text.to_string();
    }

    let mut decomposed = Vec::with_capacity(text.len());
    for ch in text.chars() {
        decompose_char(ch, &mut decomposed);
    }
    canonical_order(&mut decomposed);

    let mut composed: Vec<char> = Vec::with_capacity(decomposed.len());
    let mut starter_index: Option<usize> = None;
    let mut last_ccc: u8 = 0;

    for ch in decomposed {
        let ccc = canonical_combining_class(ch);
        let can_compose = starter_index.is_some() && (last_ccc < ccc || last_ccc == 0);

        if can_compose
            && let Some(idx) = starter_index
            && let Some(combined) = compose_pair(composed[idx], ch)
        {
            composed[idx] = combined;
            continue;
        }

        if ccc == 0 {
            starter_index = Some(composed.len());
        }
        last_ccc = ccc;
        composed.push(ch);
    }

    composed.into_iter().collect()
}

/// Returns true if `text` is already in NFC form.
pub fn is_nfc(text: &str) -> bool {
    text.is_ascii() || to_nfc(text) == text
}

/// Returns true if `text` is already in NFD form.
pub fn is_nfd(text: &str) -> bool {
    text.is_ascii() || to_nfd(text) == text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_nfc_and_nfd() {
        assert_eq!(to_nfd("café"), "cafe\u{0301}");
        assert_eq!(to_nfc("cafe\u{0301}"), "café");
        assert!(is_nfc("café"));
        assert!(!is_nfc("cafe\u{0301}"));
        assert!(is_nfd("cafe\u{0301}"));

        assert_eq!(to_nfd("한"), "\u{1112}\u{1161}\u{11ab}");
        assert_eq!(to_nfc("\u{1112}\u{1161}\u{11ab}"), "한");
        assert_eq!(to_nfd("a\u{0301}\u{0323}"), "a\u{0323}\u{0301}");
    }
}
