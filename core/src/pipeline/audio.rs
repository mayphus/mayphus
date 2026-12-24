pub const MIC_SAMPLE_RATE: u32 = 16_000;
pub const SPK_SAMPLE_RATE: u32 = 24_000;
pub const FRAME_SAMPLES_20MS: usize = 320;
pub const MAX_UTTERANCE_SAMPLES: usize = (MIC_SAMPLE_RATE as usize) * 10; // 10 s = 320 KB PCM16

/// Append a standard 44-byte RIFF/WAVE PCM16 header to `buf`.
pub fn write_pcm16_wav_header(buf: &mut Vec<u8>, data_bytes: u32, sample_rate: u32, channels: u16) {
    let byte_rate = sample_rate * (channels as u32) * 2;
    let block_align = channels * 2;
    let riff_size = 36u32.saturating_add(data_bytes);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&riff_size.to_le_bytes());
    buf.extend_from_slice(b"WAVEfmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&channels.to_le_bytes());
    buf.extend_from_slice(&sample_rate.to_le_bytes());
    buf.extend_from_slice(&byte_rate.to_le_bytes());
    buf.extend_from_slice(&block_align.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());
}

/// Encode raw little-endian PCM16 bytes into a standard 44-byte RIFF/WAVE payload.
pub fn encode_pcm16_wav(pcm: &[u8], sample_rate: u32, channels: u16) -> Vec<u8> {
    let mut wav = Vec::with_capacity(44 + pcm.len());
    write_pcm16_wav_header(&mut wav, pcm.len() as u32, sample_rate, channels);
    wav.extend_from_slice(pcm);
    wav
}

/// Encode mono 16-bit PCM @ 16 kHz into a standard 44-byte RIFF/WAVE payload.
pub fn encode_wav_16k_mono(pcm: &[i16]) -> Vec<u8> {
    let data_bytes = (pcm.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + pcm.len() * 2);
    write_pcm16_wav_header(&mut out, data_bytes, MIC_SAMPLE_RATE, 1);
    for &s in pcm {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// Strip the leading 44-byte RIFF/WAVE header emitted on chunk 1 of DashScope `qwen3-tts-flash` SSE.
pub fn strip_wav_header_if_present(chunk: &[u8]) -> &[u8] {
    if chunk.len() >= 44 && &chunk[0..4] == b"RIFF" && &chunk[8..12] == b"WAVE" {
        &chunk[44..]
    } else {
        chunk
    }
}

/// Convert little-endian PCM16 bytes into `i16` samples, carrying over an odd trailing byte if any.
pub fn decode_pcm16_le(bytes: &[u8], carry: &mut Option<u8>, out: &mut Vec<i16>) {
    let mut i = 0;
    if let Some(prev) = carry.take() {
        if let Some(&first) = bytes.first() {
            out.push(i16::from_le_bytes([prev, first]));
            i = 1;
        } else {
            *carry = Some(prev);
            return;
        }
    }
    while i + 1 < bytes.len() {
        out.push(i16::from_le_bytes([bytes[i], bytes[i + 1]]));
        i += 2;
    }
    if i < bytes.len() {
        *carry = Some(bytes[i]);
    }
}

pub fn frame_rms(frame: &[i16]) -> u32 {
    if frame.is_empty() {
        return 0;
    }
    let sum: u64 = frame.iter().map(|&s| (s as i64 * s as i64) as u64).sum();
    ((sum / frame.len() as u64) as f64).sqrt() as u32
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VadState {
    Continue,
    SpeechEnded,
    NoSpeechTimeout,
    MaxLengthReached,
}

/// Lightweight energy VAD for 20 ms frames (320 samples @ 16 kHz).
#[derive(Debug, Clone)]
pub struct VadTracker {
    pub rms_threshold: u32,
    pub onset_frames_required: u32,
    pub silence_hangover_frames: u32,
    pub no_speech_timeout_frames: u32,
    pub max_frames: u32,
    total_frames: u32,
    consecutive_loud: u32,
    consecutive_silent: u32,
    speech_started: bool,
}

impl Default for VadTracker {
    fn default() -> Self {
        Self {
            rms_threshold: 450,
            onset_frames_required: 3,
            silence_hangover_frames: 25,
            no_speech_timeout_frames: 200,
            max_frames: 500,
            total_frames: 0,
            consecutive_loud: 0,
            consecutive_silent: 0,
            speech_started: false,
        }
    }
}

impl VadTracker {
    #[cfg(test)]
    pub(super) fn with_silence_hangover(mut self, frames: u32) -> Self {
        self.silence_hangover_frames = frames;
        self
    }

    pub fn speech_started(&self) -> bool {
        self.speech_started
    }

    pub fn push_frame(&mut self, frame: &[i16]) -> VadState {
        self.total_frames += 1;
        let rms = frame_rms(frame);
        if rms >= self.rms_threshold {
            self.consecutive_loud += 1;
            self.consecutive_silent = 0;
            if !self.speech_started && self.consecutive_loud >= self.onset_frames_required {
                self.speech_started = true;
            }
        } else {
            self.consecutive_loud = 0;
            self.consecutive_silent += 1;
        }

        if self.total_frames >= self.max_frames {
            return VadState::MaxLengthReached;
        }
        if self.speech_started {
            if self.consecutive_silent >= self.silence_hangover_frames {
                return VadState::SpeechEnded;
            }
        } else if self.total_frames >= self.no_speech_timeout_frames {
            return VadState::NoSpeechTimeout;
        }
        VadState::Continue
    }
}
