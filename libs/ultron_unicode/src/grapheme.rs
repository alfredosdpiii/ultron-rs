//! UAX #29 Extended Grapheme Cluster segmentation without external tables.

/// Iterator over extended grapheme clusters in a string slice.
#[derive(Debug, Clone)]
pub struct Graphemes<'a> {
    inner: GraphemeIndices<'a>,
}

impl<'a> Iterator for Graphemes<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|(_, cluster)| cluster)
    }
}

/// Iterator over `(byte_offset, cluster)` pairs in a string slice.
#[derive(Debug, Clone)]
pub struct GraphemeIndices<'a> {
    text: &'a str,
    offset: usize,
}

/// Returns an iterator over extended grapheme clusters in `text`.
pub fn graphemes(text: &str) -> Graphemes<'_> {
    Graphemes {
        inner: grapheme_indices(text),
    }
}

/// Returns an iterator over `(byte_offset, cluster)` pairs in `text`.
pub fn grapheme_indices(text: &str) -> GraphemeIndices<'_> {
    GraphemeIndices { text, offset: 0 }
}

/// Counts the number of extended grapheme clusters in `text`.
pub fn grapheme_count(text: &str) -> usize {
    graphemes(text).count()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BreakClass {
    Cr,
    Lf,
    Control,
    Extend,
    Zwj,
    RegionalIndicator,
    Prepend,
    SpacingMark,
    HangulL,
    HangulV,
    HangulT,
    HangulLv,
    HangulLvt,
    ExtPict,
    Other,
}

fn classify(ch: char) -> BreakClass {
    if ch == '\r' {
        return BreakClass::Cr;
    }
    if ch == '\n' {
        return BreakClass::Lf;
    }
    if ch == '\u{200d}' {
        return BreakClass::Zwj;
    }

    let code = ch as u32;
    if (0x1f1e6..=0x1f1ff).contains(&code) {
        return BreakClass::RegionalIndicator;
    }
    if is_control(code) {
        return BreakClass::Control;
    }
    if is_prepend(code) {
        return BreakClass::Prepend;
    }
    if let Some(hangul) = classify_hangul(code) {
        return hangul;
    }
    if is_extend(code) {
        return BreakClass::Extend;
    }
    if is_spacing_mark(code) {
        return BreakClass::SpacingMark;
    }
    if is_extended_pictographic(code) {
        return BreakClass::ExtPict;
    }
    BreakClass::Other
}

fn classify_hangul(code: u32) -> Option<BreakClass> {
    if is_hangul_l(code) {
        return Some(BreakClass::HangulL);
    }
    if is_hangul_v(code) {
        return Some(BreakClass::HangulV);
    }
    if is_hangul_t(code) {
        return Some(BreakClass::HangulT);
    }
    is_hangul_syllable(code).then(|| classify_hangul_syllable(code))
}

fn is_control(code: u32) -> bool {
    matches!(
        code,
        0x0000..=0x0009
            | 0x000b..=0x000c
            | 0x000e..=0x001f
            | 0x007f..=0x009f
            | 0x00ad
            | 0x061c
            | 0x180e
            | 0x200b
            | 0x200e..=0x200f
            | 0x2028..=0x202e
            | 0x2060..=0x206f
            | 0xfeff
            | 0xfff9..=0xfffb
    )
}

fn is_prepend(code: u32) -> bool {
    matches!(code, 0x0600..=0x0605 | 0x06dd | 0x070f | 0x0890..=0x0891 | 0x08e2 | 0x110bd | 0x110cd)
}

fn is_hangul_l(code: u32) -> bool {
    matches!(code, 0x1100..=0x115f | 0xa960..=0xa97c)
}

fn is_hangul_v(code: u32) -> bool {
    matches!(code, 0x1160..=0x11a7 | 0xd7b0..=0xd7c6)
}

fn is_hangul_t(code: u32) -> bool {
    matches!(code, 0x11a8..=0x11ff | 0xd7cb..=0xd7fb)
}

fn is_hangul_syllable(code: u32) -> bool {
    (0xac00..=0xd7a3).contains(&code)
}

fn classify_hangul_syllable(code: u32) -> BreakClass {
    if (code - 0xac00).is_multiple_of(28) {
        BreakClass::HangulLv
    } else {
        BreakClass::HangulLvt
    }
}

pub(crate) fn is_extend(code: u32) -> bool {
    matches!(
        code,
        0x0300..=0x036f
            | 0x0483..=0x0489
            | 0x0591..=0x05bd
            | 0x05bf
            | 0x05c1..=0x05c2
            | 0x05c4..=0x05c5
            | 0x05c7
            | 0x0610..=0x061a
            | 0x064b..=0x065f
            | 0x0670
            | 0x06d6..=0x06dc
            | 0x06df..=0x06e4
            | 0x06e7..=0x06e8
            | 0x06ea..=0x06ed
            | 0x0730..=0x074a
            | 0x0901..=0x0902
            | 0x093c
            | 0x0941..=0x0948
            | 0x094d
            | 0x0951..=0x0957
            | 0x0e31
            | 0x0e34..=0x0e3a
            | 0x0e47..=0x0e4e
            | 0x1ab0..=0x1aff
            | 0x1dc0..=0x1dff
            | 0x200c
            | 0x20d0..=0x20ff
            | 0xfe00..=0xfe0f
            | 0xfe20..=0xfe2f
            | 0x1f3fb..=0x1f3ff
            | 0xe0020..=0xe007f
            | 0xe0100..=0xe01ef
    )
}

fn is_spacing_mark(code: u32) -> bool {
    matches!(
        code,
        0x0903 | 0x093b | 0x093e..=0x0940 | 0x0949..=0x094c | 0x094e..=0x094f | 0x0e33 | 0x0eb3
    )
}

pub(crate) fn is_extended_pictographic(code: u32) -> bool {
    matches!(
        code,
        0x00a9
            | 0x00ae
            | 0x203c
            | 0x2049
            | 0x2122
            | 0x2139
            | 0x2194..=0x21aa
            | 0x231a..=0x231b
            | 0x2328
            | 0x23cf
            | 0x23e9..=0x23fa
            | 0x24c2
            | 0x25aa..=0x25fe
            | 0x2600..=0x27bf
            | 0x2934..=0x2935
            | 0x2b05..=0x2b55
            | 0x3030
            | 0x303d
            | 0x3297
            | 0x3299
            | 0x1f000..=0x1faff
    )
}

struct ClusterState {
    prev: BreakClass,
    regional_count: usize,
    in_emoji_seq: bool,
}

impl ClusterState {
    fn new(first: BreakClass) -> Self {
        Self {
            prev: first,
            regional_count: usize::from(first == BreakClass::RegionalIndicator),
            in_emoji_seq: first == BreakClass::ExtPict,
        }
    }

    fn should_continue(&mut self, next: BreakClass) -> bool {
        let prev = self.prev;

        if prev == BreakClass::Cr && next == BreakClass::Lf {
            self.advance(next);
            return true;
        }
        if matches!(prev, BreakClass::Control | BreakClass::Cr | BreakClass::Lf)
            || matches!(next, BreakClass::Control | BreakClass::Cr | BreakClass::Lf)
        {
            return false;
        }
        if hangul_joins(prev, next) {
            self.advance(next);
            return true;
        }
        if matches!(next, BreakClass::Extend | BreakClass::Zwj | BreakClass::SpacingMark)
            || prev == BreakClass::Prepend
        {
            self.advance(next);
            return true;
        }
        if self.in_emoji_seq && prev == BreakClass::Zwj && next == BreakClass::ExtPict {
            self.advance(next);
            return true;
        }
        if prev == BreakClass::RegionalIndicator
            && next == BreakClass::RegionalIndicator
            && self.regional_count % 2 == 1
        {
            self.regional_count += 1;
            self.prev = next;
            return true;
        }
        false
    }

    fn advance(&mut self, next: BreakClass) {
        self.prev = next;
        match next {
            BreakClass::ExtPict => self.in_emoji_seq = true,
            BreakClass::Extend | BreakClass::Zwj => {}
            _ => self.in_emoji_seq = false,
        }
        if next == BreakClass::RegionalIndicator {
            self.regional_count += 1;
        } else {
            self.regional_count = 0;
        }
    }
}

fn hangul_joins(prev: BreakClass, next: BreakClass) -> bool {
    matches!(
        (prev, next),
        (
            BreakClass::HangulL,
            BreakClass::HangulL | BreakClass::HangulV | BreakClass::HangulLv | BreakClass::HangulLvt
        ) | (BreakClass::HangulLv | BreakClass::HangulV, BreakClass::HangulV | BreakClass::HangulT)
            | (BreakClass::HangulLvt | BreakClass::HangulT, BreakClass::HangulT)
    )
}

impl<'a> Iterator for GraphemeIndices<'a> {
    type Item = (usize, &'a str);

    fn next(&mut self) -> Option<Self::Item> {
        if self.offset >= self.text.len() {
            return None;
        }

        let start = self.offset;
        let rest = &self.text[start..];
        let mut iter = rest.char_indices();
        let (_, first_char) = iter.next()?;
        let mut end = start + first_char.len_utf8();
        let mut state = ClusterState::new(classify(first_char));

        for (rel_index, ch) in iter {
            let class = classify(ch);
            if !state.should_continue(class) {
                end = start + rel_index;
                break;
            }
            end = start + rel_index + ch.len_utf8();
        }

        self.offset = end;
        Some((start, &self.text[start..end]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_clusters() {
        let combining: Vec<&str> = graphemes("e\u{0301}a\r\nb").collect();
        assert_eq!(combining, vec!["e\u{0301}", "a", "\r\n", "b"]);

        let flags: Vec<&str> = graphemes("🇺🇸🇯🇵").collect();
        assert_eq!(flags, vec!["🇺🇸", "🇯🇵"]);

        let family: Vec<&str> = graphemes("👨‍👩‍👧‍👦!").collect();
        assert_eq!(family, vec!["👨‍👩‍👧‍👦", "!"]);

        let skin: Vec<&str> = graphemes("👍🏽ok").collect();
        assert_eq!(skin, vec!["👍🏽", "o", "k"]);
        assert_eq!(grapheme_count("👨‍👩‍👧‍👦!"), 2);
    }
}
