use crate::board::*;
use crate::font::{glyph_5x7, to_renderable};
use anyhow::Result;
use esp_idf_sys as sys;
use mayphus_core::a2ui::{extract_card_summary, A2uiCardSummary};
use mayphus_core::timers::format_remaining;
use serde_json::Value;
use std::ptr;

const BAND_ROWS: i32 = 16;
const IND_BAND_Y0: i32 = 204;
const IND_BAND_Y1: i32 = 232;
const IND_BAR_Y: i32 = 216;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndicatorState {
    Setup,
    Idle,
    Listen,
    Think,
    Speak(u8),
    Muted,
    Error,
}

struct ActiveCard {
    summary: A2uiCardSummary,
    expires_at_ms: Option<i64>,
    last_countdown_sec: i64,
}

pub struct Display {
    panel: sys::esp_lcd_panel_handle_t,
    buf: Vec<u16>,
    last_state: Option<IndicatorState>,
    active_card: Option<ActiveCard>,
    card_rendered: bool,
    screen_dirty: bool,
}

fn check_esp(err: sys::esp_err_t, what: &str) -> Result<()> {
    if err != sys::ESP_OK {
        anyhow::bail!("{what} failed: {err}");
    }
    Ok(())
}

impl Display {
    pub fn init() -> Result<Self> {
        unsafe {
            check_esp(sys::rtc_gpio_init(POWER_HOLD), "rtc_gpio_init")?;
            check_esp(
                sys::rtc_gpio_set_direction(
                    POWER_HOLD,
                    sys::rtc_gpio_mode_t_RTC_GPIO_MODE_OUTPUT_ONLY,
                ),
                "rtc_gpio_set_direction",
            )?;
            check_esp(sys::rtc_gpio_set_level(POWER_HOLD, 1), "rtc_gpio_set_level")?;

            sys::gpio_set_direction(LCD_BACKLIGHT, sys::gpio_mode_t_GPIO_MODE_OUTPUT);
            sys::gpio_set_level(LCD_BACKLIGHT, 0);

            let max_transfer = (LCD_WIDTH * BAND_ROWS * 2) as i32;
            let bus_cfg = sys::spi_bus_config_t {
                __bindgen_anon_1: sys::spi_bus_config_t__bindgen_ty_1 {
                    mosi_io_num: LCD_MOSI,
                },
                __bindgen_anon_2: sys::spi_bus_config_t__bindgen_ty_2 { miso_io_num: -1 },
                sclk_io_num: LCD_CLK,
                __bindgen_anon_3: sys::spi_bus_config_t__bindgen_ty_3 { quadwp_io_num: -1 },
                __bindgen_anon_4: sys::spi_bus_config_t__bindgen_ty_4 { quadhd_io_num: -1 },
                data4_io_num: -1,
                data5_io_num: -1,
                data6_io_num: -1,
                data7_io_num: -1,
                max_transfer_sz: max_transfer,
                flags: 0,
                isr_cpu_id: sys::esp_intr_cpu_affinity_t_ESP_INTR_CPU_AFFINITY_AUTO,
                intr_flags: 0,
            };
            check_esp(
                sys::spi_bus_initialize(
                    sys::spi_host_device_t_SPI3_HOST,
                    &bus_cfg,
                    sys::spi_common_dma_t_SPI_DMA_CH_AUTO,
                ),
                "spi_bus_initialize",
            )?;

            let mut io: sys::esp_lcd_panel_io_handle_t = ptr::null_mut();
            let io_cfg = sys::esp_lcd_panel_io_spi_config_t {
                cs_gpio_num: LCD_CS,
                dc_gpio_num: LCD_DC,
                spi_mode: 3,
                pclk_hz: 40_000_000,
                trans_queue_depth: 2,
                on_color_trans_done: None,
                user_ctx: ptr::null_mut(),
                lcd_cmd_bits: 8,
                lcd_param_bits: 8,
                flags: Default::default(),
            };
            check_esp(
                sys::esp_lcd_new_panel_io_spi(
                    sys::spi_host_device_t_SPI3_HOST as i32,
                    &io_cfg,
                    &mut io,
                ),
                "esp_lcd_new_panel_io_spi",
            )?;

            let mut panel: sys::esp_lcd_panel_handle_t = ptr::null_mut();
            let dev_cfg = sys::esp_lcd_panel_dev_config_t {
                reset_gpio_num: LCD_RESET,
                __bindgen_anon_1: sys::esp_lcd_panel_dev_config_t__bindgen_ty_1 {
                    rgb_ele_order: sys::lcd_rgb_element_order_t_LCD_RGB_ELEMENT_ORDER_RGB,
                },
                data_endian: sys::lcd_rgb_data_endian_t_LCD_RGB_DATA_ENDIAN_BIG,
                bits_per_pixel: 16,
                flags: Default::default(),
                vendor_config: ptr::null_mut(),
            };
            check_esp(
                sys::esp_lcd_new_panel_st7789(io, &dev_cfg, &mut panel),
                "esp_lcd_new_panel_st7789",
            )?;
            sys::esp_lcd_panel_reset(panel);
            sys::esp_lcd_panel_init(panel);
            sys::esp_lcd_panel_swap_xy(panel, false);
            sys::esp_lcd_panel_mirror(panel, false, false);
            sys::esp_lcd_panel_invert_color(panel, true);
            sys::esp_lcd_panel_disp_on_off(panel, true);

            let mut disp = Self {
                panel,
                buf: vec![0u16; (LCD_WIDTH * BAND_ROWS) as usize],
                last_state: None,
                active_card: None,
                card_rendered: false,
                screen_dirty: true,
            };
            disp.set_state(IndicatorState::Setup);
            sys::gpio_set_level(LCD_BACKLIGHT, 1);
            Ok(disp)
        }
    }

    pub fn set_state(&mut self, state: IndicatorState) {
        let qstate = match state {
            IndicatorState::Speak(lv) => IndicatorState::Speak((lv / 16) * 16),
            other => other,
        };
        if self.active_card.is_some() && matches!(qstate, IndicatorState::Idle) {
            return; // keep active A2UI card visible until ttl expires or cleared
        }
        if self.active_card.is_some() && matches!(qstate, IndicatorState::Listen | IndicatorState::Muted)
        {
            self.active_card = None;
            self.card_rendered = false;
            self.screen_dirty = true;
            self.last_state = None;
        }
        if self.last_state == Some(qstate) && !self.card_rendered && !self.screen_dirty {
            return;
        }
        let full_clear = self.screen_dirty
            || self.card_rendered
            || matches!(self.last_state, Some(IndicatorState::Setup))
            || matches!(qstate, IndicatorState::Setup);
        self.last_state = Some(qstate);
        self.card_rendered = false;
        self.screen_dirty = false;
        self.render_indicator(qstate, full_clear);
    }

    pub fn show_a2ui_card(&mut self, card: &Value, now_ms: i64) -> Option<String> {
        let summary = extract_card_summary(card)?;
        let kind = summary.kind.clone();
        let expires_at_ms = if summary.ttl_secs > 0 {
            Some(now_ms.saturating_add((summary.ttl_secs as i64) * 1000))
        } else {
            None
        };
        let sec = summary
            .fire_at_ms
            .map(|f| (f - now_ms).max(0) / 1000)
            .unwrap_or(-1);
        self.active_card = Some(ActiveCard {
            summary,
            expires_at_ms,
            last_countdown_sec: sec,
        });
        self.render_card(now_ms);
        Some(kind)
    }

    pub fn clear_card(&mut self, fallback: IndicatorState) {
        if self.active_card.take().is_some() {
            self.card_rendered = false;
            self.screen_dirty = true;
            self.last_state = None;
            self.set_state(fallback);
        }
    }

    pub fn active_card_kind(&self) -> Option<&str> {
        self.active_card.as_ref().map(|c| c.summary.kind.as_str())
    }

    pub fn tick(&mut self, now_ms: i64, fallback: IndicatorState) {
        let mut expired = false;
        let mut redraw = false;
        if let Some(card) = &mut self.active_card {
            if let Some(exp) = card.expires_at_ms {
                if now_ms >= exp {
                    expired = true;
                }
            }
            if !expired && card.summary.countdown {
                if let Some(fire) = card.summary.fire_at_ms {
                    let sec = (fire - now_ms).max(0) / 1000;
                    if sec != card.last_countdown_sec {
                        card.last_countdown_sec = sec;
                        redraw = true;
                    }
                }
            }
        }
        if expired {
            self.clear_card(fallback);
        } else if redraw {
            self.render_card(now_ms);
        }
    }

    fn flush_band(&mut self, y0: i32, y1: i32, pixels: &[u16]) {
        let mut row = y0;
        while row < y1 {
            let rows = (y1 - row).min(BAND_ROWS);
            let src_start = ((row - y0) * LCD_WIDTH) as usize;
            let len = (rows * LCD_WIDTH) as usize;
            self.buf[..len].copy_from_slice(&pixels[src_start..src_start + len]);
            unsafe {
                let _ = sys::esp_lcd_panel_draw_bitmap(
                    self.panel,
                    0,
                    row,
                    LCD_WIDTH,
                    row + rows,
                    self.buf.as_ptr() as *const _,
                );
            }
            row += rows;
        }
    }

    fn clear_full_black(&mut self) {
        self.buf.fill(0);
        let mut row = 0;
        while row < LCD_HEIGHT {
            let rows = (LCD_HEIGHT - row).min(BAND_ROWS);
            unsafe {
                let _ = sys::esp_lcd_panel_draw_bitmap(
                    self.panel,
                    0,
                    row,
                    LCD_WIDTH,
                    row + rows,
                    self.buf.as_ptr() as *const _,
                );
            }
            row += rows;
        }
    }

    /// Minimal quiet-default indicator: pure black when Idle, thin status bar when active.
    fn render_indicator(&mut self, state: IndicatorState, full_clear: bool) {
        if full_clear {
            self.clear_full_black();
        }
        if state == IndicatorState::Idle {
            if !full_clear {
                let band_h = IND_BAND_Y1 - IND_BAND_Y0;
                let black = vec![0u16; (LCD_WIDTH * band_h) as usize];
                self.flush_band(IND_BAND_Y0, IND_BAND_Y1, &black);
            }
            return;
        }

        if state == IndicatorState::Setup {
            let mut fb = vec![0u16; (LCD_WIDTH * LCD_HEIGHT) as usize];
            let gray = rgb565_be(0x6b, 0x72, 0x80);
            draw_text(&mut fb, (LCD_WIDTH - 5 * 12) / 2, 112, "SETUP", 2, gray);
            fill_rect(&mut fb, (LCD_WIDTH - 60) / 2, IND_BAR_Y, 60, 4, gray);
            self.flush_band(0, LCD_HEIGHT, &fb);
            return;
        }

        let band_h = IND_BAND_Y1 - IND_BAND_Y0;
        let mut band = vec![0u16; (LCD_WIDTH * band_h) as usize];
        let local_bar_y = IND_BAR_Y - IND_BAND_Y0;
        let draw_band_rect = |buf: &mut [u16], x: i32, y: i32, w: i32, h: i32, color: u16| {
            let x0 = x.max(0);
            let y0 = y.max(0);
            let x1 = (x + w).min(LCD_WIDTH);
            let y1 = (y + h).min(band_h);
            for py in y0..y1 {
                let row = (py * LCD_WIDTH) as usize;
                for px in x0..x1 {
                    buf[row + px as usize] = color;
                }
            }
        };

        match state {
            IndicatorState::Listen => {
                let c = rgb565_be(0x38, 0xbd, 0xf8);
                draw_band_rect(&mut band, (LCD_WIDTH - 110) / 2, local_bar_y, 110, 6, c);
                draw_band_rect(&mut band, (LCD_WIDTH - 6) / 2, local_bar_y - 10, 6, 6, c);
            }
            IndicatorState::Think => {
                let c = rgb565_be(0xf5, 0x9e, 0x0b);
                draw_band_rect(&mut band, (LCD_WIDTH - 72) / 2, local_bar_y, 72, 6, c);
            }
            IndicatorState::Speak(lv) => {
                let c = rgb565_be(0xff, 0xff, 0xff);
                let w = 36 + ((lv as i32) * 164) / 255;
                draw_band_rect(&mut band, (LCD_WIDTH - w) / 2, local_bar_y, w, 6, c);
            }
            IndicatorState::Muted => {
                let c = rgb565_be(0xb9, 0x1c, 0x1c);
                draw_band_rect(&mut band, (LCD_WIDTH - 28) / 2, local_bar_y, 28, 4, c);
            }
            IndicatorState::Error => {
                let c = rgb565_be(0xef, 0x44, 0x44);
                draw_band_rect(&mut band, (LCD_WIDTH - 96) / 2, local_bar_y, 96, 6, c);
            }
            IndicatorState::Idle | IndicatorState::Setup => {}
        }
        self.flush_band(IND_BAND_Y0, IND_BAND_Y1, &band);
    }

    fn render_card(&mut self, now_ms: i64) {
        let Some(card) = &self.active_card else {
            return;
        };
        let s = &card.summary;
        let (ar, ag, ab) = s.primary_color_rgb;
        let accent = rgb565_be(ar, ag, ab);
        let white = rgb565_be(255, 255, 255);
        let light = rgb565_be(210, 214, 220);
        let muted = rgb565_be(145, 152, 162);
        let badge_bg = rgb565_be(ar / 4, ag / 4, ab / 4);
        let bg = rgb565_be(0, 0, 0);

        let hero_text = if s.countdown {
            if let Some(fire) = s.fire_at_ms {
                format_remaining(fire - now_ms)
            } else {
                s.hero.clone().unwrap_or_default()
            }
        } else {
            s.hero.clone().unwrap_or_default()
        };
        let hero_clean = to_renderable(&hero_text);
        let heading = s.heading.as_deref().map(to_renderable).unwrap_or_default();
        let subtitle = s.subtitle.as_deref().map(to_renderable).unwrap_or_default();
        let body = s.body.as_deref().map(to_renderable).unwrap_or_default();
        let badges: Vec<String> = s
            .badges
            .iter()
            .take(4)
            .map(|b| to_renderable(b))
            .filter(|b| !b.is_empty())
            .collect();
        let kind_label = s.kind.to_ascii_uppercase();

        let mut fb = vec![bg; (LCD_WIDTH * LCD_HEIGHT) as usize];

        fill_rect(&mut fb, 0, 0, LCD_WIDTH, 6, accent);
        draw_text(&mut fb, 16, 18, &kind_label, 2, accent);

        let mut y = 52;
        if !hero_clean.is_empty() {
            draw_text(&mut fb, 16, y, &hero_clean, 5, white);
            y += 50;
        }
        if !heading.is_empty() {
            let line = truncate_chars(&heading, 17);
            draw_text(&mut fb, 16, y, line, 2, white);
            y += 24;
        }
        if !subtitle.is_empty() {
            let lines = wrap_chars(&subtitle, 17, 2);
            for l in lines {
                draw_text(&mut fb, 16, y, &l, 2, light);
                y += 20;
            }
            y += 4;
        }
        if !body.is_empty() && y < 175 {
            let lines = wrap_chars(&body, 34, 3);
            for l in lines {
                draw_text(&mut fb, 16, y, &l, 1, muted);
                y += 12;
            }
            y += 4;
        }
        if !badges.is_empty() {
            let mut bx = 16;
            let mut by = y.max(168).min(212);
            for b in &badges {
                let bw = (b.chars().count() as i32) * 6 + 10;
                if bx + bw > LCD_WIDTH - 12 && bx > 16 {
                    bx = 16;
                    by += 20;
                }
                if by + 16 > LCD_HEIGHT - 6 {
                    break;
                }
                fill_rect(&mut fb, bx, by, bw, 15, badge_bg);
                draw_text(&mut fb, bx + 5, by + 4, b, 1, white);
                bx += bw + 6;
            }
        }

        self.flush_band(0, LCD_HEIGHT, &fb);
        self.card_rendered = true;
    }
}

fn fill_rect(fb: &mut [u16], x: i32, y: i32, w: i32, h: i32, color: u16) {
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = (x + w).min(LCD_WIDTH);
    let y1 = (y + h).min(LCD_HEIGHT);
    for py in y0..y1 {
        let row = (py * LCD_WIDTH) as usize;
        for px in x0..x1 {
            fb[row + px as usize] = color;
        }
    }
}

fn draw_text(fb: &mut [u16], mut x: i32, y: i32, text: &str, scale: i32, color: u16) {
    for ch in text.chars() {
        if x + 5 * scale > LCD_WIDTH - 4 {
            break;
        }
        let cols = glyph_5x7(ch);
        for (cx, bits) in cols.iter().enumerate() {
            for cy in 0..7 {
                if (bits & (1 << cy)) != 0 {
                    fill_rect(
                        fb,
                        x + (cx as i32) * scale,
                        y + cy * scale,
                        scale,
                        scale,
                        color,
                    );
                }
            }
        }
        x += 6 * scale;
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

fn wrap_chars(s: &str, max_cols: usize, max_lines: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in s.split_whitespace() {
        let wlen = word.chars().count();
        let clen = cur.chars().count();
        if clen == 0 {
            cur.push_str(truncate_chars(word, max_cols));
        } else if clen + 1 + wlen <= max_cols {
            cur.push(' ');
            cur.push_str(word);
        } else {
            lines.push(std::mem::take(&mut cur));
            if lines.len() >= max_lines {
                return lines;
            }
            cur.push_str(truncate_chars(word, max_cols));
        }
    }
    if !cur.is_empty() && lines.len() < max_lines {
        lines.push(cur);
    }
    lines
}

#[inline]
fn rgb565_be(r: u8, g: u8, b: u8) -> u16 {
    let c = (((r & 0xf8) as u16) << 8) | (((g & 0xfc) as u16) << 3) | ((b as u16) >> 3);
    c.swap_bytes()
}
