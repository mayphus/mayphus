use crate::led::{
    init_led, led_ring_volume_frame, parse_doa_beam, set_led, spawn_led_animator, update_led_state,
    write_led_ring_frame,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    process::Stdio,
    sync::{
        atomic::{AtomicU8, Ordering},
        Arc, Mutex, OnceLock,
    },
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, Message},
};
use tracing::{info, warn};

fn split_cmd_line(cmd: &str) -> Vec<String> {
    cmd.split_ascii_whitespace().map(String::from).collect()
}

fn spawn_cmd_line(cmd: &str, stdout_piped: bool, stdin_piped: bool) -> Option<tokio::process::Child> {
    spawn_cmd_line_ex(cmd, stdout_piped, stdin_piped, false)
}

fn spawn_cmd_line_ex(
    cmd: &str,
    stdout_piped: bool,
    stdin_piped: bool,
    stderr_piped: bool,
) -> Option<tokio::process::Child> {
    let parts = split_cmd_line(cmd);
    let (prog, args) = parts.split_first()?;
    let mut c = Command::new(prog);
    c.args(args);
    if stdout_piped {
        c.stdout(Stdio::piped());
    }
    if stdin_piped {
        c.stdin(Stdio::piped());
    }
    if stderr_piped {
        c.stderr(Stdio::piped());
    }
    c.spawn().ok()
}

fn is_privacy_muted() -> bool {
    let Ok(path) = std::env::var("MAYPHUS_PRIVACY_PATH") else { return false };
    let path = path.trim();
    if path.is_empty() {
        return false;
    }
    std::fs::read_to_string(path)
        .map(|s| s.trim() == "1")
        .unwrap_or(false)
}

struct WakeHandoff {
    child: tokio::process::Child,
    stderr_lines: tokio::io::Lines<BufReader<tokio::process::ChildStderr>>,
}

enum EdgeTrigger {
    ToggleButton,
    WakeWord {
        beam: Option<u8>,
        handoff_stderr: Option<tokio::io::Lines<BufReader<tokio::process::ChildStderr>>>,
    },
    WakeExited(u64),
    RestartWake(u64),
    MuteChanged(bool),
    SessionEnded,
}

#[derive(Debug)]
enum SessionCmd {
    ActionPressed,
    ForceStop,
}

fn read_volume_file(path: &str, fallback: u8) -> u8 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse::<u8>().ok())
        .map(|v| v.clamp(5, 100))
        .unwrap_or(fallback)
}

static EARCON_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

fn earcon_lock() -> &'static tokio::sync::Mutex<()> {
    EARCON_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn earcon_args(kind: &str, vol: Option<u8>) -> Vec<String> {
    let mut args = vec!["earcon".to_string(), kind.to_string()];
    if let Some(v) = vol {
        args.push(v.to_string());
    }
    args
}

async fn play_earcon(kind: &str, vol: Option<u8>, skip_if_busy: bool) {
    let Ok(bin) = std::env::var("MAYPHUS_AUDIO_BIN") else { return };
    let bin = bin.trim().to_string();
    if bin.is_empty() {
        return;
    }
    let _guard = if skip_if_busy {
        match earcon_lock().try_lock() {
            Ok(g) => g,
            Err(_) => return,
        }
    } else {
        earcon_lock().lock().await
    };
    let _ = tokio::time::timeout(
        std::time::Duration::from_millis(2000),
        Command::new(&bin)
            .args(earcon_args(kind, vol))
            .status(),
    )
    .await;
}

#[cfg(unix)]
fn send_sigterm(child: &tokio::process::Child) {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    if let Some(pid) = child.id() {
        unsafe {
            let _ = kill(pid as i32, 15);
        }
    }
}

#[cfg(not(unix))]
fn send_sigterm(_child: &tokio::process::Child) {}

async fn mute_speaker_amp() {
    let Ok(bin) = std::env::var("MAYPHUS_AUDIO_BIN") else { return };
    let bin = bin.trim().to_string();
    if bin.is_empty() {
        return;
    }
    let _guard = earcon_lock().lock().await;
    let _ = tokio::time::timeout(
        std::time::Duration::from_millis(1500),
        Command::new(&bin).arg("mute").status(),
    )
    .await;
}

async fn stop_wake_child(child: &mut Option<tokio::process::Child>) {
    if let Some(mut c) = child.take() {
        let _ = c.kill().await;
        let _ = tokio::time::timeout(std::time::Duration::from_millis(500), c.wait()).await;
    }
}

fn is_wake_capture_cmd(cmd: &str) -> bool {
    split_cmd_line(cmd).get(1).map(|s| s.as_str()) == Some("wake-capture")
}

async fn spawn_wake_watcher(
    wake_cmd: &str,
    tx: tokio::sync::mpsc::UnboundedSender<EdgeTrigger>,
    wake_gen: u64,
) -> Option<tokio::process::Child> {
    if is_wake_capture_cmd(wake_cmd) {
        let mut child = spawn_cmd_line_ex(wake_cmd, true, false, true)?;
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                let mut woke = false;
                while let Ok(Some(line)) = lines.next_line().await {
                    if line.trim_start().starts_with("WAKE") {
                        info!("wake word detected: {}", line.trim());
                        woke = true;
                        let _ = tx.send(EdgeTrigger::WakeWord {
                            beam: parse_doa_beam(&line),
                            handoff_stderr: Some(lines),
                        });
                        break;
                    }
                    eprintln!("{line}");
                }
                if !woke {
                    let _ = tx.send(EdgeTrigger::WakeExited(wake_gen));
                }
            });
        }
        return Some(child);
    }
    let mut child = spawn_cmd_line(wake_cmd, true, false)?;
    if let Some(stdout) = child.stdout.take() {
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            let mut woke = false;
            while let Ok(Some(line)) = lines.next_line().await {
                if line.trim_start().starts_with("WAKE") {
                    info!("wake word detected: {}", line.trim());
                    woke = true;
                    let _ = tx.send(EdgeTrigger::WakeWord {
                        beam: parse_doa_beam(&line),
                        handoff_stderr: None,
                    });
                    break;
                }
            }
            if !woke {
                let _ = tx.send(EdgeTrigger::WakeExited(wake_gen));
            }
        });
    }
    Some(child)
}

fn spawn_volume_watcher(
    current_led: Arc<Mutex<String>>,
    overlay_seq: Arc<AtomicU8>,
    overlay_until: Arc<Mutex<Option<tokio::time::Instant>>>,
) {
    let vol_evdev = std::env::var("MAYPHUS_VOL_EVDEV_PATH").unwrap_or_default();
    if vol_evdev.trim().is_empty() {
        return;
    }
    let vol_file = std::env::var("MAYPHUS_VOLUME_FILE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/data/local/mayphus/volume".into());

    tokio::spawn(async move {
        let Ok(mut file) = tokio::fs::File::open(vol_evdev.trim()).await else {
            warn!("failed to open volume evdev {vol_evdev}");
            return;
        };
        let ev_size = if cfg!(target_pointer_width = "32") { 16 } else { 24 };
        let mut buf = vec![0u8; ev_size];
        info!("watching volume evdev {vol_evdev} -> {vol_file}");
        loop {
            if file.read_exact(&mut buf).await.is_err() {
                break;
            }
            let off = ev_size - 8;
            let ev_type = u16::from_le_bytes([buf[off], buf[off + 1]]);
            let ev_code = u16::from_le_bytes([buf[off + 2], buf[off + 3]]);
            let ev_val = i32::from_le_bytes([buf[off + 4], buf[off + 5], buf[off + 6], buf[off + 7]]);
            if ev_type != 1 || ev_val != 1 {
                continue;
            }
            let cur = read_volume_file(&vol_file, 70);
            let next = match ev_code {
                115 => {
                    if cur < 20 {
                        cur.saturating_add(5).min(20)
                    } else {
                        cur.saturating_add(10).min(100)
                    }
                }
                114 => {
                    if cur <= 20 {
                        cur.saturating_sub(5).max(5)
                    } else {
                        cur.saturating_sub(10).max(20)
                    }
                }
                _ => continue,
            };
            let _ = std::fs::write(&vol_file, format!("{next}\n"));
            info!("volume set to {next}%");
            if let Ok(mut g) = overlay_until.lock() {
                *g = Some(tokio::time::Instant::now() + std::time::Duration::from_millis(1200));
            }
            write_led_ring_frame(&led_ring_volume_frame(next));
            tokio::spawn(async move {
                play_earcon("volume", Some(next), true).await;
            });
            let seq = overlay_seq.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
            let led_clone = current_led.clone();
            let seq_clone = overlay_seq.clone();
            let until_clone = overlay_until.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
                if seq_clone.load(Ordering::SeqCst) == seq {
                    if let Ok(mut g) = until_clone.lock() {
                        *g = None;
                    }
                    let st = led_clone.lock().map(|g| g.clone()).unwrap_or_else(|_| "idle".into());
                    set_led(&st);
                }
            });
        }
    });
}

pub(crate) async fn watch_edge_io(listen_addr: &str) {
    init_led();
    let current_led = Arc::new(Mutex::new("idle".to_string()));
    let overlay_seq = Arc::new(AtomicU8::new(0));
    let overlay_until = Arc::new(Mutex::new(None));
    let doa_beam = Arc::new(Mutex::new(None));
    spawn_led_animator(current_led.clone(), overlay_until.clone(), doa_beam.clone());
    spawn_volume_watcher(current_led.clone(), overlay_seq, overlay_until);

    let port = listen_addr.rsplit(':').next().unwrap_or("9123");
    let ws_url = std::env::var("MAYPHUS_VOICE_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("ws://127.0.0.1:{port}/voice/stream"));
    let evdev_path = std::env::var("MAYPHUS_EVDEV_PATH").unwrap_or_default();
    let wake_cmd = std::env::var("MAYPHUS_WAKE_CMD")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if evdev_path.trim().is_empty() && wake_cmd.is_none() {
        info!("mayphus edge I/O active (no evdev/wake configured; voice endpoint at {ws_url})");
        return;
    }

    let (trig_tx, mut trig_rx) = tokio::sync::mpsc::unbounded_channel::<EdgeTrigger>();

    if !evdev_path.trim().is_empty() {
        let key_filter: Option<u16> = std::env::var("MAYPHUS_EVDEV_KEY_CODE")
            .ok()
            .and_then(|s| s.trim().parse::<u16>().ok());
        let tx_ev = trig_tx.clone();
        let ev_path = evdev_path.trim().to_string();
        tokio::spawn(async move {
            let Ok(mut file) = tokio::fs::File::open(&ev_path).await else {
                warn!("failed to open evdev {ev_path}");
                return;
            };
            let ev_size = if cfg!(target_pointer_width = "32") { 16 } else { 24 };
            let mut buf = vec![0u8; ev_size];
            info!("watching evdev {ev_path} (key_filter={key_filter:?}) for voice/mute");
            loop {
                if file.read_exact(&mut buf).await.is_err() {
                    break;
                }
                let off = ev_size - 8;
                let ev_type = u16::from_le_bytes([buf[off], buf[off + 1]]);
                let ev_code = u16::from_le_bytes([buf[off + 2], buf[off + 3]]);
                let ev_val = i32::from_le_bytes([buf[off + 4], buf[off + 5], buf[off + 6], buf[off + 7]]);
                if ev_type != 1 || ev_val != 1 {
                    continue;
                }
                if ev_code == 113 {
                    // KEY_MUTE: wait briefly for amz_privacy/state latch to update
                    let tx_m = tx_ev.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                        let _ = tx_m.send(EdgeTrigger::MuteChanged(is_privacy_muted()));
                    });
                    continue;
                }
                if let Some(expected) = key_filter {
                    if ev_code != expected {
                        continue;
                    }
                }
                let _ = tx_ev.send(EdgeTrigger::ToggleButton);
            }
        });
    }

    let mut active = false;
    let mut stop_tx: Option<tokio::sync::mpsc::UnboundedSender<SessionCmd>> = None;
    let mut wake_child: Option<tokio::process::Child> = None;
    let mut wake_gen: u64 = 0;

    if is_privacy_muted() {
        update_led_state(&current_led, "muted");
    } else if let Some(cmd) = wake_cmd.as_deref() {
        info!("starting local wake word listener: {cmd}");
        wake_gen = wake_gen.wrapping_add(1);
        wake_child = spawn_wake_watcher(cmd, trig_tx.clone(), wake_gen).await;
    }

    while let Some(ev) = trig_rx.recv().await {
        match ev {
            EdgeTrigger::MuteChanged(is_muted) => {
                if is_muted {
                    let was_active = active;
                    wake_gen = wake_gen.wrapping_add(1);
                    if let Some(tx) = stop_tx.take() {
                        let _ = tx.send(SessionCmd::ForceStop);
                    }
                    stop_wake_child(&mut wake_child).await;
                    update_led_state(&current_led, "muted");
                    tokio::spawn(async move {
                        if was_active {
                            tokio::time::sleep(std::time::Duration::from_millis(180)).await;
                        }
                        play_earcon("mute_on", None, false).await;
                    });
                } else if !active {
                    update_led_state(&current_led, "idle");
                    tokio::spawn(async move {
                        play_earcon("mute_off", None, false).await;
                    });
                    if let Some(cmd) = wake_cmd.as_deref() {
                        stop_wake_child(&mut wake_child).await;
                        wake_gen = wake_gen.wrapping_add(1);
                        wake_child = spawn_wake_watcher(cmd, trig_tx.clone(), wake_gen).await;
                    }
                }
            }
            EdgeTrigger::WakeExited(gen) => {
                if gen == wake_gen && !active && !is_privacy_muted() {
                    if let Some(mut c) = wake_child.take() {
                        let _ = tokio::time::timeout(
                            std::time::Duration::from_millis(500),
                            c.wait(),
                        )
                        .await;
                    }
                    warn!("wake word listener exited unexpectedly; restarting in 2s");
                    let tx_restart = trig_tx.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                        let _ = tx_restart.send(EdgeTrigger::RestartWake(gen));
                    });
                }
            }
            EdgeTrigger::RestartWake(gen) => {
                if gen == wake_gen && !active && !is_privacy_muted() {
                    if let Some(cmd) = wake_cmd.as_deref() {
                        stop_wake_child(&mut wake_child).await;
                        wake_gen = wake_gen.wrapping_add(1);
                        wake_child = spawn_wake_watcher(cmd, trig_tx.clone(), wake_gen).await;
                    }
                }
            }
            EdgeTrigger::ToggleButton => {
                if active {
                    if let Some(ref tx) = stop_tx {
                        let _ = tx.send(SessionCmd::ActionPressed);
                    }
                } else if is_privacy_muted() {
                    wake_gen = wake_gen.wrapping_add(1);
                    stop_wake_child(&mut wake_child).await;
                    update_led_state(&current_led, "muted");
                } else {
                    wake_gen = wake_gen.wrapping_add(1);
                    stop_wake_child(&mut wake_child).await;
                    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
                    stop_tx = Some(tx);
                    active = true;
                    let url = ws_url.clone();
                    let led_c = current_led.clone();
                    let doa_c = doa_beam.clone();
                    let done_tx = trig_tx.clone();
                    let has_wake = wake_cmd.is_some();
                    tokio::spawn(async move {
                        run_edge_voice_session(&url, rx, led_c, doa_c, has_wake, None).await;
                        let _ = done_tx.send(EdgeTrigger::SessionEnded);
                    });
                }
            }
            EdgeTrigger::WakeWord { beam, handoff_stderr } => {
                wake_gen = wake_gen.wrapping_add(1);
                let handoff_child = if handoff_stderr.is_some() {
                    wake_child.take()
                } else {
                    if let Some(mut c) = wake_child.take() {
                        let _ = tokio::time::timeout(std::time::Duration::from_millis(500), c.wait()).await;
                    }
                    None
                };
                if active || is_privacy_muted() {
                    if let Some(mut c) = handoff_child {
                        let _ = c.kill().await;
                    }
                    if is_privacy_muted() {
                        update_led_state(&current_led, "muted");
                    }
                    continue;
                }
                if let Ok(mut g) = doa_beam.lock() {
                    *g = beam;
                }
                let handoff = handoff_child
                    .zip(handoff_stderr)
                    .map(|(child, stderr_lines)| WakeHandoff { child, stderr_lines });
                let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
                stop_tx = Some(tx);
                active = true;
                let url = ws_url.clone();
                let led_c = current_led.clone();
                let doa_c = doa_beam.clone();
                let done_tx = trig_tx.clone();
                tokio::spawn(async move {
                    run_edge_voice_session(&url, rx, led_c, doa_c, true, handoff).await;
                    let _ = done_tx.send(EdgeTrigger::SessionEnded);
                });
            }
            EdgeTrigger::SessionEnded => {
                active = false;
                stop_tx = None;
                if let Ok(mut g) = doa_beam.lock() {
                    *g = None;
                }
                if is_privacy_muted() {
                    update_led_state(&current_led, "muted");
                } else {
                    update_led_state(&current_led, "idle");
                    if let Some(cmd) = wake_cmd.as_deref() {
                        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                        if !active && !is_privacy_muted() {
                            stop_wake_child(&mut wake_child).await;
                            wake_gen = wake_gen.wrapping_add(1);
                            wake_child = spawn_wake_watcher(cmd, trig_tx.clone(), wake_gen).await;
                        }
                    }
                }
            }
        }
    }
}

fn echo_guard_duration() -> std::time::Duration {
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

fn pcm16_rms(bytes: &[u8]) -> u32 {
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

fn is_speech_rms(rms: u32, noise_floor: &mut f32) -> bool {
    let r = rms as f32;
    if r < *noise_floor {
        *noise_floor = *noise_floor * 0.90 + r * 0.10;
    } else {
        *noise_floor = (*noise_floor * 0.998 + r * 0.002).min(1500.0);
    }
    r >= (*noise_floor * 2.6).max(900.0)
}

fn edge_noise_gate_enabled() -> bool {
    match std::env::var("MAYPHUS_EDGE_NOISE_GATE") {
        Ok(v) => !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"),
        Err(_) => true,
    }
}

struct EdgeNoiseGate {
    open_until: Option<tokio::time::Instant>,
    onset_streak: u8,
    preroll: std::collections::VecDeque<Vec<u8>>,
    preroll_bytes: usize,
}

impl EdgeNoiseGate {
    const HANGOVER: std::time::Duration = std::time::Duration::from_millis(1200);
    const PREROLL_MAX_BYTES: usize = 7680; // ~240ms at 16kHz PCM16 mono

    fn new(now: tokio::time::Instant, initial_open: std::time::Duration) -> Self {
        Self {
            open_until: Some(now + initial_open),
            onset_streak: 0,
            preroll: std::collections::VecDeque::new(),
            preroll_bytes: 0,
        }
    }

    fn force_open(&mut self, now: tokio::time::Instant, dur: std::time::Duration) {
        self.open_until = Some(now + dur);
        self.onset_streak = 0;
    }

    fn push_preroll(&mut self, pcm: Vec<u8>) {
        if pcm.is_empty() {
            return;
        }
        while self.preroll_bytes + pcm.len() > Self::PREROLL_MAX_BYTES {
            if let Some(old) = self.preroll.pop_front() {
                self.preroll_bytes = self.preroll_bytes.saturating_sub(old.len());
            } else {
                break;
            }
        }
        self.preroll_bytes += pcm.len();
        self.preroll.push_back(pcm);
    }

    fn process(
        &mut self,
        pcm: Vec<u8>,
        is_speech: bool,
        rms: u32,
        now: tokio::time::Instant,
    ) -> Vec<Vec<u8>> {
        let is_open = self.open_until.is_some_and(|u| now < u);
        if is_speech {
            self.onset_streak = self.onset_streak.saturating_add(1);
            if is_open {
                self.open_until = Some(now + Self::HANGOVER);
                return vec![pcm];
            }
            if self.onset_streak >= 2 || rms >= 1800 {
                self.open_until = Some(now + Self::HANGOVER);
                let mut out: Vec<Vec<u8>> = self.preroll.drain(..).collect();
                self.preroll_bytes = 0;
                out.push(pcm);
                return out;
            }
            let silence = vec![0u8; pcm.len()];
            self.push_preroll(pcm);
            return vec![silence];
        }
        self.onset_streak = 0;
        if is_open {
            return vec![pcm];
        }
        let silence = vec![0u8; pcm.len()];
        self.push_preroll(pcm);
        vec![silence]
    }
}

fn parse_barge_in_line(line: &str) -> Option<String> {
    let rest = line.trim_start().strip_prefix("BARGE_IN")?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let kind = rest.split_whitespace().next().unwrap_or("voice");
    Some(kind.to_string())
}

fn should_drop_tts_during_local_barge(
    now: tokio::time::Instant,
    local_barge_until: Option<tokio::time::Instant>,
) -> bool {
    local_barge_until.map(|until| now < until).unwrap_or(false)
}

fn should_barge_in_on_post_turn_transcript(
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

fn tts_pcm_duration(bytes_len: usize) -> std::time::Duration {
    // 24 kHz S16_LE mono = 48,000 bytes/sec
    std::time::Duration::from_micros((bytes_len as u64).saturating_mul(1_000_000) / 48_000)
}

fn voice_idle_timeout(has_wake: bool) -> Option<std::time::Duration> {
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

fn duplex_aec_enabled() -> bool {
    matches!(
        std::env::var("MAYPHUS_DUPLEX_AEC")
            .unwrap_or_default()
            .trim()
            .to_lowercase()
            .as_str(),
        "1" | "true" | "yes"
    )
}

#[cfg(feature = "echo-dsp")]
fn raw_duplex_enabled() -> bool {
    matches!(
        std::env::var("MAYPHUS_RAW_DUPLEX")
            .unwrap_or_default()
            .trim()
            .to_lowercase()
            .as_str(),
        "1" | "true" | "yes"
    )
}

async fn reset_playback_pipeline(
    play: &mut Option<tokio::process::Child>,
    play_tx: &mut tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    play_task: &mut tokio::task::JoinHandle<()>,
    play_cmd: Option<&str>,
) {
    let (dummy_tx, _) = tokio::sync::mpsc::unbounded_channel();
    let old_tx = std::mem::replace(play_tx, dummy_tx);
    drop(old_tx);
    play_task.abort();
    if let Some(mut c) = play.take() {
        send_sigterm(&c);
        if tokio::time::timeout(std::time::Duration::from_millis(400), c.wait())
            .await
            .is_err()
        {
            let _ = c.kill().await;
            mute_speaker_amp().await;
        }
    }
    let (np, ntx, ntask) = spawn_playback_pipeline(play_cmd);
    *play = np;
    *play_tx = ntx;
    *play_task = ntask;
}

fn spawn_playback_pipeline(
    play_cmd: Option<&str>,
) -> (
    Option<tokio::process::Child>,
    tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    tokio::task::JoinHandle<()>,
) {
    let mut play = if let Some(cmd) = play_cmd {
        spawn_cmd_line(cmd, false, true)
    } else {
        let play_dev = std::env::var("MAYPHUS_ALSA_PLAYBACK").unwrap_or_else(|_| "default".into());
        Command::new("aplay")
            .args(["-D", &play_dev, "-f", "S16_LE", "-r", "24000", "-c", "1", "-t", "raw", "-q"])
            .stdin(Stdio::piped())
            .spawn()
            .ok()
    };
    let play_in = play.as_mut().and_then(|c| c.stdin.take());
    let (play_tx, mut play_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let play_task = tokio::spawn(async move {
        let Some(mut p) = play_in else { return };
        while let Some(chunk) = play_rx.recv().await {
            if p.write_all(&chunk).await.is_err() {
                break;
            }
        }
    });
    (play, play_tx, play_task)
}

const PREBUF_MAX_BYTES: usize = 80_000;
const PREBUF_LEAD_SILENCE_CHUNKS: usize = 20; // 20 * 40ms (1280 B) = 800ms at 16kHz S16_LE
const PREBUF_LEAD_SILENCE_CHUNK_BYTES: usize = 1280;

async fn run_edge_voice_session(
    ws_url: &str,
    mut cmd_rx: tokio::sync::mpsc::UnboundedReceiver<SessionCmd>,
    current_led: Arc<Mutex<String>>,
    doa_beam: Arc<Mutex<Option<u8>>>,
    has_wake: bool,
    handoff: Option<WakeHandoff>,
) {
    update_led_state(&current_led, "connecting");

    let cap_cmd = std::env::var("MAYPHUS_CAPTURE_CMD")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let play_cmd = std::env::var("MAYPHUS_PLAYBACK_CMD")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    // Reuse the live wake-capture process when present (0 ms handoff gap).
    let (mut rec, rec_err_lines) = if let Some(h) = handoff {
        (Some(h.child), Some(h.stderr_lines))
    } else {
        let mut r = if let Some(ref cmd) = cap_cmd {
            spawn_cmd_line_ex(cmd, true, false, true)
        } else {
            let cap_dev = std::env::var("MAYPHUS_ALSA_CAPTURE").unwrap_or_else(|_| "default".into());
            Command::new("arecord")
                .args(["-D", &cap_dev, "-f", "S16_LE", "-r", "16000", "-c", "1", "-t", "raw", "-q"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .ok()
        };
        let err_lines = r
            .as_mut()
            .and_then(|c| c.stderr.take())
            .map(|e| BufReader::new(e).lines());
        (r, err_lines)
    };
    let rec_out = rec.as_mut().and_then(|c| c.stdout.take());
    let doa_err_clone = doa_beam.clone();
    let (barge_tx, mut barge_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let barge_tx_rec = barge_tx.clone();
    let rec_err_task = tokio::spawn(async move {
        let Some(mut lines) = rec_err_lines else { return };
        while let Ok(Some(line)) = lines.next_line().await {
            if line.trim_start().starts_with("DOA ") {
                if let Some(b) = parse_doa_beam(&line) {
                    if let Ok(mut g) = doa_err_clone.lock() {
                        *g = Some(b);
                    }
                }
            } else if let Some(kind) = parse_barge_in_line(&line) {
                let _ = barge_tx.send(kind);
            } else {
                eprintln!("{line}");
            }
        }
    });
    let (rec_tx, mut rec_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let rec_task = tokio::spawn(async move {
        let Some(mut r) = rec_out else { return };
        #[cfg(feature = "echo-dsp")]
        if raw_duplex_enabled() {
            let mut dsp = crate::echo_dsp::EchoDsp::from_env();
            let barge_watch_cmd = std::env::var("MAYPHUS_BARGE_WATCH_CMD")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            struct BargeChildGuard(Option<tokio::process::Child>);
            impl Drop for BargeChildGuard {
                fn drop(&mut self) {
                    if let Some(mut c) = self.0.take() {
                        let _ = c.start_kill();
                    }
                }
            }
            let mut bw_guard = BargeChildGuard(None);
            let mut bw_stdin: Option<tokio::process::ChildStdin> = None;
            let mut bw_tried = false;
            let mut buf = [0u8; 2048];
            loop {
                match r.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(sz) => {
                        let out = dsp.process_stereo_bytes(&buf[..sz]);
                        if out.local_barge {
                            let _ = barge_tx_rec.send("voice".into());
                        }
                        if out.ref_active && !out.pcm_mono.is_empty() {
                            if !bw_tried {
                                bw_tried = true;
                                if let Some(ref cmd) = barge_watch_cmd {
                                    if let Some(mut c) = spawn_cmd_line_ex(cmd, true, true, false) {
                                        bw_stdin = c.stdin.take();
                                        if let Some(stdout) = c.stdout.take() {
                                            let btx = barge_tx_rec.clone();
                                            tokio::spawn(async move {
                                                let mut lines = BufReader::new(stdout).lines();
                                                while let Ok(Some(line)) = lines.next_line().await {
                                                    if let Some(kind) = parse_barge_in_line(&line) {
                                                        let _ = btx.send(kind);
                                                    }
                                                }
                                            });
                                        }
                                        bw_guard.0 = Some(c);
                                    }
                                }
                            }
                            if let Some(ref mut sin) = bw_stdin {
                                if sin.write_all(&out.pcm_mono).await.is_err() {
                                    bw_stdin = None;
                                }
                            }
                        }
                        if !out.pcm_mono.is_empty() && rec_tx.send(out.pcm_mono).is_err() {
                            break;
                        }
                    }
                }
            }
            drop(bw_stdin);
            if let Some(mut c) = bw_guard.0.take() {
                let _ = c.kill().await;
            }
            return;
        }
        let _ = barge_tx_rec;
        let mut buf = [0u8; 1280];
        loop {
            match r.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(sz) => {
                    if rec_tx.send(buf[..sz].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let admin_tok = std::env::var("MAYPHUS_ADMIN_TOKEN")
        .unwrap_or_default()
        .trim()
        .to_string();
    let ws_res = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        if admin_tok.is_empty() {
            connect_async(ws_url).await
        } else {
            let mut req = ws_url.into_client_request()?;
            if let Ok(val) = format!("Bearer {admin_tok}").parse() {
                req.headers_mut().insert("authorization", val);
            }
            connect_async(req).await
        }
    })
    .await;
    let Ok(Ok((ws, _))) = ws_res else {
        rec_task.abort();
        rec_err_task.abort();
        if let Some(mut c) = rec {
            let _ = c.kill().await;
        }
        update_led_state(&current_led, "error");
        play_earcon("error", None, false).await;
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        update_led_state(&current_led, "idle");
        return;
    };
    let (mut tx, mut rx) = ws.split();
    let _ = tx
        .send(Message::Text(
            json!({ "type": "start", "mode": "duplex", "sampleRate": 16000, "ttsSampleRate": 24000 })
                .to_string()
                .into(),
        ))
        .await;

    let (mut play, mut play_tx, mut play_task) = spawn_playback_pipeline(play_cmd.as_deref());

    let echo_guard = echo_guard_duration();
    let noise_gate_on = edge_noise_gate_enabled();
    let mut noise_gate = EdgeNoiseGate::new(
        tokio::time::Instant::now(),
        std::time::Duration::from_millis(2500),
    );
    let duplex_aec = duplex_aec_enabled();
    let idle_timeout = voice_idle_timeout(has_wake);
    let mut ready = false;
    let mut prebuf: std::collections::VecDeque<Vec<u8>> = std::collections::VecDeque::new();
    let mut prebuf_bytes: usize = 0;

    let mut speaking = false;
    let mut had_turn = false;
    let mut led_is_speaking = false;
    let mut end_session_pending = false;
    let mut end_session_turn_done = false;
    let mut end_session_deadline = tokio::time::Instant::now();
    let mut playback_end_at = tokio::time::Instant::now();
    let mut tts_started_at = tokio::time::Instant::now();
    let mut tts_ended_at: Option<tokio::time::Instant> = None;
    let mut local_barge_until: Option<tokio::time::Instant> = None;
    let mut last_activity = tokio::time::Instant::now();
    let mut mute_mic_until = tokio::time::Instant::now();
    let mut noise_floor_rms: f32 = 300.0;
    let mut speech_streak: u8 = 0;
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
    let exit_reason: &str;

    loop {
        tokio::select! {
            Some(kind) = barge_rx.recv() => {
                let now = tokio::time::Instant::now();
                if speaking || now < playback_end_at {
                    info!("voice playback interrupted by local barge-in ({kind}); stopping speaker immediately");
                    reset_playback_pipeline(&mut play, &mut play_tx, &mut play_task, play_cmd.as_deref()).await;
                    speaking = false;
                    led_is_speaking = false;
                    playback_end_at = now;
                    tts_ended_at = None;
                    mute_mic_until = now;
                    last_activity = now;
                    local_barge_until = Some(now + std::time::Duration::from_millis(2500));
                    update_led_state(&current_led, "listening");
                }
            }
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(SessionCmd::ActionPressed) => {
                        let now = tokio::time::Instant::now();
                        if speaking || now < playback_end_at {
                            info!("voice playback interrupted by button; returning to listening");
                            reset_playback_pipeline(&mut play, &mut play_tx, &mut play_task, play_cmd.as_deref()).await;
                            speaking = false;
                            led_is_speaking = false;
                            playback_end_at = now;
                            mute_mic_until = now + std::time::Duration::from_millis(200);
                            last_activity = now;
                            update_led_state(&current_led, "listening");
                        } else {
                            exit_reason = "button_stop";
                            break;
                        }
                    }
                    Some(SessionCmd::ForceStop) | None => {
                        exit_reason = "mute_stop";
                        break;
                    }
                }
            }
            _ = tick.tick() => {
                let now = tokio::time::Instant::now();
                let still_playing = speaking || now < playback_end_at;
                if !still_playing && led_is_speaking {
                    led_is_speaking = false;
                    update_led_state(&current_led, "listening");
                }
                if end_session_pending && !still_playing && (end_session_turn_done || now >= end_session_deadline) {
                    exit_reason = "assistant_end_session";
                    info!("voice session closed by assistant (end_session); returning to wake mode");
                    break;
                }
                if let Some(limit) = idle_timeout {
                    let eff_limit = if had_turn { limit } else { std::time::Duration::from_secs(30) };
                    if !still_playing
                        && now >= mute_mic_until
                        && now.saturating_duration_since(last_activity) >= eff_limit
                    {
                        exit_reason = "idle_timeout";
                        info!("voice session idle timeout ({:?}); returning to wake mode", eff_limit);
                        break;
                    }
                }
            }
            chunk = rec_rx.recv() => {
                match chunk {
                    None => {
                        exit_reason = "rec_eof";
                        break;
                    }
                    Some(pcm) => {
                        let now = tokio::time::Instant::now();
                        if !ready {
                            while prebuf_bytes + pcm.len() > PREBUF_MAX_BYTES {
                                if let Some(old) = prebuf.pop_front() {
                                    prebuf_bytes = prebuf_bytes.saturating_sub(old.len());
                                } else {
                                    break;
                                }
                            }
                            prebuf_bytes += pcm.len();
                            prebuf.push_back(pcm);
                            continue;
                        }
                        let still_playing = speaking || now < playback_end_at;
                        if duplex_aec {
                            if !still_playing {
                                let rms = pcm16_rms(&pcm);
                                let speech = is_speech_rms(rms, &mut noise_floor_rms);
                                if speech {
                                    speech_streak = speech_streak.saturating_add(1);
                                    if speech_streak >= 12 {
                                        last_activity = now;
                                    }
                                } else {
                                    speech_streak = 0;
                                }
                                let frames = if noise_gate_on {
                                    noise_gate.process(pcm, speech, rms, now)
                                } else {
                                    vec![pcm]
                                };
                                let mut send_err = false;
                                for frame in frames {
                                    if tx.send(Message::Binary(frame.into())).await.is_err() {
                                        send_err = true;
                                        break;
                                    }
                                }
                                if send_err {
                                    exit_reason = "ws_send_err";
                                    break;
                                }
                            } else {
                                speech_streak = 0;
                                if tx.send(Message::Binary(pcm.into())).await.is_err() {
                                    exit_reason = "ws_send_err";
                                    break;
                                }
                            }
                        } else if !still_playing && now >= mute_mic_until {
                            let rms = pcm16_rms(&pcm);
                            let speech = is_speech_rms(rms, &mut noise_floor_rms);
                            if speech {
                                speech_streak = speech_streak.saturating_add(1);
                                if speech_streak >= 8 {
                                    last_activity = now;
                                }
                            } else {
                                speech_streak = 0;
                            }
                            let frames = if noise_gate_on {
                                noise_gate.process(pcm, speech, rms, now)
                            } else {
                                vec![pcm]
                            };
                            let mut send_err = false;
                            for frame in frames {
                                if tx.send(Message::Binary(frame.into())).await.is_err() {
                                    send_err = true;
                                    break;
                                }
                            }
                            if send_err {
                                exit_reason = "ws_send_err";
                                break;
                            }
                        }
                    }
                }
            }
            msg = rx.next() => {
                match msg {
                    Some(Ok(Message::Binary(b))) => {
                        let now = tokio::time::Instant::now();
                        if should_drop_tts_during_local_barge(now, local_barge_until) {
                            continue;
                        }
                        local_barge_until = None;
                        playback_end_at = playback_end_at.max(now) + tts_pcm_duration(b.len());
                        let _ = play_tx.send(b.to_vec());
                        if !speaking || !led_is_speaking {
                            if !speaking {
                                tts_started_at = now;
                                tts_ended_at = None;
                            }
                            speaking = true;
                            led_is_speaking = true;
                            update_led_state(&current_led, "speaking");
                        }
                        last_activity = playback_end_at;
                        mute_mic_until = playback_end_at + echo_guard;
                    }
                    Some(Ok(Message::Text(t))) => {
                        if let Ok(v) = serde_json::from_str::<Value>(&t) {
                            let now = tokio::time::Instant::now();
                            match v.get("type").and_then(|x| x.as_str()).unwrap_or("") {
                                "ready" => {
                                    ready = true;
                                    last_activity = now;
                                    let mut send_failed = false;
                                    if !prebuf.is_empty() {
                                        let zero = vec![0u8; PREBUF_LEAD_SILENCE_CHUNK_BYTES];
                                        for _ in 0..PREBUF_LEAD_SILENCE_CHUNKS {
                                            if tx.send(Message::Binary(zero.clone().into())).await.is_err() {
                                                send_failed = true;
                                                break;
                                            }
                                        }
                                    }
                                    if !send_failed {
                                        while let Some(chunk) = prebuf.pop_front() {
                                            prebuf_bytes = prebuf_bytes.saturating_sub(chunk.len());
                                            if tx.send(Message::Binary(chunk.into())).await.is_err() {
                                                send_failed = true;
                                                break;
                                            }
                                        }
                                    }
                                    if send_failed {
                                        exit_reason = "ws_send_err";
                                        break;
                                    }
                                    if !speaking && now >= playback_end_at {
                                        led_is_speaking = false;
                                        noise_gate.force_open(now, std::time::Duration::from_millis(2500));
                                        update_led_state(&current_led, "listening");
                                    }
                                }
                                "tool_call" => {
                                    last_activity = now;
                                    if !speaking && now >= playback_end_at {
                                        update_led_state(&current_led, "thinking");
                                    }
                                }
                                "transcript_interim" => {
                                    last_activity = now;
                                    let text = v.get("text").and_then(|x| x.as_str()).unwrap_or("");
                                    if should_barge_in_on_post_turn_transcript(
                                        text,
                                        speaking,
                                        now,
                                        playback_end_at,
                                        tts_started_at,
                                        tts_ended_at,
                                    ) {
                                        info!("voice playback interrupted by barge-in (post_turn_transcript); returning to listening");
                                        reset_playback_pipeline(&mut play, &mut play_tx, &mut play_task, play_cmd.as_deref()).await;
                                        speaking = false;
                                        led_is_speaking = false;
                                        playback_end_at = now;
                                        tts_ended_at = None;
                                        mute_mic_until = now;
                                        update_led_state(&current_led, "listening");
                                    }
                                }
                                "speech_started" | "transcript_final" => {
                                    last_activity = now;
                                }
                                "end_session" => {
                                    let reason = v.get("reason").and_then(|x| x.as_str()).unwrap_or("user_goodbye");
                                    end_session_pending = true;
                                    end_session_turn_done = false;
                                    end_session_deadline = now + std::time::Duration::from_secs(8);
                                    info!("voice session close requested by assistant (reason={reason})");
                                }
                                "tts_start" => {
                                    speaking = true;
                                    led_is_speaking = true;
                                    tts_started_at = now;
                                    tts_ended_at = None;
                                    local_barge_until = None;
                                    last_activity = now;
                                    update_led_state(&current_led, "speaking");
                                }
                                "tts_end" => {
                                    local_barge_until = None;
                                    let interrupted = v.get("interrupted").and_then(|x| x.as_bool()) == Some(true);
                                    if interrupted {
                                        info!("voice playback interrupted by barge-in (gemini_interrupted); returning to listening");
                                        reset_playback_pipeline(&mut play, &mut play_tx, &mut play_task, play_cmd.as_deref()).await;
                                        speaking = false;
                                        led_is_speaking = false;
                                        had_turn = true;
                                        end_session_pending = false;
                                        end_session_turn_done = false;
                                        playback_end_at = now;
                                        tts_ended_at = None;
                                        mute_mic_until = now;
                                        last_activity = now;
                                        update_led_state(&current_led, "listening");
                                    } else {
                                        speaking = false;
                                        had_turn = true;
                                        if tts_ended_at.is_none() {
                                            tts_ended_at = Some(now);
                                        }
                                        let done_at = now.max(playback_end_at);
                                        last_activity = done_at;
                                        mute_mic_until = done_at + echo_guard;
                                        if now >= playback_end_at {
                                            led_is_speaking = false;
                                            update_led_state(&current_led, "listening");
                                        }
                                    }
                                }
                                "turn_done" => {
                                    local_barge_until = None;
                                    speaking = false;
                                    had_turn = true;
                                    if tts_ended_at.is_none() {
                                        tts_ended_at = Some(now);
                                    }
                                    let done_at = now.max(playback_end_at);
                                    last_activity = done_at;
                                    mute_mic_until = done_at + echo_guard;
                                    if end_session_pending {
                                        end_session_turn_done = true;
                                        if now >= playback_end_at {
                                            exit_reason = "assistant_end_session";
                                            info!("voice session closed by assistant (end_session); returning to wake mode");
                                            break;
                                        }
                                    }
                                    if now >= playback_end_at {
                                        led_is_speaking = false;
                                        update_led_state(&current_led, "listening");
                                    }
                                }
                                "error" => {
                                    exit_reason = "ws_error";
                                    warn!("voice session error frame: {v}");
                                    update_led_state(&current_led, "error");
                                    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                                    break;
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(Message::Ping(p))) => {
                        let _ = tx.send(Message::Pong(p)).await;
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    _ => {
                        exit_reason = "ws_closed";
                        break;
                    }
                }
            }
        }
    }

    info!("voice session ended: reason={exit_reason}");
    rec_task.abort();
    rec_err_task.abort();
    drop(play_tx);
    let graceful = exit_reason == "assistant_end_session" || exit_reason == "idle_timeout";
    if graceful {
        if tokio::time::timeout(std::time::Duration::from_millis(3000), &mut play_task)
            .await
            .is_err()
        {
            play_task.abort();
        }
    } else {
        play_task.abort();
    }
    if let Some(mut c) = play {
        if graceful {
            if tokio::time::timeout(std::time::Duration::from_millis(2500), c.wait())
                .await
                .is_err()
            {
                send_sigterm(&c);
                if tokio::time::timeout(std::time::Duration::from_millis(400), c.wait())
                    .await
                    .is_err()
                {
                    let _ = c.kill().await;
                }
            }
        } else {
            send_sigterm(&c);
            if tokio::time::timeout(std::time::Duration::from_millis(400), c.wait())
                .await
                .is_err()
            {
                let _ = c.kill().await;
            }
        }
    }
    if let Some(mut c) = rec {
        let _ = c.kill().await;
    }
    if exit_reason != "mute_stop" && exit_reason != "assistant_end_session" {
        play_earcon("end", None, false).await;
    } else {
        mute_speaker_amp().await;
    }
    update_led_state(&current_led, "idle");
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_cmd_line_splits_ascii_whitespace() {
        assert_eq!(
            split_cmd_line("/data/local/mayphus/mayphus-echo-audio   capture  6"),
            vec!["/data/local/mayphus/mayphus-echo-audio", "capture", "6"]
        );
        assert!(split_cmd_line("   ").is_empty());
    }

    #[test]
    fn pcm16_rms_and_tts_duration_are_accurate() {
        assert_eq!(pcm16_rms(&[]), 0);
        assert_eq!(pcm16_rms(&[0, 0, 0, 0]), 0);
        let samples = [1000i16, -1000, 1000, -1000];
        let mut bytes = Vec::new();
        for s in samples {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        assert_eq!(pcm16_rms(&bytes), 1000);
        assert_eq!(tts_pcm_duration(48_000), std::time::Duration::from_secs(1));
        assert_eq!(tts_pcm_duration(24_000), std::time::Duration::from_millis(500));
    }

    #[test]
    fn adaptive_vad_tracks_noise_floor_and_detects_speech() {
        let mut floor = 300.0f32;
        for _ in 0..40 {
            assert!(!is_speech_rms(300, &mut floor));
        }
        assert!((floor - 300.0).abs() < 20.0);
        assert!(!is_speech_rms(600, &mut floor));
        assert!(is_speech_rms(1000, &mut floor));

        let mut loud_floor = 600.0f32;
        for _ in 0..40 {
            assert!(!is_speech_rms(600, &mut loud_floor));
        }
        assert!(!is_speech_rms(600, &mut loud_floor));
        assert!(is_speech_rms(1700, &mut loud_floor));
    }

    #[test]
    fn earcon_args_formats_optional_volume() {
        assert_eq!(earcon_args("wake", None), vec!["earcon", "wake"]);
        assert_eq!(earcon_args("volume", Some(60)), vec!["earcon", "volume", "60"]);
    }

    #[test]
    fn detects_wake_capture_cmd() {
        assert!(is_wake_capture_cmd(
            "/data/local/mayphus/mayphus-echo-audio wake-capture /data/local/mayphus/alexa.tflite 0.50 4 6"
        ));
        assert!(!is_wake_capture_cmd(
            "/data/local/mayphus/mayphus-echo-audio wake /data/local/mayphus/alexa.tflite 0.50 4 6"
        ));
        assert!(!is_wake_capture_cmd(""));
        assert_eq!(
            PREBUF_LEAD_SILENCE_CHUNKS * PREBUF_LEAD_SILENCE_CHUNK_BYTES,
            25_600
        );
    }

    #[test]
    fn parses_barge_in_lines_and_drop_window() {
        assert_eq!(parse_barge_in_line("BARGE_IN voice"), Some("voice".into()));
        assert_eq!(parse_barge_in_line("  BARGE_IN wake  "), Some("wake".into()));
        assert_eq!(parse_barge_in_line("BARGE_IN"), Some("voice".into()));
        assert_eq!(parse_barge_in_line("BARGE_INFO"), None);
        assert_eq!(parse_barge_in_line("aec ref=100"), None);

        let now = tokio::time::Instant::now();
        assert!(!should_drop_tts_during_local_barge(now, None));
        assert!(should_drop_tts_during_local_barge(
            now,
            Some(now + std::time::Duration::from_millis(500))
        ));
        assert!(!should_drop_tts_during_local_barge(
            now + std::time::Duration::from_millis(600),
            Some(now + std::time::Duration::from_millis(500))
        ));
    }

    #[test]
    fn post_turn_barge_in_filters_noise_and_trailing_transcripts() {
        let t0 = tokio::time::Instant::now();
        let started = t0;
        let ended = t0 + std::time::Duration::from_millis(1000);
        let playback_end = t0 + std::time::Duration::from_millis(3000);
        let after_guard = ended + std::time::Duration::from_millis(200);

        assert!(should_barge_in_on_post_turn_transcript(
            "stop", false, after_guard, playback_end, started, Some(ended)
        ));
        assert!(should_barge_in_on_post_turn_transcript(
            "停下", false, after_guard, playback_end, started, Some(ended)
        ));
        // Still speaking
        assert!(!should_barge_in_on_post_turn_transcript(
            "stop", true, after_guard, playback_end, started, Some(ended)
        ));
        // Missing tts_ended_at or too close to turn end
        assert!(!should_barge_in_on_post_turn_transcript(
            "stop", false, after_guard, playback_end, started, None
        ));
        assert!(!should_barge_in_on_post_turn_transcript(
            "stop",
            false,
            ended + std::time::Duration::from_millis(50),
            playback_end,
            started,
            Some(ended)
        ));
        // Punctuation / single-char artifact
        assert!(!should_barge_in_on_post_turn_transcript(
            " . ", false, after_guard, playback_end, started, Some(ended)
        ));
        assert!(!should_barge_in_on_post_turn_transcript(
            "2", false, after_guard, playback_end, started, Some(ended)
        ));
        // Playback already ended
        assert!(!should_barge_in_on_post_turn_transcript(
            "stop",
            false,
            playback_end,
            playback_end,
            started,
            Some(ended)
        ));
    }

    #[test]
    fn edge_noise_gate_silences_ambient_and_flushes_preroll_on_speech() {
        let t0 = tokio::time::Instant::now();
        let mut gate = EdgeNoiseGate::new(t0, std::time::Duration::from_millis(100));
        // Still within initial open window -> passes through.
        let loud = vec![10u8; 640];
        let out_init = gate.process(loud.clone(), false, 100, t0 + std::time::Duration::from_millis(50));
        assert_eq!(out_init, vec![loud]);

        // After initial open expires, ambient noise becomes equal-length digital silence.
        let ambient = vec![3u8; 640];
        let t_closed = t0 + std::time::Duration::from_millis(200);
        let out_closed = gate.process(ambient.clone(), false, 120, t_closed);
        assert_eq!(out_closed.len(), 1);
        assert_eq!(out_closed[0].len(), 640);
        assert!(out_closed[0].iter().all(|&b| b == 0));

        // First soft speech frame buffers into preroll and emits silence.
        let speech1 = vec![7u8; 640];
        let out_s1 = gate.process(speech1.clone(), true, 1000, t_closed + std::time::Duration::from_millis(20));
        assert_eq!(out_s1.len(), 1);
        assert!(out_s1[0].iter().all(|&b| b == 0));

        // Second consecutive speech frame opens gate and flushes preroll (ambient + speech1) + speech2.
        let speech2 = vec![9u8; 640];
        let t_open = t_closed + std::time::Duration::from_millis(40);
        let out_s2 = gate.process(speech2.clone(), true, 1100, t_open);
        assert_eq!(out_s2, vec![ambient, speech1, speech2]);

        // Stays open inside 1200ms hangover.
        let tail = vec![2u8; 640];
        let out_hang = gate.process(tail.clone(), false, 80, t_open + std::time::Duration::from_millis(800));
        assert_eq!(out_hang, vec![tail]);

        // Closes again after hangover expires.
        let out_reclosed = gate.process(vec![4u8; 640], false, 80, t_open + std::time::Duration::from_millis(1300));
        assert_eq!(out_reclosed.len(), 1);
        assert!(out_reclosed[0].iter().all(|&b| b == 0));
    }

}
