//! Word segments like ICU's word break iterator (`Intl.Segmenter` word granularity)
//! used for double-click word selection in the TUI.

mod dict;
mod rules;

use dict::populate;
use rules::rule_segments;

/// Returns the word segments of `line` paired with whether each is word-like (`status >= 100`).
pub fn word_segments(line: &str) -> Vec<(&str, bool)> {
    let chars: Vec<char> = line.chars().collect();
    let mut byte_at = Vec::with_capacity(chars.len() + 1);
    let mut offset = 0;
    for ch in &chars {
        byte_at.push(offset);
        offset += ch.len_utf8();
    }
    byte_at.push(offset);

    let mut out = Vec::new();
    for (start, end, status) in rule_segments(&chars) {
        let word_like = status >= 100;
        match populate(&chars, start, end) {
            Some(bounds) => {
                for window in bounds.windows(2) {
                    out.push((&line[byte_at[window[0]]..byte_at[window[1]]], word_like));
                }
            }
            None => out.push((&line[byte_at[start]..byte_at[end]], word_like)),
        }
    }
    out
}
