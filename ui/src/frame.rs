//! Server-side A2UI v0.8 rasterizer for small/thin displays (e.g., ESP32-S3 240x240 ST7789, e-ink).
//! Renders pure `#000000` frames containing CJK/Latin typography, photos, SVGs, and live countdowns.

use crate::a2ui::extract_card_summary;
use ab_glyph::{Font, FontArc, FontVec, PxScale, ScaleFont};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use image::{imageops::FilterType, ImageFormat, Rgba, RgbaImage};
use mayphus_skills::timers::format_remaining;
use serde_json::Value;
use std::{io::Cursor, sync::OnceLock};

#[derive(Debug, Clone)]
pub struct FrameMeta {
    pub kind: String,
    pub ttl_secs: u64,
    pub countdown: bool,
}

static FONT_CACHE: OnceLock<Option<FontArc>> = OnceLock::new();

fn load_system_font() -> Option<&'static FontArc> {
    FONT_CACHE
        .get_or_init(|| {
            let mut candidates: Vec<(String, u32)> = Vec::new();
            if let Ok(custom) = std::env::var("MAYPHUS_FONT_PATH") {
                let p = custom.trim();
                if !p.is_empty() {
                    candidates.push((p.to_string(), 0));
                }
            }
            for (path, idx) in [
                // Linux (Noto CJK collection index 2 is typically SC)
                ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 2),
                ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 0),
                ("/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc", 2),
                ("/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc", 0),
                ("/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf", 0),
                ("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", 0),
                // macOS
                ("/System/Library/Fonts/PingFang.ttc", 0),
                ("/System/Library/Fonts/Hiragino Sans GB.ttc", 0),
                ("/System/Library/Fonts/Supplemental/Arial Unicode.ttf", 0),
                ("/System/Library/Fonts/Helvetica.ttc", 0),
            ] {
                candidates.push((path.to_string(), idx));
            }
            for (path, idx) in candidates {
                let Ok(bytes) = std::fs::read(&path) else {
                    continue;
                };
                if let Ok(fv) = FontVec::try_from_vec_and_index(bytes.clone(), idx) {
                    return Some(FontArc::from(fv));
                }
                if idx != 0 {
                    if let Ok(fv) = FontVec::try_from_vec_and_index(bytes, 0) {
                        return Some(FontArc::from(fv));
                    }
                }
            }
            None
        })
        .as_ref()
}

fn find_image_data_uri(card: &Value) -> Option<String> {
    let comps = card.pointer("/a2ui/components")?.as_array()?;
    for c in comps {
        let raw = c
            .pointer("/component/Image/url")
            .or_else(|| c.pointer("/component/Image/src"))
            .and_then(Value::as_str);
        if let Some(src) = raw {
            let trimmed = src.trim();
            if trimmed.starts_with("data:image/") {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn find_svg_markup(card: &Value) -> Option<String> {
    let comps = card.pointer("/a2ui/components")?.as_array()?;
    for c in comps {
        let raw = c
            .pointer("/component/Svg/markup")
            .or_else(|| c.pointer("/component/Svg/svg"))
            .and_then(Value::as_str);
        if let Some(svg) = raw {
            let trimmed = svg.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn decode_data_uri_image(uri: &str) -> Option<RgbaImage> {
    let (_, b64_part) = uri.split_once(",")?;
    let bytes = B64.decode(b64_part.trim()).ok()?;
    let dyn_img = image::load_from_memory(&bytes).ok()?;
    Some(dyn_img.to_rgba8())
}

fn rasterize_svg(svg: &str, max_w: u32, max_h: u32) -> Option<RgbaImage> {
    let opt = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_str(svg, &opt).ok()?;
    let sz = tree.size();
    if sz.width() <= 0.0 || sz.height() <= 0.0 {
        return None;
    }
    let sx = max_w as f32 / sz.width();
    let sy = max_h as f32 / sz.height();
    let scale = sx.min(sy).max(0.01);
    let pw = (sz.width() * scale).round().clamp(1.0, max_w as f32) as u32;
    let ph = (sz.height() * scale).round().clamp(1.0, max_h as f32) as u32;

    let mut pixmap = resvg::tiny_skia::Pixmap::new(pw, ph)?;
    let tf = resvg::tiny_skia::Transform::from_scale(scale, scale);
    resvg::render(&tree, tf, &mut pixmap.as_mut());

    // resvg outputs premultiplied RGBA; un-premultiply for clean blending.
    let mut out = RgbaImage::new(pw, ph);
    for (dst, src) in out.pixels_mut().zip(pixmap.data().chunks_exact(4)) {
        let a = src[3];
        if a == 0 {
            *dst = Rgba([0, 0, 0, 0]);
        } else if a == 255 {
            *dst = Rgba([src[0], src[1], src[2], 255]);
        } else {
            let af = a as f32 / 255.0;
            *dst = Rgba([
                ((src[0] as f32) / af).round().min(255.0) as u8,
                ((src[1] as f32) / af).round().min(255.0) as u8,
                ((src[2] as f32) / af).round().min(255.0) as u8,
                a,
            ]);
        }
    }
    Some(out)
}

fn blit_rgba_blend(canvas: &mut RgbaImage, overlay: &RgbaImage, ox: i32, oy: i32) {
    let cw = canvas.width() as i32;
    let ch = canvas.height() as i32;
    for (y, row) in overlay.rows().enumerate() {
        let dy = oy + y as i32;
        if dy < 0 || dy >= ch {
            continue;
        }
        for (x, p) in row.enumerate() {
            let dx = ox + x as i32;
            if dx < 0 || dx >= cw || p[3] == 0 {
                continue;
            }
            let bg = canvas.get_pixel_mut(dx as u32, dy as u32);
            let a = p[3] as f32 / 255.0;
            let inv = 1.0 - a;
            bg[0] = (p[0] as f32 * a + bg[0] as f32 * inv).round().min(255.0) as u8;
            bg[1] = (p[1] as f32 * a + bg[1] as f32 * inv).round().min(255.0) as u8;
            bg[2] = (p[2] as f32 * a + bg[2] as f32 * inv).round().min(255.0) as u8;
            bg[3] = 255;
        }
    }
}

fn fill_rect(canvas: &mut RgbaImage, x: i32, y: i32, w: i32, h: i32, color: Rgba<u8>) {
    let x0 = x.max(0) as u32;
    let y0 = y.max(0) as u32;
    let x1 = (x + w).min(canvas.width() as i32).max(0) as u32;
    let y1 = (y + h).min(canvas.height() as i32).max(0) as u32;
    for py in y0..y1 {
        for px in x0..x1 {
            canvas.put_pixel(px, py, color);
        }
    }
}

fn fill_rounded_rect(
    canvas: &mut RgbaImage,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    r: i32,
    color: Rgba<u8>,
) {
    let r = r.min(w / 2).min(h / 2).max(0);
    let r2 = (r * r) as f32;
    for py in y.max(0)..(y + h).min(canvas.height() as i32) {
        for px in x.max(0)..(x + w).min(canvas.width() as i32) {
            let cx = if px < x + r {
                x + r - 1
            } else if px >= x + w - r {
                x + w - r
            } else {
                px
            };
            let cy = if py < y + r {
                y + r - 1
            } else if py >= y + h - r {
                y + h - r
            } else {
                py
            };
            let dx = (px - cx) as f32;
            let dy = (py - cy) as f32;
            if dx * dx + dy * dy <= r2 + 0.5 {
                canvas.put_pixel(px as u32, py as u32, color);
            }
        }
    }
}

fn measure_text_width(font: &FontArc, text: &str, px: f32) -> f32 {
    let sf = font.as_scaled(PxScale::from(px));
    let mut w = 0.0f32;
    let mut prev = None;
    for ch in text.chars() {
        let gid = sf.glyph_id(ch);
        if let Some(p) = prev {
            w += sf.kern(p, gid);
        }
        w += sf.h_advance(gid);
        prev = Some(gid);
    }
    w
}

/// CJK-aware line wrapper measuring true glyph widths.
fn wrap_text(font: &FontArc, text: &str, px: f32, max_w: f32, max_lines: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        for ch in trimmed.chars() {
            let cand_w = if cur.is_empty() {
                measure_text_width(font, &ch.to_string(), px)
            } else {
                measure_text_width(font, &cur, px) + measure_text_width(font, &ch.to_string(), px)
            };
            if !cur.is_empty() && cand_w > max_w {
                lines.push(std::mem::take(&mut cur));
                if lines.len() >= max_lines {
                    if let Some(last) = lines.last_mut() {
                        if !last.ends_with('…') {
                            let mut trimmed_last: String = last.chars().collect();
                            trimmed_last.pop();
                            trimmed_last.push('…');
                            *last = trimmed_last;
                        }
                    }
                    return lines;
                }
                if ch == ' ' {
                    continue;
                }
            }
            cur.push(ch);
        }
        if !cur.is_empty() {
            lines.push(std::mem::take(&mut cur));
            if lines.len() >= max_lines {
                return lines;
            }
        }
    }
    lines
}

fn draw_text(
    canvas: &mut RgbaImage,
    font: &FontArc,
    x: f32,
    y_top: f32,
    text: &str,
    px: f32,
    color: [u8; 3],
) {
    let sf = font.as_scaled(PxScale::from(px));
    let baseline = y_top + sf.ascent();
    let cw = canvas.width() as i32;
    let ch = canvas.height() as i32;
    let mut caret = x;
    let mut prev = None;
    for ch_val in text.chars() {
        let gid = sf.glyph_id(ch_val);
        if let Some(p) = prev {
            caret += sf.kern(p, gid);
        }
        let glyph = gid.with_scale_and_position(PxScale::from(px), ab_glyph::point(caret, baseline));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            outlined.draw(|gx, gy, cov| {
                let px_x = bounds.min.x as i32 + gx as i32;
                let px_y = bounds.min.y as i32 + gy as i32;
                if px_x < 0 || px_x >= cw || px_y < 0 || px_y >= ch || cov <= 0.01 {
                    return;
                }
                let bg = canvas.get_pixel_mut(px_x as u32, px_y as u32);
                let inv = 1.0 - cov;
                bg[0] = (color[0] as f32 * cov + bg[0] as f32 * inv).round().min(255.0) as u8;
                bg[1] = (color[1] as f32 * cov + bg[1] as f32 * inv).round().min(255.0) as u8;
                bg[2] = (color[2] as f32 * cov + bg[2] as f32 * inv).round().min(255.0) as u8;
                bg[3] = 255;
            });
        }
        caret += sf.h_advance(gid);
        prev = Some(gid);
    }
}

pub fn render_card_rgba(
    card: &Value,
    width: u32,
    height: u32,
    now_ms: i64,
) -> Option<(RgbaImage, FrameMeta)> {
    let summary = extract_card_summary(card)?;
    let (ar, ag, ab) = summary.primary_color_rgb;
    let accent = [ar, ag, ab];
    let white = [255u8, 255, 255];
    let light = [214u8, 219, 226];
    let muted = [148u8, 156, 168];

    let mut canvas = RgbaImage::from_pixel(width, height, Rgba([0, 0, 0, 255]));
    let font = load_system_font();
    let pad = (width as f32 * 0.065).round().max(8.0) as i32;
    let inner_w = (width as i32 - pad * 2).max(32) as f32;

    let img_uri = find_image_data_uri(card);
    let svg_markup = find_svg_markup(card);
    let has_text = summary.hero.is_some()
        || summary.heading.is_some()
        || summary.subtitle.is_some()
        || summary.body.is_some();

    // Top thin accent bar on pure #000000 canvas.
    fill_rect(&mut canvas, 0, 0, width as i32, 4, Rgba([ar, ag, ab, 255]));

    if let Some(uri) = img_uri {
        if let Some(pic) = decode_data_uri_image(&uri) {
            let max_h = if has_text {
                (height as f32 * 0.68) as u32
            } else {
                height.saturating_sub(16)
            };
            let max_w = width.saturating_sub((pad * 2) as u32);
            let scale = (max_w as f32 / pic.width().max(1) as f32)
                .min(max_h as f32 / pic.height().max(1) as f32);
            let nw = (pic.width() as f32 * scale).round().max(1.0) as u32;
            let nh = (pic.height() as f32 * scale).round().max(1.0) as u32;
            let resized = image::imageops::resize(&pic, nw, nh, FilterType::Triangle);
            let ox = (width as i32 - nw as i32) / 2;
            let oy = if has_text {
                12 + (max_h as i32 - nh as i32) / 2
            } else {
                (height as i32 - nh as i32) / 2
            };
            blit_rgba_blend(&mut canvas, &resized, ox, oy);
            if let Some(f) = font {
                let mut ty = oy as f32 + nh as f32 + 10.0;
                if let Some(h) = summary.heading.as_deref() {
                    let lines = wrap_text(f, h, 20.0, inner_w, 1);
                    if let Some(l) = lines.first() {
                        let tw = measure_text_width(f, l, 20.0);
                        draw_text(&mut canvas, f, (width as f32 - tw) / 2.0, ty, l, 20.0, white);
                        ty += 24.0;
                    }
                }
                if let Some(sub) = summary.subtitle.as_deref() {
                    let lines = wrap_text(f, sub, 14.0, inner_w, 2);
                    for l in lines {
                        let tw = measure_text_width(f, &l, 14.0);
                        draw_text(&mut canvas, f, (width as f32 - tw) / 2.0, ty, &l, 14.0, muted);
                        ty += 17.0;
                    }
                }
            }
            return Some((
                canvas,
                FrameMeta {
                    kind: summary.kind,
                    ttl_secs: summary.ttl_secs,
                    countdown: summary.countdown,
                },
            ));
        }
    }

    let mut svg_bottom_y: Option<f32> = None;
    let mut svg_right_margin = 0.0f32;
    if let Some(svg) = svg_markup {
        let icon_sz = if summary.kind == "weather" {
            (width as f32 * 0.30).round() as u32
        } else {
            (width as f32 * 0.48).round() as u32
        };
        if let Some(svg_img) = rasterize_svg(&svg, icon_sz, icon_sz) {
            if summary.kind == "weather" {
                let ox = width as i32 - pad - svg_img.width() as i32;
                let oy = 18;
                blit_rgba_blend(&mut canvas, &svg_img, ox, oy);
                svg_right_margin = svg_img.width() as f32 + 8.0;
            } else {
                let ox = (width as i32 - svg_img.width() as i32) / 2;
                let oy = if has_text { 28 } else { (height as i32 - svg_img.height() as i32) / 2 };
                blit_rgba_blend(&mut canvas, &svg_img, ox, oy);
                svg_bottom_y = Some(oy as f32 + svg_img.height() as f32 + 10.0);
            }
        }
    }

    if let Some(f) = font {
        let eyebrow = summary.kind.to_ascii_uppercase();
        draw_text(&mut canvas, f, pad as f32, 12.0, &eyebrow, 13.0, accent);

        let mut y = svg_bottom_y.unwrap_or(34.0);
        let hero_text = if summary.countdown {
            summary
                .fire_at_ms
                .map(|fire| format_remaining(fire - now_ms))
                .or_else(|| summary.hero.clone())
        } else {
            summary.hero.clone()
        };
        if let Some(hero) = hero_text.as_deref().filter(|s| !s.is_empty()) {
            let hero_w = (inner_w - svg_right_margin).max(60.0);
            let mut h_px = 54.0f32;
            while h_px > 26.0 && measure_text_width(f, hero, h_px) > hero_w {
                h_px -= 4.0;
            }
            draw_text(&mut canvas, f, pad as f32, y, hero, h_px, white);
            y += h_px + 8.0;
        }
        if let Some(heading) = summary.heading.as_deref().filter(|s| !s.is_empty()) {
            let lines = wrap_text(f, heading, 21.0, inner_w, 2);
            for l in lines {
                draw_text(&mut canvas, f, pad as f32, y, &l, 21.0, white);
                y += 25.0;
            }
            y += 2.0;
        }
        if let Some(sub) = summary.subtitle.as_deref().filter(|s| !s.is_empty()) {
            let lines = wrap_text(f, sub, 15.0, inner_w, 2);
            for l in lines {
                draw_text(&mut canvas, f, pad as f32, y, &l, 15.0, light);
                y += 19.0;
            }
            y += 4.0;
        }
        if let Some(body) = summary.body.as_deref().filter(|s| !s.is_empty()) {
            let max_y = height as f32 - 34.0;
            if y < max_y {
                let max_lines = (((max_y - y) / 16.0).floor() as usize).clamp(1, 5);
                let lines = wrap_text(f, body, 13.5, inner_w, max_lines);
                for l in lines {
                    draw_text(&mut canvas, f, pad as f32, y, &l, 13.5, muted);
                    y += 16.5;
                }
            }
        }
        if !summary.badges.is_empty() {
            let badge_bg = Rgba([ar / 4, ag / 4, ab / 4, 255]);
            let mut bx = pad as f32;
            let mut by = (y + 4.0).max(height as f32 - 52.0).min(height as f32 - 26.0);
            for b in summary.badges.iter().take(4) {
                let bw = measure_text_width(f, b, 12.0) + 12.0;
                if bx + bw > width as f32 - pad as f32 && bx > pad as f32 {
                    bx = pad as f32;
                    by += 22.0;
                }
                if by + 18.0 > height as f32 - 4.0 {
                    break;
                }
                fill_rounded_rect(&mut canvas, bx.round() as i32, by.round() as i32, bw.round() as i32, 18, 6, badge_bg);
                draw_text(&mut canvas, f, bx + 6.0, by + 3.0, b, 12.0, white);
                bx += bw + 6.0;
            }
        }
    }

    Some((
        canvas,
        FrameMeta {
            kind: summary.kind,
            ttl_secs: summary.ttl_secs,
            countdown: summary.countdown,
        },
    ))
}

/// Converts an RGBA image directly to big-endian RGB565 bytes for ST7789 SPI DMA.
pub fn rgba_to_rgb565_be(img: &RgbaImage) -> Vec<u8> {
    let mut out = Vec::with_capacity((img.width() * img.height() * 2) as usize);
    for p in img.pixels() {
        let r = (p[0] as u16) >> 3;
        let g = (p[1] as u16) >> 2;
        let b = (p[2] as u16) >> 3;
        let rgb565 = (r << 11) | (g << 5) | b;
        out.extend_from_slice(&rgb565.to_be_bytes());
    }
    out
}

pub fn rgba_to_png(img: &RgbaImage) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    img.write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
        .map_err(|e| format!("png encode failed: {e}"))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::a2ui::{build_notice_surface, build_picture_surface, build_timer_surface, build_weather_surface};
    use mayphus::types::TimerRecord;
    use serde_json::json;

    #[test]
    fn renders_notice_card_with_cjk_and_latin() {
        let card = build_notice_surface("notice", "提醒", "今晚八点记得买牛奶", "Mayphus 家庭助手", "#3B82F6", 20);
        let (img, meta) = render_card_rgba(&card, 240, 240, 1_700_000_000_000).expect("render");
        assert_eq!(meta.kind, "notice");
        let raw = rgba_to_rgb565_be(&img);
        assert_eq!(raw.len(), 240 * 240 * 2);
        assert!(raw.iter().any(|&b| b != 0), "rendered frame should not be blank");
        let png = rgba_to_png(&img).expect("png");
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G']));
    }

    #[test]
    fn renders_timer_countdown_card() {
        let now = 1_700_000_000_000;
        let rec = TimerRecord {
            id: "t1".into(),
            kind: "timer".into(),
            label: "煮面".into(),
            fire_at_ms: now + 95_000,
            duration_ms: 95_000,
            node_id: "esp32-cube".into(),
            status: "active".into(),
            created_at_ms: now,
            updated_at_ms: now,
        };
        let card = build_timer_surface(&rec, now, 28_800, false);
        let (img, meta) = render_card_rgba(&card, 240, 240, now).expect("render timer");
        assert!(meta.countdown);
        assert_eq!(img.dimensions(), (240, 240));
    }

    #[test]
    fn renders_weather_svg_card() {
        let wx = json!({
            "location": "Hangzhou",
            "condition": "Sunny",
            "temperature_c": 22.0,
            "feels_like_c": 21.0,
            "humidity_pct": 55.0,
            "wind_kmh": 8.0,
            "today": { "low_c": 14.0, "high_c": 24.0, "rain_prob_pct": 10.0 },
            "tomorrow": { "low_c": 15.0, "high_c": 25.0, "rain_prob_pct": 5.0 }
        });
        let card = build_weather_surface(&wx).expect("weather card");
        let (img, meta) = render_card_rgba(&card, 240, 240, 0).expect("render weather");
        assert_eq!(meta.kind, "weather");
        assert!(img.pixels().any(|p| p[0] > 0 || p[1] > 0 || p[2] > 0));
    }

    #[test]
    fn renders_picture_data_uri_card() {
        let src_img = RgbaImage::from_pixel(32, 32, Rgba([220, 80, 60, 255]));
        let mut png_bytes = Vec::new();
        src_img
            .write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
            .unwrap();
        let data_uri = format!("data:image/png;base64,{}", B64.encode(png_bytes));
        let card = build_picture_surface("猫猫", "客厅监控", Some(&data_uri), "cat", "#22C55E", 20, None);
        let (img, meta) = render_card_rgba(&card, 240, 240, 0).expect("render pic");
        assert_eq!(meta.kind, "picture");
        let center = img.get_pixel(120, 80);
        assert!(center[0] > 180, "expected red picture pixel at center, got {:?}", center);
    }
}
