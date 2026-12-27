//! Native device-side A2UI v1.0 renderer for 240x240 ST7789 pure-black `#000000` displays.
//! Embeds a subsetted Apache-2.0 CJK+Latin TrueType font in Flash XIP (zero RAM copy),
//! decodes JPEG/PNG images into PSRAM, and updates timer countdowns locally every second.

use crate::board::{LCD_HEIGHT, LCD_WIDTH};
use crate::display::IndicatorState;
use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::OnceLock;

const W: usize = LCD_WIDTH as usize;
const H: usize = LCD_HEIGHT as usize;
const PAD_X: i32 = 12;
const INNER_W: i32 = (W as i32) - PAD_X * 2;
const MAX_IMAGE_BYTES: usize = 512 * 1024;
pub const SPEAK_EQ_Y0: i32 = 74;
pub const SPEAK_EQ_H: i32 = 60;

static FONT_BYTES: &[u8] = include_bytes!("../assets/font_cjk.ttf");
static FONT_REF: OnceLock<Option<FontRef<'static>>> = OnceLock::new();

fn font() -> Option<&'static FontRef<'static>> {
    FONT_REF
        .get_or_init(|| FontRef::try_from_slice(FONT_BYTES).ok())
        .as_ref()
}

pub struct RenderedCard {
    pub rgb565_be: Vec<u8>,
    pub kind: String,
    pub ttl_secs: u64,
    pub sticky: bool,
    pub countdown: bool,
}

struct RgbImage {
    w: usize,
    h: usize,
    data: Vec<u8>, // tightly packed RGB888
}

struct Canvas {
    w: usize,
    h: usize,
    px: Vec<u8>, // w * h * 2 big-endian RGB565
}

impl Canvas {
    fn new_black() -> Self {
        Self::new_black_sized(W, H)
    }

    fn new_black_sized(w: usize, h: usize) -> Self {
        Self {
            w,
            h,
            px: vec![0u8; w * h * 2],
        }
    }

    #[inline]
    fn set_rgb565(&mut self, x: i32, y: i32, r: u8, g: u8, b: u8) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return;
        }
        let c: u16 = (((r & 0xf8) as u16) << 8) | (((g & 0xfc) as u16) << 3) | ((b as u16) >> 3);
        let be = c.to_be_bytes();
        let idx = (y as usize * self.w + x as usize) * 2;
        self.px[idx] = be[0];
        self.px[idx + 1] = be[1];
    }

    #[inline]
    fn blend_rgb(&mut self, x: i32, y: i32, r: u8, g: u8, b: u8, alpha: u8) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 || alpha == 0 {
            return;
        }
        if alpha == 255 {
            self.set_rgb565(x, y, r, g, b);
            return;
        }
        let idx = (y as usize * self.w + x as usize) * 2;
        let dst = u16::from_be_bytes([self.px[idx], self.px[idx + 1]]);
        let dr = ((dst >> 11) & 0x1f) as u16 * 255 / 31;
        let dg = ((dst >> 5) & 0x3f) as u16 * 255 / 63;
        let db = (dst & 0x1f) as u16 * 255 / 31;
        let a = alpha as u16;
        let inv = 255 - a;
        let nr = ((r as u16 * a + dr * inv) / 255) as u8;
        let ng = ((g as u16 * a + dg * inv) / 255) as u8;
        let nb = ((b as u16 * a + db * inv) / 255) as u8;
        self.set_rgb565(x, y, nr, ng, nb);
    }

    fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: (u8, u8, u8)) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.w as i32);
        let y1 = (y + h).min(self.h as i32);
        for py in y0..y1 {
            for px in x0..x1 {
                self.set_rgb565(px, py, color.0, color.1, color.2);
            }
        }
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, color: (u8, u8, u8)) {
        let x0 = (cx - r - 1.5).floor().max(0.0) as i32;
        let x1 = (cx + r + 1.5).ceil().min(self.w as f32) as i32;
        let y0 = (cy - r - 1.5).floor().max(0.0) as i32;
        let y1 = (cy + r + 1.5).ceil().min(self.h as f32) as i32;
        for py in y0..y1 {
            for px in x0..x1 {
                let dx = px as f32 + 0.5 - cx;
                let dy = py as f32 + 0.5 - cy;
                let d = (dx * dx + dy * dy).sqrt();
                let a = (r + 0.5 - d).clamp(0.0, 1.0);
                if a > 0.01 {
                    self.blend_rgb(px, py, color.0, color.1, color.2, (a * 255.0).round() as u8);
                }
            }
        }
    }

    fn stroke_ring(&mut self, cx: f32, cy: f32, r: f32, thickness: f32, color: (u8, u8, u8)) {
        let half = thickness * 0.5;
        let outer = r + half + 1.5;
        let x0 = (cx - outer).floor().max(0.0) as i32;
        let x1 = (cx + outer).ceil().min(self.w as f32) as i32;
        let y0 = (cy - outer).floor().max(0.0) as i32;
        let y1 = (cy + outer).ceil().min(self.h as f32) as i32;
        for py in y0..y1 {
            for px in x0..x1 {
                let dx = px as f32 + 0.5 - cx;
                let dy = py as f32 + 0.5 - cy;
                let d = (dx * dx + dy * dy).sqrt();
                let edge = (d - r).abs() - half;
                let a = (0.5 - edge).clamp(0.0, 1.0);
                if a > 0.01 {
                    self.blend_rgb(px, py, color.0, color.1, color.2, (a * 255.0).round() as u8);
                }
            }
        }
    }

    fn draw_thick_line(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        thickness: f32,
        color: (u8, u8, u8),
    ) {
        let half = thickness * 0.5;
        let pad = half + 1.5;
        let min_x = x0.min(x1) - pad;
        let max_x = x0.max(x1) + pad;
        let min_y = y0.min(y1) - pad;
        let max_y = y0.max(y1) + pad;
        let vx = x1 - x0;
        let vy = y1 - y0;
        let len2 = (vx * vx + vy * vy).max(1e-5);
        for py in (min_y.floor().max(0.0) as i32)..(max_y.ceil().min(self.h as f32) as i32) {
            for px in (min_x.floor().max(0.0) as i32)..(max_x.ceil().min(self.w as f32) as i32) {
                let fx = px as f32 + 0.5;
                let fy = py as f32 + 0.5;
                let t = (((fx - x0) * vx + (fy - y0) * vy) / len2).clamp(0.0, 1.0);
                let dx = fx - (x0 + t * vx);
                let dy = fy - (y0 + t * vy);
                let d = (dx * dx + dy * dy).sqrt();
                let a = (half + 0.5 - d).clamp(0.0, 1.0);
                if a > 0.01 {
                    self.blend_rgb(px, py, color.0, color.1, color.2, (a * 255.0).round() as u8);
                }
            }
        }
    }

    fn fill_rounded_rect(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        radius: i32,
        color: (u8, u8, u8),
    ) {
        let r = radius.min(w / 2).min(h / 2).max(0);
        let r2 = r * r;
        for dy in 0..h {
            for dx in 0..w {
                let mut inside = true;
                if dx < r && dy < r {
                    let rx = r - 1 - dx;
                    let ry = r - 1 - dy;
                    inside = rx * rx + ry * ry <= r2;
                } else if dx >= w - r && dy < r {
                    let rx = dx - (w - r);
                    let ry = r - 1 - dy;
                    inside = rx * rx + ry * ry <= r2;
                } else if dx < r && dy >= h - r {
                    let rx = r - 1 - dx;
                    let ry = dy - (h - r);
                    inside = rx * rx + ry * ry <= r2;
                } else if dx >= w - r && dy >= h - r {
                    let rx = dx - (w - r);
                    let ry = dy - (h - r);
                    inside = rx * rx + ry * ry <= r2;
                }
                if inside {
                    self.set_rgb565(x + dx, y + dy, color.0, color.1, color.2);
                }
            }
        }
    }

    fn blit_image_fit(&mut self, img: &RgbImage, ox: i32, oy: i32, dw: i32, dh: i32) {
        if img.w == 0 || img.h == 0 || dw <= 0 || dh <= 0 {
            return;
        }
        for y in 0..dh {
            let src_y = ((y as usize) * img.h) / (dh as usize);
            let row_off = src_y * img.w * 3;
            for x in 0..dw {
                let src_x = ((x as usize) * img.w) / (dw as usize);
                let si = row_off + src_x * 3;
                self.set_rgb565(ox + x, oy + y, img.data[si], img.data[si + 1], img.data[si + 2]);
            }
        }
    }

    fn draw_text_line(
        &mut self,
        font: &FontRef<'static>,
        text: &str,
        size: f32,
        x_start: i32,
        baseline_y: i32,
        color: (u8, u8, u8),
    ) {
        let scale = PxScale::from(size);
        let scaled = font.as_scaled(scale);
        let mut cursor = x_start as f32;
        let mut prev = None;
        for ch in text.chars() {
            let gid = scaled.glyph_id(ch);
            if let Some(p) = prev {
                cursor += scaled.kern(p, gid);
            }
            let glyph = gid.with_scale_and_position(scale, ab_glyph::point(cursor, baseline_y as f32));
            if let Some(outlined) = font.outline_glyph(glyph) {
                let bounds = outlined.px_bounds();
                let bx = bounds.min.x as i32;
                let by = bounds.min.y as i32;
                outlined.draw(|gx, gy, cov| {
                    let a = (cov * 255.0).round().clamp(0.0, 255.0) as u8;
                    if a > 8 {
                        self.blend_rgb(bx + gx as i32, by + gy as i32, color.0, color.1, color.2, a);
                    }
                });
            }
            cursor += scaled.h_advance(gid);
            prev = Some(gid);
        }
    }
}

fn parse_hex_rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let s = hex.trim().trim_start_matches('#');
    if s.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some((r, g, b))
}

fn measure_width(font: &FontRef<'static>, text: &str, size: f32) -> f32 {
    let scaled = font.as_scaled(PxScale::from(size));
    let mut w = 0.0f32;
    let mut prev = None;
    for ch in text.chars() {
        let gid = scaled.glyph_id(ch);
        if let Some(p) = prev {
            w += scaled.kern(p, gid);
        }
        w += scaled.h_advance(gid);
        prev = Some(gid);
    }
    w
}

fn wrap_lines(font: &FontRef<'static>, text: &str, size: f32, max_w: f32, max_lines: usize) -> Vec<String> {
    let mut out = Vec::new();
    for para in text.split('\n') {
        let trimmed = para.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut cur = String::new();
        for ch in trimmed.chars() {
            let mut candidate = cur.clone();
            candidate.push(ch);
            if !cur.is_empty() && measure_width(font, &candidate, size) > max_w {
                out.push(cur.trim_end().to_string());
                if out.len() >= max_lines {
                    return out;
                }
                cur.clear();
                if ch != ' ' {
                    cur.push(ch);
                }
            } else {
                cur.push(ch);
            }
        }
        if !cur.trim().is_empty() {
            out.push(cur.trim_end().to_string());
            if out.len() >= max_lines {
                return out;
            }
        }
    }
    out
}

fn format_remaining(ms: i64) -> String {
    let diff_sec = (ms.max(0) + 500) / 1000;
    let h = diff_sec / 3600;
    let m = (diff_sec % 3600) / 60;
    let s = diff_sec % 60;
    if h > 0 {
        format!("{h}h {m:02}m")
    } else {
        format!("{m:02}:{s:02}")
    }
}

fn decode_image_bytes(bytes: &[u8]) -> Option<RgbImage> {
    if bytes.len() < 8 {
        return None;
    }
    // JPEG magic: FF D8
    if bytes[0] == 0xFF && bytes[1] == 0xD8 {
        let mut dec = jpeg_decoder::Decoder::new(Cursor::new(bytes));
        dec.read_info().ok()?;
        let info = dec.info()?;
        if info.width == 0 || info.height == 0 || (info.width as u32) * (info.height as u32) > 4_000_000 {
            return None;
        }
        let pixels = dec.decode().ok()?;
        let out_info = info;
        let w = out_info.width as usize;
        let h = out_info.height as usize;
        let rgb = match out_info.pixel_format {
            jpeg_decoder::PixelFormat::RGB24 => pixels,
            jpeg_decoder::PixelFormat::L8 => {
                let mut v = Vec::with_capacity(w * h * 3);
                for g in pixels {
                    v.extend_from_slice(&[g, g, g]);
                }
                v
            }
            jpeg_decoder::PixelFormat::CMYK32 => {
                let mut v = Vec::with_capacity(w * h * 3);
                for px in pixels.chunks_exact(4) {
                    let c = px[0] as f32 / 255.0;
                    let m = px[1] as f32 / 255.0;
                    let y = px[2] as f32 / 255.0;
                    let k = px[3] as f32 / 255.0;
                    v.push((255.0 * (1.0 - c) * (1.0 - k)) as u8);
                    v.push((255.0 * (1.0 - m) * (1.0 - k)) as u8);
                    v.push((255.0 * (1.0 - y) * (1.0 - k)) as u8);
                }
                v
            }
            _ => return None,
        };
        return Some(RgbImage { w, h, data: rgb });
    }
    // PNG magic: 89 50 4E 47
    if &bytes[..4] == b"\x89PNG" {
        let dec = png::Decoder::new(Cursor::new(bytes));
        let mut reader = dec.read_info().ok()?;
        let info = reader.info();
        if info.width == 0 || info.height == 0 || info.width * info.height > 2_000_000 {
            return None;
        }
        let mut buf = vec![0u8; reader.output_buffer_size()];
        let out_info = reader.next_frame(&mut buf).ok()?;
        let raw = &buf[..out_info.buffer_size()];
        let w = out_info.width as usize;
        let h = out_info.height as usize;
        let rgb = match out_info.color_type {
            png::ColorType::Rgb => raw.to_vec(),
            png::ColorType::Rgba => {
                let mut v = Vec::with_capacity(w * h * 3);
                for px in raw.chunks_exact(4) {
                    let a = px[3] as u16;
                    v.push((px[0] as u16 * a / 255) as u8);
                    v.push((px[1] as u16 * a / 255) as u8);
                    v.push((px[2] as u16 * a / 255) as u8);
                }
                v
            }
            png::ColorType::Grayscale => {
                let mut v = Vec::with_capacity(w * h * 3);
                for &g in raw {
                    v.extend_from_slice(&[g, g, g]);
                }
                v
            }
            png::ColorType::GrayscaleAlpha => {
                let mut v = Vec::with_capacity(w * h * 3);
                for px in raw.chunks_exact(2) {
                    let g = (px[0] as u16 * px[1] as u16 / 255) as u8;
                    v.extend_from_slice(&[g, g, g]);
                }
                v
            }
            png::ColorType::Indexed => return None,
        };
        return Some(RgbImage { w, h, data: rgb });
    }
    None
}

fn load_a2ui_image(src: &str) -> Option<RgbImage> {
    let trimmed = src.trim();
    if let Some((_, b64)) = trimmed.strip_prefix("data:image/").and_then(|s| s.split_once(',')) {
        if b64.len() > MAX_IMAGE_BYTES * 2 {
            return None;
        }
        let bytes = B64.decode(b64.trim()).ok()?;
        return decode_image_bytes(&bytes);
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        let bytes = crate::net::fetch_http_bytes(trimmed, MAX_IMAGE_BYTES).ok()?;
        return decode_image_bytes(&bytes);
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Align {
    Start,
    Center,
    End,
}

fn parse_align(raw: Option<&str>, fallback: Align) -> Align {
    match raw.map(str::trim) {
        Some("center") => Align::Center,
        Some("end") => Align::End,
        Some("start") => Align::Start,
        _ => fallback,
    }
}

#[inline]
fn aligned_x(box_x: i32, container_w: i32, elem_w: i32, align: Align) -> i32 {
    match align {
        Align::Start => box_x,
        Align::Center => box_x + (container_w - elem_w) / 2,
        Align::End => box_x + container_w - elem_w,
    }
}

fn fit_dims(src_w: usize, src_h: usize, max_w: i32, max_h: i32) -> (i32, i32) {
    if src_w == 0 || src_h == 0 || max_w <= 0 || max_h <= 0 {
        return (0, 0);
    }
    let sx = max_w as f32 / src_w as f32;
    let sy = max_h as f32 / src_h as f32;
    let scale = sx.min(sy);
    let dw = ((src_w as f32 * scale).round() as i32).clamp(1, max_w);
    let dh = ((src_h as f32 * scale).round() as i32).clamp(1, max_h);
    (dw, dh)
}

enum RawBlock {
    Text { text: String, variant: String, color: (u8, u8, u8), align: Align },
    Image { url: String, align: Align },
    BadgeRow { items: Vec<String>, color: (u8, u8, u8), align: Align },
    Progress { label: String, value: u8, color: (u8, u8, u8) },
    ListItem { title: String, trailing: String, color: (u8, u8, u8) },
    Divider,
}

enum Block {
    Text { lines: Vec<(String, i32)>, size: f32, line_h: i32, color: (u8, u8, u8), align: Align, width: i32 },
    Image { img_idx: usize, dw: i32, dh: i32, align: Align },
    BadgeRow { rows: Vec<(Vec<(String, i32)>, i32)>, color: (u8, u8, u8), align: Align, width: i32 },
    Progress { label: String, value: u8, color: (u8, u8, u8) },
    ListItem { title: String, trailing: String, color: (u8, u8, u8) },
    Divider,
}

fn block_height(b: &Block) -> i32 {
    match b {
        Block::Text { lines, line_h, .. } => (lines.len() as i32) * *line_h,
        Block::Image { dh, .. } => *dh,
        Block::BadgeRow { rows, .. } => {
            if rows.is_empty() {
                0
            } else {
                (rows.len() as i32) * 24 + ((rows.len() as i32) - 1) * 5
            }
        }
        Block::Progress { .. } => 30,
        Block::ListItem { .. } => 26,
        Block::Divider => 9,
    }
}

fn block_width(b: &Block) -> i32 {
    match b {
        Block::Text { width, .. } => *width,
        Block::Image { dw, .. } => *dw,
        Block::BadgeRow { width, .. } => *width,
        Block::Progress { .. } | Block::ListItem { .. } | Block::Divider => INNER_W,
    }
}

fn collect_component_blocks(
    node: &Value,
    comp_map: &HashMap<&str, &Value>,
    accent: (u8, u8, u8),
    countdown: bool,
    fire_at_ms: Option<i64>,
    now_ms: i64,
    cur_align: Align,
    out: &mut Vec<RawBlock>,
) {
    let comp_type = node.get("component").and_then(Value::as_str).unwrap_or("");
    let id = node.get("id").and_then(Value::as_str).unwrap_or("");
    match comp_type {
        "Column" => {
            let col_align = parse_align(node.get("align").and_then(Value::as_str), cur_align);
            if let Some(children) = node.get("children").and_then(Value::as_array) {
                for ch in children {
                    if let Some(cid) = ch.as_str() {
                        if let Some(child_node) = comp_map.get(cid) {
                            collect_component_blocks(
                                child_node, comp_map, accent, countdown, fire_at_ms, now_ms, col_align, out,
                            );
                        }
                    }
                }
            }
        }
        "Card" => {
            if let Some(cid) = node.get("child").and_then(Value::as_str) {
                if let Some(child_node) = comp_map.get(cid) {
                    collect_component_blocks(
                        child_node, comp_map, accent, countdown, fire_at_ms, now_ms, cur_align, out,
                    );
                }
            }
        }
        "Row" => {
            let row_align = parse_align(node.get("align").and_then(Value::as_str), cur_align);
            let mut kids = Vec::new();
            if let Some(children) = node.get("children").and_then(Value::as_array) {
                for ch in children {
                    if let Some(cid) = ch.as_str() {
                        if let Some(child_node) = comp_map.get(cid) {
                            kids.push(*child_node);
                        }
                    }
                }
            }
            let all_pills = !kids.is_empty()
                && kids.iter().all(|k| {
                    matches!(
                        k.get("component").and_then(Value::as_str),
                        Some("Badge") | Some("Metric")
                    )
                });
            if all_pills {
                let mut items = Vec::new();
                for k in kids {
                    match k.get("component").and_then(Value::as_str).unwrap_or("") {
                        "Badge" => {
                            let text = k.get("text").and_then(Value::as_str).unwrap_or("").trim();
                            if !text.is_empty() && items.len() < 4 {
                                items.push(text.to_string());
                            }
                        }
                        "Metric" => {
                            let val = k.get("value").and_then(Value::as_str).unwrap_or("").trim();
                            let lbl = k.get("label").and_then(Value::as_str).unwrap_or("").trim();
                            if !val.is_empty() && items.len() < 4 {
                                items.push(if lbl.is_empty() {
                                    val.to_string()
                                } else {
                                    format!("{lbl} {val}")
                                });
                            }
                        }
                        _ => {}
                    }
                }
                if !items.is_empty() {
                    out.push(RawBlock::BadgeRow { items, color: accent, align: row_align });
                }
            } else {
                for k in kids {
                    collect_component_blocks(
                        k, comp_map, accent, countdown, fire_at_ms, now_ms, row_align, out,
                    );
                }
            }
        }
        "Text" => {
            let raw = node.get("text").and_then(Value::as_str).unwrap_or("").trim();
            let text = if countdown && id == "headline" {
                if let Some(target_ms) = fire_at_ms {
                    format_remaining(target_ms - now_ms)
                } else {
                    raw.to_string()
                }
            } else {
                raw.to_string()
            };
            if text.is_empty() {
                return;
            }
            let variant = node.get("variant").and_then(Value::as_str).unwrap_or("body");
            let color = node
                .get("color")
                .and_then(Value::as_str)
                .and_then(parse_hex_rgb)
                .unwrap_or(match variant {
                    "caption" => (0x9c, 0xa3, 0xaf),
                    "h2" => (0xd1, 0xd5, 0xdb),
                    "body" => (0xe5, 0xe5, 0xea),
                    _ => (0xff, 0xff, 0xff),
                });
            out.push(RawBlock::Text {
                text,
                variant: variant.to_string(),
                color,
                align: cur_align,
            });
        }
        "Image" => {
            if let Some(u) = node.get("url").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                out.push(RawBlock::Image {
                    url: u.to_string(),
                    align: cur_align,
                });
            }
        }
        "Badge" => {
            let text = node.get("text").and_then(Value::as_str).unwrap_or("").trim();
            if !text.is_empty() {
                out.push(RawBlock::BadgeRow {
                    items: vec![text.to_string()],
                    color: accent,
                    align: cur_align,
                });
            }
        }
        "Metric" => {
            let val = node.get("value").and_then(Value::as_str).unwrap_or("").trim();
            let lbl = node.get("label").and_then(Value::as_str).unwrap_or("").trim();
            if !val.is_empty() {
                let entry = if lbl.is_empty() { val.to_string() } else { format!("{lbl} {val}") };
                out.push(RawBlock::BadgeRow {
                    items: vec![entry],
                    color: accent,
                    align: cur_align,
                });
            }
        }
        "Progress" => {
            let lbl = node.get("label").and_then(Value::as_str).unwrap_or("").trim();
            if !lbl.is_empty() {
                let val = node.get("value").and_then(Value::as_u64).unwrap_or(0).min(100) as u8;
                let col = node.get("color").and_then(Value::as_str).and_then(parse_hex_rgb).unwrap_or(accent);
                out.push(RawBlock::Progress {
                    label: lbl.to_string(),
                    value: val,
                    color: col,
                });
            }
        }
        "ListItem" => {
            let title = node.get("title").and_then(Value::as_str).unwrap_or("").trim();
            if !title.is_empty() {
                let trailing = node
                    .get("trailing")
                    .or_else(|| node.get("badge"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                let col = node.get("color").and_then(Value::as_str).and_then(parse_hex_rgb).unwrap_or(accent);
                out.push(RawBlock::ListItem {
                    title: title.to_string(),
                    trailing: trailing.to_string(),
                    color: col,
                });
            }
        }
        "Divider" => {
            out.push(RawBlock::Divider);
        }
        _ => {}
    }
}

fn layout_badge_rows(f: &FontRef<'static>, items: &[String]) -> (Vec<(Vec<(String, i32)>, i32)>, i32) {
    let size = 14.0f32;
    let gap_x = 6i32;
    let mut rows: Vec<(Vec<(String, i32)>, i32)> = Vec::new();
    let mut cur: Vec<(String, i32)> = Vec::new();
    let mut cur_w = 0i32;
    let mut max_w = 0i32;

    for item in items {
        let tw = measure_width(f, item, size).ceil() as i32;
        let pw = (tw + 14).min(INNER_W);
        let next_w = if cur.is_empty() { pw } else { cur_w + gap_x + pw };
        if !cur.is_empty() && next_w > INNER_W {
            max_w = max_w.max(cur_w);
            rows.push((std::mem::take(&mut cur), cur_w));
            cur_w = pw;
        } else {
            cur_w = next_w;
        }
        cur.push((item.clone(), pw));
    }
    if !cur.is_empty() {
        max_w = max_w.max(cur_w);
        rows.push((cur, cur_w));
    }
    (rows, max_w)
}

fn measure_blocks(
    f: &FontRef<'static>,
    raw_blocks: &[RawBlock],
    images: &[Option<RgbImage>],
    kind: &str,
    hero_size: f32,
    hero_line_h: i32,
    standby_img_max_h: i32,
) -> Vec<Block> {
    let has_img = raw_blocks.iter().any(|b| matches!(b, RawBlock::Image { .. }));
    let has_non_img = raw_blocks.iter().any(|b| !matches!(b, RawBlock::Image { .. }));
    let is_standby = kind == "standby";

    // Measure non-image text/content first so picture flashcards can size the photo cleanly.
    let mut text_blocks_est_h = 0i32;
    for rb in raw_blocks {
        if let RawBlock::Text { text, variant, .. } = rb {
            let (size, line_h, max_lines) = match variant.as_str() {
                "hero" => (hero_size, hero_line_h, 2),
                "h1" => (
                    if has_img && !is_standby { 24.0 } else { 30.0 },
                    if has_img && !is_standby { 28 } else { 35 },
                    3,
                ),
                "h2" => (
                    if has_img && !is_standby { 17.0 } else { 20.0 },
                    if has_img && !is_standby { 21 } else { 25 },
                    3,
                ),
                "caption" => (15.0, 19, 2),
                _ => (18.0, 23, 4),
            };
            let lines = wrap_lines(f, text, size, INNER_W as f32, max_lines);
            text_blocks_est_h += (lines.len() as i32) * line_h + 6;
        }
    }

    let mut blocks = Vec::with_capacity(raw_blocks.len());
    let mut img_cursor = 0usize;
    for rb in raw_blocks {
        match rb {
            RawBlock::Image { align, .. } => {
                let idx = img_cursor;
                img_cursor += 1;
                if let Some(Some(img)) = images.get(idx) {
                    let (max_w, max_h) = if is_standby {
                        (112, standby_img_max_h)
                    } else if !has_non_img {
                        (INNER_W, H as i32 - 24)
                    } else {
                        (INNER_W, (H as i32 - 28 - text_blocks_est_h).clamp(72, 146))
                    };
                    let (dw, dh) = fit_dims(img.w, img.h, max_w, max_h);
                    if dw > 0 && dh > 0 {
                        blocks.push(Block::Image { img_idx: idx, dw, dh, align: *align });
                    }
                }
            }
            RawBlock::Text { text, variant, color, align } => {
                let (size, line_h, max_lines) = match variant.as_str() {
                    "hero" => (hero_size, hero_line_h, 2),
                    "h1" => (
                        if has_img && !is_standby { 24.0 } else { 30.0 },
                        if has_img && !is_standby { 28 } else { 35 },
                        3,
                    ),
                    "h2" => (
                        if has_img && !is_standby { 17.0 } else { 20.0 },
                        if has_img && !is_standby { 21 } else { 25 },
                        3,
                    ),
                    "caption" => (15.0, 19, 2),
                    _ => (18.0, 23, 4),
                };
                let raw_lines = wrap_lines(f, text, size, INNER_W as f32, max_lines);
                if !raw_lines.is_empty() {
                    let mut width = 0i32;
                    let lines = raw_lines
                        .into_iter()
                        .map(|l| {
                            let lw = measure_width(f, &l, size).round() as i32;
                            width = width.max(lw);
                            (l, lw)
                        })
                        .collect();
                    blocks.push(Block::Text {
                        lines,
                        size,
                        line_h,
                        color: *color,
                        align: *align,
                        width,
                    });
                }
            }
            RawBlock::BadgeRow { items, color, align } => {
                let (rows, width) = layout_badge_rows(f, items);
                if !rows.is_empty() {
                    blocks.push(Block::BadgeRow {
                        rows,
                        color: *color,
                        align: *align,
                        width,
                    });
                }
            }
            RawBlock::Progress { label, value, color } => {
                blocks.push(Block::Progress {
                    label: label.clone(),
                    value: *value,
                    color: *color,
                });
            }
            RawBlock::ListItem { title, trailing, color } => {
                blocks.push(Block::ListItem {
                    title: title.clone(),
                    trailing: trailing.clone(),
                    color: *color,
                });
            }
            RawBlock::Divider => blocks.push(Block::Divider),
        }
    }
    blocks
}

fn measure_total_height(blocks: &[Block], gap: i32) -> i32 {
    let mut total = 0i32;
    let mut count = 0i32;
    for b in blocks {
        let bh = block_height(b);
        if bh <= 0 {
            continue;
        }
        if count > 0 {
            total += gap;
        }
        total += bh;
        count += 1;
    }
    total
}

/// Render an A2UI v1.0 `show_card` envelope directly on the ESP32-S3 into a 240x240 RGB565 frame.
pub fn render_card(envelope: &Value, now_ms: i64) -> Option<RenderedCard> {
    let f = font()?;
    let comps = envelope
        .pointer("/a2ui/createSurface/components")
        .and_then(Value::as_array)?;
    let kind = envelope
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("notice")
        .to_string();
    let sticky = envelope.get("sticky").and_then(Value::as_bool).unwrap_or(false);
    let ttl_secs = envelope.get("ttlSecs").and_then(Value::as_u64).unwrap_or(25);
    let countdown = envelope.get("countdown").and_then(Value::as_bool).unwrap_or(false);
    let fire_at_ms = envelope.get("fireAtMs").and_then(Value::as_i64);
    let accent = envelope
        .pointer("/a2ui/createSurface/dataModel/accent")
        .and_then(Value::as_str)
        .and_then(parse_hex_rgb)
        .unwrap_or((0x3b, 0x82, 0xf6));

    let mut comp_map: HashMap<&str, &Value> = HashMap::with_capacity(comps.len());
    for c in comps {
        if let Some(id) = c.get("id").and_then(Value::as_str) {
            comp_map.insert(id, c);
        }
    }

    let mut raw_blocks = Vec::new();
    if let Some(root) = comp_map.get("root") {
        collect_component_blocks(
            root, &comp_map, accent, countdown, fire_at_ms, now_ms, Align::Start, &mut raw_blocks,
        );
    } else {
        for c in comps {
            let ct = c.get("component").and_then(Value::as_str).unwrap_or("");
            if !matches!(ct, "Column" | "Row" | "Card") {
                collect_component_blocks(
                    c, &comp_map, accent, countdown, fire_at_ms, now_ms, Align::Start, &mut raw_blocks,
                );
            }
        }
    }

    let mut images: Vec<Option<RgbImage>> = Vec::new();
    for rb in &raw_blocks {
        if let RawBlock::Image { url, .. } = rb {
            images.push(load_a2ui_image(url));
        }
    }

    // Pass 1: standard sizing; tighten gap or shrink hero/standby art if tall card would clip.
    let mut gap = 6i32;
    let mut blocks = measure_blocks(f, &raw_blocks, &images, &kind, 54.0, 58, 62);
    let mut total_h = measure_total_height(&blocks, gap);
    if total_h > H as i32 - 16 {
        gap = 3;
        total_h = measure_total_height(&blocks, gap);
    }
    if total_h > H as i32 - 12 {
        blocks = measure_blocks(f, &raw_blocks, &images, &kind, 44.0, 48, 52);
        total_h = measure_total_height(&blocks, gap);
    }

    let mut container_w = 0i32;
    for b in &blocks {
        container_w = container_w.max(block_width(b));
    }
    container_w = container_w.clamp(1, INNER_W);
    let box_x = ((W as i32 - container_w) / 2).max(PAD_X);
    let mut y = ((H as i32 - total_h) / 2).max(8);

    let mut canvas = Canvas::new_black();
    for b in &blocks {
        let bh = block_height(b);
        if bh <= 0 {
            continue;
        }
        if y + bh > H as i32 - 4 && y > 8 {
            break;
        }
        y += draw_block(&mut canvas, f, b, &images, box_x, container_w, y) + gap;
    }

    Some(RenderedCard {
        rgb565_be: canvas.px,
        kind,
        ttl_secs,
        sticky,
        countdown,
    })
}

fn draw_block(
    canvas: &mut Canvas,
    f: &FontRef<'static>,
    block: &Block,
    images: &[Option<RgbImage>],
    box_x: i32,
    container_w: i32,
    y: i32,
) -> i32 {
    match block {
        Block::Image { img_idx, dw, dh, align } => {
            if let Some(Some(img)) = images.get(*img_idx) {
                let ox = aligned_x(box_x, container_w, *dw, *align);
                canvas.blit_image_fit(img, ox, y, *dw, *dh);
            }
            *dh
        }
        Block::Text { lines, size, line_h, color, align, .. } => {
            let scaled = f.as_scaled(PxScale::from(*size));
            let ascent = scaled.ascent().round() as i32;
            let mut cy = y;
            for (line, lw) in lines {
                let x = aligned_x(box_x, container_w, *lw, *align);
                canvas.draw_text_line(f, line, *size, x, cy + ascent, *color);
                cy += *line_h;
            }
            (lines.len() as i32) * *line_h
        }
        Block::BadgeRow { rows, color, align, .. } => {
            let size = 14.0f32;
            let scaled = f.as_scaled(PxScale::from(size));
            let ascent = scaled.ascent().round() as i32;
            let mut cy = y;
            for (r_idx, (pills, row_w)) in rows.iter().enumerate() {
                let mut x = aligned_x(box_x, container_w, *row_w, *align);
                for (item, pw) in pills {
                    // Swiss rectilinear 1px hairline badge frame (zero rounded fill)
                    canvas.fill_rect(x, cy, *pw, 1, *color);
                    canvas.fill_rect(x, cy + 23, *pw, 1, *color);
                    canvas.fill_rect(x, cy, 1, 24, *color);
                    canvas.fill_rect(x + *pw - 1, cy, 1, 24, *color);
                    canvas.draw_text_line(f, item, size, x + 7, cy + 4 + ascent, *color);
                    x += *pw + 6;
                }
                cy += 24;
                if r_idx + 1 < rows.len() {
                    cy += 5;
                }
            }
            cy - y
        }
        Block::Progress { label, value, color } => {
            let size = 15.0f32;
            let scaled = f.as_scaled(PxScale::from(size));
            let ascent = scaled.ascent().round() as i32;
            canvas.draw_text_line(f, label, size, box_x, y + ascent, (0xd1, 0xd5, 0xdb));
            let pct_str = format!("{value}%");
            let pw = measure_width(f, &pct_str, size).ceil() as i32;
            canvas.draw_text_line(f, &pct_str, size, box_x + container_w - pw, y + ascent, *color);
            // Swiss 2px rectilinear progress track
            canvas.fill_rect(box_x, y + 23, container_w, 2, (0x30, 0x33, 0x3a));
            let fill_w = (container_w * (*value as i32)) / 100;
            if fill_w > 0 {
                canvas.fill_rect(box_x, y + 23, fill_w.max(2), 2, *color);
            }
            30
        }
        Block::ListItem { title, trailing, color } => {
            let size = 18.0f32;
            let scaled = f.as_scaled(PxScale::from(size));
            let ascent = scaled.ascent().round() as i32;
            canvas.draw_text_line(f, title, size, box_x, y + ascent, (0xf5, 0xf5, 0xf7));
            if !trailing.is_empty() {
                let tw = measure_width(f, trailing, size).ceil() as i32;
                canvas.draw_text_line(f, trailing, size, box_x + container_w - tw, y + ascent, *color);
            }
            26
        }
        Block::Divider => {
            canvas.fill_rect(box_x, y + 4, container_w, 1, (0x27, 0x27, 0x2a));
            9
        }
    }
}

fn draw_centered_text(canvas: &mut Canvas, f: &FontRef<'static>, text: &str, size: f32, top_y: i32, color: (u8, u8, u8)) {
    let scaled = f.as_scaled(PxScale::from(size));
    let ascent = scaled.ascent().round() as i32;
    let lw = measure_width(f, text, size).round() as i32;
    let x = ((canvas.w as i32 - lw) / 2).max(PAD_X);
    canvas.draw_text_line(f, text, size, x, top_y + ascent, color);
}

fn draw_speak_eq_bars(canvas: &mut Canvas, lv: u8) {
    const WEIGHTS: [f32; 5] = [0.45, 0.78, 1.0, 0.78, 0.45];
    let bar_w = 12i32;
    let gap = 10i32;
    let total_w = 5 * bar_w + 4 * gap;
    let start_x = (canvas.w as i32 - total_w) / 2;
    let center_y = canvas.h as i32 / 2;
    let norm = (lv as f32 / 255.0).clamp(0.0, 1.0);
    let max_h = (canvas.h as i32 - 8).max(20) as f32;
    for (i, w_fac) in WEIGHTS.iter().enumerate() {
        let h = (12.0 + norm * (max_h - 12.0) * *w_fac).round() as i32;
        let x = start_x + (i as i32) * (bar_w + gap);
        let y = center_y - h / 2;
        let color = if i == 2 {
            (0xff, 0xff, 0xff)
        } else {
            (0x38, 0xbd, 0xf8)
        };
        canvas.fill_rounded_rect(x, y, bar_w, h, bar_w / 2, color);
    }
}

/// Render only the 60px equalizer strip for fast, stutter-free `Speak(lv)` updates over SPI.
pub fn render_speak_eq_band(lv: u8) -> Vec<u8> {
    let mut band = Canvas::new_black_sized(W, SPEAK_EQ_H as usize);
    draw_speak_eq_bars(&mut band, lv);
    band.px
}

/// Render a full 240x240 centered status frame replacing the legacy bottom indicator bar.
pub fn render_status_frame(state: IndicatorState) -> Vec<u8> {
    let mut canvas = Canvas::new_black();
    if matches!(state, IndicatorState::Idle) {
        return canvas.px;
    }

    let cx = (W as f32) * 0.5;
    let icon_cy = 100.0f32;
    let label_y = 148i32;
    let sub_y = 178i32;

    match state {
        IndicatorState::Idle => {}
        IndicatorState::Setup => {
            canvas.stroke_ring(cx, icon_cy, 22.0, 3.5, (0x64, 0x74, 0x8b));
            canvas.fill_circle(cx, icon_cy, 7.0, (0x38, 0xbd, 0xf8));
            if let Some(f) = font() {
                draw_centered_text(&mut canvas, f, "Setup", 24.0, label_y, (0xf5, 0xf5, 0xf7));
                draw_centered_text(&mut canvas, f, "Connect Wi-Fi & Server", 15.0, sub_y, (0x94, 0xa3, 0xb8));
            }
        }
        IndicatorState::Connecting => {
            for (dx, r) in [(-22.0, 6.0), (0.0, 7.5), (22.0, 6.0)] {
                canvas.fill_circle(cx + dx, icon_cy, r, (0xf5, 0x9e, 0x0b));
            }
            if let Some(f) = font() {
                draw_centered_text(&mut canvas, f, "Connecting", 24.0, label_y, (0xf5, 0xf5, 0xf7));
                draw_centered_text(&mut canvas, f, "Voice", 16.0, sub_y, (0xf5, 0x9e, 0x0b));
            }
        }
        IndicatorState::Listen => {
            canvas.stroke_ring(cx, icon_cy, 30.0, 2.5, (0x1e, 0x4e, 0x6b));
            canvas.stroke_ring(cx, icon_cy, 20.0, 3.5, (0x38, 0xbd, 0xf8));
            canvas.fill_circle(cx, icon_cy, 9.0, (0x7d, 0xd3, 0xfc));
            if let Some(f) = font() {
                draw_centered_text(&mut canvas, f, "Listening", 24.0, label_y, (0xff, 0xff, 0xff));
                draw_centered_text(&mut canvas, f, "Speak now", 16.0, sub_y, (0x38, 0xbd, 0xf8));
            }
        }
        IndicatorState::Think => {
            for (dx, color) in [
                (-22.0, (0xb4, 0x53, 0x09)),
                (0.0, (0xf5, 0x9e, 0x0b)),
                (22.0, (0xfc, 0xd3, 0x4d)),
            ] {
                canvas.fill_circle(cx + dx, icon_cy, 7.5, color);
            }
            if let Some(f) = font() {
                draw_centered_text(&mut canvas, f, "Thinking", 24.0, label_y, (0xff, 0xff, 0xff));
            }
        }
        IndicatorState::Speak(lv) => {
            let eq = render_speak_eq_band(lv);
            let dst_off = (SPEAK_EQ_Y0 as usize) * W * 2;
            canvas.px[dst_off..dst_off + eq.len()].copy_from_slice(&eq);
            if let Some(f) = font() {
                draw_centered_text(&mut canvas, f, "Speaking", 24.0, label_y, (0xff, 0xff, 0xff));
            }
        }
        IndicatorState::Muted => {
            let red = (0xef, 0x44, 0x44);
            canvas.stroke_ring(cx, icon_cy, 23.0, 4.0, red);
            canvas.draw_thick_line(cx - 15.0, icon_cy + 15.0, cx + 15.0, icon_cy - 15.0, 4.0, red);
            if let Some(f) = font() {
                draw_centered_text(&mut canvas, f, "Muted", 24.0, label_y, (0xff, 0xff, 0xff));
                draw_centered_text(&mut canvas, f, "Mic off", 16.0, sub_y, red);
            }
        }
        IndicatorState::Error => {
            let red = (0xef, 0x44, 0x44);
            canvas.stroke_ring(cx, icon_cy, 23.0, 4.0, red);
            canvas.draw_thick_line(cx, icon_cy - 11.0, cx, icon_cy + 3.0, 4.5, red);
            canvas.fill_circle(cx, icon_cy + 11.5, 2.8, red);
            if let Some(f) = font() {
                draw_centered_text(&mut canvas, f, "Error", 24.0, label_y, (0xff, 0xff, 0xff));
                draw_centered_text(&mut canvas, f, "Check connection", 15.0, sub_y, red);
            }
        }
    }

    canvas.px
}

/// Pure A2UI v1.0 demo card for local serial verification (`DEMO`).
pub fn demo_card() -> Value {
    json!({
        "type": "show_card",
        "kind": "notice",
        "sticky": false,
        "ttlSecs": 30,
        "a2ui": {
            "version": "1.0",
            "createSurface": {
                "surfaceId": "main",
                "catalogId": "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json",
                "dataModel": { "accent": "#38BDF8" },
                "components": [
                    { "id": "eyebrow", "component": "Text", "text": "A2UI v1.0", "variant": "caption", "color": "#9CA3AF" },
                    { "id": "title", "component": "Text", "text": "你好，Mayphus！", "variant": "h1", "color": "#FFFFFF" },
                    { "id": "body", "component": "Text", "text": "ESP32-S3 端侧原生渲染", "variant": "body", "color": "#D1D5DB" },
                    { "id": "b0", "component": "Badge", "text": "240×240", "color": "#38BDF8" },
                    { "id": "root", "component": "Column", "children": ["eyebrow", "title", "body", "b0"], "gap": "sm" }
                ]
            }
        }
    })
}
