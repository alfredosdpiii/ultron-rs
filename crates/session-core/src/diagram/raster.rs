//! Pure-Rust SVG shape rasterizer, PNG codec, and font-family registry for diagrams.
//!
//! Replaces `resvg`/`usvg`/`tiny-skia` with zero external dependencies while supporting
//! Pele's SVG geometry (`<rect>`, `<circle>`, `<ellipse>`, `<polygon>`, `<path>` including
//! cubic/quadratic curves and elliptical arcs for pie slices), transforms, opacity blending,
//! and standard uncompressed PNG encoding/decoding.

use std::path::Path;

/// Lightweight registry of available font family names and generic fallbacks.
#[derive(Clone, Debug, Default)]
pub struct FontDatabase {
    families: Vec<String>,
    sans_serif: String,
    serif: String,
    monospace: String,
}

impl FontDatabase {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.families.len()
    }

    pub fn is_empty(&self) -> bool {
        self.families.is_empty()
    }

    pub fn families(&self) -> &[String] {
        &self.families
    }

    pub fn set_sans_serif_family(&mut self, family: String) {
        self.sans_serif = family;
    }

    pub fn set_serif_family(&mut self, family: String) {
        self.serif = family;
    }

    pub fn set_monospace_family(&mut self, family: String) {
        self.monospace = family;
    }

    pub fn sans_serif_family(&self) -> &str {
        &self.sans_serif
    }

    pub fn serif_family(&self) -> &str {
        &self.serif
    }

    pub fn monospace_family(&self) -> &str {
        &self.monospace
    }

    /// Scans common system font directories for `.ttf`/`.otf`/`.ttc` basenames.
    pub fn load_system_fonts(&mut self) {
        for root in ["/usr/share/fonts", "/usr/local/share/fonts"] {
            collect_font_names(Path::new(root), &mut self.families);
        }
        self.families.sort();
        self.families.dedup();
    }
}

fn collect_font_names(dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_font_names(&path, out);
            continue;
        }
        let is_font = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "ttf" | "otf" | "ttc"));
        if is_font && let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            out.push(stem.to_string());
        }
    }
}

/// RGBA pixel buffer (`[r, g, b, a]`, straight alpha).
#[derive(Clone, Debug)]
pub struct Pixmap {
    width: u32,
    height: u32,
    pixels: Vec<[u8; 4]>,
}

impl Pixmap {
    pub fn new(width: u32, height: u32) -> Option<Self> {
        let len = usize::try_from(width).ok()?.checked_mul(usize::try_from(height).ok()?)?;
        if len == 0 || len > 16384 * 16384 {
            return None;
        }
        Some(Self {
            width,
            height,
            pixels: vec![[0, 0, 0, 0]; len],
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn fill(&mut self, rgba: [u8; 4]) {
        self.pixels.fill(rgba);
    }

    pub fn pixels(&self) -> &[[u8; 4]] {
        &self.pixels
    }

    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = (y as usize) * (self.width as usize) + (x as usize);
        self.pixels.get(idx).copied()
    }

    fn blend_pixel(&mut self, x: u32, y: u32, src: [u8; 4]) {
        if x >= self.width || y >= self.height || src[3] == 0 {
            return;
        }
        let idx = (y as usize) * (self.width as usize) + (x as usize);
        if src[3] == 255 {
            self.pixels[idx] = src;
            return;
        }
        let dst = self.pixels[idx];
        let sa = f64::from(src[3]) / 255.0;
        let da = f64::from(dst[3]) / 255.0;
        let out_a = sa + da * (1.0 - sa);
        if out_a <= 0.0 {
            return;
        }
        let mix = |s: u8, d: u8| -> u8 {
            ((f64::from(s) * sa + f64::from(d) * da * (1.0 - sa)) / out_a)
                .round()
                .clamp(0.0, 255.0) as u8
        };
        self.pixels[idx] = [
            mix(src[0], dst[0]),
            mix(src[1], dst[1]),
            mix(src[2], dst[2]),
            (out_a * 255.0).round().clamp(0.0, 255.0) as u8,
        ];
    }

    /// Encodes this pixmap as a valid RGBA PNG using stored zlib blocks.
    pub fn encode_png(&self) -> Result<Vec<u8>, String> {
        let row_bytes = (self.width as usize) * 4 + 1;
        let mut raw = Vec::with_capacity(row_bytes * (self.height as usize));
        for y in 0..self.height {
            raw.push(0);
            let start = (y as usize) * (self.width as usize);
            for px in &self.pixels[start..start + (self.width as usize)] {
                raw.extend_from_slice(px);
            }
        }
        let compressed = zlib_store(&raw);
        let mut out = Vec::with_capacity(compressed.len() + 64);
        out.extend_from_slice(b"\x89PNG\r\n\x1a\n");

        let mut ihdr = [0u8; 13];
        ihdr[0..4].copy_from_slice(&self.width.to_be_bytes());
        ihdr[4..8].copy_from_slice(&self.height.to_be_bytes());
        ihdr[8] = 8;
        ihdr[9] = 6;
        write_png_chunk(&mut out, b"IHDR", &ihdr);
        write_png_chunk(&mut out, b"IDAT", &compressed);
        write_png_chunk(&mut out, b"IEND", &[]);
        Ok(out)
    }

    /// Decodes an RGBA PNG produced by [`Pixmap::encode_png`] (stored zlib blocks, filter 0).
    pub fn decode_png(data: &[u8]) -> Result<Self, String> {
        if data.len() < 8 || &data[..8] != b"\x89PNG\r\n\x1a\n" {
            return Err("not a PNG".into());
        }
        let (width, height, idat) = parse_png_chunks(&data[8..])?;
        let raw = zlib_unstore(&idat)?;
        let mut map = Self::new(width, height).ok_or("invalid PNG dimensions")?;
        let stride = (width as usize) * 4 + 1;
        if raw.len() < stride * (height as usize) {
            return Err("truncated PNG scanlines".into());
        }
        for y in 0..height {
            let row = &raw[(y as usize) * stride..(y as usize + 1) * stride];
            if row[0] != 0 {
                return Err(format!("unsupported PNG filter {}", row[0]));
            }
            let dst_row = (y as usize) * (width as usize);
            for x in 0..width as usize {
                let off = 1 + x * 4;
                map.pixels[dst_row + x] = [row[off], row[off + 1], row[off + 2], row[off + 3]];
            }
        }
        Ok(map)
    }
}

fn parse_png_chunks(chunks: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let mut pos = 0;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut idat = Vec::new();

    while pos + 12 <= chunks.len() {
        let len = u32::from_be_bytes(chunks[pos..pos + 4].try_into().unwrap()) as usize;
        let kind = &chunks[pos + 4..pos + 8];
        let body_start = pos + 8;
        let body_end = body_start + len;
        if body_end + 4 > chunks.len() {
            return Err("truncated PNG chunk".into());
        }
        let body = &chunks[body_start..body_end];
        match kind {
            b"IHDR" if body.len() >= 13 => {
                width = u32::from_be_bytes(body[0..4].try_into().unwrap());
                height = u32::from_be_bytes(body[4..8].try_into().unwrap());
            }
            b"IDAT" => idat.extend_from_slice(body),
            b"IEND" => break,
            _ => {}
        }
        pos = body_end + 4;
    }

    Ok((width, height, idat))
}

fn write_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32_chunk(kind, data).to_be_bytes());
}

fn crc32_chunk(kind: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in kind.iter().chain(data.iter()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let (mut s1, mut s2) = (1u32, 0u32);
    for &byte in data {
        s1 = (s1 + u32::from(byte)) % 65521;
        s2 = (s2 + s1) % 65521;
    }
    (s2 << 16) | s1
}

fn zlib_store(data: &[u8]) -> Vec<u8> {
    const MAX_BLOCK: usize = 65535;
    let blocks = data.len().div_ceil(MAX_BLOCK).max(1);
    let mut out = Vec::with_capacity(data.len() + blocks * 5 + 6);
    out.push(0x78);
    out.push(0x01);

    let mut offset = 0;
    loop {
        let end = (offset + MAX_BLOCK).min(data.len());
        let chunk = &data[offset..end];
        let is_final = end == data.len();
        out.push(u8::from(is_final));
        let len = chunk.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(chunk);
        if is_final {
            break;
        }
        offset = end;
    }

    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

fn zlib_unstore(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < 6 {
        return Err("zlib stream too short".into());
    }
    let mut pos = 2;
    let mut out = Vec::new();

    loop {
        if pos + 5 > data.len() {
            return Err("truncated deflate block".into());
        }
        let header = data[pos];
        if header & 0x06 != 0 {
            return Err("compressed deflate blocks not supported in minimal decoder".into());
        }
        let len = u16::from_le_bytes([data[pos + 1], data[pos + 2]]) as usize;
        pos += 5;
        if pos + len > data.len() {
            return Err("truncated deflate payload".into());
        }
        out.extend_from_slice(&data[pos..pos + len]);
        pos += len;
        if header & 1 != 0 {
            break;
        }
    }

    Ok(out)
}

/// 2D affine transform `[a, b, c, d, e, f]`: `x' = a*x + c*y + e`, `y' = b*x + d*y + f`.
#[derive(Clone, Copy, Debug)]
struct Affine([f64; 6]);

impl Affine {
    const IDENTITY: Self = Self([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    fn translate(tx: f64, ty: f64) -> Self {
        Self([1.0, 0.0, 0.0, 1.0, tx, ty])
    }

    fn scale(sx: f64, sy: f64) -> Self {
        Self([sx, 0.0, 0.0, sy, 0.0, 0.0])
    }

    fn then(self, inner: Self) -> Self {
        let [a, b, c, d, e, f] = self.0;
        let [a2, b2, c2, d2, e2, f2] = inner.0;
        Self([
            a * a2 + c * b2,
            b * a2 + d * b2,
            a * c2 + c * d2,
            b * c2 + d * d2,
            a * e2 + c * f2 + e,
            b * e2 + d * f2 + f,
        ])
    }

    fn apply(self, x: f64, y: f64) -> (f64, f64) {
        let [a, b, c, d, e, f] = self.0;
        (a * x + c * y + e, b * x + d * y + f)
    }
}

#[derive(Clone, Debug)]
struct StyleState {
    transform: Affine,
    fill: FillPaint,
    fill_opacity: f64,
    opacity: f64,
    color: (u8, u8, u8),
}

#[derive(Clone, Copy, Debug)]
enum FillPaint {
    None,
    Color(u8, u8, u8),
}

fn parse_fill_paint(raw: &str, current_color: (u8, u8, u8)) -> FillPaint {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("transparent") {
        return FillPaint::None;
    }
    if trimmed.eq_ignore_ascii_case("currentColor") {
        return FillPaint::Color(current_color.0, current_color.1, current_color.2);
    }
    match parse_color(trimmed) {
        Some((r, g, b)) => FillPaint::Color(r, g, b),
        None => FillPaint::Color(0, 0, 0),
    }
}

impl StyleState {
    fn child(&self, tag: &str) -> Self {
        let mut out = self.clone();
        if let Some(transform) = attribute(tag, "transform") {
            out.transform = self.transform.then(parse_transform(transform));
        }
        if let Some(color) = property(tag, "color").and_then(parse_color) {
            out.color = color;
        }
        if let Some(fill) = property(tag, "fill") {
            out.fill = parse_fill_paint(fill, out.color);
        }
        if let Some(op) = property(tag, "fill-opacity").and_then(parse_f64) {
            out.fill_opacity = (self.fill_opacity * op).clamp(0.0, 1.0);
        }
        if let Some(op) = property(tag, "opacity").and_then(parse_f64) {
            out.opacity = (self.opacity * op).clamp(0.0, 1.0);
        }
        out
    }

    fn effective_rgba(&self) -> Option<[u8; 4]> {
        let FillPaint::Color(r, g, b) = self.fill else {
            return None;
        };
        let alpha = (self.fill_opacity * self.opacity * 255.0).round().clamp(0.0, 255.0) as u8;
        if alpha == 0 {
            return None;
        }
        Some([r, g, b, alpha])
    }
}

fn is_skipped_container(name: &str) -> bool {
    matches!(name, "defs" | "marker" | "clipPath" | "mask" | "style")
}

/// Renders an SVG document into an RGBA [`Pixmap`] at `scale` on `background`.
pub fn render_svg(
    svg: &str,
    scale: f32,
    background: Option<(u8, u8, u8)>,
    max_side: Option<u32>,
) -> Result<Pixmap, String> {
    let (svg_w, svg_h, view_xform) = parse_svg_root(svg)?;
    let longest = svg_w.max(svg_h) * f64::from(scale);
    let eff_scale = match max_side {
        Some(limit) if longest > f64::from(limit) => f64::from(scale) * f64::from(limit) / longest,
        _ => f64::from(scale),
    };
    let width = ((svg_w * eff_scale).ceil() as u32).max(1);
    let height = ((svg_h * eff_scale).ceil() as u32).max(1);
    let mut pixmap = Pixmap::new(width, height)
        .ok_or_else(|| format!("diagram.mermaid: cannot draw a {width}x{height} image"))?;
    if let Some((r, g, b)) = background {
        pixmap.fill([r, g, b, 255]);
    }

    let root_transform = Affine([eff_scale, 0.0, 0.0, eff_scale, 0.0, 0.0]).then(view_xform);
    let mut stack = vec![StyleState {
        transform: root_transform,
        fill: FillPaint::Color(0, 0, 0),
        fill_opacity: 1.0,
        opacity: 1.0,
        color: (0, 0, 0),
    }];

    walk_svg_tags(svg, &mut pixmap, &mut stack);
    Ok(pixmap)
}

fn walk_svg_tags(svg: &str, pixmap: &mut Pixmap, stack: &mut Vec<StyleState>) {
    let mut at = 0;
    let mut skip_depth = 0usize;

    while let Some(offset) = svg[at..].find('<') {
        let open = at + offset;
        let Some(end) = tag_end(svg, open) else {
            break;
        };
        let tag = &svg[open..end];
        at = end;
        if tag.starts_with("<!") || tag.starts_with("<?") {
            continue;
        }
        let name = element_name(tag);
        if tag.starts_with("</") {
            if skip_depth > 0 && is_skipped_container(name) {
                skip_depth -= 1;
            } else if skip_depth == 0 && stack.len() > 1 {
                stack.pop();
            }
            continue;
        }
        let self_closing = tag.ends_with("/>");
        if skip_depth > 0 || is_skipped_container(name) {
            if !self_closing && is_skipped_container(name) {
                skip_depth += 1;
            }
            continue;
        }
        let parent = stack.last().cloned().unwrap();
        let state = if name == "svg" { parent } else { parent.child(tag) };
        if let Some(rgba) = state.effective_rgba() {
            draw_element(pixmap, name, tag, state.transform, rgba);
        }
        if !self_closing {
            stack.push(state);
        }
    }
}

fn parse_svg_root(svg: &str) -> Result<(f64, f64, Affine), String> {
    let open = svg
        .find("<svg")
        .ok_or_else(|| "diagram.mermaid: the SVG does not parse: missing <svg>".to_string())?;
    let end = tag_end(svg, open)
        .ok_or_else(|| "diagram.mermaid: the SVG does not parse: unclosed <svg> tag".to_string())?;
    let root = &svg[open..end];
    if !root.ends_with("/>") && !svg[end..].contains("</svg>") {
        return Err("diagram.mermaid: the SVG does not parse: missing </svg>".into());
    }

    let width_attr = attribute(root, "width").and_then(parse_length);
    let height_attr = attribute(root, "height").and_then(parse_length);
    let view_box = attribute(root, "viewBox").map(parse_numbers).unwrap_or_default();

    if let [vx, vy, vw, vh] = view_box.as_slice()
        && *vw > 0.0
        && *vh > 0.0
    {
        let width = width_attr.unwrap_or(*vw);
        let height = height_attr.unwrap_or(*vh);
        let sx = width / vw;
        let sy = height / vh;
        return Ok((width, height, Affine([sx, 0.0, 0.0, sy, -vx * sx, -vy * sy])));
    }

    let width = width_attr.unwrap_or(100.0).max(1.0);
    let height = height_attr.unwrap_or(100.0).max(1.0);
    Ok((width, height, Affine::IDENTITY))
}

fn attr_f64(tag: &str, name: &str) -> f64 {
    attribute(tag, name).and_then(parse_f64).unwrap_or(0.0)
}

fn draw_element(pixmap: &mut Pixmap, name: &str, tag: &str, xform: Affine, rgba: [u8; 4]) {
    match name {
        "rect" => draw_rect(pixmap, tag, xform, rgba),
        "circle" => draw_circle(pixmap, tag, xform, rgba),
        "ellipse" => draw_ellipse(pixmap, tag, xform, rgba),
        "polygon" => draw_polygon(pixmap, tag, xform, rgba),
        "path" => draw_path(pixmap, tag, xform, rgba),
        _ => {}
    }
}

fn draw_rect(pixmap: &mut Pixmap, tag: &str, xform: Affine, rgba: [u8; 4]) {
    let x = attr_f64(tag, "x");
    let y = attr_f64(tag, "y");
    let w = attr_f64(tag, "width");
    let h = attr_f64(tag, "height");
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let pts = [(x, y), (x + w, y), (x + w, y + h), (x, y + h)].map(|(px, py)| xform.apply(px, py));
    fill_polygons(pixmap, &[pts.to_vec()], rgba);
}

fn draw_circle(pixmap: &mut Pixmap, tag: &str, xform: Affine, rgba: [u8; 4]) {
    let r = attr_f64(tag, "r");
    if r <= 0.0 {
        return;
    }
    let poly = ellipse_polygon(attr_f64(tag, "cx"), attr_f64(tag, "cy"), r, r, xform);
    fill_polygons(pixmap, &[poly], rgba);
}

fn draw_ellipse(pixmap: &mut Pixmap, tag: &str, xform: Affine, rgba: [u8; 4]) {
    let rx = attr_f64(tag, "rx");
    let ry = attr_f64(tag, "ry");
    if rx <= 0.0 || ry <= 0.0 {
        return;
    }
    let poly = ellipse_polygon(attr_f64(tag, "cx"), attr_f64(tag, "cy"), rx, ry, xform);
    fill_polygons(pixmap, &[poly], rgba);
}

fn draw_polygon(pixmap: &mut Pixmap, tag: &str, xform: Affine, rgba: [u8; 4]) {
    let Some(points) = attribute(tag, "points") else {
        return;
    };
    let nums = parse_numbers(points);
    let poly: Vec<(f64, f64)> = nums
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&[x, y]| xform.apply(x, y))
        .collect();
    if poly.len() >= 3 {
        fill_polygons(pixmap, &[poly], rgba);
    }
}

fn draw_path(pixmap: &mut Pixmap, tag: &str, xform: Affine, rgba: [u8; 4]) {
    let Some(d) = attribute(tag, "d") else {
        return;
    };
    let subpaths = parse_path_subpaths(d, xform);
    if !subpaths.is_empty() {
        fill_polygons(pixmap, &subpaths, rgba);
    }
}

fn ellipse_polygon(cx: f64, cy: f64, rx: f64, ry: f64, xform: Affine) -> Vec<(f64, f64)> {
    const STEPS: usize = 32;
    (0..STEPS)
        .map(|i| {
            let angle = std::f64::consts::TAU * (i as f64) / (STEPS as f64);
            xform.apply(cx + rx * angle.cos(), cy + ry * angle.sin())
        })
        .collect()
}

fn polygon_y_bounds(polygons: &[Vec<(f64, f64)>]) -> Option<(f64, f64)> {
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for poly in polygons {
        for &(_, y) in poly {
            min_y = min_y.min(y);
            max_y = max_y.max(y);
        }
    }
    (min_y.is_finite() && max_y.is_finite()).then_some((min_y, max_y))
}

fn scanline_crossings(polygons: &[Vec<(f64, f64)>], sy: f64, xs: &mut Vec<f64>) {
    xs.clear();
    for poly in polygons {
        if poly.len() < 3 {
            continue;
        }
        for i in 0..poly.len() {
            let (x1, y1) = poly[i];
            let (x2, y2) = poly[(i + 1) % poly.len()];
            if (y1 <= sy && y2 > sy) || (y2 <= sy && y1 > sy) {
                xs.push(x1 + (sy - y1) / (y2 - y1) * (x2 - x1));
            }
        }
    }
    xs.sort_by(f64::total_cmp);
}

/// Scanline-fills one or more polygons using the even-odd rule.
fn fill_polygons(pixmap: &mut Pixmap, polygons: &[Vec<(f64, f64)>], rgba: [u8; 4]) {
    let Some((min_y, max_y)) = polygon_y_bounds(polygons) else {
        return;
    };
    let y0 = (min_y.floor() as i64).max(0);
    let y1 = (max_y.ceil() as i64).min(i64::from(pixmap.height()));
    let max_x = i64::from(pixmap.width());
    let mut xs = Vec::new();

    for yi in y0..y1 {
        scanline_crossings(polygons, yi as f64 + 0.5, &mut xs);
        for &[left, right] in xs.as_chunks::<2>().0 {
            let x0 = (left.floor() as i64).max(0);
            let x1 = (right.ceil() as i64).min(max_x);
            for xi in x0..x1 {
                pixmap.blend_pixel(xi as u32, yi as u32, rgba);
            }
        }
    }
}

struct PathBuilder {
    subpaths: Vec<Vec<(f64, f64)>>,
    current: Vec<(f64, f64)>,
    cursor: (f64, f64),
    start: (f64, f64),
    xform: Affine,
}

impl PathBuilder {
    fn new(xform: Affine) -> Self {
        Self {
            subpaths: Vec::new(),
            current: Vec::new(),
            cursor: (0.0, 0.0),
            start: (0.0, 0.0),
            xform,
        }
    }

    fn flush(&mut self) {
        if self.current.len() >= 3 {
            self.subpaths.push(std::mem::take(&mut self.current));
        } else {
            self.current.clear();
        }
    }

    fn push_point(&mut self, pt: (f64, f64)) {
        self.current.push(self.xform.apply(pt.0, pt.1));
    }

    fn resolve(&self, relative: bool, dx: f64, dy: f64) -> (f64, f64) {
        if relative {
            (self.cursor.0 + dx, self.cursor.1 + dy)
        } else {
            (dx, dy)
        }
    }

    fn cubic_to(&mut self, p1: (f64, f64), p2: (f64, f64), p3: (f64, f64)) {
        let p0 = self.cursor;
        for step in 1..=8 {
            let t = f64::from(step) / 8.0;
            let mt = 1.0 - t;
            let px = mt.powi(3) * p0.0
                + 3.0 * mt * mt * t * p1.0
                + 3.0 * mt * t * t * p2.0
                + t.powi(3) * p3.0;
            let py = mt.powi(3) * p0.1
                + 3.0 * mt * mt * t * p1.1
                + 3.0 * mt * t * t * p2.1
                + t.powi(3) * p3.1;
            self.push_point((px, py));
        }
        self.cursor = p3;
    }

    fn quad_to(&mut self, p1: (f64, f64), p2: (f64, f64)) {
        let p0 = self.cursor;
        for step in 1..=6 {
            let t = f64::from(step) / 6.0;
            let mt = 1.0 - t;
            let px = mt * mt * p0.0 + 2.0 * mt * t * p1.0 + t * t * p2.0;
            let py = mt * mt * p0.1 + 2.0 * mt * t * p1.1 + t * t * p2.1;
            self.push_point((px, py));
        }
        self.cursor = p2;
    }
}

/// Parses SVG `d` path commands into transformed polyline subpaths.
fn parse_path_subpaths(d: &str, xform: Affine) -> Vec<Vec<(f64, f64)>> {
    let mut builder = PathBuilder::new(xform);
    let bytes = d.as_bytes();
    let mut pos = 0;
    let mut cmd = b'M';

    while pos < bytes.len() {
        skip_ws_comma(bytes, &mut pos);
        if pos >= bytes.len() {
            break;
        }
        if bytes[pos].is_ascii_alphabetic() {
            cmd = bytes[pos];
            pos += 1;
        }
        if !step_path_command(&mut builder, &mut cmd, bytes, &mut pos) {
            break;
        }
    }

    builder.flush();
    builder.subpaths
}

fn step_path_command(builder: &mut PathBuilder, cmd: &mut u8, bytes: &[u8], pos: &mut usize) -> bool {
    let rel = cmd.is_ascii_lowercase();
    match *cmd {
        b'Z' | b'z' => {
            builder.flush();
            builder.cursor = builder.start;
            true
        }
        b'M' | b'm' => {
            let (Some(nx), Some(ny)) = (next_num(bytes, pos), next_num(bytes, pos)) else {
                return false;
            };
            builder.flush();
            let pt = builder.resolve(rel, nx, ny);
            builder.cursor = pt;
            builder.start = pt;
            builder.push_point(pt);
            *cmd = if rel { b'l' } else { b'L' };
            true
        }
        b'L' | b'l' | b'T' | b't' => {
            let (Some(nx), Some(ny)) = (next_num(bytes, pos), next_num(bytes, pos)) else {
                return false;
            };
            builder.cursor = builder.resolve(rel, nx, ny);
            builder.push_point(builder.cursor);
            true
        }
        b'H' | b'h' => {
            let Some(nx) = next_num(bytes, pos) else {
                return false;
            };
            builder.cursor.0 = if rel { builder.cursor.0 + nx } else { nx };
            builder.push_point(builder.cursor);
            true
        }
        b'V' | b'v' => {
            let Some(ny) = next_num(bytes, pos) else {
                return false;
            };
            builder.cursor.1 = if rel { builder.cursor.1 + ny } else { ny };
            builder.push_point(builder.cursor);
            true
        }
        b'C' | b'c' => step_cubic(builder, rel, bytes, pos),
        b'Q' | b'q' | b'S' | b's' => step_quad(builder, rel, bytes, pos),
        b'A' | b'a' => step_arc(builder, rel, bytes, pos),
        _ => {
            *pos += 1;
            true
        }
    }
}

fn step_cubic(builder: &mut PathBuilder, rel: bool, bytes: &[u8], pos: &mut usize) -> bool {
    let Some(x1) = next_num(bytes, pos) else { return false };
    let Some(y1) = next_num(bytes, pos) else { return false };
    let Some(x2) = next_num(bytes, pos) else { return false };
    let Some(y2) = next_num(bytes, pos) else { return false };
    let Some(x) = next_num(bytes, pos) else { return false };
    let Some(y) = next_num(bytes, pos) else { return false };
    let p1 = builder.resolve(rel, x1, y1);
    let p2 = builder.resolve(rel, x2, y2);
    let p3 = builder.resolve(rel, x, y);
    builder.cubic_to(p1, p2, p3);
    true
}

fn step_quad(builder: &mut PathBuilder, rel: bool, bytes: &[u8], pos: &mut usize) -> bool {
    let Some(x1) = next_num(bytes, pos) else { return false };
    let Some(y1) = next_num(bytes, pos) else { return false };
    let Some(x) = next_num(bytes, pos) else { return false };
    let Some(y) = next_num(bytes, pos) else { return false };
    let p1 = builder.resolve(rel, x1, y1);
    let p2 = builder.resolve(rel, x, y);
    builder.quad_to(p1, p2);
    true
}

fn step_arc(builder: &mut PathBuilder, rel: bool, bytes: &[u8], pos: &mut usize) -> bool {
    let Some(rx) = next_num(bytes, pos) else { return false };
    let Some(ry) = next_num(bytes, pos) else { return false };
    let Some(rot) = next_num(bytes, pos) else { return false };
    let Some(large_arc) = next_flag(bytes, pos) else { return false };
    let Some(sweep) = next_flag(bytes, pos) else { return false };
    let Some(nx) = next_num(bytes, pos) else { return false };
    let Some(ny) = next_num(bytes, pos) else { return false };
    let end = builder.resolve(rel, nx, ny);
    append_arc(&mut builder.current, builder.cursor, end, rx, ry, rot, large_arc, sweep, builder.xform);
    builder.cursor = end;
    true
}

#[allow(clippy::too_many_arguments)]
fn append_arc(
    out: &mut Vec<(f64, f64)>,
    start: (f64, f64),
    end: (f64, f64),
    rx_in: f64,
    ry_in: f64,
    rot_deg: f64,
    large_arc: bool,
    sweep: bool,
    xform: Affine,
) {
    let (mut rx, mut ry) = (rx_in.abs(), ry_in.abs());
    if rx == 0.0 || ry == 0.0 || (start.0 == end.0 && start.1 == end.1) {
        out.push(xform.apply(end.0, end.1));
        return;
    }

    let (sin_p, cos_p) = rot_deg.to_radians().sin_cos();
    let dx2 = (start.0 - end.0) / 2.0;
    let dy2 = (start.1 - end.1) / 2.0;
    let x1p = cos_p * dx2 + sin_p * dy2;
    let y1p = -sin_p * dx2 + cos_p * dy2;
    let lambda = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if lambda > 1.0 {
        let s = lambda.sqrt();
        rx *= s;
        ry *= s;
    }

    let rx2 = rx * rx;
    let ry2 = ry * ry;
    let den = rx2 * y1p * y1p + ry2 * x1p * x1p;
    let num = (rx2 * ry2 - den).max(0.0);
    let sq = if den > 0.0 { (num / den).sqrt() } else { 0.0 };
    let sign = if large_arc == sweep { -1.0 } else { 1.0 };
    let cxp = sign * sq * (rx * y1p / ry);
    let cyp = sign * sq * (-ry * x1p / rx);
    let cx = cos_p * cxp - sin_p * cyp + (start.0 + end.0) / 2.0;
    let cy = sin_p * cxp + cos_p * cyp + (start.1 + end.1) / 2.0;

    let theta1 = vec_angle(1.0, 0.0, (x1p - cxp) / rx, (y1p - cyp) / ry);
    let mut dtheta = vec_angle(
        (x1p - cxp) / rx,
        (y1p - cyp) / ry,
        (-x1p - cxp) / rx,
        (-y1p - cyp) / ry,
    );
    if !sweep && dtheta > 0.0 {
        dtheta -= std::f64::consts::TAU;
    } else if sweep && dtheta < 0.0 {
        dtheta += std::f64::consts::TAU;
    }

    let steps = ((dtheta.abs() / (std::f64::consts::PI / 12.0)).ceil() as usize).clamp(4, 48);
    for i in 1..=steps {
        let angle = theta1 + dtheta * (i as f64) / (steps as f64);
        let (sa, ca) = angle.sin_cos();
        let px = cos_p * rx * ca - sin_p * ry * sa + cx;
        let py = sin_p * rx * ca + cos_p * ry * sa + cy;
        out.push(xform.apply(px, py));
    }
}

fn vec_angle(ux: f64, uy: f64, vx: f64, vy: f64) -> f64 {
    let dot = ux * vx + uy * vy;
    let len = ((ux * ux + uy * uy) * (vx * vx + vy * vy)).sqrt();
    if len == 0.0 {
        return 0.0;
    }
    let angle = (dot / len).clamp(-1.0, 1.0).acos();
    if ux * vy - uy * vx < 0.0 { -angle } else { angle }
}

fn skip_ws_comma(bytes: &[u8], pos: &mut usize) {
    while *pos < bytes.len() && (bytes[*pos].is_ascii_whitespace() || bytes[*pos] == b',') {
        *pos += 1;
    }
}

fn next_flag(bytes: &[u8], pos: &mut usize) -> Option<bool> {
    skip_ws_comma(bytes, pos);
    let b = *bytes.get(*pos)?;
    if b == b'0' || b == b'1' {
        *pos += 1;
        Some(b == b'1')
    } else {
        None
    }
}

fn next_num(bytes: &[u8], pos: &mut usize) -> Option<f64> {
    skip_ws_comma(bytes, pos);
    let start = *pos;
    if *pos < bytes.len() && matches!(bytes[*pos], b'+' | b'-') {
        *pos += 1;
    }
    let mut has_digit = false;
    while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
        has_digit = true;
        *pos += 1;
    }
    if *pos < bytes.len() && bytes[*pos] == b'.' {
        *pos += 1;
        while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
            has_digit = true;
            *pos += 1;
        }
    }
    if !has_digit {
        *pos = start;
        return None;
    }
    consume_exponent(bytes, pos);
    std::str::from_utf8(&bytes[start..*pos]).ok()?.parse().ok()
}

fn consume_exponent(bytes: &[u8], pos: &mut usize) {
    if *pos >= bytes.len() || !matches!(bytes[*pos], b'e' | b'E') {
        return;
    }
    let saved = *pos;
    *pos += 1;
    if *pos < bytes.len() && matches!(bytes[*pos], b'+' | b'-') {
        *pos += 1;
    }
    let mut exp_digits = false;
    while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
        exp_digits = true;
        *pos += 1;
    }
    if !exp_digits {
        *pos = saved;
    }
}

fn parse_numbers(text: &str) -> Vec<f64> {
    let bytes = text.as_bytes();
    let mut pos = 0;
    let mut out = Vec::new();
    while let Some(n) = next_num(bytes, &mut pos) {
        out.push(n);
    }
    out
}

fn rotation_affine(angle_deg: f64, center: &[f64]) -> Affine {
    let (sin, cos) = angle_deg.to_radians().sin_cos();
    let rot = Affine([cos, sin, -sin, cos, 0.0, 0.0]);
    if let [cx, cy, ..] = center {
        Affine([1.0, 0.0, 0.0, 1.0, *cx, *cy])
            .then(rot)
            .then(Affine([1.0, 0.0, 0.0, 1.0, -cx, -cy]))
    } else {
        rot
    }
}

fn transform_step(name: &str, args: &[f64]) -> Affine {
    if name == "translate" && !args.is_empty() {
        return Affine::translate(args[0], args.get(1).copied().unwrap_or(0.0));
    }
    if name == "scale" && !args.is_empty() {
        let sx = args[0];
        return Affine::scale(sx, args.get(1).copied().unwrap_or(sx));
    }
    if name == "rotate" && !args.is_empty() {
        return rotation_affine(args[0], &args[1..]);
    }
    if name == "matrix" && args.len() >= 6 {
        return Affine([args[0], args[1], args[2], args[3], args[4], args[5]]);
    }
    Affine::IDENTITY
}

fn parse_transform(text: &str) -> Affine {
    let mut out = Affine::IDENTITY;
    let mut rest = text;
    while let Some(open) = rest.find('(') {
        let name = rest[..open].trim().trim_start_matches(',').trim();
        let Some(close) = rest[open..].find(')') else {
            break;
        };
        let args = parse_numbers(&rest[open + 1..open + close]);
        out = out.then(transform_step(name, &args));
        rest = &rest[open + close + 1..];
    }
    out
}

fn tag_end(text: &str, open: usize) -> Option<usize> {
    let mut quote: Option<char> = None;
    for (i, c) in text[open..].char_indices() {
        match (quote, c) {
            (Some(q), ch) if ch == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '>') => return Some(open + i + 1),
            _ => {}
        }
    }
    None
}

fn element_name(tag: &str) -> &str {
    let body = tag.trim_start_matches('<').trim_start_matches('/');
    let end = body
        .find(|c: char| c.is_whitespace() || c == '/' || c == '>')
        .unwrap_or(body.len());
    &body[..end]
}

fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!(" {name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let len = tag[start..].find('"')?;
    Some(&tag[start..start + len])
}

fn style_property<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    attribute(tag, "style")?.split(';').find_map(|decl| {
        let (k, v) = decl.split_once(':')?;
        (k.trim() == name).then(|| v.trim())
    })
}

fn property<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    style_property(tag, name).or_else(|| attribute(tag, name))
}

fn parse_f64(s: &str) -> Option<f64> {
    s.trim().parse::<f64>().ok()
}

fn parse_length(s: &str) -> Option<f64> {
    s.trim().trim_end_matches("px").parse::<f64>().ok()
}

fn parse_hex_color(hex: &str) -> Option<(u8, u8, u8)> {
    let digits: Vec<u8> = hex
        .chars()
        .map(|c| c.to_digit(16).map(|d| d as u8))
        .collect::<Option<_>>()?;

    match digits.as_slice() {
        [r, g, b] => Some((r * 17, g * 17, b * 17)),
        [r1, r2, g1, g2, b1, b2] => Some((r1 * 16 + r2, g1 * 16 + g2, b1 * 16 + b2)),
        _ => None,
    }
}

fn parse_color(color: &str) -> Option<(u8, u8, u8)> {
    let trimmed = color.trim();
    if let Some(hex) = trimmed.strip_prefix('#') {
        return parse_hex_color(hex);
    }

    match trimmed.to_ascii_lowercase().as_str() {
        "black" => Some((0, 0, 0)),
        "white" => Some((255, 255, 255)),
        "red" => Some((255, 0, 0)),
        "green" => Some((0, 128, 0)),
        "blue" => Some((0, 0, 255)),
        _ => None,
    }
}
