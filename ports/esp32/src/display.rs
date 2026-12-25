use crate::board::*;
use anyhow::Result;
use esp_idf_sys as sys;
use std::ptr;

const BAND_ROWS: i32 = 16;
const IND_BAND_Y0: i32 = 212;
const IND_BAND_Y1: i32 = 236;
const IND_BAR_Y: i32 = 222;
pub const FRAME_RGB565_BYTES: usize = (LCD_WIDTH * LCD_HEIGHT * 2) as usize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndicatorState {
    Setup,
    Idle,
    Connecting,
    Listen,
    Think,
    Speak(u8),
    Muted,
    Error,
}

pub struct Display {
    panel: sys::esp_lcd_panel_handle_t,
    buf: Vec<u16>,
    last_state: Option<IndicatorState>,
    has_card: bool,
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
                has_card: false,
                screen_dirty: true,
            };
            disp.set_state(IndicatorState::Setup);
            sys::gpio_set_level(LCD_BACKLIGHT, 1);
            Ok(disp)
        }
    }

    pub fn has_card(&self) -> bool {
        self.has_card
    }

    /// Blit a full 240x240 big-endian RGB565 frame rendered by the Mayphus backend.
    pub fn draw_rgb565_frame(&mut self, rgb565_be: &[u8]) -> Result<()> {
        if rgb565_be.len() != FRAME_RGB565_BYTES {
            anyhow::bail!(
                "invalid RGB565 frame size: got {}, expected {}",
                rgb565_be.len(),
                FRAME_RGB565_BYTES
            );
        }
        let mut row = 0;
        while row < LCD_HEIGHT {
            let rows = (LCD_HEIGHT - row).min(BAND_ROWS);
            let px_count = (rows * LCD_WIDTH) as usize;
            let byte_off = (row * LCD_WIDTH * 2) as usize;
            let slice = &rgb565_be[byte_off..byte_off + px_count * 2];
            for (dst, pair) in self.buf[..px_count].iter_mut().zip(slice.chunks_exact(2)) {
                *dst = u16::from_ne_bytes([pair[0], pair[1]]);
            }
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
        self.has_card = true;
        self.screen_dirty = false;
        self.last_state = None;
        Ok(())
    }

    pub fn clear_card(&mut self, fallback: IndicatorState) {
        if self.has_card {
            self.has_card = false;
            self.screen_dirty = true;
            self.last_state = None;
        }
        self.set_state(fallback);
    }

    pub fn set_state(&mut self, state: IndicatorState) {
        let qstate = match state {
            IndicatorState::Speak(lv) => IndicatorState::Speak((lv / 16) * 16),
            other => other,
        };
        if self.has_card && matches!(qstate, IndicatorState::Idle) {
            return;
        }
        if self.last_state == Some(qstate) && !self.screen_dirty {
            return;
        }
        let full_clear = self.screen_dirty || (self.has_card && matches!(qstate, IndicatorState::Setup | IndicatorState::Muted));
        if full_clear {
            self.has_card = false;
            self.clear_full_black();
        }
        self.last_state = Some(qstate);
        self.screen_dirty = false;
        self.render_indicator(qstate);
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

    fn render_indicator(&mut self, state: IndicatorState) {
        let band_h = IND_BAND_Y1 - IND_BAND_Y0;
        let mut band = vec![0u16; (LCD_WIDTH * band_h) as usize];
        let local_bar_y = IND_BAR_Y - IND_BAND_Y0;
        let draw_rect = |buf: &mut [u16], x: i32, y: i32, w: i32, h: i32, color: u16| {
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
            IndicatorState::Idle => {}
            IndicatorState::Setup => {
                let c = rgb565_be(0x6b, 0x72, 0x80);
                draw_rect(&mut band, (LCD_WIDTH - 48) / 2, local_bar_y, 48, 4, c);
            }
            IndicatorState::Connecting => {
                let c = rgb565_be(0xf5, 0x9e, 0x0b);
                draw_rect(&mut band, (LCD_WIDTH - 40) / 2, local_bar_y, 40, 4, c);
            }
            IndicatorState::Listen => {
                let c = rgb565_be(0x38, 0xbd, 0xf8);
                draw_rect(&mut band, (LCD_WIDTH - 120) / 2, local_bar_y, 120, 6, c);
                draw_rect(&mut band, (LCD_WIDTH - 6) / 2, local_bar_y - 10, 6, 6, c);
            }
            IndicatorState::Think => {
                let c = rgb565_be(0xf5, 0x9e, 0x0b);
                draw_rect(&mut band, (LCD_WIDTH - 76) / 2, local_bar_y, 76, 6, c);
            }
            IndicatorState::Speak(lv) => {
                let c = rgb565_be(0xff, 0xff, 0xff);
                let w = 36 + ((lv as i32) * 164) / 255;
                draw_rect(&mut band, (LCD_WIDTH - w) / 2, local_bar_y, w, 6, c);
            }
            IndicatorState::Muted => {
                let c = rgb565_be(0xb9, 0x1c, 0x1c);
                draw_rect(&mut band, (LCD_WIDTH - 32) / 2, local_bar_y, 32, 4, c);
            }
            IndicatorState::Error => {
                let c = rgb565_be(0xef, 0x44, 0x44);
                draw_rect(&mut band, (LCD_WIDTH - 96) / 2, local_bar_y, 96, 6, c);
            }
        }

        let mut row = IND_BAND_Y0;
        while row < IND_BAND_Y1 {
            let rows = (IND_BAND_Y1 - row).min(BAND_ROWS);
            let src_start = ((row - IND_BAND_Y0) * LCD_WIDTH) as usize;
            let len = (rows * LCD_WIDTH) as usize;
            self.buf[..len].copy_from_slice(&band[src_start..src_start + len]);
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
}

#[inline]
fn rgb565_be(r: u8, g: u8, b: u8) -> u16 {
    let c = (((r & 0xf8) as u16) << 8) | (((g & 0xfc) as u16) << 3) | ((b as u16) >> 3);
    c.swap_bytes()
}
