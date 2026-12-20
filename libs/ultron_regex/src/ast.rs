//! Regex AST, character classes, inline flags, and error types.

use std::fmt;

/// Errors returned when parsing, compiling, or executing a regular expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegexError {
    Syntax { position: usize, message: String },
    TooManyRepetitions(usize),
    InvalidBackreference(usize),
    BacktrackLimitExceeded,
}

impl fmt::Display for RegexError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax { position, message } => {
                write!(formatter, "regex syntax error at byte {position}: {message}")
            }
            Self::TooManyRepetitions(limit) => {
                write!(formatter, "quantifier repetition exceeds limit {limit}")
            }
            Self::InvalidBackreference(index) => {
                write!(formatter, "invalid backreference \\{index}")
            }
            Self::BacktrackLimitExceeded => {
                write!(formatter, "regex backtracking step limit exceeded")
            }
        }
    }
}

impl std::error::Error for RegexError {}

/// Active regex flags (`(?i)`, `(?m)`, `(?s)`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Flags {
    pub case_insensitive: bool,
    pub multi_line: bool,
    pub dot_matches_new_line: bool,
}

/// Zero-width boundary assertions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Assertion {
    StartText,
    EndText,
    StartLine,
    EndLine,
    WordBoundary,
    NotWordBoundary,
}

/// Lookahead and lookbehind directions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookaroundKind {
    PositiveAhead,
    NegativeAhead,
    PositiveBehind,
    NegativeBehind,
}

/// One element inside a `[...]` character class or shorthand class (`\d`, `\w`, `\s`, `\p{...}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClassItem {
    Range(char, char),
    Digit,
    NotDigit,
    Word,
    NotWord,
    Space,
    NotSpace,
    UnicodeLetter,
    UnicodeNumber,
    UnicodeUpper,
    UnicodeLower,
}

/// Character class matching a single Unicode scalar value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CharClass {
    pub negated: bool,
    pub items: Vec<ClassItem>,
}

impl CharClass {
    pub fn single(item: ClassItem) -> Self {
        Self {
            negated: false,
            items: vec![item],
        }
    }

    pub fn matches(&self, ch: char, fold_case: bool) -> bool {
        let hit = self.items.iter().any(|item| item_matches(item, ch, fold_case));
        if self.negated { !hit } else { hit }
    }
}

pub fn is_word_char(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

pub fn chars_equal(lhs: char, rhs: char, fold_case: bool) -> bool {
    if lhs == rhs {
        return true;
    }
    if !fold_case {
        return false;
    }
    if lhs.is_ascii() && rhs.is_ascii() {
        return lhs.eq_ignore_ascii_case(&rhs);
    }
    lhs.to_lowercase().eq(rhs.to_lowercase())
}

fn char_in_range(ch: char, start: char, end: char, fold_case: bool) -> bool {
    if ch >= start && ch <= end {
        return true;
    }
    if !fold_case {
        return false;
    }
    if ch.is_ascii() && start.is_ascii() && end.is_ascii() {
        let lower = ch.to_ascii_lowercase();
        let upper = ch.to_ascii_uppercase();
        return (lower >= start && lower <= end) || (upper >= start && upper <= end);
    }
    ch.to_lowercase().any(|mapped| mapped >= start && mapped <= end)
        || ch.to_uppercase().any(|mapped| mapped >= start && mapped <= end)
}

fn item_matches(item: &ClassItem, ch: char, fold_case: bool) -> bool {
    match *item {
        ClassItem::Range(start, end) => char_in_range(ch, start, end, fold_case),
        ClassItem::Digit => ch.is_ascii_digit(),
        ClassItem::NotDigit => !ch.is_ascii_digit(),
        ClassItem::Word => is_word_char(ch),
        ClassItem::NotWord => !is_word_char(ch),
        ClassItem::Space => ch.is_whitespace(),
        ClassItem::NotSpace => !ch.is_whitespace(),
        ClassItem::UnicodeLetter => ch.is_alphabetic(),
        ClassItem::UnicodeNumber => ch.is_numeric(),
        ClassItem::UnicodeUpper => ch.is_uppercase() || (fold_case && ch.is_alphabetic()),
        ClassItem::UnicodeLower => ch.is_lowercase() || (fold_case && ch.is_alphabetic()),
    }
}

/// Parsed regular expression syntax tree.
#[derive(Debug, Clone)]
pub enum Expr {
    Empty,
    Literal { ch: char, fold_case: bool },
    Any { dot_all: bool },
    Class { class: CharClass, fold_case: bool },
    Assert(Assertion),
    Group { index: Option<usize>, expr: Box<Expr> },
    Repeat {
        expr: Box<Expr>,
        min: usize,
        max: Option<usize>,
        greedy: bool,
    },
    Concat(Vec<Expr>),
    Alt(Vec<Expr>),
    Lookaround { kind: LookaroundKind, expr: Box<Expr> },
    Backref { group: usize, fold_case: bool },
}

/// Output of the regex parser.
#[derive(Debug, Clone)]
pub struct ParsedPattern {
    pub expr: Expr,
    pub capture_count: usize,
    pub capture_names: Vec<(String, usize)>,
    pub uses_backtracking: bool,
}
