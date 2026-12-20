//! JavaScript UTF-16 code-unit length, slicing, and default sort order.

pub use ultron_unicode::utf16::{cmp, head, head_lossy, len, skip, sort, tail};

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering;

    #[test]
    fn utf16_slicing() {
        assert_eq!(len("é\u{1F600}"), 3);
        assert_eq!(head("a\u{1F600}b", 2), "a");
        assert_eq!(head_lossy("a\u{1F600}b", 2), "a\u{FFFD}");
        assert_eq!(skip("a\u{1F600}b", 2), "b");
        assert_eq!(tail("a\u{1F600}b", 3), "\u{1F600}b");
        assert_eq!(tail("ab", 0), "");
    }

    #[test]
    fn utf16_sort_order() {
        assert_eq!(cmp("\u{FF61}", "\u{1F600}"), Ordering::Greater);
        let mut items = vec!["b", "B", "a", "\u{ffff}", "\u{1F600}", "_"];
        sort(&mut items);
        assert_eq!(items, ["B", "_", "a", "b", "\u{1F600}", "\u{ffff}"]);
    }
}
