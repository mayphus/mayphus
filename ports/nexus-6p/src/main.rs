mod a2ui;
mod audio;
mod config;
mod fb;
mod hw;

use a2ui::{render_card, render_standby_frame, render_status_frame, IndicatorState, RenderedCard};
use anyhow::Result;
use audio::AudioIo;
use config::{server_to_ws_url, Config};
use fb::FbDisplay;
use futures_util::{SinkExt, StreamExt};
use hw::{spawn_input_reader, BatteryGuard, InputEvent, RgbLed};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, http::HeaderValue, Message};
use tracing::{info, warn};

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

enum VoiceOut {
    State(IndicatorState),
    ShowCard(Value),
    ClearCard,
    Ended,
}

enum VoiceCmd {
    Interrupt,
    Stop,
}

struct CardState {
    envelope: Value,
    rendered: RenderedCard,
    expires_at: Option<Instant>,
}

struct AppUi {
    fb: FbDisplay,
    led: RgbLed,
    card: Option<CardState>,
    muted: bool,
    indicator: IndicatorState,
    active_brightness: u8,
    standby_brightness: u8,
    tz_offset_secs: i64,
    last_standby_minute: i64,
    last_eq_paint: Instant,
    last_activity: Instant,
    volume_overlay_until: Option<Instant>,
    idle_secs: u64,
}

impl AppUi {
    fn w(&self) -> usize {
        self.fb.width()
    }

    fn h(&self) -> usize {
        self.fb.height()
    }

    fn wake(&mut self, brightness: u8) {
        self.last_activity = Instant::now();
        if self.fb.is_blanked() {
            self.fb.set_blank(false);
        }
        self.fb.set_brightness(brightness);
    }

    fn show_standby(&mut self, bat_pct: Option<u8>, charging: bool, online: bool) {
        let now_ms = now_unix_ms();
        self.last_standby_minute = (now_ms / 1000 + self.tz_offset_secs) / 60;
        self.indicator = IndicatorState::Idle;
        self.led.set_for_state(IndicatorState::Idle);
        if !self.fb.is_blanked() {
            self.fb.set_brightness(self.standby_brightness);
        }
        let frame = render_standby_frame(
            self.w(),
            self.h(),
            now_ms,
            self.tz_offset_secs,
            bat_pct,
            charging,
            online,
        );
        self.fb.present(&frame);
    }

    fn show_indicator(&mut self, state: IndicatorState, bat_pct: Option<u8>, charging: bool, online: bool) {
        if state == IndicatorState::Idle {
            self.show_standby(bat_pct, charging, online);
            return;
        }
        if matches!(state, IndicatorState::Speak(_)) {
            if self.last_eq_paint.elapsed() < Duration::from_millis(120) {
                self.indicator = state;
                return;
            }
            self.last_eq_paint = Instant::now();
        }
        self.indicator = state;
        self.led.set_for_state(state);
        self.wake(self.active_brightness);
        let frame = render_status_frame(self.w(), self.h(), state);
        self.fb.present(&frame);
    }

    fn restore(&mut self, bat_pct: Option<u8>, charging: bool, online: bool) {
        if self.muted {
            self.show_indicator(IndicatorState::Muted, bat_pct, charging, online);
            return;
        }
        if let Some(cs) = self.card.as_ref() {
            let expired = cs.expires_at.map(|e| Instant::now() >= e).unwrap_or(false);
            if !expired {
                self.indicator = IndicatorState::Idle;
                self.led.set_for_state(IndicatorState::Idle);
                self.last_activity = Instant::now();
                if self.fb.is_blanked() {
                    self.fb.set_blank(false);
                }
                self.fb.set_brightness(self.active_brightness);
                self.fb.present(&cs.rendered.canvas);
                return;
            }
            self.card = None;
        }
        self.show_standby(bat_pct, charging, online);
    }

    fn set_card(&mut self, envelope: Value) -> bool {
        let Some(rendered) = render_card(self.w(), self.h(), &envelope, now_unix_ms()) else {
            return false;
        };
        let expires_at = if !rendered.sticky && rendered.ttl_secs > 0 {
            Some(Instant::now() + Duration::from_secs(rendered.ttl_secs))
        } else {
            None
        };
        let target_bri = if rendered.kind == "standby" {
            self.standby_brightness
        } else {
            self.active_brightness
        };
        tracing::info!(
            "card shown: kind={} sticky={} ttl={}",
            rendered.kind,
            rendered.sticky,
            rendered.ttl_secs
        );
        self.wake(target_bri);
        self.fb.present(&rendered.canvas);
        self.card = Some(CardState {
            envelope,
            rendered,
            expires_at,
        });
        true
    }

    fn clear_card(&mut self, bat_pct: Option<u8>, charging: bool, online: bool) {
        self.card = None;
        self.restore(bat_pct, charging, online);
    }

    fn tick(&mut self, voice_active: bool, bat_pct: Option<u8>, charging: bool, online: bool) {
        if let Some(until) = self.volume_overlay_until {
            if Instant::now() >= until {
                self.volume_overlay_until = None;
                self.restore(bat_pct, charging, online);
                return;
            }
        }
        let w = self.w();
        let h = self.h();
        let blanked = self.fb.is_blanked();
        if let Some(cs) = self.card.as_mut() {
            if let Some(exp) = cs.expires_at {
                if Instant::now() >= exp {
                    self.card = None;
                    self.restore(bat_pct, charging, online);
                    return;
                }
            }
            if cs.rendered.countdown && !blanked {
                if let Some(re) = render_card(w, h, &cs.envelope, now_unix_ms()) {
                    self.fb.present(&re.canvas);
                    cs.rendered = re;
                }
            }
        } else if !voice_active && !self.muted && !blanked {
            let now_min = (now_unix_ms() / 1000 + self.tz_offset_secs) / 60;
            if now_min != self.last_standby_minute {
                self.show_standby(bat_pct, charging, online);
            }
        }

        if !voice_active
            && self.idle_secs > 0
            && !self.fb.is_blanked()
            && self.card.is_none()
            && !self.muted
            && self.last_activity.elapsed() >= Duration::from_secs(self.idle_secs)
        {
            self.fb.set_blank(true);
        }
    }
}

fn build_ws_request(
    url: &str,
    token: &str,
) -> Result<tokio_tungstenite::tungstenite::http::Request<()>> {
    let mut req = url.into_client_request()?;
    if !token.trim().is_empty() {
        let hv = HeaderValue::from_str(&format!("Bearer {}", token.trim()))?;
        req.headers_mut().insert("Authorization", hv);
    }
    Ok(req)
}

async fn run_voice_session(
    cfg: Config,
    audio_slot: Arc<tokio::sync::Mutex<AudioIo>>,
    out_tx: mpsc::UnboundedSender<VoiceOut>,
    mut cmd_rx: mpsc::UnboundedReceiver<VoiceCmd>,
) {
    let url = server_to_ws_url(&cfg.server_url, "/voice/stream", &cfg.token);
    let _ = out_tx.send(VoiceOut::State(IndicatorState::Connecting));

    let req = match build_ws_request(&url, &cfg.token) {
        Ok(r) => r,
        Err(e) => {
            warn!("voice request error: {e}");
            let _ = out_tx.send(VoiceOut::State(IndicatorState::Error));
            tokio::time::sleep(Duration::from_millis(1200)).await;
            let _ = out_tx.send(VoiceOut::Ended);
            return;
        }
    };

    let (ws, _) = match tokio_tungstenite::connect_async(req).await {
        Ok(v) => v,
        Err(e) => {
            warn!("voice ws connect failed: {e}");
            let _ = out_tx.send(VoiceOut::State(IndicatorState::Error));
            tokio::time::sleep(Duration::from_millis(1200)).await;
            let _ = out_tx.send(VoiceOut::Ended);
            return;
        }
    };

    let (mut ws_tx, mut ws_rx) = ws.split();
    let start = json!({
        "type": "start",
        "mode": "duplex",
        "threadId": "general",
        "sampleRate": 16000,
        "ttsSampleRate": 24000,
        "vad": true,
        "ambient": false
    });
    if ws_tx.send(Message::Text(start.to_string().into())).await.is_err() {
        let _ = out_tx.send(VoiceOut::Ended);
        return;
    }

    {
        let mut a = audio_slot.lock().await;
        a.play_chime(660.0, 80, cfg.speaker_gain);
        if let Err(e) = a.start_rx() {
            warn!("mic start failed: {e}");
        }
    }

    let cancel = Arc::new(AtomicBool::new(false));
    let mut ready = false;
    let mut tts_speaking = false;
    let mut turn_card_shown = false;
    let mut end_pending = false;
    let mut last_activity = Instant::now();
    let mut mic_interval = tokio::time::interval(Duration::from_millis(20));

    loop {
        tokio::select! {
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(VoiceCmd::Interrupt) => {
                        cancel.store(true, Ordering::Relaxed);
                        audio_slot.lock().await.stop_tx();
                        tts_speaking = false;
                        end_pending = false;
                        let _ = ws_tx.send(Message::Text(r#"{"type":"interrupt"}"#.into())).await;
                        if !turn_card_shown {
                            let _ = out_tx.send(VoiceOut::State(IndicatorState::Listen));
                        }
                        last_activity = Instant::now();
                    }
                    Some(VoiceCmd::Stop) | None => {
                        cancel.store(true, Ordering::Relaxed);
                        let _ = ws_tx.send(Message::Text(r#"{"type":"stop"}"#.into())).await;
                        break;
                    }
                }
            }
            _ = mic_interval.tick(), if ready && !tts_speaking => {
                if last_activity.elapsed() > Duration::from_secs(20) {
                    let _ = ws_tx.send(Message::Text(r#"{"type":"stop"}"#.into())).await;
                    break;
                }
                let audio_c = audio_slot.clone();
                let pcm_bytes = tokio::task::spawn_blocking(move || {
                    let mut a = audio_c.blocking_lock();
                    let mut frame = [0i16; 320];
                    match a.read_mic_pcm16(&mut frame) {
                        Ok(n) if n > 0 => {
                            let mut b = Vec::with_capacity(n * 2);
                            for s in &frame[..n] {
                                b.extend_from_slice(&s.to_le_bytes());
                            }
                            Some(b)
                        }
                        _ => None,
                    }
                }).await.ok().flatten();
                if let Some(b) = pcm_bytes {
                    if ws_tx.send(Message::Binary(b.into())).await.is_err() {
                        break;
                    }
                }
            }
            msg = ws_rx.next() => {
                let Some(Ok(msg)) = msg else { break };
                last_activity = Instant::now();
                match msg {
                    Message::Binary(pcm) => {
                        tts_speaking = true;
                        let show_eq = !turn_card_shown;
                        let out_tx_c = out_tx.clone();
                        let cancel_c = cancel.clone();
                        let gain = cfg.speaker_gain;
                        let mut a = audio_slot.lock().await;
                        let _ = a.push_pcm24k_mono(&pcm, gain, &cancel_c, |lv| {
                            if show_eq {
                                let _ = out_tx_c.send(VoiceOut::State(IndicatorState::Speak(lv)));
                            }
                        });
                    }
                    Message::Text(raw) => {
                        let Ok(frame) = serde_json::from_str::<Value>(&raw) else { continue };
                        match frame.get("type").and_then(Value::as_str).unwrap_or("") {
                            "ready" => {
                                ready = true;
                                cancel.store(false, Ordering::Relaxed);
                                if !turn_card_shown {
                                    let _ = out_tx.send(VoiceOut::State(IndicatorState::Listen));
                                }
                            }
                            "speech_started" | "transcript_interim" => {
                                if !tts_speaking && !turn_card_shown {
                                    let _ = out_tx.send(VoiceOut::State(IndicatorState::Listen));
                                }
                            }
                            "transcript_final" => {
                                if !tts_speaking && !turn_card_shown {
                                    let _ = out_tx.send(VoiceOut::State(IndicatorState::Think));
                                }
                            }
                            "tts_start" => {
                                cancel.store(false, Ordering::Relaxed);
                                tts_speaking = true;
                                audio_slot.lock().await.stop_rx();
                                if !turn_card_shown {
                                    let _ = out_tx.send(VoiceOut::State(IndicatorState::Speak(0)));
                                }
                            }
                            "tts_end" => {
                                tts_speaking = false;
                                let mut a = audio_slot.lock().await;
                                if frame.get("interrupted").and_then(Value::as_bool) == Some(true) {
                                    a.stop_tx();
                                    end_pending = false;
                                } else {
                                    a.finish_tx();
                                }
                                let _ = a.start_rx();
                                if !turn_card_shown {
                                    let _ = out_tx.send(VoiceOut::State(IndicatorState::Listen));
                                }
                            }
                            "show_card" => {
                                turn_card_shown = true;
                                let _ = out_tx.send(VoiceOut::ShowCard(frame));
                            }
                            "clear_card" => {
                                turn_card_shown = false;
                                let _ = out_tx.send(VoiceOut::ClearCard);
                            }
                            "end_session" => end_pending = true,
                            "turn_done" => {
                                tts_speaking = false;
                                audio_slot.lock().await.finish_tx();
                                if end_pending {
                                    break;
                                }
                                let _ = audio_slot.lock().await.start_rx();
                                if !turn_card_shown {
                                    let _ = out_tx.send(VoiceOut::State(IndicatorState::Listen));
                                }
                            }
                            "error" => {
                                warn!("voice error: {}", frame);
                                let _ = out_tx.send(VoiceOut::State(IndicatorState::Error));
                                tokio::time::sleep(Duration::from_millis(1200)).await;
                                break;
                            }
                            _ => {}
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        }
    }

    let mut a = audio_slot.lock().await;
    if cancel.load(Ordering::Relaxed) {
        a.stop_tx();
    } else {
        a.finish_tx();
    }
    a.stop_rx();
    let _ = ws_tx.close().await;
    let _ = out_tx.send(VoiceOut::Ended);
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let mut cfg = Config::load();
    info!(
        "starting mayphus-nexus6p node_id={} server={} gain={} brightness={}/{} bat={}..{}% idle={}s",
        cfg.node_id,
        cfg.server_url,
        cfg.speaker_gain,
        cfg.brightness,
        cfg.standby_brightness,
        cfg.bat_min,
        cfg.bat_max,
        cfg.display_idle_secs
    );

    let fb = FbDisplay::open("/dev/graphics/fb0", cfg.brightness)?;
    let led = RgbLed::init();
    let audio = Arc::new(tokio::sync::Mutex::new(AudioIo::init()?));
    let bat = BatteryGuard::new(cfg.bat_min, cfg.bat_max);
    let mut cur_bat = bat.enforce();
    let mesh_online = Arc::new(AtomicBool::new(false));

    let mut ui = AppUi {
        fb,
        led,
        card: None,
        muted: false,
        indicator: IndicatorState::Idle,
        active_brightness: cfg.brightness,
        standby_brightness: cfg.standby_brightness,
        tz_offset_secs: cfg.tz_offset_secs,
        last_standby_minute: -1,
        last_eq_paint: Instant::now() - Duration::from_secs(1),
        last_activity: Instant::now(),
        volume_overlay_until: None,
        idle_secs: cfg.display_idle_secs,
    };
    ui.show_standby(cur_bat.capacity, cur_bat.charging_enabled == Some(true), false);

    let (input_tx, mut input_rx) = mpsc::unbounded_channel::<InputEvent>();
    spawn_input_reader(input_tx);

    let (voice_out_tx, mut voice_out_rx) = mpsc::unbounded_channel::<VoiceOut>();
    let mut voice_cmd_tx: Option<mpsc::UnboundedSender<VoiceCmd>> = None;

    let (mesh_in_tx, mut mesh_in_rx) = mpsc::unbounded_channel::<(String, mpsc::UnboundedSender<String>)>();
    let mesh_cfg = cfg.clone();
    let mesh_online_c = mesh_online.clone();
    tokio::spawn(async move {
        let reg = json!({
            "type": "node.register",
            "nodeId": mesh_cfg.node_id,
            "displayName": mesh_cfg.display_name,
            "kind": "nexus6p",
            "features": ["mic", "speaker", "display", "led", "nexus6p"],
            "capabilities": ["mic", "speaker", "display", "led", "nexus6p"],
            "tools": [
                {
                    "name": "display_show_card",
                    "description": "Show a native OLED-rendered A2UI v1.0 card on Nexus 6P (1440x2560).",
                    "gated": false,
                    "voice": false,
                    "parameters": { "type": "object", "properties": { "kind": { "type": "string" }, "a2ui": { "type": "object" }, "sticky": { "type": "boolean" }, "ttlSecs": { "type": "number" } }, "required": ["a2ui"] }
                },
                {
                    "name": "display_clear_card",
                    "description": "Clear the active card and return the OLED display to standby clock.",
                    "gated": false,
                    "voice": false,
                    "parameters": { "type": "object", "properties": {} }
                },
                {
                    "name": "led_set",
                    "description": "Set Nexus 6P RGB status LED color (0-255).",
                    "gated": false,
                    "voice": false,
                    "parameters": { "type": "object", "properties": { "r": { "type": "integer" }, "g": { "type": "integer" }, "b": { "type": "integer" } }, "required": ["r", "g", "b"] }
                },
                {
                    "name": "device_status",
                    "description": "Read Nexus 6P battery, display, and audio status.",
                    "gated": false,
                    "voice": false,
                    "parameters": { "type": "object", "properties": {} }
                }
            ]
        });

        loop {
            let url = server_to_ws_url(&mesh_cfg.server_url, "/mesh/ws", &mesh_cfg.token);
            let Ok(req) = build_ws_request(&url, &mesh_cfg.token) else {
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            };
            match tokio_tungstenite::connect_async(req).await {
                Ok((ws, _)) => {
                    mesh_online_c.store(true, Ordering::Relaxed);
                    info!("mesh ws connected: {}/mesh/ws", mesh_cfg.server_url.trim_end_matches('/'));
                    let (mut tx, mut rx) = ws.split();
                    let _ = tx.send(Message::Text(reg.to_string().into())).await;
                    let (reply_tx, mut reply_rx) = mpsc::unbounded_channel::<String>();
                    let mut hb = tokio::time::interval(Duration::from_secs(20));
                    loop {
                        tokio::select! {
                            _ = hb.tick() => {
                                if tx.send(Message::Ping(Vec::new().into())).await.is_err() {
                                    break;
                                }
                            }
                            Some(reply) = reply_rx.recv() => {
                                if tx.send(Message::Text(reply.into())).await.is_err() {
                                    break;
                                }
                            }
                            msg = rx.next() => {
                                match msg {
                                    Some(Ok(Message::Text(t))) => {
                                        let _ = mesh_in_tx.send((t.to_string(), reply_tx.clone()));
                                    }
                                    Some(Ok(Message::Ping(p))) => {
                                        let _ = tx.send(Message::Pong(p)).await;
                                    }
                                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                                    _ => {}
                                }
                            }
                        }
                    }
                    mesh_online_c.store(false, Ordering::Relaxed);
                    warn!("mesh ws disconnected; reconnecting");
                }
                Err(e) => {
                    mesh_online_c.store(false, Ordering::Relaxed);
                    warn!("mesh ws connect failed: {e}");
                }
            }
            tokio::time::sleep(Duration::from_secs(4)).await;
        }
    });

    let mut tick_1s = tokio::time::interval(Duration::from_secs(1));
    let mut bat_tick = tokio::time::interval(Duration::from_secs(30));

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                info!("shutting down cleanly");
                break;
            }
            _ = tick_1s.tick() => {
                let online = mesh_online.load(Ordering::Relaxed);
                ui.tick(voice_cmd_tx.is_some(), cur_bat.capacity, cur_bat.charging_enabled == Some(true), online);
            }
            _ = bat_tick.tick() => {
                cur_bat = bat.enforce();
            }
            Some(vo) = voice_out_rx.recv() => {
                let online = mesh_online.load(Ordering::Relaxed);
                match vo {
                    VoiceOut::State(s) => ui.show_indicator(s, cur_bat.capacity, cur_bat.charging_enabled == Some(true), online),
                    VoiceOut::ShowCard(env) => { let _ = ui.set_card(env); }
                    VoiceOut::ClearCard => ui.clear_card(cur_bat.capacity, cur_bat.charging_enabled == Some(true), online),
                    VoiceOut::Ended => {
                        voice_cmd_tx = None;
                        ui.restore(cur_bat.capacity, cur_bat.charging_enabled == Some(true), online);
                    }
                }
            }
            Some((raw, reply_tx)) = mesh_in_rx.recv() => {
                let Ok(msg) = serde_json::from_str::<Value>(&raw) else { continue };
                if msg.get("type").and_then(Value::as_str) != Some("tool.call") {
                    continue;
                }
                let call_id = msg.get("callId").and_then(Value::as_str).unwrap_or("");
                let tool = msg.get("toolName").and_then(Value::as_str).unwrap_or("");
                let args = msg.get("args").cloned().unwrap_or(Value::Null);
                let online = mesh_online.load(Ordering::Relaxed);
                let reply = match tool {
                    "display_show_card" => {
                        if ui.set_card(args) {
                            json!({ "type": "tool.result", "callId": call_id, "ok": true, "output": "Shown card" })
                        } else {
                            json!({ "type": "tool.result", "callId": call_id, "ok": false, "error": "Invalid A2UI v1.0 card" })
                        }
                    }
                    "display_clear_card" => {
                        ui.clear_card(cur_bat.capacity, cur_bat.charging_enabled == Some(true), online);
                        json!({ "type": "tool.result", "callId": call_id, "ok": true, "output": "Cleared card" })
                    }
                    "led_set" => {
                        let r = args.get("r").and_then(Value::as_u64).unwrap_or(0).min(255) as u8;
                        let g = args.get("g").and_then(Value::as_u64).unwrap_or(0).min(255) as u8;
                        let b = args.get("b").and_then(Value::as_u64).unwrap_or(0).min(255) as u8;
                        ui.led.set_rgb(r, g, b);
                        json!({ "type": "tool.result", "callId": call_id, "ok": true, "output": format!("LED set to ({r},{g},{b})") })
                    }
                    "device_status" => {
                        cur_bat = bat.read();
                        json!({
                            "type": "tool.result",
                            "callId": call_id,
                            "ok": true,
                            "output": {
                                "battery": cur_bat,
                                "muted": ui.muted,
                                "blanked": ui.fb.is_blanked(),
                                "speakerGain": cfg.speaker_gain,
                                "voiceActive": voice_cmd_tx.is_some(),
                            }
                        })
                    }
                    _ => json!({ "type": "tool.result", "callId": call_id, "ok": false, "error": "Unsupported tool" }),
                };
                let _ = reply_tx.send(reply.to_string());
            }
            Some(ev) = input_rx.recv() => {
                let online = mesh_online.load(Ordering::Relaxed);
                info!("input: {:?}", ev);
                match ev {
                    InputEvent::ProximityNear => {
                        ui.wake(ui.standby_brightness);
                        ui.restore(cur_bat.capacity, cur_bat.charging_enabled == Some(true), online);
                    }
                    InputEvent::PowerLong => {
                        let next_blank = !ui.fb.is_blanked();
                        ui.fb.set_blank(next_blank);
                        if !next_blank {
                            ui.last_activity = Instant::now();
                            ui.restore(cur_bat.capacity, cur_bat.charging_enabled == Some(true), online);
                        }
                    }
                    InputEvent::FingerprintTap => {
                        ui.muted = !ui.muted;
                        if ui.muted {
                            if let Some(tx) = voice_cmd_tx.take() {
                                let _ = tx.send(VoiceCmd::Stop);
                            }
                            ui.show_indicator(IndicatorState::Muted, cur_bat.capacity, cur_bat.charging_enabled == Some(true), online);
                        } else {
                            ui.restore(cur_bat.capacity, cur_bat.charging_enabled == Some(true), online);
                        }
                    }
                    InputEvent::VolumeUp => {
                        cfg.speaker_gain = (cfg.speaker_gain + 2).min(20);
                        audio.lock().await.set_gain(cfg.speaker_gain);
                        ui.volume_overlay_until = Some(Instant::now() + Duration::from_millis(1600));
                        ui.show_indicator(IndicatorState::Volume(cfg.speaker_gain), cur_bat.capacity, cur_bat.charging_enabled == Some(true), online);
                    }
                    InputEvent::VolumeDown => {
                        cfg.speaker_gain = cfg.speaker_gain.saturating_sub(2).max(4);
                        audio.lock().await.set_gain(cfg.speaker_gain);
                        ui.volume_overlay_until = Some(Instant::now() + Duration::from_millis(1600));
                        ui.show_indicator(IndicatorState::Volume(cfg.speaker_gain), cur_bat.capacity, cur_bat.charging_enabled == Some(true), online);
                    }
                    InputEvent::PowerShort => {
                        if ui.fb.is_blanked() {
                            ui.wake(ui.active_brightness);
                            ui.restore(cur_bat.capacity, cur_bat.charging_enabled == Some(true), online);
                            continue;
                        }
                        if let Some(tx) = voice_cmd_tx.as_ref() {
                            if matches!(ui.indicator, IndicatorState::Speak(_)) {
                                let _ = tx.send(VoiceCmd::Interrupt);
                            } else {
                                let _ = tx.send(VoiceCmd::Stop);
                            }
                        } else if !ui.muted {
                            let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
                            voice_cmd_tx = Some(cmd_tx);
                            tokio::spawn(run_voice_session(
                                cfg.clone(),
                                audio.clone(),
                                voice_out_tx.clone(),
                                cmd_rx,
                            ));
                        }
                    }
                    InputEvent::Tap { x, y } => {
                        if ui.fb.is_blanked() {
                            ui.wake(ui.active_brightness);
                            ui.restore(cur_bat.capacity, cur_bat.charging_enabled == Some(true), online);
                            continue;
                        }
                        if let Some(cs) = ui.card.as_ref() {
                            if let Some(btn) = cs.rendered.buttons.iter().find(|b| b.contains(x, y)) {
                                if btn.action_name == "dismiss" {
                                    ui.clear_card(cur_bat.capacity, cur_bat.charging_enabled == Some(true), online);
                                    continue;
                                }
                            }
                        }
                        if let Some(tx) = voice_cmd_tx.as_ref() {
                            if matches!(ui.indicator, IndicatorState::Speak(_)) {
                                let _ = tx.send(VoiceCmd::Interrupt);
                            } else {
                                let _ = tx.send(VoiceCmd::Stop);
                            }
                        } else if !ui.muted {
                            let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
                            voice_cmd_tx = Some(cmd_tx);
                            tokio::spawn(run_voice_session(
                                cfg.clone(),
                                audio.clone(),
                                voice_out_tx.clone(),
                                cmd_rx,
                            ));
                        }
                    }
                }
            }
        }
    }

    if let Some(tx) = voice_cmd_tx.take() {
        let _ = tx.send(VoiceCmd::Stop);
    }
    audio.lock().await.stop_tx();
    audio.lock().await.stop_rx();
    ui.led.set_rgb(0, 0, 0);
    bat.restore_charging();
    Ok(())
}
