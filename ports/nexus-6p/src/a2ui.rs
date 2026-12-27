use crate::config::ThemeMode;
use crate::fb::{measure_text, wrap_text, Canvas};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde_json::Value;
use std::collections::HashMap;
use std::io::Cursor;

const MAX_IMAGE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum IndicatorState {
    Idle,
    Connecting,
    Listen,
    Think,
    Speak(u8),
    Muted,
    Error,
    Volume(u8),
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

#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub bg: (u8, u8, u8),
    pub surface: (u8, u8, u8),
    pub text: (u8, u8, u8),
    pub text2: (u8, u8, u8),
    pub muted: (u8, u8, u8),
    pub line: (u8, u8, u8),
    pub line_strong: (u8, u8, u8),
    pub btn_bg: (u8, u8, u8),
    pub btn_text: (u8, u8, u8),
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
        btn_bg: (0x11, 0x12, 0x14),
        btn_text: (0xf5, 0xf3, 0xee),
    };

    pub const DARK: Self = Self {
        bg: (0x0c, 0x0d, 0x10),
        surface: (0x12, 0x14, 0x1a),
        text: (0xf2, 0xf3, 0xf5),
        text2: (0xc8, 0xcb, 0xd2),
        muted: (0x8f, 0x93, 0x9e),
        line: (0x2a, 0x2c, 0x31),
        line_strong: (0x54, 0x56, 0x5c),
        btn_bg: (0xf2, 0xf3, 0xf5),
        btn_text: (0x0c, 0x0d, 0x10),
    };

    pub fn for_light(is_light: bool) -> &'static Self {
        if is_light {
            &Self::LIGHT
        } else {
            &Self::DARK
        }
    }
}

pub fn resolve_theme_is_light(
    mode: ThemeMode,
    now_ms: i64,
    tz_offset_secs: i64,
    sun: SunTimes,
) -> bool {
    match mode {
        ThemeMode::Light => true,
        ThemeMode::Dark => false,
        ThemeMode::Auto => {
            let local_secs = now_ms / 1000 + tz_offset_secs;
            let mins = (local_secs.rem_euclid(86_400) / 60) as u16;
            mins >= sun.sunrise_min && mins < sun.sunset_min
        }
    }
}

pub fn adapt_color(
    rgb: (u8, u8, u8),
    is_light: bool,
    pal: &ThemePalette,
) -> (u8, u8, u8) {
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

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct TouchButton {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub action_name: String,
    pub context: Value,
}

#[allow(dead_code)]
impl TouchButton {
    pub fn contains(&self, tx: i32, ty: i32) -> bool {
        tx >= self.x && tx <= self.x + self.w && ty >= self.y && ty <= self.y + self.h
    }
}

#[allow(dead_code)]
pub struct RenderedCard {
    pub canvas: Canvas,
    pub kind: String,
    pub ttl_secs: u64,
    pub sticky: bool,
    pub countdown: bool,
    pub buttons: Vec<TouchButton>,
}

struct RgbImage {
    w: usize,
    h: usize,
    data: Vec<u8>,
}

fn parse_hex_rgb(s: &str) -> Option<(u8, u8, u8)> {
    let hex = s.trim().trim_start_matches('#');
    let norm = if hex.len() == 3 {
        let mut out = String::with_capacity(6);
        for ch in hex.chars() {
            out.push(ch);
            out.push(ch);
        }
        out
    } else if hex.len() == 6 {
        hex.to_string()
    } else {
        return None;
    };
    let r = u8::from_str_radix(&norm[0..2], 16).ok()?;
    let g = u8::from_str_radix(&norm[2..4], 16).ok()?;
    let b = u8::from_str_radix(&norm[4..6], 16).ok()?;
    Some((r, g, b))
}

fn decode_data_image(url: &str, bg: (u8, u8, u8)) -> Option<RgbImage> {
    let rest = url.strip_prefix("data:")?;
    let (meta, b64) = rest.split_once(";base64,")?;
    if b64.len() > (MAX_IMAGE_BYTES * 4 / 3) + 16 {
        return None;
    }
    let raw = B64.decode(b64.trim()).ok()?;
    if raw.is_empty() || raw.len() > MAX_IMAGE_BYTES {
        return None;
    }
    if meta.contains("jpeg") || meta.contains("jpg") {
        let mut dec = jpeg_decoder::Decoder::new(Cursor::new(&raw));
        let pixels = dec.decode().ok()?;
        let info = dec.info()?;
        let w = info.width as usize;
        let h = info.height as usize;
        let rgb = match info.pixel_format {
            jpeg_decoder::PixelFormat::RGB24 => pixels,
            jpeg_decoder::PixelFormat::L8 => {
                let mut out = Vec::with_capacity(pixels.len() * 3);
                for g in pixels {
                    out.extend_from_slice(&[g, g, g]);
                }
                out
            }
            _ => return None,
        };
        Some(RgbImage { w, h, data: rgb })
    } else if meta.contains("png") {
        let decoder = png::Decoder::new(Cursor::new(&raw));
        let mut reader = decoder.read_info().ok()?;
        let mut buf = vec![0u8; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).ok()?;
        let w = info.width as usize;
        let h = info.height as usize;
        let bytes = &buf[..info.buffer_size()];
        let rgb = match info.color_type {
            png::ColorType::Rgb => bytes.to_vec(),
            png::ColorType::Rgba => {
                let mut out = Vec::with_capacity(w * h * 3);
                for px in bytes.chunks_exact(4) {
                    let a = px[3] as u16;
                    let inv = 255 - a;
                    out.push(((px[0] as u16 * a + bg.0 as u16 * inv) / 255) as u8);
                    out.push(((px[1] as u16 * a + bg.1 as u16 * inv) / 255) as u8);
                    out.push(((px[2] as u16 * a + bg.2 as u16 * inv) / 255) as u8);
                }
                out
            }
            png::ColorType::Grayscale => {
                let mut out = Vec::with_capacity(w * h * 3);
                for &g in bytes {
                    out.extend_from_slice(&[g, g, g]);
                }
                out
            }
            _ => return None,
        };
        Some(RgbImage { w, h, data: rgb })
    } else {
        None
    }
}

fn format_temp_c(t: f64) -> String {
    let r = t.round() as i64;
    format!("{r}°")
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

fn local_clock_parts(now_ms: i64, tz_offset_secs: i64) -> (String, String, i64) {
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
    (
        format!("{hh:02}:{mm:02}"),
        format!("{dow}, {mon} {day}"),
        local_secs.div_euclid(60),
    )
}

fn standby_shift_y(now_ms: i64, tz_offset_secs: i64, unit: f32) -> i32 {
    let local_secs = now_ms / 1000 + tz_offset_secs;
    let minute_idx = local_secs.div_euclid(60);
    ((minute_idx.rem_euclid(5) as i32) - 2) * (16.0 * unit) as i32
}

pub fn render_standby_frame(
    w: usize,
    h: usize,
    now_ms: i64,
    theme_mode: ThemeMode,
    tz_offset_secs: i64,
    sun: SunTimes,
) -> Canvas {
    let is_light = resolve_theme_is_light(theme_mode, now_ms, tz_offset_secs, sun);
    let pal = ThemePalette::for_light(is_light);
    let mut c = Canvas::new_filled(w, h, pal.bg);
    let unit = (w.min(h) as f32) / 1440.0;
    let cx = w as i32 / 2;
    let (time_str, date_str, _) = local_clock_parts(now_ms, tz_offset_secs);
    let shift_y = standby_shift_y(now_ms, tz_offset_secs, unit);

    let eyebrow_px = 38.0 * unit;
    let clock_px = 260.0 * unit;
    let date_px = 60.0 * unit;
    let gap = (28.0 * unit) as i32;
    let total_h = (eyebrow_px * 1.24) as i32 + gap + (clock_px * 1.05) as i32 + gap + (date_px * 1.24) as i32;
    let mut y = ((h as i32 - total_h) / 2 + shift_y).max((48.0 * unit) as i32);

    c.draw_text_centered("MAYPHUS", cx, y, eyebrow_px, pal.muted);
    y += (eyebrow_px * 1.24) as i32 + gap;
    c.draw_text_centered(&time_str, cx, y, clock_px, pal.text);
    y += (clock_px * 1.05) as i32 + gap;
    c.draw_text_centered(&date_str, cx, y, date_px, pal.text2);
    c
}

fn format_countdown(ms_left: i64) -> String {
    let secs = (ms_left.max(0) + 999) / 1000;
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

fn draw_line_thick(
    canvas: &mut Canvas,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    thickness: f32,
    color: (u8, u8, u8),
) {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len = (dx * dx + dy * dy).sqrt().max(1.0);
    let r = thickness * 0.5;
    let steps = (len / (r.max(1.0) * 0.5)).ceil() as usize;
    for i in 0..=steps {
        let t = i as f32 / steps.max(1) as f32;
        canvas.fill_circle(x0 + dx * t, y0 + dy * t, r, color);
    }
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
        let r_in = sr * 1.42;
        let r_out = sr * 2.02;
        let thick = (sr * 0.28).max(2.0);
        for i in 0..8 {
            let ang = i as f32 * std::f32::consts::FRAC_PI_4;
            let (sa, ca) = ang.sin_cos();
            draw_line_thick(
                c,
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
        let drop_thick = (size * 0.06).max(2.0);
        for dx in [-0.22f32, 0.0, 0.22] {
            let x = cx + size * dx;
            let y = cy + size * 0.20;
            draw_line_thick(canvas, x, y, x - size * 0.05, y + size * 0.16, drop_thick, rain_col);
        }
    } else if low.contains("snow") || low.contains("sleet") || low.contains("ice") {
        draw_cloud(canvas, cx, cy - size * 0.08, size * 0.90);
        for dx in [-0.22f32, 0.0, 0.22] {
            canvas.fill_circle(cx + size * dx, cy + size * 0.28, (size * 0.05).max(2.0), snow_col);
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
    w: usize,
    h: usize,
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

    let unit = (w.min(h) as f32) / 1440.0;
    let pad_x = (130.0 * unit) as i32;
    let inner_w = w as i32 - pad_x * 2;
    let mut canvas = Canvas::new_filled(w, h, pal.bg);

    let location = weather.get("location").and_then(Value::as_str).unwrap_or("Weather");
    let cond = weather.get("condition").and_then(Value::as_str).unwrap_or("");
    let temp = weather.get("temperatureC").and_then(Value::as_f64);
    let feels = weather.get("feelsLikeC").and_then(Value::as_f64);
    let hum = weather.get("humidityPct").and_then(Value::as_f64);
    let wind = weather.get("windKmh").and_then(Value::as_f64);
    let temp_str = match temp {
        Some(t) => format_temp_c(t),
        None => "--°".to_string(),
    };
    let loc_line = match feels {
        Some(f) => format!("{location}  ·  Feels {}", format_temp_c(f)),
        None => location.to_string(),
    };

    let mut tiles: Vec<(&str, String)> = Vec::new();
    if let (Some(lo), Some(hi)) = (
        weather.pointer("/today/lowC").and_then(Value::as_f64),
        weather.pointer("/today/highC").and_then(Value::as_f64),
    ) {
        tiles.push(("TODAY", format!("{} – {}", format_temp_c(lo), format_temp_c(hi))));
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

    let tomorrow = weather.get("tomorrow").and_then(Value::as_object);
    let has_tomorrow = tomorrow.is_some();

    let hero_block_h = (320.0 * unit) as i32;
    let gap_1 = (54.0 * unit) as i32;
    let grid_block_h = if tiles.is_empty() { 0 } else { (150.0 * unit) as i32 };
    let gap_2 = if has_tomorrow { (54.0 * unit) as i32 } else { 0 };
    let tmw_block_h = if has_tomorrow { (64.0 * unit) as i32 } else { 0 };
    let total_h = hero_block_h + gap_1 + grid_block_h + gap_2 + tmw_block_h;
    let y0 = ((h as i32 - total_h) / 2).max((80.0 * unit) as i32);

    // Top band: sun/cloud icon + big temperature on left, condition + location on right.
    let icon_size = 240.0 * unit;
    let icon_cx = pad_x as f32 + icon_size * 0.50;
    let icon_cy = y0 as f32 + hero_block_h as f32 * 0.50;
    draw_weather_icon(&mut canvas, icon_cx, icon_cy, icon_size, cond, is_light);

    let temp_px = 310.0 * unit;
    let temp_x = pad_x + (icon_size * 1.18) as i32;
    let temp_y = y0 + (hero_block_h - (temp_px * 0.90) as i32) / 2;
    canvas.draw_text(&temp_str, temp_x, temp_y, temp_px, pal.text);

    let cond_px = 92.0 * unit;
    let loc_px = 42.0 * unit;
    let cond_w = measure_text(cond, cond_px);
    let loc_w = measure_text(&loc_line, loc_px);
    let right_edge = pad_x + inner_w;
    let right_block_w = cond_w.max(loc_w).min(inner_w / 2);
    let right_x = right_edge - right_block_w;
    let right_y = y0 + (hero_block_h - (150.0 * unit) as i32) / 2;
    if !cond.is_empty() {
        canvas.draw_text(cond, right_x, right_y, cond_px, pal.text);
    }
    canvas.draw_text(&loc_line, right_x, right_y + (108.0 * unit) as i32, loc_px, pal.muted);

    let mut cur_y = y0 + hero_block_h + gap_1;
    let line_h = (2.0 * unit).round().max(1.0) as i32;

    if !tiles.is_empty() {
        canvas.fill_rect(pad_x, cur_y, inner_w, line_h, pal.line);
        cur_y += (42.0 * unit) as i32;
        let col_w = inner_w / tiles.len() as i32;
        let lbl_px = 30.0 * unit;
        let val_px = 68.0 * unit;
        for (idx, (lbl, val)) in tiles.iter().enumerate() {
            let tx = pad_x + idx as i32 * col_w;
            canvas.draw_text(lbl, tx, cur_y, lbl_px, pal.muted);
            canvas.draw_text(val, tx, cur_y + (46.0 * unit) as i32, val_px, pal.text);
        }
        cur_y += grid_block_h - (42.0 * unit) as i32;
    }

    if let Some(tmw) = tomorrow {
        cur_y += gap_2;
        canvas.fill_rect(pad_x, cur_y, inner_w, line_h, pal.line);
        let row_y = cur_y + (34.0 * unit) as i32;
        let tmw_cond = tmw.get("condition").and_then(Value::as_str).unwrap_or("");
        let tmw_lo = tmw.get("lowC").and_then(Value::as_f64);
        let tmw_hi = tmw.get("highC").and_then(Value::as_f64);
        let icon_s = 54.0 * unit;
        draw_weather_icon(
            &mut canvas,
            pad_x as f32 + icon_s * 0.5,
            row_y as f32 + icon_s * 0.45,
            icon_s,
            tmw_cond,
            is_light,
        );
        let mut parts = vec!["Tomorrow".to_string()];
        if !tmw_cond.is_empty() {
            parts.push(tmw_cond.to_string());
        }
        if let (Some(lo), Some(hi)) = (tmw_lo, tmw_hi) {
            parts.push(format!("{} – {}", format_temp_c(lo), format_temp_c(hi)));
        }
        let line_txt = parts.join("  ·  ");
        canvas.draw_text(&line_txt, pad_x + (icon_s * 1.45) as i32, row_y + (4.0 * unit) as i32, 42.0 * unit, pal.text2);
    }

    RenderedCard {
        canvas,
        kind,
        ttl_secs,
        sticky,
        countdown: false,
        buttons: Vec::new(),
    }
}

enum Elem {
    Text {
        text: String,
        px: f32,
        color: (u8, u8, u8),
        center: bool,
    },
    BadgeRow {
        items: Vec<String>,
        color: (u8, u8, u8),
    },
    Progress {
        label: String,
        value: u8,
        color: (u8, u8, u8),
    },
    ListItem {
        title: String,
        subtitle: String,
        trailing: String,
        color: (u8, u8, u8),
    },
    Divider,
    Image {
        img: RgbImage,
        max_h: i32,
    },
    Button {
        label: String,
        action_name: String,
        context: Value,
    },
}

fn extract_text(node: &Value) -> String {
    if let Some(s) = node.get("text").and_then(Value::as_str) {
        return s.to_string();
    }
    if let Some(s) = node
        .get("text")
        .and_then(|v| v.get("literalString"))
        .and_then(Value::as_str)
    {
        return s.to_string();
    }
    if let Some(s) = node.get("label").and_then(Value::as_str) {
        return s.to_string();
    }
    String::new()
}

struct CollectCtx<'a> {
    comp_map: &'a HashMap<&'a str, &'a Value>,
    accent: (u8, u8, u8),
    pal: &'a ThemePalette,
    is_light: bool,
    is_standby: bool,
    countdown: bool,
    fire_at_ms: Option<i64>,
    now_ms: i64,
    unit: f32,
    img_max_h: i32,
}

fn collect_elements(node: &Value, ctx: &CollectCtx<'_>, out: &mut Vec<Elem>) {
    let kind = node.get("component").and_then(Value::as_str).unwrap_or("");
    let id = node.get("id").and_then(Value::as_str).unwrap_or("");
    match kind {
        "Column" | "Card" => {
            if let Some(children) = node.get("children").and_then(Value::as_array) {
                for ch in children {
                    if let Some(cid) = ch.as_str() {
                        if let Some(target) = ctx.comp_map.get(cid) {
                            collect_elements(target, ctx, out);
                        }
                    } else if ch.is_object() {
                        collect_elements(ch, ctx, out);
                    }
                }
            } else if let Some(cid) = node.get("child").and_then(Value::as_str) {
                if let Some(target) = ctx.comp_map.get(cid) {
                    collect_elements(target, ctx, out);
                }
            }
        }
        "Row" => {
            let mut kids: Vec<&Value> = Vec::new();
            if let Some(children) = node.get("children").and_then(Value::as_array) {
                for ch in children {
                    if let Some(cid) = ch.as_str() {
                        if let Some(target) = ctx.comp_map.get(cid) {
                            kids.push(*target);
                        }
                    } else if ch.is_object() {
                        kids.push(ch);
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
                            let t = k.get("text").and_then(Value::as_str).unwrap_or("").trim();
                            if !t.is_empty() {
                                items.push(t.to_string());
                            }
                        }
                        "Metric" => {
                            let val = k.get("value").and_then(Value::as_str).unwrap_or("").trim();
                            let lbl = k.get("label").and_then(Value::as_str).unwrap_or("").trim();
                            if !val.is_empty() {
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
                    out.push(Elem::BadgeRow {
                        items,
                        color: ctx.accent,
                    });
                }
            } else {
                for k in kids {
                    collect_elements(k, ctx, out);
                }
            }
        }
        "Text" => {
            let mut text = extract_text(node);
            let variant = node
                .get("variant")
                .or_else(|| node.get("usageHint"))
                .and_then(Value::as_str)
                .unwrap_or("body");
            if ctx.countdown {
                if let Some(fire) = ctx.fire_at_ms {
                    if id == "headline" || matches!(variant, "hero" | "h1" | "display") {
                        text = format_countdown(fire - ctx.now_ms);
                    }
                }
            }
            if !text.trim().is_empty() {
                let (px, default_color, center) = match variant {
                    "hero" => (
                        if ctx.is_standby { 260.0 } else { 220.0 } * ctx.unit,
                        ctx.pal.text,
                        true,
                    ),
                    "display" | "h1" => (116.0 * ctx.unit, ctx.pal.text, true),
                    "h2" => (68.0 * ctx.unit, ctx.pal.text2, true),
                    "h3" => (56.0 * ctx.unit, ctx.accent, true),
                    "caption" => (38.0 * ctx.unit, ctx.pal.muted, true),
                    _ => (48.0 * ctx.unit, ctx.pal.text2, false),
                };
                let color = node
                    .get("color")
                    .and_then(Value::as_str)
                    .and_then(parse_hex_rgb)
                    .map(|rgb| adapt_color(rgb, ctx.is_light, ctx.pal))
                    .unwrap_or(default_color);
                out.push(Elem::Text {
                    text,
                    px,
                    color,
                    center,
                });
            }
        }
        "Badge" => {
            let t = extract_text(node);
            if !t.trim().is_empty() {
                let color = node
                    .get("color")
                    .and_then(Value::as_str)
                    .and_then(parse_hex_rgb)
                    .map(|rgb| adapt_color(rgb, ctx.is_light, ctx.pal))
                    .unwrap_or(ctx.pal.text2);
                out.push(Elem::BadgeRow {
                    items: vec![t],
                    color,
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
                    .map(|rgb| adapt_color(rgb, ctx.is_light, ctx.pal))
                    .unwrap_or(ctx.pal.text2);
                let text = if lbl.is_empty() {
                    val.to_string()
                } else {
                    format!("{lbl} {val}")
                };
                out.push(Elem::BadgeRow {
                    items: vec![text],
                    color,
                });
            }
        }
        "Progress" => {
            let label = node.get("label").and_then(Value::as_str).unwrap_or("").trim();
            if !label.is_empty() {
                let value = node.get("value").and_then(Value::as_u64).unwrap_or(0).min(100) as u8;
                let color = node
                    .get("color")
                    .and_then(Value::as_str)
                    .and_then(parse_hex_rgb)
                    .map(|rgb| adapt_color(rgb, ctx.is_light, ctx.pal))
                    .unwrap_or(ctx.pal.text);
                out.push(Elem::Progress {
                    label: label.to_string(),
                    value,
                    color,
                });
            }
        }
        "ListItem" => {
            let title = node.get("title").and_then(Value::as_str).unwrap_or("").trim();
            if !title.is_empty() {
                let subtitle = node.get("subtitle").and_then(Value::as_str).unwrap_or("").trim();
                let trailing = node
                    .get("trailing")
                    .or_else(|| node.get("badge"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                let color = node
                    .get("color")
                    .and_then(Value::as_str)
                    .and_then(parse_hex_rgb)
                    .map(|rgb| adapt_color(rgb, ctx.is_light, ctx.pal))
                    .unwrap_or(ctx.pal.text2);
                out.push(Elem::ListItem {
                    title: title.to_string(),
                    subtitle: subtitle.to_string(),
                    trailing: trailing.to_string(),
                    color,
                });
            }
        }
        "Divider" => out.push(Elem::Divider),
        "Image" => {
            if let Some(url) = node.get("url").and_then(Value::as_str) {
                if let Some(img) = decode_data_image(url, ctx.pal.bg) {
                    out.push(Elem::Image {
                        img,
                        max_h: ctx.img_max_h,
                    });
                }
            }
        }
        "Button" => {
            let label = extract_text(node);
            let action_name = node
                .pointer("/action/name")
                .and_then(Value::as_str)
                .unwrap_or("tap")
                .to_string();
            let context = node
                .pointer("/action/context")
                .cloned()
                .unwrap_or(Value::Null);
            let btn_label = if label.is_empty() { "OK".to_string() } else { label };
            out.push(Elem::Button {
                label: btn_label,
                action_name,
                context,
            });
        }
        _ => {}
    }
}

fn layout_badge_rows(
    items: &[String],
    px: f32,
    pad_x: i32,
    gap_x: i32,
    max_w: i32,
) -> Vec<Vec<(String, i32)>> {
    let mut rows: Vec<Vec<(String, i32)>> = Vec::new();
    let mut cur: Vec<(String, i32)> = Vec::new();
    let mut cur_w = 0i32;
    for item in items {
        let pill_w = (measure_text(item, px) + pad_x * 2).min(max_w);
        let next_w = if cur.is_empty() {
            pill_w
        } else {
            cur_w + gap_x + pill_w
        };
        if !cur.is_empty() && next_w > max_w {
            rows.push(std::mem::take(&mut cur));
            cur_w = pill_w;
        } else {
            cur_w = next_w;
        }
        cur.push((item.clone(), pill_w));
    }
    if !cur.is_empty() {
        rows.push(cur);
    }
    rows
}

pub fn render_card(
    w: usize,
    h: usize,
    envelope: &Value,
    now_ms: i64,
    theme_mode: ThemeMode,
    tz_offset_secs: i64,
    sun: SunTimes,
) -> Option<RenderedCard> {
    let is_light = resolve_theme_is_light(theme_mode, now_ms, tz_offset_secs, sun);
    let pal = ThemePalette::for_light(is_light);

    if let Some(weather) = envelope.get("weather").filter(|v| v.is_object()) {
        return Some(render_weather_card(w, h, envelope, weather, pal, is_light));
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
        .unwrap_or((0x38, 0xbd, 0xf8));
    let accent = adapt_color(raw_accent, is_light, pal);

    let is_standby = kind == "standby";
    let unit = (w.min(h) as f32) / 1440.0;
    let base_pad_x = (110.0 * unit) as i32;
    let inner_w = (w as i32 - base_pad_x * 2).min((2160.0 * unit) as i32).max(1);
    let left_x = (w as i32 - inner_w) / 2;
    let gap = (if is_standby { 28.0 } else { 34.0 } * unit) as i32;
    let img_max_h = if is_standby {
        (260.0 * unit) as i32
    } else {
        (h as f32 * 0.62) as i32
    };

    let mut comp_map: HashMap<&str, &Value> = HashMap::with_capacity(comps.len());
    for c in comps {
        if let Some(id) = c.get("id").and_then(Value::as_str) {
            comp_map.insert(id, c);
        }
    }

    let ctx = CollectCtx {
        comp_map: &comp_map,
        accent,
        pal,
        is_light,
        is_standby,
        countdown,
        fire_at_ms,
        now_ms,
        unit,
        img_max_h,
    };
    let mut elems = Vec::new();
    if let Some(root) = comp_map.get("root") {
        collect_elements(root, &ctx, &mut elems);
    } else {
        for c in comps {
            let ct = c.get("component").and_then(Value::as_str).unwrap_or("");
            if !matches!(ct, "Column" | "Row" | "Card") {
                collect_elements(c, &ctx, &mut elems);
            }
        }
    }

    let pill_px = 38.0 * unit;
    let pill_h = (74.0 * unit) as i32;
    let pill_pad_x = (32.0 * unit) as i32;
    let pill_gap_x = (22.0 * unit) as i32;
    let pill_gap_y = (18.0 * unit) as i32;

    let mut total_h = 0i32;
    let mut wrapped_cache: Vec<Vec<String>> = Vec::with_capacity(elems.len());
    for (i, el) in elems.iter().enumerate() {
        let eh = match el {
            Elem::Text { text, px, .. } => {
                let lines = wrap_text(text, *px, inner_w);
                let lh = (*px * 1.24) as i32;
                let h_sum = lines.len() as i32 * lh;
                wrapped_cache.push(lines);
                h_sum
            }
            Elem::BadgeRow { items, .. } => {
                wrapped_cache.push(Vec::new());
                let rows = layout_badge_rows(items, pill_px, pill_pad_x, pill_gap_x, inner_w);
                let n = rows.len() as i32;
                if n == 0 {
                    0
                } else {
                    n * pill_h + (n - 1) * pill_gap_y
                }
            }
            Elem::Progress { .. } => {
                wrapped_cache.push(Vec::new());
                (108.0 * unit) as i32
            }
            Elem::ListItem { subtitle, .. } => {
                wrapped_cache.push(Vec::new());
                if subtitle.is_empty() {
                    (86.0 * unit) as i32
                } else {
                    (134.0 * unit) as i32
                }
            }
            Elem::Divider => {
                wrapped_cache.push(Vec::new());
                (10.0 * unit) as i32
            }
            Elem::Image { img, max_h } => {
                wrapped_cache.push(Vec::new());
                let scale = (inner_w as f32 / img.w.max(1) as f32)
                    .min(*max_h as f32 / img.h.max(1) as f32);
                ((img.h as f32 * scale).round() as i32).clamp(1, *max_h)
            }
            Elem::Button { .. } => {
                wrapped_cache.push(Vec::new());
                (116.0 * unit) as i32
            }
        };
        if i > 0 {
            total_h += gap;
        }
        total_h += eh;
    }

    let mut canvas = Canvas::new_filled(w, h, pal.bg);
    let mut buttons = Vec::new();
    let shift_y = if is_standby {
        standby_shift_y(now_ms, tz_offset_secs, unit)
    } else {
        0
    };
    let mut y = ((h as i32 - total_h) / 2 + shift_y).max((64.0 * unit) as i32);
    let cx = w as i32 / 2;
    let bdr = (2.0 * unit).round().max(1.0) as i32;

    for (i, el) in elems.iter().enumerate() {
        match el {
            Elem::Text { px, color, center, .. } => {
                let lh = (*px * 1.24) as i32;
                for line in &wrapped_cache[i] {
                    if *center {
                        canvas.draw_text_centered(line, cx, y, *px, *color);
                    } else {
                        let tw = measure_text(line, *px);
                        let tx = if tw < inner_w { cx - tw / 2 } else { left_x };
                        canvas.draw_text(line, tx, y, *px, *color);
                    }
                    y += lh;
                }
            }
            Elem::BadgeRow { items, color } => {
                let rows = layout_badge_rows(items, pill_px, pill_pad_x, pill_gap_x, inner_w);
                for (ri, row) in rows.iter().enumerate() {
                    let rw: i32 = row.iter().map(|(_, pw)| *pw).sum::<i32>()
                        + (row.len().saturating_sub(1) as i32) * pill_gap_x;
                    let mut px_x = cx - rw / 2;
                    for (txt, pw) in row {
                        canvas.draw_rect_outline(px_x, y, *pw, pill_h, bdr, pal.line_strong);
                        canvas.draw_text_centered(
                            txt,
                            px_x + pw / 2,
                            y + (pill_h - pill_px as i32) / 2 - (2.0 * unit) as i32,
                            pill_px,
                            *color,
                        );
                        px_x += pw + pill_gap_x;
                    }
                    y += pill_h;
                    if ri + 1 < rows.len() {
                        y += pill_gap_y;
                    }
                }
            }
            Elem::Progress { label, value, color } => {
                let lp = 42.0 * unit;
                canvas.draw_text(label, left_x, y, lp, pal.text2);
                let pct_txt = format!("{value}%");
                let ptw = measure_text(&pct_txt, lp);
                canvas.draw_text(&pct_txt, left_x + inner_w - ptw, y, lp, *color);
                let by = y + (70.0 * unit) as i32;
                let bh = (6.0 * unit).round().max(2.0) as i32;
                canvas.fill_rect(left_x, by, inner_w, bh, pal.line);
                let fw = (inner_w as f32 * (*value as f32 / 100.0)) as i32;
                if fw > 0 {
                    canvas.fill_rect(left_x, by, fw.max(bh).min(inner_w), bh, *color);
                }
                y += (108.0 * unit) as i32;
            }
            Elem::ListItem {
                title,
                subtitle,
                trailing,
                color,
            } => {
                let tp = 48.0 * unit;
                canvas.draw_text(title, left_x, y, tp, pal.text);
                if !trailing.is_empty() {
                    let rw = measure_text(trailing, 42.0 * unit);
                    canvas.draw_text(
                        trailing,
                        left_x + inner_w - rw,
                        y + (4.0 * unit) as i32,
                        42.0 * unit,
                        *color,
                    );
                }
                let row_h = if !subtitle.is_empty() {
                    canvas.draw_text(subtitle, left_x, y + (64.0 * unit) as i32, 38.0 * unit, pal.muted);
                    (134.0 * unit) as i32
                } else {
                    (86.0 * unit) as i32
                };
                canvas.fill_rect(left_x, y + row_h - bdr, inner_w, bdr, pal.line);
                y += row_h;
            }
            Elem::Divider => {
                canvas.fill_rect(left_x, y + 4, inner_w, bdr, pal.line);
                y += (10.0 * unit) as i32;
            }
            Elem::Image { img, max_h } => {
                let scale = (inner_w as f32 / img.w.max(1) as f32)
                    .min(*max_h as f32 / img.h.max(1) as f32);
                let draw_w = ((img.w as f32 * scale).round() as i32).clamp(1, inner_w);
                let draw_h = ((img.h as f32 * scale).round() as i32).clamp(1, *max_h);
                let ox = cx - draw_w / 2;
                canvas.fill_rect(ox - bdr, y - bdr, draw_w + bdr * 2, draw_h + bdr * 2, pal.surface);
                let drawn = canvas.blit_rgb_fit(img.w, img.h, &img.data, [left_x, y, inner_w, *max_h]);
                canvas.draw_rect_outline(ox - bdr, y - bdr, draw_w + bdr * 2, drawn + bdr * 2, bdr, pal.line);
                y += drawn;
            }
            Elem::Button {
                label,
                action_name,
                context,
            } => {
                let bw = (measure_text(label, 48.0 * unit) + (140.0 * unit) as i32)
                    .clamp((340.0 * unit) as i32, inner_w);
                let bh = (112.0 * unit) as i32;
                let bx = cx - bw / 2;
                canvas.fill_rect(bx, y, bw, bh, pal.btn_bg);
                canvas.draw_text_centered(
                    label,
                    cx,
                    y + (30.0 * unit) as i32,
                    48.0 * unit,
                    pal.btn_text,
                );
                buttons.push(TouchButton {
                    x: bx,
                    y,
                    w: bw,
                    h: bh,
                    action_name: action_name.clone(),
                    context: context.clone(),
                });
                y += bh + (4.0 * unit) as i32;
            }
        }
        y += gap;
    }

    Some(RenderedCard {
        canvas,
        kind,
        ttl_secs,
        sticky,
        countdown,
        buttons,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_px(c: &Canvas, x: usize, y: usize) -> (u8, u8, u8) {
        let i = (y * c.w + x) * 4;
        (c.rgba[i], c.rgba[i + 1], c.rgba[i + 2])
    }

    #[test]
    fn solar_theme_switches_day_and_night() {
        let sun = SunTimes {
            sunrise_min: 390,
            sunset_min: 1110,
        };
        // 2026-12-27 01:00 UTC == 09:00 UTC+8 (day -> light)
        let morning_ms = 1_798_333_200_000i64;
        // 2026-12-27 14:00 UTC == 22:00 UTC+8 (night -> dark)
        let night_ms = 1_798_380_000_000i64;
        assert!(resolve_theme_is_light(ThemeMode::Auto, morning_ms, 28_800, sun));
        assert!(!resolve_theme_is_light(ThemeMode::Auto, night_ms, 28_800, sun));
        assert!(resolve_theme_is_light(ThemeMode::Light, night_ms, 28_800, sun));
        assert!(!resolve_theme_is_light(ThemeMode::Dark, morning_ms, 28_800, sun));

        assert_eq!(adapt_color((0xff, 0xff, 0xff), true, &ThemePalette::LIGHT), ThemePalette::LIGHT.text);
        assert_eq!(adapt_color((0x6f, 0xa8, 0xdc), false, &ThemePalette::DARK), (0x6f, 0xa8, 0xdc));
    }

    #[test]
    fn renders_landscape_weather_in_light_and_dark_themes() {
        let weather = json!({
            "kind": "weather",
            "sticky": false,
            "ttlSecs": 25,
            "weather": {
                "location": "Hangzhou, China",
                "condition": "Clear",
                "temperatureC": -1.0,
                "feelsLikeC": -5.0,
                "humidityPct": 61.0,
                "windKmh": 5.0,
                "today": { "lowC": -4.0, "highC": 6.0, "rainProbPct": 0.0, "sunrise": "06:54", "sunset": "17:04" },
                "tomorrow": { "condition": "Clear", "lowC": -2.0, "highC": 11.0 }
            }
        });
        let extracted = extract_sun_times(&weather).expect("sun times");
        assert_eq!(extracted.sunrise_min, 6 * 60 + 54);
        assert_eq!(extracted.sunset_min, 17 * 60 + 4);

        let light = render_card(1280, 720, &weather, 1_798_333_200_000, ThemeMode::Light, 28_800, extracted)
            .expect("light weather");
        assert_eq!(sample_px(&light.canvas, 0, 0), ThemePalette::LIGHT.bg);
        assert!(light.canvas.rgba.chunks_exact(4).any(|p| (p[0], p[1], p[2]) == ThemePalette::LIGHT.text));

        let dark = render_card(1280, 720, &weather, 1_798_380_000_000, ThemeMode::Dark, 28_800, extracted)
            .expect("dark weather");
        assert_eq!(sample_px(&dark.canvas, 0, 0), ThemePalette::DARK.bg);
        assert!(dark.canvas.rgba.chunks_exact(4).any(|p| (p[0], p[1], p[2]) == ThemePalette::DARK.text));
    }

    #[test]
    fn formats_temp_without_negative_zero() {
        assert_eq!(format_temp_c(-0.3), "0°");
        assert_eq!(format_temp_c(0.2), "0°");
        assert_eq!(format_temp_c(-1.6), "-2°");
        assert_eq!(format_temp_c(5.7), "6°");
    }

    #[test]
    fn renders_standby_fallback_and_hub_standby_in_solar_themes() {
        let sun = SunTimes::default();
        // 2026-12-27 01:34 UTC == 09:34 UTC+8
        let morning_ms = 1_798_335_240_000i64;
        // 2026-12-27 14:00 UTC == 22:00 UTC+8
        let night_ms = 1_798_380_000_000i64;
        let (t, d, _) = local_clock_parts(morning_ms, 28_800);
        assert_eq!(t, "09:34");
        assert_eq!(d, "Sun, Dec 27");

        let light = render_standby_frame(1280, 720, morning_ms, ThemeMode::Auto, 28_800, sun);
        assert_eq!(sample_px(&light, 0, 0), ThemePalette::LIGHT.bg);
        assert!(light.rgba.chunks_exact(4).any(|p| (p[0], p[1], p[2]) == ThemePalette::LIGHT.text));

        let dark = render_standby_frame(1280, 720, night_ms, ThemeMode::Auto, 28_800, sun);
        assert_eq!(sample_px(&dark, 0, 0), ThemePalette::DARK.bg);
        assert!(dark.rgba.chunks_exact(4).any(|p| (p[0], p[1], p[2]) == ThemePalette::DARK.text));

        let hub_standby = json!({
            "kind": "standby",
            "sticky": true,
            "ttlSecs": 0,
            "a2ui": {
                "createSurface": {
                    "dataModel": { "accent": "#34D399" },
                    "components": [
                        { "id": "eyebrow", "component": "Text", "variant": "caption", "text": "HANGZHOU", "color": "#34D399" },
                        { "id": "clock", "component": "Text", "variant": "hero", "text": "09:34", "color": "#FFFFFF" },
                        { "id": "date", "component": "Text", "variant": "h2", "text": "Sun, Dec 27", "color": "#D1D5DB" },
                        { "id": "weather", "component": "Text", "variant": "body", "text": "0°C · Clear", "color": "#9CA3AF" },
                        { "id": "root", "component": "Column", "children": ["eyebrow", "clock", "date", "weather"] }
                    ]
                }
            }
        });
        let rendered = render_card(1280, 720, &hub_standby, morning_ms, ThemeMode::Auto, 28_800, sun)
            .expect("hub standby");
        assert_eq!(sample_px(&rendered.canvas, 0, 0), ThemePalette::LIGHT.bg);
        assert!(rendered.canvas.rgba.chunks_exact(4).any(|p| (p[0], p[1], p[2]) == ThemePalette::LIGHT.text));
    }

    #[test]
    fn renders_valid_a2ui_card_and_rejects_invalid() {
        assert!(render_card(640, 360, &json!({}), 0, ThemeMode::Light, 28_800, SunTimes::default()).is_none());
        let card = json!({
            "kind": "timer",
            "sticky": true,
            "countdown": true,
            "fireAtMs": 125_000,
            "a2ui": {
                "createSurface": {
                    "dataModel": { "accent": "#38bdf8" },
                    "components": [
                        { "id": "root", "component": "Column", "children": ["t1", "t2", "b1"] },
                        { "id": "t1", "component": "Text", "variant": "h1", "text": "02:05" },
                        { "id": "t2", "component": "Text", "variant": "h3", "text": "Tea" },
                        { "id": "b1", "component": "Button", "text": "Stop", "action": { "name": "cancel_timer" } }
                    ]
                }
            }
        });
        let rendered = render_card(640, 360, &card, 0, ThemeMode::Light, 28_800, SunTimes::default())
            .expect("valid card");
        assert_eq!(sample_px(&rendered.canvas, 0, 0), ThemePalette::LIGHT.bg);
        assert_eq!(rendered.kind, "timer");
        assert!(rendered.sticky);
        assert!(rendered.countdown);
        assert_eq!(rendered.buttons.len(), 1);
        assert_eq!(rendered.buttons[0].action_name, "cancel_timer");
    }
}
