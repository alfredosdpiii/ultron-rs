//! Theme text styles matching chalk 6 at color levels 0..=3.

/// One of chalk's text modifiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextStyle {
    Bold,
    Italic,
    Underline,
    Inverse,
    Strikethrough,
}

fn split_line_ending(line: &str) -> (&str, &'static str) {
    match line.strip_suffix('\r') {
        Some(stripped) => (stripped, "\r\n"),
        None => (line, "\n"),
    }
}

impl TextStyle {
    fn codes(self) -> (&'static str, &'static str) {
        match self {
            TextStyle::Bold => ("\x1b[1m", "\x1b[22m"),
            TextStyle::Italic => ("\x1b[3m", "\x1b[23m"),
            TextStyle::Underline => ("\x1b[4m", "\x1b[24m"),
            TextStyle::Inverse => ("\x1b[7m", "\x1b[27m"),
            TextStyle::Strikethrough => ("\x1b[9m", "\x1b[29m"),
        }
    }

    /// Re-open the style after nested close codes, close and re-open around each line break,
    /// then wrap the whole string.
    pub fn apply(self, text: &str, level: u8) -> String {
        if level == 0 || text.is_empty() {
            return text.to_string();
        }
        let (open, close) = self.codes();
        let reopened;
        let mut rest = text;

        if rest.contains('\x1b') {
            reopened = rest.replace(close, &format!("{close}{open}"));
            rest = &reopened;
        }

        let mut out = String::from(open);
        while let Some(pos) = rest.find('\n') {
            let (line, newline) = split_line_ending(&rest[..pos]);
            out.push_str(line);
            out.push_str(close);
            out.push_str(newline);
            out.push_str(open);
            rest = &rest[pos + 1..];
        }

        out.push_str(rest);
        out.push_str(close);
        out
    }
}
