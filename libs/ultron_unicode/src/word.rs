//! Word-boundary segmentation for editor motions, wrapping, and search.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WordKind {
    Word,
    Space,
    Cjk,
    Punct,
}

fn classify_word_char(ch: char) -> WordKind {
    if ch.is_whitespace() {
        return WordKind::Space;
    }
    if is_cjk_ideograph(ch) {
        return WordKind::Cjk;
    }
    if ch.is_alphanumeric() || ch == '_' {
        return WordKind::Word;
    }
    WordKind::Punct
}

fn is_cjk_ideograph(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3040..=0x30ff
            | 0x3400..=0x4dbf
            | 0x4e00..=0x9fff
            | 0xf900..=0xfaff
            | 0x20000..=0x2ebef
    )
}

fn is_mid_word_joiner(ch: char) -> bool {
    matches!(ch, '\'' | '\u{2019}')
}

fn scan_word_end(chars: &[(usize, char)], start: usize) -> usize {
    let mut cursor = start + 1;

    while cursor < chars.len() {
        let next_char = chars[cursor].1;
        if classify_word_char(next_char) == WordKind::Word {
            cursor += 1;
            continue;
        }
        let next_is_word = chars
            .get(cursor + 1)
            .is_some_and(|(_, after)| classify_word_char(*after) == WordKind::Word);
        if is_mid_word_joiner(next_char) && next_is_word {
            cursor += 2;
            continue;
        }
        break;
    }

    cursor
}

fn scan_space_end(chars: &[(usize, char)], start: usize) -> usize {
    let mut cursor = start + 1;
    while cursor < chars.len() && classify_word_char(chars[cursor].1) == WordKind::Space {
        cursor += 1;
    }
    cursor
}

/// Splits `text` into `(byte_offset, segment)` word-boundary slices.
pub fn word_bound_indices(text: &str) -> Vec<(usize, &str)> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut segments = Vec::new();
    let mut index = 0;

    while index < chars.len() {
        let (start_byte, first) = chars[index];
        let next_index = match classify_word_char(first) {
            WordKind::Word => scan_word_end(&chars, index),
            WordKind::Space => scan_space_end(&chars, index),
            WordKind::Cjk | WordKind::Punct => index + 1,
        };

        let end_byte = chars.get(next_index).map_or(text.len(), |(pos, _)| *pos);
        segments.push((start_byte, &text[start_byte..end_byte]));
        index = next_index;
    }

    segments
}

/// Returns all word-boundary segments (including punctuation and whitespace runs).
pub fn word_bounds(text: &str) -> Vec<&str> {
    word_bound_indices(text)
        .into_iter()
        .map(|(_, segment)| segment)
        .collect()
}

/// Returns only word tokens (alphanumeric identifiers, contractions, and CJK ideographs).
pub fn words(text: &str) -> Vec<&str> {
    word_bounds(text)
        .into_iter()
        .filter(|segment| {
            segment
                .chars()
                .next()
                .is_some_and(|ch| matches!(classify_word_char(ch), WordKind::Word | WordKind::Cjk))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_words_and_cjk() {
        assert_eq!(
            word_bounds("don't stop, 世界!"),
            vec!["don't", " ", "stop", ",", " ", "世", "界", "!"]
        );
        assert_eq!(words("don't stop, 世界!"), vec!["don't", "stop", "世", "界"]);
    }
}
