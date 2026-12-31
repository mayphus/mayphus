//! Zero-dependency procedural PNG art generator for themed persona standby cards.
//! Produces compact 112x72 RGB888 PNG `data:image/png;base64,...` URIs cached via `OnceLock`,
//! compatible with `--no-default-features`, ESP32-S3, Android, Pi 4, `/display`, and YouTube overlay.

use std::sync::OnceLock;

const ART_W: usize = 112;
const ART_H: usize = 72;

static HAL_EYE: OnceLock<String> = OnceLock::new();
static BAYMAX_EYES: OnceLock<String> = OnceLock::new();
static HER_INFINITY: OnceLock<String> = OnceLock::new();
static GLADOS_EYE: OnceLock<String> = OnceLock::new();
static MOSS_EYE: OnceLock<String> = OnceLock::new();
static TARS_TERMINAL: OnceLock<String> = OnceLock::new();
static JARVIS_HUD: OnceLock<String> = OnceLock::new();

pub fn persona_art_data_uri(art_id: &str) -> Option<&'static str> {
    match art_id.trim() {
        "hal_eye" => Some(HAL_EYE.get_or_init(|| encode_png_data_uri(ART_W, ART_H, &render_hal_eye()))),
        "baymax_eyes" => Some(BAYMAX_EYES.get_or_init(|| encode_png_data_uri(ART_W, ART_H, &render_baymax_eyes()))),
        "her_infinity" => Some(HER_INFINITY.get_or_init(|| encode_png_data_uri(ART_W, ART_H, &render_her_infinity()))),
        "glados_eye" => Some(GLADOS_EYE.get_or_init(|| encode_png_data_uri(ART_W, ART_H, &render_glados_eye()))),
        "moss_eye" => Some(MOSS_EYE.get_or_init(|| encode_png_data_uri(ART_W, ART_H, &render_moss_eye()))),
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

/// Self-contained sin approximation over radians (avoids newer GLIBC `sinf` when cross-compiling).
#[inline]
fn approx_sin(rad: f32) -> f32 {
    let pi = std::f32::consts::PI;
    let tau = std::f32::consts::TAU;
    let mut x = rad % tau;
    if x > pi {
        x -= tau;
    } else if x < -pi {
        x += tau;
    }
    // Fold into [-pi/2, pi/2]
    if x > pi * 0.5 {
        x = pi - x;
    } else if x < -pi * 0.5 {
        x = -pi - x;
    }
    let x2 = x * x;
    x * (1.0 - x2 * (0.166_666_67 - x2 * (0.008_333_334 - x2 * 0.000_198_412_7)))
}

#[inline]
fn approx_cos(rad: f32) -> f32 {
    approx_sin(rad + std::f32::consts::FRAC_PI_2)
}

fn render_her_infinity() -> Vec<u8> {
    let mut rgb = vec![0u8; ART_W * ART_H * 3];
    let cx = (ART_W as f32) * 0.5;
    let cy = (ART_H as f32) * 0.5;

    // Sample a smooth figure-8 / lemniscate of Gerono: (a*sin(t), b*sin(t)*cos(t))
    const SAMPLES: usize = 240;
    let a = 36.0f32;
    let b = 33.0f32;
    let mut pts = [(0.0f32, 0.0f32, 0.0f32); SAMPLES];
    for (i, pt) in pts.iter_mut().enumerate() {
        let t = (i as f32) * (std::f32::consts::TAU / SAMPLES as f32);
        let s = approx_sin(t);
        let c = approx_cos(t);
        // z encodes over/under crossing depth at the center
        *pt = (a * s, b * s * c, c);
    }

    for y in 0..ART_H {
        for x in 0..ART_W {
            let px = x as f32 - cx + 0.5;
            let py = y as f32 - cy + 0.5;

            let mut best_d2 = f32::MAX;
            let mut best_z = 0.0f32;
            let mut second_d2 = f32::MAX;
            for &(sx, sy, sz) in &pts {
                let dx = px - sx;
                let dy = py - sy;
                let d2 = dx * dx + dy * dy;
                if d2 < best_d2 {
                    if (sz - best_z).abs() > 0.5 {
                        second_d2 = best_d2;
                    }
                    best_d2 = d2;
                    best_z = sz;
                } else if d2 < second_d2 && (sz - best_z).abs() > 0.5 {
                    second_d2 = d2;
                }
            }

            let d = best_d2.sqrt();
            if d > 13.5 {
                continue;
            }
            // Subtle shadow on the lower strand near the center crossing
            let cross_shadow = if second_d2.sqrt() < 9.5 && best_z < 0.0 {
                0.76
            } else {
                1.0
            };
            // Warm coral-rose halo (#FB7185) + crisp luminous warm-cream ribbon core
            let halo = (1.0 - d / 13.5).max(0.0).powi(2) * 0.42;
            let band = if d < 5.2 {
                (1.0 - (d / 5.2).powi(4)).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let core = if d < 2.9 {
                (1.0 - d / 2.9).powi(2)
            } else {
                0.0
            };

            let r = (251.0 * (halo + band * 0.92) + 60.0 * core) * cross_shadow;
            let g = (113.0 * (halo + band * 0.78) + 142.0 * core) * cross_shadow;
            let bl = (133.0 * (halo + band * 0.74) + 115.0 * core) * cross_shadow;
            set_px(&mut rgb, x, y, clamp_u8(r), clamp_u8(g), clamp_u8(bl));
        }
    }
    rgb
}

fn render_glados_eye() -> Vec<u8> {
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
            if d >= 28.5 {
                // Dark anodized Aperture chassis ring with crisp side sheen
                let sheen = 0.6 + 0.4 * ((dx * -0.6 + dy * -0.8) / 33.0);
                let c = clamp_u8(88.0 * sheen + 22.0);
                set_px(&mut rgb, x, y, c, c, clamp_u8(c as f32 * 1.04));
            } else if d >= 24.5 {
                // Recessed inner lens housing + horizontal shutter hint
                let shutter = if dy.abs() > 19.0 { 16 } else { 22 };
                set_px(&mut rgb, x, y, shutter, shutter, shutter + 4);
            } else if d >= 21.5 {
                // Fine metallic aperture lip
                let edge = 1.0 - ((d - 23.0).abs() / 1.5).clamp(0.0, 1.0);
                let c = clamp_u8(54.0 + 70.0 * edge);
                set_px(&mut rgb, x, y, c, clamp_u8(c as f32 * 0.92), clamp_u8(c as f32 * 0.85));
            } else {
                // Glowing golden-amber optical core (#F97316 -> #FBBF24 -> warm white)
                let t = (d / 21.5).clamp(0.0, 1.0);
                let mut r = 255.0 * (1.0 - t * t * 0.55);
                let mut g = 188.0 * (1.0 - t * 0.72).powi(2);
                let mut b = 36.0 * (1.0 - t).powi(3);
                // Bright yellow-amber pupil center
                if d < 7.5 {
                    let k = 1.0 - d / 7.5;
                    r = (r + 80.0 * k).min(255.0);
                    g = (g + 150.0 * k).min(255.0);
                    b = (b + 145.0 * k * k).min(255.0);
                }
                // Crisp specular glint
                let hx = dx + 6.5;
                let hy = dy + 7.5;
                let hd = (hx * hx + hy * hy).sqrt();
                if hd < 3.6 {
                    let hk = (1.0 - hd / 3.6).powi(2);
                    r = (r + 220.0 * hk).min(255.0);
                    g = (g + 215.0 * hk).min(255.0);
                    b = (b + 195.0 * hk).min(255.0);
                }
                set_px(&mut rgb, x, y, clamp_u8(r), clamp_u8(g), clamp_u8(b));
            }
        }
    }
    rgb
}

fn render_moss_eye() -> Vec<u8> {
    let mut rgb = vec![0u8; ART_W * ART_H * 3];
    let w = ART_W as f32;
    let h = ART_H as f32;
    let cx = w * 0.5;
    let cy = h * 0.5;

    // 550W industrial visor housing: dark titanium chamfered rectangle
    let half_w = 43.0f32;
    let half_h = 26.0f32;
    let corner_r = 7.0f32;

    for y in 0..ART_H {
        for x in 0..ART_W {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let dx = px - cx;
            let dy = py - cy;

            // Signed distance to rounded visor box
            let qx = dx.abs() - (half_w - corner_r);
            let qy = dy.abs() - (half_h - corner_r);
            let out_d = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - corner_r;
            if out_d > 1.0 {
                continue;
            }
            let box_alpha = (0.8 - out_d).clamp(0.0, 1.0);

            // Brushed dark titanium chassis base
            let sheen = 0.72 + 0.28 * ((dx * -0.4 + dy * -0.8) / half_w);
            let mut r = 44.0 * sheen;
            let mut g = 46.0 * sheen;
            let mut b = 52.0 * sheen;

            // Crisp outer chamfer border
            if out_d > -2.4 {
                let rim = 1.0 - ((out_d + 1.2).abs() / 1.2).clamp(0.0, 1.0);
                r += 58.0 * rim;
                g += 62.0 * rim;
                b += 68.0 * rim;
            } else {
                // Inner recessed visor slot
                let inner_ok = dx.abs() < half_w - 6.0 && dy.abs() < half_h - 6.0;
                if inner_ok {
                    r = 14.0;
                    g = 14.0;
                    b = 18.0;
                }
            }

            // Recessed circular crimson camera aperture (#DC2626)
            let d = (dx * dx + dy * dy).sqrt();
            if d < 17.5 {
                if d >= 14.8 {
                    let bezel = 0.55 + 0.45 * ((dx * -0.5 + dy * -0.86) / 17.5);
                    r = 105.0 * bezel;
                    g = 108.0 * bezel;
                    b = 116.0 * bezel;
                } else {
                    let t = (d / 14.8).clamp(0.0, 1.0);
                    r = 235.0 * (1.0 - t * t * 0.85);
                    g = 24.0 * (1.0 - t).powi(3);
                    b = 20.0 * (1.0 - t).powi(4);
                    if d < 4.5 {
                        let k = 1.0 - d / 4.5;
                        r = (r + 120.0 * k).min(255.0);
                        g = (g + 165.0 * k * k).min(255.0);
                        b = (b + 110.0 * k * k).min(255.0);
                    }
                    // Subtle optical glint
                    let hd = ((dx + 4.5).powi(2) + (dy + 4.5).powi(2)).sqrt();
                    if hd < 2.6 {
                        let hk = (1.0 - hd / 2.6).powi(2);
                        r = (r + 190.0 * hk).min(255.0);
                        g = (g + 170.0 * hk).min(255.0);
                        b = (b + 170.0 * hk).min(255.0);
                    }
                }
            }

            // Small corner telemetry LED indicator (upper right of visor)
            let ld = ((dx - 31.0).powi(2) + (dy + 13.0).powi(2)).sqrt();
            if ld < 3.6 {
                let lk = (1.0 - ld / 3.6).powi(2);
                r = (r + 220.0 * lk).min(255.0);
                g = (g + 38.0 * lk).min(255.0);
                b = (b + 38.0 * lk).min(255.0);
            }

            // Subtle left-side recessed louver vents
            if (-36.0..-26.0).contains(&dx) && dy.abs() < 11.0 {
                let slot = ((dy + 11.0) / 4.4).fract();
                if slot < 0.36 {
                    r = 8.0;
                    g = 8.0;
                    b = 10.0;
                }
            }

            set_px(
                &mut rgb,
                x,
                y,
                clamp_u8(r * box_alpha),
                clamp_u8(g * box_alpha),
                clamp_u8(b * box_alpha),
            );
        }
    }
    rgb
}

fn render_tars_terminal() -> Vec<u8> {
    let mut rgb = vec![0u8; ART_W * ART_H * 3];
    // Four articulated brushed gunmetal/titanium monolith slabs
    let slab_w = 14usize;
    let gap = 5usize;
    let total_w = 4 * slab_w + 3 * gap;
    let start_x = (ART_W - total_w) / 2;
    let top_y = 8usize;
    let bot_y = ART_H - 8;
    for i in 0..4 {
        let x0 = start_x + i * (slab_w + gap);
        let y_shift = if i == 1 || i == 2 { 0 } else { 4 };
        let y0 = top_y + y_shift;
        let y1 = bot_y - y_shift;
        for y in y0..y1 {
            for x in x0..(x0 + slab_w) {
                let lx = x - x0;
                let left_bevel = lx == 0;
                let right_bevel = lx == slab_w - 1;
                let top_bevel = y == y0;
                let bot_bevel = y == y1 - 1;
                let seam = y == ART_H / 2;

                // Glowing emerald telemetry display strip on upper middle slab (slab 1)
                let in_screen = i == 1 && (2..slab_w - 2).contains(&lx) && (y0 + 7..y0 + 18).contains(&y);
                let in_screen_bezel = i == 1 && (1..slab_w - 1).contains(&lx) && (y0 + 6..y0 + 19).contains(&y);

                if in_screen {
                    let sy = y - (y0 + 7);
                    let sx = lx - 2;
                    let is_bar = (sy == 3 && sx < 7) || (sy == 6 && sx < 5) || (sy == 8 && sx < 8);
                    if is_bar {
                        set_px(&mut rgb, x, y, 110, 231, 183);
                    } else {
                        set_px(&mut rgb, x, y, 10, 92, 66);
                    }
                } else if in_screen_bezel {
                    set_px(&mut rgb, x, y, 18, 22, 26);
                } else if seam {
                    set_px(&mut rgb, x, y, 12, 16, 20);
                } else if top_bevel || left_bevel {
                    set_px(&mut rgb, x, y, 132, 142, 154);
                } else if bot_bevel || right_bevel {
                    set_px(&mut rgb, x, y, 32, 36, 42);
                } else {
                    // Subtle vertical brushed metallic gradient across each slab
                    let sheen = 0.78 + 0.22 * (1.0 - lx as f32 / slab_w as f32);
                    let streak = if x % 3 == 0 { 4.0 } else { 0.0 };
                    let v = (y as f32 - y0 as f32) / (y1 - y0).max(1) as f32;
                    let base = (76.0 - 16.0 * v) * sheen + streak;
                    set_px(
                        &mut rgb,
                        x,
                        y,
                        clamp_u8(base * 0.94),
                        clamp_u8(base),
                        clamp_u8(base * 1.07),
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
                intensity = (intensity + 1.15 * (1.0 - d / 10.5).sqrt()).min(1.4);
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
        for id in [
            "hal_eye",
            "baymax_eyes",
            "her_infinity",
            "glados_eye",
            "moss_eye",
            "tars_terminal",
            "jarvis_hud",
        ] {
            let uri = persona_art_data_uri(id).expect("art uri");
            assert!(uri.starts_with("data:image/png;base64,iVBORw0KGgo"), "{id}: bad png header");
            assert!(uri.len() > 1000, "{id}: unexpectedly small");
        }
        assert!(persona_art_data_uri("shaniu_holo").is_none());
        assert!(persona_art_data_uri("unknown_art").is_none());
    }
}
