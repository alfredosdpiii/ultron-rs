//! JavaScript UTF-16 code-unit length, slicing, and default sort order.

use std::cmp::Ordering;

/// Returns the number of UTF-16 code units in `text` (`text.length`).
pub fn len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Returns the prefix fitting within `end` UTF-16 code units (`text.slice(0, end)`),
/// omitting a split surrogate pair so the result remains valid UTF-8.
pub fn head(text: &str, end: usize) -> &str {
    let mut units = 0;
    for (index, ch) in text.char_indices() {
        units += ch.len_utf16();
        if units > end {
            return &text[..index];
        }
    }
    text
}

/// Returns the prefix of `end` UTF-16 code units, writing a cut surrogate pair as U+FFFD.
pub fn head_lossy(text: &str, end: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().take(end).collect();
    String::from_utf16_lossy(&units)
}

/// Skips `start` UTF-16 code units (`text.slice(start)`), skipping any split surrogate pair.
pub fn skip(text: &str, start: usize) -> &str {
    let mut units = 0;
    for (index, ch) in text.char_indices() {
        if units >= start {
            return &text[index..];
        }
        units += ch.len_utf16();
    }
    ""
}

/// Returns the last `count` UTF-16 code units (`text.slice(-count)` when `count > 0`, else `""`).
pub fn tail(text: &str, count: usize) -> &str {
    let total = len(text);
    if count == 0 {
        return "";
    }
    if total <= count {
        return text;
    }
    skip(text, total - count)
}

/// Compares strings in JavaScript UTF-16 code-unit order (not Unicode scalar order).
pub fn cmp(left: &str, right: &str) -> Ordering {
    left.encode_utf16().cmp(right.encode_utf16())
}

/// Sorts strings using JavaScript's default `Array.prototype.sort()` UTF-16 order.
pub fn sort<S: AsRef<str>>(items: &mut [S]) {
    items.sort_by(|left, right| cmp(left.as_ref(), right.as_ref()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_slices_count_code_units() {
        assert_eq!(len("é\u{1F600}"), 3);
        assert_eq!(head("a\u{1F600}b", 1), "a");
        assert_eq!(head("a\u{1F600}b", 2), "a");
        assert_eq!(head("a\u{1F600}b", 3), "a\u{1F600}");
        assert_eq!(head_lossy("a\u{1F600}b", 2), "a\u{FFFD}");
        assert_eq!(skip("a\u{1F600}b", 1), "\u{1F600}b");
        assert_eq!(skip("a\u{1F600}b", 2), "b");
        assert_eq!(tail("a\u{1F600}b", 2), "b");
        assert_eq!(tail("a\u{1F600}b", 3), "\u{1F600}b");
        assert_eq!(tail("ab", 0), "");
    }

    #[test]
    fn utf16_sort_orders_by_code_units() {
        assert_eq!(cmp("\u{FF61}", "\u{1F600}"), Ordering::Greater);
        assert_eq!(cmp("B", "a"), Ordering::Less);
        let mut items = vec!["b", "B", "a", "\u{ffff}", "\u{1F600}", "_"];
        sort(&mut items);
        assert_eq!(items, ["B", "_", "a", "b", "\u{1F600}", "\u{ffff}"]);
    }
}
