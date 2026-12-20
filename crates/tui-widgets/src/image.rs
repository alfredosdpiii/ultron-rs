//! Inline terminal images: Kitty and iTerm2 encoding, pure-Rust PNG/JPEG/GIF/WebP header sizing,
//! cell geometry, capability detection, and the [`Image`] component.

use std::io::Read;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use proc_shim::command::{Child, Command, Stdio};

use tui_ansi::utils::{clean_link_url, truncate_to_width};

pub use tui_ansi::kitty_image::*;

use crate::components::Component;
use crate::select::StyleFn;

pub const HYPERLINKS_ENV: &str = "PI_HYPERLINKS";
pub const IMAGE_PROTOCOL_ENV: &str = "PI_IMAGE_PROTOCOL";
pub const TRUE_COLOR_ENV: &str = "PI_TRUE_COLOR";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capabilities {
    pub images: Option<ImageProtocol>,
    pub true_color: bool,
    pub hyperlinks: bool,
}

/// Default color mode: truecolor when supported, otherwise 256-color ANSI.
pub fn color_mode(caps: &Capabilities) -> theme::ColorMode {
    if caps.true_color {
        theme::ColorMode::Truecolor
    } else {
        theme::ColorMode::Ansi256
    }
}

/// Detects terminal capabilities from `env` plus `PI_HYPERLINKS`, `PI_IMAGE_PROTOCOL`, and `PI_TRUE_COLOR`.
pub fn detect_capabilities(
    env: &dyn Fn(&str) -> Option<String>,
    windows: bool,
    tmux_forwards_hyperlinks: bool,
) -> Capabilities {
    let flag = |key: &str| match env(key).as_deref() {
        Some("1") => Some(true),
        Some("0") => Some(false),
        _ => None,
    };

    let hyperlinks = flag(HYPERLINKS_ENV);
    let mut caps =
        detect_from_environment(env, windows, hyperlinks.unwrap_or(tmux_forwards_hyperlinks));

    match env(IMAGE_PROTOCOL_ENV).map(|val| val.to_lowercase()).as_deref() {
        Some("kitty") => caps.images = Some(ImageProtocol::Kitty),
        Some("iterm2") => caps.images = Some(ImageProtocol::Iterm2),
        Some("none" | "0") => caps.images = None,
        _ => {}
    }

    if let Some(true_color) = flag(TRUE_COLOR_ENV) {
        caps.true_color = true_color;
    }
    if let Some(enabled) = hyperlinks {
        caps.hyperlinks = enabled;
    }
    caps
}

const KITTY_ENV_VARS: [&str; 5] = [
    "KITTY_WINDOW_ID",
    "GHOSTTY_RESOURCES_DIR",
    "WEZTERM_PANE",
    "WARP_SESSION_ID",
    "WARP_TERMINAL_SESSION_UUID",
];

const KITTY_PROGRAMS: [&str; 4] = ["kitty", "ghostty", "wezterm", "warpterminal"];

fn env_lower(env: &dyn Fn(&str) -> Option<String>, key: &str) -> String {
    env(key).unwrap_or_default().to_lowercase()
}

fn has_env(env: &dyn Fn(&str) -> Option<String>, key: &str) -> bool {
    env(key).is_some_and(|val| !val.is_empty())
}

fn make_caps(images: Option<ImageProtocol>, true_color: bool, hyperlinks: bool) -> Capabilities {
    Capabilities {
        images,
        true_color,
        hyperlinks,
    }
}

fn is_kitty_terminal(env: &dyn Fn(&str) -> Option<String>, program: &str, term: &str) -> bool {
    KITTY_PROGRAMS.contains(&program)
        || term.contains("ghostty")
        || KITTY_ENV_VARS.iter().any(|key| has_env(env, key))
}

fn detect_non_kitty(
    env: &dyn Fn(&str) -> Option<String>,
    program: &str,
    emulator: &str,
    windows: bool,
    tc_hint: bool,
) -> Capabilities {
    if has_env(env, "ITERM_SESSION_ID") || program == "iterm.app" {
        return make_caps(Some(ImageProtocol::Iterm2), true, true);
    }
    if has_env(env, "WT_SESSION") || ["alacritty", "vscode", "zed"].contains(&program) {
        return make_caps(None, true, true);
    }
    if emulator == "jetbrains-jediterm" || windows {
        return make_caps(None, true, false);
    }
    make_caps(None, tc_hint, false)
}

fn detect_from_environment(
    env: &dyn Fn(&str) -> Option<String>,
    windows: bool,
    tmux_forwards_hyperlinks: bool,
) -> Capabilities {
    let program = env_lower(env, "TERM_PROGRAM");
    let emulator = env_lower(env, "TERMINAL_EMULATOR");
    let term = env_lower(env, "TERM");
    let color = env_lower(env, "COLORTERM");
    let tc_hint = color == "truecolor" || color == "24bit";

    if has_env(env, "TMUX") || term.starts_with("tmux") {
        return make_caps(None, tc_hint, tmux_forwards_hyperlinks);
    }
    if term.starts_with("screen") {
        return make_caps(None, tc_hint, false);
    }
    if is_kitty_terminal(env, &program, &term) {
        return make_caps(Some(ImageProtocol::Kitty), true, true);
    }
    detect_non_kitty(env, &program, &emulator, windows, tc_hint)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dimensions {
    pub width_px: u32,
    pub height_px: u32,
}

pub const DEFAULT_CELL: Dimensions = Dimensions {
    width_px: 9,
    height_px: 18,
};

const CHUNK_SIZE: usize = 4096;
const DEFAULT_FALLBACK_WIDTH_PX: u32 = 800;
const DEFAULT_FALLBACK_HEIGHT_PX: u32 = 600;
const DEFAULT_MAX_WIDTH_CELLS: u32 = 60;
const DEFAULT_RENDER_MAX_WIDTH: u32 = 80;

/// Encodes a Kitty graphics transmit+display command, chunked at 4096 base64 characters.
pub fn encode_kitty(
    b64: &str,
    columns: Option<u32>,
    rows: Option<u32>,
    image_id: Option<u32>,
    move_cursor: bool,
) -> String {
    let mut params = vec!["a=T".to_string(), "f=100".into(), "q=2".into()];
    if !move_cursor {
        params.push("C=1".into());
    }
    for (key, value) in [("c", columns), ("r", rows), ("i", image_id)] {
        if let Some(num) = value.filter(|num| *num != 0) {
            params.push(format!("{key}={num}"));
        }
    }

    let params = params.join(",");
    if b64.len() <= CHUNK_SIZE {
        return format!("\x1b_G{params};{b64}\x1b\\");
    }

    let chunks: Vec<&str> = b64
        .as_bytes()
        .chunks(CHUNK_SIZE)
        .map(|chunk| std::str::from_utf8(chunk).unwrap_or(""))
        .collect();
    let last = chunks.len() - 1;
    chunks
        .iter()
        .enumerate()
        .map(|(idx, chunk)| match idx {
            0 => format!("\x1b_G{params},m=1;{chunk}\x1b\\"),
            pos if pos == last => format!("\x1b_Gm=0;{chunk}\x1b\\"),
            _ => format!("\x1b_Gm=1;{chunk}\x1b\\"),
        })
        .collect()
}

fn base64_byte_len(encoded: &str) -> usize {
    let bytes = encoded.as_bytes();
    let mut len = bytes.len();
    for _ in 0..2 {
        if len > 0 && bytes[len - 1] == b'=' {
            len -= 1;
        }
    }
    (len * 3) >> 2
}

/// Encodes an iTerm2 inline image (OSC 1337).
pub fn encode_iterm2(
    b64: &str,
    width: Option<&str>,
    height: Option<&str>,
    name: Option<&str>,
    preserve_aspect: bool,
    inline: bool,
) -> String {
    let mut params = vec![
        format!("inline={}", u8::from(inline)),
        format!("size={}", base64_byte_len(b64)),
    ];
    if let Some(width_val) = width {
        params.push(format!("width={width_val}"));
    }
    if let Some(height_val) = height {
        params.push(format!("height={height_val}"));
    }
    if let Some(label) = name.filter(|label| !label.is_empty()) {
        params.push(format!("name={}", ultron_encoding::base64::encode(label.as_bytes())));
    }
    if !preserve_aspect {
        params.push("preserveAspectRatio=0".into());
    }
    format!("\x1b]1337;File={}:{b64}\x07", params.join(";"))
}

/// Computes `(columns, rows)` occupied when scaled to fit `max_width` (and optional `max_height`) cells.
pub fn calculate_image_cell_size(
    image: Dimensions,
    max_width: u32,
    max_height: Option<u32>,
    cell: Dimensions,
) -> (u32, u32) {
    let max_w = max_width.max(1);
    let max_h = max_height.map(|height| height.max(1));
    let img_w = f64::from(image.width_px.max(1));
    let img_h = f64::from(image.height_px.max(1));
    let width_scale = f64::from(max_w * cell.width_px) / img_w;
    let height_scale = max_h.map_or(width_scale, |height| f64::from(height * cell.height_px) / img_h);
    let scale = width_scale.min(height_scale);

    let columns = (img_w * scale / f64::from(cell.width_px)).ceil() as u32;
    let rows = (img_h * scale / f64::from(cell.height_px)).ceil() as u32;
    (
        columns.min(max_w).max(1),
        max_h.map_or(rows, |height| height.min(rows)).max(1),
    )
}

fn read_u16_be(bytes: &[u8], offset: usize) -> u32 {
    u32::from(bytes[offset]) << 8 | u32::from(bytes[offset + 1])
}

fn read_u16_le(bytes: &[u8], offset: usize) -> u32 {
    u32::from(bytes[offset + 1]) << 8 | u32::from(bytes[offset])
}

fn dims(width_px: u32, height_px: u32) -> Option<Dimensions> {
    Some(Dimensions { width_px, height_px })
}

const PNG_HEADER_MIN_LEN: usize = 24;
const PNG_MAGIC: [u8; 4] = [0x89, 0x50, 0x4e, 0x47];
const PNG_WIDTH_OFFSET: usize = 16;
const PNG_HEIGHT_OFFSET: usize = 20;

fn png_dimensions(bytes: &[u8]) -> Option<Dimensions> {
    if bytes.len() < PNG_HEADER_MIN_LEN || bytes[..4] != PNG_MAGIC {
        return None;
    }
    let width = u32::from_be_bytes(bytes[PNG_WIDTH_OFFSET..PNG_WIDTH_OFFSET + 4].try_into().ok()?);
    let height = u32::from_be_bytes(bytes[PNG_HEIGHT_OFFSET..PNG_HEIGHT_OFFSET + 4].try_into().ok()?);
    dims(width, height)
}

const JPEG_SOF_MIN_BYTES: usize = 9;
const JPEG_HEIGHT_OFFSET: usize = 5;
const JPEG_WIDTH_OFFSET: usize = 7;

fn jpeg_dimensions(bytes: &[u8]) -> Option<Dimensions> {
    if bytes.len() < 2 || bytes[0] != 0xff || bytes[1] != 0xd8 {
        return None;
    }
    let mut offset = 2;
    while offset + JPEG_SOF_MIN_BYTES < bytes.len() {
        if bytes[offset] != 0xff {
            offset += 1;
            continue;
        }
        if (0xc0..=0xc2).contains(&bytes[offset + 1]) {
            let width = read_u16_be(bytes, offset + JPEG_WIDTH_OFFSET);
            let height = read_u16_be(bytes, offset + JPEG_HEIGHT_OFFSET);
            return dims(width, height);
        }
        let seg_len = read_u16_be(bytes, offset + 2) as usize;
        if seg_len < 2 {
            return None;
        }
        offset += 2 + seg_len;
    }
    None
}

const GIF_HEADER_MIN_LEN: usize = 10;
const GIF_WIDTH_OFFSET: usize = 6;
const GIF_HEIGHT_OFFSET: usize = 8;

fn gif_dimensions(bytes: &[u8]) -> Option<Dimensions> {
    if bytes.len() < GIF_HEADER_MIN_LEN || (&bytes[..6] != b"GIF87a" && &bytes[..6] != b"GIF89a") {
        return None;
    }
    dims(read_u16_le(bytes, GIF_WIDTH_OFFSET), read_u16_le(bytes, GIF_HEIGHT_OFFSET))
}

const WEBP_HEADER_MIN_LEN: usize = 30;
const WEBP_VP8_WIDTH_OFFSET: usize = 26;
const WEBP_VP8_HEIGHT_OFFSET: usize = 28;
const WEBP_VP8L_BITS_OFFSET: usize = 21;
const WEBP_VP8X_WIDTH_OFFSET: usize = 24;
const WEBP_VP8X_HEIGHT_OFFSET: usize = 27;

fn vp8x_dim(bytes: &[u8], offset: usize) -> u32 {
    let low = u32::from(bytes[offset]);
    let mid = u32::from(bytes[offset + 1]) << 8;
    let high = u32::from(bytes[offset + 2]) << 16;
    (low | mid | high) + 1
}

fn webp_dimensions(bytes: &[u8]) -> Option<Dimensions> {
    if bytes.len() < WEBP_HEADER_MIN_LEN || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    match &bytes[12..16] {
        b"VP8 " => dims(
            read_u16_le(bytes, WEBP_VP8_WIDTH_OFFSET) & 0x3fff,
            read_u16_le(bytes, WEBP_VP8_HEIGHT_OFFSET) & 0x3fff,
        ),
        b"VP8L" => {
            let bits = u32::from_le_bytes(
                bytes[WEBP_VP8L_BITS_OFFSET..WEBP_VP8L_BITS_OFFSET + 4].try_into().ok()?,
            );
            dims((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1)
        }
        b"VP8X" => dims(
            vp8x_dim(bytes, WEBP_VP8X_WIDTH_OFFSET),
            vp8x_dim(bytes, WEBP_VP8X_HEIGHT_OFFSET),
        ),
        _ => None,
    }
}

/// Parses pixel dimensions from a base64-encoded PNG, JPEG, GIF, or WebP image header.
pub fn image_dimensions(b64: &str, mime: &str) -> Option<Dimensions> {
    let bytes = ultron_encoding::base64::buffer_from(b64);
    match mime {
        "image/png" => png_dimensions(&bytes),
        "image/jpeg" => jpeg_dimensions(&bytes),
        "image/gif" => gif_dimensions(&bytes),
        "image/webp" => webp_dimensions(&bytes),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug)]
pub struct RenderOptions {
    pub max_width: Option<u32>,
    pub max_height: Option<u32>,
    pub image_id: Option<u32>,
    pub move_cursor: bool,
}

pub struct RenderedImage {
    pub sequence: String,
    pub columns: u32,
    pub rows: u32,
}

fn register_kitty_if_present(
    image_id: Option<u32>,
    columns: u32,
    rows: u32,
    image: Dimensions,
) {
    let Some(id) = image_id else {
        return;
    };
    register_kitty_image_metadata(KittyImageMetadata {
        image_id: id,
        columns,
        rows,
        width_px: image.width_px,
        height_px: image.height_px,
    });
}

/// Encodes an image fitted to `max_width` x `max_height` cells, or `None` without image support.
pub fn render_image(
    b64: &str,
    image: Dimensions,
    caps: &Capabilities,
    cell: Dimensions,
    opts: RenderOptions,
) -> Option<RenderedImage> {
    let max_width = opts.max_width.unwrap_or(DEFAULT_RENDER_MAX_WIDTH);
    let (columns, rows) = calculate_image_cell_size(image, max_width, opts.max_height, cell);
    let sequence = match caps.images? {
        ImageProtocol::Kitty => {
            register_kitty_if_present(opts.image_id, columns, rows, image);
            encode_kitty(b64, Some(columns), Some(rows), opts.image_id, opts.move_cursor)
        }
        ImageProtocol::Iterm2 => {
            encode_iterm2(b64, Some(&columns.to_string()), Some("auto"), None, true, true)
        }
    };
    Some(RenderedImage {
        sequence,
        columns,
        rows,
    })
}

/// Formats an OSC 8 hyperlink; returns `text` alone if `url` contains control characters.
pub fn hyperlink(text: &str, url: &str) -> String {
    if !clean_link_url(url) {
        return text.to_string();
    }
    format!("\x1b]8;;{url}\x1b\\{text}\x1b]8;;\x1b\\")
}

fn file_url(path: &str) -> String {
    let mut out = String::from("file://");
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~!$&'()*+,;=:@".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Fallback text shown when inline images are unavailable.
pub fn image_fallback(
    mime: &str,
    dims: Option<Dimensions>,
    filename: Option<&str>,
    hyperlinks: bool,
    home: Option<&str>,
) -> String {
    let mut parts = Vec::new();
    if let Some(name) = filename.filter(|name| !name.is_empty()) {
        let display = match home.filter(|dir| !dir.is_empty()) {
            Some(dir)
                if name == dir
                    || name.starts_with(&format!("{dir}/"))
                    || name.starts_with(&format!("{dir}\\")) =>
            {
                format!("~{}", &name[dir.len()..])
            }
            _ => name.to_string(),
        };
        parts.push(if hyperlinks && name.starts_with('/') {
            hyperlink(&display, &file_url(name))
        } else {
            display
        });
    }

    parts.push(format!("[{mime}]"));
    if let Some(size) = dims {
        parts.push(format!("{}x{}", size.width_px, size.height_px));
    }
    format!("[Image: {}]", parts.join(" "))
}

/// Inline image component; falls back to a one-line description without image support.
pub struct Image {
    pub b64: String,
    pub mime: String,
    pub dimensions: Dimensions,
    pub fallback_color: StyleFn,
    pub caps: Capabilities,
    pub cell: Dimensions,
    pub max_width_cells: Option<u32>,
    pub max_height_cells: Option<u32>,
    pub filename: Option<String>,
    pub home: Option<String>,
    pub image_id: Option<u32>,
}

impl Image {
    pub fn new(b64: &str, mime: &str, fallback_color: StyleFn, caps: Capabilities) -> Self {
        Self {
            b64: b64.to_string(),
            mime: mime.to_string(),
            dimensions: image_dimensions(b64, mime).unwrap_or(Dimensions {
                width_px: DEFAULT_FALLBACK_WIDTH_PX,
                height_px: DEFAULT_FALLBACK_HEIGHT_PX,
            }),
            fallback_color,
            caps,
            cell: DEFAULT_CELL,
            max_width_cells: None,
            max_height_cells: None,
            filename: None,
            home: None,
            image_id: None,
        }
    }
}

impl Component for Image {
    fn render(&mut self, width: usize) -> Vec<String> {
        let max_w = (width as i64 - 2)
            .min(i64::from(self.max_width_cells.unwrap_or(DEFAULT_MAX_WIDTH_CELLS)))
            .max(1) as u32;
        let default_h = (f64::from(max_w * self.cell.width_px) / f64::from(self.cell.height_px))
            .ceil()
            .max(1.0) as u32;
        let max_h = self.max_height_cells.unwrap_or(default_h);

        let rendered = render_image(
            &self.b64,
            self.dimensions,
            &self.caps,
            self.cell,
            RenderOptions {
                max_width: Some(max_w),
                max_height: Some(max_h),
                image_id: self.image_id,
                move_cursor: false,
            },
        );

        match (rendered, self.caps.images) {
            (Some(img), Some(ImageProtocol::Kitty)) => {
                let mut lines = vec![img.sequence];
                lines.resize(img.rows as usize, String::new());
                lines
            }
            (Some(img), _) => {
                let offset = img.rows - 1;
                let up = if offset > 0 {
                    format!("\x1b[{offset}A")
                } else {
                    String::new()
                };
                let mut lines = vec![String::new(); offset as usize];
                lines.push(format!("{up}{}", img.sequence));
                lines
            }
            (None, _) => {
                let fallback = image_fallback(
                    &self.mime,
                    Some(self.dimensions),
                    self.filename.as_deref(),
                    self.caps.hyperlinks,
                    self.home.as_deref(),
                );
                let styled = (self.fallback_color)(&fallback);
                vec![truncate_to_width(&styled, width, "...", false)]
            }
        }
    }
}

/// Allocates a random Kitty image id in `[1, 0xfffffffe]`.
pub fn allocate_image_id() -> u32 {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |dur| dur.as_nanos());
    hasher.write_u128(nanos);
    (hasher.finish() % 0xffff_fffe) as u32 + 1
}

/// Explicit capability overrides; `None` preserves the detected value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CapabilityOverrides {
    pub images: Option<Option<ImageProtocol>>,
    pub true_color: Option<bool>,
    pub hyperlinks: Option<bool>,
}

/// Computes capabilities from environment detection with `overrides` applied on top.
pub fn capabilities(
    env: &dyn Fn(&str) -> Option<String>,
    windows: bool,
    tmux_forwards_hyperlinks: bool,
    overrides: &CapabilityOverrides,
) -> Capabilities {
    let mut caps = detect_capabilities(
        env,
        windows,
        overrides.hyperlinks.unwrap_or(tmux_forwards_hyperlinks),
    );
    if let Some(images) = overrides.images {
        caps.images = images;
    }
    if let Some(true_color) = overrides.true_color {
        caps.true_color = true_color;
    }
    if let Some(hyperlinks) = overrides.hyperlinks {
        caps.hyperlinks = hyperlinks;
    }
    caps
}

/// Computes capabilities, invoking `tmux_probe` only when inside tmux without an explicit setting.
pub fn probed_capabilities(
    env: &dyn Fn(&str) -> Option<String>,
    overrides: &CapabilityOverrides,
    tmux_probe: &dyn Fn() -> bool,
) -> Capabilities {
    let in_tmux = env("TMUX").is_some_and(|val| !val.is_empty())
        || env("TERM").is_some_and(|term| term.to_lowercase().starts_with("tmux"));
    let decided = matches!(env(HYPERLINKS_ENV).as_deref(), Some("1" | "0"))
        || overrides.hyperlinks.is_some();
    capabilities(env, false, in_tmux && !decided && tmux_probe(), overrides)
}

/// Returns true when tmux's `client_termfeatures` output lists `hyperlinks`.
pub fn termfeatures_list_hyperlinks(termfeatures: &str) -> bool {
    termfeatures
        .split(',')
        .any(|feature| feature.trim() == "hyperlinks")
}

const TMUX_PROBE_ENV: [&str; 8] = [
    "PATH",
    "HOME",
    "TMUX",
    "TMUX_TMPDIR",
    "TMPDIR",
    "TERM",
    "LANG",
    "LC_ALL",
];

pub const TMUX_PROBE_TIMEOUT: Duration = Duration::from_millis(250);
const PROBE_POLL_INTERVAL: Duration = Duration::from_millis(5);

fn collect_child_stdout(child: &mut Child) -> Vec<u8> {
    let mut stdout = Vec::new();
    if let Some(mut pipe) = child.stdout.take() {
        let _ = pipe.read_to_end(&mut stdout);
    }
    stdout
}

fn kill_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn run_with_timeout(command: &mut Command, timeout: Duration) -> Option<Vec<u8>> {
    let mut child = command.spawn().ok()?;
    let deadline = Instant::now() + timeout;

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return status.success().then(|| collect_child_stdout(&mut child));
            }
            Ok(None) if Instant::now() >= deadline => {
                kill_child(&mut child);
                return None;
            }
            Ok(None) => std::thread::sleep(PROBE_POLL_INTERVAL),
            Err(_) => {
                kill_child(&mut child);
                return None;
            }
        }
    }
}

/// Probes `tmux display-message -p '#{client_termfeatures}'` with a bounded timeout.
pub fn tmux_forwards_hyperlinks(env: &dyn Fn(&str) -> Option<String>, timeout: Duration) -> bool {
    let Some(tmux) = env("PATH").and_then(|path| jsrt::process::which("tmux", &path)) else {
        return false;
    };

    let mut command = Command::new(tmux);
    command
        .args(["display-message", "-p", "#{client_termfeatures}"])
        .env_clear()
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for name in TMUX_PROBE_ENV {
        if let Some(value) = env(name) {
            command.env(name, value);
        }
    }

    match run_with_timeout(&mut command, timeout) {
        Some(stdout) => termfeatures_list_hyperlinks(&String::from_utf8_lossy(&stdout)),
        None => false,
    }
}
