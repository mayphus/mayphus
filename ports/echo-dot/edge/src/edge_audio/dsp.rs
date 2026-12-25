pub(super) fn echo_guard_duration() -> std::time::Duration {
    if let Ok(raw) = std::env::var("MAYPHUS_ECHO_GUARD_MS") {
        if let Ok(ms) = raw.trim().parse::<u64>() {
            return std::time::Duration::from_millis(ms);
        }
    }
    let has_ring = std::env::var("MAYPHUS_LED_RING_PATH")
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    std::time::Duration::from_millis(if has_ring { 700 } else { 0 })
}

pub(super) fn pcm16_rms(bytes: &[u8]) -> u32 {
    let mut sum_sq: u64 = 0;
    let mut count: u64 = 0;
    for chunk in bytes.chunks_exact(2) {
        let s = i16::from_le_bytes([chunk[0], chunk[1]]) as i64;
        sum_sq += (s * s) as u64;
        count += 1;
    }
    if count == 0 {
        return 0;
    }
    ((sum_sq / count) as f64).sqrt() as u32
}

pub(super) fn is_speech_rms(rms: u32, noise_floor: &mut f32) -> bool {
    let r = rms as f32;
    if r < *noise_floor {
        *noise_floor = *noise_floor * 0.90 + r * 0.10;
    } else {
        *noise_floor = (*noise_floor * 0.998 + r * 0.002).min(1500.0);
    }
    r >= (*noise_floor * 2.6).max(900.0)
}

pub(super) fn parse_barge_in_line(line: &str) -> Option<String> {
    let rest = line.trim_start().strip_prefix("BARGE_IN")?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let kind = rest.split_whitespace().next().unwrap_or("voice");
    Some(kind.to_string())
}

pub(super) fn should_drop_tts_during_local_barge(
    now: tokio::time::Instant,
    local_barge_until: Option<tokio::time::Instant>,
) -> bool {
    local_barge_until.map(|until| now < until).unwrap_or(false)
}

pub(super) fn should_barge_in_on_post_turn_transcript(
    text: &str,
    speaking: bool,
    now: tokio::time::Instant,
    playback_end_at: tokio::time::Instant,
    tts_started_at: tokio::time::Instant,
    tts_ended_at: Option<tokio::time::Instant>,
) -> bool {
    if speaking || now >= playback_end_at {
        return false;
    }
    if now.saturating_duration_since(tts_started_at) < std::time::Duration::from_millis(800) {
        return false;
    }
    let Some(ended_at) = tts_ended_at else {
        return false;
    };
    if now.saturating_duration_since(ended_at) < std::time::Duration::from_millis(150) {
        return false;
    }
    text.chars().filter(|c| c.is_alphanumeric()).count() >= 2
}

pub(super) fn tts_pcm_duration(bytes_len: usize) -> std::time::Duration {
    // 24 kHz S16_LE mono = 48,000 bytes/sec
    std::time::Duration::from_micros((bytes_len as u64).saturating_mul(1_000_000) / 48_000)
}

pub(super) fn voice_idle_timeout(has_wake: bool) -> Option<std::time::Duration> {
    if let Ok(raw) = std::env::var("MAYPHUS_VOICE_IDLE_SECS") {
        if let Ok(secs) = raw.trim().parse::<u64>() {
            return if secs == 0 { None } else { Some(std::time::Duration::from_secs(secs)) };
        }
    }
    if has_wake {
        Some(std::time::Duration::from_secs(20))
    } else {
        None
    }
}
