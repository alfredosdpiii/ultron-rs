//! JavaScript string whitespace, markdown JSON fence stripping, and POSIX shell quoting.

/// Returns true for characters matched by JavaScript `\s` and `String.prototype.trim`.
/// Unlike Rust's `char::is_whitespace`, U+0085 is excluded and U+FEFF is included.
pub fn is_space(ch: char) -> bool {
    matches!(
        ch,
        '\t' | '\n'
            | '\u{0b}'
            | '\u{0c}'
            | '\r'
            | ' '
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

/// Trims JavaScript whitespace from both ends (`text.trim()`).
pub fn trim(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// Collapses runs of JavaScript whitespace to a single ASCII space and trims ends.
pub fn flatten(text: &str) -> String {
    text.split(is_space)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Strips a surrounding triple-backtick markdown fence requiring a newline before closing.
pub fn strip_json_fence(text: &str) -> &str {
    fence_body(text, true).unwrap_or(text)
}

/// Strips a surrounding triple-backtick markdown fence with optional trailing newline.
pub fn strip_json_fence_loose(text: &str) -> &str {
    fence_body(text, false).unwrap_or(text)
}

fn match_fence_candidate(rest: &str, closing_newline: bool) -> Option<&str> {
    let ws_len = rest.len() - rest.trim_start_matches(is_space).len();
    let run = &rest[..ws_len];

    for (pos, _) in run.match_indices('\n').rev() {
        let body = &rest[pos + 1..];
        if let Some(trimmed) = body.strip_suffix('\n') {
            return Some(trimmed);
        }
        if !closing_newline {
            return Some(body);
        }
    }
    None
}

fn fence_body(text: &str, closing_newline: bool) -> Option<&str> {
    if text.len() < 6 {
        return None;
    }
    let inner = text.strip_prefix("```")?.strip_suffix("```")?;

    if let Some(after_json) = inner.strip_prefix("json")
        && let Some(body) = match_fence_candidate(after_json, closing_newline)
    {
        return Some(body);
    }
    match_fence_candidate(inner, closing_newline)
}

/// Returns true when `value` needs no POSIX single-quoting in a shell command line.
pub fn is_shell_safe(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&byte))
}

/// POSIX single-quotes `value` unless [`is_shell_safe`] holds.
pub fn shell_quote(value: &str) -> String {
    if is_shell_safe(value) {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_whitespace_matches_ecmascript() {
        assert_eq!(trim(" \u{a0}\u{feff}\u{2028}x\u{85} "), "x\u{85}");
        assert_eq!(flatten(" a\u{85}b\u{feff} \u{2028}c\t"), "a\u{85}b c");
        assert_eq!(flatten(" \t\n "), "");
        for ch in (0..=0x3000u32).filter_map(char::from_u32) {
            let expected = (ch.is_whitespace() && ch != '\u{85}') || ch == '\u{feff}';
            assert_eq!(is_space(ch), expected, "U+{:04X}", ch as u32);
        }
    }

    #[test]
    fn json_fence_stripping_matches_js() {
        assert_eq!(strip_json_fence("```json\n{\"a\":1}\n```"), "{\"a\":1}");
        assert_eq!(strip_json_fence("```json\n{}```"), "```json\n{}```");
        assert_eq!(strip_json_fence_loose("```json\n{}```"), "{}");
        assert_eq!(strip_json_fence("```\n\n```"), "");
        assert_eq!(strip_json_fence_loose("```\n```"), "");
        assert_eq!(shell_quote("safe/path-1.txt"), "safe/path-1.txt");
        assert_eq!(shell_quote("it's ok"), "'it'\\''s ok'");
    }
}
