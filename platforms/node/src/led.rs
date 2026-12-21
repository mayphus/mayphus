use std::sync::{Arc, Mutex, OnceLock};

static LED_RING_PATH: OnceLock<Option<String>> = OnceLock::new();
static LED_PATH: OnceLock<Option<String>> = OnceLock::new();
static DOA_LED_OFFSET: OnceLock<usize> = OnceLock::new();
static LED_NOTIFY: OnceLock<Arc<tokio::sync::Notify>> = OnceLock::new();

fn led_ring_path() -> Option<&'static str> {
    LED_RING_PATH
        .get_or_init(|| {
            std::env::var("MAYPHUS_LED_RING_PATH")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .as_deref()
}

fn led_path() -> Option<&'static str> {
    LED_PATH
        .get_or_init(|| {
            std::env::var("MAYPHUS_LED_PATH")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .as_deref()
}

fn led_notify() -> &'static Arc<tokio::sync::Notify> {
    LED_NOTIFY.get_or_init(|| Arc::new(tokio::sync::Notify::new()))
}

pub fn led_ring_volume_frame(vol: u8) -> String {
    let clamped = vol.min(100) as usize;
    let lit = if clamped == 0 { 0 } else { (clamped * 12).div_ceil(100) };
    let mut s = String::with_capacity(72);
    for i in 0..12 {
        if i < lit {
            s.push_str("225566");
        } else {
            s.push_str("000000");
        }
    }
    s
}

pub fn led_ring_frame(state: &str) -> String {
    match state {
        "idle" => "000000".repeat(12),
        "connecting" | "thinking" => "001824000000".repeat(6),
        "listening" => "005577".repeat(12),
        "speaking" => "335577".repeat(12),
        "muted" => "440000".repeat(12),
        "error" => "880000".repeat(12),
        _ => "181818".repeat(12),
    }
}

pub fn parse_doa_beam(line: &str) -> Option<u8> {
    let trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix("DOA ") {
        let b = rest.split_ascii_whitespace().next()?.parse::<u8>().ok()?;
        return if b <= 5 { Some(b) } else { None };
    }
    for tok in trimmed.split_ascii_whitespace() {
        if let Some(val) = tok.strip_prefix("beam=") {
            if let Ok(b) = val.parse::<u8>() {
                return if b <= 5 { Some(b) } else { None };
            }
        }
    }
    None
}

fn doa_led_center(beam: u8) -> usize {
    let offset = *DOA_LED_OFFSET.get_or_init(|| {
        std::env::var("MAYPHUS_DOA_LED_OFFSET")
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or(11)
    });
    (offset + (beam as usize) * 2) % 12
}

pub fn led_ring_animated_frame(state: &str, tick: usize, doa_beam: Option<u8>) -> Option<String> {
    match state {
        "connecting" | "thinking" => {
            let head = tick % 12;
            let mut s = String::with_capacity(72);
            for i in 0..12 {
                let dist = (head + 12 - i) % 12;
                let col = match dist {
                    0 => "006688",
                    1 => "003044",
                    2 => "001018",
                    _ => "000000",
                };
                s.push_str(col);
            }
            Some(s)
        }
        "listening" => {
            if let Some(beam) = doa_beam.filter(|&b| b <= 5) {
                let phase = tick % 24;
                let level = if phase < 12 { phase } else { 24 - phase };
                let g = 0x14u32 + (0x24 - 0x14) * (level as u32) / 12;
                let b = 0x24u32 + (0x38 - 0x24) * (level as u32) / 12;
                let base = format!("00{g:02x}{b:02x}");
                let center = doa_led_center(beam);
                let left = (center + 11) % 12;
                let right = (center + 1) % 12;
                let mut s = String::with_capacity(72);
                for i in 0..12 {
                    if i == center {
                        s.push_str("0099cc");
                    } else if i == left || i == right {
                        s.push_str("004c66");
                    } else {
                        s.push_str(&base);
                    }
                }
                Some(s)
            } else {
                let phase = tick % 24;
                let level = if phase < 12 { phase } else { 24 - phase }; // 0..12
                let g = 0x30u32 + (0x66 - 0x30) * (level as u32) / 12;
                let b = 0x44u32 + (0x88 - 0x44) * (level as u32) / 12;
                let col = format!("00{g:02x}{b:02x}");
                Some(col.repeat(12))
            }
        }
        "speaking" => {
            let phase = tick % 14;
            let level = if phase < 7 { phase } else { 14 - phase }; // 0..7
            let r = 0x18u32 + (0x38 - 0x18) * (level as u32) / 7;
            let g = 0x38u32 + (0x68 - 0x38) * (level as u32) / 7;
            let b = 0x66u32 + (0x99 - 0x66) * (level as u32) / 7;
            let base = format!("{r:02x}{g:02x}{b:02x}");
            if let Some(beam) = doa_beam.filter(|&b| b <= 5) {
                let center = doa_led_center(beam);
                let mut s = String::with_capacity(72);
                for i in 0..12 {
                    if i == center {
                        s.push_str("4488cc");
                    } else {
                        s.push_str(&base);
                    }
                }
                Some(s)
            } else {
                Some(base.repeat(12))
            }
        }
        _ => None,
    }
}

pub fn spawn_led_animator(
    current_led: Arc<Mutex<String>>,
    overlay_until: Arc<Mutex<Option<tokio::time::Instant>>>,
    doa_beam: Arc<Mutex<Option<u8>>>,
) {
    if led_ring_path().is_none() {
        return;
    }
    let notify = led_notify().clone();
    tokio::spawn(async move {
        let mut tick: usize = 0;
        let mut interval = tokio::time::interval(std::time::Duration::from_millis(85));
        loop {
            let st = current_led
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|_| "idle".into());
            let beam = doa_beam.lock().ok().and_then(|g| *g);
            if led_ring_animated_frame(&st, tick, beam).is_none() {
                notify.notified().await;
                continue;
            }
            interval.tick().await;
            let in_overlay = overlay_until
                .lock()
                .ok()
                .and_then(|g| *g)
                .map(|until| tokio::time::Instant::now() < until)
                .unwrap_or(false);
            if in_overlay {
                continue;
            }
            let st = current_led
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|_| "idle".into());
            let beam = doa_beam.lock().ok().and_then(|g| *g);
            if let Some(frame) = led_ring_animated_frame(&st, tick, beam) {
                write_led_ring_frame(&frame);
                tick = tick.wrapping_add(1);
            }
        }
    });
}

pub fn write_led_ring_frame(frame: &str) {
    let Some(dir) = led_ring_path() else { return };
    let _ = std::fs::write(std::path::Path::new(dir).join("frame"), frame);
}

pub fn init_led() {
    if let Some(dir) = led_ring_path() {
        let base = std::path::Path::new(dir);
        let _ = std::fs::write(base.join("boot_animation"), "0");
        let _ = std::fs::write(base.join("led_current"), "2");
        let _ = std::fs::write(base.join("frame"), led_ring_frame("idle"));
        return;
    }
    set_led("idle");
}

pub fn set_led(state: &str) {
    if let Some(dir) = led_ring_path() {
        let _ = std::fs::write(std::path::Path::new(dir).join("frame"), led_ring_frame(state));
        return;
    }
    let Some(dir) = led_path() else { return };
    let val = match state {
        "idle" => "0",
        "listening" | "speaking" => "255",
        _ => "64",
    };
    let _ = std::fs::write(std::path::Path::new(dir).join("brightness"), val);
}

pub fn update_led_state(current_led: &Arc<Mutex<String>>, state: &str) {
    if let Ok(mut g) = current_led.lock() {
        *g = state.to_string();
    }
    set_led(state);
    led_notify().notify_one();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn led_ring_frames_have_expected_length_and_colors() {
        let idle = led_ring_frame("idle");
        assert_eq!(idle.len(), 72);
        assert!(idle.bytes().all(|b| b == b'0'));

        let listening = led_ring_frame("listening");
        assert_eq!(listening.len(), 72);
        assert!(listening.starts_with("005577"));

        let connecting = led_ring_frame("connecting");
        assert_eq!(connecting.len(), 72);
        assert!(connecting.starts_with("001824000000"));
    }

    #[test]
    fn led_ring_volume_frame_scales_from_0_to_100() {
        let v0 = led_ring_volume_frame(0);
        assert_eq!(v0.len(), 72);
        assert!(v0.bytes().all(|b| b == b'0'));

        let v50 = led_ring_volume_frame(50);
        assert_eq!(v50.len(), 72);
        assert_eq!(v50.matches("225566").count(), 6);
        assert_eq!(v50.matches("000000").count(), 6);

        let v100 = led_ring_volume_frame(100);
        assert_eq!(v100.len(), 72);
        assert_eq!(v100.matches("225566").count(), 12);
    }

    #[test]
    fn led_ring_animations_stay_dark_on_idle_and_vary_when_active() {
        assert_eq!(led_ring_animated_frame("idle", 0, None), None);
        assert_eq!(led_ring_animated_frame("idle", 0, Some(2)), None);
        assert_eq!(led_ring_animated_frame("muted", 3, None), None);
        assert_eq!(led_ring_animated_frame("error", 5, None), None);

        for state in ["connecting", "thinking", "listening", "speaking"] {
            let f0 = led_ring_animated_frame(state, 0, None).expect("active frame");
            let f3 = led_ring_animated_frame(state, 3, None).expect("active frame");
            assert_eq!(f0.len(), 72);
            assert_eq!(f3.len(), 72);
            assert_ne!(f0, f3, "state {state} should animate over ticks");
            assert!(f0.bytes().all(|b| b.is_ascii_hexdigit()));
        }

        assert_eq!(parse_doa_beam("WAKE 215 beam=2 deg=90"), Some(2));
        assert_eq!(parse_doa_beam("WAKE 199 beam=6 deg=-1"), None);
        assert_eq!(parse_doa_beam("WAKE 199"), None);
        assert_eq!(parse_doa_beam("DOA 0 330"), Some(0));
        assert_eq!(parse_doa_beam("DOA 5 270"), Some(5));
        assert_eq!(parse_doa_beam("DOA 6 0"), None);

        for beam in 0..=5u8 {
            let frame = led_ring_animated_frame("listening", 0, Some(beam)).expect("doa frame");
            assert_eq!(frame.len(), 72);
            let center = (11 + (beam as usize) * 2) % 12;
            assert_eq!(&frame[center * 6..center * 6 + 6], "0099cc");
        }
    }
}
