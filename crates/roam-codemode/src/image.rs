//! Image helper input parsing and dimension fitting for `image(...)` outputs.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const GIF89_MAGIC: &[u8; 6] = b"GIF89a";
const GIF87_MAGIC: &[u8; 6] = b"GIF87a";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageFitMetadata {
    pub original_width: u32,
    pub original_height: u32,
    pub fitted_width: u32,
    pub fitted_height: u32,
    pub max_edge_px: u32,
    pub scaled: bool,
    pub byte_len: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedImageItem {
    pub data: String,
    pub mime_type: String,
    pub fit: Option<ImageFitMetadata>,
}

pub fn fit_image_dimensions(width: u32, height: u32, max_edge_px: u32, byte_len: usize) -> ImageFitMetadata {
    let cap = max_edge_px.max(1);
    let longest = width.max(height);
    if longest <= cap || width == 0 || height == 0 {
        return ImageFitMetadata {
            original_width: width,
            original_height: height,
            fitted_width: width,
            fitted_height: height,
            max_edge_px: cap,
            scaled: false,
            byte_len,
        };
    }
    let scale = f64::from(cap) / f64::from(longest);
    ImageFitMetadata {
        original_width: width,
        original_height: height,
        fitted_width: (f64::from(width) * scale).round().max(1.0) as u32,
        fitted_height: (f64::from(height) * scale).round().max(1.0) as u32,
        max_edge_px: cap,
        scaled: true,
        byte_len,
    }
}

pub fn sniff_image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() >= 24 && &bytes[0..8] == PNG_MAGIC {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return Some((w, h));
    }
    if bytes.len() >= 10 && (&bytes[0..6] == GIF89_MAGIC || &bytes[0..6] == GIF87_MAGIC) {
        let w = u32::from(u16::from_le_bytes([bytes[6], bytes[7]]));
        let h = u32::from(u16::from_le_bytes([bytes[8], bytes[9]]));
        return Some((w, h));
    }
    None
}

fn parse_data_url(url: &str) -> Result<(String, String), String> {
    let rest = url
        .strip_prefix("data:")
        .ok_or_else(|| "image() expected a base64 data: URL".to_owned())?;
    let (meta, data) = rest
        .split_once(',')
        .ok_or_else(|| "image() data: URL is missing comma separator".to_owned())?;
    let mime = meta
        .strip_suffix(";base64")
        .ok_or_else(|| "image() data: URL must use ;base64 encoding".to_owned())?;
    if !mime.starts_with("image/") || data.is_empty() {
        return Err(format!("image() unsupported MIME type or empty payload `{mime}`"));
    }
    Ok((mime.to_owned(), data.to_owned()))
}

type ExtractedImageFields = (String, String, Option<(u32, u32)>);

fn extract_image_fields(input: &Value) -> Result<ExtractedImageFields, String> {
    if let Some(url) = input.as_str() {
        let (mime, data) = parse_data_url(url)?;
        return Ok((mime, data, None));
    }
    let Some(obj) = input.as_object() else {
        return Err(r#"image() expects a data: URL, { image_url }, or { type: "image", data, mimeType }"#.to_owned());
    };
    if let Some(url) = obj.get("image_url").and_then(Value::as_str) {
        let (mime, data) = parse_data_url(url)?;
        return Ok((mime, data, None));
    }
    let mime = obj
        .get("mimeType")
        .and_then(Value::as_str)
        .filter(|m| m.starts_with("image/"))
        .ok_or_else(|| "image() object requires image/* `mimeType`".to_owned())?;
    let data = obj
        .get("data")
        .and_then(Value::as_str)
        .filter(|d| !d.is_empty())
        .ok_or_else(|| "image() object requires non-empty base64 `data`".to_owned())?;
    let w = obj
        .get("width")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let h = obj
        .get("height")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    Ok((mime.to_owned(), data.to_owned(), w.zip(h)))
}

/// Parses a `data:` URL, `{ image_url }`, or `{ type: "image", data, mimeType }` input
/// and computes fitted dimension metadata when image headers are present.
pub fn parse_image_input(input: &Value, max_edge_px: u32) -> Result<ParsedImageItem, String> {
    let (mime_type, data, explicit_dims) = extract_image_fields(input)?;
    let decoded = STANDARD
        .decode(data.as_bytes())
        .map_err(|err| format!("image() invalid base64 payload: {err}"))?;
    let fit = explicit_dims
        .or_else(|| sniff_image_dimensions(&decoded))
        .map(|(w, h)| fit_image_dimensions(w, h, max_edge_px, decoded.len()));
    Ok(ParsedImageItem { data, mime_type, fit })
}
