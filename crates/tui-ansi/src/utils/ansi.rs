use std::borrow::Cow;
use std::fmt::Write;

/// Remove ANSI, OSC and APC sequences while preserving visible text.
pub fn strip_terminal_sequences(text: &str) -> String {
    let Some(first) = text.find('\x1b') else {
        return text.to_string();
    };
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..first]);
    let mut pos = first;
    while pos < text.len() {
        if let Some(len) = ansi_len(text, pos) {
            pos += len;
        } else {
            out.push('\x1b');
            pos += 1;
        }
        match text[pos..].find('\x1b') {
            Some(offset) => {
                out.push_str(&text[pos..pos + offset]);
                pos += offset;
            }
            None => {
                out.push_str(&text[pos..]);
                break;
            }
        }
    }
    out
}

/// Expand Thai/Lao AM vowels and tabs the way terminals draw them.
pub fn normalize_terminal_output(text: &str) -> String {
    let expanded = text
        .replace('\u{0E33}', "\u{0E4D}\u{0E32}")
        .replace('\u{0EB3}', "\u{0ECD}\u{0EB2}");
    if !expanded.contains('\t') {
        return expanded;
    }
    let mut out = String::with_capacity(expanded.len() + 8);
    let mut pos = 0;
    while pos < expanded.len() {
        if let Some(len) = ansi_len(&expanded, pos) {
            out.push_str(&expanded[pos..pos + len]);
            pos += len;
            continue;
        }
        let ch = expanded[pos..].chars().next().unwrap_or('\0');
        if ch == '\t' {
            out.push_str("   ");
        } else {
            out.push(ch);
        }
        pos += ch.len_utf8();
    }
    out
}

fn string_seq_len(bytes: &[u8], pos: usize) -> Option<usize> {
    let mut cursor = pos + 2;
    while cursor < bytes.len() {
        if bytes[cursor] == 0x07 {
            return Some(cursor + 1 - pos);
        }
        if bytes[cursor] == 0x1b && bytes.get(cursor + 1) == Some(&b'\\') {
            return Some(cursor + 2 - pos);
        }
        cursor += 1;
    }
    None
}

/// Byte length of the CSI/OSC/APC sequence starting at `pos`, if any.
pub fn ansi_len(text: &str, pos: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.get(pos) != Some(&0x1b) {
        return None;
    }
    match bytes.get(pos + 1) {
        Some(b'[') => {
            let end = bytes[pos + 2..].iter().position(|byte| b"mGKHJ".contains(byte))?;
            Some(end + 3)
        }
        Some(b']') | Some(b'_') => string_seq_len(bytes, pos),
        _ => None,
    }
}

/// Return the escape sequence slice starting at `pos`, if any.
pub fn extract_ansi_code(text: &str, pos: usize) -> Option<&str> {
    ansi_len(text, pos).map(|len| &text[pos..pos + len])
}

/// End byte offset of the plain-text run starting at `start`.
pub(super) fn text_run_end(text: &str, start: usize, stop_at_tab: bool) -> usize {
    let bytes = text.as_bytes();
    let mut end = start;
    while end < bytes.len() {
        let byte = bytes[end];
        if (stop_at_tab && byte == b'\t') || (byte == 0x1b && ansi_len(text, end).is_some()) {
            break;
        }
        end += 1;
    }
    end
}

#[derive(Clone, PartialEq)]
struct Hyperlink {
    params: String,
    url: String,
    bel: bool,
}

enum Osc8 {
    Other,
    Close,
    Open(Hyperlink),
}

fn parse_osc8(code: &str) -> Osc8 {
    let Some(rest) = code.strip_prefix("\x1b]8;") else {
        return Osc8::Other;
    };
    let bel = code.ends_with('\x07');
    let body = if bel {
        &rest[..rest.len().saturating_sub(1)]
    } else {
        &rest[..rest.len().saturating_sub(2)]
    };
    let Some(sep) = body.find(';') else {
        return Osc8::Other;
    };
    let url = &body[sep + 1..];
    if url.is_empty() {
        return Osc8::Close;
    }
    Osc8::Open(Hyperlink {
        params: body[..sep].to_string(),
        url: url.to_string(),
        bel,
    })
}

/// OSC 8 params marking a link target the terminal never sees ([`link_target`]).
macro_rules! target_params {
    () => {
        "viewport-only=1"
    };
}
pub const TARGET_PARAMS: &str = target_params!();
const TARGET_OPEN: &str = concat!("\x1b]8;", target_params!(), ";");
const TARGET_CLOSE: &str = concat!("\x1b]8;", target_params!(), ";\x1b\\");

/// Returns true when `url` contains no control characters that could terminate OSC 8 early.
pub fn clean_link_url(url: &str) -> bool {
    !url.chars().any(char::is_control)
}

/// Wrap `text` in a viewport-only OSC 8 link stripped by [`strip_link_targets`] before output.
pub fn link_target(text: &str, url: &str) -> String {
    if !clean_link_url(url) {
        return text.to_string();
    }
    format!("{TARGET_OPEN}{url}\x1b\\{text}{TARGET_CLOSE}")
}

/// Remove [`link_target`] sequences while leaving all other OSC 8 sequences untouched.
pub fn strip_link_targets(text: &str) -> Cow<'_, str> {
    if !text.contains(TARGET_OPEN) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(offset) = rest.find(TARGET_OPEN) {
        let Some(len) = ansi_len(rest, offset) else {
            break;
        };
        out.push_str(&rest[..offset]);
        rest = &rest[offset + len..];
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// Byte offset where a trailing [`link_target`] sequence begins, if `text` ends with one.
pub(super) fn trailing_link_target(text: &str) -> Option<usize> {
    let offset = text.rfind(TARGET_OPEN)?;
    (ansi_len(text, offset) == Some(text.len() - offset)).then_some(offset)
}

fn osc8_close(link: &Hyperlink) -> &'static str {
    if link.params == TARGET_PARAMS {
        TARGET_CLOSE
    } else if link.bel {
        "\x1b]8;;\x07"
    } else {
        "\x1b]8;;\x1b\\"
    }
}

pub(super) fn active_osc8_close(prefix: &str) -> &'static str {
    if !prefix.contains("\x1b]8;") {
        return "";
    }
    let mut active: Option<Hyperlink> = None;
    let mut pos = 0;
    while pos < prefix.len() {
        if let Some(len) = ansi_len(prefix, pos) {
            match parse_osc8(&prefix[pos..pos + len]) {
                Osc8::Open(link) => active = Some(link),
                Osc8::Close => active = None,
                Osc8::Other => {}
            }
            pos += len;
        } else {
            pos += 1;
        }
    }
    active.map_or("", |link| osc8_close(&link))
}

#[derive(Clone, PartialEq)]
enum SgrColor {
    Basic(u8),
    Indexed(u8, u8),
    Rgb(u8, u8, u8, u8),
    Raw(String),
}

impl SgrColor {
    fn write_to(&self, out: &mut String) {
        match self {
            Self::Basic(code) => {
                let _ = write!(out, "{code}");
            }
            Self::Indexed(prefix, idx) => {
                let _ = write!(out, "{prefix};5;{idx}");
            }
            Self::Rgb(prefix, red, green, blue) => {
                let _ = write!(out, "{prefix};2;{red};{green};{blue}");
            }
            Self::Raw(raw) => out.push_str(raw),
        }
    }
}

fn parse_extended_sgr(
    prefix_str: &str,
    prefix_code: u8,
    rest: &mut std::str::Split<'_, char>,
) -> Option<SgrColor> {
    let mut look = rest.clone();
    let mode = look.next()?;
    let exact_prefix =
        (prefix_code == 38 && prefix_str == "38") || (prefix_code == 48 && prefix_str == "48");
    if mode == "5" {
        let idx = look.next()?;
        *rest = look;
        return Some(match (exact_prefix, idx.parse::<u8>()) {
            (true, Ok(num)) => SgrColor::Indexed(prefix_code, num),
            _ => SgrColor::Raw(format!("{prefix_str};5;{idx}")),
        });
    }
    if mode != "2" {
        return None;
    }
    let red_str = look.next()?;
    let green_str = look.next()?;
    let blue_str = look.next()?;
    *rest = look;
    if exact_prefix
        && let (Ok(red), Ok(green), Ok(blue)) = (
            red_str.parse::<u8>(),
            green_str.parse::<u8>(),
            blue_str.parse::<u8>(),
        )
    {
        return Some(SgrColor::Rgb(prefix_code, red, green, blue));
    }
    Some(SgrColor::Raw(format!(
        "{prefix_str};2;{red_str};{green_str};{blue_str}"
    )))
}

/// Tracks active SGR attributes and OSC 8 links so styles survive line breaks.
#[derive(Default)]
pub struct AnsiCodeTracker {
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    blink: bool,
    inverse: bool,
    hidden: bool,
    strikethrough: bool,
    fg: Option<SgrColor>,
    bg: Option<SgrColor>,
    link: Option<Hyperlink>,
}

impl AnsiCodeTracker {
    fn apply_sgr_enable(&mut self, code: u32) -> bool {
        match code {
            1 => self.bold = true,
            2 => self.dim = true,
            3 => self.italic = true,
            4 => self.underline = true,
            5 => self.blink = true,
            7 => self.inverse = true,
            8 => self.hidden = true,
            9 => self.strikethrough = true,
            _ => return false,
        }
        true
    }

    fn apply_sgr_disable(&mut self, code: u32) -> bool {
        match code {
            21 => self.bold = false,
            22 => {
                self.bold = false;
                self.dim = false;
            }
            23 => self.italic = false,
            24 => self.underline = false,
            25 => self.blink = false,
            27 => self.inverse = false,
            28 => self.hidden = false,
            29 => self.strikethrough = false,
            _ => return false,
        }
        true
    }

    fn apply_sgr_color(&mut self, code: u32) {
        match code {
            39 => self.fg = None,
            49 => self.bg = None,
            val if (30..=37).contains(&val) || (90..=97).contains(&val) => {
                self.fg = Some(SgrColor::Basic(val as u8));
            }
            val if (40..=47).contains(&val) || (100..=107).contains(&val) => {
                self.bg = Some(SgrColor::Basic(val as u8));
            }
            _ => {}
        }
    }

    fn apply_sgr_code(&mut self, code: u32) {
        if code == 0 {
            self.reset();
            return;
        }
        if !self.apply_sgr_enable(code) && !self.apply_sgr_disable(code) {
            self.apply_sgr_color(code);
        }
    }

    fn set_extended_color(&mut self, code: u32, color: SgrColor) {
        if code == 38 {
            self.fg = Some(color);
        } else {
            self.bg = Some(color);
        }
    }

    fn process_sgr_parts(&mut self, params: &str) {
        let mut iter = params.split(';');
        while let Some(part) = iter.next() {
            let Some(code) = parse_int(part) else {
                continue;
            };
            if (code == 38 || code == 48)
                && let Some(color) = parse_extended_sgr(part, code as u8, &mut iter)
            {
                self.set_extended_color(code, color);
                continue;
            }
            self.apply_sgr_code(code);
        }
    }

    pub fn process(&mut self, code: &str) {
        match parse_osc8(code) {
            Osc8::Open(link) => {
                self.link = Some(link);
                return;
            }
            Osc8::Close => {
                self.link = None;
                return;
            }
            Osc8::Other => {}
        }
        if !code.ends_with('m') {
            return;
        }
        let Some(params) = first_sgr_params(code) else {
            return;
        };
        if params.is_empty() || params == "0" {
            self.reset();
            return;
        }
        self.process_sgr_parts(params);
    }

    fn reset(&mut self) {
        let link = self.link.take();
        *self = Self {
            link,
            ..Self::default()
        };
    }

    fn write_active_sgr(&self, out: &mut String) {
        out.push_str("\x1b[");
        let mut sep = false;
        let flags = [
            (self.bold, "1"),
            (self.dim, "2"),
            (self.italic, "3"),
            (self.underline, "4"),
            (self.blink, "5"),
            (self.inverse, "7"),
            (self.hidden, "8"),
            (self.strikethrough, "9"),
        ];
        for (enabled, code) in flags {
            if !enabled {
                continue;
            }
            if sep {
                out.push(';');
            }
            out.push_str(code);
            sep = true;
        }
        if let Some(fg) = &self.fg {
            if sep {
                out.push(';');
            }
            fg.write_to(out);
            sep = true;
        }
        if let Some(bg) = &self.bg {
            if sep {
                out.push(';');
            }
            bg.write_to(out);
        }
        out.push('m');
    }

    pub fn active_codes(&self) -> String {
        let has_sgr = self.bold
            || self.dim
            || self.italic
            || self.underline
            || self.blink
            || self.inverse
            || self.hidden
            || self.strikethrough
            || self.fg.is_some()
            || self.bg.is_some();
        if !has_sgr && self.link.is_none() {
            return String::new();
        }
        let mut out = String::with_capacity(24);
        if has_sgr {
            self.write_active_sgr(&mut out);
        }
        if let Some(link) = &self.link {
            out.push_str("\x1b]8;");
            out.push_str(&link.params);
            out.push(';');
            out.push_str(&link.url);
            out.push_str(if link.bel { "\x07" } else { "\x1b\\" });
        }
        out
    }

    pub fn line_end_reset(&self) -> String {
        if !self.underline && self.link.is_none() {
            return String::new();
        }
        let mut out = String::new();
        if self.underline {
            out.push_str("\x1b[24m");
        }
        if let Some(link) = &self.link {
            out.push_str(osc8_close(link));
        }
        out
    }

    pub fn update_from_text(&mut self, text: &str) {
        let mut pos = 0;
        while let Some(offset) = text[pos..].find('\x1b') {
            pos += offset;
            if let Some(len) = ansi_len(text, pos) {
                self.process(&text[pos..pos + len]);
                pos += len;
            } else {
                pos += 1;
            }
        }
    }
}

/// Parameters of the first SGR sequence `\x1b\[([\d;]*)m` in `code`.
fn first_sgr_params(code: &str) -> Option<&str> {
    let mut from = 0;
    while let Some(offset) = code[from..].find("\x1b[") {
        let start = from + offset + 2;
        let rest = &code[start..];
        let count = rest
            .bytes()
            .take_while(|byte| byte.is_ascii_digit() || *byte == b';')
            .count();
        if rest.as_bytes().get(count) == Some(&b'm') {
            return Some(&rest[..count]);
        }
        from = start;
    }
    None
}

/// JavaScript `Number.parseInt(text, 10)` for SGR parameter strings.
fn parse_int(text: &str) -> Option<u32> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    text[..digits].parse().ok()
}

/// Background color active at the end of an ANSI-styled string.
pub fn get_active_background_ansi(text: &str) -> String {
    let mut tracker = AnsiCodeTracker::default();
    tracker.update_from_text(text);
    match tracker.bg {
        Some(bg) => {
            let mut out = String::with_capacity(16);
            out.push_str("\x1b[");
            bg.write_to(&mut out);
            out.push('m');
            out
        }
        None => String::new(),
    }
}
