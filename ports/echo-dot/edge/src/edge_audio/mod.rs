mod dsp;
mod session;
mod wake_arb;

use crate::led::{
    init_led, led_ring_volume_frame, parse_doa_beam, set_led, spawn_led_animator, update_led_state,
    write_led_ring_frame,
};
use session::run_edge_voice_session;
use std::{
    process::Stdio,
    sync::{
        atomic::{AtomicU8, Ordering},
        Arc, Mutex, OnceLock,
    },
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tracing::{info, warn};

fn split_cmd_line(cmd: &str) -> Vec<String> {
    cmd.split_ascii_whitespace().map(String::from).collect()
}

pub(super) fn spawn_cmd_line(
    cmd: &str,
    stdout_piped: bool,
    stdin_piped: bool,
) -> Option<tokio::process::Child> {
    spawn_cmd_line_ex(cmd, stdout_piped, stdin_piped, false)
}

pub(super) fn spawn_cmd_line_ex(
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

pub(super) struct WakeHandoff {
    pub(super) child: tokio::process::Child,
    pub(super) stderr_lines: tokio::io::Lines<BufReader<tokio::process::ChildStderr>>,
}

enum EdgeTrigger {
    ToggleButton,
    WakeWord {
        beam: Option<u8>,
        rms: u32,
        handoff_stderr: Option<tokio::io::Lines<BufReader<tokio::process::ChildStderr>>>,
    },
    WakeExited(u64),
    RestartWake(u64),
    MuteChanged(bool),
    SessionEnded,
}

#[derive(Debug)]
pub(super) enum SessionCmd {
    ActionPressed,
    ForceStop,
    Yield,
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

pub(super) async fn play_earcon(kind: &str, vol: Option<u8>, skip_if_busy: bool) {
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
pub(super) fn send_sigterm(child: &tokio::process::Child) {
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
pub(super) fn send_sigterm(_child: &tokio::process::Child) {}

pub(super) async fn mute_speaker_amp() {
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
                            rms: wake_arb::parse_wake_rms(&line),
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
                        rms: wake_arb::parse_wake_rms(&line),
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

fn maybe_grab_evdev(file: &tokio::fs::File, path: &str) {
    let enabled = matches!(
        std::env::var("MAYPHUS_EVDEV_GRAB")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes"
    );
    if !enabled {
        return;
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::unix::io::AsRawFd;
        #[cfg(target_os = "android")]
        extern "C" {
            fn ioctl(fd: std::ffi::c_int, req: std::ffi::c_int, ...) -> std::ffi::c_int;
        }
        #[cfg(target_os = "linux")]
        extern "C" {
            fn ioctl(fd: std::ffi::c_int, req: std::ffi::c_ulong, ...) -> std::ffi::c_int;
        }
        let fd = file.as_raw_fd();
        let rc = unsafe { ioctl(fd, 0x4004_4590, 1 as std::ffi::c_int) };
        if rc == 0 {
            info!("evdev EVIOCGRAB active on {path}");
        } else {
            let err = std::io::Error::last_os_error();
            warn!("evdev EVIOCGRAB failed on {path}: {err}");
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = (file, path);
    }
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
        maybe_grab_evdev(&file, vol_evdev.trim());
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

pub async fn watch_edge_io(listen_addr: &str) {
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
    let wake_arbiter = wake_arb::WakeArbiter::start().await;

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
            maybe_grab_evdev(&file, &ev_path);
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
                if ev_type != 1 {
                    continue;
                }
                if ev_code == 113 && (ev_val == 1 || ev_val == 0) {
                    // KEY_MUTE: the hardware privacy latch flips asynchronously after the press,
                    // so re-check after short settling delays and let the latch poller catch any lag.
                    let tx_m = tx_ev.clone();
                    tokio::spawn(async move {
                        for delay_ms in [120u64, 230u64] {
                            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                            let _ = tx_m.send(EdgeTrigger::MuteChanged(is_privacy_muted()));
                        }
                    });
                    continue;
                }
                if ev_val != 1 {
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

    let has_privacy_path = std::env::var("MAYPHUS_PRIVACY_PATH")
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    if has_privacy_path {
        let tx_poll = trig_tx.clone();
        tokio::spawn(async move {
            let mut polled = is_privacy_muted();
            let mut interval = tokio::time::interval(std::time::Duration::from_millis(500));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                let now_muted = is_privacy_muted();
                if now_muted != polled {
                    polled = now_muted;
                    if tx_poll.send(EdgeTrigger::MuteChanged(now_muted)).is_err() {
                        break;
                    }
                }
            }
        });
    }

    let mut active = false;
    let mut stop_tx: Option<tokio::sync::mpsc::UnboundedSender<SessionCmd>> = None;
    let mut wake_child: Option<tokio::process::Child> = None;
    let mut wake_gen: u64 = 0;
    let mut last_muted = is_privacy_muted();

    if last_muted {
        update_led_state(&current_led, "muted");
    } else if let Some(cmd) = wake_cmd.as_deref() {
        info!("starting local wake word listener: {cmd}");
        wake_gen = wake_gen.wrapping_add(1);
        wake_child = spawn_wake_watcher(cmd, trig_tx.clone(), wake_gen).await;
    }

    while let Some(ev) = trig_rx.recv().await {
        match ev {
            EdgeTrigger::MuteChanged(is_muted) => {
                if is_muted == last_muted {
                    continue;
                }
                last_muted = is_muted;
                info!("privacy mute state changed: muted={is_muted}");
                if is_muted {
                    let was_active = active;
                    wake_gen = wake_gen.wrapping_add(1);
                    if let Some(tx) = stop_tx.take() {
                        let _ = tx.send(SessionCmd::ForceStop);
                    }
                    wake_arbiter.leave_session().await;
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
                    wake_arbiter.enter_established().await;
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
            EdgeTrigger::WakeWord { beam, rms, handoff_stderr } => {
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
                let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
                let arb_outcome = match wake_arbiter.arbitrate(rms).await {
                    wake_arb::WakeDecision::Won { seq, woke_at } => {
                        match wake_arbiter.enter_contestable(rms, seq, woke_at, tx.clone()) {
                            Ok(()) => Ok(()),
                            Err(loss) => Err(loss),
                        }
                    }
                    loss => Err(loss),
                };
                match arb_outcome {
                    Ok(()) => {
                        info!("wake arbitration won (rms={rms})");
                    }
                    Err(wake_arb::WakeDecision::Lost { winner, winner_rms }) => {
                        info!(
                            "wake arbitration lost to {winner} (their_rms={winner_rms} vs my_rms={rms}); yielding"
                        );
                        if let Some(mut c) = handoff_child {
                            let _ = c.kill().await;
                            let _ = tokio::time::timeout(std::time::Duration::from_millis(500), c.wait()).await;
                        }
                        update_led_state(&current_led, "idle");
                        let gen = wake_gen;
                        let tx_restart = trig_tx.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(std::time::Duration::from_millis(600)).await;
                            let _ = tx_restart.send(EdgeTrigger::RestartWake(gen));
                        });
                        continue;
                    }
                    Err(wake_arb::WakeDecision::LostActive { owner }) => {
                        info!(
                            "wake arbitration suppressed by active peer {owner} (my_rms={rms}); yielding"
                        );
                        if let Some(mut c) = handoff_child {
                            let _ = c.kill().await;
                            let _ = tokio::time::timeout(std::time::Duration::from_millis(500), c.wait()).await;
                        }
                        update_led_state(&current_led, "idle");
                        let gen = wake_gen;
                        let tx_restart = trig_tx.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(std::time::Duration::from_millis(600)).await;
                            let _ = tx_restart.send(EdgeTrigger::RestartWake(gen));
                        });
                        continue;
                    }
                    Err(wake_arb::WakeDecision::Won { .. }) => unreachable!(),
                }
                if let Ok(mut g) = doa_beam.lock() {
                    *g = beam;
                }
                let handoff = handoff_child
                    .zip(handoff_stderr)
                    .map(|(child, stderr_lines)| WakeHandoff { child, stderr_lines });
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
                wake_arbiter.leave_session().await;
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

#[cfg(test)]
mod tests {
    use super::dsp::*;
    use super::session::{PREBUF_LEAD_SILENCE_CHUNKS, PREBUF_LEAD_SILENCE_CHUNK_BYTES};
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
            "stop", false, after_guard, playback_end, started, Some(ended)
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
}
