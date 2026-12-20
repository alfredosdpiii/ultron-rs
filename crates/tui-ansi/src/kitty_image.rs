//! Kitty graphics protocol metadata, placement reuse, deletion escapes, and row cropping.

use std::sync::{LazyLock, Mutex, MutexGuard};

use crate::frame::{KITTY_PREFIX, kitty_command};

/// Inline terminal image protocol supported by the current terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageProtocol {
    Kitty,
    Iterm2,
}

pub const DELETE_ALL_KITTY_IMAGES: &str = "\x1b_Ga=d,d=A,q=2\x1b\\";
pub const DELETE_ALL_KITTY_PLACEMENTS: &str = "\x1b_Ga=d,d=a,q=2\x1b\\";

/// Escape sequence deleting one uploaded Kitty image by id.
pub fn delete_kitty_image(image_id: u32) -> String {
    format!("\x1b_Ga=d,d=I,i={image_id},q=2\x1b\\")
}

/// Dimensions and cell geometry of a transmitted Kitty image, for cropping and placement reuse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KittyImageMetadata {
    pub image_id: u32,
    pub columns: u32,
    pub rows: u32,
    pub width_px: u32,
    pub height_px: u32,
}

/// Placement-only command replacing a full Kitty image transmission line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KittyImagePlacement {
    pub image_id: u32,
    pub transmission_generation: u64,
    pub transmission_bytes: usize,
    pub estimated_decoded_bytes: u64,
    pub sequence: String,
    pub replacement_line: String,
}

struct Registry {
    images: Vec<(KittyImageMetadata, u64)>,
    generation: u64,
}

static KITTY_IMAGES: LazyLock<Mutex<Registry>> = LazyLock::new(|| {
    Mutex::new(Registry {
        images: Vec::new(),
        generation: 0,
    })
});

fn registry() -> MutexGuard<'static, Registry> {
    jsrt::sync::lock(&KITTY_IMAGES)
}

/// Register a Kitty image transmission, advancing the generation counter (at most 1000 kept).
pub fn register_kitty_image_metadata(metadata: KittyImageMetadata) {
    let mut reg = registry();
    reg.generation += 1;
    let generation = reg.generation;
    reg.images.retain(|(item, _)| item.image_id != metadata.image_id);
    reg.images.push((metadata, generation));
    if reg.images.len() > 1000 {
        reg.images.remove(0);
    }
}

fn has_control(controls: &str, key: &str, value: &str) -> bool {
    controls
        .split(',')
        .any(|entry| entry.split_once('=') == Some((key, value)))
}

fn registered(line: &str) -> Option<(KittyImageMetadata, u64)> {
    let (_, controls, _) = kitty_command(line)?;
    let id = controls.split(',').find_map(|entry| {
        let digits = entry.strip_prefix("i=")?;
        let valid = !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit());
        valid.then(|| digits.parse::<u64>().ok())?
    })?;
    registry()
        .images
        .iter()
        .find(|(item, _)| u64::from(item.image_id) == id)
        .copied()
}

/// Look up the registered metadata for the Kitty image transmitted on `line`.
pub fn kitty_image_metadata(line: &str) -> Option<KittyImageMetadata> {
    registered(line).map(|(meta, _)| meta)
}

const PLACEMENT_KEYS: [&str; 17] = [
    "i", "p", "x", "y", "w", "h", "X", "Y", "c", "r", "C", "U", "z", "P", "Q", "H", "V",
];

fn find_transmission_end(line: &str, start: usize, first_controls: &str) -> Option<usize> {
    let mut command_start = start;
    let mut controls = first_controls.to_string();
    loop {
        let after_prefix = command_start + KITTY_PREFIX.len();
        let terminator = after_prefix + line[after_prefix..].find("\x1b\\")?;
        let end = terminator + 2;
        if !has_control(&controls, "m", "1") {
            return Some(end);
        }
        command_start = end;
        if !line[command_start..].starts_with(KITTY_PREFIX) {
            return None;
        }
        let from = command_start + KITTY_PREFIX.len();
        let controls_end = from + line[from..].find(';')?;
        controls = line[from..controls_end].to_string();
    }
}

/// Replace all chunks of an uploaded Kitty transmission with a placement-only command.
pub fn kitty_image_placement(line: &str) -> Option<KittyImagePlacement> {
    let (at, first_controls, _) = kitty_command(line)?;
    let (metadata, generation) = registered(line)?;
    let transmission_end = find_transmission_end(line, at, first_controls)?;
    let kept: Vec<&str> = first_controls
        .split(',')
        .filter(|entry| PLACEMENT_KEYS.contains(&entry.split('=').next().unwrap_or("")))
        .collect();
    let sequence = format!("\x1b_Ga=p,q=2,{}\x1b\\", kept.join(","));
    let decoded = u64::from(metadata.width_px) * u64::from(metadata.height_px) * 4;
    Some(KittyImagePlacement {
        image_id: metadata.image_id,
        transmission_generation: generation,
        transmission_bytes: transmission_end - at,
        estimated_decoded_bytes: decoded,
        replacement_line: format!("{}{sequence}{}", &line[..at], &line[transmission_end..]),
        sequence,
    })
}

/// Crop a Kitty image command to `visible_rows` starting `hidden_rows` into the image.
pub fn crop_kitty_image_line(line: &str, hidden_rows: i64, visible_rows: i64) -> String {
    let (Some(metadata), Some((at, controls, payload))) =
        (kitty_image_metadata(line), kitty_command(line))
    else {
        return line.to_string();
    };
    let rows = i64::from(metadata.rows);
    if hidden_rows < 0 || hidden_rows >= rows || visible_rows <= 0 {
        return line.to_string();
    }
    let cropped = visible_rows.min(rows - hidden_rows);
    if hidden_rows == 0 && cropped == rows {
        return line.to_string();
    }
    let height = i64::from(metadata.height_px);
    let source_y = (height * hidden_rows).div_euclid(rows);
    let source_end = (height * (hidden_rows + cropped) + rows - 1).div_euclid(rows);
    let source_height = (height.min(source_end) - source_y).max(1);
    let mut kept: Vec<String> = controls
        .split(',')
        .filter(|entry| !["y=", "h=", "r="].iter().any(|pref| entry.starts_with(pref)))
        .map(str::to_string)
        .collect();
    kept.extend([
        format!("y={source_y}"),
        format!("h={source_height}"),
        format!("r={cropped}"),
    ]);
    format!("{}\x1b_G{};{}", &line[..at], kept.join(","), &line[payload..])
}
