use crate::a2ui::{DOT_H, DOT_W, DOT_X0, DOT_Y0};
use crate::board::*;
use anyhow::Result;
use esp_idf_sys as sys;
use std::ptr;

const BAND_ROWS: i32 = 8; // 240 * 8 * 2 = 3840 bytes (fits in internal DMA SRAM)
const DMA_BUF_PIXELS: usize = (LCD_WIDTH * BAND_ROWS) as usize;
const DMA_BUF_BYTES: usize = DMA_BUF_PIXELS * 2;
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

/// Internal DMA-capable SRAM buffer for SPI LCD transfers (never placed in Octal PSRAM).
struct DmaBuf {
    ptr: *mut u16,
    len: usize,
}

impl DmaBuf {
    fn alloc_u16(len: usize) -> Result<Self> {
        let bytes = len * std::mem::size_of::<u16>();
        let raw = unsafe {
            sys::heap_caps_malloc(bytes, sys::MALLOC_CAP_DMA | sys::MALLOC_CAP_INTERNAL)
        };
        if raw.is_null() {
            anyhow::bail!("heap_caps_malloc(DMA|INTERNAL, {bytes}) returned null");
        }
        unsafe {
            ptr::write_bytes(raw as *mut u8, 0, bytes);
        }
        Ok(Self {
            ptr: raw as *mut u16,
            len,
        })
    }

    fn as_mut_slice(&mut self) -> &mut [u16] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }

    fn as_ptr(&self) -> *const u16 {
        self.ptr
    }
}

impl Drop for DmaBuf {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                sys::heap_caps_free(self.ptr as *mut _);
            }
            self.ptr = ptr::null_mut();
        }
    }
}

pub struct Display {
    io: sys::esp_lcd_panel_io_handle_t,
    panel: sys::esp_lcd_panel_handle_t,
    bufs: [DmaBuf; 2],
    buf_idx: usize,
    base_frame: Vec<u8>,
    indicator: IndicatorState,
    in_setup: bool,
    last_bg_rgb565: u16,
    last_non_bg: usize,
    last_lcd_err: i32,
}

impl Drop for Display {
    fn drop(&mut self) {
        let _ = self.wait_dma_done();
    }
}

fn check_esp(err: sys::esp_err_t, what: &str) -> Result<()> {
    if err != sys::ESP_OK {
        anyhow::bail!("{what} failed: {err}");
    }
    Ok(())
}

fn count_frame_stats(rgb565_be: &[u8]) -> (u16, usize) {
    if rgb565_be.len() < 2 {
        return (0, 0);
    }
    let bg = u16::from_be_bytes([rgb565_be[0], rgb565_be[1]]);
    let mut non_bg = 0usize;
    for pair in rgb565_be.chunks_exact(2) {
        let px = u16::from_be_bytes([pair[0], pair[1]]);
        if px != bg {
            non_bg += 1;
        }
    }
    (bg, non_bg)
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
                max_transfer_sz: DMA_BUF_BYTES as i32,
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
                pclk_hz: 26_000_000,
                trans_queue_depth: 1,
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
            check_esp(sys::esp_lcd_panel_reset(panel), "esp_lcd_panel_reset")?;
            check_esp(sys::esp_lcd_panel_init(panel), "esp_lcd_panel_init")?;
            std::thread::sleep(std::time::Duration::from_millis(20));
            check_esp(
                sys::esp_lcd_panel_swap_xy(panel, false),
                "esp_lcd_panel_swap_xy",
            )?;
            check_esp(
                sys::esp_lcd_panel_mirror(panel, false, false),
                "esp_lcd_panel_mirror",
            )?;
            check_esp(
                sys::esp_lcd_panel_invert_color(panel, true),
                "esp_lcd_panel_invert_color",
            )?;
            check_esp(
                sys::esp_lcd_panel_disp_on_off(panel, true),
                "esp_lcd_panel_disp_on_off",
            )?;

            let dma_bufs = [
                DmaBuf::alloc_u16(DMA_BUF_PIXELS)?,
                DmaBuf::alloc_u16(DMA_BUF_PIXELS)?,
            ];
            let mut disp = Self {
                io,
                panel,
                bufs: dma_bufs,
                buf_idx: 0,
                base_frame: vec![0u8; FRAME_RGB565_BYTES],
                indicator: IndicatorState::Idle,
                in_setup: false,
                last_bg_rgb565: 0,
                last_non_bg: 0,
                last_lcd_err: 0,
            };
            let boot = crate::a2ui::render_standby_fallback(0, 28_800);
            if let Err(e) = disp.draw_base_frame(&boot) {
                log::warn!("boot frame blit failed: {e}");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            sys::gpio_set_level(LCD_BACKLIGHT, 1);
            log::info!(
                "LCD ready (DMA internal bufs=2x{}B, pclk=26MHz, boot bg={:04x}, non_bg={}, err={})",
                DMA_BUF_BYTES,
                disp.last_bg_rgb565,
                disp.last_non_bg,
                disp.last_lcd_err
            );
            Ok(disp)
        }
    }

    pub fn diag(&self) -> (u16, usize, i32) {
        (self.last_bg_rgb565, self.last_non_bg, self.last_lcd_err)
    }

    /// Blit a full 240x240 base frame (standby or active A2UI card) and preserve any active corner dot.
    pub fn draw_base_frame(&mut self, rgb565_be: &[u8]) -> Result<()> {
        if rgb565_be.len() != FRAME_RGB565_BYTES {
            anyhow::bail!(
                "invalid RGB565 frame size: got {}, expected {}",
                rgb565_be.len(),
                FRAME_RGB565_BYTES
            );
        }
        let (bg, non_bg) = count_frame_stats(rgb565_be);
        self.last_bg_rgb565 = bg;
        self.last_non_bg = non_bg;
        self.base_frame.copy_from_slice(rgb565_be);
        self.in_setup = false;
        self.blit_full_frame(rgb565_be)?;
        if !matches!(self.indicator, IndicatorState::Idle | IndicatorState::Setup) {
            let patch = crate::a2ui::render_dot_patch(&self.base_frame, self.indicator);
            if let Err(e) = self.draw_rect_rgb565(DOT_X0, DOT_Y0, DOT_W, DOT_H, &patch) {
                log::warn!("dot patch blit failed: {e}");
            }
        }
        Ok(())
    }

    pub fn show_setup(&mut self) {
        let frame = crate::a2ui::render_setup_frame();
        if frame.len() == FRAME_RGB565_BYTES {
            let (bg, non_bg) = count_frame_stats(&frame);
            self.last_bg_rgb565 = bg;
            self.last_non_bg = non_bg;
            self.base_frame.copy_from_slice(&frame);
        }
        self.in_setup = true;
        self.indicator = IndicatorState::Setup;
        if let Err(e) = self.blit_full_frame(&frame) {
            log::warn!("setup frame blit failed: {e}");
        }
    }

    /// Synchronously drain any in-flight SPI DMA transaction without sending SPI bytes.
    fn wait_dma_done(&mut self) -> Result<()> {
        let rc = unsafe { sys::esp_lcd_panel_io_tx_param(self.io, -1, ptr::null(), 0) };
        if rc != sys::ESP_OK {
            self.last_lcd_err = rc;
            log::warn!("esp_lcd_panel_io_tx_param(drain) failed: {rc}");
            anyhow::bail!("esp_lcd_panel_io_tx_param(drain) failed: {rc}");
        }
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

    fn draw_rgb565_band(&mut self, y0: i32, rows_total: i32, rgb565_be: &[u8]) -> Result<()> {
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
            let idx = self.buf_idx;
            self.buf_idx ^= 1;
            for (dst, pair) in self.bufs[idx].as_mut_slice()[..px_count]
                .iter_mut()
                .zip(slice.chunks_exact(2))
            {
                *dst = u16::from_ne_bytes([pair[0], pair[1]]);
            }
            let rc = unsafe {
                sys::esp_lcd_panel_draw_bitmap(
                    self.panel,
                    0,
                    y0 + off,
                    LCD_WIDTH,
                    y0 + off + rows,
                    self.bufs[idx].as_ptr() as *const _,
                )
            };
            if rc != sys::ESP_OK {
                self.last_lcd_err = rc;
                log::warn!("esp_lcd_panel_draw_bitmap(y={}) failed: {rc}", y0 + off);
                anyhow::bail!("esp_lcd_panel_draw_bitmap failed: {rc}");
            }
            off += rows;
        }
        self.wait_dma_done()?;
        self.last_lcd_err = 0;
        Ok(())
    }

    /// Blit a small rectangular big-endian RGB565 patch (used for the `28x28` top-right dot).
    pub fn draw_rect_rgb565(
        &mut self,
        x0: i32,
        y0: i32,
        w: i32,
        h: i32,
        rgb565_be: &[u8],
    ) -> Result<()> {
        if x0 < 0 || y0 < 0 || w <= 0 || h <= 0 || x0 + w > LCD_WIDTH || y0 + h > LCD_HEIGHT {
            anyhow::bail!("invalid rect range: ({x0},{y0}) {w}x{h}");
        }
        let px_count = (w * h) as usize;
        if px_count > DMA_BUF_PIXELS || rgb565_be.len() != px_count * 2 {
            anyhow::bail!(
                "invalid rect buffer size: got {}, expected {}",
                rgb565_be.len(),
                px_count * 2
            );
        }
        let idx = self.buf_idx;
        self.buf_idx ^= 1;
        for (dst, pair) in self.bufs[idx].as_mut_slice()[..px_count]
            .iter_mut()
            .zip(rgb565_be.chunks_exact(2))
        {
            *dst = u16::from_ne_bytes([pair[0], pair[1]]);
        }
        let rc = unsafe {
            sys::esp_lcd_panel_draw_bitmap(
                self.panel,
                x0,
                y0,
                x0 + w,
                y0 + h,
                self.bufs[idx].as_ptr() as *const _,
            )
        };
        if rc != sys::ESP_OK {
            self.last_lcd_err = rc;
            log::warn!("esp_lcd_panel_draw_bitmap(rect {x0},{y0} {w}x{h}) failed: {rc}");
            anyhow::bail!("esp_lcd_panel_draw_bitmap(rect) failed: {rc}");
        }
        self.wait_dma_done()?;
        self.last_lcd_err = 0;
        Ok(())
    }

    /// Update only the minimal `28x28` top-right dot indicator without obscuring standby or cards.
    pub fn set_indicator(&mut self, state: IndicatorState) {
        if state == IndicatorState::Setup {
            if !self.in_setup {
                self.show_setup();
            }
            return;
        }
        let qstate = match state {
            IndicatorState::Speak(lv) => IndicatorState::Speak((lv / 16) * 16),
            other => other,
        };
        if self.in_setup {
            self.indicator = qstate;
            return;
        }
        if self.indicator == qstate {
            return;
        }
        let patch = crate::a2ui::render_dot_patch(&self.base_frame, qstate);
        if let Err(e) = self.draw_rect_rgb565(DOT_X0, DOT_Y0, DOT_W, DOT_H, &patch) {
            log::warn!("set_indicator blit failed: {e}");
        }
        self.indicator = qstate;
    }
}
