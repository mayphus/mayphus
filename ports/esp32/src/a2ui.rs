//! Native device-side A2UI v1.0 renderer for 240x240 ST7789 displays with Solar Auto Theme
//! (`#f5f3ee` warm cream daytime, `#0c0d10` dark nighttime), always-on standby idle, and a minimal
//! top-right corner dot indicator composited over the cached base frame.
//! Embeds subsetted Latin (SIL OFL 1.1) + CJK (Apache-2.0) TrueType fonts in Flash XIP (zero RAM copy),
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
const SNTP_VALID_MS: i64 = 1_700_000_000_000;

pub const DOT_X0: i32 = 208;
pub const DOT_Y0: i32 = 4;
pub const DOT_W: i32 = 28;
pub const DOT_H: i32 = 28;

struct FontStack {
    latin: Option<FontRef<'static>>,
    cjk: Option<FontRef<'static>>,
}

impl FontStack {
    fn ascent(&self, size: f32) -> i32 {
        self.latin
            .as_ref()
            .or(self.cjk.as_ref())
            .map(|f| f.as_scaled(PxScale::from(size)).ascent().round() as i32)
            .unwrap_or_else(|| (size * 0.8).round() as i32)
    }

    fn is_loaded(&self) -> bool {
        self.latin.is_some() || self.cjk.is_some()
    }
}

static LATIN_FONT_BYTES: &[u8] = include_bytes!("../assets/font_latin.ttf");
static CJK_FONT_BYTES: &[u8] = include_bytes!("../assets/font_cjk.ttf");
static FONT_STACK: OnceLock<FontStack> = OnceLock::new();

fn fonts() -> &'static FontStack {
    FONT_STACK.get_or_init(|| FontStack {
        latin: FontRef::try_from_slice(LATIN_FONT_BYTES).ok(),
        cjk: FontRef::try_from_slice(CJK_FONT_BYTES).ok(),
    })
}

#[inline]
fn pick_font_and_gid<'a>(
    fs: &'a FontStack,
    ch: char,
) -> Option<(bool, &'a FontRef<'static>, ab_glyph::GlyphId)> {
    if let Some(ref f) = fs.latin {
        let gid = f.glyph_id(ch);
        if gid.0 != 0 {
            return Some((true, f, gid));
        }
    }
    if let Some(ref f) = fs.cjk {
        let gid = f.glyph_id(ch);
        if gid.0 != 0 {
            return Some((false, f, gid));
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SunTimes {
    pub sunrise_min: u16,
    pub sunset_min: u16,
}

impl Default for SunTimes {
    fn default() -> Self {
        Self {
            sunrise_min: 390, // 06:30
            sunset_min: 1110, // 18:30
        }
    }
}

pub fn parse_hhmm_mins(raw: &str) -> Option<u16> {
    let part = raw.trim().rsplit('T').next().unwrap_or(raw.trim());
    let mut segs = part.split(':');
    let h: u16 = segs.next()?.trim().parse().ok()?;
    let m: u16 = segs.next()?.trim().parse().ok()?;
    if h > 23 || m > 59 {
        return None;
    }
    Some(h * 60 + m)
}

pub fn extract_sun_times(envelope: &Value) -> Option<SunTimes> {
    let sr = envelope
        .pointer("/sun/sunrise")
        .or_else(|| envelope.pointer("/weather/today/sunrise"))
        .and_then(Value::as_str)
        .and_then(parse_hhmm_mins)?;
    let ss = envelope
        .pointer("/sun/sunset")
        .or_else(|| envelope.pointer("/weather/today/sunset"))
        .and_then(Value::as_str)
        .and_then(parse_hhmm_mins)?;
    Some(SunTimes {
        sunrise_min: sr,
        sunset_min: ss,
    })
}

pub fn extract_explicit_theme_is_light(envelope: &Value) -> Option<bool> {
    match envelope
        .get("theme")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("light") => Some(true),
        Some("dark") => Some(false),
        _ => None,
    }
}

pub fn resolve_theme_is_light(
    now_ms: i64,
    tz_offset_secs: i64,
    sun: SunTimes,
    fallback_is_light: bool,
) -> bool {
    if now_ms < SNTP_VALID_MS {
        return fallback_is_light;
    }
    let local_secs = now_ms / 1000 + tz_offset_secs;
    let mins = (local_secs.rem_euclid(86_400) / 60) as u16;
    mins >= sun.sunrise_min && mins < sun.sunset_min
}

#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub bg: (u8, u8, u8),
    pub surface: (u8, u8, u8),
    pub text: (u8, u8, u8),
    pub text2: (u8, u8, u8),
    pub muted: (u8, u8, u8),
    pub line: (u8, u8, u8),
    pub line_strong: (u8, u8, u8),
}

impl ThemePalette {
    pub const LIGHT: Self = Self {
        bg: (0xf5, 0xf3, 0xee),
        surface: (0xea, 0xe7, 0xdf),
        text: (0x11, 0x12, 0x14),
        text2: (0x35, 0x38, 0x40),
        muted: (0x58, 0x5b, 0x63),
        line: (0xd5, 0xd3, 0xce),
        line_strong: (0xa7, 0xa6, 0xa3),
    };

    pub const DARK: Self = Self {
        bg: (0x0c, 0x0d, 0x10),
        surface: (0x12, 0x14, 0x1a),
        text: (0xf2, 0xf3, 0xf5),
        text2: (0xc8, 0xcb, 0xd2),
        muted: (0x8f, 0x93, 0x9e),
        line: (0x2a, 0x2c, 0x31),
        line_strong: (0x54, 0x56, 0x5c),
    };

    pub fn for_light(is_light: bool) -> &'static Self {
        if is_light {
            &Self::LIGHT
        } else {
            &Self::DARK
        }
    }
}

pub fn adapt_color(rgb: (u8, u8, u8), is_light: bool, pal: &ThemePalette) -> (u8, u8, u8) {
    if !is_light {
        return rgb;
    }
    match rgb {
        (0xff, 0xff, 0xff)
        | (0xf5, 0xf5, 0xf7)
        | (0xe5, 0xe5, 0xea)
        | (0xe5, 0xe7, 0xeb)
        | (0xf1, 0xf5, 0xf9)
        | (0xf8, 0xfa, 0xfc) => pal.text,
        (0xd1, 0xd5, 0xdb) | (0xd1, 0xd1, 0xd6) | (0xe2, 0xe8, 0xf0) => pal.text2,
        (0x9c, 0xa3, 0xaf) | (0xa1, 0xa1, 0xaa) | (0x8e, 0x8e, 0x93) | (0x94, 0xa3, 0xb8) => {
            pal.muted
        }
        (r, g, b) => (
            ((r as f32) * 0.72 + 16.0 * 0.28).round() as u8,
            ((g as f32) * 0.72 + 18.0 * 0.28).round() as u8,
            ((b as f32) * 0.72 + 22.0 * 0.28).round() as u8,
        ),
    }
}

fn format_temp_c(t: f64) -> String {
    let r = t.round() as i64;
    format!("{r}°")
}

fn rgb_to_rgb565_be(r: u8, g: u8, b: u8) -> [u8; 2] {
    let c: u16 = (((r & 0xf8) as u16) << 8) | (((g & 0xfc) as u16) << 3) | ((b as u16) >> 3);
    c.to_be_bytes()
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
    fn new_filled(w: usize, h: usize, bg: (u8, u8, u8)) -> Self {
        let be = rgb_to_rgb565_be(bg.0, bg.1, bg.2);
        let mut px = Vec::with_capacity(w * h * 2);
        for _ in 0..(w * h) {
            px.push(be[0]);
            px.push(be[1]);
        }
        Self { w, h, px }
    }

    #[inline]
    fn set_rgb565(&mut self, x: i32, y: i32, r: u8, g: u8, b: u8) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return;
        }
        let be = rgb_to_rgb565_be(r, g, b);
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

    fn draw_rect_outline(&mut self, x: i32, y: i32, w: i32, h: i32, color: (u8, u8, u8)) {
        if w <= 0 || h <= 0 {
            return;
        }
        self.fill_rect(x, y, w, 1, color);
        self.fill_rect(x, y + h - 1, w, 1, color);
        self.fill_rect(x, y, 1, h, color);
        self.fill_rect(x + w - 1, y, 1, h, color);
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
        fs: &FontStack,
        text: &str,
        size: f32,
        x_start: i32,
        baseline_y: i32,
        color: (u8, u8, u8),
    ) {
        let scale = PxScale::from(size);
        let mut cursor = x_start as f32;
        let mut prev: Option<(bool, ab_glyph::GlyphId)> = None;
        for ch in text.chars() {
            let Some((is_latin, f, gid)) = pick_font_and_gid(fs, ch) else {
                prev = None;
                continue;
            };
            let scaled = f.as_scaled(scale);
            if let Some((prev_latin, p)) = prev {
                if prev_latin == is_latin {
                    cursor += scaled.kern(p, gid);
                }
            }
            let glyph = gid.with_scale_and_position(scale, ab_glyph::point(cursor, baseline_y as f32));
            if let Some(outlined) = f.outline_glyph(glyph) {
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
            prev = Some((is_latin, gid));
        }
    }
}

fn parse_hex_rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let s = hex.trim().trim_start_matches('#');
    let norm = if s.len() == 3 {
        let mut out = String::with_capacity(6);
        for ch in s.chars() {
            out.push(ch);
            out.push(ch);
        }
        out
    } else if s.len() == 6 {
        s.to_string()
    } else {
        return None;
    };
    let r = u8::from_str_radix(&norm[0..2], 16).ok()?;
    let g = u8::from_str_radix(&norm[2..4], 16).ok()?;
    let b = u8::from_str_radix(&norm[4..6], 16).ok()?;
    Some((r, g, b))
}

fn measure_width(fs: &FontStack, text: &str, size: f32) -> f32 {
    let scale = PxScale::from(size);
    let mut w = 0.0f32;
    let mut prev: Option<(bool, ab_glyph::GlyphId)> = None;
    for ch in text.chars() {
        let Some((is_latin, f, gid)) = pick_font_and_gid(fs, ch) else {
            prev = None;
            continue;
        };
        let scaled = f.as_scaled(scale);
        if let Some((prev_latin, p)) = prev {
            if prev_latin == is_latin {
                w += scaled.kern(p, gid);
            }
        }
        w += scaled.h_advance(gid);
        prev = Some((is_latin, gid));
    }
    w
}

fn wrap_lines(fs: &FontStack, text: &str, size: f32, max_w: f32, max_lines: usize) -> Vec<String> {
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
            if !cur.is_empty() && measure_width(fs, &candidate, size) > max_w {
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

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

fn local_clock_parts(now_ms: i64, tz_offset_secs: i64) -> (String, String) {
    const DOW: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MON: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let local_secs = now_ms / 1000 + tz_offset_secs;
    let days = local_secs.div_euclid(86_400);
    let sod = local_secs.rem_euclid(86_400);
    let hh = sod / 3600;
    let mm = (sod % 3600) / 60;
    let (_year, month, day) = civil_from_days(days);
    let dow = DOW[days.rem_euclid(7) as usize];
    let mon = MON[(month.saturating_sub(1) as usize).min(11)];
    (format!("{hh:02}:{mm:02}"), format!("{dow}, {mon} {day}"))
}

fn decode_image_bytes(bytes: &[u8], bg: (u8, u8, u8)) -> Option<RgbImage> {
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
                    let inv = 255 - a;
                    v.push(((px[0] as u16 * a + bg.0 as u16 * inv) / 255) as u8);
                    v.push(((px[1] as u16 * a + bg.1 as u16 * inv) / 255) as u8);
                    v.push(((px[2] as u16 * a + bg.2 as u16 * inv) / 255) as u8);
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
                    let a = px[1] as u16;
                    let inv = 255 - a;
                    let g = px[0] as u16;
                    v.push(((g * a + bg.0 as u16 * inv) / 255) as u8);
                    v.push(((g * a + bg.1 as u16 * inv) / 255) as u8);
                    v.push(((g * a + bg.2 as u16 * inv) / 255) as u8);
                }
                v
            }
            png::ColorType::Indexed => return None,
        };
        return Some(RgbImage { w, h, data: rgb });
    }
    None
}

fn load_a2ui_image(src: &str, bg: (u8, u8, u8)) -> Option<RgbImage> {
    let trimmed = src.trim();
    if let Some((_, b64)) = trimmed.strip_prefix("data:image/").and_then(|s| s.split_once(',')) {
        if b64.len() > MAX_IMAGE_BYTES * 2 {
            return None;
        }
        let bytes = B64.decode(b64.trim()).ok()?;
        return decode_image_bytes(&bytes, bg);
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        let bytes = crate::net::fetch_http_bytes(trimmed, MAX_IMAGE_BYTES).ok()?;
        return decode_image_bytes(&bytes, bg);
    }
    None
}

fn draw_weather_icon(canvas: &mut Canvas, cx: f32, cy: f32, size: f32, cond: &str, is_light: bool) {
    let low = cond.to_ascii_lowercase();
    let sun_col = if is_light {
        (0xf5, 0x9e, 0x0b)
    } else {
        (0xfb, 0xbf, 0x24)
    };
    let cloud_col = if is_light {
        (0x64, 0x74, 0x8b)
    } else {
        (0xcb, 0xd5, 0xe1)
    };
    let rain_col = if is_light {
        (0x25, 0x63, 0xeb)
    } else {
        (0x60, 0xa5, 0xfa)
    };
    let snow_col = if is_light {
        (0x47, 0x55, 0x69)
    } else {
        (0xe2, 0xe8, 0xf0)
    };

    let draw_sun = |c: &mut Canvas, scx: f32, scy: f32, sr: f32| {
        c.fill_circle(scx, scy, sr, sun_col);
        let r_in = sr * 1.45;
        let r_out = sr * 2.02;
        let thick = (sr * 0.28).max(1.8);
        for i in 0..8 {
            let ang = i as f32 * std::f32::consts::FRAC_PI_4;
            let (sa, ca) = ang.sin_cos();
            c.draw_thick_line(
                scx + ca * r_in,
                scy + sa * r_in,
                scx + ca * r_out,
                scy + sa * r_out,
                thick,
                sun_col,
            );
        }
    };
    let draw_cloud = |c: &mut Canvas, ccx: f32, ccy: f32, s: f32| {
        c.fill_circle(ccx - s * 0.20, ccy + s * 0.04, s * 0.20, cloud_col);
        c.fill_circle(ccx + s * 0.02, ccy - s * 0.10, s * 0.24, cloud_col);
        c.fill_circle(ccx + s * 0.23, ccy + s * 0.06, s * 0.17, cloud_col);
        c.fill_rect(
            (ccx - s * 0.22) as i32,
            (ccy + s * 0.04) as i32,
            (s * 0.45) as i32,
            (s * 0.20) as i32,
            cloud_col,
        );
    };

    if low.contains("rain") || low.contains("drizzle") || low.contains("shower") || low.contains("thunder") || low.contains("storm") {
        draw_cloud(canvas, cx, cy - size * 0.08, size * 0.90);
        let drop_thick = (size * 0.07).max(1.6);
        for dx in [-0.22f32, 0.0, 0.22] {
            let x = cx + size * dx;
            let y = cy + size * 0.20;
            canvas.draw_thick_line(x, y, x - size * 0.05, y + size * 0.16, drop_thick, rain_col);
        }
    } else if low.contains("snow") || low.contains("sleet") || low.contains("ice") {
        draw_cloud(canvas, cx, cy - size * 0.08, size * 0.90);
        for dx in [-0.22f32, 0.0, 0.22] {
            canvas.fill_circle(cx + size * dx, cy + size * 0.28, (size * 0.06).max(1.6), snow_col);
        }
    } else if low.contains("partly") {
        draw_sun(canvas, cx - size * 0.16, cy - size * 0.16, size * 0.18);
        draw_cloud(canvas, cx + size * 0.06, cy + size * 0.06, size * 0.85);
    } else if low.contains("cloud") || low.contains("overcast") || low.contains("fog") || low.contains("mist") {
        draw_cloud(canvas, cx, cy, size * 0.96);
    } else {
        draw_sun(canvas, cx, cy, size * 0.23);
    }
}

fn render_weather_card(
    f: &FontStack,
    envelope: &Value,
    weather: &Value,
    pal: &ThemePalette,
    is_light: bool,
) -> RenderedCard {
    let kind = envelope
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("weather")
        .to_string();
    let sticky = envelope.get("sticky").and_then(Value::as_bool).unwrap_or(false);
    let ttl_secs = envelope.get("ttlSecs").and_then(Value::as_u64).unwrap_or(25);

    let mut canvas = Canvas::new_filled(W, H, pal.bg);
    let location = weather.get("location").and_then(Value::as_str).unwrap_or("Weather");
    let short_loc = location.split(',').next().map(str::trim).unwrap_or(location);
    let cond = weather.get("condition").and_then(Value::as_str).unwrap_or("");
    let temp = weather.get("temperatureC").and_then(Value::as_f64);
    let feels = weather.get("feelsLikeC").and_then(Value::as_f64);
    let hum = weather.get("humidityPct").and_then(Value::as_f64);
    let wind = weather.get("windKmh").and_then(Value::as_f64);
    let temp_str = match temp {
        Some(t) => format_temp_c(t),
        None => "--°".to_string(),
    };

    // Compact 240x240 Swiss weather layout.
    let icon_size = 54.0f32;
    draw_weather_icon(&mut canvas, PAD_X as f32 + 28.0, 52.0, icon_size, cond, is_light);
    let temp_size = 56.0f32;
    let temp_ascent = f.ascent(temp_size);
    canvas.draw_text_line(f, &temp_str, temp_size, PAD_X + 70, 32 + temp_ascent, pal.text);

    let sub = match (cond.is_empty(), feels) {
        (false, Some(fl)) => format!("{cond} · {short_loc} · Feels {}", format_temp_c(fl)),
        (false, None) => format!("{cond} · {short_loc}"),
        (true, _) => short_loc.to_string(),
    };
    let sub_size = 14.0f32;
    let sub_ascent = f.ascent(sub_size);
    let sub_lines = wrap_lines(f, &sub, sub_size, INNER_W as f32, 2);
    let mut sy = 96;
    for line in sub_lines {
        canvas.draw_text_line(f, &line, sub_size, PAD_X, sy + sub_ascent, pal.muted);
        sy += 18;
    }

    let div_y = (sy + 10).max(124);
    canvas.fill_rect(PAD_X, div_y, INNER_W, 1, pal.line);

    let mut tiles: Vec<(&str, String)> = Vec::new();
    if let (Some(lo), Some(hi)) = (
        weather.pointer("/today/lowC").and_then(Value::as_f64),
        weather.pointer("/today/highC").and_then(Value::as_f64),
    ) {
        tiles.push(("TODAY", format!("{}–{}", format_temp_c(lo), format_temp_c(hi))));
    }
    if let Some(r) = weather.pointer("/today/rainProbPct").and_then(Value::as_f64) {
        tiles.push(("RAIN", format!("{r:.0}%")));
    }
    if let Some(hv) = hum {
        tiles.push(("HUMIDITY", format!("{hv:.0}%")));
    }
    if let Some(wv) = wind {
        tiles.push(("WIND", format!("{wv:.0} km/h")));
    }

    let lbl_size = 11.0f32;
    let val_size = 17.0f32;
    let lbl_ascent = f.ascent(lbl_size);
    let val_ascent = f.ascent(val_size);
    let col_w = INNER_W / 2;
    let grid_y0 = div_y + 14;
    for (idx, (lbl, val)) in tiles.iter().take(4).enumerate() {
        let col = (idx % 2) as i32;
        let row = (idx / 2) as i32;
        let tx = PAD_X + col * col_w;
        let ty = grid_y0 + row * 44;
        canvas.draw_text_line(f, lbl, lbl_size, tx, ty + lbl_ascent, pal.muted);
        canvas.draw_text_line(f, val, val_size, tx, ty + 14 + val_ascent, pal.text);
    }

    RenderedCard {
        rgb565_be: canvas.px,
        kind,
        ttl_secs,
        sticky,
        countdown: false,
    }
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
    pal: &ThemePalette,
    is_light: bool,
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
                                child_node, comp_map, accent, pal, is_light, countdown, fire_at_ms, now_ms, col_align, out,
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
                        child_node, comp_map, accent, pal, is_light, countdown, fire_at_ms, now_ms, cur_align, out,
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
                        k, comp_map, accent, pal, is_light, countdown, fire_at_ms, now_ms, row_align, out,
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
                .map(|rgb| adapt_color(rgb, is_light, pal))
                .unwrap_or(match variant {
                    "caption" => pal.muted,
                    "h2" => pal.text2,
                    "body" => pal.text2,
                    _ => pal.text,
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
                let color = node
                    .get("color")
                    .and_then(Value::as_str)
                    .and_then(parse_hex_rgb)
                    .map(|rgb| adapt_color(rgb, is_light, pal))
                    .unwrap_or(accent);
                out.push(RawBlock::BadgeRow {
                    items: vec![text.to_string()],
                    color,
                    align: cur_align,
                });
            }
        }
        "Metric" => {
            let val = node.get("value").and_then(Value::as_str).unwrap_or("").trim();
            let lbl = node.get("label").and_then(Value::as_str).unwrap_or("").trim();
            if !val.is_empty() {
                let color = node
                    .get("color")
                    .and_then(Value::as_str)
                    .and_then(parse_hex_rgb)
                    .map(|rgb| adapt_color(rgb, is_light, pal))
                    .unwrap_or(accent);
                let entry = if lbl.is_empty() { val.to_string() } else { format!("{lbl} {val}") };
                out.push(RawBlock::BadgeRow {
                    items: vec![entry],
                    color,
                    align: cur_align,
                });
            }
        }
        "Progress" => {
            let lbl = node.get("label").and_then(Value::as_str).unwrap_or("").trim();
            if !lbl.is_empty() {
                let val = node.get("value").and_then(Value::as_u64).unwrap_or(0).min(100) as u8;
                let col = node
                    .get("color")
                    .and_then(Value::as_str)
                    .and_then(parse_hex_rgb)
                    .map(|rgb| adapt_color(rgb, is_light, pal))
                    .unwrap_or(accent);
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
                let col = node
                    .get("color")
                    .and_then(Value::as_str)
                    .and_then(parse_hex_rgb)
                    .map(|rgb| adapt_color(rgb, is_light, pal))
                    .unwrap_or(accent);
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

fn layout_badge_rows(f: &FontStack, items: &[String]) -> (Vec<(Vec<(String, i32)>, i32)>, i32) {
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
    f: &FontStack,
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
pub fn render_card(envelope: &Value, now_ms: i64, is_light: bool) -> Option<RenderedCard> {
    let f = fonts();
    if !f.is_loaded() {
        return None;
    }
    let pal = ThemePalette::for_light(is_light);

    if let Some(weather) = envelope.get("weather").filter(|v| v.is_object()) {
        return Some(render_weather_card(f, envelope, weather, pal, is_light));
    }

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
    let raw_accent = envelope
        .pointer("/a2ui/createSurface/dataModel/accent")
        .and_then(Value::as_str)
        .and_then(parse_hex_rgb)
        .unwrap_or((0x3b, 0x82, 0xf6));
    let accent = adapt_color(raw_accent, is_light, pal);

    let mut comp_map: HashMap<&str, &Value> = HashMap::with_capacity(comps.len());
    for c in comps {
        if let Some(id) = c.get("id").and_then(Value::as_str) {
            comp_map.insert(id, c);
        }
    }

    let mut raw_blocks = Vec::new();
    if let Some(root) = comp_map.get("root") {
        collect_component_blocks(
            root, &comp_map, accent, pal, is_light, countdown, fire_at_ms, now_ms, Align::Start, &mut raw_blocks,
        );
    } else {
        for c in comps {
            let ct = c.get("component").and_then(Value::as_str).unwrap_or("");
            if !matches!(ct, "Column" | "Row" | "Card") {
                collect_component_blocks(
                    c, &comp_map, accent, pal, is_light, countdown, fire_at_ms, now_ms, Align::Start, &mut raw_blocks,
                );
            }
        }
    }

    let mut images: Vec<Option<RgbImage>> = Vec::new();
    for rb in &raw_blocks {
        if let RawBlock::Image { url, .. } = rb {
            images.push(load_a2ui_image(url, pal.bg));
        }
    }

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

    let mut canvas = Canvas::new_filled(W, H, pal.bg);
    for b in &blocks {
        let bh = block_height(b);
        if bh <= 0 {
            continue;
        }
        if y + bh > H as i32 - 4 && y > 8 {
            break;
        }
        y += draw_block(&mut canvas, f, b, &images, pal, box_x, container_w, y) + gap;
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
    f: &FontStack,
    block: &Block,
    images: &[Option<RgbImage>],
    pal: &ThemePalette,
    box_x: i32,
    container_w: i32,
    y: i32,
) -> i32 {
    match block {
        Block::Image { img_idx, dw, dh, align } => {
            if let Some(Some(img)) = images.get(*img_idx) {
                let ox = aligned_x(box_x, container_w, *dw, *align);
                canvas.fill_rect(ox - 1, y - 1, *dw + 2, *dh + 2, pal.surface);
                canvas.blit_image_fit(img, ox, y, *dw, *dh);
                canvas.draw_rect_outline(ox - 1, y - 1, *dw + 2, *dh + 2, pal.line);
            }
            *dh
        }
        Block::Text { lines, size, line_h, color, align, .. } => {
            let ascent = f.ascent(*size);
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
            let ascent = f.ascent(size);
            let mut cy = y;
            for (r_idx, (pills, row_w)) in rows.iter().enumerate() {
                let mut x = aligned_x(box_x, container_w, *row_w, *align);
                for (item, pw) in pills {
                    canvas.draw_rect_outline(x, cy, *pw, 24, pal.line_strong);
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
            let ascent = f.ascent(size);
            canvas.draw_text_line(f, label, size, box_x, y + ascent, pal.text2);
            let pct_str = format!("{value}%");
            let pw = measure_width(f, &pct_str, size).ceil() as i32;
            canvas.draw_text_line(f, &pct_str, size, box_x + container_w - pw, y + ascent, *color);
            canvas.fill_rect(box_x, y + 23, container_w, 2, pal.line);
            let fill_w = (container_w * (*value as i32)) / 100;
            if fill_w > 0 {
                canvas.fill_rect(box_x, y + 23, fill_w.max(2), 2, *color);
            }
            30
        }
        Block::ListItem { title, trailing, color } => {
            let size = 18.0f32;
            let ascent = f.ascent(size);
            canvas.draw_text_line(f, title, size, box_x, y + ascent, pal.text);
            if !trailing.is_empty() {
                let tw = measure_width(f, trailing, size).ceil() as i32;
                canvas.draw_text_line(f, trailing, size, box_x + container_w - tw, y + ascent, *color);
            }
            canvas.fill_rect(box_x, y + 25, container_w, 1, pal.line);
            26
        }
        Block::Divider => {
            canvas.fill_rect(box_x, y + 4, container_w, 1, pal.line);
            9
        }
    }
}

fn draw_centered_text(canvas: &mut Canvas, f: &FontStack, text: &str, size: f32, top_y: i32, color: (u8, u8, u8)) {
    let ascent = f.ascent(size);
    let lw = measure_width(f, text, size).round() as i32;
    let x = ((canvas.w as i32 - lw) / 2).max(PAD_X);
    canvas.draw_text_line(f, text, size, x, top_y + ascent, color);
}

/// Clean Solar-themed fallback idle screen before the hub pushes its first standby card.
pub fn render_standby_fallback(now_ms: i64, tz_offset_secs: i64, is_light: bool) -> Vec<u8> {
    let pal = ThemePalette::for_light(is_light);
    let mut canvas = Canvas::new_filled(W, H, pal.bg);
    let f = fonts();
    if f.is_loaded() {
        if now_ms >= SNTP_VALID_MS {
            let (time_str, date_str) = local_clock_parts(now_ms, tz_offset_secs);
            draw_centered_text(&mut canvas, f, "MAYPHUS", 15.0, 56, pal.muted);
            draw_centered_text(&mut canvas, f, &time_str, 54.0, 84, pal.text);
            draw_centered_text(&mut canvas, f, &date_str, 20.0, 152, pal.text2);
        } else {
            draw_centered_text(&mut canvas, f, "MAYPHUS", 26.0, 92, pal.text);
            draw_centered_text(&mut canvas, f, "Connecting", 16.0, 130, pal.muted);
        }
    }
    canvas.px
}

/// Full-screen setup prompt used only when Wi-Fi or server URL is not yet configured.
pub fn render_setup_frame(is_light: bool) -> Vec<u8> {
    let pal = ThemePalette::for_light(is_light);
    let mut canvas = Canvas::new_filled(W, H, pal.bg);
    let cx = (W as f32) * 0.5;
    let accent = if is_light {
        (0x02, 0x84, 0xc7)
    } else {
        (0x38, 0xbd, 0xf8)
    };
    canvas.stroke_ring(cx, 96.0, 22.0, 3.0, pal.line_strong);
    canvas.fill_circle(cx, 96.0, 7.0, accent);
    let f = fonts();
    if f.is_loaded() {
        draw_centered_text(&mut canvas, f, "Setup", 24.0, 140, pal.text);
        draw_centered_text(&mut canvas, f, "Connect Wi-Fi & Server", 15.0, 172, pal.muted);
    }
    canvas.px
}

/// Render a minimal `28x28` top-right corner indicator dot composited directly over `base_frame`.
/// Idle and Setup return the unmodified underlying pixels (zero dot).
pub fn render_dot_patch(base_frame: &[u8], state: IndicatorState, is_light: bool) -> Vec<u8> {
    let pw = DOT_W as usize;
    let ph = DOT_H as usize;
    let mut patch = Canvas {
        w: pw,
        h: ph,
        px: vec![0u8; pw * ph * 2],
    };
    if base_frame.len() == W * H * 2 {
        for dy in 0..ph {
            let src_y = (DOT_Y0 as usize) + dy;
            let src_off = (src_y * W + (DOT_X0 as usize)) * 2;
            let dst_off = dy * pw * 2;
            patch.px[dst_off..dst_off + pw * 2].copy_from_slice(&base_frame[src_off..src_off + pw * 2]);
        }
    }

    let cx = (pw as f32) * 0.5;
    let cy = (ph as f32) * 0.5;
    let cyan = if is_light {
        (0x02, 0x84, 0xc7)
    } else {
        (0x38, 0xbd, 0xf8)
    };
    let amber = if is_light {
        (0xd9, 0x77, 0x06)
    } else {
        (0xf5, 0x9e, 0x0b)
    };
    let red = if is_light {
        (0xdc, 0x26, 0x26)
    } else {
        (0xef, 0x44, 0x44)
    };

    match state {
        IndicatorState::Idle | IndicatorState::Setup => {}
        IndicatorState::Connecting => {
            patch.fill_circle(cx, cy, 4.5, cyan);
        }
        IndicatorState::Listen => {
            patch.stroke_ring(cx, cy, 8.5, 1.4, cyan);
            patch.fill_circle(cx, cy, 5.0, cyan);
        }
        IndicatorState::Think => {
            patch.fill_circle(cx, cy, 5.0, amber);
        }
        IndicatorState::Speak(lv) => {
            let r = 4.0 + 2.8 * (lv as f32 / 255.0).clamp(0.0, 1.0);
            patch.fill_circle(cx, cy, r, cyan);
        }
        IndicatorState::Muted => {
            patch.fill_circle(cx, cy, 5.0, red);
        }
        IndicatorState::Error => {
            patch.stroke_ring(cx, cy, 8.5, 1.5, red);
            patch.fill_circle(cx, cy, 5.0, red);
        }
    }

    patch.px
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
