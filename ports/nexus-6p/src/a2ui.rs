use crate::fb::{measure_text, wrap_text, Canvas};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use mayphus_a2ui_parse::{
    format_countdown, format_temp_c, local_clock_parts, parse_surface, A2uiBlock,
};
use serde_json::Value;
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
    pub const DARK: Self = Self {
        bg: (0x00, 0x00, 0x00),
        surface: (0x0a, 0x0b, 0x0e),
        text: (0xf2, 0xf3, 0xf5),
        text2: (0xc8, 0xcb, 0xd2),
        muted: (0x8f, 0x93, 0x9e),
        line: (0x2a, 0x2c, 0x31),
        line_strong: (0x54, 0x56, 0x5c),
        btn_bg: (0xf2, 0xf3, 0xf5),
        btn_text: (0x00, 0x00, 0x00),
    };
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

fn standby_shift_y(now_ms: i64, tz_offset_secs: i64, unit: f32) -> i32 {
    let local_secs = now_ms / 1000 + tz_offset_secs;
    let minute_idx = local_secs.div_euclid(60);
    ((minute_idx.rem_euclid(5) as i32) - 2) * (16.0 * unit) as i32
}

pub fn render_standby_frame(
    w: usize,
    h: usize,
    now_ms: i64,
    tz_offset_secs: i64,
) -> Canvas {
    let pal = &ThemePalette::DARK;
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

fn draw_weather_icon(canvas: &mut Canvas, cx: f32, cy: f32, size: f32, cond: &str) {
    let low = cond.to_ascii_lowercase();
    let sun_col = (0xfb, 0xbf, 0x24);
    let cloud_col = (0xcb, 0xd5, 0xe1);
    let rain_col = (0x60, 0xa5, 0xfa);
    let snow_col = (0xe2, 0xe8, 0xf0);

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
    draw_weather_icon(&mut canvas, icon_cx, icon_cy, icon_size, cond);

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

fn blocks_to_elems(
    blocks: Vec<A2uiBlock>,
    accent: (u8, u8, u8),
    pal: &ThemePalette,
    is_standby: bool,
    countdown: bool,
    fire_at_ms: Option<i64>,
    now_ms: i64,
    unit: f32,
    img_max_h: i32,
) -> Vec<Elem> {
    let mut out = Vec::with_capacity(blocks.len());
    for block in blocks {
        match block {
            A2uiBlock::Text {
                mut text,
                variant,
                color,
                is_headline,
                ..
            } => {
                if countdown && is_headline {
                    if let Some(fire) = fire_at_ms {
                        text = format_countdown(fire - now_ms);
                    }
                }
                if !text.trim().is_empty() {
                    let (px, default_color, center) = match variant.as_str() {
                        "hero" => (
                            if is_standby { 260.0 } else { 220.0 } * unit,
                            pal.text,
                            true,
                        ),
                        "display" | "h1" => (116.0 * unit, pal.text, true),
                        "h2" => (68.0 * unit, pal.text2, true),
                        "h3" => (56.0 * unit, accent, true),
                        "caption" => (38.0 * unit, pal.muted, true),
                        _ => (48.0 * unit, pal.text2, false),
                    };
                    out.push(Elem::Text {
                        text,
                        px,
                        color: color.unwrap_or(default_color),
                        center,
                    });
                }
            }
            A2uiBlock::BadgeRow { items, color, .. } => {
                out.push(Elem::BadgeRow {
                    items,
                    color: color.unwrap_or(if is_standby { pal.text2 } else { accent }),
                });
            }
            A2uiBlock::Progress { label, value, color } => {
                out.push(Elem::Progress {
                    label,
                    value,
                    color: color.unwrap_or(pal.text),
                });
            }
            A2uiBlock::ListItem {
                title,
                subtitle,
                trailing,
                color,
            } => {
                out.push(Elem::ListItem {
                    title,
                    subtitle,
                    trailing,
                    color: color.unwrap_or(pal.text2),
                });
            }
            A2uiBlock::Divider => out.push(Elem::Divider),
            A2uiBlock::Image { url, .. } => {
                if let Some(img) = decode_data_image(&url, pal.bg) {
                    out.push(Elem::Image { img, max_h: img_max_h });
                }
            }
            A2uiBlock::Button {
                label,
                action_name,
                context,
            } => {
                out.push(Elem::Button {
                    label,
                    action_name,
                    context,
                });
            }
        }
    }
    out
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
    tz_offset_secs: i64,
) -> Option<RenderedCard> {
    let pal = &ThemePalette::DARK;

    if let Some(weather) = envelope.get("weather").filter(|v| v.is_object()) {
        return Some(render_weather_card(w, h, envelope, weather, pal));
    }

    let parsed = parse_surface(envelope, (0x38, 0xbd, 0xf8), usize::MAX)?;
    let kind = parsed.kind;
    let sticky = parsed.sticky;
    let ttl_secs = parsed.ttl_secs;
    let countdown = parsed.countdown;
    let fire_at_ms = parsed.fire_at_ms;
    let accent = parsed.accent;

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

    let elems = blocks_to_elems(
        parsed.blocks,
        accent,
        pal,
        is_standby,
        countdown,
        fire_at_ms,
        now_ms,
        unit,
        img_max_h,
    );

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
    fn renders_landscape_weather_in_dark_oled() {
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

        let dark = render_card(1280, 720, &weather, 1_798_380_000_000, 28_800)
            .expect("dark weather");
        assert_eq!(sample_px(&dark.canvas, 0, 0), ThemePalette::DARK.bg);
        assert_eq!(ThemePalette::DARK.bg, (0, 0, 0));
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
    fn renders_standby_fallback_and_hub_standby_in_dark_oled() {
        // 2026-12-27 01:34 UTC == 09:34 UTC+8
        let morning_ms = 1_798_335_240_000i64;
        let (t, d, _) = local_clock_parts(morning_ms, 28_800);
        assert_eq!(t, "09:34");
        assert_eq!(d, "Sun, Dec 27");

        let dark = render_standby_frame(1280, 720, morning_ms, 28_800);
        assert_eq!(sample_px(&dark, 0, 0), (0, 0, 0));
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
        let rendered = render_card(1280, 720, &hub_standby, morning_ms, 28_800)
            .expect("hub standby");
        assert_eq!(sample_px(&rendered.canvas, 0, 0), (0, 0, 0));
        assert!(rendered.canvas.rgba.chunks_exact(4).any(|p| (p[0], p[1], p[2]) == (255, 255, 255)));
    }

    #[test]
    fn renders_valid_a2ui_card_and_rejects_invalid() {
        assert!(render_card(640, 360, &json!({}), 0, 28_800).is_none());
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
        let rendered = render_card(640, 360, &card, 0, 28_800)
            .expect("valid card");
        assert_eq!(sample_px(&rendered.canvas, 0, 0), (0, 0, 0));
        assert_eq!(rendered.kind, "timer");
        assert!(rendered.sticky);
        assert!(rendered.countdown);
        assert_eq!(rendered.buttons.len(), 1);
        assert_eq!(rendered.buttons[0].action_name, "cancel_timer");
    }
}
