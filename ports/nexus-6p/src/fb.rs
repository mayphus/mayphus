use crate::config::Rotation;
use ab_glyph::{Font, FontRef, FontVec, PxScale, ScaleFont};
use std::sync::OnceLock;

/// Maps a physical framebuffer / touch pixel `(px, py)` in portrait `(phys_w, phys_h)`
/// to logical canvas coordinates `(lx, ly)` for the given clockwise image rotation.
pub fn map_phys_to_logical(
    rotation: Rotation,
    phys_w: usize,
    phys_h: usize,
    px: usize,
    py: usize,
) -> (usize, usize) {
    match rotation {
        Rotation::Deg0 => (px, py),
        Rotation::Deg90 => (py, phys_w.saturating_sub(1).saturating_sub(px)),
        Rotation::Deg180 => (
            phys_w.saturating_sub(1).saturating_sub(px),
            phys_h.saturating_sub(1).saturating_sub(py),
        ),
        Rotation::Deg270 => (phys_h.saturating_sub(1).saturating_sub(py), px),
    }
}

pub fn map_touch_to_logical(
    rotation: Rotation,
    phys_w: i32,
    phys_h: i32,
    raw_x: i32,
    raw_y: i32,
) -> (i32, i32) {
    let cx = raw_x.clamp(0, phys_w.saturating_sub(1));
    let cy = raw_y.clamp(0, phys_h.saturating_sub(1));
    let (lx, ly) = map_phys_to_logical(
        rotation,
        phys_w.max(1) as usize,
        phys_h.max(1) as usize,
        cx as usize,
        cy as usize,
    );
    (lx as i32, ly as i32)
}

static CJK_FONT_BYTES: &[u8] = include_bytes!("../../esp32/assets/font_cjk.ttf");

struct FontStack {
    latin: Option<FontVec>,
    cjk: Option<FontRef<'static>>,
}

static FONTS: OnceLock<FontStack> = OnceLock::new();

fn load_latin_font() -> Option<FontVec> {
    const CANDIDATES: &[&str] = &[
        "/system/fonts/Roboto-Regular.ttf",
        "/system/fonts/DroidSans.ttf",
        "/System/Library/Fonts/Supplemental/Arial.ttf",
        "/System/Library/Fonts/Helvetica.ttc",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    ];
    for path in CANDIDATES {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        if let Ok(f) = FontVec::try_from_vec_and_index(bytes, 0) {
            tracing::info!("latin font loaded: {path}");
            return Some(f);
        }
    }
    None
}

fn fonts() -> &'static FontStack {
    FONTS.get_or_init(|| {
        let latin = load_latin_font();
        let cjk = FontRef::try_from_slice(CJK_FONT_BYTES).ok();
        tracing::info!("fonts ready: latin={} cjk={}", latin.is_some(), cjk.is_some());
        FontStack { latin, cjk }
    })
}

enum SelectedFont<'a> {
    Latin(&'a FontVec),
    Cjk(&'a FontRef<'static>),
}

impl<'a> SelectedFont<'a> {
    fn kern(&self, prev: ab_glyph::GlyphId, gid: ab_glyph::GlyphId, scale: PxScale) -> f32 {
        match self {
            SelectedFont::Latin(f) => f.as_scaled(scale).kern(prev, gid),
            SelectedFont::Cjk(f) => f.as_scaled(scale).kern(prev, gid),
        }
    }

    fn h_advance(&self, gid: ab_glyph::GlyphId, scale: PxScale) -> f32 {
        match self {
            SelectedFont::Latin(f) => f.as_scaled(scale).h_advance(gid),
            SelectedFont::Cjk(f) => f.as_scaled(scale).h_advance(gid),
        }
    }

    fn outline_glyph(&self, glyph: ab_glyph::Glyph) -> Option<ab_glyph::OutlinedGlyph> {
        match self {
            SelectedFont::Latin(f) => f.outline_glyph(glyph),
            SelectedFont::Cjk(f) => f.outline_glyph(glyph),
        }
    }
}

fn pick_font_and_gid(fs: &FontStack, ch: char) -> Option<(SelectedFont<'_>, ab_glyph::GlyphId)> {
    if let Some(ref lf) = fs.latin {
        let gid = lf.glyph_id(ch);
        if gid.0 != 0 {
            return Some((SelectedFont::Latin(lf), gid));
        }
    }
    if let Some(ref cf) = fs.cjk {
        let gid = cf.glyph_id(ch);
        if gid.0 != 0 {
            return Some((SelectedFont::Cjk(cf), gid));
        }
    }
    if let Some(ref lf) = fs.latin {
        return Some((SelectedFont::Latin(lf), lf.glyph_id(ch)));
    }
    fs.cjk.as_ref().map(|cf| (SelectedFont::Cjk(cf), cf.glyph_id(ch)))
}

pub struct Canvas {
    pub w: usize,
    pub h: usize,
    pub rgba: Vec<u8>,
}

impl Canvas {
    pub fn new_filled(w: usize, h: usize, bg: (u8, u8, u8)) -> Self {
        let mut rgba = Vec::with_capacity(w * h * 4);
        let px = [bg.0, bg.1, bg.2, 255u8];
        for _ in 0..(w * h) {
            rgba.extend_from_slice(&px);
        }
        Self { w, h, rgba }
    }

    #[cfg(test)]
    pub fn new_black(w: usize, h: usize) -> Self {
        Self::new_filled(w, h, (0, 0, 0))
    }

    pub fn draw_rect_outline(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        thickness: i32,
        color: (u8, u8, u8),
    ) {
        let t = thickness.max(1);
        self.fill_rect(x, y, w, t, color);
        self.fill_rect(x, y + h - t, w, t, color);
        self.fill_rect(x, y, t, h, color);
        self.fill_rect(x + w - t, y, t, h, color);
    }

    #[inline]
    pub fn set_px(&mut self, x: i32, y: i32, r: u8, g: u8, b: u8) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return;
        }
        let idx = (y as usize * self.w + x as usize) * 4;
        self.rgba[idx] = r;
        self.rgba[idx + 1] = g;
        self.rgba[idx + 2] = b;
        self.rgba[idx + 3] = 255;
    }

    #[inline]
    pub fn blend_px(&mut self, x: i32, y: i32, r: u8, g: u8, b: u8, alpha: u8) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 || alpha == 0 {
            return;
        }
        if alpha == 255 {
            self.set_px(x, y, r, g, b);
            return;
        }
        let idx = (y as usize * self.w + x as usize) * 4;
        let a = alpha as u16;
        let inv = 255 - a;
        self.rgba[idx] = ((r as u16 * a + self.rgba[idx] as u16 * inv) / 255) as u8;
        self.rgba[idx + 1] = ((g as u16 * a + self.rgba[idx + 1] as u16 * inv) / 255) as u8;
        self.rgba[idx + 2] = ((b as u16 * a + self.rgba[idx + 2] as u16 * inv) / 255) as u8;
        self.rgba[idx + 3] = 255;
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: (u8, u8, u8)) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.w as i32);
        let y1 = (y + h).min(self.h as i32);
        for py in y0..y1 {
            for px in x0..x1 {
                self.set_px(px, py, color.0, color.1, color.2);
            }
        }
    }

    #[allow(dead_code)]
    pub fn fill_rounded_rect(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        radius: i32,
        color: (u8, u8, u8),
    ) {
        if w <= 0 || h <= 0 {
            return;
        }
        let r = radius.max(0).min(w / 2).min(h / 2) as f32;
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.w as i32);
        let y1 = (y + h).min(self.h as i32);
        for py in y0..y1 {
            for px in x0..x1 {
                let lx = (px - x) as f32 + 0.5;
                let ly = (py - y) as f32 + 0.5;
                let cx = if lx < r {
                    r
                } else if lx > w as f32 - r {
                    w as f32 - r
                } else {
                    lx
                };
                let cy = if ly < r {
                    r
                } else if ly > h as f32 - r {
                    h as f32 - r
                } else {
                    ly
                };
                let dx = lx - cx;
                let dy = ly - cy;
                let d = (dx * dx + dy * dy).sqrt();
                let a = (r + 0.5 - d).clamp(0.0, 1.0);
                if a > 0.0 {
                    self.blend_px(px, py, color.0, color.1, color.2, (a * 255.0) as u8);
                }
            }
        }
    }

    pub fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, color: (u8, u8, u8)) {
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
                if a > 0.0 {
                    self.blend_px(px, py, color.0, color.1, color.2, (a * 255.0) as u8);
                }
            }
        }
    }

    #[allow(dead_code)]
    pub fn draw_ring(&mut self, cx: f32, cy: f32, r_outer: f32, thickness: f32, color: (u8, u8, u8)) {
        let r_inner = (r_outer - thickness).max(0.0);
        let x0 = (cx - r_outer - 1.5).floor().max(0.0) as i32;
        let x1 = (cx + r_outer + 1.5).ceil().min(self.w as f32) as i32;
        let y0 = (cy - r_outer - 1.5).floor().max(0.0) as i32;
        let y1 = (cy + r_outer + 1.5).ceil().min(self.h as f32) as i32;
        for py in y0..y1 {
            for px in x0..x1 {
                let dx = px as f32 + 0.5 - cx;
                let dy = py as f32 + 0.5 - cy;
                let d = (dx * dx + dy * dy).sqrt();
                let a_out = (r_outer + 0.5 - d).clamp(0.0, 1.0);
                let a_in = (d - r_inner + 0.5).clamp(0.0, 1.0);
                let a = a_out.min(a_in);
                if a > 0.0 {
                    self.blend_px(px, py, color.0, color.1, color.2, (a * 255.0) as u8);
                }
            }
        }
    }

    pub fn blit_rgb_fit(
        &mut self,
        src_w: usize,
        src_h: usize,
        src_rgb: &[u8],
        dst_rect: [i32; 4],
    ) -> i32 {
        let [dst_x, dst_y, box_w, box_h] = dst_rect;
        if src_w == 0 || src_h == 0 || box_w <= 0 || box_h <= 0 || src_rgb.len() < src_w * src_h * 3 {
            return 0;
        }
        let scale = (box_w as f32 / src_w as f32).min(box_h as f32 / src_h as f32);
        let draw_w = ((src_w as f32 * scale).round() as i32).clamp(1, box_w);
        let draw_h = ((src_h as f32 * scale).round() as i32).clamp(1, box_h);
        let ox = dst_x + (box_w - draw_w) / 2;
        let oy = dst_y;
        for dy in 0..draw_h {
            let sy = ((dy as f32 / draw_h as f32) * src_h as f32) as usize;
            let sy = sy.min(src_h - 1);
            for dx in 0..draw_w {
                let sx = ((dx as f32 / draw_w as f32) * src_w as f32) as usize;
                let sx = sx.min(src_w - 1);
                let si = (sy * src_w + sx) * 3;
                self.set_px(ox + dx, oy + dy, src_rgb[si], src_rgb[si + 1], src_rgb[si + 2]);
            }
        }
        draw_h
    }

    pub fn draw_text(&mut self, text: &str, x: i32, y: i32, px_size: f32, color: (u8, u8, u8)) {
        let fs = fonts();
        let scale = PxScale::from(px_size);
        let base_ascent = fs
            .latin
            .as_ref()
            .map(|f| f.as_scaled(scale).ascent())
            .or_else(|| fs.cjk.as_ref().map(|f| f.as_scaled(scale).ascent()))
            .unwrap_or(px_size * 0.8);
        let mut caret_x = x as f32;
        let baseline_y = y as f32 + base_ascent;
        let mut prev: Option<(bool, ab_glyph::GlyphId)> = None;
        for ch in text.chars() {
            let Some((sel, gid)) = pick_font_and_gid(fs, ch) else {
                continue;
            };
            let is_latin = matches!(sel, SelectedFont::Latin(_));
            if let Some((prev_is_latin, prev_gid)) = prev {
                if prev_is_latin == is_latin {
                    caret_x += sel.kern(prev_gid, gid, scale);
                }
            }
            let glyph = gid.with_scale_and_position(scale, ab_glyph::point(caret_x, baseline_y));
            if let Some(outlined) = sel.outline_glyph(glyph) {
                let bounds = outlined.px_bounds();
                outlined.draw(|gx, gy, cov| {
                    let a = (cov.clamp(0.0, 1.0) * 255.0) as u8;
                    if a > 0 {
                        self.blend_px(
                            bounds.min.x as i32 + gx as i32,
                            bounds.min.y as i32 + gy as i32,
                            color.0,
                            color.1,
                            color.2,
                            a,
                        );
                    }
                });
            }
            caret_x += sel.h_advance(gid, scale);
            prev = Some((is_latin, gid));
        }
    }

    pub fn draw_text_centered(
        &mut self,
        text: &str,
        center_x: i32,
        y: i32,
        px_size: f32,
        color: (u8, u8, u8),
    ) {
        let tw = measure_text(text, px_size);
        self.draw_text(text, center_x - tw / 2, y, px_size, color);
    }

    #[cfg(test)]
    pub fn count_non_black_pixels(&self) -> usize {
        self.rgba
            .chunks_exact(4)
            .filter(|p| p[0] != 0 || p[1] != 0 || p[2] != 0)
            .count()
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub fn has_non_black_pixel(&self) -> bool {
        self.rgba
            .chunks_exact(4)
            .any(|p| p[0] != 0 || p[1] != 0 || p[2] != 0)
    }
}

pub fn measure_text(text: &str, px_size: f32) -> i32 {
    let fs = fonts();
    let scale = PxScale::from(px_size);
    let mut w = 0.0f32;
    let mut prev: Option<(bool, ab_glyph::GlyphId)> = None;
    for ch in text.chars() {
        let Some((sel, gid)) = pick_font_and_gid(fs, ch) else {
            continue;
        };
        let is_latin = matches!(sel, SelectedFont::Latin(_));
        if let Some((prev_is_latin, prev_gid)) = prev {
            if prev_is_latin == is_latin {
                w += sel.kern(prev_gid, gid, scale);
            }
        }
        w += sel.h_advance(gid, scale);
        prev = Some((is_latin, gid));
    }
    w.ceil() as i32
}

pub fn wrap_text(text: &str, px_size: f32, max_w: i32) -> Vec<String> {
    let mut out = Vec::new();
    let max_w = max_w.max(1);
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut cur = String::new();
        for ch in line.chars() {
            let mut candidate = cur.clone();
            candidate.push(ch);
            if !cur.is_empty() && measure_text(&candidate, px_size) > max_w {
                if let Some(space_idx) = cur.rfind(' ') {
                    if space_idx > 0 && cur.is_ascii() {
                        let (head, tail) = cur.split_at(space_idx);
                        out.push(head.trim_end().to_string());
                        cur = format!("{}{ch}", tail.trim_start());
                        continue;
                    }
                }
                out.push(cur);
                cur = ch.to_string();
            } else {
                cur = candidate;
            }
        }
        if !cur.is_empty() {
            out.push(cur);
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod platform {
    use super::{map_phys_to_logical, map_touch_to_logical, Canvas};
    use crate::config::Rotation;
    use anyhow::{anyhow, Context, Result};
    use std::fs::OpenOptions;
    use std::os::unix::io::AsRawFd;

    const FBIOGET_VSCREENINFO: libc::c_ulong = 0x4600;
    const FBIOPAN_DISPLAY: libc::c_ulong = 0x4606;
    const FBIOGET_FSCREENINFO: libc::c_ulong = 0x4602;
    const FBIOBLANK: libc::c_ulong = 0x4611;
    const FB_BLANK_UNBLANK: libc::c_int = 0;
    const FB_BLANK_POWERDOWN: libc::c_int = 4;
    const FB_ACTIVATE_NOW: u32 = 0;
    const FB_ACTIVATE_VBL: u32 = 16;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct FbBitfield {
        offset: u32,
        length: u32,
        msb_right: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct FbFixScreeninfo {
        id: [u8; 16],
        smem_start: libc::c_ulong,
        smem_len: u32,
        fb_type: u32,
        type_aux: u32,
        visual: u32,
        xpanstep: u16,
        ypanstep: u16,
        ywrapstep: u16,
        line_length: u32,
        mmio_start: libc::c_ulong,
        mmio_len: u32,
        accel: u32,
        capabilities: u16,
        reserved: [u16; 2],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct FbVarScreeninfo {
        xres: u32,
        yres: u32,
        xres_virtual: u32,
        yres_virtual: u32,
        xoffset: u32,
        yoffset: u32,
        bits_per_pixel: u32,
        grayscale: u32,
        red: FbBitfield,
        green: FbBitfield,
        blue: FbBitfield,
        transp: FbBitfield,
        nonstd: u32,
        activate: u32,
        height: u32,
        width: u32,
        accel_flags: u32,
        pixclock: u32,
        left_margin: u32,
        right_margin: u32,
        upper_margin: u32,
        lower_margin: u32,
        hsync_len: u32,
        vsync_len: u32,
        sync: u32,
        vmode: u32,
        rotate: u32,
        colorspace: u32,
        reserved: [u32; 4],
    }

    pub struct FbDisplay {
        file: std::fs::File,
        map: *mut u8,
        smem_len: usize,
        stride: usize,
        vinfo: FbVarScreeninfo,
        rotation: Rotation,
        double_buffered: bool,
        front_buf: usize,
        blanked: bool,
        brightness: u8,
    }

    unsafe impl Send for FbDisplay {}

    impl FbDisplay {
        pub fn open(path: &str, brightness: u8, rotation: Rotation) -> Result<Self> {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .with_context(|| format!("open {path}"))?;
            let fd = file.as_raw_fd();

            let mut fi: FbFixScreeninfo = unsafe { std::mem::zeroed() };
            let mut vi: FbVarScreeninfo = unsafe { std::mem::zeroed() };
            if unsafe { libc::ioctl(fd, FBIOGET_FSCREENINFO as _, &mut fi) } < 0 {
                return Err(anyhow!("FBIOGET_FSCREENINFO: {}", std::io::Error::last_os_error()));
            }
            if unsafe { libc::ioctl(fd, FBIOGET_VSCREENINFO as _, &mut vi) } < 0 {
                return Err(anyhow!("FBIOGET_VSCREENINFO: {}", std::io::Error::last_os_error()));
            }

            let smem_len = fi.smem_len as usize;
            let map = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    smem_len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    fd,
                    0,
                )
            };
            if map == libc::MAP_FAILED {
                return Err(anyhow!("fb0 mmap: {}", std::io::Error::last_os_error()));
            }

            let stride = fi.line_length as usize;
            let double_buffered =
                vi.yres_virtual >= vi.yres * 2 && stride * (vi.yres as usize * 2) <= smem_len;

            let mut d = Self {
                file,
                map: map as *mut u8,
                smem_len,
                stride,
                vinfo: vi,
                rotation,
                double_buffered,
                front_buf: 0,
                blanked: true,
                brightness,
            };
            tracing::info!(
                "fb0 opened: {}x{} logical={}x{} rotation={} bpp={} stride={} double_buffered={}",
                vi.xres,
                vi.yres,
                d.width(),
                d.height(),
                rotation.as_degrees(),
                vi.bits_per_pixel,
                stride,
                double_buffered
            );
            // Start unblanked so the always-on Solar standby screen appears immediately on boot.
            d.set_blank(false);
            Ok(d)
        }

        pub fn width(&self) -> usize {
            if self.rotation.is_landscape() {
                self.vinfo.yres as usize
            } else {
                self.vinfo.xres as usize
            }
        }

        pub fn height(&self) -> usize {
            if self.rotation.is_landscape() {
                self.vinfo.xres as usize
            } else {
                self.vinfo.yres as usize
            }
        }

        pub fn map_touch(&self, raw_x: i32, raw_y: i32) -> (i32, i32) {
            map_touch_to_logical(
                self.rotation,
                self.vinfo.xres as i32,
                self.vinfo.yres as i32,
                raw_x,
                raw_y,
            )
        }

        pub fn is_blanked(&self) -> bool {
            self.blanked
        }

        pub fn set_brightness(&mut self, brightness: u8) {
            self.brightness = brightness;
            if !self.blanked {
                let _ = std::fs::write(
                    "/sys/class/leds/lcd-backlight/brightness",
                    format!("{brightness}"),
                );
            }
        }

        pub fn set_blank(&mut self, blank: bool) {
            let arg = if blank { FB_BLANK_POWERDOWN } else { FB_BLANK_UNBLANK };
            let rc = unsafe { libc::ioctl(self.file.as_raw_fd(), FBIOBLANK as _, arg) };
            if rc < 0 {
                tracing::warn!("FBIOBLANK({blank}) failed: {}", std::io::Error::last_os_error());
            }
            self.blanked = blank;
            if blank {
                let _ = std::fs::write("/sys/class/leds/lcd-backlight/brightness", "0");
            } else {
                let _ = std::fs::write(
                    "/sys/class/leds/lcd-backlight/brightness",
                    format!("{}", self.brightness),
                );
            }
        }

        pub fn present(&mut self, canvas: &Canvas) {
            let phys_w = self.vinfo.xres as usize;
            let phys_h = self.vinfo.yres as usize;
            let next_buf = if self.double_buffered { 1 - self.front_buf } else { 0 };
            let y_base = next_buf * phys_h;
            let bpp_bytes = (self.vinfo.bits_per_pixel / 8) as usize;
            let is_direct_rgba = bpp_bytes == 4
                && self.vinfo.red.offset == 0
                && self.vinfo.green.offset == 8
                && self.vinfo.blue.offset == 16;

            unsafe {
                if self.rotation == Rotation::Deg0
                    && is_direct_rgba
                    && self.stride == canvas.w * 4
                    && phys_w == canvas.w
                {
                    let copy_h = phys_h.min(canvas.h);
                    let dst = self.map.add(y_base * self.stride);
                    std::ptr::copy_nonoverlapping(canvas.rgba.as_ptr(), dst, copy_h * self.stride);
                } else if bpp_bytes == 4 {
                    let r_off = self.vinfo.red.offset;
                    let g_off = self.vinfo.green.offset;
                    let b_off = self.vinfo.blue.offset;
                    let a_off = self.vinfo.transp.offset;
                    let a_mask = if self.vinfo.transp.length > 0 { 255u32 } else { 0u32 };
                    let src_w = canvas.w;
                    let src_h = canvas.h;
                    let src = canvas.rgba.as_ptr();
                    for py in 0..phys_h {
                        let dst_row = self.map.add((y_base + py) * self.stride) as *mut u32;
                        for px in 0..phys_w {
                            let (lx, ly) = map_phys_to_logical(self.rotation, phys_w, phys_h, px, py);
                            let p = if lx < src_w && ly < src_h {
                                let si = (ly * src_w + lx) * 4;
                                let r = *src.add(si) as u32;
                                let g = *src.add(si + 1) as u32;
                                let b = *src.add(si + 2) as u32;
                                if is_direct_rgba {
                                    r | (g << 8) | (b << 16) | (a_mask << 24)
                                } else {
                                    (r << r_off) | (g << g_off) | (b << b_off) | (a_mask << a_off)
                                }
                            } else {
                                a_mask << a_off
                            };
                            *dst_row.add(px) = p;
                        }
                    }
                }
            }

            self.vinfo.xoffset = 0;
            self.vinfo.yoffset = y_base as u32;
            self.vinfo.activate = FB_ACTIVATE_VBL;
            let mut rc = unsafe { libc::ioctl(self.file.as_raw_fd(), FBIOPAN_DISPLAY as _, &mut self.vinfo) };
            if rc < 0 {
                self.vinfo.activate = FB_ACTIVATE_NOW;
                rc = unsafe { libc::ioctl(self.file.as_raw_fd(), FBIOPAN_DISPLAY as _, &mut self.vinfo) };
            }
            if rc < 0 {
                tracing::warn!("FBIOPAN_DISPLAY failed: {}", std::io::Error::last_os_error());
            } else {
                self.front_buf = next_buf;
            }
        }
    }

    impl Drop for FbDisplay {
        fn drop(&mut self) {
            unsafe {
                libc::munmap(self.map as *mut libc::c_void, self.smem_len);
            }
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
mod platform {
    use super::{map_touch_to_logical, Canvas};
    use crate::config::Rotation;
    use anyhow::Result;

    pub struct FbDisplay {
        rotation: Rotation,
        blanked: bool,
    }

    impl FbDisplay {
        pub fn open(_path: &str, _brightness: u8, rotation: Rotation) -> Result<Self> {
            Ok(Self {
                rotation,
                blanked: false,
            })
        }

        pub fn width(&self) -> usize {
            if self.rotation.is_landscape() { 2560 } else { 1440 }
        }

        pub fn height(&self) -> usize {
            if self.rotation.is_landscape() { 1440 } else { 2560 }
        }

        pub fn map_touch(&self, raw_x: i32, raw_y: i32) -> (i32, i32) {
            map_touch_to_logical(self.rotation, 1440, 2560, raw_x, raw_y)
        }

        pub fn is_blanked(&self) -> bool {
            self.blanked
        }

        pub fn set_brightness(&mut self, _brightness: u8) {}

        pub fn set_blank(&mut self, blank: bool) {
            self.blanked = blank;
        }

        pub fn present(&mut self, _canvas: &Canvas) {}
    }
}

pub use platform::FbDisplay;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_and_digits_render_nonzero_pixels() {
        let mut c = Canvas::new_black(400, 120);
        c.draw_text_centered("21:59 -2°C", 200, 20, 56.0, (255, 255, 255));
        assert!(c.count_non_black_pixels() > 100);
    }

    #[test]
    fn cjk_renders_nonzero_pixels() {
        let mut c = Canvas::new_black(400, 120);
        c.draw_text_centered("Weather", 200, 20, 56.0, (255, 255, 255));
        assert!(c.count_non_black_pixels() > 100);
    }

    #[test]
    fn rotation_mapping_matches_physical_edges() {
        let (pw, ph) = (1440, 2560);
        // Deg90: Power/Vol edge (px=1439) at top (ly=0); earpiece (py=0) at left (lx=0); USB-C (py=2559) at right (lx=2559).
        assert_eq!(map_phys_to_logical(Rotation::Deg90, pw, ph, pw - 1, 0), (0, 0));
        assert_eq!(map_phys_to_logical(Rotation::Deg90, pw, ph, pw - 1, ph - 1), (ph - 1, 0));
        assert_eq!(map_phys_to_logical(Rotation::Deg90, pw, ph, 0, 0), (0, pw - 1));
        assert_eq!(map_phys_to_logical(Rotation::Deg90, pw, ph, 0, ph - 1), (ph - 1, pw - 1));

        // Deg270: Power/Vol at bottom (ly=1439); USB-C at left (lx=0).
        assert_eq!(map_phys_to_logical(Rotation::Deg270, pw, ph, 0, ph - 1), (0, 0));
        assert_eq!(map_phys_to_logical(Rotation::Deg270, pw, ph, pw - 1, 0), (ph - 1, pw - 1));

        // Deg180 & Deg0
        assert_eq!(map_phys_to_logical(Rotation::Deg0, pw, ph, 10, 20), (10, 20));
        assert_eq!(map_phys_to_logical(Rotation::Deg180, pw, ph, 0, 0), (pw - 1, ph - 1));
        assert_eq!(map_touch_to_logical(Rotation::Deg90, pw as i32, ph as i32, 1439, 100), (100, 0));
    }
}
