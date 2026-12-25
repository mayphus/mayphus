//! Native device-side A2UI v1.0 renderer for 240x240 ST7789 pure-black `#000000` displays.
//! Embeds a subsetted Apache-2.0 CJK+Latin TrueType font in Flash XIP (zero RAM copy),
//! decodes JPEG/PNG images into PSRAM, and updates timer countdowns locally every second.

use crate::board::{LCD_HEIGHT, LCD_WIDTH};
use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde_json::{json, Value};
use std::io::Cursor;
use std::sync::OnceLock;

const W: usize = LCD_WIDTH as usize;
const H: usize = LCD_HEIGHT as usize;
const PAD_X: i32 = 12;
const INNER_W: i32 = (W as i32) - PAD_X * 2;
const MAX_IMAGE_BYTES: usize = 512 * 1024;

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
    px: Vec<u8>, // W * H * 2 big-endian RGB565
}

impl Canvas {
    fn new_black() -> Self {
        Self {
            px: vec![0u8; W * H * 2],
        }
    }

    #[inline]
    fn set_rgb565(&mut self, x: i32, y: i32, r: u8, g: u8, b: u8) {
        if x < 0 || y < 0 || x >= W as i32 || y >= H as i32 {
            return;
        }
        let c: u16 = (((r & 0xf8) as u16) << 8) | (((g & 0xfc) as u16) << 3) | ((b as u16) >> 3);
        let be = c.to_be_bytes();
        let idx = (y as usize * W + x as usize) * 2;
        self.px[idx] = be[0];
        self.px[idx + 1] = be[1];
    }

    #[inline]
    fn blend_rgb(&mut self, x: i32, y: i32, r: u8, g: u8, b: u8, alpha: u8) {
        if x < 0 || y < 0 || x >= W as i32 || y >= H as i32 || alpha == 0 {
            return;
        }
        if alpha == 255 {
            self.set_rgb565(x, y, r, g, b);
            return;
        }
        let idx = (y as usize * W + x as usize) * 2;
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
        let x1 = (x + w).min(W as i32);
        let y1 = (y + h).min(H as i32);
        for py in y0..y1 {
            for px in x0..x1 {
                self.set_rgb565(px, py, color.0, color.1, color.2);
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

    fn blit_image_fit(&mut self, img: &RgbImage, box_x: i32, box_y: i32, max_w: i32, max_h: i32) -> i32 {
        if img.w == 0 || img.h == 0 || max_w <= 0 || max_h <= 0 {
            return 0;
        }
        let sx = max_w as f32 / img.w as f32;
        let sy = max_h as f32 / img.h as f32;
        let scale = sx.min(sy);
        let dw = ((img.w as f32 * scale).round() as i32).clamp(1, max_w);
        let dh = ((img.h as f32 * scale).round() as i32).clamp(1, max_h);
        let ox = box_x + (max_w - dw) / 2;
        let oy = box_y + (max_h - dh) / 2;
        for y in 0..dh {
            let src_y = ((y as usize) * img.h) / (dh as usize);
            let row_off = src_y * img.w * 3;
            for x in 0..dw {
                let src_x = ((x as usize) * img.w) / (dw as usize);
                let si = row_off + src_x * 3;
                self.set_rgb565(ox + x, oy + y, img.data[si], img.data[si + 1], img.data[si + 2]);
            }
        }
        dh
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

enum Block {
    Text { lines: Vec<String>, size: f32, line_h: i32, color: (u8, u8, u8) },
    BadgeRow { items: Vec<String>, color: (u8, u8, u8) },
    Progress { label: String, value: u8, color: (u8, u8, u8) },
    ListItem { title: String, trailing: String, color: (u8, u8, u8) },
    Divider,
}

fn block_height(b: &Block) -> i32 {
    match b {
        Block::Text { lines, line_h, .. } => (lines.len() as i32) * *line_h,
        Block::BadgeRow { items, .. } => if items.is_empty() { 0 } else { 26 },
        Block::Progress { .. } => 30,
        Block::ListItem { .. } => 26,
        Block::Divider => 9,
    }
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

    // Check for an Image component first (reserve upper area on picture cards).
    let mut image_src: Option<String> = None;
    for c in comps {
        if c.get("component").and_then(Value::as_str) == Some("Image") {
            if let Some(u) = c.get("url").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                image_src = Some(u.to_string());
                break;
            }
        }
    }
    let decoded_img = image_src.as_deref().and_then(load_a2ui_image);

    let mut blocks: Vec<Block> = Vec::new();
    let mut badge_acc: Vec<String> = Vec::new();
    let mut metric_acc: Vec<(String, String, (u8, u8, u8))> = Vec::new();

    for c in comps {
        let comp_type = c.get("component").and_then(Value::as_str).unwrap_or("");
        let id = c.get("id").and_then(Value::as_str).unwrap_or("");
        match comp_type {
            "Text" => {
                let raw = c.get("text").and_then(Value::as_str).unwrap_or("").trim();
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
                    continue;
                }
                let variant = c.get("variant").and_then(Value::as_str).unwrap_or("body");
                let color = c
                    .get("color")
                    .and_then(Value::as_str)
                    .and_then(parse_hex_rgb)
                    .unwrap_or(match variant {
                        "caption" => (0x9c, 0xa3, 0xaf),
                        "h2" => (0xd1, 0xd5, 0xdb),
                        "body" => (0xe5, 0xe5, 0xea),
                        _ => (0xff, 0xff, 0xff),
                    });
                let (size, line_h, max_lines) = match variant {
                    "hero" => (56.0, 62, 2),
                    "h1" => (if decoded_img.is_some() { 26.0 } else { 32.0 }, if decoded_img.is_some() { 30 } else { 38 }, 3),
                    "h2" => (if decoded_img.is_some() { 18.0 } else { 22.0 }, if decoded_img.is_some() { 22 } else { 27 }, 3),
                    "caption" => (16.0, 20, 2),
                    _ => (20.0, 25, 4),
                };
                let lines = wrap_lines(f, &text, size, INNER_W as f32, max_lines);
                if !lines.is_empty() {
                    blocks.push(Block::Text { lines, size, line_h, color });
                }
            }
            "Metric" => {
                let val = c.get("value").and_then(Value::as_str).unwrap_or("").trim();
                let lbl = c.get("label").and_then(Value::as_str).unwrap_or("").trim();
                if !val.is_empty() {
                    let col = c.get("color").and_then(Value::as_str).and_then(parse_hex_rgb).unwrap_or(accent);
                    metric_acc.push((val.to_string(), lbl.to_string(), col));
                }
            }
            "Badge" => {
                let text = c.get("text").and_then(Value::as_str).unwrap_or("").trim();
                if !text.is_empty() && badge_acc.len() < 4 {
                    badge_acc.push(text.to_string());
                }
            }
            "Progress" => {
                let lbl = c.get("label").and_then(Value::as_str).unwrap_or("").trim();
                if !lbl.is_empty() {
                    let val = c.get("value").and_then(Value::as_u64).unwrap_or(0).min(100) as u8;
                    let col = c.get("color").and_then(Value::as_str).and_then(parse_hex_rgb).unwrap_or(accent);
                    blocks.push(Block::Progress { label: lbl.to_string(), value: val, color: col });
                }
            }
            "ListItem" => {
                let title = c.get("title").and_then(Value::as_str).unwrap_or("").trim();
                if !title.is_empty() {
                    let trailing = c
                        .get("trailing")
                        .or_else(|| c.get("badge"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    let col = c.get("color").and_then(Value::as_str).and_then(parse_hex_rgb).unwrap_or(accent);
                    blocks.push(Block::ListItem { title: title.to_string(), trailing: trailing.to_string(), color: col });
                }
            }
            "Divider" => {
                blocks.push(Block::Divider);
            }
            // Buttons are skipped on non-touch 240x240 TFT; Svg markup degrades gracefully to accompanying text.
            "Button" | "Svg" | "Image" | "Column" | "Row" | "Card" => {}
            _ => {}
        }
    }

    if !metric_acc.is_empty() {
        for (val, lbl, _col) in metric_acc {
            let entry = if lbl.is_empty() { val } else { format!("{lbl} {val}") };
            if badge_acc.len() < 4 {
                badge_acc.push(entry);
            }
        }
    }
    if !badge_acc.is_empty() {
        blocks.push(Block::BadgeRow { items: badge_acc, color: accent });
    }

    let mut canvas = Canvas::new_black();
    let gap = 8i32;

    if let Some(img) = &decoded_img {
        let img_max_h = if blocks.is_empty() { H as i32 - 20 } else { 150 };
        let used_h = canvas.blit_image_fit(img, 10, 10, W as i32 - 20, img_max_h);
        let mut y = 10 + used_h + 10;
        for b in &blocks {
            if y >= H as i32 - 6 {
                break;
            }
            y += draw_block(&mut canvas, f, b, y, true) + 4;
        }
    } else {
        let mut total_h = 0i32;
        for (i, b) in blocks.iter().enumerate() {
            let bh = block_height(b);
            if bh == 0 {
                continue;
            }
            total_h += bh;
            if i + 1 < blocks.len() {
                total_h += gap;
            }
        }
        let mut y = ((H as i32 - total_h) / 2).max(12);
        for b in &blocks {
            let bh = block_height(b);
            if bh == 0 {
                continue;
            }
            if y + bh > H as i32 - 4 && y > 12 {
                break;
            }
            y += draw_block(&mut canvas, f, b, y, false) + gap;
        }
    }

    // Subtle 3px accent bar at bottom edge to indicate active card.
    canvas.fill_rect((W as i32 - 48) / 2, H as i32 - 5, 48, 3, accent);

    Some(RenderedCard {
        rgb565_be: canvas.px,
        kind,
        ttl_secs,
        sticky,
        countdown,
    })
}

fn draw_block(canvas: &mut Canvas, f: &FontRef<'static>, block: &Block, y: i32, center_text: bool) -> i32 {
    match block {
        Block::Text { lines, size, line_h, color } => {
            let scaled = f.as_scaled(PxScale::from(*size));
            let ascent = scaled.ascent().round() as i32;
            let mut cy = y;
            for line in lines {
                let x = if center_text {
                    let lw = measure_width(f, line, *size).round() as i32;
                    ((W as i32 - lw) / 2).max(PAD_X)
                } else {
                    PAD_X
                };
                canvas.draw_text_line(f, line, *size, x, cy + ascent, *color);
                cy += *line_h;
            }
            (lines.len() as i32) * *line_h
        }
        Block::BadgeRow { items, color } => {
            let pill_bg = ((color.0 / 5).max(18), (color.1 / 5).max(18), (color.2 / 5).max(22));
            let size = 14.0f32;
            let scaled = f.as_scaled(PxScale::from(size));
            let ascent = scaled.ascent().round() as i32;
            let mut x = PAD_X;
            for item in items {
                let tw = measure_width(f, item, size).ceil() as i32;
                let pw = (tw + 14).min(INNER_W);
                if x + pw > W as i32 - PAD_X && x > PAD_X {
                    break;
                }
                canvas.fill_rounded_rect(x, y, pw, 24, 12, pill_bg);
                canvas.draw_text_line(f, item, size, x + 7, y + 4 + ascent, *color);
                x += pw + 6;
            }
            26
        }
        Block::Progress { label, value, color } => {
            let size = 15.0f32;
            let scaled = f.as_scaled(PxScale::from(size));
            let ascent = scaled.ascent().round() as i32;
            canvas.draw_text_line(f, label, size, PAD_X, y + ascent, (0xd1, 0xd5, 0xdb));
            let pct_str = format!("{value}%");
            let pw = measure_width(f, &pct_str, size).ceil() as i32;
            canvas.draw_text_line(f, &pct_str, size, W as i32 - PAD_X - pw, y + ascent, *color);
            canvas.fill_rounded_rect(PAD_X, y + 21, INNER_W, 7, 3, (0x27, 0x27, 0x2a));
            let fill_w = (INNER_W * (*value as i32)) / 100;
            if fill_w > 0 {
                canvas.fill_rounded_rect(PAD_X, y + 21, fill_w.max(4), 7, 3, *color);
            }
            30
        }
        Block::ListItem { title, trailing, color } => {
            let size = 18.0f32;
            let scaled = f.as_scaled(PxScale::from(size));
            let ascent = scaled.ascent().round() as i32;
            canvas.draw_text_line(f, title, size, PAD_X, y + ascent, (0xf5, 0xf5, 0xf7));
            if !trailing.is_empty() {
                let tw = measure_width(f, trailing, size).ceil() as i32;
                canvas.draw_text_line(f, trailing, size, W as i32 - PAD_X - tw, y + ascent, *color);
            }
            26
        }
        Block::Divider => {
            canvas.fill_rect(PAD_X, y + 4, INNER_W, 1, (0x27, 0x27, 0x2a));
            9
        }
    }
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
