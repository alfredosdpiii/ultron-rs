//! Path glob matcher supporting `*`, `?`, `**`, `[abc]`/`[!a-z]`, and nested `{a,b}` braces.

use std::fmt;
use std::path::Path;

use crate::Regex;

/// Errors returned when compiling a glob pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GlobError {
    UnclosedBrace,
    UnclosedBracket,
    InvalidRegex(String),
}

impl fmt::Display for GlobError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnclosedBrace => write!(formatter, "unclosed '{{' in glob pattern"),
            Self::UnclosedBracket => write!(formatter, "unclosed '[' in glob pattern"),
            Self::InvalidRegex(detail) => write!(formatter, "glob compilation failed: {detail}"),
        }
    }
}

impl std::error::Error for GlobError {}

/// Compiled glob pattern matching POSIX slash-separated paths.
#[derive(Debug, Clone)]
pub struct Glob {
    pattern: String,
    regex: Regex,
}

impl Glob {
    /// Compiles a glob expression into a linear-time matcher.
    pub fn new(pattern: &str) -> Result<Self, GlobError> {
        let regex_source = glob_to_regex(pattern)?;
        let regex = Regex::new(&regex_source).map_err(|err| GlobError::InvalidRegex(err.to_string()))?;
        Ok(Self {
            pattern: pattern.to_string(),
            regex,
        })
    }

    pub fn as_str(&self) -> &str {
        &self.pattern
    }

    pub fn matches(&self, candidate: &str) -> bool {
        let normalized = normalize_separators(candidate);
        self.regex.is_match(&normalized)
    }

    pub fn matches_path(&self, path: &Path) -> bool {
        self.matches(&path.to_string_lossy())
    }
}

/// Collection of compiled globs where a path matches if any member glob matches.
#[derive(Debug, Clone, Default)]
pub struct GlobSet {
    globs: Vec<Glob>,
}

impl GlobSet {
    pub fn new(patterns: &[&str]) -> Result<Self, GlobError> {
        let mut globs = Vec::with_capacity(patterns.len());
        for &pattern in patterns {
            globs.push(Glob::new(pattern)?);
        }
        Ok(Self { globs })
    }

    pub fn is_empty(&self) -> bool {
        self.globs.is_empty()
    }

    pub fn matches(&self, candidate: &str) -> bool {
        self.globs.iter().any(|glob| glob.matches(candidate))
    }

    pub fn matches_path(&self, path: &Path) -> bool {
        let text = path.to_string_lossy();
        self.matches(&text)
    }
}

fn normalize_separators(input: &str) -> String {
    if !input.contains('\\') {
        return input.to_string();
    }
    input.replace('\\', "/")
}

fn glob_to_regex(pattern: &str) -> Result<String, GlobError> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut output = String::with_capacity(pattern.len() * 2 + 4);
    output.push('^');
    translate_slice(&chars, 0, &mut output, false)?;
    output.push('$');
    Ok(output)
}

fn translate_slice(
    chars: &[char],
    start: usize,
    output: &mut String,
    in_brace: bool,
) -> Result<usize, GlobError> {
    let mut index = start;

    while index < chars.len() {
        let ch = chars[index];
        if in_brace && matches!(ch, ',' | '}') {
            return Ok(index);
        }

        match ch {
            '\\' => index = translate_escape(chars, index, output),
            '*' => index = translate_star(chars, index, output),
            '?' => {
                output.push_str("[^/]");
                index += 1;
            }
            '[' => index = translate_bracket(chars, index, output)?,
            '{' => index = translate_brace(chars, index, output)?,
            other => {
                push_escaped_literal(output, other);
                index += 1;
            }
        }
    }

    if in_brace {
        return Err(GlobError::UnclosedBrace);
    }
    Ok(index)
}

fn translate_escape(chars: &[char], index: usize, output: &mut String) -> usize {
    if let Some(&escaped) = chars.get(index + 1) {
        push_escaped_literal(output, escaped);
        index + 2
    } else {
        output.push_str("\\\\");
        index + 1
    }
}

fn translate_star(chars: &[char], index: usize, output: &mut String) -> usize {
    if chars.get(index + 1) != Some(&'*') {
        output.push_str("[^/]*");
        return index + 1;
    }

    let mut next = index + 2;
    while chars.get(next) == Some(&'*') {
        next += 1;
    }

    if chars.get(next) == Some(&'/') {
        output.push_str("(?:.*/)?");
        next + 1
    } else {
        output.push_str(".*");
        next
    }
}

fn translate_bracket(chars: &[char], start: usize, output: &mut String) -> Result<usize, GlobError> {
    let mut index = start + 1;
    output.push('[');

    if matches!(chars.get(index), Some('!' | '^')) {
        output.push('^');
        index += 1;
    }

    let mut first = true;
    while index < chars.len() {
        let ch = chars[index];
        if ch == ']' && !first {
            output.push(']');
            return Ok(index + 1);
        }
        first = false;
        if ch == '\\' && index + 1 < chars.len() {
            output.push('\\');
            output.push(chars[index + 1]);
            index += 2;
            continue;
        }
        output.push(ch);
        index += 1;
    }

    Err(GlobError::UnclosedBracket)
}

fn translate_brace(chars: &[char], start: usize, output: &mut String) -> Result<usize, GlobError> {
    let mut index = start + 1;
    output.push_str("(?:");

    loop {
        index = translate_slice(chars, index, output, true)?;
        match chars.get(index) {
            Some(',') => {
                output.push('|');
                index += 1;
            }
            Some('}') => {
                output.push(')');
                return Ok(index + 1);
            }
            _ => return Err(GlobError::UnclosedBrace),
        }
    }
}

fn push_escaped_literal(output: &mut String, ch: char) {
    if matches!(
        ch,
        '.' | '+' | '*' | '?' | '^' | '$' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '\\'
    ) {
        output.push('\\');
    }
    output.push(ch);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_globs_and_brace_sets() {
        let rust_files = Glob::new("crates/**/*.rs").unwrap();
        assert!(rust_files.matches("crates/jsrt/src/lib.rs"));
        assert!(rust_files.matches("crates/lib.rs"));
        assert!(!rust_files.matches("packages/app.ts"));

        let braces = Glob::new("src/{a,b/*.{ts,tsx}}").unwrap();
        assert!(braces.matches("src/a"));
        assert!(braces.matches("src/b/view.tsx"));
        assert!(!braces.matches("src/b/view.rs"));

        let negated = Glob::new("[!0-9]?.txt").unwrap();
        assert!(negated.matches("a1.txt"));
        assert!(!negated.matches("1a.txt"));

        let set = GlobSet::new(&["*.md", "src/*.rs"]).unwrap();
        assert!(set.matches("README.md"));
        assert!(set.matches("src/main.rs"));
        assert!(!set.matches("Cargo.toml"));
    }
}
