use nnnoiseless::DenoiseState;
use sonora::config::{
    EchoCanceller, EchoCanceller3Config, HighPassFilter, NoiseSuppression, NoiseSuppressionLevel,
    Pipeline, TransparentModeType,
};
use sonora::{AudioProcessing, Config, StreamConfig};
use tracing::info;

pub const SAMPLE_RATE_HZ: u32 = 16_000;
pub const FRAME_10MS_SAMPLES: usize = 160;
pub const STEREO_FRAME_BYTES: usize = FRAME_10MS_SAMPLES * 4; // 160 * (mic i16 + ref i16)
const RAW_DUPLEX_MIC_SCALE: f32 = 2.0;
const RNNOISE_PRE_GAIN: f32 = 16.0;

struct Rnnoise16k {
    st: Box<DenoiseState<'static>>,
    prev_in: f32,
}

impl Rnnoise16k {
    fn new() -> Self {
        Self {
            st: DenoiseState::new(),
            prev_in: 0.0,
        }
    }

    fn process_10ms(&mut self, buf: &mut [f32; FRAME_10MS_SAMPLES]) -> f32 {
        let mut up = [0.0f32; 480];
        let mut out48 = [0.0f32; 480];
        let scale = 32768.0 * RNNOISE_PRE_GAIN;
        let mut prev = (self.prev_in * scale).clamp(-32767.0, 32767.0);
        for i in 0..FRAME_10MS_SAMPLES {
            let cur = (buf[i] * scale).clamp(-32767.0, 32767.0);
            up[i * 3] = prev + (cur - prev) * (1.0 / 3.0);
            up[i * 3 + 1] = prev + (cur - prev) * (2.0 / 3.0);
            up[i * 3 + 2] = cur;
            prev = cur;
        }
        self.prev_in = buf[FRAME_10MS_SAMPLES - 1];
        let vad = self.st.process_frame(&mut out48, &up);
        let inv_scale = 1.0 / scale;
        for i in 0..FRAME_10MS_SAMPLES {
            let avg = (out48[i * 3] + out48[i * 3 + 1] + out48[i * 3 + 2]) / 3.0;
            buf[i] = avg * inv_scale;
        }
        vad
    }
}

pub struct EchoDspOutput {
    pub pcm_mono: Vec<u8>,
    pub ref_active: bool,
    pub local_barge: bool,
}

pub struct EchoDsp {
    apm: AudioProcessing,
    rnn: Option<Rnnoise16k>,
    carry: Vec<u8>,
    ref_hangover: u32,
    speech_hangover: u32,
    playback_frames: u32,
    barge_streak: u32,
    local_cooldown: u32,
    agc_gain: f32,
    log_frames: u32,
    mic_env: f32,
    clean_env: f32,
}

impl EchoDsp {
    pub fn from_env() -> Self {
        let use_rnnoise = !matches!(
            std::env::var("MAYPHUS_RNNOISE")
                .unwrap_or_else(|_| "1".into())
                .trim()
                .to_lowercase()
                .as_str(),
            "0" | "false" | "no" | "off"
        );
        Self::new(use_rnnoise)
    }

    pub fn new(use_rnnoise: bool) -> Self {
        let sc = StreamConfig::new(SAMPLE_RATE_HZ, 1);
        let config = Config {
            pipeline: Pipeline {
                multi_channel_capture: false,
                multi_channel_render: false,
                ..Default::default()
            },
            high_pass_filter: Some(HighPassFilter::default()),
            echo_canceller: Some(EchoCanceller {
                enforce_high_pass_filtering: true,
                transparent_mode: TransparentModeType::Legacy,
            }),
            noise_suppression: if use_rnnoise {
                None
            } else {
                Some(NoiseSuppression {
                    level: NoiseSuppressionLevel::High,
                    analyze_linear_aec_output_when_available: true,
                })
            },
            ..Default::default()
        };
        let mut aec3_cfg = EchoCanceller3Config::default();
        aec3_cfg.delay.default_delay = 0;
        aec3_cfg.delay.use_external_delay_estimator = true;
        let mut apm = AudioProcessing::builder()
            .config(config)
            .capture_config(sc)
            .render_config(sc)
            .echo_canceller3_config(aec3_cfg)
            .build();
        let _ = apm.set_stream_delay_ms(0);
        info!("echo_dsp initialized: WebRTC AEC3 (delay=0ms locked) + {}", if use_rnnoise { "RNNoise" } else { "WebRTC NS High" });
        Self {
            apm,
            rnn: if use_rnnoise { Some(Rnnoise16k::new()) } else { None },
            carry: Vec::with_capacity(STEREO_FRAME_BYTES * 2),
            ref_hangover: 0,
            speech_hangover: 0,
            playback_frames: 0,
            barge_streak: 0,
            local_cooldown: 0,
            agc_gain: 40.0,
            log_frames: 0,
            mic_env: 0.0,
            clean_env: 0.0,
        }
    }

    pub fn process_stereo_bytes(&mut self, bytes: &[u8]) -> EchoDspOutput {
        self.carry.extend_from_slice(bytes);
        let mut pcm_mono = Vec::with_capacity((self.carry.len() / STEREO_FRAME_BYTES) * FRAME_10MS_SAMPLES * 2);
        let mut local_barge = false;
        let mut ref_active_any = self.ref_hangover > 0;

        let mut mic_f32 = [0.0f32; FRAME_10MS_SAMPLES];
        let mut ref_f32 = [0.0f32; FRAME_10MS_SAMPLES];
        let mut ref_out = [0.0f32; FRAME_10MS_SAMPLES];
        let mut clean_f32 = [0.0f32; FRAME_10MS_SAMPLES];

        let mut off = 0usize;
        while off + STEREO_FRAME_BYTES <= self.carry.len() {
            let mut ref_sq = 0.0f64;
            let mut mic_sq = 0.0f64;
            for i in 0..FRAME_10MS_SAMPLES {
                let b = off + i * 4;
                let mic_i = i16::from_le_bytes([self.carry[b], self.carry[b + 1]]) as f32
                    / RAW_DUPLEX_MIC_SCALE;
                let ref_i = i16::from_le_bytes([self.carry[b + 2], self.carry[b + 3]]) as f32;
                mic_sq += (mic_i * mic_i) as f64;
                ref_sq += (ref_i * ref_i) as f64;
                mic_f32[i] = mic_i / 32768.0;
                ref_f32[i] = ref_i / 32768.0;
            }
            off += STEREO_FRAME_BYTES;

            let mic_rms = (mic_sq / FRAME_10MS_SAMPLES as f64).sqrt() as f32;
            let ref_rms = (ref_sq / FRAME_10MS_SAMPLES as f64).sqrt() as f32;

            let _ = self.apm.set_stream_delay_ms(0);
            let _ = self.apm.process_render_f32(&[&ref_f32], &mut [&mut ref_out]);
            let _ = self.apm.process_capture_f32(&[&mic_f32], &mut [&mut clean_f32]);

            let vad_prob = if let Some(ref mut rnn) = self.rnn {
                rnn.process_10ms(&mut clean_f32)
            } else {
                let c_rms = rms_f32_i16(&clean_f32);
                ((c_rms - 12.0) / 40.0).clamp(0.0, 1.0)
            };

            let clean_rms = rms_f32_i16(&clean_f32);
            let peak = clean_f32
                .iter()
                .map(|x| x.abs() * 32768.0)
                .fold(0.0f32, f32::max);

            if self.local_cooldown > 0 {
                self.local_cooldown -= 1;
            }
            if ref_rms > 15.0 {
                self.ref_hangover = 35; // 350 ms reverb tail
                self.playback_frames = self.playback_frames.saturating_add(1);
                self.mic_env = 0.92 * self.mic_env + 0.08 * mic_rms;
                self.clean_env = 0.92 * self.clean_env + 0.08 * clean_rms;
            } else if self.ref_hangover > 0 {
                self.ref_hangover -= 1;
                if self.ref_hangover == 0 {
                    self.playback_frames = 0;
                    self.barge_streak = 0;
                }
            }
            let in_playback = self.ref_hangover > 0;
            if in_playback {
                ref_active_any = true;
            }

            let erle_db = 20.0 * (self.mic_env.max(1.0) / self.clean_env.max(0.5)).log10();
            let aec_converged = erle_db >= 12.0;

            let eff_gain = if in_playback {
                let mut g = if aec_converged { 45.0f32 } else { 6.0f32 };
                if peak > 1.0 {
                    g = g.min(26000.0 / peak);
                }
                g.max(0.5)
            } else {
                if vad_prob >= 0.20 || clean_rms >= 14.0 {
                    self.speech_hangover = 40; // 400 ms hangover preserves soft consonants
                } else {
                    self.speech_hangover = self.speech_hangover.saturating_sub(1);
                }
                let is_voice = self.speech_hangover > 0;
                let (target_rms, eff_max) = if is_voice {
                    (2400.0f32, 100.0f32)
                } else {
                    (80.0f32, 15.0f32)
                };
                let desired = if clean_rms > 1.0 {
                    (target_rms / clean_rms).clamp(0.5, eff_max)
                } else {
                    eff_max
                };
                let prev = self.agc_gain;
                let mut next = if desired < prev {
                    if clean_rms * prev <= 1.3 * target_rms {
                        0.93 * prev + 0.07 * desired
                    } else {
                        0.5 * prev + 0.5 * desired
                    }
                } else if is_voice {
                    0.55 * prev + 0.45 * desired
                } else {
                    0.88 * prev + 0.12 * desired
                };
                if peak > 1.0 {
                    next = next.min((26000.0 / peak).max(0.5));
                }
                self.agc_gain = next;
                next
            };

            let mut out_sq = 0.0f64;
            for &s in &clean_f32 {
                let v = (s * 32768.0 * eff_gain).clamp(-32768.0, 32767.0) as i16;
                out_sq += (v as f64) * (v as f64);
                pcm_mono.extend_from_slice(&v.to_le_bytes());
            }
            let out_rms = (out_sq / FRAME_10MS_SAMPLES as f64).sqrt() as f32;

            if in_playback && self.playback_frames >= 30 && self.local_cooldown == 0 {
                let (min_clean, min_vad, min_streak) = if aec_converged {
                    (40.0f32, 0.80f32, 15u32)
                } else {
                    // During cold-start unconverged AEC3, only interrupt on strong near-field speech.
                    (120.0f32, 0.90f32, 20u32)
                };
                if clean_rms >= min_clean && vad_prob >= min_vad {
                    self.barge_streak = self.barge_streak.saturating_add(1);
                    if self.barge_streak >= min_streak {
                        local_barge = true;
                        self.local_cooldown = 60; // 600 ms
                        self.barge_streak = 0;
                        info!(
                            "local_barge_stats ref={ref_rms:.0} mic={mic_rms:.0} clean={clean_rms:.1} erle={erle_db:.1}dB vad={vad_prob:.2}"
                        );
                    }
                } else {
                    self.barge_streak = self.barge_streak.saturating_sub(1);
                }
            }

            if ref_rms > 15.0 {
                self.log_frames = self.log_frames.wrapping_add(1);
                if self.log_frames == 1 || self.log_frames % 200 == 0 {
                    let erle = 20.0 * (self.mic_env.max(1.0) / self.clean_env.max(0.5)).log10();
                    let delay = self.apm.statistics().delay_ms.unwrap_or(0);
                    info!(
                        "aec3 ref={ref_rms:.0} mic={mic_rms:.0} clean={clean_rms:.1} out={out_rms:.0} erle={erle:.1}dB delay={delay}ms vad={vad_prob:.2}"
                    );
                }
            }
        }

        if off > 0 {
            self.carry.drain(0..off);
        }

        EchoDspOutput {
            pcm_mono,
            ref_active: ref_active_any,
            local_barge,
        }
    }
}

fn rms_f32_i16(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sq: f64 = samples
        .iter()
        .map(|&s| {
            let v = s as f64 * 32768.0;
            v * v
        })
        .sum();
    (sq / samples.len() as f64).sqrt() as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm_rms(bytes: &[u8]) -> f32 {
        let mut sq = 0.0f64;
        let mut n = 0usize;
        for c in bytes.chunks_exact(2) {
            let s = i16::from_le_bytes([c[0], c[1]]) as f64;
            sq += s * s;
            n += 1;
        }
        if n == 0 { 0.0 } else { (sq / n as f64).sqrt() as f32 }
    }

    #[test]
    fn stereo_chunking_handles_arbitrary_splits() {
        let mut dsp = EchoDsp::new(false);
        let one_frame = vec![0u8; STEREO_FRAME_BYTES];
        let o1 = dsp.process_stereo_bytes(&one_frame[..100]);
        assert!(o1.pcm_mono.is_empty());
        let o2 = dsp.process_stereo_bytes(&one_frame[100..]);
        assert_eq!(o2.pcm_mono.len(), FRAME_10MS_SAMPLES * 2);
        assert!(!o2.local_barge);
    }

    #[test]
    fn cancels_pure_correlated_echo_without_false_barge() {
        let mut dsp = EchoDsp::new(false);
        let mut buf = Vec::with_capacity(STEREO_FRAME_BYTES);
        let mut prev_ref = 0.0f32;
        for blk in 0..120usize {
            buf.clear();
            for i in 0..FRAME_10MS_SAMPLES {
                let t = (blk * FRAME_10MS_SAMPLES + i) as f32 / SAMPLE_RATE_HZ as f32;
                let r = (2.0 * std::f32::consts::PI * 440.0 * t).sin() * 8000.0
                    + (2.0 * std::f32::consts::PI * 1000.0 * t).sin() * 4000.0;
                // Simulate 1-sample acoustic delay + 0.35 gain (mic scaled by RAW_DUPLEX_MIC_SCALE)
                let m = prev_ref * 0.35 * RAW_DUPLEX_MIC_SCALE;
                prev_ref = r;
                buf.extend_from_slice(&(m as i16).to_le_bytes());
                buf.extend_from_slice(&(r as i16).to_le_bytes());
            }
            let out = dsp.process_stereo_bytes(&buf);
            assert!(out.ref_active);
            assert!(!out.local_barge, "false barge-in on block {blk}");
        }
        assert!(dsp.clean_env < 0.05 * dsp.mic_env, "clean_env={} mic_env={}", dsp.clean_env, dsp.mic_env);
    }

    #[test]
    fn quiet_room_stays_below_idle_threshold() {
        let mut dsp = EchoDsp::new(true);
        let mut buf = Vec::with_capacity(STEREO_FRAME_BYTES);
        let mut seed: u32 = 0x12345;
        let mut last_rms = 0.0f32;
        for _ in 0..80 {
            buf.clear();
            for _ in 0..FRAME_10MS_SAMPLES {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let n = ((seed >> 16) % 21) as i16 - 10;
                buf.extend_from_slice(&n.to_le_bytes());
                buf.extend_from_slice(&0i16.to_le_bytes());
            }
            let out = dsp.process_stereo_bytes(&buf);
            last_rms = pcm_rms(&out.pcm_mono);
        }
        assert!(last_rms < 150.0, "quiet room rms too high: {last_rms}");
    }

    #[test]
    fn preserves_quiet_speech_without_crushing_gain() {
        let mut dsp = EchoDsp::new(true);
        let mut buf = Vec::with_capacity(STEREO_FRAME_BYTES);
        let mut max_rms = 0.0f32;
        for blk in 0..80usize {
            buf.clear();
            for i in 0..FRAME_10MS_SAMPLES {
                let t = (blk * FRAME_10MS_SAMPLES + i) as f32 / SAMPLE_RATE_HZ as f32;
                let f = 220.0 + 180.0 * (2.0 * std::f32::consts::PI * 3.0 * t).sin();
                let s = (2.0 * std::f32::consts::PI * f * t).sin() * 25.0 * RAW_DUPLEX_MIC_SCALE
                    + (2.0 * std::f32::consts::PI * f * 2.0 * t).sin() * 12.0 * RAW_DUPLEX_MIC_SCALE;
                buf.extend_from_slice(&(s as i16).to_le_bytes());
                buf.extend_from_slice(&0i16.to_le_bytes());
            }
            let out = dsp.process_stereo_bytes(&buf);
            if blk >= 20 {
                max_rms = max_rms.max(pcm_rms(&out.pcm_mono));
            }
        }
        assert!(max_rms >= 800.0, "quiet speech rms crushed: {max_rms}");
    }

    #[test]
    fn unconverged_cold_start_echo_does_not_trigger_local_barge() {
        let mut dsp = EchoDsp::new(true);
        // Simulate cold-start unconverged state with low ERLE (~6 dB) and moderate leaked echo (clean ~60).
        dsp.mic_env = 120.0;
        dsp.clean_env = 60.0;
        let erle_db = 20.0 * (dsp.mic_env.max(1.0) / dsp.clean_env.max(0.5)).log10();
        assert!(erle_db < 12.0, "expected unconverged ERLE, got {erle_db}");

        let mut buf = Vec::with_capacity(STEREO_FRAME_BYTES);
        for blk in 0..50usize {
            buf.clear();
            for i in 0..FRAME_10MS_SAMPLES {
                let t = (blk * FRAME_10MS_SAMPLES + i) as f32 / SAMPLE_RATE_HZ as f32;
                let r = (2.0 * std::f32::consts::PI * 300.0 * t).sin() * 2000.0;
                // Uncorrelated speech-like mic component around 60 RMS (scaled) — below near-field 120 RMS gate.
                let m = (2.0 * std::f32::consts::PI * 220.0 * t).sin() * 85.0 * RAW_DUPLEX_MIC_SCALE;
                buf.extend_from_slice(&(m as i16).to_le_bytes());
                buf.extend_from_slice(&(r as i16).to_le_bytes());
            }
            let out = dsp.process_stereo_bytes(&buf);
            assert!(!out.local_barge, "false cold-start barge-in on block {blk}");
        }
    }
}
