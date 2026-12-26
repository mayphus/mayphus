use crate::board::*;
use anyhow::Result;
use esp_idf_sys as sys;
use std::ptr;

const BAND_ROWS: i32 = 16;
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

    /// Blit a full 240x240 big-endian RGB565 frame rendered by the Mayphus backend or local A2UI renderer.
    pub fn draw_rgb565_frame(&mut self, rgb565_be: &[u8]) -> Result<()> {
        self.blit_full_frame(rgb565_be)?;
        self.has_card = true;
        self.screen_dirty = false;
        self.last_state = None;
        Ok(())
    }

    fn blit_full_frame(&mut self, rgb565_be: &[u8]) -> Result<()> {
        if rgb565_be.len() != FRAME_RGB565_BYTES {
            anyhow::bail!(
                "invalid RGB565 frame size: got {}, expected {}",
                rgb565_be.len(),
                FRAME_RGB565_BYTES
            );
        }
        self.draw_rgb565_band(0, LCD_HEIGHT, rgb565_be)
    }

    /// Blit a horizontal band of full-width rows (big-endian RGB565) without altering `has_card`.
    pub fn draw_rgb565_band(&mut self, y0: i32, rows_total: i32, rgb565_be: &[u8]) -> Result<()> {
        if y0 < 0 || rows_total <= 0 || y0 + rows_total > LCD_HEIGHT {
            anyhow::bail!("invalid band range: y0={y0}, rows={rows_total}");
        }
        let expected = (rows_total * LCD_WIDTH * 2) as usize;
        if rgb565_be.len() != expected {
            anyhow::bail!(
                "invalid RGB565 band size: got {}, expected {}",
                rgb565_be.len(),
                expected
            );
        }
        let mut off = 0;
        while off < rows_total {
            let rows = (rows_total - off).min(BAND_ROWS);
            let px_count = (rows * LCD_WIDTH) as usize;
            let byte_off = (off * LCD_WIDTH * 2) as usize;
            let slice = &rgb565_be[byte_off..byte_off + px_count * 2];
            for (dst, pair) in self.buf[..px_count].iter_mut().zip(slice.chunks_exact(2)) {
                *dst = u16::from_ne_bytes([pair[0], pair[1]]);
            }
            unsafe {
                let _ = sys::esp_lcd_panel_draw_bitmap(
                    self.panel,
                    0,
                    y0 + off,
                    LCD_WIDTH,
                    y0 + off + rows,
                    self.buf.as_ptr() as *const _,
                );
            }
            off += rows;
        }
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
        // Fast partial-band update for live speaking level changes without re-rasterizing text.
        if !self.screen_dirty
            && !self.has_card
            && matches!(self.last_state, Some(IndicatorState::Speak(_)))
        {
            if let IndicatorState::Speak(lv) = qstate {
                let band = crate::a2ui::render_speak_eq_band(lv);
                let _ = self.draw_rgb565_band(
                    crate::a2ui::SPEAK_EQ_Y0,
                    crate::a2ui::SPEAK_EQ_H,
                    &band,
                );
                self.last_state = Some(qstate);
                return;
            }
        }
        self.has_card = false;
        self.screen_dirty = false;
        self.last_state = Some(qstate);
        let frame = crate::a2ui::render_status_frame(qstate);
        let _ = self.blit_full_frame(&frame);
    }
}
