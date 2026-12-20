//! Reading an image from the clipboard on Linux (`wl-paste`, `xclip`), WSL (`powershell.exe`),
//! and optional native readers, with pure-Rust PNG encoding and BMP conversion.

/// Preferred image MIME types in priority order.
pub const SUPPORTED_IMAGE_MIME_TYPES: [&str; 4] =
    ["image/png", "image/jpeg", "image/webp", "image/gif"];

/// Outcome of one clipboard image reader.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageRead {
    Image { bytes: Vec<u8>, mime_type: String },
    NoImage,
    Failed,
}

/// Runs a clipboard helper binary: returns stdout on exit 0, `None` on failure.
pub type RunTool<'a> = dyn FnMut(&str, &[&str]) -> Option<Vec<u8>> + 'a;

pub fn is_wayland_session(var: &dyn Fn(&str) -> Option<String>) -> bool {
    var("WAYLAND_DISPLAY").is_some_and(|val| !val.is_empty())
        || var("XDG_SESSION_TYPE").as_deref() == Some("wayland")
}

/// True under WSL (`WSL_DISTRO_NAME`, `WSLENV`, or `/proc/version` mentioning Microsoft/WSL).
pub fn is_wsl(var: &dyn Fn(&str) -> Option<String>, proc_version: Option<&str>) -> bool {
    let is_set = |name: &str| var(name).is_some_and(|val| !val.is_empty());
    if is_set("WSL_DISTRO_NAME") || is_set("WSLENV") {
        return true;
    }
    proc_version.is_some_and(|release| {
        let lower = release.to_lowercase();
        lower.contains("microsoft") || lower.contains("wsl")
    })
}

fn base_mime_type(mime_type: &str) -> String {
    mime_type
        .split(';')
        .next()
        .unwrap_or(mime_type)
        .trim()
        .to_lowercase()
}

/// File extension for a supported clipboard image MIME type.
pub fn extension_for_image_mime_type(mime_type: &str) -> Option<&'static str> {
    match base_mime_type(mime_type).as_str() {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        _ => None,
    }
}

fn is_supported_image_mime_type(mime_type: &str) -> bool {
    SUPPORTED_IMAGE_MIME_TYPES.contains(&base_mime_type(mime_type).as_str())
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65521;
    let mut low: u32 = 1;
    let mut high: u32 = 0;
    for &byte in data {
        low = (low + u32::from(byte)) % MOD_ADLER;
        high = (high + low) % MOD_ADLER;
    }
    (high << 16) | low
}

fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    let len = data.len() as u32;
    out.extend_from_slice(&len.to_be_bytes());
    let crc_start = out.len();
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let crc = crc32_ieee(&out[crc_start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn zlib_stored(raw: &[u8]) -> Vec<u8> {
    const MAX_BLOCK: usize = 65535;
    let mut out = Vec::with_capacity(raw.len() + (raw.len() / MAX_BLOCK + 1) * 5 + 6);
    out.extend_from_slice(&[0x78, 0x01]);
    let mut offset = 0;
    while offset < raw.len() {
        let end = (offset + MAX_BLOCK).min(raw.len());
        let is_last = end == raw.len();
        let chunk = &raw[offset..end];
        let len = chunk.len() as u16;
        out.push(u8::from(is_last));
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(chunk);
        offset = end;
    }
    if raw.is_empty() {
        out.extend_from_slice(&[0x01, 0x00, 0x00, 0xff, 0xff]);
    }
    out.extend_from_slice(&adler32(raw).to_be_bytes());
    out
}

/// Encode raw RGBA8 pixels (`width * height * 4` bytes) as a valid PNG image.
pub fn rgba_to_png(width: u32, height: u32, rgba: Vec<u8>) -> Option<Vec<u8>> {
    if width == 0 || height == 0 {
        return None;
    }
    let row_bytes = (width as usize).checked_mul(4)?;
    let expected = row_bytes.checked_mul(height as usize)?;
    if rgba.len() != expected {
        return None;
    }
    let mut scanlines = Vec::with_capacity((row_bytes + 1) * height as usize);
    for row in rgba.chunks_exact(row_bytes) {
        scanlines.push(0u8);
        scanlines.extend_from_slice(row);
    }
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);

    let compressed = zlib_stored(&scanlines);
    let mut png = Vec::with_capacity(compressed.len() + 64);
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    push_png_chunk(&mut png, b"IDAT", &compressed);
    push_png_chunk(&mut png, b"IEND", &[]);
    Some(png)
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_i32_le(bytes: &[u8], offset: usize) -> Option<i32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn decode_uncompressed_bmp(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    const BMP_MIN_HEADER: usize = 54;
    if bytes.len() < BMP_MIN_HEADER || &bytes[..2] != b"BM" {
        return None;
    }
    let data_offset = read_u32_le(bytes, 10)? as usize;
    let dib_size = read_u32_le(bytes, 14)?;
    if dib_size < 40 {
        return None;
    }
    let width = read_i32_le(bytes, 18)?;
    let raw_height = read_i32_le(bytes, 22)?;
    let planes = read_u16_le(bytes, 26)?;
    let bpp = read_u16_le(bytes, 28)?;
    let compression = read_u32_le(bytes, 30)?;
    if width <= 0 || raw_height == 0 || planes != 1 || compression != 0 || (bpp != 24 && bpp != 32)
    {
        return None;
    }
    let height = raw_height.unsigned_abs();
    let top_down = raw_height < 0;
    let pixel_bytes = (bpp / 8) as usize;
    let row_stride = ((width as usize * pixel_bytes) + 3) & !3;
    let needed = data_offset.checked_add(row_stride.checked_mul(height as usize)?)?;
    if bytes.len() < needed {
        return None;
    }
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for row_idx in 0..height as usize {
        let src_row = if top_down {
            row_idx
        } else {
            height as usize - 1 - row_idx
        };
        let row_start = data_offset + src_row * row_stride;
        for col in 0..width as usize {
            let px = row_start + col * pixel_bytes;
            let blue = bytes[px];
            let green = bytes[px + 1];
            let red = bytes[px + 2];
            let alpha = if pixel_bytes == 4 { bytes[px + 3] } else { 255 };
            rgba.extend_from_slice(&[red, green, blue, alpha]);
        }
    }
    Some((width as u32, height, rgba))
}

/// Convert a non-native clipboard image (such as uncompressed 24/32-bit BMP) into an RGBA PNG.
pub fn convert_to_png(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(bytes.to_vec());
    }
    let (width, height, rgba) = decode_uncompressed_bmp(bytes)?;
    rgba_to_png(width, height, rgba)
}

/// Pick the highest-priority image MIME type from a clipboard targets list.
pub fn preferred_image_type(types: &[String]) -> Option<String> {
    let normalized: Vec<(String, String)> = types
        .iter()
        .map(|entry| entry.trim())
        .filter(|entry| !entry.is_empty())
        .map(|entry| (entry.to_string(), base_mime_type(entry)))
        .collect();
    for preferred in SUPPORTED_IMAGE_MIME_TYPES {
        if let Some((raw, _)) = normalized.iter().find(|(_, base)| base == preferred) {
            return Some(raw.clone());
        }
    }
    normalized
        .iter()
        .find(|(_, base)| base.starts_with("image/"))
        .map(|(raw, _)| raw.clone())
}

fn split_lines(bytes: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(bytes)
        .split('\n')
        .map(|line| line.trim_end_matches('\r').trim().to_string())
        .filter(|line| !line.is_empty())
        .collect()
}

fn via_wl_paste(run: &mut RunTool<'_>) -> ImageRead {
    let Some(list) = run("wl-paste", &["--list-types"]) else {
        return ImageRead::Failed;
    };
    let Some(selected) = preferred_image_type(&split_lines(&list)) else {
        return ImageRead::NoImage;
    };
    match run("wl-paste", &["--type", &selected, "--no-newline"]) {
        None => ImageRead::Failed,
        Some(data) if data.is_empty() => ImageRead::NoImage,
        Some(bytes) => ImageRead::Image {
            bytes,
            mime_type: base_mime_type(&selected),
        },
    }
}

fn via_xclip(run: &mut RunTool<'_>) -> ImageRead {
    let targets = run("xclip", &["-selection", "clipboard", "-t", "TARGETS", "-o"]);
    let preferred = preferred_image_type(&targets.as_deref().map_or_else(Vec::new, split_lines));
    if targets.is_some() && preferred.is_none() {
        return ImageRead::NoImage;
    }
    let mut tries: Vec<String> = preferred.into_iter().collect();
    for candidate in SUPPORTED_IMAGE_MIME_TYPES {
        if !tries.iter().any(|existing| existing == candidate) {
            tries.push(candidate.to_string());
        }
    }
    for mime_type in tries {
        let args = ["-selection", "clipboard", "-t", &mime_type, "-o"];
        if let Some(bytes) = run("xclip", &args).filter(|data| !data.is_empty()) {
            return ImageRead::Image {
                bytes,
                mime_type: base_mime_type(&mime_type),
            };
        }
    }
    ImageRead::Failed
}

/// PowerShell script saving the Windows clipboard image to `win_path` as a PNG.
pub fn powershell_script(win_path: &str) -> String {
    let quoted = win_path.replace('\'', "''");
    let save_branch = concat!(
        "if ($img) { $img.Save($path, [System.Drawing.Imaging.ImageFormat]::Png); ",
        "Write-Output 'ok' } else { Write-Output 'empty' }"
    );
    [
        "Add-Type -AssemblyName System.Windows.Forms".to_string(),
        "Add-Type -AssemblyName System.Drawing".to_string(),
        format!("$path = '{quoted}'"),
        "$img = [System.Windows.Forms.Clipboard]::GetImage()".to_string(),
        save_branch.to_string(),
    ]
    .join("; ")
}

fn via_powershell(run: &mut RunTool<'_>, temp_file: &std::path::Path) -> Option<ImageRead> {
    let image = powershell_image(run, temp_file);
    let _ = std::fs::remove_file(temp_file);
    image
}

fn powershell_image(run: &mut RunTool<'_>, temp_file: &std::path::Path) -> Option<ImageRead> {
    let win_raw = run("wslpath", &["-w", &temp_file.to_string_lossy()])?;
    let win_path = String::from_utf8_lossy(&win_raw).trim().to_string();
    if win_path.is_empty() {
        return None;
    }
    let script = powershell_script(&win_path);
    let output = run("powershell.exe", &["-NoProfile", "-Command", &script])?;
    if String::from_utf8_lossy(&output).trim() != "ok" {
        return None;
    }
    let bytes = std::fs::read(temp_file)
        .ok()
        .filter(|data| !data.is_empty())?;
    Some(ImageRead::Image {
        bytes,
        mime_type: "image/png".to_string(),
    })
}

/// Injected readers for [`read_clipboard_image`].
pub struct ImageSources<'a, 'b> {
    pub platform: &'a str,
    pub var: &'a dyn Fn(&str) -> Option<String>,
    pub proc_version: Option<&'a str>,
    pub run: &'a mut RunTool<'b>,
    pub native: &'a mut dyn FnMut() -> ImageRead,
    pub temp_file: &'a dyn Fn() -> std::path::PathBuf,
}

fn read_linux_clipboard(
    var: &dyn Fn(&str) -> Option<String>,
    proc_version: Option<&str>,
    run: &mut RunTool<'_>,
    native: &mut dyn FnMut() -> ImageRead,
    temp_file: &dyn Fn() -> std::path::PathBuf,
) -> ImageRead {
    let wsl = is_wsl(var, proc_version);
    let mut image = if is_wayland_session(var) || wsl {
        via_wl_paste(run)
    } else {
        ImageRead::Failed
    };
    if image == ImageRead::Failed {
        image = via_xclip(run);
    }
    if wsl && !matches!(image, ImageRead::Image { .. }) {
        image = via_powershell(run, &temp_file()).unwrap_or(image);
    }
    if image == ImageRead::Failed {
        native()
    } else {
        image
    }
}

fn normalize_image_read(image: ImageRead) -> ImageRead {
    let ImageRead::Image { bytes, mime_type } = image else {
        return image;
    };
    if is_supported_image_mime_type(&mime_type) {
        return ImageRead::Image { bytes, mime_type };
    }
    match convert_to_png(&bytes) {
        Some(png) => ImageRead::Image {
            bytes: png,
            mime_type: "image/png".to_string(),
        },
        None => ImageRead::NoImage,
    }
}

/// Read an image from the clipboard, converting non-native formats to PNG when possible.
pub fn read_clipboard_image(sources: ImageSources<'_, '_>) -> ImageRead {
    let ImageSources {
        platform,
        var,
        proc_version,
        run,
        native,
        temp_file,
    } = sources;
    if var("TERMUX_VERSION").is_some_and(|val| !val.is_empty()) {
        return ImageRead::NoImage;
    }
    let image = if platform == "linux" {
        read_linux_clipboard(var, proc_version, run, native, temp_file)
    } else {
        native()
    };
    normalize_image_read(image)
}
