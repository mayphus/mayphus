use crate::board::*;
use anyhow::Result;
use esp_idf_sys as sys;
use mayphus_core::pipeline::{
    VadState, VadTracker, FRAME_SAMPLES_20MS, MAX_UTTERANCE_SAMPLES, MIC_SAMPLE_RATE,
    SPK_SAMPLE_RATE,
};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

const SPK_RATE_HZ: u32 = SPK_SAMPLE_RATE;
const MIC_RATE_HZ: u32 = MIC_SAMPLE_RATE;

pub struct AudioIo {
    tx: sys::i2s_chan_handle_t,
    rx: sys::i2s_chan_handle_t,
    tx_on: bool,
    rx_on: bool,
}

unsafe impl Send for AudioIo {}

impl AudioIo {
    pub fn init() -> Result<Self> {
        unsafe {
            let mut tx: sys::i2s_chan_handle_t = ptr::null_mut();
            let mut rx: sys::i2s_chan_handle_t = ptr::null_mut();

            let mut tx_chan_cfg = sys::i2s_chan_config_t {
                id: sys::i2s_port_t_I2S_NUM_0,
                role: sys::i2s_role_t_I2S_ROLE_MASTER,
                dma_desc_num: 12,
                dma_frame_num: 320,
                auto_clear_before_cb: true,
                ..Default::default()
            };
            let ret = sys::i2s_new_channel(&tx_chan_cfg, &mut tx, ptr::null_mut());
            if ret != sys::ESP_OK {
                anyhow::bail!("i2s_new_channel TX failed: {ret}");
            }

            let tx_std = make_std_config(SPK_RATE_HZ, SPK_BCLK, SPK_WS, SPK_DOUT, -1);
            let ret = sys::i2s_channel_init_std_mode(tx, &tx_std);
            if ret != sys::ESP_OK {
                anyhow::bail!("i2s_channel_init_std_mode TX failed: {ret}");
            }

            tx_chan_cfg.id = sys::i2s_port_t_I2S_NUM_1;
            let ret = sys::i2s_new_channel(&tx_chan_cfg, ptr::null_mut(), &mut rx);
            if ret != sys::ESP_OK {
                anyhow::bail!("i2s_new_channel RX failed: {ret}");
            }

            let rx_std = make_std_config(MIC_RATE_HZ, MIC_BCLK, MIC_WS, -1, MIC_DIN);
            let ret = sys::i2s_channel_init_std_mode(rx, &rx_std);
            if ret != sys::ESP_OK {
                anyhow::bail!("i2s_channel_init_std_mode RX failed: {ret}");
            }

            Ok(Self {
                tx,
                rx,
                tx_on: false,
                rx_on: false,
            })
        }
    }

    pub fn enable_rx(&mut self) -> Result<()> {
        if !self.rx_on {
            let ret = unsafe { sys::i2s_channel_enable(self.rx) };
            if ret != sys::ESP_OK {
                anyhow::bail!("i2s enable rx failed: {ret}");
            }
            self.rx_on = true;
        }
        Ok(())
    }

    pub fn disable_rx(&mut self) {
        if self.rx_on {
            unsafe {
                let _ = sys::i2s_channel_disable(self.rx);
            }
            self.rx_on = false;
        }
    }

    pub fn enable_tx(&mut self) -> Result<()> {
        if !self.tx_on {
            let ret = unsafe { sys::i2s_channel_enable(self.tx) };
            if ret != sys::ESP_OK {
                anyhow::bail!("i2s enable tx failed: {ret}");
            }
            self.tx_on = true;
        }
        Ok(())
    }

    pub fn disable_tx(&mut self) {
        if self.tx_on {
            unsafe {
                let _ = sys::i2s_channel_disable(self.tx);
            }
            self.tx_on = false;
        }
    }

    pub fn sample_mic_level(&mut self, duration_ms: u32) -> Result<(u32, i16)> {
        self.disable_tx();
        self.enable_rx()?;
        let frames = (duration_ms / 20).max(5);
        let mut raw = [0i32; FRAME_SAMPLES_20MS];
        let mut total_abs: u64 = 0;
        let mut total_n: u64 = 0;
        let mut peak: i16 = 0;

        for f in 0..frames + 4 {
            let mut bytes_read: usize = 0;
            let ret = unsafe {
                sys::i2s_channel_read(
                    self.rx,
                    raw.as_mut_ptr() as *mut _,
                    std::mem::size_of_val(&raw),
                    &mut bytes_read,
                    100,
                )
            };
            if ret != sys::ESP_OK || bytes_read == 0 {
                continue;
            }
            if f < 4 {
                continue; // discard initial DC settle frames
            }
            let n = bytes_read / 4;
            for &s in &raw[..n] {
                let v = (s >> 10).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
                let a = v.saturating_abs();
                total_abs += a as u64;
                total_n += 1;
                if a > peak {
                    peak = a;
                }
            }
        }
        self.disable_rx();
        let avg = if total_n > 0 {
            (total_abs / total_n) as u32
        } else {
            0
        };
        Ok((avg, peak))
    }

    /// Record a single utterance @ 16 kHz mono PCM16 using local energy VAD.
    /// Returns empty Vec if no speech was detected before timeout.
    pub fn record_utterance(&mut self, stop_flag: &AtomicBool) -> Result<Vec<i16>> {
        self.disable_tx();
        self.enable_rx()?;

        let mut pcm: Vec<i16> = Vec::with_capacity(MIC_RATE_HZ as usize * 4);
        let mut raw = [0i32; FRAME_SAMPLES_20MS];
        let mut frame = [0i16; FRAME_SAMPLES_20MS];
        let mut vad = VadTracker::default();
        let mut discard = 5u32; // ~100 ms settle

        loop {
            if stop_flag.load(Ordering::Relaxed) {
                break;
            }
            let mut bytes_read: usize = 0;
            let ret = unsafe {
                sys::i2s_channel_read(
                    self.rx,
                    raw.as_mut_ptr() as *mut _,
                    std::mem::size_of_val(&raw),
                    &mut bytes_read,
                    100,
                )
            };
            if ret != sys::ESP_OK || bytes_read < 4 {
                continue;
            }
            if discard > 0 {
                discard -= 1;
                continue;
            }
            let n = (bytes_read / 4).min(FRAME_SAMPLES_20MS);
            for i in 0..n {
                frame[i] = (raw[i] >> 10).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
            }
            let slice = &frame[..n];
            if pcm.len() + n <= MAX_UTTERANCE_SAMPLES {
                pcm.extend_from_slice(slice);
            }
            match vad.push_frame(slice) {
                VadState::Continue => {}
                VadState::SpeechEnded | VadState::MaxLengthReached => break,
                VadState::NoSpeechTimeout => {
                    pcm.clear();
                    break;
                }
            }
        }
        self.disable_rx();
        if !vad.speech_started() {
            pcm.clear();
        }
        Ok(pcm)
    }

    /// Stream 24 kHz mono PCM16 samples to I2S TX. Returns `false` if interrupted by `cancel`.
    pub fn write_pcm24k<F>(
        &mut self,
        pcm: &[i16],
        cancel: &AtomicBool,
        mut on_level: F,
    ) -> Result<bool>
    where
        F: FnMut(u8),
    {
        if pcm.is_empty() {
            return Ok(true);
        }
        self.disable_rx();
        self.enable_tx()?;
        let mut buf32 = [0i32; 480];
        let mut pos = 0usize;
        while pos < pcm.len() {
            if cancel.load(Ordering::Relaxed) {
                self.disable_tx();
                return Ok(false);
            }
            let n = (pcm.len() - pos).min(buf32.len());
            let mut acc: u64 = 0;
            for i in 0..n {
                let s = pcm[pos + i];
                acc += s.unsigned_abs() as u64;
                // -3 dB headroom matching verified Xingzhi Cube speaker level.
                let v = ((s as i32) * 23_170) >> 15;
                buf32[i] = v << 16;
            }
            on_level(((acc / n as u64) >> 7).min(255) as u8);
            let mut written: usize = 0;
            let ret = unsafe {
                sys::i2s_channel_write(
                    self.tx,
                    buf32.as_ptr() as *const _,
                    n * 4,
                    &mut written,
                    200,
                )
            };
            if ret != sys::ESP_OK {
                log::warn!("i2s write error: {ret}");
                break;
            }
            pos += n;
        }
        Ok(true)
    }

    pub fn flush_and_stop_tx(&mut self) {
        if self.tx_on {
            let zeros = [0i32; 480];
            for _ in 0..4 {
                let mut written: usize = 0;
                unsafe {
                    let _ = sys::i2s_channel_write(
                        self.tx,
                        zeros.as_ptr() as *const _,
                        std::mem::size_of_val(&zeros),
                        &mut written,
                        100,
                    );
                }
            }
            self.disable_tx();
        }
    }

    pub fn play_chime(&mut self, freq_hz: f32, duration_ms: u32) {
        let total = ((SPK_RATE_HZ as u64) * (duration_ms as u64) / 1000) as usize;
        let fade = (total / 6).max(1);
        let mut samples = Vec::with_capacity(total);
        for i in 0..total {
            let env = if i < fade {
                i as f32 / fade as f32
            } else if i + fade > total {
                (total - i) as f32 / fade as f32
            } else {
                1.0
            };
            let phase = 2.0 * std::f32::consts::PI * freq_hz * (i as f32) / (SPK_RATE_HZ as f32);
            samples.push((phase.sin() * env * 6500.0) as i16);
        }
        let dummy = AtomicBool::new(false);
        let _ = self.write_pcm24k(&samples, &dummy, |_| {});
        self.flush_and_stop_tx();
    }
}

fn make_std_config(
    rate_hz: u32,
    bclk: i32,
    ws: i32,
    dout: i32,
    din: i32,
) -> sys::i2s_std_config_t {
    sys::i2s_std_config_t {
        clk_cfg: sys::i2s_std_clk_config_t {
            sample_rate_hz: rate_hz,
            clk_src: sys::soc_periph_i2s_clk_src_t_I2S_CLK_SRC_DEFAULT,
            ext_clk_freq_hz: 0,
            mclk_multiple: sys::i2s_mclk_multiple_t_I2S_MCLK_MULTIPLE_256,
        },
        slot_cfg: sys::i2s_std_slot_config_t {
            data_bit_width: sys::i2s_data_bit_width_t_I2S_DATA_BIT_WIDTH_32BIT,
            slot_bit_width: sys::i2s_slot_bit_width_t_I2S_SLOT_BIT_WIDTH_AUTO,
            slot_mode: sys::i2s_slot_mode_t_I2S_SLOT_MODE_MONO,
            slot_mask: sys::i2s_std_slot_mask_t_I2S_STD_SLOT_LEFT,
            ws_width: 32,
            ws_pol: false,
            bit_shift: true,
            left_align: true,
            big_endian: false,
            bit_order_lsb: false,
        },
        gpio_cfg: sys::i2s_std_gpio_config_t {
            mclk: -1,
            bclk,
            ws,
            dout,
            din,
            invert_flags: sys::i2s_std_gpio_config_t__bindgen_ty_1::default(),
        },
    }
}
