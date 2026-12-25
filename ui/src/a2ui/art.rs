//! Zero-dependency procedural PNG art generator for themed persona standby cards.
//! Produces compact 112x72 RGB888 PNG `data:image/png;base64,...` URIs cached via `OnceLock`,
//! compatible with `--no-default-features`, ESP32-S3, Android, Pi 4, `/display`, and YouTube overlay.

use std::sync::OnceLock;

const ART_W: usize = 112;
const ART_H: usize = 72;

static HAL_EYE: OnceLock<String> = OnceLock::new();
static BAYMAX_EYES: OnceLock<String> = OnceLock::new();
static SHANIU_HOLO: OnceLock<String> = OnceLock::new();
static TARS_TERMINAL: OnceLock<String> = OnceLock::new();
static JARVIS_HUD: OnceLock<String> = OnceLock::new();

pub fn persona_art_data_uri(art_id: &str) -> Option<&'static str> {
    match art_id.trim() {
        "hal_eye" => Some(HAL_EYE.get_or_init(|| encode_png_data_uri(ART_W, ART_H, &render_hal_eye()))),
        "baymax_eyes" => Some(BAYMAX_EYES.get_or_init(|| encode_png_data_uri(ART_W, ART_H, &render_baymax_eyes()))),
        "shaniu_holo" => Some(SHANIU_HOLO.get_or_init(|| encode_png_data_uri(ART_W, ART_H, &render_shaniu_holo()))),
        "tars_terminal" => Some(TARS_TERMINAL.get_or_init(|| encode_png_data_uri(ART_W, ART_H, &render_tars_terminal()))),
        "jarvis_hud" => Some(JARVIS_HUD.get_or_init(|| encode_png_data_uri(ART_W, ART_H, &render_jarvis_hud()))),
        _ => None,
    }
}

#[inline]
fn set_px(buf: &mut [u8], x: usize, y: usize, r: u8, g: u8, b: u8) {
    let idx = (y * ART_W + x) * 3;
    buf[idx] = r;
    buf[idx + 1] = g;
    buf[idx + 2] = b;
}

#[inline]
fn clamp_u8(v: f32) -> u8 {
    v.round().clamp(0.0, 255.0) as u8
}

fn render_hal_eye() -> Vec<u8> {
    let mut rgb = vec![0u8; ART_W * ART_H * 3];
    let cx = (ART_W as f32) * 0.5;
    let cy = (ART_H as f32) * 0.5;
    for y in 0..ART_H {
        for x in 0..ART_W {
            let dx = x as f32 - cx + 0.5;
            let dy = y as f32 - cy + 0.5;
            let d = (dx * dx + dy * dy).sqrt();
            if d > 33.5 {
                continue;
            }
            if d >= 29.0 {
                // Brushed silver bezel ring
                let sheen = 0.65 + 0.35 * ((dx * -0.5 + dy * -0.86) / 33.0);
                let c = clamp_u8(155.0 * sheen + 28.0);
                set_px(&mut rgb, x, y, c, c, c);
            } else if d >= 26.5 {
                set_px(&mut rgb, x, y, 24, 24, 28);
            } else {
                // Deep crimson radial glow + hot red core
                let t = (d / 26.5).clamp(0.0, 1.0);
                let mut r = 255.0 * (1.0 - t * t * 0.88);
                let mut g = 32.0 * (1.0 - t).powi(3);
                let mut b = 18.0 * (1.0 - t).powi(4);
                // Bright inner iris dot
                if d < 5.5 {
                    let k = 1.0 - d / 5.5;
                    r = (r + 120.0 * k).min(255.0);
                    g = (g + 200.0 * k * k).min(255.0);
                    b = (b + 120.0 * k * k).min(255.0);
                }
                // Crisp lens specular highlight
                let hx = dx + 8.5;
                let hy = dy + 9.0;
                let hd = (hx * hx + hy * hy).sqrt();
                if hd < 4.0 {
                    let hk = (1.0 - hd / 4.0).powi(2);
                    r = (r + 220.0 * hk).min(255.0);
                    g = (g + 200.0 * hk).min(255.0);
                    b = (b + 200.0 * hk).min(255.0);
                }
                set_px(&mut rgb, x, y, clamp_u8(r), clamp_u8(g), clamp_u8(b));
            }
        }
    }
    rgb
}

fn render_baymax_eyes() -> Vec<u8> {
    let mut rgb = vec![0u8; ART_W * ART_H * 3];
    let w = ART_W as f32;
    let h = ART_H as f32;
    // Rounded warm-white pill face
    let rx = 4.0f32;
    let ry = 4.0f32;
    let rad = 28.0f32;
    let inner_x0 = rx + rad;
    let inner_x1 = w - rx - rad;
    let inner_y0 = ry + rad;
    let inner_y1 = h - ry - rad;
    let cy = h * 0.5;
    let eye_l = w * 0.5 - 24.0;
    let eye_r = w * 0.5 + 24.0;

    for y in 0..ART_H {
        for x in 0..ART_W {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let cx = px.clamp(inner_x0, inner_x1);
            let qy = py.clamp(inner_y0, inner_y1);
            let dist = ((px - cx).powi(2) + (py - qy).powi(2)).sqrt();
            if dist > rad + 1.0 {
                continue;
            }
            let face_alpha = (rad + 0.5 - dist).clamp(0.0, 1.0);
            // Soft bottom shading on Baymax vinyl white face
            let shade = 1.0 - 0.08 * ((py / h) - 0.35).max(0.0);
            let mut r = 248.0 * shade;
            let mut g = 250.0 * shade;
            let mut b = 252.0 * shade;

            // Left & right circular eyes + connecting bar
            let dl = ((px - eye_l).powi(2) + (py - cy).powi(2)).sqrt();
            let dr = ((px - eye_r).powi(2) + (py - cy).powi(2)).sqrt();
            let bar = if px >= eye_l && px <= eye_r {
                (py - cy).abs() - 1.9
            } else {
                99.0
            };
            let eye_sdf = (dl - 7.8).min(dr - 7.8).min(bar);
            if eye_sdf < 1.0 {
                let ink = (0.7 - eye_sdf).clamp(0.0, 1.0);
                r = r * (1.0 - ink) + 17.0 * ink;
                g = g * (1.0 - ink) + 24.0 * ink;
                b = b * (1.0 - ink) + 39.0 * ink;
            }
            set_px(
                &mut rgb,
                x,
                y,
                clamp_u8(r * face_alpha),
                clamp_u8(g * face_alpha),
                clamp_u8(b * face_alpha),
            );
        }
    }
    rgb
}

/// Self-contained atan2 approximation (avoids linking GLIBC_2.43 `atan2f` when cross-compiling).
#[inline]
fn approx_atan2(y: f32, x: f32) -> f32 {
    let pi = std::f32::consts::PI;
    let ax = x.abs();
    let ay = y.abs();
    let a = ax.min(ay) / ax.max(ay).max(1e-6);
    let s = a * a;
    let mut r = ((-0.046_496_475 * s + 0.159_314_22) * s - 0.327_622_77) * s * a + a;
    if ay > ax {
        r = 1.570_796_4 - r;
    }
    if x < 0.0 {
        r = pi - r;
    }
    if y < 0.0 {
        -r
    } else {
        r
    }
}

fn render_shaniu_holo() -> Vec<u8> {
    let mut rgb = vec![0u8; ART_W * ART_H * 3];
    let cx = (ART_W as f32) * 0.5;
    let cy = (ART_H as f32) * 0.5;
    for y in 0..ART_H {
        for x in 0..ART_W {
            let dx = x as f32 - cx + 0.5;
            let dy = y as f32 - cy + 0.5;
            let d = (dx * dx + dy * dy).sqrt();
            let mut glow = 0.0f32;
            // Concentric holographic rings
            for ring in [16.0f32, 24.0, 31.0] {
                let rd = (d - ring).abs();
                if rd < 2.2 {
                    glow = glow.max((1.0 - rd / 2.2).powi(2) * if ring > 28.0 { 0.7 } else { 0.95 });
                }
            }
            // Radial ticks on outer band
            if (26.5..=29.5).contains(&d) {
                let ang = approx_atan2(dy, dx).abs();
                let sector = (ang * 6.0 / std::f32::consts::PI).fract();
                if !(0.12..=0.88).contains(&sector) {
                    glow = glow.max(0.55);
                }
            }
            // Central glowing diamond core
            let manhattan = dx.abs() + dy.abs();
            if manhattan < 10.5 {
                let k = 1.0 - manhattan / 10.5;
                glow = (glow + 0.95 * k.powf(0.8)).min(1.25);
            }
            if glow > 0.01 {
                let r = (56.0 * glow + 120.0 * (glow - 0.85).max(0.0)).min(255.0);
                let g = (189.0 * glow + 100.0 * (glow - 0.85).max(0.0)).min(255.0);
                let b = (248.0 * glow).min(255.0);
                set_px(&mut rgb, x, y, clamp_u8(r), clamp_u8(g), clamp_u8(b));
            }
        }
    }
    rgb
}

fn render_tars_terminal() -> Vec<u8> {
    let mut rgb = vec![0u8; ART_W * ART_H * 3];
    // Four articulated monolith slabs
    let slab_w = 13usize;
    let gap = 5usize;
    let total_w = 4 * slab_w + 3 * gap;
    let start_x = (ART_W - total_w) / 2;
    let top_y = 9usize;
    let bot_y = ART_H - 9;
    for i in 0..4 {
        let x0 = start_x + i * (slab_w + gap);
        let y_shift = if i == 1 || i == 2 { 0 } else { 4 };
        for y in (top_y + y_shift)..(bot_y - y_shift) {
            for x in x0..(x0 + slab_w) {
                let edge = x == x0 || x == x0 + slab_w - 1 || y == top_y + y_shift || y == bot_y - y_shift - 1;
                let seam = y == ART_H / 2 || (i == 1 && y == ART_H / 2 - 14);
                if seam {
                    set_px(&mut rgb, x, y, 6, 48, 34);
                } else if edge {
                    set_px(&mut rgb, x, y, 52, 211, 153);
                } else {
                    let shade = 0.7 + 0.3 * (1.0 - (x - x0) as f32 / slab_w as f32);
                    set_px(
                        &mut rgb,
                        x,
                        y,
                        clamp_u8(16.0 * shade),
                        clamp_u8(165.0 * shade),
                        clamp_u8(116.0 * shade),
                    );
                }
            }
        }
    }
    rgb
}

fn render_jarvis_hud() -> Vec<u8> {
    let mut rgb = vec![0u8; ART_W * ART_H * 3];
    let cx = (ART_W as f32) * 0.5;
    let cy = (ART_H as f32) * 0.5;
    for y in 0..ART_H {
        for x in 0..ART_W {
            let dx = x as f32 - cx + 0.5;
            let dy = y as f32 - cy + 0.5;
            let d = (dx * dx + dy * dy).sqrt();
            let ang = approx_atan2(dy, dx) + std::f32::consts::PI; // 0..2pi
            let mut intensity = 0.0f32;
            // Outer arc-reactor segmented ring
            if (22.0..=30.5).contains(&d) {
                let seg = (ang / (std::f32::consts::TAU / 10.0)).fract();
                if (0.14..=0.86).contains(&seg) {
                    intensity = intensity.max(0.85);
                }
            }
            // Thin inner ring
            let r_in = (d - 16.0).abs();
            if r_in < 1.6 {
                intensity = intensity.max(1.0 - r_in / 1.6);
            }
            // Bright white-blue reactor core
            if d < 10.5 {
                intensity = (intensity + 1.15 * (1.0 - d / 10.5).powf(0.65)).min(1.4);
            }
            if intensity > 0.01 {
                let r = (96.0 * intensity + 150.0 * (intensity - 0.85).max(0.0)).min(255.0);
                let g = (178.0 * intensity + 95.0 * (intensity - 0.85).max(0.0)).min(255.0);
                let b = (255.0 * intensity).min(255.0);
                set_px(&mut rgb, x, y, clamp_u8(r), clamp_u8(g), clamp_u8(b));
            }
        }
    }
    rgb
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for &b in data {
        s1 = (s1 + b as u32) % MOD;
        s2 = (s2 + s1) % MOD;
    }
    (s2 << 16) | s1
}

fn zlib_store(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + 64);
    out.extend_from_slice(&[0x78, 0x01]);
    let mut off = 0usize;
    while off < raw.len() {
        let end = (off + 65_535).min(raw.len());
        let final_blk = if end == raw.len() { 1u8 } else { 0u8 };
        let len = (end - off) as u16;
        out.push(final_blk);
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(&raw[off..end]);
        off = end;
    }
    out.extend_from_slice(&adler32(raw).to_be_bytes());
    out
}

fn png_chunk(out: &mut Vec<u8>, ctype: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(ctype);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn encode_rgb_png(w: usize, h: usize, rgb: &[u8]) -> Vec<u8> {
    let mut scanlines = Vec::with_capacity(h * (1 + w * 3));
    for y in 0..h {
        scanlines.push(0u8); // filter type None
        let start = y * w * 3;
        scanlines.extend_from_slice(&rgb[start..start + w * 3]);
    }
    let idat = zlib_store(&scanlines);

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&(w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(h as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // 8-bit RGB, deflate, none, non-interlaced

    let mut png = Vec::with_capacity(idat.len() + 64);
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    png_chunk(&mut png, b"IHDR", &ihdr);
    png_chunk(&mut png, b"IDAT", &idat);
    png_chunk(&mut png, b"IEND", &[]);
    png
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn encode_png_data_uri(w: usize, h: usize, rgb: &[u8]) -> String {
    let png = encode_rgb_png(w, h, rgb);
    format!("data:image/png;base64,{}", base64_encode(&png))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_png_data_uris_for_all_persona_arts() {
        for id in ["hal_eye", "baymax_eyes", "shaniu_holo", "tars_terminal", "jarvis_hud"] {
            let uri = persona_art_data_uri(id).expect("art uri");
            assert!(uri.starts_with("data:image/png;base64,iVBORw0KGgo"), "{id}: bad png header");
            assert!(uri.len() > 1000, "{id}: unexpectedly small");
        }
        assert!(persona_art_data_uri("unknown_art").is_none());
    }
}
