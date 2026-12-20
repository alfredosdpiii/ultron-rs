//! Recursive-descent parser for Rust/PCRE-subset regular expressions.

use crate::ast::{
    Assertion, CharClass, ClassItem, Expr, Flags, LookaroundKind, ParsedPattern, RegexError,
};

const MAX_BOUNDED_REPEAT: usize = 256;

/// Parses `pattern` into a typed regex AST with capture metadata.
pub fn parse(pattern: &str) -> Result<ParsedPattern, RegexError> {
    let mut parser = Parser {
        src: pattern,
        pos: 0,
        flags: Flags::default(),
        capture_count: 0,
        capture_names: Vec::new(),
        uses_backtracking: false,
    };

    let expr = parser.parse_alt()?;
    if parser.pos < parser.src.len() {
        return Err(parser.err("unexpected closing ')'"));
    }

    Ok(ParsedPattern {
        expr,
        capture_count: parser.capture_count,
        capture_names: parser.capture_names,
        uses_backtracking: parser.uses_backtracking,
    })
}

fn apply_inline_flag(flags: &mut Flags, ch: char, enabling: bool) -> Option<()> {
    match ch {
        'i' => flags.case_insensitive = enabling,
        'm' => flags.multi_line = enabling,
        's' => flags.dot_matches_new_line = enabling,
        _ => return None,
    }
    Some(())
}

fn escape_assertion(code: char) -> Option<Assertion> {
    match code {
        'A' => Some(Assertion::StartText),
        'z' | 'Z' => Some(Assertion::EndText),
        'b' => Some(Assertion::WordBoundary),
        'B' => Some(Assertion::NotWordBoundary),
        _ => None,
    }
}

fn escape_shorthand_class(code: char) -> Option<ClassItem> {
    match code {
        'd' => Some(ClassItem::Digit),
        'D' => Some(ClassItem::NotDigit),
        'w' => Some(ClassItem::Word),
        'W' => Some(ClassItem::NotWord),
        's' => Some(ClassItem::Space),
        'S' => Some(ClassItem::NotSpace),
        _ => None,
    }
}

struct Parser<'a> {
    src: &'a str,
    pos: usize,
    flags: Flags,
    capture_count: usize,
    capture_names: Vec<(String, usize)>,
    uses_backtracking: bool,
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn starts_with(&self, prefix: &str) -> bool {
        self.src[self.pos..].starts_with(prefix)
    }

    fn err(&self, message: impl Into<String>) -> RegexError {
        RegexError::Syntax {
            position: self.pos,
            message: message.into(),
        }
    }

    fn parse_alt(&mut self) -> Result<Expr, RegexError> {
        let mut branches = vec![self.parse_concat()?];
        while self.peek() == Some('|') {
            self.bump();
            branches.push(self.parse_concat()?);
        }

        if branches.len() == 1 {
            Ok(branches.pop().unwrap_or(Expr::Empty))
        } else {
            Ok(Expr::Alt(branches))
        }
    }

    fn parse_concat(&mut self) -> Result<Expr, RegexError> {
        let mut items = Vec::new();

        while let Some(ch) = self.peek() {
            if matches!(ch, '|' | ')') {
                break;
            }
            let atom = self.parse_quantified()?;
            if !matches!(atom, Expr::Empty) {
                items.push(atom);
            }
        }

        match items.len() {
            0 => Ok(Expr::Empty),
            1 => Ok(items.pop().unwrap_or(Expr::Empty)),
            _ => Ok(Expr::Concat(items)),
        }
    }

    fn next_quantifier_bounds(&mut self) -> Result<Option<(usize, Option<usize>)>, RegexError> {
        match self.peek() {
            Some('*') => {
                self.bump();
                Ok(Some((0, None)))
            }
            Some('+') => {
                self.bump();
                Ok(Some((1, None)))
            }
            Some('?') => {
                self.bump();
                Ok(Some((0, Some(1))))
            }
            Some('{') => self.try_parse_braced_quantifier(),
            _ => Ok(None),
        }
    }

    fn parse_quantified(&mut self) -> Result<Expr, RegexError> {
        let mut atom = self.parse_atom()?;

        while let Some((min, max)) = self.next_quantifier_bounds()? {
            if matches!(atom, Expr::Empty | Expr::Assert(_)) {
                return Err(self.err("quantifier cannot repeat an empty or zero-width item"));
            }

            let greedy = self.peek() != Some('?');
            if !greedy {
                self.bump();
            }

            atom = Expr::Repeat {
                expr: Box::new(atom),
                min,
                max,
                greedy,
            };
        }

        Ok(atom)
    }

    fn read_braced_upper(&mut self, min: usize) -> Result<Option<Option<usize>>, RegexError> {
        if self.peek() == Some('}') {
            self.bump();
            return Ok(Some(None));
        }
        let Some(upper) = self.read_decimal() else {
            return Ok(None);
        };
        if self.peek() != Some('}') {
            return Ok(None);
        }
        self.bump();
        if upper < min {
            return Err(self.err("quantifier max is smaller than min"));
        }
        Ok(Some(Some(upper)))
    }

    fn try_parse_braced_quantifier(&mut self) -> Result<Option<(usize, Option<usize>)>, RegexError> {
        let saved = self.pos;
        self.bump();
        let Some(min) = self.read_decimal() else {
            self.pos = saved;
            return Ok(None);
        };

        let max = match self.peek() {
            Some('}') => {
                self.bump();
                Some(min)
            }
            Some(',') => {
                self.bump();
                let Some(upper) = self.read_braced_upper(min)? else {
                    self.pos = saved;
                    return Ok(None);
                };
                upper
            }
            _ => {
                self.pos = saved;
                return Ok(None);
            }
        };

        if min > MAX_BOUNDED_REPEAT || max.is_some_and(|upper| upper > MAX_BOUNDED_REPEAT) {
            return Err(RegexError::TooManyRepetitions(MAX_BOUNDED_REPEAT));
        }
        Ok(Some((min, max)))
    }

    fn read_decimal(&mut self) -> Option<usize> {
        let start = self.pos;
        while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
            self.bump();
        }
        if self.pos == start {
            return None;
        }
        self.src[start..self.pos].parse::<usize>().ok()
    }

    fn parse_atom(&mut self) -> Result<Expr, RegexError> {
        let Some(ch) = self.peek() else {
            return Ok(Expr::Empty);
        };

        match ch {
            '.' => {
                self.bump();
                Ok(Expr::Any {
                    dot_all: self.flags.dot_matches_new_line,
                })
            }
            '^' => {
                self.bump();
                let kind = if self.flags.multi_line {
                    Assertion::StartLine
                } else {
                    Assertion::StartText
                };
                Ok(Expr::Assert(kind))
            }
            '$' => {
                self.bump();
                let kind = if self.flags.multi_line {
                    Assertion::EndLine
                } else {
                    Assertion::EndText
                };
                Ok(Expr::Assert(kind))
            }
            '[' => self.parse_char_class(),
            '(' => self.parse_group(),
            '\\' => self.parse_escape_atom(),
            '*' | '+' | '?' => Err(self.err("dangling repetition operator")),
            literal => {
                self.bump();
                Ok(Expr::Literal {
                    ch: literal,
                    fold_case: self.flags.case_insensitive,
                })
            }
        }
    }

    fn parse_group(&mut self) -> Result<Expr, RegexError> {
        self.bump();

        if self.starts_with("?:") {
            self.pos += 2;
            return self.parse_group_body(None, self.flags);
        }
        if self.is_named_group_prefix() {
            return self.parse_named_group();
        }
        if let Some(kind) = self.consume_lookaround_prefix() {
            self.uses_backtracking = true;
            let body = self.parse_alt()?;
            self.expect_close_paren()?;
            return Ok(Expr::Lookaround {
                kind,
                expr: Box::new(body),
            });
        }
        if self.peek() == Some('?') {
            return self.parse_flag_group();
        }

        self.capture_count += 1;
        let index = self.capture_count;
        self.parse_group_body(Some(index), self.flags)
    }

    fn is_named_group_prefix(&self) -> bool {
        if self.starts_with("?P<") {
            return true;
        }
        self.starts_with("?<") && !self.starts_with("?<=") && !self.starts_with("?<!")
    }

    fn consume_lookaround_prefix(&mut self) -> Option<LookaroundKind> {
        const PREFIXES: [(&str, LookaroundKind); 4] = [
            ("?=", LookaroundKind::PositiveAhead),
            ("?!", LookaroundKind::NegativeAhead),
            ("?<=", LookaroundKind::PositiveBehind),
            ("?<!", LookaroundKind::NegativeBehind),
        ];

        for (prefix, kind) in PREFIXES {
            if self.starts_with(prefix) {
                self.pos += prefix.len();
                return Some(kind);
            }
        }
        None
    }

    fn parse_named_group(&mut self) -> Result<Expr, RegexError> {
        if self.starts_with("?P<") {
            self.pos += 3;
        } else {
            self.pos += 2;
        }

        let start = self.pos;
        while self.peek().is_some_and(|ch| ch != '>') {
            self.bump();
        }
        if self.peek() != Some('>') || self.pos == start {
            return Err(self.err("unterminated named capture group"));
        }

        let name = self.src[start..self.pos].to_string();
        self.bump();

        self.capture_count += 1;
        let index = self.capture_count;
        self.capture_names.push((name, index));
        self.parse_group_body(Some(index), self.flags)
    }

    fn parse_flag_group(&mut self) -> Result<Expr, RegexError> {
        self.bump();
        let mut updated = self.flags;
        let mut enabling = true;

        while let Some(ch) = self.peek() {
            if ch == ')' {
                self.bump();
                self.flags = updated;
                return Ok(Expr::Empty);
            }
            if ch == ':' {
                self.bump();
                let saved = self.flags;
                self.flags = updated;
                return self.parse_group_body(None, saved);
            }
            if ch == '-' {
                enabling = false;
                self.bump();
                continue;
            }
            apply_inline_flag(&mut updated, ch, enabling).ok_or_else(|| {
                self.err(format!("unsupported inline flag '{ch}'"))
            })?;
            self.bump();
        }

        Err(self.err("unterminated inline flag group"))
    }

    fn parse_group_body(&mut self, index: Option<usize>, restore: Flags) -> Result<Expr, RegexError> {
        let body = self.parse_alt()?;
        self.expect_close_paren()?;
        self.flags = restore;
        Ok(Expr::Group {
            index,
            expr: Box::new(body),
        })
    }

    fn expect_close_paren(&mut self) -> Result<(), RegexError> {
        if self.bump() != Some(')') {
            return Err(self.err("unclosed group '('"));
        }
        Ok(())
    }

    fn parse_escape_atom(&mut self) -> Result<Expr, RegexError> {
        self.bump();
        let Some(code) = self.bump() else {
            return Err(self.err("trailing backslash"));
        };

        let fold = self.flags.case_insensitive;
        if let Some(assertion) = escape_assertion(code) {
            return Ok(Expr::Assert(assertion));
        }
        if let Some(item) = escape_shorthand_class(code) {
            return Ok(Expr::Class {
                class: CharClass::single(item),
                fold_case: fold,
            });
        }
        if code == 'p' {
            let item = self.parse_unicode_property()?;
            return Ok(Expr::Class {
                class: CharClass::single(item),
                fold_case: fold,
            });
        }
        if code.is_ascii_digit() && code != '0' {
            let group = (code as u8 - b'0') as usize;
            self.uses_backtracking = true;
            return Ok(Expr::Backref {
                group,
                fold_case: fold,
            });
        }

        let ch = self.decode_char_escape(code)?;
        Ok(Expr::Literal {
            ch,
            fold_case: fold,
        })
    }

    fn parse_unicode_property(&mut self) -> Result<ClassItem, RegexError> {
        if self.bump() != Some('{') {
            return Err(self.err("expected '{' after \\p"));
        }
        let start = self.pos;
        while self.peek().is_some_and(|ch| ch != '}') {
            self.bump();
        }
        if self.bump() != Some('}') {
            return Err(self.err("unterminated \\p{...} property"));
        }

        let name = &self.src[start..self.pos - 1];
        match name {
            "L" | "Letter" => Ok(ClassItem::UnicodeLetter),
            "N" | "Number" => Ok(ClassItem::UnicodeNumber),
            "Lu" | "Uppercase_Letter" => Ok(ClassItem::UnicodeUpper),
            "Ll" | "Lowercase_Letter" => Ok(ClassItem::UnicodeLower),
            _ => Err(self.err(format!("unsupported unicode property '\\p{{{name}}}'"))),
        }
    }

    fn decode_char_escape(&mut self, code: char) -> Result<char, RegexError> {
        match code {
            'n' => Ok('\n'),
            'r' => Ok('\r'),
            't' => Ok('\t'),
            'f' => Ok('\x0c'),
            'v' => Ok('\x0b'),
            '0' => Ok('\0'),
            'x' => self.read_hex_char(2),
            'u' => self.read_unicode_escape(),
            other => Ok(other),
        }
    }

    fn read_unicode_escape(&mut self) -> Result<char, RegexError> {
        if self.peek() != Some('{') {
            return self.read_hex_char(4);
        }
        self.bump();
        let start = self.pos;
        while self.peek().is_some_and(|ch| ch != '}') {
            self.bump();
        }
        if self.bump() != Some('}') || self.pos <= start + 1 {
            return Err(self.err("unterminated \\u{...} escape"));
        }
        let hex = &self.src[start..self.pos - 1];
        let value = u32::from_str_radix(hex, 16).map_err(|_| self.err("invalid hex in \\u{...}"))?;
        char::from_u32(value).ok_or_else(|| self.err("invalid Unicode scalar value"))
    }

    fn read_hex_char(&mut self, digits: usize) -> Result<char, RegexError> {
        let start = self.pos;
        for _ in 0..digits {
            if self.bump().is_none() {
                return Err(self.err("truncated hex escape"));
            }
        }
        let hex = &self.src[start..self.pos];
        let value = u32::from_str_radix(hex, 16).map_err(|_| self.err("invalid hex escape"))?;
        char::from_u32(value).ok_or_else(|| self.err("invalid Unicode scalar value"))
    }

    fn parse_char_class(&mut self) -> Result<Expr, RegexError> {
        self.bump();
        let negated = if self.peek() == Some('^') {
            self.bump();
            true
        } else {
            false
        };

        let mut items = Vec::new();
        let mut first = true;

        while let Some(ch) = self.peek() {
            if ch == ']' && !first {
                self.bump();
                return Ok(Expr::Class {
                    class: CharClass { negated, items },
                    fold_case: self.flags.case_insensitive,
                });
            }
            first = false;
            self.parse_class_element(&mut items)?;
        }

        Err(self.err("unclosed character class '['"))
    }

    fn parse_class_element(&mut self, items: &mut Vec<ClassItem>) -> Result<(), RegexError> {
        let first_item = self.read_class_atom()?;

        if let ClassItem::Range(start, end) = first_item
            && start == end
            && self.peek() == Some('-')
            && !self.starts_with("-]")
        {
            self.bump();
            let upper = self.read_class_atom()?;
            let ClassItem::Range(hi, hi_end) = upper else {
                return Err(self.err("invalid character class range"));
            };
            if hi != hi_end || hi < start {
                return Err(self.err("reversed character class range"));
            }
            items.push(ClassItem::Range(start, hi));
            return Ok(());
        }

        items.push(first_item);
        Ok(())
    }

    fn read_class_atom(&mut self) -> Result<ClassItem, RegexError> {
        let Some(ch) = self.bump() else {
            return Err(self.err("unclosed character class '['"));
        };
        if ch != '\\' {
            return Ok(ClassItem::Range(ch, ch));
        }

        let Some(code) = self.bump() else {
            return Err(self.err("trailing backslash in character class"));
        };
        match code {
            'd' => Ok(ClassItem::Digit),
            'D' => Ok(ClassItem::NotDigit),
            'w' => Ok(ClassItem::Word),
            'W' => Ok(ClassItem::NotWord),
            's' => Ok(ClassItem::Space),
            'S' => Ok(ClassItem::NotSpace),
            'p' => self.parse_unicode_property(),
            other => {
                let decoded = self.decode_char_escape(other)?;
                Ok(ClassItem::Range(decoded, decoded))
            }
        }
    }
}
