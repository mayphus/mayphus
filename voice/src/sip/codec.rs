//! Pure-Rust ITU-T G.711 (PCMU/PCMA) codecs, RTP v2 framing, and 8kHz<->16kHz/24kHz resamplers.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum G711Codec {
    Pcmu,
    Pcma,
}

impl G711Codec {
    pub(crate) fn payload_type(self) -> u8 {
        match self {
            Self::Pcmu => 0,
            Self::Pcma => 8,
        }
    }

    pub(crate) fn sdp_name(self) -> &'static str {
        match self {
            Self::Pcmu => "PCMU",
            Self::Pcma => "PCMA",
        }
    }

    pub(crate) fn silence_byte(self) -> u8 {
        match self {
            Self::Pcmu => 0xFF,
            Self::Pcma => 0xD5,
        }
    }
}

/// ITU-T G.711 mu-law byte -> signed 16-bit linear PCM.
pub(crate) fn ulaw_to_linear(u_val: u8) -> i16 {
    let u = !u_val;
    let sign = u & 0x80;
    let exponent = (u >> 4) & 0x07;
    let mantissa = u & 0x0F;
    let mut t = ((mantissa as i32) << 3) + 0x84;
    t <<= exponent;
    if sign != 0 {
        (0x84 - t) as i16
    } else {
        (t - 0x84) as i16
    }
}

/// Signed 16-bit linear PCM -> ITU-T G.711 mu-law byte.
pub(crate) fn linear_to_ulaw(sample: i16) -> u8 {
    const BIAS: i32 = 0x84;
    const CLIP: i32 = 32635;

    let mut s = sample as i32;
    let mask = if s < 0 {
        s = -s;
        0x7F
    } else {
        0xFF
    };
    if s > CLIP {
        s = CLIP;
    }
    s += BIAS;

    let mut exponent = 7u8;
    let mut exp_mask = 0x4000;
    while (s & exp_mask) == 0 && exponent > 0 {
        exponent -= 1;
        exp_mask >>= 1;
    }
    let mantissa = ((s >> (exponent + 3)) & 0x0F) as u8;
    ((exponent << 4) | mantissa) ^ mask
}

/// ITU-T G.711 A-law byte -> signed 16-bit linear PCM.
pub(crate) fn alaw_to_linear(a_val: u8) -> i16 {
    let a = a_val ^ 0x55;
    let sign = a & 0x80;
    let exponent = ((a & 0x70) >> 4) as i32;
    let mut t = ((a & 0x0F) as i32) << 4;
    match exponent {
        0 => t += 8,
        1 => t += 0x108,
        _ => {
            t += 0x108;
            t <<= exponent - 1;
        }
    }
    if sign != 0 {
        t as i16
    } else {
        (-t) as i16
    }
}

/// Signed 16-bit linear PCM -> ITU-T G.711 A-law byte.
pub(crate) fn linear_to_alaw(sample: i16) -> u8 {
    const CLIP: i32 = 32635;

    let mut s = sample as i32;
    let mask = if s >= 0 {
        0xD5
    } else {
        s = -s - 1;
        0x55
    };
    if s > CLIP {
        s = CLIP;
    }

    let aval = if s >= 256 {
        let mut exponent = 7u8;
        let mut exp_mask = 0x4000;
        while (s & exp_mask) == 0 && exponent > 1 {
            exponent -= 1;
            exp_mask >>= 1;
        }
        let mantissa = ((s >> (exponent + 3)) & 0x0F) as u8;
        (exponent << 4) | mantissa
    } else {
        (s >> 4) as u8
    };
    aval ^ mask
}

pub(crate) fn decode_g711(codec: G711Codec, payload: &[u8]) -> Vec<i16> {
    match codec {
        G711Codec::Pcmu => payload.iter().copied().map(ulaw_to_linear).collect(),
        G711Codec::Pcma => payload.iter().copied().map(alaw_to_linear).collect(),
    }
}

pub(crate) fn encode_g711(codec: G711Codec, samples: &[i16]) -> Vec<u8> {
    match codec {
        G711Codec::Pcmu => samples.iter().copied().map(linear_to_ulaw).collect(),
        G711Codec::Pcma => samples.iter().copied().map(linear_to_alaw).collect(),
    }
}

/// Upsample 8 kHz mono PCM16 samples to 16 kHz mono S16_LE bytes with linear interpolation
/// kept continuous across chunk boundaries via `prev_sample`.
pub(crate) fn upsample_8k_to_16k_pcm16_le(samples_8k: &[i16], prev_sample: &mut i16) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples_8k.len() * 4);
    for &s in samples_8k {
        let mid = (((*prev_sample as i32) + (s as i32)) / 2) as i16;
        out.extend_from_slice(&mid.to_le_bytes());
        out.extend_from_slice(&s.to_le_bytes());
        *prev_sample = s;
    }
    out
}

/// Downsample mono S16_LE PCM bytes from `src_rate` Hz to 8 kHz mono `i16` samples.
pub(crate) fn downsample_pcm16_le_to_8k(pcm_le: &[u8], src_rate: u32) -> Vec<i16> {
    let n = pcm_le.len() / 2;
    if n == 0 || src_rate == 0 {
        return Vec::new();
    }
    let read_sample = |idx: usize| -> i16 {
        i16::from_le_bytes([pcm_le[idx * 2], pcm_le[idx * 2 + 1]])
    };

    if src_rate == 8000 {
        return (0..n).map(read_sample).collect();
    }
    if src_rate == 16000 {
        let out_len = n / 2;
        let mut out = Vec::with_capacity(out_len);
        for i in 0..out_len {
            let a = read_sample(i * 2) as i32;
            let b = read_sample(i * 2 + 1) as i32;
            out.push(((a + b) / 2) as i16);
        }
        return out;
    }
    if src_rate == 24000 {
        let out_len = n / 3;
        let mut out = Vec::with_capacity(out_len);
        for i in 0..out_len {
            let a = read_sample(i * 3) as i32;
            let b = read_sample(i * 3 + 1) as i32;
            let c = read_sample(i * 3 + 2) as i32;
            out.push(((a + b + c) / 3) as i16);
        }
        return out;
    }

    let out_len = ((n as u64) * 8000 / (src_rate as u64)) as usize;
    if out_len == 0 {
        return Vec::new();
    }
    let ratio = src_rate as f64 / 8000.0;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let i0 = (pos as usize).min(n - 1);
        let i1 = (i0 + 1).min(n - 1);
        let frac = pos - i0 as f64;
        let s0 = read_sample(i0) as f64;
        let s1 = read_sample(i1) as f64;
        let v = (s0 + (s1 - s0) * frac).round().clamp(-32768.0, 32767.0) as i16;
        out.push(v);
    }
    out
}

/// Parse a standard RTP v2 packet and return `(payload_type, payload_bytes)`.
pub(crate) fn parse_rtp_payload(packet: &[u8]) -> Option<(u8, &[u8])> {
    if packet.len() < 12 {
        return None;
    }
    let version = packet[0] >> 6;
    if version != 2 {
        return None;
    }
    let has_padding = (packet[0] & 0x20) != 0;
    let has_ext = (packet[0] & 0x10) != 0;
    let csrc_count = (packet[0] & 0x0F) as usize;
    let pt = packet[1] & 0x7F;

    let mut offset = 12 + csrc_count * 4;
    if packet.len() < offset {
        return None;
    }
    if has_ext {
        if packet.len() < offset + 4 {
            return None;
        }
        let ext_words = u16::from_be_bytes([packet[offset + 2], packet[offset + 3]]) as usize;
        offset += 4 + ext_words * 4;
        if packet.len() < offset {
            return None;
        }
    }
    let mut end = packet.len();
    if has_padding {
        let pad_len = packet[end - 1] as usize;
        if pad_len == 0 || end - offset < pad_len {
            return None;
        }
        end -= pad_len;
    }
    Some((pt, &packet[offset..end]))
}

/// Build a standard 12-byte RTP v2 packet.
pub(crate) fn build_rtp_packet(
    pt: u8,
    seq: u16,
    timestamp: u32,
    ssrc: u32,
    payload: &[u8],
) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(12 + payload.len());
    pkt.push(0x80); // V=2, P=0, X=0, CC=0
    pkt.push(pt & 0x7F);
    pkt.extend_from_slice(&seq.to_be_bytes());
    pkt.extend_from_slice(&timestamp.to_be_bytes());
    pkt.extend_from_slice(&ssrc.to_be_bytes());
    pkt.extend_from_slice(payload);
    pkt
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g711_roundtrip_accuracy() {
        let test_samples = [0i16, 128, -128, 1024, -1024, 8192, -8192, 24000, -24000];
        for &s in &test_samples {
            let u = linear_to_ulaw(s);
            let s_u = ulaw_to_linear(u);
            let tol = (s.abs() / 16).max(64);
            assert!(
                (s_u as i32 - s as i32).abs() <= tol as i32,
                "ulaw mismatch: in={s} out={s_u} tol={tol}"
            );

            let a = linear_to_alaw(s);
            let s_a = alaw_to_linear(a);
            assert!(
                (s_a as i32 - s as i32).abs() <= tol as i32,
                "alaw mismatch: in={s} out={s_a} tol={tol}"
            );
        }
        assert_eq!(ulaw_to_linear(G711Codec::Pcmu.silence_byte()), 0);
        assert!(alaw_to_linear(G711Codec::Pcma.silence_byte()).abs() <= 16);
    }

    #[test]
    fn resamplers_preserve_dc_and_continuity() {
        let mut prev = 0i16;
        let up1 = upsample_8k_to_16k_pcm16_le(&[1000, 2000], &mut prev);
        assert_eq!(up1.len(), 8);
        let s = |b: &[u8], i: usize| i16::from_le_bytes([b[i * 2], b[i * 2 + 1]]);
        assert_eq!([s(&up1, 0), s(&up1, 1), s(&up1, 2), s(&up1, 3)], [500, 1000, 1500, 2000]);

        let up2 = upsample_8k_to_16k_pcm16_le(&[4000], &mut prev);
        assert_eq!([s(&up2, 0), s(&up2, 1)], [3000, 4000]);

        let mut pcm24 = Vec::new();
        for _ in 0..6 {
            pcm24.extend_from_slice(&1234i16.to_le_bytes());
        }
        assert_eq!(downsample_pcm16_le_to_8k(&pcm24, 24000), vec![1234, 1234]);

        let mut pcm16 = Vec::new();
        for _ in 0..4 {
            pcm16.extend_from_slice(&(-500i16).to_le_bytes());
        }
        assert_eq!(downsample_pcm16_le_to_8k(&pcm16, 16000), vec![-500, -500]);
    }

    #[test]
    fn rtp_build_and_parse_roundtrip() {
        let payload = [0xAAu8, 0xBB, 0xCC, 0xDD];
        let pkt = build_rtp_packet(0, 42, 1600, 0x1234_5678, &payload);
        assert_eq!(pkt.len(), 16);
        assert_eq!(parse_rtp_payload(&pkt), Some((0, &payload[..])));

        // With 1 CSRC and 2 bytes padding.
        let mut ext_pkt = vec![0xA1, 0x08, 0, 1, 0, 0, 0, 1, 0, 0, 0, 2];
        ext_pkt.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]); // CSRC
        ext_pkt.extend_from_slice(&[0x11, 0x22, 0x33]); // payload
        ext_pkt.extend_from_slice(&[0x00, 0x02]); // 2-byte padding
        assert_eq!(parse_rtp_payload(&ext_pkt), Some((8, &[0x11, 0x22, 0x33][..])));

        // Invalid version / short packets rejected.
        assert_eq!(parse_rtp_payload(&[0x80; 4]), None);
        let mut bad_ver = pkt.clone();
        bad_ver[0] = 0x40;
        assert_eq!(parse_rtp_payload(&bad_ver), None);
    }
}
