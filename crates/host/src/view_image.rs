//! `rlm.view_image` host side: content-sniffed MIME type, BMP-to-PNG conversion, auto-resize to
//! model limits, and short descriptions without external image crates.

use crate::image_codec::{self, RgbaImage};
use ultron_json::{JsonMap, JsonValue};

pub const VIEW_IMAGE_REQUEST: &str = "rlm.view_image";
pub const MAX_IMAGES_PER_CELL: usize = 8;
pub const MAX_VIEW_IMAGE_SOURCE_BYTES: u64 = 64 * 1024 * 1024;
const LOW_DETAIL_MAX_SIDE: u32 = 512;
const PNG_SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

/// A model's image resize limits (`inputLimits.images.resize`); unset fields take the defaults.
#[derive(Clone, Copy, Debug, Default)]
pub struct ResizeLimits {
    pub max_width: Option<u32>,
    pub max_height: Option<u32>,
    pub max_bytes: Option<f64>,
    pub jpeg_quality: Option<u8>,
}

/// The model a cell's images go to.
#[derive(Clone, Debug)]
pub struct ImageModel {
    pub provider: String,
    pub id: String,
    pub accepts_images: bool,
    pub resize: Option<ResizeLimits>,
}

/// Pi's `images.autoResize` setting (default on) and the current model.
#[derive(Clone, Debug)]
pub struct ViewImageOptions {
    pub auto_resize: bool,
    pub model: Option<ImageModel>,
}

impl Default for ViewImageOptions {
    fn default() -> Self {
        ViewImageOptions {
            auto_resize: true,
            model: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellImage {
    pub mime_type: &'static str,
    pub data: Vec<u8>,
}

/// The images one cell attached, in call order.
#[derive(Default)]
pub struct CellImages {
    pub images: Vec<CellImage>,
    pub options: ViewImageOptions,
}

fn u32_be(bytes: &[u8], at: usize) -> u64 {
    (0..4).fold(0, |acc, idx| {
        (acc << 8) | u64::from(*bytes.get(at + idx).unwrap_or(&0))
    })
}

fn u32_le(bytes: &[u8], at: usize) -> u64 {
    (0..4).rev().fold(0, |acc, idx| {
        (acc << 8) | u64::from(*bytes.get(at + idx).unwrap_or(&0))
    })
}

fn u16_le(bytes: &[u8], at: usize) -> u64 {
    u64::from(*bytes.get(at).unwrap_or(&0)) | (u64::from(*bytes.get(at + 1).unwrap_or(&0)) << 8)
}

fn ascii_at(bytes: &[u8], at: usize, text: &str) -> bool {
    bytes.get(at..at + text.len()) == Some(text.as_bytes())
}

fn animated_png(bytes: &[u8]) -> bool {
    let mut offset = PNG_SIGNATURE.len();
    while offset + 8 <= bytes.len() {
        if ascii_at(bytes, offset + 4, "acTL") {
            return true;
        }
        if ascii_at(bytes, offset + 4, "IDAT") {
            return false;
        }
        let next = offset as u64 + 12 + u32_be(bytes, offset);
        if next > bytes.len() as u64 {
            return false;
        }
        offset = next as usize;
    }
    false
}

fn bmp_planes_and_bits(bytes: &[u8], dib: u64) -> Option<(u64, u64)> {
    match dib {
        12 => Some((u16_le(bytes, 22), u16_le(bytes, 24))),
        40..=124 if bytes.len() >= 30 => Some((u16_le(bytes, 26), u16_le(bytes, 28))),
        _ => None,
    }
}

fn is_bmp(bytes: &[u8]) -> bool {
    if bytes.len() < 26 {
        return false;
    }
    let (size, pixels, dib) = (u32_le(bytes, 2), u32_le(bytes, 10), u32_le(bytes, 14));
    let bad_size = size != 0 && (size < 26 || pixels >= size);
    if bad_size || pixels < 14 + dib {
        return false;
    }
    bmp_planes_and_bits(bytes, dib)
        .is_some_and(|(planes, bits)| planes == 1 && [1, 4, 8, 16, 24, 32].contains(&bits))
}

fn is_static_png(bytes: &[u8]) -> bool {
    bytes.len() >= 16
        && u32_be(bytes, 8) == 13
        && ascii_at(bytes, 12, "IHDR")
        && !animated_png(bytes)
}

/// The image type by content (`utils/mime.ts detectSupportedImageMimeType`).
pub fn detect_image_mime_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return (bytes.get(3) != Some(&0xf7)).then_some("image/jpeg");
    }
    if bytes.starts_with(&PNG_SIGNATURE) {
        return is_static_png(bytes).then_some("image/png");
    }
    if ascii_at(bytes, 0, "GIF87a") || ascii_at(bytes, 0, "GIF89a") {
        return Some("image/gif");
    }
    if ascii_at(bytes, 0, "RIFF") && ascii_at(bytes, 8, "WEBP") {
        return Some("image/webp");
    }
    (ascii_at(bytes, 0, "BM") && is_bmp(bytes)).then_some("image/bmp")
}

fn dimensions(bytes: &[u8], mime: &str) -> Option<(u32, u32)> {
    image_codec::dimensions(bytes, mime)
}

fn decode_raster(bytes: &[u8], mime: &str) -> Option<RgbaImage> {
    match mime {
        "image/png" => image_codec::decode_png(bytes),
        "image/bmp" => image_codec::decode_bmp(bytes),
        _ => None,
    }
}

fn base64_len(bytes: usize) -> f64 {
    bytes.div_ceil(3) as f64 * 4.0
}

fn fit_dimensions(width: u32, height: u32, max_width: u32, max_height: u32) -> (u32, u32) {
    let (mut cur_w, mut cur_h) = (width, height);
    if cur_w > max_width {
        cur_h = jsrt::number::round(f64::from(cur_h) * f64::from(max_width) / f64::from(cur_w)) as u32;
        cur_w = max_width;
    }
    if cur_h > max_height {
        cur_w = jsrt::number::round(f64::from(cur_w) * f64::from(max_height) / f64::from(cur_h)) as u32;
        cur_h = max_height;
    }
    (cur_w, cur_h)
}

fn shrink_side(side: u32) -> u32 {
    if side == 1 {
        1
    } else {
        ((f64::from(side) * 0.75).floor() as u32).max(1)
    }
}

fn resize(bytes: &[u8], mime: &'static str, limits: ResizeLimits) -> Option<CellImage> {
    let max_width = limits.max_width.unwrap_or(2000);
    let max_height = limits.max_height.unwrap_or(2000);
    let max_bytes = limits.max_bytes.unwrap_or(4.5 * 1024.0 * 1024.0);

    // For PNG, decode verifies completeness (truncated PNGs fail rather than passing through).
    let decoded = decode_raster(bytes, mime);
    let (width, height) = match (&decoded, mime) {
        (Some(image), _) => (image.width, image.height),
        (None, "image/png" | "image/bmp") => return None,
        (None, _) => dimensions(bytes, mime)?,
    };

    if width <= max_width && height <= max_height && base64_len(bytes.len()) < max_bytes {
        return Some(CellImage {
            mime_type: mime,
            data: bytes.to_vec(),
        });
    }

    let image = decoded?;
    let (mut cur_w, mut cur_h) = fit_dimensions(width, height, max_width, max_height);
    loop {
        let resized = image_codec::resize_rgba(&image, cur_w, cur_h);
        let png = image_codec::encode_png(&resized);
        if base64_len(png.len()) < max_bytes {
            return Some(CellImage {
                mime_type: "image/png",
                data: png,
            });
        }
        let next = (shrink_side(cur_w), shrink_side(cur_h));
        if next == (cur_w, cur_h) {
            return None;
        }
        (cur_w, cur_h) = next;
    }
}

fn tenths(numerator: u64, unit: u64) -> String {
    let scaled = (numerator * 20 + unit) / (2 * unit);
    format!("{}.{}", scaled / 10, scaled % 10)
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{} KB", tenths(bytes, 1024))
    } else {
        format!("{} MB", tenths(bytes, 1024 * 1024))
    }
}

fn format_name(mime: &str) -> String {
    mime.split('/').nth(1).unwrap_or(mime).to_uppercase()
}

fn read_image_source(payload: &JsonMap) -> Result<Vec<u8>, String> {
    let path = match payload.get("path") {
        Some(JsonValue::String(path)) if !path.is_empty() => path,
        _ => return Err("view_image: path must be a non-empty string".into()),
    };
    let size = std::fs::metadata(path)
        .map_err(|error| jsrt::fs::error_message(&error, "stat", std::path::Path::new(path)))?
        .len();
    if size > MAX_VIEW_IMAGE_SOURCE_BYTES {
        return Err(format!(
            "view_image: {} is over the {} limit",
            format_bytes(size),
            format_bytes(MAX_VIEW_IMAGE_SOURCE_BYTES)
        ));
    }
    std::fs::read(path).map_err(|error| error.to_string())
}

fn normalize_image(bytes: Vec<u8>, mime: &'static str) -> Result<CellImage, String> {
    if mime != "image/bmp" {
        return Ok(CellImage {
            mime_type: mime,
            data: bytes,
        });
    }
    let png = image_codec::decode_bmp(&bytes)
        .map(|image| image_codec::encode_png(&image))
        .ok_or("view_image: Image omitted: could not be converted to a supported inline image format.")?;
    Ok(CellImage {
        mime_type: "image/png",
        data: png,
    })
}

fn format_image_description(
    index: usize,
    original: Option<(u32, u32)>,
    source_mime: &'static str,
    processed: &CellImage,
) -> String {
    let shown = dimensions(&processed.data, processed.mime_type);
    let mut description = format!(
        "image {index}: {}{}, {}",
        shown.map_or(String::new(), |(width, height)| format!("{width}x{height} ")),
        format_name(processed.mime_type),
        format_bytes(processed.data.len() as u64)
    );
    match (original, shown) {
        (Some(original), Some(shown)) if original != shown => {
            description.push_str(&format!(" (downscaled from {}x{})", original.0, original.1));
        }
        _ if processed.mime_type != source_mime => {
            description.push_str(&format!(" (converted from {})", format_name(source_mime)));
        }
        _ => {}
    }
    description
}

/// Pi's read tool note, said once per cell when the current model takes no image input.
pub fn non_vision_note(model: Option<&ImageModel>) -> Option<String> {
    let model = model.filter(|model| !model.accepts_images)?;
    Some(format!(
        concat!(
            "[view_image: the current model ({}/{}) does not accept image input, ",
            "so attached images are omitted from its request. Inspect images with Python instead ",
            "(for example PIL for size and pixel colors).]"
        ),
        model.provider, model.id
    ))
}

impl CellImages {
    pub fn new(options: ViewImageOptions) -> Self {
        CellImages {
            images: Vec::new(),
            options,
        }
    }

    fn limits(&self, detail: Option<&str>) -> ResizeLimits {
        let base = self.options.model.as_ref().and_then(|model| model.resize);
        if detail != Some("low") {
            return base.unwrap_or_default();
        }
        let base = base.unwrap_or_default();
        ResizeLimits {
            max_width: Some(
                base.max_width
                    .unwrap_or(LOW_DETAIL_MAX_SIDE)
                    .min(LOW_DETAIL_MAX_SIDE),
            ),
            max_height: Some(
                base.max_height
                    .unwrap_or(LOW_DETAIL_MAX_SIDE)
                    .min(LOW_DETAIL_MAX_SIDE),
            ),
            ..base
        }
    }

    /// Load, normalize and keep one image; the kernel's reply is `{description, note?}`.
    pub fn attach(&mut self, payload: &JsonMap) -> Result<JsonValue, String> {
        if self.images.len() >= MAX_IMAGES_PER_CELL {
            return Err(format!(
                "view_image: at most {MAX_IMAGES_PER_CELL} images per cell; view the rest in a later cell"
            ));
        }
        let bytes = read_image_source(payload)?;
        let mime = detect_image_mime_type(&bytes)
            .ok_or("view_image: not a supported image (png, jpeg, gif or webp, detected by content)")?;
        let original = dimensions(&bytes, mime);
        let detail = payload.get("detail").and_then(JsonValue::as_str);
        let normalized = normalize_image(bytes, mime)?;
        let processed = if self.options.auto_resize {
            let err =
                "view_image: Image omitted: could not be resized below the inline image size limit.";
            resize(&normalized.data, normalized.mime_type, self.limits(detail)).ok_or(err)?
        } else {
            normalized
        };
        let description = format_image_description(self.images.len() + 1, original, mime, &processed);
        self.images.push(processed);

        let mut reply = JsonMap::new();
        reply.insert("description".into(), JsonValue::from(description));
        if let Some(note) = non_vision_note(self.options.model.as_ref()) {
            reply.insert("note".into(), JsonValue::from(note));
        }
        Ok(JsonValue::Object(reply))
    }

    /// The tool result text for this cell: the non-vision note follows the text when images are attached.
    pub fn text(&self, text: &str) -> String {
        match non_vision_note(self.options.model.as_ref()) {
            Some(note) if !self.images.is_empty() => format!("{text}\n{note}"),
            _ => text.to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn formats_bytes_like_js_to_fixed() {
        let cases = [
            (1023, "1023 B"),
            (1024, "1.0 KB"),
            (1280, "1.3 KB"),
            (1382, "1.3 KB"),
            (1587, "1.5 KB"),
            (2611, "2.5 KB"),
            (1_310_720, "1.3 MB"),
            (67_108_864, "64.0 MB"),
        ];
        for (bytes, expected) in cases {
            assert_eq!(super::format_bytes(bytes), expected);
        }
    }
}
