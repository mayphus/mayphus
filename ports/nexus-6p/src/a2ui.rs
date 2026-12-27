use crate::fb::{measure_text, wrap_text, Canvas};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde_json::Value;
use std::collections::HashMap;
use std::io::Cursor;

const MAX_IMAGE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some((r, g, b))
}

fn decode_data_image(url: &str) -> Option<RgbImage> {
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
                    out.push(((px[0] as u16 * a) / 255) as u8);
                    out.push(((px[1] as u16 * a) / 255) as u8);
                    out.push(((px[2] as u16 * a) / 255) as u8);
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

pub fn render_status_frame(w: usize, h: usize, state: IndicatorState) -> Canvas {
    let mut c = Canvas::new_black(w, h);
    let cx = w as f32 / 2.0;
    let cy = h as f32 / 2.0;
    let unit = (w.min(h) as f32) / 1440.0;

    match state {
        IndicatorState::Idle => {}
        IndicatorState::Connecting => {
            c.draw_ring(cx, cy, 200.0 * unit, 18.0 * unit, (0x38, 0xbd, 0xf8));
            c.fill_circle(cx, cy, 28.0 * unit, (0x94, 0xa3, 0xb8));
            c.draw_text_centered("Connecting", cx as i32, (cy + 270.0 * unit) as i32, 48.0 * unit, (0x94, 0xa3, 0xb8));
        }
        IndicatorState::Listen => {
            c.draw_ring(cx, cy, 220.0 * unit, 24.0 * unit, (0x00, 0xdc, 0xff));
            c.fill_circle(cx, cy, 38.0 * unit, (0xff, 0xff, 0xff));
            c.draw_text_centered("Listening", cx as i32, (cy + 280.0 * unit) as i32, 52.0 * unit, (0x38, 0xbd, 0xf8));
        }
        IndicatorState::Think => {
            c.draw_ring(cx, cy, 210.0 * unit, 22.0 * unit, (0xf5, 0x9e, 0x0b));
            c.fill_circle(cx, cy, 30.0 * unit, (0xfd, 0xe6, 0x8a));
            c.draw_text_centered("Thinking", cx as i32, (cy + 275.0 * unit) as i32, 52.0 * unit, (0xfb, 0xbf, 0x24));
        }
        IndicatorState::Speak(level) => {
            let lv = (level as f32 / 255.0).clamp(0.05, 1.0);
            let bar_count = 7usize;
            let bar_w = (68.0 * unit) as i32;
            let gap = (34.0 * unit) as i32;
            let total_w = bar_count as i32 * bar_w + (bar_count as i32 - 1) * gap;
            let x0 = cx as i32 - total_w / 2;
            let weights = [0.42f32, 0.72, 0.96, 1.0, 0.96, 0.72, 0.42];
            for (i, wt) in weights.iter().enumerate() {
                let bh = ((44.0 + 360.0 * lv * wt) * unit) as i32;
                let bx = x0 + i as i32 * (bar_w + gap);
                let by = cy as i32 - bh / 2;
                c.fill_rounded_rect(bx, by, bar_w, bh, bar_w / 2, (0x38, 0xbd, 0xf8));
            }
        }
        IndicatorState::Muted => {
            c.draw_ring(cx, cy, 200.0 * unit, 20.0 * unit, (0xdc, 0x26, 0x26));
            c.fill_rounded_rect(
                (cx - 120.0 * unit) as i32,
                (cy - 12.0 * unit) as i32,
                (240.0 * unit) as i32,
                (24.0 * unit) as i32,
                (12.0 * unit) as i32,
                (0xef, 0x44, 0x44),
            );
            c.draw_text_centered("Muted", cx as i32, (cy + 270.0 * unit) as i32, 52.0 * unit, (0xf8, 0x71, 0x71));
        }
        IndicatorState::Error => {
            c.draw_ring(cx, cy, 200.0 * unit, 22.0 * unit, (0xef, 0x44, 0x44));
            c.draw_text_centered("Error", cx as i32, (cy + 270.0 * unit) as i32, 52.0 * unit, (0xf8, 0x71, 0x71));
        }
        IndicatorState::Volume(gain) => {
            let pct = (gain as f32 / 20.0).clamp(0.0, 1.0);
            let bar_w = (960.0 * unit) as i32;
            let bar_h = (36.0 * unit) as i32;
            let bx = cx as i32 - bar_w / 2;
            let by = cy as i32 - bar_h / 2;
            c.fill_rounded_rect(bx, by, bar_w, bar_h, bar_h / 2, (0x27, 0x27, 0x2a));
            let fill_w = ((bar_w as f32 * pct) as i32).max(bar_h);
            c.fill_rounded_rect(bx, by, fill_w, bar_h, bar_h / 2, (0x38, 0xbd, 0xf8));
            let label = format!("Volume {}%", (pct * 100.0).round() as u8);
            c.draw_text_centered(&label, cx as i32, by - (100.0 * unit) as i32, 58.0 * unit, (0xf8, 0xfa, 0xfc));
        }
    }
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
        accent: (u8, u8, u8),
    },
}

fn extract_text(node: &Value) -> String {
    if let Some(s) = node.get("text").and_then(Value::as_str) {
        return s.to_string();
    }
    if let Some(s) = node.get("text").and_then(|v| v.get("literalString")).and_then(Value::as_str) {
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
    countdown: bool,
    fire_at_ms: Option<i64>,
    now_ms: i64,
    unit: f32,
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
                    out.push(Elem::BadgeRow { items, color: ctx.accent });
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
                    "hero" => (220.0 * ctx.unit, (0xff, 0xff, 0xff), true),
                    "display" | "h1" => (124.0 * ctx.unit, (0xff, 0xff, 0xff), true),
                    "h2" => (74.0 * ctx.unit, (0xd1, 0xd5, 0xdb), true),
                    "h3" => (60.0 * ctx.unit, ctx.accent, true),
                    "caption" => (44.0 * ctx.unit, (0x9c, 0xa3, 0xaf), true),
                    _ => (52.0 * ctx.unit, (0xe5, 0xe5, 0xea), false),
                };
                let color = node
                    .get("color")
                    .and_then(Value::as_str)
                    .and_then(parse_hex_rgb)
                    .unwrap_or(default_color);
                out.push(Elem::Text { text, px, color, center });
            }
        }
        "Badge" => {
            let t = extract_text(node);
            if !t.trim().is_empty() {
                let color = node
                    .get("color")
                    .and_then(Value::as_str)
                    .and_then(parse_hex_rgb)
                    .unwrap_or(ctx.accent);
                out.push(Elem::BadgeRow { items: vec![t], color });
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
                    .unwrap_or(ctx.accent);
                let text = if lbl.is_empty() { val.to_string() } else { format!("{lbl} {val}") };
                out.push(Elem::BadgeRow { items: vec![text], color });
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
                    .unwrap_or(ctx.accent);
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
                    .unwrap_or(ctx.accent);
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
                if let Some(img) = decode_data_image(url) {
                    out.push(Elem::Image {
                        img,
                        max_h: (980.0 * ctx.unit) as i32,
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
                accent: ctx.accent,
            });
        }
        _ => {}
    }
}

fn layout_badge_rows(items: &[String], px: f32, pad_x: i32, gap_x: i32, max_w: i32) -> Vec<Vec<(String, i32)>> {
    let mut rows: Vec<Vec<(String, i32)>> = Vec::new();
    let mut cur: Vec<(String, i32)> = Vec::new();
    let mut cur_w = 0i32;
    for item in items {
        let pill_w = (measure_text(item, px) + pad_x * 2).min(max_w);
        let next_w = if cur.is_empty() { pill_w } else { cur_w + gap_x + pill_w };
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

pub fn render_card(w: usize, h: usize, envelope: &Value, now_ms: i64) -> Option<RenderedCard> {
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
        .unwrap_or((0x38, 0xbd, 0xf8));

    let unit = (w.min(h) as f32) / 1440.0;
    let pad_x = (96.0 * unit) as i32;
    let inner_w = w as i32 - pad_x * 2;
    let gap = (36.0 * unit) as i32;

    let mut comp_map: HashMap<&str, &Value> = HashMap::with_capacity(comps.len());
    for c in comps {
        if let Some(id) = c.get("id").and_then(Value::as_str) {
            comp_map.insert(id, c);
        }
    }

    let ctx = CollectCtx {
        comp_map: &comp_map,
        accent,
        countdown,
        fire_at_ms,
        now_ms,
        unit,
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

    let pill_px = 42.0 * unit;
    let pill_h = (82.0 * unit) as i32;
    let pill_pad_x = (36.0 * unit) as i32;
    let pill_gap_x = (24.0 * unit) as i32;
    let pill_gap_y = (20.0 * unit) as i32;

    // Measure total height for vertical centering on pure-#000000 OLED.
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
                if n == 0 { 0 } else { n * pill_h + (n - 1) * pill_gap_y }
            }
            Elem::Progress { .. } => {
                wrapped_cache.push(Vec::new());
                (110.0 * unit) as i32
            }
            Elem::ListItem { subtitle, .. } => {
                wrapped_cache.push(Vec::new());
                if subtitle.is_empty() { (84.0 * unit) as i32 } else { (132.0 * unit) as i32 }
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
                (128.0 * unit) as i32
            }
        };
        if i > 0 {
            total_h += gap;
        }
        total_h += eh;
    }

    let mut canvas = Canvas::new_black(w, h);
    let mut buttons = Vec::new();
    let mut y = ((h as i32 - total_h) / 2).max((80.0 * unit) as i32);
    let cx = w as i32 / 2;

    for (i, el) in elems.iter().enumerate() {
        match el {
            Elem::Text { px, color, center, .. } => {
                let lh = (*px * 1.24) as i32;
                for line in &wrapped_cache[i] {
                    if *center {
                        canvas.draw_text_centered(line, cx, y, *px, *color);
                    } else {
                        let tw = measure_text(line, *px);
                        let tx = if tw < inner_w { cx - tw / 2 } else { pad_x };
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
                        // Swiss rectilinear hairline badge frame (zero rounded pill fill)
                        let bdr = (2.0 * unit).round().max(1.0) as i32;
                        canvas.fill_rect(px_x, y, *pw, bdr, *color);
                        canvas.fill_rect(px_x, y + pill_h - bdr, *pw, bdr, *color);
                        canvas.fill_rect(px_x, y, bdr, pill_h, *color);
                        canvas.fill_rect(px_x + *pw - bdr, y, bdr, pill_h, *color);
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
                let lp = 44.0 * unit;
                canvas.draw_text(label, pad_x, y, lp, (0xe2, 0xe8, 0xf0));
                let pct_txt = format!("{value}%");
                let ptw = measure_text(&pct_txt, lp);
                canvas.draw_text(&pct_txt, pad_x + inner_w - ptw, y, lp, *color);
                let by = y + (72.0 * unit) as i32;
                let bh = (6.0 * unit).round().max(2.0) as i32;
                canvas.fill_rect(pad_x, by, inner_w, bh, (0x30, 0x33, 0x3a));
                let fw = (inner_w as f32 * (*value as f32 / 100.0)) as i32;
                if fw > 0 {
                    canvas.fill_rect(pad_x, by, fw.max(bh).min(inner_w), bh, *color);
                }
                y += (110.0 * unit) as i32;
            }
            Elem::ListItem { title, subtitle, trailing, color } => {
                let tp = 50.0 * unit;
                canvas.draw_text(title, pad_x, y, tp, (0xf1, 0xf5, 0xf9));
                if !trailing.is_empty() {
                    let rw = measure_text(trailing, 44.0 * unit);
                    canvas.draw_text(trailing, pad_x + inner_w - rw, y + (4.0 * unit) as i32, 44.0 * unit, *color);
                }
                if !subtitle.is_empty() {
                    canvas.draw_text(subtitle, pad_x, y + (66.0 * unit) as i32, 40.0 * unit, (0x94, 0xa3, 0xb8));
                    y += (132.0 * unit) as i32;
                } else {
                    y += (84.0 * unit) as i32;
                }
            }
            Elem::Divider => {
                canvas.fill_rect(pad_x, y + 4, inner_w, 2, (0x27, 0x27, 0x2a));
                y += (10.0 * unit) as i32;
            }
            Elem::Image { img, max_h } => {
                let drawn = canvas.blit_rgb_fit(img.w, img.h, &img.data, [pad_x, y, inner_w, *max_h]);
                y += drawn;
            }
            Elem::Button { label, action_name, context, accent } => {
                let bw = (measure_text(label, 52.0 * unit) + (140.0 * unit) as i32)
                    .clamp((360.0 * unit) as i32, inner_w);
                let bh = (120.0 * unit) as i32;
                let bx = cx - bw / 2;
                canvas.fill_rect(bx, y, bw, bh, *accent);
                canvas.draw_text_centered(label, cx, y + (32.0 * unit) as i32, 52.0 * unit, (0x00, 0x00, 0x00));
                buttons.push(TouchButton {
                    x: bx,
                    y,
                    w: bw,
                    h: bh,
                    action_name: action_name.clone(),
                    context: context.clone(),
                });
                y += bh + (8.0 * unit) as i32;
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

fn format_local_clock(now_ms: i64, tz_offset_secs: i64) -> (String, String, i64) {
    let local_secs = now_ms / 1000 + tz_offset_secs;
    let days = local_secs.div_euclid(86_400);
    let sod = local_secs.rem_euclid(86_400);
    let hh = sod / 3600;
    let mm = (sod % 3600) / 60;
    let (year, month, day) = civil_from_days(days);
    let dow_names = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    let dow = dow_names[days.rem_euclid(7) as usize];
    (
        format!("{hh:02}:{mm:02}"),
        format!("{year:04}-{month:02}-{day:02}  {dow}"),
        local_secs / 60,
    )
}

pub fn render_standby_frame(
    w: usize,
    h: usize,
    now_ms: i64,
    tz_offset_secs: i64,
    bat_pct: Option<u8>,
    charging: bool,
    online: bool,
) -> Canvas {
    let mut c = Canvas::new_black(w, h);
    let unit = (w.min(h) as f32) / 1440.0;
    let cx = w as i32 / 2;
    let (time_str, date_str, minute_idx) = format_local_clock(now_ms, tz_offset_secs);
    // Subtle 5-minute vertical shift prevents OLED burn-in on static pixels.
    let shift_y = ((minute_idx.rem_euclid(5) as i32) - 2) * (32.0 * unit) as i32;
    let cy = h as i32 / 2 + shift_y;

    c.draw_text_centered(&time_str, cx, cy - (190.0 * unit) as i32, 260.0 * unit, (0xf1, 0xf5, 0xf9));
    c.draw_text_centered(&date_str, cx, cy + (100.0 * unit) as i32, 54.0 * unit, (0x94, 0xa3, 0xb8));

    let net_label = if online { "Online" } else { "Connecting" };
    let dot_color = if online { (0x22, 0xc5, 0x5e) } else { (0xf5, 0x9e, 0x0b) };
    let status_text = match bat_pct {
        Some(pct) if charging => format!("{net_label}  ·  {pct}% +"),
        Some(pct) => format!("{net_label}  ·  {pct}%"),
        None => net_label.to_string(),
    };
    let bottom_y = h as i32 - (260.0 * unit) as i32;
    c.fill_circle(cx as f32, (bottom_y - (44.0 * unit) as i32) as f32, 10.0 * unit, dot_color);
    c.draw_text_centered(&status_text, cx, bottom_y, 44.0 * unit, (0x64, 0x74, 0x8b));
    c.draw_text_centered(
        "Tap or press Power to talk",
        cx,
        bottom_y + (70.0 * unit) as i32,
        36.0 * unit,
        (0x47, 0x55, 0x69),
    );
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn standby_frame_formats_clock_and_renders_pixels() {
        // 2026-12-26 13:45:00 UTC == 21:45 UTC+8
        let (t, d, _) = format_local_clock(1_798_292_700_000, 28_800);
        assert_eq!(t, "21:45");
        assert_eq!(d, "2026-12-26  Sat");
        let frame = render_standby_frame(360, 640, 1_798_292_700_000, 28_800, Some(60), false, true);
        assert!(frame.has_non_black_pixel());
    }

    #[test]
    fn status_frames_render_expected_pixels() {
        let idle = render_status_frame(360, 640, IndicatorState::Idle);
        assert!(!idle.has_non_black_pixel());
        let listen = render_status_frame(360, 640, IndicatorState::Listen);
        assert!(listen.has_non_black_pixel());
        let speak = render_status_frame(360, 640, IndicatorState::Speak(180));
        assert!(speak.has_non_black_pixel());
    }

    #[test]
    fn renders_weather_surface_with_hero_and_badge_row() {
        let weather = json!({
            "kind": "weather",
            "sticky": false,
            "ttlSecs": 25,
            "a2ui": {
                "createSurface": {
                    "dataModel": { "accent": "#6FA8DC" },
                    "components": [
                        { "id": "temp", "component": "Text", "text": "-2°", "variant": "hero", "color": "#FFFFFF" },
                        { "id": "sub", "component": "Text", "text": "Clear · Hangzhou", "variant": "h2", "color": "#D1D5DB" },
                        { "id": "m0", "component": "Badge", "text": "-4°–4°", "color": "#6FA8DC" },
                        { "id": "m1", "component": "Badge", "text": "Rain 10%", "color": "#6FA8DC" },
                        { "id": "metrics", "component": "Row", "children": ["m0", "m1"], "gap": "sm", "wrap": true },
                        { "id": "root", "component": "Column", "children": ["temp", "sub", "metrics"] }
                    ]
                }
            }
        });
        let rendered = render_card(720, 1280, &weather, 0).expect("weather card");
        assert!(rendered.canvas.count_non_black_pixels() > 500);
    }

    #[test]
    fn renders_valid_a2ui_card_and_rejects_invalid() {
        assert!(render_card(360, 640, &json!({}), 0).is_none());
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
        let rendered = render_card(360, 640, &card, 0).expect("valid card");
        assert!(rendered.canvas.has_non_black_pixel());
        assert_eq!(rendered.kind, "timer");
        assert!(rendered.sticky);
        assert!(rendered.countdown);
        assert_eq!(rendered.buttons.len(), 1);
        assert_eq!(rendered.buttons[0].action_name, "cancel_timer");
    }
}
