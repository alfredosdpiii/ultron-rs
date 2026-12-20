//! Pure-Rust image dimension parsing, PNG/BMP decoding, RGBA resizing, and PNG encoding.

const PNG_SIG: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

fn read_u16_be(bytes: &[u8], at: usize) -> Option<u16> {
    let slice = bytes.get(at..at + 2)?;
    Some(u16::from_be_bytes([slice[0], slice[1]]))
}

fn read_u16_le(bytes: &[u8], at: usize) -> Option<u16> {
    let slice = bytes.get(at..at + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_be(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at + 4)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u24_le(bytes: &[u8], at: usize) -> u32 {
    u32::from(bytes[at]) | (u32::from(bytes[at + 1]) << 8) | (u32::from(bytes[at + 2]) << 16)
}

fn read_u32_le(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_i32_le(bytes: &[u8], at: usize) -> Option<i32> {
    let slice = bytes.get(at..at + 4)?;
    Some(i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Parses `(width, height)` from image headers without full pixel decoding.
pub fn dimensions(bytes: &[u8], mime: &str) -> Option<(u32, u32)> {
    match mime {
        "image/png" => png_dimensions(bytes),
        "image/jpeg" => jpeg_dimensions(bytes),
        "image/gif" => gif_dimensions(bytes),
        "image/webp" => webp_dimensions(bytes),
        "image/bmp" => bmp_dimensions(bytes),
        _ => None,
    }
}

fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.get(..8) != Some(&PNG_SIG) || bytes.get(12..16) != Some(b"IHDR") {
        return None;
    }
    let width = read_u32_be(bytes, 16)?;
    let height = read_u32_be(bytes, 20)?;
    (width > 0 && height > 0).then_some((width, height))
}

fn gif_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.get(..6) != Some(b"GIF87a") && bytes.get(..6) != Some(b"GIF89a") {
        return None;
    }
    let width = u32::from(read_u16_le(bytes, 6)?);
    let height = u32::from(read_u16_le(bytes, 8)?);
    (width > 0 && height > 0).then_some((width, height))
}

fn is_jpeg_sof(marker: u8) -> bool {
    matches!(
        marker,
        0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf
    )
}

fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.get(..2) != Some(&[0xff, 0xd8]) {
        return None;
    }
    let mut pos = 2;
    while pos + 1 < bytes.len() {
        if bytes[pos] != 0xff {
            pos += 1;
            continue;
        }
        while pos < bytes.len() && bytes[pos] == 0xff {
            pos += 1;
        }
        let marker = *bytes.get(pos)?;
        pos += 1;
        if marker == 0xd9 || marker == 0xda {
            break;
        }
        if marker == 0x00 || marker == 0x01 || (0xd0..=0xd8).contains(&marker) {
            continue;
        }
        let seg_len = usize::from(read_u16_be(bytes, pos)?);
        if seg_len < 2 || pos + seg_len > bytes.len() {
            return None;
        }
        if is_jpeg_sof(marker) {
            let height = u32::from(read_u16_be(bytes, pos + 3)?);
            let width = u32::from(read_u16_be(bytes, pos + 5)?);
            return (width > 0 && height > 0).then_some((width, height));
        }
        pos += seg_len;
    }
    None
}

fn webp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.get(..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WEBP") {
        return None;
    }
    match bytes.get(12..16)? {
        b"VP8 " => {
            if bytes.get(23..26) != Some(&[0x9d, 0x01, 0x2a]) {
                return None;
            }
            let width = u32::from(read_u16_le(bytes, 26)? & 0x3fff);
            let height = u32::from(read_u16_le(bytes, 28)? & 0x3fff);
            (width > 0 && height > 0).then_some((width, height))
        }
        b"VP8L" => {
            if bytes.get(20) != Some(&0x2f) {
                return None;
            }
            let packed = read_u32_le(bytes, 21)?;
            let width = (packed & 0x3fff) + 1;
            let height = ((packed >> 14) & 0x3fff) + 1;
            Some((width, height))
        }
        b"VP8X" => {
            let slice = bytes.get(24..30)?;
            let width = 1 + read_u24_le(slice, 0);
            let height = 1 + read_u24_le(slice, 3);
            Some((width, height))
        }
        _ => None,
    }
}

fn bmp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.get(..2) != Some(b"BM") {
        return None;
    }
    let dib = read_u32_le(bytes, 14)?;
    if dib == 12 {
        let width = u32::from(read_u16_le(bytes, 18)?);
        let height = u32::from(read_u16_le(bytes, 20)?);
        return (width > 0 && height > 0).then_some((width, height));
    }
    if dib >= 40 {
        let width = read_i32_le(bytes, 18)?.unsigned_abs();
        let height = read_i32_le(bytes, 22)?.unsigned_abs();
        return (width > 0 && height > 0).then_some((width, height));
    }
    None
}

/// Decodes an uncompressed 24-bit or 32-bit BMP into RGBA pixels.
pub fn decode_bmp(bytes: &[u8]) -> Option<RgbaImage> {
    if bytes.get(..2) != Some(b"BM") {
        return None;
    }
    let pixel_offset = read_u32_le(bytes, 10)? as usize;
    let dib = read_u32_le(bytes, 14)?;
    if dib < 40 {
        return None;
    }
    let raw_w = read_i32_le(bytes, 18)?;
    let raw_h = read_i32_le(bytes, 22)?;
    let bits = read_u16_le(bytes, 28)?;
    let compression = read_u32_le(bytes, 30)?;
    if raw_w <= 0 || raw_h == 0 || compression != 0 || !matches!(bits, 24 | 32) {
        return None;
    }
    let width = raw_w as u32;
    let height = raw_h.unsigned_abs();
    let top_down = raw_h < 0;
    let bpp = usize::from(bits / 8);
    let row_stride = (width as usize * bpp).div_ceil(4) * 4;
    let required = pixel_offset.checked_add(row_stride.checked_mul(height as usize)?)?;
    if bytes.len() < required {
        return None;
    }

    let mut pixels = vec![0u8; (width as usize) * (height as usize) * 4];
    for row in 0..height as usize {
        let src_row = if top_down { row } else { height as usize - 1 - row };
        let src_base = pixel_offset + src_row * row_stride;
        let dst_base = row * (width as usize) * 4;
        for col in 0..width as usize {
            let src = src_base + col * bpp;
            let dst = dst_base + col * 4;
            pixels[dst] = bytes[src + 2];
            pixels[dst + 1] = bytes[src + 1];
            pixels[dst + 2] = bytes[src];
            pixels[dst + 3] = if bpp == 4 { bytes[src + 3] } else { 255 };
        }
    }
    Some(RgbaImage {
        width,
        height,
        pixels,
    })
}

/// Decodes a static 8-bit PNG into RGBA pixels; returns `None` on truncated or unsupported PNGs.
pub fn decode_png(bytes: &[u8]) -> Option<RgbaImage> {
    if bytes.get(..8) != Some(&PNG_SIG) {
        return None;
    }
    let mut offset = 8usize;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut color_type = 0u8;
    let mut palette: Vec<u8> = Vec::new();
    let mut idat: Vec<u8> = Vec::new();
    let mut saw_iend = false;

    while offset + 12 <= bytes.len() {
        let length = read_u32_be(bytes, offset)? as usize;
        let kind = bytes.get(offset + 4..offset + 8)?;
        let data_start = offset + 8;
        let data_end = data_start.checked_add(length)?;
        let chunk_end = data_end.checked_add(4)?;
        if chunk_end > bytes.len() {
            return None;
        }
        let data = &bytes[data_start..data_end];
        match kind {
            b"IHDR" => {
                if data.len() != 13 {
                    return None;
                }
                width = read_u32_be(data, 0)?;
                height = read_u32_be(data, 4)?;
                let bit_depth = data[8];
                color_type = data[9];
                let interlace = data[12];
                if width == 0 || height == 0 || bit_depth != 8 || interlace != 0 {
                    return None;
                }
            }
            b"PLTE" => palette.extend_from_slice(data),
            b"IDAT" => idat.extend_from_slice(data),
            b"IEND" => {
                saw_iend = true;
                break;
            }
            _ => {}
        }
        offset = chunk_end;
    }

    if !saw_iend || width == 0 || height == 0 || idat.is_empty() {
        return None;
    }
    let channels: usize = match color_type {
        0 => 1,
        2 => 3,
        3 => 1,
        4 => 2,
        6 => 4,
        _ => return None,
    };
    let raw = inflate_zlib(&idat)?;
    let row_bytes = (width as usize).checked_mul(channels)?;
    let expected = (row_bytes + 1).checked_mul(height as usize)?;
    if raw.len() < expected {
        return None;
    }
    let unfiltered = unfilter_scanlines(&raw, height as usize, row_bytes, channels)?;
    let pixels = expand_to_rgba(&unfiltered, width as usize, height as usize, color_type, &palette)?;
    Some(RgbaImage {
        width,
        height,
        pixels,
    })
}

fn paeth(left: u8, up: u8, up_left: u8) -> u8 {
    let a = i32::from(left);
    let b = i32::from(up);
    let c = i32::from(up_left);
    let pred = a + b - c;
    let pa = (pred - a).abs();
    let pb = (pred - b).abs();
    let pc = (pred - c).abs();
    if pa <= pb && pa <= pc {
        left
    } else if pb <= pc {
        up
    } else {
        up_left
    }
}

fn unfilter_scanlines(raw: &[u8], height: usize, row_bytes: usize, bpp: usize) -> Option<Vec<u8>> {
    let mut out = vec![0u8; height * row_bytes];
    for row in 0..height {
        let filter = raw[row * (row_bytes + 1)];
        let src = &raw[row * (row_bytes + 1) + 1..row * (row_bytes + 1) + 1 + row_bytes];
        let dst_start = row * row_bytes;
        for col in 0..row_bytes {
            let left = if col >= bpp { out[dst_start + col - bpp] } else { 0 };
            let up = if row > 0 { out[dst_start - row_bytes + col] } else { 0 };
            let up_left = if row > 0 && col >= bpp {
                out[dst_start - row_bytes + col - bpp]
            } else {
                0
            };
            out[dst_start + col] = match filter {
                0 => src[col],
                1 => src[col].wrapping_add(left),
                2 => src[col].wrapping_add(up),
                3 => src[col].wrapping_add(((u16::from(left) + u16::from(up)) / 2) as u8),
                4 => src[col].wrapping_add(paeth(left, up, up_left)),
                _ => return None,
            };
        }
    }
    Some(out)
}

fn expand_to_rgba(
    data: &[u8],
    width: usize,
    height: usize,
    color_type: u8,
    palette: &[u8],
) -> Option<Vec<u8>> {
    let count = width.checked_mul(height)?;
    let mut pixels = Vec::with_capacity(count * 4);
    match color_type {
        0 => {
            for &gray in &data[..count] {
                pixels.extend_from_slice(&[gray, gray, gray, 255]);
            }
        }
        2 => {
            for rgb in data[..count * 3].as_chunks::<3>().0 {
                pixels.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
        }
        3 => {
            for &idx in &data[..count] {
                let base = usize::from(idx) * 3;
                let rgb = palette.get(base..base + 3)?;
                pixels.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
        }
        4 => {
            for ga in data[..count * 2].as_chunks::<2>().0 {
                pixels.extend_from_slice(&[ga[0], ga[0], ga[0], ga[1]]);
            }
        }
        6 => pixels.extend_from_slice(&data[..count * 4]),
        _ => return None,
    }
    Some(pixels)
}

/// Bilinear RGBA resize to `(dst_w, dst_h)`.
pub fn resize_rgba(image: &RgbaImage, dst_w: u32, dst_h: u32) -> RgbaImage {
    let (src_w, src_h) = (image.width as usize, image.height as usize);
    let (out_w, out_h) = (dst_w.max(1) as usize, dst_h.max(1) as usize);
    let mut pixels = vec![0u8; out_w * out_h * 4];

    for dst_y in 0..out_h {
        let src_yf = (dst_y as f64 + 0.5) * (src_h as f64 / out_h as f64) - 0.5;
        let y0 = src_yf.floor().clamp(0.0, (src_h - 1) as f64) as usize;
        let y1 = (y0 + 1).min(src_h - 1);
        let fy = (src_yf - y0 as f64).clamp(0.0, 1.0);

        for dst_x in 0..out_w {
            let src_xf = (dst_x as f64 + 0.5) * (src_w as f64 / out_w as f64) - 0.5;
            let x0 = src_xf.floor().clamp(0.0, (src_w - 1) as f64) as usize;
            let x1 = (x0 + 1).min(src_w - 1);
            let fx = (src_xf - x0 as f64).clamp(0.0, 1.0);

            let dst = (dst_y * out_w + dst_x) * 4;
            let p00 = (y0 * src_w + x0) * 4;
            let p10 = (y0 * src_w + x1) * 4;
            let p01 = (y1 * src_w + x0) * 4;
            let p11 = (y1 * src_w + x1) * 4;
            for ch in 0..4 {
                let top = f64::from(image.pixels[p00 + ch]) * (1.0 - fx)
                    + f64::from(image.pixels[p10 + ch]) * fx;
                let bot = f64::from(image.pixels[p01 + ch]) * (1.0 - fx)
                    + f64::from(image.pixels[p11 + ch]) * fx;
                let blended = top * (1.0 - fy) + bot * fy;
                pixels[dst + ch] = blended.round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    RgbaImage {
        width: out_w as u32,
        height: out_h as u32,
        pixels,
    }
}

/// Encodes an RGBA image as a valid PNG using stored zlib blocks.
pub fn encode_png(image: &RgbaImage) -> Vec<u8> {
    let row_bytes = (image.width as usize) * 4;
    let mut raw = Vec::with_capacity((image.height as usize) * (row_bytes + 1));
    for row in 0..image.height as usize {
        raw.push(0);
        let start = row * row_bytes;
        raw.extend_from_slice(&image.pixels[start..start + row_bytes]);
    }
    let zlib = encode_zlib_stored(&raw);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&image.width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&image.height.to_be_bytes());
    ihdr[8] = 8;
    ihdr[9] = 6;

    let mut out = Vec::with_capacity(68 + zlib.len());
    out.extend_from_slice(&PNG_SIG);
    write_png_chunk(&mut out, *b"IHDR", &ihdr);
    write_png_chunk(&mut out, *b"IDAT", &zlib);
    write_png_chunk(&mut out, *b"IEND", &[]);
    out
}

fn write_png_chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    let crc = crc32_ieee(&kind, data);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn crc32_ieee(kind: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in kind.iter().chain(data.iter()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65_521;
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for &byte in data {
        s1 = (s1 + u32::from(byte)) % MOD_ADLER;
        s2 = (s2 + s1) % MOD_ADLER;
    }
    (s2 << 16) | s1
}

fn encode_zlib_stored(raw: &[u8]) -> Vec<u8> {
    const MAX_BLOCK: usize = 65_535;
    let blocks = raw.len().div_ceil(MAX_BLOCK).max(1);
    let mut out = Vec::with_capacity(2 + raw.len() + blocks * 5 + 4);
    out.push(0x78);
    out.push(0x01);

    let mut offset = 0;
    loop {
        let remaining = raw.len() - offset;
        let len = remaining.min(MAX_BLOCK);
        let is_final = offset + len >= raw.len();
        out.push(u8::from(is_final));
        let len_u16 = len as u16;
        out.extend_from_slice(&len_u16.to_le_bytes());
        out.extend_from_slice(&(!len_u16).to_le_bytes());
        out.extend_from_slice(&raw[offset..offset + len]);
        offset += len;
        if is_final {
            break;
        }
    }
    out.extend_from_slice(&adler32(raw).to_be_bytes());
    out
}

// --- Pure-Rust RFC 1951 inflate over zlib stream ---

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u32,
    bits: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            buf: 0,
            bits: 0,
        }
    }

    fn read_bits(&mut self, count: u32) -> Option<u32> {
        while self.bits < count {
            let next = *self.data.get(self.pos)?;
            self.pos += 1;
            self.buf |= u32::from(next) << self.bits;
            self.bits += 8;
        }
        let val = self.buf & ((1u32 << count) - 1);
        self.buf >>= count;
        self.bits -= count;
        Some(val)
    }

    fn align_byte(&mut self) {
        let drop_bits = self.bits & 7;
        self.buf >>= drop_bits;
        self.bits -= drop_bits;
    }

    fn read_aligned_u16(&mut self) -> Option<u16> {
        self.align_byte();
        let lo = self.read_bits(8)? as u16;
        let hi = self.read_bits(8)? as u16;
        Some(lo | (hi << 8))
    }
}

struct Huffman {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Huffman {
    fn from_lengths(lengths: &[u8]) -> Option<Self> {
        let mut counts = [0u16; 16];
        for &len in lengths {
            if len >= 16 {
                return None;
            }
            if len > 0 {
                counts[usize::from(len)] += 1;
            }
        }
        let mut offsets = [0u16; 16];
        let mut total = 0u16;
        for bits in 1..16 {
            offsets[bits] = total;
            total = total.checked_add(counts[bits])?;
        }
        let mut symbols = vec![0u16; usize::from(total)];
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let idx = usize::from(offsets[usize::from(len)]);
                offsets[usize::from(len)] += 1;
                symbols[idx] = sym as u16;
            }
        }
        Some(Self { counts, symbols })
    }

    fn decode(&self, reader: &mut BitReader<'_>) -> Option<u16> {
        let mut code = 0i32;
        let mut first = 0i32;
        let mut index = 0i32;
        for bits in 1..16 {
            code |= reader.read_bits(1)? as i32;
            let count = i32::from(self.counts[bits]);
            if code - count < first {
                return self.symbols.get((index + (code - first)) as usize).copied();
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        None
    }
}

/// RFC 1951 length code (0..29 -> symbols 257..285) base length and extra bit count.
fn length_spec(index: usize) -> Option<(usize, u32)> {
    if index >= 29 {
        return None;
    }
    if index == 28 {
        return Some((258, 0));
    }
    let mut base = 3usize;
    for step in 0..index {
        let extra = step.saturating_sub(4) / 4;
        base += 1usize << extra;
    }
    let extra = (index.saturating_sub(4) / 4) as u32;
    Some((base, extra))
}

/// RFC 1951 distance code (0..30) base distance and extra bit count.
fn distance_spec(index: usize) -> Option<(usize, u32)> {
    if index >= 30 {
        return None;
    }
    let mut base = 1usize;
    for step in 0..index {
        let extra = step.saturating_sub(2) / 2;
        base += 1usize << extra;
    }
    let extra = (index.saturating_sub(2) / 2) as u32;
    Some((base, extra))
}

/// RFC 1951 zigzag code-length symbol order (19 entries).
fn code_length_symbol(slot: usize) -> usize {
    match slot {
        0 => 16,
        1 => 17,
        2 => 18,
        3 => 0,
        _ => {
            let step = (slot - 4) / 2;
            if (slot - 4).is_multiple_of(2) {
                8 + step
            } else {
                7 - step
            }
        }
    }
}

fn fixed_trees() -> Option<(Huffman, Huffman)> {
    let mut lit = [0u8; 288];
    lit[0..144].fill(8);
    lit[144..256].fill(9);
    lit[256..280].fill(7);
    lit[280..288].fill(8);
    let dist = [5u8; 32];
    Some((Huffman::from_lengths(&lit)?, Huffman::from_lengths(&dist)?))
}

fn read_dynamic_trees(reader: &mut BitReader<'_>) -> Option<(Huffman, Huffman)> {
    let hlit = reader.read_bits(5)? as usize + 257;
    let hdist = reader.read_bits(5)? as usize + 1;
    let hclen = reader.read_bits(4)? as usize + 4;

    let mut cl_lengths = [0u8; 19];
    for idx in 0..hclen {
        cl_lengths[code_length_symbol(idx)] = reader.read_bits(3)? as u8;
    }
    let cl_tree = Huffman::from_lengths(&cl_lengths)?;

    let total = hlit + hdist;
    let mut lengths = Vec::with_capacity(total);
    while lengths.len() < total {
        let sym = cl_tree.decode(reader)?;
        match sym {
            0..=15 => lengths.push(sym as u8),
            16 => {
                let prev = *lengths.last()?;
                let repeat = reader.read_bits(2)? as usize + 3;
                lengths.resize(lengths.len() + repeat, prev);
            }
            17 => {
                let repeat = reader.read_bits(3)? as usize + 3;
                lengths.resize(lengths.len() + repeat, 0);
            }
            18 => {
                let repeat = reader.read_bits(7)? as usize + 11;
                lengths.resize(lengths.len() + repeat, 0);
            }
            _ => return None,
        }
    }
    if lengths.len() != total {
        return None;
    }
    Some((
        Huffman::from_lengths(&lengths[..hlit])?,
        Huffman::from_lengths(&lengths[hlit..])?,
    ))
}

fn decode_huffman_block(
    reader: &mut BitReader<'_>,
    lit_tree: &Huffman,
    dist_tree: &Huffman,
    out: &mut Vec<u8>,
) -> Option<()> {
    loop {
        let sym = lit_tree.decode(reader)?;
        if sym < 256 {
            out.push(sym as u8);
            continue;
        }
        if sym == 256 {
            return Some(());
        }
        let (base_len, extra_bits) = length_spec(usize::from(sym - 257))?;
        let match_len = base_len + reader.read_bits(extra_bits)? as usize;

        let dist_sym = usize::from(dist_tree.decode(reader)?);
        let (base_dist, dist_bits) = distance_spec(dist_sym)?;
        let distance = base_dist + reader.read_bits(dist_bits)? as usize;
        if distance == 0 || distance > out.len() {
            return None;
        }
        for _ in 0..match_len {
            let byte = out[out.len() - distance];
            out.push(byte);
        }
    }
}

fn read_stored_block(reader: &mut BitReader<'_>, out: &mut Vec<u8>) -> Option<()> {
    let len = reader.read_aligned_u16()?;
    let nlen = reader.read_aligned_u16()?;
    if len != !nlen {
        return None;
    }
    for _ in 0..len {
        out.push(reader.read_bits(8)? as u8);
    }
    Some(())
}

/// Decompresses a raw RFC 1951 deflate stream (stored, fixed Huffman, and dynamic Huffman blocks).
pub fn inflate_raw(data: &[u8]) -> Option<Vec<u8>> {
    let mut reader = BitReader::new(data);
    let mut out = Vec::new();

    loop {
        let bfinal = reader.read_bits(1)?;
        match reader.read_bits(2)? {
            0 => read_stored_block(&mut reader, &mut out)?,
            1 => {
                let (lit, dist) = fixed_trees()?;
                decode_huffman_block(&mut reader, &lit, &dist, &mut out)?;
            }
            2 => {
                let (lit, dist) = read_dynamic_trees(&mut reader)?;
                decode_huffman_block(&mut reader, &lit, &dist, &mut out)?;
            }
            _ => return None,
        }
        if bfinal == 1 {
            break;
        }
    }
    Some(out)
}

fn inflate_zlib(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 6 {
        return None;
    }
    let cmf = data[0];
    let flg = data[1];
    if (cmf & 0x0f) != 8 || ((u16::from(cmf) * 256 + u16::from(flg)) % 31) != 0 {
        return None;
    }
    let start = if (flg & 0x20) != 0 { 6 } else { 2 };
    inflate_raw(data.get(start..)?)
}
