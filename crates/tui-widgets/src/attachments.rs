//! Bracketed paste assembly, pasted path detection, OSC 5522 enhanced paste,
//! attachment registry, chip cards, and cleared-draft recall.

use std::path::Path;
use std::sync::OnceLock;

use tui_ansi::utils::{truncate_to_width, visible_width};
use ultron_encoding::base64;
use ultron_regex::Regex;

pub const PASTE_START: &str = "\x1b[200~";
pub const PASTE_END: &str = "\x1b[201~";
/// Paste the clipboard verbatim without collapsing large pastes or attaching paths.
pub const RAW_PASTE_KEY: &str = "ctrl+shift+v";
const DEFAULT_BYTE_LIMIT: usize = 64 * 1024 * 1024;

fn compiled_regex(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("static regex pattern must be valid"))
}

/// Byte spans of `[Image #N]`, `[Image #N, WxH]`, `[Video #N]`, and `[File #N]` placeholders.
pub fn placeholder_spans(text: &str) -> Vec<(usize, usize)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    compiled_regex(&RE, r"\[(?:Image|Video|File) #[1-9]\d*(?:,[^\]\n]*)?\]")
        .find_iter(text)
        .map(|matched| (matched.start(), matched.end()))
        .collect()
}

fn decode_control_matches(text: &str, regex: &Regex) -> String {
    let mut out = String::new();
    let mut last = 0;

    for caps in regex.captures_iter(text) {
        let (Some(full), Some(code)) = (caps.get(0), caps.get(1)) else {
            continue;
        };
        out.push_str(&text[last..full.start()]);
        let codepoint: u32 = code.as_str().parse().unwrap_or(0);
        match codepoint {
            97..=122 => out.push(char::from_u32(codepoint - 96).unwrap_or('?')),
            65..=90 => out.push(char::from_u32(codepoint - 64).unwrap_or('?')),
            _ => out.push_str(full.as_str()),
        }
        last = full.end();
    }

    out.push_str(&text[last..]);
    out
}

/// Decodes tmux's re-encoded Ctrl+letter bytes inside a paste (`ESC[106;5u`, `ESC[27;5;106~`).
pub fn decode_reencoded_paste_controls(text: &str) -> String {
    static CSI_U: OnceLock<Regex> = OnceLock::new();
    static XTERM: OnceLock<Regex> = OnceLock::new();
    let once = decode_control_matches(text, compiled_regex(&CSI_U, r"\x1b\[(\d+);5u"));
    decode_control_matches(&once, compiled_regex(&XTERM, r"\x1b\[27;5;(\d+)~"))
}

pub(crate) enum BracketedChunk {
    NotInPaste,
    Buffering,
    Complete { content: String, remaining: String },
}

pub(crate) fn buffer_bracketed_paste(
    in_paste: &mut bool,
    paste_buffer: &mut String,
    data: &str,
) -> BracketedChunk {
    let chunk = if data.contains(PASTE_START) {
        *in_paste = true;
        paste_buffer.clear();
        data.replacen(PASTE_START, "", 1)
    } else {
        data.to_string()
    };

    if !*in_paste {
        return BracketedChunk::NotInPaste;
    }

    paste_buffer.push_str(&chunk);
    let Some(end) = paste_buffer.find(PASTE_END) else {
        return BracketedChunk::Buffering;
    };

    let content = paste_buffer[..end].to_string();
    let remaining = paste_buffer[end + PASTE_END.len()..].to_string();
    *in_paste = false;
    paste_buffer.clear();
    BracketedChunk::Complete { content, remaining }
}

/// Result of feeding one chunk to [`BracketedPaste`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PasteResult {
    /// No paste involved: process the chunk normally.
    NotHandled,
    /// Consumed by paste buffering; `content` is set once complete or aborted at the byte cap.
    Handled {
        content: Option<String>,
        remaining: String,
    },
}

/// Assembles bracketed pastes that arrive split across chunks.
pub struct BracketedPaste {
    buffer: String,
    active: bool,
    byte_limit: usize,
}

impl Default for BracketedPaste {
    fn default() -> Self {
        Self::with_byte_limit(DEFAULT_BYTE_LIMIT)
    }
}

impl BracketedPaste {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_byte_limit(byte_limit: usize) -> Self {
        Self {
            buffer: String::new(),
            active: false,
            byte_limit,
        }
    }

    pub fn process(&mut self, data: &str) -> PasteResult {
        let mut data = data.to_string();
        let start = data.find(PASTE_START);
        let end = data.find(PASTE_END);
        if let Some(start_idx) = start
            && end.is_none_or(|end_idx| start_idx < end_idx)
        {
            if !self.active {
                self.buffer.clear();
            }
            self.active = true;
            data = match end {
                None => data.replace(PASTE_START, ""),
                Some(end_idx) => format!(
                    "{}{}",
                    data[..end_idx].replace(PASTE_START, ""),
                    &data[end_idx..]
                ),
            };
        }

        if !self.active {
            return PasteResult::NotHandled;
        }

        self.buffer.push_str(&data);
        if let Some(end_idx) = self.buffer.find(PASTE_END) {
            let content = self.buffer[..end_idx].to_string();
            let remaining = self.buffer[end_idx + PASTE_END.len()..].to_string();
            self.buffer.clear();
            self.active = false;
            return PasteResult::Handled {
                content: Some(content),
                remaining,
            };
        }

        if self.buffer.encode_utf16().count() > self.byte_limit {
            self.active = false;
            return PasteResult::Handled {
                content: Some(std::mem::take(&mut self.buffer)),
                remaining: String::new(),
            };
        }

        PasteResult::Handled {
            content: None,
            remaining: String::new(),
        }
    }
}

fn is_absolute_prefix(path: &str) -> bool {
    let bytes = path.as_bytes();
    let is_windows_drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    path.starts_with('/')
        || path.starts_with("~/")
        || path.to_ascii_lowercase().starts_with("file://")
        || path.starts_with("\\\\")
        || is_windows_drive
}

fn is_dot_relative(path: &str) -> bool {
    path.starts_with("./")
        || path.starts_with(".\\")
        || path.starts_with("../")
        || path.starts_with("..\\")
}

fn has_uri_scheme(path: &str) -> bool {
    let mut chars = path.char_indices();
    if !chars.next().is_some_and(|(_, ch)| ch.is_ascii_alphabetic()) {
        return false;
    }
    for (_, ch) in chars {
        if ch == ':' {
            return true;
        }
        if !(ch.is_ascii_alphanumeric() || matches!(ch, '+' | '.' | '-')) {
            return false;
        }
    }
    false
}

fn strip_outer_quotes(text: &str) -> &str {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return text;
    };
    if chars.next().is_some() && matches!(first, '"' | '\'') && text.ends_with(first) {
        &text[1..text.len() - 1]
    } else {
        text
    }
}

fn decode_file_url(text: &str) -> Option<String> {
    if !text.to_ascii_lowercase().starts_with("file://") {
        return None;
    }
    let rest = &text[7..];
    let host_end = rest.find('/').unwrap_or(rest.len());
    let host = &rest[..host_end];
    if !host.is_empty() && host != "localhost" {
        return None;
    }
    jsrt::uri::decode_component(&rest[host_end..])
}

fn is_shell_escapable(ch: char) -> bool {
    ch.is_whitespace() || "\\'\"()[]{}&;<>|?*!$`".contains(ch)
}

fn unescape_shell_path(text: &str) -> String {
    let normalized = text
        .strip_prefix("\\~/")
        .map_or_else(|| text.to_string(), |rest| format!("~/{rest}"));
    let mut out = String::new();
    let mut chars = normalized.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.peek().is_some_and(|&next| is_shell_escapable(next)) {
            if let Some(next) = chars.next() {
                out.push(next);
            }
            continue;
        }
        out.push(ch);
    }
    out
}

/// Unquotes, decodes `file://` URLs, and shell-unescapes a pasted path.
pub fn normalize_pasted_path(path: &str) -> String {
    let unquoted = strip_outer_quotes(path.trim());
    if let Some(decoded) = decode_file_url(unquoted) {
        return decoded;
    }
    unescape_shell_path(unquoted)
}

fn is_explicit_pasted_path(path: &str) -> bool {
    if is_absolute_prefix(path) || is_dot_relative(path) {
        return true;
    }
    if has_uri_scheme(path) {
        return false;
    }
    path.contains('\\')
}

fn extension(path: &str) -> String {
    Path::new(path)
        .extension()
        .map_or_else(String::new, |ext| ext.to_string_lossy().to_ascii_lowercase())
}

pub fn is_image_path(path: &str) -> bool {
    matches!(extension(path).as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp")
}

pub fn is_video_path(path: &str) -> bool {
    matches!(
        extension(path).as_str(),
        "mp4" | "mov" | "mkv" | "webm" | "m4v" | "avi" | "wmv"
    )
}

/// Returns true if `path` is an image or video that can become a vision attachment.
pub fn is_previewable_path(path: &str) -> bool {
    is_image_path(path) || is_video_path(path)
}

/// Returns the MIME type for a supported image path extension.
pub fn image_mime_for_path(path: &str) -> Option<&'static str> {
    Some(match extension(path).as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    })
}

#[derive(Default)]
struct SegmentSplitter {
    segments: Vec<String>,
    current: String,
    quote: Option<char>,
    escaped: bool,
}

impl SegmentSplitter {
    fn step_unquoted(&mut self, ch: char) {
        if ch == '"' || ch == '\'' {
            self.current.push(ch);
            self.quote = Some(ch);
        } else if matches!(ch, ' ' | '\t' | '\r' | '\n') {
            if !self.current.is_empty() {
                self.segments.push(std::mem::take(&mut self.current));
            }
        } else {
            self.current.push(ch);
        }
    }

    fn push_char(&mut self, ch: char) {
        if self.escaped {
            self.current.push(ch);
            self.escaped = false;
            return;
        }
        if ch == '\\' {
            self.current.push(ch);
            self.escaped = true;
            return;
        }
        if let Some(quote) = self.quote {
            self.current.push(ch);
            if ch == quote {
                self.quote = None;
            }
            return;
        }
        self.step_unquoted(ch);
    }

    fn finish(mut self) -> Option<Vec<String>> {
        if self.escaped || self.quote.is_some() {
            return None;
        }
        if !self.current.is_empty() {
            self.segments.push(self.current);
        }
        (!self.segments.is_empty()).then_some(self.segments)
    }
}

fn split_path_segments(payload: &str) -> Option<Vec<String>> {
    let mut splitter = SegmentSplitter::default();
    for ch in payload.chars() {
        splitter.push_char(ch);
    }
    splitter.finish()
}

/// Splits whitespace/quote-separated paths when every segment is an explicit local path.
pub fn extract_paste_paths_from_text(text: &str) -> Option<Vec<String>> {
    let pasted = text.trim();
    if pasted.is_empty() {
        return None;
    }
    split_path_segments(pasted)?
        .iter()
        .map(|segment| {
            let normalized = normalize_pasted_path(segment);
            (!normalized.is_empty() && is_explicit_pasted_path(&normalized)).then_some(normalized)
        })
        .collect()
}

fn has_interior_anchor(text: &str) -> bool {
    let bytes = text.as_bytes();
    for (idx, ch) in text.char_indices() {
        if !ch.is_whitespace() || (idx > 0 && bytes[idx - 1] == b'\\') {
            continue;
        }
        let rest = &text[idx + ch.len_utf8()..];
        if is_absolute_prefix(rest) || is_dot_relative(rest) {
            return true;
        }
    }
    false
}

fn whole_text_attachment_path(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed.contains(['\r', '\n'])
        || !is_absolute_prefix(trimmed)
        || has_interior_anchor(trimmed)
    {
        return None;
    }
    let normalized = normalize_pasted_path(trimmed);
    let valid = !normalized.is_empty()
        && is_explicit_pasted_path(&normalized)
        && is_previewable_path(&normalized);
    valid.then_some(normalized)
}

/// Extracts previewable attachment paths from pasted text (multiple files or one spaced path).
pub fn extract_image_paste_paths_from_text(text: &str) -> Option<Vec<String>> {
    if let Some(paths) = extract_paste_paths_from_text(text) {
        return paths.iter().all(|path| is_previewable_path(path)).then_some(paths);
    }
    whole_text_attachment_path(text).map(|path| vec![path])
}

const OSC5522: &str = "\x1b]5522;";

/// One parsed OSC 5522 packet with ordered metadata pairs and payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Osc5522Packet {
    pub metadata: Vec<(String, String)>,
    pub payload: String,
}

impl Osc5522Packet {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.metadata
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, val)| val.as_str())
    }
}

pub fn is_osc5522_packet(data: &str) -> bool {
    data.starts_with(OSC5522) && (data.ends_with("\x1b\\") || data.ends_with('\x07'))
}

pub fn parse_osc5522_packet(data: &str) -> Option<Osc5522Packet> {
    if !is_osc5522_packet(data) {
        return None;
    }
    let body_end = if data.ends_with('\x07') {
        data.len() - 1
    } else {
        data.len() - 2
    };
    let body = &data[OSC5522.len()..body_end.max(OSC5522.len())];
    let (meta, payload) = body.split_once(';').unwrap_or((body, ""));
    let metadata = meta
        .split(':')
        .filter_map(|part| {
            let eq_idx = part.find('=').filter(|idx| *idx > 0)?;
            Some((part[..eq_idx].to_string(), part[eq_idx + 1..].to_string()))
        })
        .collect();

    Some(Osc5522Packet {
        metadata,
        payload: payload.to_string(),
    })
}

/// Action requested by an OSC 5522 paste packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PasteEvent {
    Write(String),
    Text(String),
    Image { data_b64: String, mime: String },
    Status(String),
}

enum PasteState {
    Listing {
        mimes: Vec<String>,
        kitty_dot: bool,
        password: Option<String>,
        location: Option<String>,
    },
    Reading {
        text: bool,
        mime: String,
        chunks: Vec<String>,
    },
}

fn b64_utf8(encoded: &str) -> Option<String> {
    base64::decode_standard(encoded)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
}

/// OSC 5522 paste controller: negotiates offered MIME types and assembles image or text data.
#[derive(Default)]
pub struct EnhancedPaste {
    state: Option<PasteState>,
}

impl EnhancedPaste {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn enable() -> &'static str {
        "\x1b[?5522h"
    }

    pub fn disable(&mut self) -> &'static str {
        self.state = None;
        "\x1b[?5522l"
    }

    fn start_listing(&mut self, packet: &Osc5522Packet) {
        if matches!(self.state, Some(PasteState::Reading { .. })) {
            return;
        }
        let location = packet
            .get("loc")
            .filter(|loc| *loc == "primary")
            .map(str::to_string);
        self.state = Some(PasteState::Listing {
            mimes: Vec::new(),
            kitty_dot: false,
            password: packet.get("pw").map(str::to_string),
            location,
        });
    }

    /// Returns `None` when `data` is not an OSC 5522 packet.
    pub fn handle_input(&mut self, data: &str) -> Option<Vec<PasteEvent>> {
        let packet = parse_osc5522_packet(data)?;
        let mut events = Vec::new();
        if packet.get("type") != Some("read") {
            return Some(events);
        }

        match packet.get("status") {
            Some("OK") => self.start_listing(&packet),
            Some("DATA") => self.handle_data(&packet),
            Some("DONE") => self.handle_done(&mut events),
            Some(status) if !status.is_empty() => {
                self.state = None;
                events.push(PasteEvent::Status(format!(
                    "Enhanced paste failed: {status}"
                )));
            }
            _ => {}
        }

        Some(events)
    }

    fn append_listed_mime(
        mimes: &mut Vec<String>,
        kitty_dot: &mut bool,
        mime: String,
        payload: &str,
    ) {
        if mime != "." {
            mimes.push(mime);
            return;
        }
        if payload.is_empty() {
            return;
        }
        let Some(listing) = b64_utf8(payload) else {
            return;
        };
        *kitty_dot = true;
        let filtered = listing
            .split_whitespace()
            .filter(|entry| *entry != ".")
            .map(str::to_string);
        mimes.extend(filtered);
    }

    fn handle_data(&mut self, packet: &Osc5522Packet) {
        let Some(mime) = packet.get("mime").and_then(b64_utf8) else {
            return;
        };
        match &mut self.state {
            Some(PasteState::Listing {
                mimes, kitty_dot, ..
            }) => Self::append_listed_mime(mimes, kitty_dot, mime, &packet.payload),
            Some(PasteState::Reading {
                mime: want, chunks, ..
            }) if *want == mime && !packet.payload.is_empty() => {
                chunks.push(packet.payload.clone());
            }
            Some(PasteState::Reading { .. }) | None => {}
        }
    }

    fn finish_listing(
        &mut self,
        mimes: &[String],
        kitty_dot: bool,
        password: Option<String>,
        location: Option<String>,
        events: &mut Vec<PasteEvent>,
    ) {
        let image_mimes = ["image/png", "image/jpeg", "image/webp", "image/gif"];
        let chosen_image = image_mimes
            .into_iter()
            .find(|candidate| mimes.iter().any(|mime| mime == candidate))
            .map(|mime| (false, mime));
        let chosen_text = mimes
            .iter()
            .any(|mime| mime == "text/plain")
            .then_some((true, "text/plain"));

        let Some((text, mime)) = chosen_image.or(chosen_text) else {
            let msg = "Clipboard paste has no supported text or image data".into();
            events.push(PasteEvent::Status(msg));
            return;
        };

        self.state = Some(PasteState::Reading {
            text,
            mime: mime.to_string(),
            chunks: Vec::new(),
        });

        let encoded = base64::encode(mime.as_bytes());
        let mut meta = vec!["type=read".to_string()];
        if let Some(loc) = location {
            meta.push(format!("loc={loc}"));
        }
        if let Some(pw) = password {
            meta.push(format!("pw={pw}"));
            meta.push(format!("name={}", base64::encode(b"Paste event")));
        }

        let seq = if kitty_dot {
            format!("{OSC5522}{};{encoded}\x07", meta.join(":"))
        } else {
            meta.push(format!("mime={encoded}"));
            format!("{OSC5522}{}\x07", meta.join(":"))
        };
        events.push(PasteEvent::Write(seq));
    }

    fn finish_reading(text: bool, mime: String, chunks: &[String], events: &mut Vec<PasteEvent>) {
        let bytes: Vec<u8> = chunks
            .iter()
            .flat_map(|chunk| base64::decode_standard(chunk).unwrap_or_default())
            .collect();
        if bytes.is_empty() {
            events.push(PasteEvent::Status("Clipboard paste was empty".into()));
            return;
        }
        if text {
            events.push(PasteEvent::Text(
                String::from_utf8_lossy(&bytes).into_owned(),
            ));
            return;
        }
        events.push(PasteEvent::Image {
            data_b64: base64::encode(&bytes),
            mime,
        });
    }

    fn handle_done(&mut self, events: &mut Vec<PasteEvent>) {
        match self.state.take() {
            None => {}
            Some(PasteState::Listing {
                mimes,
                kitty_dot,
                password,
                location,
            }) => self.finish_listing(&mimes, kitty_dot, password, location, events),
            Some(PasteState::Reading { text, mime, chunks }) => {
                Self::finish_reading(text, mime, &chunks, events);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachmentKind {
    Image,
    Video,
}

/// An image or video staged for the next prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageAttachment {
    pub kind: AttachmentKind,
    pub data_b64: String,
    pub mime: String,
    pub path: Option<String>,
    pub dims: Option<(u32, u32)>,
}

/// Images staged for the draft, numbered from 1 in insertion order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attachments {
    pub images: Vec<ImageAttachment>,
}

impl Attachments {
    /// Stages an image and returns its placeholder (`[Image #N, WxH]`).
    pub fn add_image(&mut self, data_b64: String, mime: &str, path: Option<String>) -> String {
        let dims = crate::image::image_dimensions(&data_b64, mime)
            .map(|size| (size.width_px, size.height_px));
        let kind = if path.as_deref().is_some_and(is_video_path) {
            AttachmentKind::Video
        } else {
            AttachmentKind::Image
        };
        self.images.push(ImageAttachment {
            kind,
            data_b64,
            mime: mime.to_string(),
            path,
            dims,
        });
        self.placeholder(self.images.len())
    }

    /// Reads an image file from disk and stages it.
    pub fn add_image_file(&mut self, path: &str) -> std::io::Result<String> {
        let mime = image_mime_for_path(path).ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "not an image path")
        })?;
        let expanded = match path.strip_prefix("~/") {
            Some(rest) => format!("{}/{rest}", std::env::var("HOME").unwrap_or_default()),
            None => path.to_string(),
        };
        let bytes = std::fs::read(expanded)?;
        Ok(self.add_image(base64::encode(&bytes), mime, Some(path.to_string())))
    }

    pub fn placeholder(&self, number: usize) -> String {
        let label = match self.images.get(number - 1).map(|img| img.kind) {
            Some(AttachmentKind::Video) => "Video",
            _ => "Image",
        };
        match self.images.get(number - 1).and_then(|img| img.dims) {
            Some((width, height)) => format!("[{label} #{number}, {width}x{height}]"),
            None => format!("[{label} #{number}]"),
        }
    }

    /// Returns staged images whose placeholder still appears in `text`, with 1-based numbers.
    pub fn referenced<'a>(&'a self, text: &str) -> Vec<(usize, &'a ImageAttachment)> {
        self.images
            .iter()
            .enumerate()
            .map(|(idx, img)| (idx + 1, img))
            .filter(|(num, _)| text.contains(&self.placeholder(*num)))
            .collect()
    }

    pub fn clear(&mut self) {
        self.images.clear();
    }
}

/// One card in the attachment chips band.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Chip<'a> {
    Image { n: usize, image: &'a ImageAttachment },
    Paste { n: u64, content: &'a str },
}

const INNER_COLS: usize = 12;
const INNER_ROWS: usize = 4;
const CARD_COLS: usize = INNER_COLS + 2;
const CARD_GAP: usize = 2;
const PALETTE: [(u8, u8, u8); 6] = [
    (255, 179, 102),
    (125, 207, 255),
    (189, 147, 249),
    (105, 220, 158),
    (255, 141, 188),
    (240, 223, 120),
];

/// Stable RGB foreground SGR escape for attachment `number`.
pub fn attachment_sgr(kind: &str, number: usize) -> String {
    let idx = match kind {
        "image" => (number + PALETTE.len() - 1) % PALETTE.len(),
        "video" => (number + 1) % PALETTE.len(),
        _ => (number + 2) % PALETTE.len(),
    };
    let (red, green, blue) = PALETTE[idx];
    format!("\x1b[38;2;{red};{green};{blue}m")
}

fn border_row(sgr: &str, caption: &str, top: bool) -> String {
    let (left, right) = if top { ("╭", "╮") } else { ("╰", "╯") };
    if caption.is_empty() {
        return format!("{sgr}{left}{}{right}\x1b[39m", "─".repeat(INNER_COLS));
    }
    let cut = truncate_to_width(caption, INNER_COLS - 2, "…", false);
    let fill = INNER_COLS - visible_width(&cut) - 2;
    let left_fill = fill / 2;
    format!(
        "{sgr}{left}{} \x1b[1m{cut}\x1b[22m {}{right}\x1b[39m",
        "─".repeat(left_fill),
        "─".repeat(fill - left_fill)
    )
}

fn paste_card_rows(content: &str) -> Vec<String> {
    (0..INNER_ROWS)
        .map(|row_idx| {
            let line = content
                .split('\n')
                .nth(row_idx)
                .unwrap_or("")
                .replace('\t', "   ");
            let cut = truncate_to_width(&line, INNER_COLS, "…", false);
            let pad = INNER_COLS.saturating_sub(visible_width(&cut));
            format!("{cut}{}", " ".repeat(pad))
        })
        .collect()
}

fn card(chip: &Chip<'_>) -> Vec<String> {
    let (kind, number, icon) = match chip {
        Chip::Image { n, image } if image.kind == AttachmentKind::Video => ("video", *n, "🎞"),
        Chip::Image { n, .. } => ("image", *n, "🖼"),
        Chip::Paste { n, .. } => ("paste", *n as usize, "📄"),
    };
    let sgr = attachment_sgr(kind, number);

    let (caption, interior): (String, Vec<String>) = match chip {
        Chip::Image { image, .. } => {
            let caption = image
                .dims
                .map_or_else(String::new, |(width, height)| format!("{width}x{height}"));
            let pad = INNER_COLS - visible_width(icon);
            let icon_row = format!(
                "{}{icon}{}",
                " ".repeat(pad / 2),
                " ".repeat(pad - pad / 2)
            );
            let blank = " ".repeat(INNER_COLS);
            (caption, vec![blank.clone(), icon_row, blank.clone(), blank])
        }
        Chip::Paste { content, .. } => {
            let lines = content.split('\n').count();
            let caption = if lines > 1 {
                format!("+{lines} lines")
            } else {
                format!("{} chars", content.chars().count())
            };
            (caption, paste_card_rows(content))
        }
    };

    let vertical = format!("{sgr}│\x1b[39m");
    let mut out = vec![border_row(&sgr, &format!("{icon} #{number}"), true)];
    out.extend(interior.iter().map(|row| format!("{vertical}{row}{vertical}")));
    out.push(border_row(&sgr, &caption, false));
    out
}

/// Builds chips for all large pastes and staged images still referenced in `text`.
pub fn draft_chips<'a>(
    text: &str,
    pastes: &'a [(u64, String)],
    attachments: &'a Attachments,
) -> Vec<Chip<'a>> {
    let mut chips: Vec<Chip<'a>> = attachments
        .referenced(text)
        .into_iter()
        .map(|(n, image)| Chip::Image { n, image })
        .collect();

    chips.extend(
        pastes
            .iter()
            .filter(|(id, _)| {
                text.contains(&format!("[paste #{id} ")) || text.contains(&format!("[paste #{id}]"))
            })
            .map(|(id, content)| Chip::Paste { n: *id, content }),
    );
    chips
}

/// Renders up to six rows of side-by-side cards fitting within `width`.
pub fn chip_band(chips: &[Chip<'_>], width: usize) -> Vec<String> {
    if chips.is_empty() {
        return Vec::new();
    }
    let mut rows = vec![String::new(); INNER_ROWS + 2];
    let mut col = 0;

    for chip in chips {
        let gap = if col > 0 { CARD_GAP } else { 0 };
        if col + gap + CARD_COLS > width {
            break;
        }
        for (row, part) in rows.iter_mut().zip(card(chip)) {
            row.push_str(&" ".repeat(gap));
            row.push_str(&part);
        }
        col += gap + CARD_COLS;
    }

    rows
}

/// Keeps a cleared draft for one-shot recall via `Up` on an empty editor.
#[derive(Clone, Debug, Default)]
pub struct DraftRecall {
    saved: Option<(String, Attachments)>,
}

impl DraftRecall {
    /// Saves `text` and its attachments when non-blank.
    pub fn remember(&mut self, text: &str, attachments: &Attachments) {
        if !text.trim().is_empty() {
            self.saved = Some((text.to_string(), attachments.clone()));
        }
    }

    pub fn has_draft(&self) -> bool {
        self.saved.is_some()
    }

    /// Recalls the saved draft once when the editor is empty.
    pub fn recall(&mut self, editor_text: &str) -> Option<(String, Attachments)> {
        if !editor_text.is_empty() {
            return None;
        }
        self.saved.take()
    }
}

/// Classification of a completed bracketed paste.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PasteAction {
    Attach(Vec<String>),
    Text(String),
}

/// Classifies a completed bracketed paste into either file attachments or plain text.
pub fn classify_paste(content: &str) -> PasteAction {
    let decoded = decode_reencoded_paste_controls(content);
    match extract_image_paste_paths_from_text(&decoded) {
        Some(paths) => PasteAction::Attach(paths),
        None => PasteAction::Text(decoded),
    }
}
