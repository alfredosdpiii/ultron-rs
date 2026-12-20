//! Pure-Rattle regular expressions (linear-time PikeVM + bounded lookaround backtracker)
//! and POSIX path globs.

#![forbid(unsafe_code)]

pub mod ast;
pub mod compiler;
pub mod glob;
pub mod parser;
pub mod vm;

pub use ast::RegexError;
pub use glob::{Glob, GlobError, GlobSet};

use compiler::Program;

/// A single matched span inside a haystack string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Match<'t> {
    text: &'t str,
    start: usize,
    end: usize,
}

impl<'t> Match<'t> {
    pub fn start(&self) -> usize {
        self.start
    }

    pub fn end(&self) -> usize {
        self.end
    }

    pub fn as_str(&self) -> &'t str {
        &self.text[self.start..self.end]
    }

    pub fn is_empty(&self) -> bool {
        self.start == self.end
    }
}

/// Capture groups from a single regex match (group `0` is the whole match).
#[derive(Debug, Clone)]
pub struct Captures<'t> {
    text: &'t str,
    slots: Vec<Option<usize>>,
    names: Vec<(String, usize)>,
}

impl<'t> Captures<'t> {
    pub fn len(&self) -> usize {
        self.slots.len() / 2
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<Match<'t>> {
        let start = self.slots.get(index * 2).copied().flatten()?;
        let end = self.slots.get(index * 2 + 1).copied().flatten()?;
        Some(Match {
            text: self.text,
            start,
            end,
        })
    }

    pub fn name(&self, group_name: &str) -> Option<Match<'t>> {
        let (_, index) = self.names.iter().find(|(name, _)| name == group_name)?;
        self.get(*index)
    }

    /// Expands `$0`, `$1`, `${1}`, `$name`, `${name}`, and `$$` in `template`.
    pub fn expand(&self, template: &str, dst: &mut String) {
        let bytes = template.as_bytes();
        let mut cursor = 0;

        while cursor < bytes.len() {
            if bytes[cursor] != b'$' {
                let ch = template[cursor..].chars().next().unwrap_or_default();
                dst.push(ch);
                cursor += ch.len_utf8();
                continue;
            }

            if bytes.get(cursor + 1) == Some(&b'$') {
                dst.push('$');
                cursor += 2;
                continue;
            }

            if let Some((expanded, advance)) = self.parse_template_ref(&template[cursor + 1..]) {
                dst.push_str(expanded);
                cursor += 1 + advance;
                continue;
            }

            dst.push('$');
            cursor += 1;
        }
    }

    fn parse_template_ref(&self, rest: &str) -> Option<(&'t str, usize)> {
        if let Some(after_open) = rest.strip_prefix('{') {
            let close = after_open.find('}')?;
            let token = &after_open[..close];
            let matched = self.resolve_group_token(token).map_or("", |m| m.as_str());
            return Some((matched, close + 2));
        }

        let token_len = rest
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            .count();
        if token_len == 0 {
            return None;
        }

        let token = &rest[..token_len];
        let matched = self.resolve_group_token(token).map_or("", |m| m.as_str());
        Some((matched, token_len))
    }

    fn resolve_group_token(&self, token: &str) -> Option<Match<'t>> {
        if let Ok(index) = token.parse::<usize>() {
            self.get(index)
        } else {
            self.name(token)
        }
    }
}

/// Compiled regular expression.
#[derive(Debug, Clone)]
pub struct Regex {
    source: String,
    program: Program,
}

impl Regex {
    /// Parses and compiles `pattern`.
    pub fn new(pattern: &str) -> Result<Self, RegexError> {
        let parsed = parser::parse(pattern)?;
        let program = compiler::compile(&parsed)?;
        Ok(Self {
            source: pattern.to_string(),
            program,
        })
    }

    pub fn as_str(&self) -> &str {
        &self.source
    }

    pub fn is_match(&self, text: &str) -> bool {
        self.find(text).is_some()
    }

    pub fn try_is_match(&self, text: &str) -> Result<bool, RegexError> {
        Ok(self.try_find(text)?.is_some())
    }

    pub fn find<'t>(&self, text: &'t str) -> Option<Match<'t>> {
        self.try_find_at(text, 0).ok().flatten()
    }

    pub fn try_find<'t>(&self, text: &'t str) -> Result<Option<Match<'t>>, RegexError> {
        self.try_find_at(text, 0)
    }

    pub fn find_at<'t>(&self, text: &'t str, start: usize) -> Option<Match<'t>> {
        self.try_find_at(text, start).ok().flatten()
    }

    pub fn try_find_at<'t>(&self, text: &'t str, start: usize) -> Result<Option<Match<'t>>, RegexError> {
        let Some(captures) = self.try_captures_at(text, start)? else {
            return Ok(None);
        };
        Ok(captures.get(0))
    }

    pub fn captures<'t>(&self, text: &'t str) -> Option<Captures<'t>> {
        self.try_captures_at(text, 0).ok().flatten()
    }

    pub fn try_captures<'t>(&self, text: &'t str) -> Result<Option<Captures<'t>>, RegexError> {
        self.try_captures_at(text, 0)
    }

    pub fn try_captures_at<'t>(
        &self,
        text: &'t str,
        start: usize,
    ) -> Result<Option<Captures<'t>>, RegexError> {
        if start > text.len() {
            return Ok(None);
        }
        let Some(slots) = vm::find_slots(&self.program, text, start)? else {
            return Ok(None);
        };
        Ok(Some(Captures {
            text,
            slots,
            names: self.program.capture_names.clone(),
        }))
    }

    pub fn find_iter<'r, 't>(&'r self, text: &'t str) -> Matches<'r, 't> {
        Matches {
            inner: self.captures_iter(text),
        }
    }

    pub fn captures_iter<'r, 't>(&'r self, text: &'t str) -> CaptureMatches<'r, 't> {
        CaptureMatches {
            regex: self,
            text,
            cursor: 0,
            finished: false,
        }
    }

    pub fn replace(&self, text: &str, replacement: &str) -> String {
        let Some(caps) = self.captures(text) else {
            return text.to_string();
        };
        let Some(full) = caps.get(0) else {
            return text.to_string();
        };

        let mut output = String::with_capacity(text.len());
        output.push_str(&text[..full.start()]);
        caps.expand(replacement, &mut output);
        output.push_str(&text[full.end()..]);
        output
    }

    pub fn replace_all(&self, text: &str, replacement: &str) -> String {
        self.replace_all_fn(text, |caps| {
            let mut expanded = String::new();
            caps.expand(replacement, &mut expanded);
            expanded
        })
    }

    pub fn replace_all_fn<F>(&self, text: &str, mut replacer: F) -> String
    where
        F: FnMut(&Captures<'_>) -> String,
    {
        let mut output = String::with_capacity(text.len());
        let mut last_end = 0;

        for caps in self.captures_iter(text) {
            let Some(full) = caps.get(0) else {
                continue;
            };
            output.push_str(&text[last_end..full.start()]);
            output.push_str(&replacer(&caps));
            last_end = full.end();
        }

        output.push_str(&text[last_end..]);
        output
    }

    pub fn split<'r, 't>(&'r self, text: &'t str) -> Split<'r, 't> {
        Split {
            matches: self.find_iter(text),
            text,
            last_end: 0,
            done: false,
        }
    }
}

/// Escapes all regex meta-characters in `literal`.
pub fn escape(literal: &str) -> String {
    let mut output = String::with_capacity(literal.len());
    for ch in literal.chars() {
        if matches!(
            ch,
            '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$'
        ) {
            output.push('\\');
        }
        output.push(ch);
    }
    output
}

/// Iterator over non-overlapping [`Match`] spans.
pub struct Matches<'r, 't> {
    inner: CaptureMatches<'r, 't>,
}

impl<'t> Iterator for Matches<'_, 't> {
    type Item = Match<'t>;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().and_then(|caps| caps.get(0))
    }
}

/// Iterator over non-overlapping [`Captures`].
pub struct CaptureMatches<'r, 't> {
    regex: &'r Regex,
    text: &'t str,
    cursor: usize,
    finished: bool,
}

impl<'t> Iterator for CaptureMatches<'_, 't> {
    type Item = Captures<'t>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished || self.cursor > self.text.len() {
            return None;
        }

        let caps = self.regex.try_captures_at(self.text, self.cursor).ok().flatten()?;
        let full = caps.get(0)?;

        if full.end() > full.start() {
            self.cursor = full.end();
        } else if full.end() < self.text.len() {
            let next_char = self.text[full.end()..].chars().next()?;
            self.cursor = full.end() + next_char.len_utf8();
        } else {
            self.finished = true;
        }

        Some(caps)
    }
}

/// Iterator over slices separated by regex matches.
pub struct Split<'r, 't> {
    matches: Matches<'r, 't>,
    text: &'t str,
    last_end: usize,
    done: bool,
}

impl<'t> Iterator for Split<'_, 't> {
    type Item = &'t str;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        if let Some(found) = self.matches.next() {
            let piece = &self.text[self.last_end..found.start()];
            self.last_end = found.end();
            return Some(piece);
        }
        self.done = true;
        Some(&self.text[self.last_end..])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pike_vm_captures() {
        let sql = Regex::new(
            r"(?i)(?:INSERT\s+INTO|UPDATE|DELETE\s+FROM|CREATE\s+TABLE)\s+([a-zA-Z0-9_]+)",
        )
        .unwrap();
        let caps = sql.captures("insert into users values (1)").unwrap();
        assert_eq!(caps.get(1).map(|m| m.as_str()), Some("users"));

        let lazy = Regex::new(r#""(.*?)""#).unwrap();
        let hits: Vec<&str> = lazy.find_iter(r#"a "one" b "two""#).map(|m| m.as_str()).collect();
        assert_eq!(hits, vec![r#""one""#, r#""two""#]);

        let named = Regex::new(r"(?P<verb>get|post)\s+(?<path>/[^\s]+)").unwrap();
        let caps = named.captures("post /v1/chat").unwrap();
        assert_eq!(caps.name("verb").map(|m| m.as_str()), Some("post"));
        assert_eq!(caps.name("path").map(|m| m.as_str()), Some("/v1/chat"));
    }

    #[test]
    fn pike_vm_linear_time() {
        let evil = Regex::new(r"(a+)+b").unwrap();
        let input = "a".repeat(60);
        assert!(!evil.is_match(&input));
    }

    #[test]
    fn lookarounds_and_replace() {
        let label = Regex::new(r"^[a-z0-9](?:[a-z0-9-]{0,10})(?<!-)$").unwrap();
        assert!(label.is_match("my-host1"));
        assert!(!label.is_match("my-host-"));

        let ahead = Regex::new(r"foo(?=bar)").unwrap();
        assert_eq!(ahead.find("foobaz foobar").map(|m| (m.start(), m.as_str())), Some((7, "foo")));

        let dup = Regex::new(r"\b(\w+)\s+\1\b").unwrap();
        assert_eq!(dup.find("the the cat").map(|m| m.as_str()), Some("the the"));

        let swap = Regex::new(r"(\w+)=(\w+)").unwrap();
        assert_eq!(swap.replace_all("a=1 b=2", "$2:$1"), "1:a 2:b");

        let splitter = Regex::new(r"\n\s*\n").unwrap();
        let paragraphs: Vec<&str> = splitter.split("one\n\ntwo\n  \nthree").collect();
        assert_eq!(paragraphs, vec!["one", "two", "three"]);
    }
}
