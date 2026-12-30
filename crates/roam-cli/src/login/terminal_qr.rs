//! Deterministic ISO/IEC 18004 Level-M byte-mode QR encoder, ANSI 256-color half-block
//! terminal renderer (matching upstream `terminal-qr.ts`), and pure-Rust QR decoder/verifier.

use std::fmt;

pub const QR_QUIET_ZONE: usize = 4;
pub const QR_ANSI_DARK: u8 = 16;
pub const QR_ANSI_LIGHT: u8 = 231;
pub const QR_UPPER_HALF: char = '\u{2580}';

const MAX_QR_VERSION: usize = 40;

const ECC_PER_BLOCK: [usize; 41] = [
    0, 10, 16, 26, 18, 24, 16, 18, 22, 22, 26, 30, 22, 22, 24, 24, 28, 28, 26, 26, 26, 26, 28, 28, 28, 28, 28, 28, 28,
    28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28,
];

const BLOCKS: [usize; 41] = [
    0, 1, 1, 1, 2, 2, 4, 4, 4, 5, 5, 5, 8, 9, 9, 10, 10, 11, 13, 14, 16, 17, 17, 18, 20, 21, 23, 25, 26, 28, 29, 31,
    33, 35, 37, 38, 40, 43, 45, 47, 49,
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QrError {
    PayloadTooLarge(usize),
    InvalidGrid(String),
    InvalidFormat(String),
    ReedSolomonMismatch,
    InvalidPayload(String),
}

impl fmt::Display for QrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PayloadTooLarge(len) => write!(f, "QR payload too large ({len} bytes, max 2331)"),
            Self::InvalidGrid(msg) => write!(f, "invalid QR grid: {msg}"),
            Self::InvalidFormat(msg) => write!(f, "invalid QR format: {msg}"),
            Self::ReedSolomonMismatch => f.write_str("QR Reed-Solomon error-correction check failed"),
            Self::InvalidPayload(msg) => write!(f, "invalid QR payload: {msg}"),
        }
    }
}

impl std::error::Error for QrError {}

struct QrCanvas {
    size: usize,
    modules: Vec<Vec<bool>>,
    reserved: Vec<Vec<bool>>,
}

impl QrCanvas {
    fn new(size: usize) -> Self {
        Self {
            size,
            modules: vec![vec![false; size]; size],
            reserved: vec![vec![false; size]; size],
        }
    }

    fn set_function(&mut self, x: usize, y: usize, dark: bool) {
        if let Some(row) = self.modules.get_mut(y)
            && let Some(cell) = row.get_mut(x)
        {
            *cell = dark;
        }
        if let Some(row) = self.reserved.get_mut(y)
            && let Some(cell) = row.get_mut(x)
        {
            *cell = true;
        }
    }
}

struct BlockLayout {
    blocks: usize,
    ecc: usize,
    raw: usize,
    short_blocks: usize,
    short_data_len: usize,
}

impl BlockLayout {
    fn for_version(version: usize) -> Self {
        let blocks = BLOCKS[version];
        let ecc = ECC_PER_BLOCK[version];
        let raw = raw_module_count(version) / 8;
        let short_blocks = blocks - (raw % blocks);
        let short_data_len = raw / blocks - ecc;
        Self {
            blocks,
            ecc,
            raw,
            short_blocks,
            short_data_len,
        }
    }
}

/// Encodes `text` as an ISO/IEC 18004 Level-M byte-mode QR module matrix (no quiet zone).
pub fn encode_qr_modules(text: &str) -> Result<Vec<Vec<bool>>, QrError> {
    let bytes = text.as_bytes();
    let version = find_version(bytes.len()).ok_or(QrError::PayloadTooLarge(bytes.len()))?;
    let mut canvas = QrCanvas::new(version * 4 + 17);
    draw_patterns(version, &mut canvas);
    let codewords = interleave_blocks(version, &encode_data_codewords(version, bytes));
    draw_data_codewords(&codewords, &mut canvas);

    let best_mask = choose_best_mask(&mut canvas);
    apply_mask(best_mask, &mut canvas);
    draw_format_bits(best_mask, &mut canvas);
    Ok(canvas.modules)
}

/// Renders `text` as ANSI 256-color half-block terminal QR lines, or `Ok(None)` if `columns` is too narrow.
pub fn render_terminal_qr(text: &str, columns: usize) -> Result<Option<Vec<String>>, QrError> {
    let modules = encode_qr_modules(text)?;
    let size = modules.len() + 2 * QR_QUIET_ZONE;
    if size > columns {
        return Ok(None);
    }
    let mut lines = Vec::with_capacity(size.div_ceil(2));
    let mut y = 0;
    while y < size {
        lines.push(render_qr_pair_row(&modules, size, y));
        y += 2;
    }
    Ok(Some(lines))
}

fn render_qr_pair_row(modules: &[Vec<bool>], size: usize, y: usize) -> String {
    let mut line = String::with_capacity(size * 24 + 4);
    for x in 0..size {
        let top = ansi_color_at(modules, x, y);
        let bottom = ansi_color_at(modules, x, y + 1);
        use std::fmt::Write as _;
        let _ = write!(&mut line, "\x1b[38;5;{top};48;5;{bottom}m{QR_UPPER_HALF}");
    }
    line.push_str("\x1b[0m");
    line
}

fn ansi_color_at(modules: &[Vec<bool>], x: usize, y: usize) -> u8 {
    if x < QR_QUIET_ZONE || y < QR_QUIET_ZONE {
        return QR_ANSI_LIGHT;
    }
    let dark = modules
        .get(y - QR_QUIET_ZONE)
        .and_then(|r| r.get(x - QR_QUIET_ZONE))
        .copied()
        .unwrap_or(false);
    if dark { QR_ANSI_DARK } else { QR_ANSI_LIGHT }
}

/// Decodes and verifies a terminal QR rendered by `render_terminal_qr`, returning the exact UTF-8 payload.
pub fn decode_terminal_qr(lines: &[String]) -> Result<String, QrError> {
    let full_grid = parse_ansi_half_block_grid(lines)?;
    let modules = strip_quiet_zone(&full_grid)?;
    decode_qr_modules(&modules)
}

/// Decodes and verifies a raw QR module matrix (Level M, byte mode), checking format bits and Reed-Solomon ECC.
pub fn decode_qr_modules(modules: &[Vec<bool>]) -> Result<String, QrError> {
    let size = modules.len();
    if size < 21 || (size - 17) % 4 != 0 {
        return Err(QrError::InvalidGrid(format!("invalid QR dimension {size}")));
    }
    let version = (size - 17) / 4;
    if version == 0 || version > MAX_QR_VERSION {
        return Err(QrError::InvalidGrid(format!("unsupported QR version {version}")));
    }
    verify_finder_patterns(modules)?;
    let mask = read_and_verify_format(modules)?;

    let mut canvas = QrCanvas::new(size);
    draw_patterns(version, &mut canvas);
    let unmasked = unmask_modules(modules, &canvas.reserved, mask);
    let interleaved = read_data_codewords(version, &unmasked, &canvas.reserved);
    let data_codewords = deinterleave_and_verify_rs(version, &interleaved)?;
    decode_byte_mode_payload(version, &data_codewords)
}

fn unmask_modules(modules: &[Vec<bool>], reserved: &[Vec<bool>], mask: usize) -> Vec<Vec<bool>> {
    let mut out = modules.to_vec();
    for (y, row) in out.iter_mut().enumerate() {
        for (x, cell) in row.iter_mut().enumerate() {
            if !reserved[y][x] && mask_predicate(mask, x, y) {
                *cell = !*cell;
            }
        }
    }
    out
}

fn find_version(byte_len: usize) -> Option<usize> {
    (1..=MAX_QR_VERSION).find(|&v| {
        let len_bits = if v < 10 { 8 } else { 16 };
        4 + len_bits + byte_len * 8 <= data_codeword_count(v) * 8
    })
}

fn raw_module_count(version: usize) -> usize {
    let mut modules = (16 * version + 128) * version + 64;
    if version >= 2 {
        let aligns = version / 7 + 2;
        modules -= (25 * aligns - 10) * aligns - 55;
        if version >= 7 {
            modules -= 36;
        }
    }
    modules
}

fn data_codeword_count(version: usize) -> usize {
    raw_module_count(version) / 8 - ECC_PER_BLOCK[version] * BLOCKS[version]
}

fn alignment_centers(version: usize, size: usize) -> Vec<usize> {
    if version == 1 {
        return Vec::new();
    }
    let count = version / 7 + 2;
    let step = ((version * 8 + count * 3 + 5) / (count * 4 - 4)) * 2;
    let mut centers = vec![6];
    let mut at = size - 7;
    while centers.len() < count {
        centers.insert(1, at);
        at = at.saturating_sub(step);
    }
    centers
}

fn draw_patterns(version: usize, canvas: &mut QrCanvas) {
    let size = canvas.size;
    for i in 0..size {
        canvas.set_function(6, i, i % 2 == 0);
        canvas.set_function(i, 6, i % 2 == 0);
    }
    for (cx, cy) in [(3isize, 3isize), (size as isize - 4, 3), (3, size as isize - 4)] {
        draw_finder(canvas, cx, cy);
    }
    draw_alignments(version, canvas);
    draw_format_bits(0, canvas);
    if version >= 7 {
        draw_version_bits(version, canvas);
    }
}

fn draw_finder(canvas: &mut QrCanvas, cx: isize, cy: isize) {
    let size = canvas.size as isize;
    for dy in -4..=4 {
        for dx in -4..=4 {
            let (x, y) = (cx + dx, cy + dy);
            if x >= 0 && x < size && y >= 0 && y < size {
                let ring = dx.abs().max(dy.abs());
                canvas.set_function(x as usize, y as usize, ring != 2 && ring != 4);
            }
        }
    }
}

fn draw_alignment_square(canvas: &mut QrCanvas, cx: usize, cy: usize) {
    for dy in -2isize..=2 {
        for dx in -2isize..=2 {
            let dark = dx.abs().max(dy.abs()) != 1;
            canvas.set_function((cx as isize + dx) as usize, (cy as isize + dy) as usize, dark);
        }
    }
}

fn draw_alignments(version: usize, canvas: &mut QrCanvas) {
    let centers = alignment_centers(version, canvas.size);
    let last = centers.len().saturating_sub(1);
    for (i, &cx) in centers.iter().enumerate() {
        for (j, &cy) in centers.iter().enumerate() {
            let corner = (i == 0 && j == 0) || (i == 0 && j == last) || (i == last && j == 0);
            if !corner {
                draw_alignment_square(canvas, cx, cy);
            }
        }
    }
}

fn draw_version_bits(version: usize, canvas: &mut QrCanvas) {
    let size = canvas.size;
    let mut rem = version as u32;
    for _ in 0..12 {
        rem = (rem << 1) ^ ((rem >> 11) * 0x1f25);
    }
    let bits = ((version as u32) << 12) | rem;
    for i in 0..18usize {
        let dark = ((bits >> i) & 1) == 1;
        canvas.set_function(size - 11 + (i % 3), i / 3, dark);
        canvas.set_function(i / 3, size - 11 + (i % 3), dark);
    }
}

fn format_bits_for_mask(mask: usize) -> u32 {
    let data = (mask as u32) & 0x7;
    let mut rem = data;
    for _ in 0..10 {
        rem = (rem << 1) ^ ((rem >> 9) * 0x537);
    }
    ((data << 10) | rem) ^ 0x5412
}

fn draw_format_bits(mask: usize, canvas: &mut QrCanvas) {
    let size = canvas.size;
    let bits = format_bits_for_mask(mask);
    let bit = |i: usize| ((bits >> i) & 1) == 1;
    for i in 0..=5 {
        canvas.set_function(8, i, bit(i));
    }
    canvas.set_function(8, 7, bit(6));
    canvas.set_function(8, 8, bit(7));
    canvas.set_function(7, 8, bit(8));
    for i in 9..15 {
        canvas.set_function(14 - i, 8, bit(i));
    }
    for i in 0..8 {
        canvas.set_function(size - 1 - i, 8, bit(i));
    }
    for i in 8..15 {
        canvas.set_function(8, size - 15 + i, bit(i));
    }
    canvas.set_function(8, size - 8, true);
}

fn encode_data_codewords(version: usize, bytes: &[u8]) -> Vec<u8> {
    let mut bits = Vec::new();
    push_bits(&mut bits, 0b0100, 4);
    push_bits(&mut bits, bytes.len(), if version < 10 { 8 } else { 16 });
    for &b in bytes {
        push_bits(&mut bits, usize::from(b), 8);
    }
    let room = data_codeword_count(version) * 8;
    let terminator_bits = 4.min(room.saturating_sub(bits.len()));
    push_bits(&mut bits, 0, terminator_bits);
    let align_bits = (8 - (bits.len() % 8)) % 8;
    push_bits(&mut bits, 0, align_bits);
    let mut pad: u8 = 0xec;
    while bits.len() < room {
        push_bits(&mut bits, usize::from(pad), 8);
        pad ^= 0xec ^ 0x11;
    }
    bits.chunks(8)
        .map(|chunk| chunk.iter().fold(0u8, |acc, &b| (acc << 1) | b))
        .collect()
}

fn push_bits(bits: &mut Vec<u8>, value: usize, len: usize) {
    for i in (0..len).rev() {
        bits.push(((value >> i) & 1) as u8);
    }
}

fn build_padded_blocks(layout: &BlockLayout, data: &[u8]) -> Vec<Vec<u8>> {
    let divisor = rs_divisor(layout.ecc);
    let mut all = Vec::with_capacity(layout.blocks);
    let mut offset = 0;
    for i in 0..layout.blocks {
        let end = offset + layout.short_data_len + usize::from(i >= layout.short_blocks);
        let mut entry = Vec::with_capacity(layout.short_data_len + 1 + layout.ecc);
        entry.extend_from_slice(&data[offset..end]);
        if i < layout.short_blocks {
            entry.push(0);
        }
        entry.extend_from_slice(&rs_remainder(&data[offset..end], &divisor));
        offset = end;
        all.push(entry);
    }
    all
}

fn interleave_blocks(version: usize, data: &[u8]) -> Vec<u8> {
    let layout = BlockLayout::for_version(version);
    let all = build_padded_blocks(&layout, data);
    let stride = all.first().map_or(0, Vec::len);
    let mut out = Vec::with_capacity(layout.raw);
    for col in 0..stride {
        for (j, block) in all.iter().enumerate() {
            if col != layout.short_data_len || j >= layout.short_blocks {
                out.push(block[col]);
            }
        }
    }
    out
}

fn rs_divisor(degree: usize) -> Vec<u8> {
    let mut poly = vec![0u8; degree];
    if let Some(last) = poly.last_mut() {
        *last = 1;
    }
    let mut root: u8 = 1;
    for _ in 0..degree {
        for j in 0..poly.len() {
            poly[j] = gf_mul(poly[j], root);
            if j + 1 < poly.len() {
                poly[j] ^= poly[j + 1];
            }
        }
        root = gf_mul(root, 2);
    }
    poly
}

fn rs_remainder(data: &[u8], divisor: &[u8]) -> Vec<u8> {
    let mut rem = vec![0u8; divisor.len()];
    for &byte in data {
        let factor = byte ^ rem.first().copied().unwrap_or(0);
        rem.rotate_left(1);
        if let Some(last) = rem.last_mut() {
            *last = 0;
        }
        for (r, &coeff) in rem.iter_mut().zip(divisor.iter()) {
            *r ^= gf_mul(coeff, factor);
        }
    }
    rem
}

fn gf_mul(x: u8, y: u8) -> u8 {
    let mut z: u16 = 0;
    let x16 = u16::from(x);
    for i in (0..8).rev() {
        z = (z << 1) ^ ((z >> 7) * 0x11d);
        z ^= u16::from((y >> i) & 1) * x16;
    }
    z as u8
}

fn zigzag_data_coords(size: usize, reserved: &[Vec<bool>]) -> Vec<(usize, usize)> {
    let mut coords = Vec::new();
    let mut right = size as isize - 1;
    while right >= 1 {
        if right == 6 {
            right = 5;
        }
        let upward = ((right + 1) & 2) == 0;
        for step in 0..size {
            let y = if upward { size - 1 - step } else { step };
            let x0 = right as usize;
            let x1 = (right - 1) as usize;
            if !reserved[y][x0] {
                coords.push((x0, y));
            }
            if !reserved[y][x1] {
                coords.push((x1, y));
            }
        }
        right -= 2;
    }
    coords
}

fn draw_data_codewords(codewords: &[u8], canvas: &mut QrCanvas) {
    let coords = zigzag_data_coords(canvas.size, &canvas.reserved);
    let total_bits = codewords.len() * 8;
    for (bit_idx, (x, y)) in coords.into_iter().take(total_bits).enumerate() {
        canvas.modules[y][x] = ((codewords[bit_idx >> 3] >> (7 - (bit_idx & 7))) & 1) == 1;
    }
}

fn mask_predicate(mask: usize, x: usize, y: usize) -> bool {
    match mask {
        0 => (x + y) % 2 == 0,
        1 => y % 2 == 0,
        2 => x % 3 == 0,
        3 => (x + y) % 3 == 0,
        4 => (x / 3 + y / 2) % 2 == 0,
        5 => (x * y) % 2 + (x * y) % 3 == 0,
        6 => ((x * y) % 2 + (x * y) % 3) % 2 == 0,
        _ => ((x + y) % 2 + (x * y) % 3) % 2 == 0,
    }
}

fn apply_mask(mask: usize, canvas: &mut QrCanvas) {
    for y in 0..canvas.size {
        for x in 0..canvas.size {
            if !canvas.reserved[y][x] && mask_predicate(mask, x, y) {
                canvas.modules[y][x] = !canvas.modules[y][x];
            }
        }
    }
}

fn choose_best_mask(canvas: &mut QrCanvas) -> usize {
    let mut best_mask = 0usize;
    let mut best_score = usize::MAX;
    for mask in 0..8 {
        apply_mask(mask, canvas);
        draw_format_bits(mask, canvas);
        let score = penalty_score(&canvas.modules);
        if score < best_score {
            best_score = score;
            best_mask = mask;
        }
        apply_mask(mask, canvas);
    }
    best_mask
}

fn penalty_score(modules: &[Vec<bool>]) -> usize {
    let size = modules.len();
    let mut score = 0usize;
    for row in modules {
        score += line_penalty(row.iter().copied());
    }
    for x in 0..size {
        score += line_penalty(modules.iter().map(|row| row[x]));
    }
    score + block_and_balance_penalty(modules)
}

fn line_penalty(iter: impl Iterator<Item = bool>) -> usize {
    let bits: Vec<bool> = iter.collect();
    let mut score = run_penalty(&bits);
    let mut padded = Vec::with_capacity(bits.len() + 8);
    padded.extend([false; 4]);
    padded.extend_from_slice(&bits);
    padded.extend([false; 4]);
    const PAT_A: [bool; 11] = [true, false, true, true, true, false, true, false, false, false, false];
    const PAT_B: [bool; 11] = [false, false, false, false, true, false, true, true, true, false, true];
    for win in padded.windows(11) {
        if win == PAT_A || win == PAT_B {
            score += 40;
        }
    }
    score
}

fn run_penalty(bits: &[bool]) -> usize {
    let mut score = 0usize;
    let mut run_len = 0usize;
    let mut prev: Option<bool> = None;
    for &b in bits {
        if prev == Some(b) {
            run_len += 1;
        } else {
            if run_len >= 5 {
                score += run_len - 2;
            }
            prev = Some(b);
            run_len = 1;
        }
    }
    if run_len >= 5 {
        score += run_len - 2;
    }
    score
}

fn block_and_balance_penalty(modules: &[Vec<bool>]) -> usize {
    let size = modules.len();
    let mut score = 0usize;
    let mut dark = 0usize;
    for y in 0..size {
        for x in 0..size {
            dark += usize::from(modules[y][x]);
            if x > 0 && y > 0 {
                let c = modules[y][x];
                if modules[y - 1][x] == c && modules[y][x - 1] == c && modules[y - 1][x - 1] == c {
                    score += 3;
                }
            }
        }
    }
    let total = size * size;
    let diff = (dark * 20).abs_diff(total * 10);
    score + diff.div_ceil(total).saturating_sub(1) * 10
}

fn parse_ansi_half_block_grid(lines: &[String]) -> Result<Vec<Vec<bool>>, QrError> {
    if lines.is_empty() {
        return Err(QrError::InvalidGrid("empty terminal QR".to_owned()));
    }
    let mut rows: Vec<Vec<bool>> = Vec::with_capacity(lines.len() * 2);
    for line in lines {
        let (top_row, bot_row) = parse_ansi_line_pair(line)?;
        rows.push(top_row);
        rows.push(bot_row);
    }
    let width = rows[0].len();
    if rows.len() == width + 1 {
        rows.pop();
    }
    if rows.len() != width || rows.iter().any(|r| r.len() != width) {
        return Err(QrError::InvalidGrid("terminal QR grid is not square".to_owned()));
    }
    Ok(rows)
}

fn parse_ansi_line_pair(line: &str) -> Result<(Vec<bool>, Vec<bool>), QrError> {
    let trimmed = line.strip_suffix("\x1b[0m").unwrap_or(line);
    let mut top_row = Vec::new();
    let mut bot_row = Vec::new();
    for cell in trimmed.split(QR_UPPER_HALF) {
        if cell.is_empty() {
            continue;
        }
        let (fg, bg) = parse_ansi_cell(cell)?;
        top_row.push(fg == QR_ANSI_DARK);
        bot_row.push(bg == QR_ANSI_DARK);
    }
    if top_row.is_empty() {
        return Err(QrError::InvalidGrid("row had no ANSI half-block cells".to_owned()));
    }
    Ok((top_row, bot_row))
}

fn parse_ansi_cell(cell: &str) -> Result<(u8, u8), QrError> {
    let body = cell
        .strip_prefix("\x1b[38;5;")
        .and_then(|s| s.strip_suffix('m'))
        .ok_or_else(|| QrError::InvalidGrid(format!("malformed ANSI escape `{cell}`")))?;
    let (fg_s, bg_s) = body
        .split_once(";48;5;")
        .ok_or_else(|| QrError::InvalidGrid(format!("missing bg color in `{cell}`")))?;
    let fg = fg_s
        .parse::<u8>()
        .map_err(|_| QrError::InvalidGrid("invalid fg color".to_owned()))?;
    let bg = bg_s
        .parse::<u8>()
        .map_err(|_| QrError::InvalidGrid("invalid bg color".to_owned()))?;
    Ok((fg, bg))
}

fn strip_quiet_zone(full: &[Vec<bool>]) -> Result<Vec<Vec<bool>>, QrError> {
    let size = full.len();
    if size <= 2 * QR_QUIET_ZONE {
        return Err(QrError::InvalidGrid("grid smaller than quiet zone".to_owned()));
    }
    for (y, row) in full.iter().enumerate() {
        for (x, &dark) in row.iter().enumerate() {
            let in_border =
                y < QR_QUIET_ZONE || y >= size - QR_QUIET_ZONE || x < QR_QUIET_ZONE || x >= size - QR_QUIET_ZONE;
            if in_border && dark {
                return Err(QrError::InvalidGrid("dark module inside quiet zone".to_owned()));
            }
        }
    }
    let range = QR_QUIET_ZONE..(size - QR_QUIET_ZONE);
    Ok(full[range.clone()].iter().map(|r| r[range.clone()].to_vec()).collect())
}

fn verify_finder_patterns(modules: &[Vec<bool>]) -> Result<(), QrError> {
    let size = modules.len() as isize;
    for (cx, cy) in [(3isize, 3isize), (size - 4, 3), (3, size - 4)] {
        for dy in -3isize..=3 {
            for dx in -3isize..=3 {
                let want = dx.abs().max(dy.abs()) != 2;
                if modules[(cy + dy) as usize][(cx + dx) as usize] != want {
                    return Err(QrError::InvalidGrid("finder pattern mismatch".to_owned()));
                }
            }
        }
    }
    Ok(())
}

fn read_and_verify_format(modules: &[Vec<bool>]) -> Result<usize, QrError> {
    let mut bits: u32 = 0;
    for (i, row) in modules.iter().enumerate().take(6) {
        if row[8] {
            bits |= 1 << i;
        }
    }
    if modules[7][8] {
        bits |= 1 << 6;
    }
    if modules[8][8] {
        bits |= 1 << 7;
    }
    if modules[8][7] {
        bits |= 1 << 8;
    }
    for i in 9..15 {
        if modules[8][14 - i] {
            bits |= 1 << i;
        }
    }
    (0..8)
        .find(|&mask| format_bits_for_mask(mask) == bits)
        .ok_or_else(|| QrError::InvalidFormat(format!("unrecognized Level-M format bits {bits:#x}")))
}

fn read_data_codewords(version: usize, modules: &[Vec<bool>], reserved: &[Vec<bool>]) -> Vec<u8> {
    let total_bytes = raw_module_count(version) / 8;
    let mut codewords = vec![0u8; total_bytes];
    let coords = zigzag_data_coords(modules.len(), reserved);
    for (bit_idx, (x, y)) in coords.into_iter().take(total_bytes * 8).enumerate() {
        if modules[y][x] {
            codewords[bit_idx >> 3] |= 1 << (7 - (bit_idx & 7));
        }
    }
    codewords
}

fn split_interleaved_blocks(layout: &BlockLayout, interleaved: &[u8]) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
    let mut data_blocks: Vec<Vec<u8>> = vec![Vec::new(); layout.blocks];
    let mut ecc_blocks: Vec<Vec<u8>> = vec![Vec::new(); layout.blocks];
    let mut iter = interleaved.iter().copied();
    for col in 0..=layout.short_data_len {
        for (j, block) in data_blocks.iter_mut().enumerate() {
            if (col < layout.short_data_len || j >= layout.short_blocks)
                && let Some(byte) = iter.next()
            {
                block.push(byte);
            }
        }
    }
    for _ in 0..layout.ecc {
        for block in &mut ecc_blocks {
            if let Some(byte) = iter.next() {
                block.push(byte);
            }
        }
    }
    (data_blocks, ecc_blocks)
}

fn deinterleave_and_verify_rs(version: usize, interleaved: &[u8]) -> Result<Vec<u8>, QrError> {
    let layout = BlockLayout::for_version(version);
    let (data_blocks, ecc_blocks) = split_interleaved_blocks(&layout, interleaved);
    let divisor = rs_divisor(layout.ecc);
    let mut flat_data = Vec::with_capacity(data_codeword_count(version));
    for (data_blk, ecc_blk) in data_blocks.iter().zip(ecc_blocks.iter()) {
        if rs_remainder(data_blk, &divisor) != *ecc_blk {
            return Err(QrError::ReedSolomonMismatch);
        }
        flat_data.extend_from_slice(data_blk);
    }
    Ok(flat_data)
}

fn read_bit_chunk(bits: &[u8], pos: &mut usize, n: usize) -> Result<usize, QrError> {
    if *pos + n > bits.len() {
        return Err(QrError::InvalidPayload("truncated bitstream".to_owned()));
    }
    let mut val = 0usize;
    for _ in 0..n {
        val = (val << 1) | usize::from(bits[*pos]);
        *pos += 1;
    }
    Ok(val)
}

fn decode_byte_mode_payload(version: usize, codewords: &[u8]) -> Result<String, QrError> {
    let mut bits = Vec::with_capacity(codewords.len() * 8);
    for &b in codewords {
        for i in (0..8).rev() {
            bits.push((b >> i) & 1);
        }
    }
    let mut pos = 0usize;
    let mode = read_bit_chunk(&bits, &mut pos, 4)?;
    if mode != 0b0100 {
        return Err(QrError::InvalidPayload(format!(
            "expected byte mode 0100, got {mode:#b}"
        )));
    }
    let count = read_bit_chunk(&bits, &mut pos, if version < 10 { 8 } else { 16 })?;
    let mut bytes = Vec::with_capacity(count);
    for _ in 0..count {
        bytes.push(read_bit_chunk(&bits, &mut pos, 8)? as u8);
    }
    String::from_utf8(bytes).map_err(|e| QrError::InvalidPayload(e.to_string()))
}
