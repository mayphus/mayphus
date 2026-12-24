#[cfg(feature = "echo-dsp")]
use super::dsp::raw_duplex_enabled;
use super::dsp::{
    duplex_aec_enabled, echo_guard_duration, edge_noise_gate_enabled, is_speech_rms,
    parse_barge_in_line, pcm16_rms, should_barge_in_on_post_turn_transcript,
    should_drop_tts_during_local_barge, tts_pcm_duration, voice_idle_timeout, EdgeNoiseGate,
};
use super::{
    mute_speaker_amp, play_earcon, send_sigterm, spawn_cmd_line, spawn_cmd_line_ex, SessionCmd,
    WakeHandoff,
};
use crate::led::{parse_doa_beam, update_led_state};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    process::Stdio,
    sync::{Arc, Mutex},
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, Message},
};
use tracing::{info, warn};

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
        let _ = std::fs::remove_file("/data/local/mayphus/.playing");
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

pub(super) const PREBUF_MAX_BYTES: usize = 128_000;
const BARGE_PREROLL_MAX_BYTES: usize = 14_400; // ~450ms at 16 kHz mono PCM16
pub(super) const PREBUF_LEAD_SILENCE_CHUNKS: usize = 20; // 20 * 40ms (1280 B) = 800ms at 16kHz S16_LE
pub(super) const PREBUF_LEAD_SILENCE_CHUNK_BYTES: usize = 1280;

pub(super) async fn run_edge_voice_session(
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
    let mut barge_preroll: std::collections::VecDeque<Vec<u8>> = std::collections::VecDeque::new();
    let mut barge_preroll_bytes: usize = 0;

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
                    let _ = tx.send(Message::Text(r#"{"type":"barge_in"}"#.into())).await;
                    reset_playback_pipeline(&mut play, &mut play_tx, &mut play_task, play_cmd.as_deref()).await;
                    speaking = false;
                    led_is_speaking = false;
                    playback_end_at = now;
                    tts_ended_at = None;
                    mute_mic_until = now;
                    last_activity = now;
                    local_barge_until = Some(now + std::time::Duration::from_millis(2500));
                    update_led_state(&current_led, "listening");
                    if kind == "voice" {
                        while let Some(chunk) = barge_preroll.pop_front() {
                            barge_preroll_bytes = barge_preroll_bytes.saturating_sub(chunk.len());
                            if tx.send(Message::Binary(chunk.into())).await.is_err() {
                                break;
                            }
                        }
                    } else {
                        barge_preroll.clear();
                        barge_preroll_bytes = 0;
                    }
                }
            }
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(SessionCmd::ActionPressed) => {
                        let now = tokio::time::Instant::now();
                        if speaking || now < playback_end_at {
                            info!("voice playback interrupted by button; returning to listening");
                            let _ = tx.send(Message::Text(r#"{"type":"barge_in"}"#.into())).await;
                            reset_playback_pipeline(&mut play, &mut play_tx, &mut play_task, play_cmd.as_deref()).await;
                            speaking = false;
                            led_is_speaking = false;
                            playback_end_at = now;
                            mute_mic_until = now + std::time::Duration::from_millis(200);
                            last_activity = now;
                            update_led_state(&current_led, "listening");
                            barge_preroll.clear();
                            barge_preroll_bytes = 0;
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
                            if !barge_preroll.is_empty() {
                                barge_preroll.clear();
                                barge_preroll_bytes = 0;
                            }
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
                        } else if still_playing {
                            while barge_preroll_bytes + pcm.len() > BARGE_PREROLL_MAX_BYTES {
                                if let Some(old) = barge_preroll.pop_front() {
                                    barge_preroll_bytes =
                                        barge_preroll_bytes.saturating_sub(old.len());
                                } else {
                                    break;
                                }
                            }
                            barge_preroll_bytes += pcm.len();
                            barge_preroll.push_back(pcm);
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
                                        barge_preroll.clear();
                                        barge_preroll_bytes = 0;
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
                                    barge_preroll.clear();
                                    barge_preroll_bytes = 0;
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
