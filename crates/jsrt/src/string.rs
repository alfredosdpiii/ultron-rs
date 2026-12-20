//! JavaScript string whitespace, markdown fence stripping, and POSIX shell quoting.

pub use ultron_unicode::js_string::{
    flatten, is_shell_safe, is_space, shell_quote, strip_json_fence, strip_json_fence_loose, trim,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitespace_set() {
        assert_eq!(trim(" \u{a0}\u{feff}\u{2028}x\u{85} "), "x\u{85}");
        assert_eq!(trim("\u{85}x\u{85}"), "\u{85}x\u{85}");
        assert_eq!(flatten(" a\u{85}b\u{feff} \u{2028}c\t"), "a\u{85}b c");
        assert_eq!(flatten(" \t\n "), "");
    }

    #[test]
    fn fence_strip() {
        assert_eq!(strip_json_fence("```json\n{\"a\":1}\n```"), "{\"a\":1}");
        assert_eq!(strip_json_fence("```json\n{}```"), "```json\n{}```");
        assert_eq!(strip_json_fence_loose("```json\n{}```"), "{}");
        assert_eq!(strip_json_fence("plain"), "plain");
    }
}
