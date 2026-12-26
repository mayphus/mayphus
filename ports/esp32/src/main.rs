mod a2ui;
mod audio;
mod board;
mod config;
mod display;
mod net;
mod ws;

use anyhow::Result;
use audio::{AudioIo, MIC_FRAME_SAMPLES};
use board::{BUTTON_MUTE, BUTTON_PTT, BUTTON_UNMUTE};
use config::{ConfigStore, RuntimeConfig};
use display::{Display, IndicatorState};
use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_sys as sys;
use net::server_to_ws_url;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use ws::{WsClient, WsEvent};

static CANCEL_PLAYBACK: AtomicBool = AtomicBool::new(false);

enum SerialCmd {
    Status,
    Set { key: String, value: String },
    Mic,
    Demo,
    Voice,
    Clear,
    Reboot,
}

fn parse_serial_cmd(line: &str) -> Option<SerialCmd> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (verb, rest) = match trimmed.split_once(' ') {
        Some((v, r)) => (v.to_ascii_uppercase(), r.trim()),
        None => (trimmed.to_ascii_uppercase(), ""),
    };
    match verb.as_str() {
        "STATUS" => Some(SerialCmd::Status),
        "MIC" => Some(SerialCmd::Mic),
        "DEMO" => Some(SerialCmd::Demo),
        "VOICE" => Some(SerialCmd::Voice),
        "CLEAR" => Some(SerialCmd::Clear),
        "REBOOT" => Some(SerialCmd::Reboot),
        "SET" => {
            let (k, v) = rest.split_once(' ')?;
            Some(SerialCmd::Set {
                key: k.trim().to_ascii_lowercase(),
                value: v.trim().to_string(),
            })
        }
        _ => None,
    }
}

struct CardState {
    card: Value,
    kind: String,
    expires_at: Option<Instant>,
    countdown: bool,
    last_refresh: Instant,
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn init_usb_serial() {
    unsafe {
        let cfg = sys::usb_serial_jtag_driver_config_t {
            tx_buffer_size: 4096,
            rx_buffer_size: 2048,
        };
        let _ = sys::usb_serial_jtag_driver_install(&mut { cfg });
        sys::esp_vfs_usb_serial_jtag_use_driver();
    }
}

fn init_buttons() {
    unsafe {
        let mask = (1u64 << BUTTON_PTT) | (1u64 << BUTTON_MUTE) | (1u64 << BUTTON_UNMUTE);
        let cfg = sys::gpio_config_t {
            pin_bit_mask: mask,
            mode: sys::gpio_mode_t_GPIO_MODE_INPUT,
            pull_up_en: sys::gpio_pullup_t_GPIO_PULLUP_ENABLE,
            pull_down_en: sys::gpio_pulldown_t_GPIO_PULLDOWN_DISABLE,
            intr_type: sys::gpio_int_type_t_GPIO_INTR_DISABLE,
        };
        let _ = sys::gpio_config(&cfg);
    }
}

fn btn_pressed(pin: i32) -> bool {
    unsafe { sys::gpio_get_level(pin) == 0 }
}

fn write_usb_line(s: &str) {
    let mut line = String::with_capacity(s.len() + 2);
    line.push_str(s);
    line.push_str("\r\n");
    unsafe {
        let _ = sys::usb_serial_jtag_write_bytes(line.as_ptr() as *const _, line.len(), 0);
    }
}

fn print_status(
    cfg: &RuntimeConfig,
    ip: &str,
    muted: bool,
    mesh_connected: bool,
    card: &Option<CardState>,
) {
    let int_heap = unsafe { sys::esp_get_free_internal_heap_size() };
    let total_heap = unsafe { sys::esp_get_free_heap_size() };
    let psram_free = unsafe { sys::heap_caps_get_free_size(sys::MALLOC_CAP_SPIRAM) };
    let card_kind = card.as_ref().map(|c| c.kind.as_str()).unwrap_or("none");
    write_usb_line(&format!(
        "MAYPHUS_ESP32;mode=thin;wifi={};ip={};ssid={};server={};token={};node_id={};mesh={};muted={};card={};heap_int={};heap={};psram={}",
        if ip.is_empty() { 0 } else { 1 },
        ip,
        cfg.ssid,
        cfg.server_url,
        if cfg.token.is_empty() { 0 } else { 1 },
        cfg.node_id,
        if mesh_connected { 1 } else { 0 },
        if muted { 1 } else { 0 },
        card_kind,
        int_heap,
        total_heap,
        psram_free
    ));
}

fn restore_or_fallback(
    display: &mut Display,
    card_state: &mut Option<CardState>,
    fallback: IndicatorState,
) {
    if matches!(fallback, IndicatorState::Muted | IndicatorState::Setup) {
        display.set_state(fallback);
        return;
    }
    if let Some(cs) = card_state.as_mut() {
        let expired = cs
            .expires_at
            .map(|exp| Instant::now() >= exp)
            .unwrap_or(false);
        if !expired {
            if let Some(rendered) = a2ui::render_card(&cs.card, now_unix_ms()) {
                if display.draw_rgb565_frame(&rendered.rgb565_be).is_ok() {
                    cs.last_refresh = Instant::now();
                    return;
                }
            }
        } else {
            *card_state = None;
        }
    }
    display.clear_card(fallback);
}

fn render_and_show_card(
    envelope: Value,
    display: &mut Display,
    card_state: &mut Option<CardState>,
    fallback: IndicatorState,
) -> bool {
    let Some(rendered) = a2ui::render_card(&envelope, now_unix_ms()) else {
        log::warn!("invalid A2UI v1.0 card payload");
        write_usb_line("ERR;card=invalid_a2ui");
        return false;
    };
    if let Err(e) = display.draw_rgb565_frame(&rendered.rgb565_be) {
        log::warn!("display blit failed: {e}");
        write_usb_line(&format!("ERR;card=blit:{e}"));
        let _ = fallback;
        return false;
    }
    let expires_at = if !rendered.sticky && rendered.ttl_secs > 0 {
        Some(Instant::now() + Duration::from_secs(rendered.ttl_secs))
    } else {
        None
    };
    let kind = rendered.kind.clone();
    write_usb_line(&format!(
        "EVT;card=ok;kind={kind};ttl={};countdown={}",
        rendered.ttl_secs,
        if rendered.countdown { 1 } else { 0 }
    ));
    *card_state = Some(CardState {
        card: envelope,
        kind: rendered.kind,
        expires_at,
        countdown: rendered.countdown,
        last_refresh: Instant::now(),
    });
    true
}

fn connect_mesh(cfg: &RuntimeConfig) -> Option<WsClient> {
    if cfg.server_url.is_empty() {
        return None;
    }
    let url = server_to_ws_url(&cfg.server_url, "/mesh/ws");
    let mut client = match WsClient::connect(&url, &cfg.token, 5_000) {
        Ok(c) => c,
        Err(e) => {
            log::warn!("mesh ws connect failed ({url}): {e}");
            return None;
        }
    };
    let reg = json!({
        "type": "node.register",
        "nodeId": cfg.node_id,
        "displayName": "ESP32 Cube",
        "kind": "esp32",
        "features": ["mic", "speaker", "display", "esp32"],
        "capabilities": ["mic", "speaker", "display", "esp32"],
        "tools": [
            {
                "name": "display_show_card",
                "description": "Show a native device-rendered A2UI v1.0 card on this 240x240 display.",
                "gated": false,
                "voice": false,
                "parameters": {
                    "type": "object",
                    "properties": {
                        "kind": { "type": "string" },
                        "a2ui": { "type": "object" },
                        "sticky": { "type": "boolean" },
                        "ttlSecs": { "type": "number" }
                    },
                    "required": ["a2ui"]
                }
            },
            {
                "name": "display_clear_card",
                "description": "Clear the active card and return this display to pure black.",
                "gated": false,
                "voice": false,
                "parameters": { "type": "object", "properties": {} }
            }
        ]
    });
    if let Err(e) = client.send_text(&reg.to_string()) {
        log::warn!("mesh register failed: {e}");
        return None;
    }
    write_usb_line(&format!("EVT;mesh=connected;node_id={}", cfg.node_id));
    Some(client)
}

fn handle_mesh_text(
    text: &str,
    mesh: &mut WsClient,
    display: &mut Display,
    card_state: &mut Option<CardState>,
    fallback: IndicatorState,
    muted: bool,
) {
    let Ok(msg) = serde_json::from_str::<Value>(text) else {
        return;
    };
    if msg.get("type").and_then(Value::as_str) != Some("tool.call") {
        return;
    }
    let call_id = msg.get("callId").and_then(Value::as_str).unwrap_or("");
    let tool = msg.get("toolName").and_then(Value::as_str).unwrap_or("");
    let (ok, output) = match tool {
        "display_show_card" => {
            let args = msg.get("args").cloned().unwrap_or(Value::Null);
            let is_standby = args.get("kind").and_then(Value::as_str) == Some("standby");
            if muted && is_standby {
                // Keep standby card ready in memory without overwriting the Muted screen.
                let sticky = args.get("sticky").and_then(Value::as_bool).unwrap_or(true);
                let ttl_secs = args.get("ttlSecs").and_then(Value::as_u64).unwrap_or(0);
                let expires_at = if !sticky && ttl_secs > 0 {
                    Some(Instant::now() + Duration::from_secs(ttl_secs))
                } else {
                    None
                };
                *card_state = Some(CardState {
                    card: args,
                    kind: "standby".to_string(),
                    expires_at,
                    countdown: false,
                    last_refresh: Instant::now(),
                });
                (true, "Queued standby card")
            } else {
                let shown = render_and_show_card(args, display, card_state, fallback);
                (shown, if shown { "Shown card" } else { "Invalid A2UI v1.0 card" })
            }
        }
        "display_clear_card" => {
            *card_state = None;
            display.clear_card(fallback);
            (true, "Cleared card")
        }
        _ => (false, "Unsupported tool"),
    };
    let reply = if ok {
        json!({ "type": "tool.result", "callId": call_id, "ok": true, "output": output })
    } else {
        json!({ "type": "tool.result", "callId": call_id, "ok": false, "error": output })
    };
    let _ = mesh.send_text(&reply.to_string());
}

fn run_voice_session(
    cfg: &RuntimeConfig,
    audio: &mut AudioIo,
    display: &mut Display,
    card_state: &mut Option<CardState>,
    ip: &str,
    fallback: IndicatorState,
) {
    if ip.is_empty() || cfg.server_url.is_empty() {
        write_usb_line("ERR;voice_not_ready");
        display.set_state(IndicatorState::Error);
        std::thread::sleep(Duration::from_millis(1200));
        restore_or_fallback(display, card_state, fallback);
        return;
    }

    let url = server_to_ws_url(&cfg.server_url, "/voice/stream");
    CANCEL_PLAYBACK.store(false, Ordering::Relaxed);
    display.set_state(IndicatorState::Connecting);
    write_usb_line(&format!("EVT;voice=connecting;url={url}"));

    let mut ws = match WsClient::connect(&url, &cfg.token, 8_000) {
        Ok(c) => c,
        Err(e) => {
            write_usb_line(&format!("ERR;voice_connect={e}"));
            display.set_state(IndicatorState::Error);
            std::thread::sleep(Duration::from_millis(1200));
            restore_or_fallback(display, card_state, fallback);
            return;
        }
    };

    let start = json!({
        "type": "start",
        "mode": "duplex",
        "threadId": "general",
        "sampleRate": 16000,
        "ttsSampleRate": 24000,
        "vad": true,
        "ambient": false
    });
    if let Err(e) = ws.send_text(&start.to_string()) {
        write_usb_line(&format!("ERR;voice_start={e}"));
        display.set_state(IndicatorState::Error);
        std::thread::sleep(Duration::from_millis(1200));
        restore_or_fallback(display, card_state, fallback);
        return;
    }

    audio.play_chime(660.0, 80);

    let mut ready = false;
    let mut tts_speaking = false;
    let mut end_pending = false;
    let mut turn_card_shown = false;
    let mut had_error = false;
    let mut last_activity = Instant::now();
    let mut last_ptt = true;
    let mut last_mute = btn_pressed(BUTTON_MUTE);
    let mut mic_frame = [0i16; MIC_FRAME_SAMPLES];
    let mut mic_bytes = Vec::with_capacity(MIC_FRAME_SAMPLES * 2);

    loop {
        // Button checks inside active voice session.
        let ptt = btn_pressed(BUTTON_PTT);
        let mute = btn_pressed(BUTTON_MUTE);
        if mute && !last_mute {
            CANCEL_PLAYBACK.store(true, Ordering::Relaxed);
            let _ = ws.send_text(r#"{"type":"stop"}"#);
            break;
        }
        if ptt && !last_ptt {
            if tts_speaking {
                // Single-mic barge-in: stop local speaker and re-arm listening.
                CANCEL_PLAYBACK.store(true, Ordering::Relaxed);
                audio.disable_tx();
                tts_speaking = false;
                end_pending = false;
                let _ = ws.send_text(r#"{"type":"interrupt"}"#);
                if !turn_card_shown {
                    display.set_state(IndicatorState::Listen);
                }
                last_activity = Instant::now();
            } else {
                let _ = ws.send_text(r#"{"type":"stop"}"#);
                break;
            }
        }
        last_ptt = ptt;
        last_mute = mute;

        if last_activity.elapsed() > Duration::from_secs(20) {
            write_usb_line("EVT;voice=idle_timeout");
            let _ = ws.send_text(r#"{"type":"stop"}"#);
            break;
        }

        // Half-duplex single-mic guard: send 16 kHz PCM only when speaker is quiet.
        if ready && !tts_speaking {
            if let Ok(n) = audio.read_mic_pcm16(&mut mic_frame, 15) {
                if n > 0 {
                    mic_bytes.clear();
                    for &s in &mic_frame[..n] {
                        mic_bytes.extend_from_slice(&s.to_le_bytes());
                    }
                    if ws.send_binary(&mic_bytes).is_err() {
                        write_usb_line("EVT;voice=send_closed");
                        break;
                    }
                }
            }
        }

        let timeout_ms = if ready && !tts_speaking { 5 } else { 25 };
        match ws.recv_frame(timeout_ms) {
            Ok(Some(WsEvent::Binary(pcm))) => {
                last_activity = Instant::now();
                tts_speaking = true;
                let show_eq = !turn_card_shown;
                let _ = audio.write_pcm24k_le(&pcm, &CANCEL_PLAYBACK, |lv| {
                    if show_eq {
                        display.set_state(IndicatorState::Speak(lv));
                    }
                });
            }
            Ok(Some(WsEvent::Text(raw))) => {
                last_activity = Instant::now();
                let Ok(frame) = serde_json::from_str::<Value>(&raw) else {
                    continue;
                };
                match frame.get("type").and_then(Value::as_str).unwrap_or("") {
                    "ready" => {
                        ready = true;
                        CANCEL_PLAYBACK.store(false, Ordering::Relaxed);
                        if !turn_card_shown {
                            display.set_state(IndicatorState::Listen);
                        }
                        write_usb_line("EVT;voice=ready");
                    }
                    "speech_started" | "transcript_interim" => {
                        if !tts_speaking && !turn_card_shown {
                            display.set_state(IndicatorState::Listen);
                        }
                    }
                    "transcript_final" => {
                        if !tts_speaking && !turn_card_shown {
                            display.set_state(IndicatorState::Think);
                        }
                    }
                    "tts_start" => {
                        audio.disable_rx();
                        CANCEL_PLAYBACK.store(false, Ordering::Relaxed);
                        tts_speaking = true;
                        if !turn_card_shown {
                            display.set_state(IndicatorState::Speak(0));
                        }
                    }
                    "tts_end" => {
                        audio.flush_and_stop_tx();
                        tts_speaking = false;
                        if frame.get("interrupted").and_then(Value::as_bool) == Some(true) {
                            end_pending = false;
                        }
                        if !turn_card_shown {
                            display.set_state(IndicatorState::Listen);
                        }
                    }
                    "show_card" => {
                        if render_and_show_card(frame, display, card_state, fallback) {
                            turn_card_shown = true;
                        }
                    }
                    "clear_card" => {
                        *card_state = None;
                        turn_card_shown = false;
                        display.clear_card(IndicatorState::Listen);
                    }
                    "end_session" => {
                        end_pending = true;
                    }
                    "turn_done" => {
                        audio.flush_and_stop_tx();
                        tts_speaking = false;
                        if end_pending {
                            break;
                        }
                        if !turn_card_shown {
                            display.set_state(IndicatorState::Listen);
                        }
                    }
                    "error" => {
                        let msg = frame.get("message").and_then(Value::as_str).unwrap_or("error");
                        write_usb_line(&format!("ERR;voice={msg}"));
                        had_error = true;
                        display.set_state(IndicatorState::Error);
                        break;
                    }
                    _ => {}
                }
            }
            Ok(Some(WsEvent::Closed)) => {
                write_usb_line("EVT;voice=closed");
                break;
            }
            Ok(None) => {}
            Err(e) => {
                write_usb_line(&format!("ERR;voice_ws={e}"));
                break;
            }
        }
    }

    audio.flush_and_stop_tx();
    audio.disable_rx();
    ws.send_close();
    if had_error {
        std::thread::sleep(Duration::from_millis(1200));
    }
    if !turn_card_shown || had_error {
        restore_or_fallback(display, card_state, fallback);
    }
    write_usb_line("EVT;voice=ended");
}

fn main() -> Result<()> {
    sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();
    init_usb_serial();
    init_buttons();

    let mut display = Display::init()?;
    let mut audio = AudioIo::init()?;

    let peripherals = Peripherals::take()?;
    let sysloop = EspSystemEventLoop::take()?;
    let nvs_partition = EspDefaultNvsPartition::take()?;

    let mut store = ConfigStore::open(nvs_partition.clone())?;
    let mut cfg = store.load();
    let mut muted = false;
    let mut card_state: Option<CardState> = None;

    let mut _wifi_handle: Option<net::WifiHandle> = None;
    let mut ip = String::new();
    if !cfg.ssid.is_empty() {
        match net::connect_wifi(
            peripherals.modem,
            sysloop,
            nvs_partition,
            &cfg.ssid,
            &cfg.pass,
        ) {
            Ok(wh) => {
                ip = wh.ip.clone();
                _wifi_handle = Some(wh);
                display.set_state(if cfg.server_url.is_empty() {
                    IndicatorState::Setup
                } else {
                    IndicatorState::Idle
                });
            }
            Err(e) => {
                log::error!("Wi-Fi connect failed: {e}");
                display.set_state(IndicatorState::Error);
            }
        }
    } else {
        log::warn!("No Wi-Fi SSID configured; send 'SET ssid <name>' and 'SET pass <pw>' over USB");
        display.set_state(IndicatorState::Setup);
    }

    let mut mesh_ws: Option<WsClient> = None;
    let mut next_mesh_try = Instant::now();
    let mut mesh_hb = Instant::now();
    let mut last_status = Instant::now();
    let mut rx_buf = [0u8; 256];
    let mut line_buf = String::new();
    let mut last_ptt = false;
    let mut last_mute = false;
    let mut last_unmute = false;

    print_status(&cfg, &ip, muted, false, &card_state);

    loop {
        let fallback = if muted {
            IndicatorState::Muted
        } else if ip.is_empty() || cfg.server_url.is_empty() {
            IndicatorState::Setup
        } else {
            IndicatorState::Idle
        };

        // 1. Poll USB-Serial/JTAG non-blockingly.
        let n = unsafe {
            sys::usb_serial_jtag_read_bytes(
                rx_buf.as_mut_ptr() as *mut _,
                rx_buf.len() as u32,
                0,
            )
        };
        if n > 0 {
            let chunk = String::from_utf8_lossy(&rx_buf[..n as usize]);
            for ch in chunk.chars() {
                if ch == '\n' || ch == '\r' {
                    if !line_buf.trim().is_empty() {
                        let cmd_str = std::mem::take(&mut line_buf);
                        if let Some(cmd) = parse_serial_cmd(&cmd_str) {
                            match cmd {
                                SerialCmd::Status => {
                                    print_status(&cfg, &ip, muted, mesh_ws.is_some(), &card_state)
                                }
                                SerialCmd::Set { key, value } => {
                                    match store.set_field(&mut cfg, &key, &value) {
                                        Ok(true) => {
                                            let safe = if matches!(
                                                key.as_str(),
                                                "pass" | "token" | "peer_token"
                                            ) {
                                                "***"
                                            } else {
                                                &value
                                            };
                                            write_usb_line(&format!("OK;set={key};val={safe}"));
                                            if matches!(key.as_str(), "server_url" | "peer_url" | "token" | "peer_token" | "node_id") {
                                                mesh_ws = None;
                                                next_mesh_try = Instant::now();
                                            }
                                        }
                                        Ok(false) => {
                                            write_usb_line(&format!("ERR;unknown_key={key}"))
                                        }
                                        Err(e) => write_usb_line(&format!("ERR;nvs={e}")),
                                    }
                                }
                                SerialCmd::Clear => {
                                    let _ = store.clear_server_config(&mut cfg);
                                    mesh_ws = None;
                                    card_state = None;
                                    display.clear_card(IndicatorState::Setup);
                                    write_usb_line("OK;cleared");
                                }
                                SerialCmd::Mic => match audio.sample_mic_level(600) {
                                    Ok((avg, peak)) => write_usb_line(&format!(
                                        "OK;mic_avg={avg};mic_peak={peak}"
                                    )),
                                    Err(e) => write_usb_line(&format!("ERR;mic={e}")),
                                },
                                SerialCmd::Demo => {
                                    let ok = render_and_show_card(
                                        a2ui::demo_card(),
                                        &mut display,
                                        &mut card_state,
                                        fallback,
                                    );
                                    write_usb_line(&format!(
                                        "OK;demo={}",
                                        if ok { "shown" } else { "error" }
                                    ));
                                }
                                SerialCmd::Voice => {
                                    run_voice_session(
                                        &cfg,
                                        &mut audio,
                                        &mut display,
                                        &mut card_state,
                                        &ip,
                                        fallback,
                                    );
                                }
                                SerialCmd::Reboot => {
                                    write_usb_line("OK;rebooting");
                                    std::thread::sleep(Duration::from_millis(100));
                                    unsafe { sys::esp_restart() };
                                }
                            }
                        } else {
                            write_usb_line("ERR;unknown_cmd");
                        }
                    } else {
                        line_buf.clear();
                    }
                } else if line_buf.len() < 1024 {
                    line_buf.push(ch);
                }
            }
        }

        // 2. Maintain /mesh/ws connection for server-pushed cards.
        if !ip.is_empty() && !cfg.server_url.is_empty() {
            if mesh_ws.is_none() && Instant::now() >= next_mesh_try {
                mesh_ws = connect_mesh(&cfg);
                next_mesh_try = Instant::now() + Duration::from_secs(if mesh_ws.is_some() { 5 } else { 8 });
                mesh_hb = Instant::now();
            }
            if let Some(mut ws) = mesh_ws.take() {
                let mut alive = true;
                match ws.recv_frame(10) {
                    Ok(Some(WsEvent::Text(raw))) => {
                        handle_mesh_text(
                            &raw,
                            &mut ws,
                            &mut display,
                            &mut card_state,
                            fallback,
                            muted,
                        );
                    }
                    Ok(Some(WsEvent::Closed)) => alive = false,
                    Ok(Some(WsEvent::Binary(_))) | Ok(None) => {}
                    Err(e) => {
                        log::warn!("mesh ws error: {e}");
                        alive = false;
                    }
                }
                if alive && mesh_hb.elapsed() >= Duration::from_secs(30) {
                    mesh_hb = Instant::now();
                    let hb = json!({ "type": "node.heartbeat", "nodeId": cfg.node_id });
                    if ws.send_text(&hb.to_string()).is_err() {
                        alive = false;
                    }
                }
                if alive {
                    mesh_ws = Some(ws);
                } else {
                    next_mesh_try = Instant::now() + Duration::from_secs(5);
                    write_usb_line("EVT;mesh=disconnected");
                }
            }
        }

        // 3. Poll physical buttons (active-low).
        let ptt = btn_pressed(BUTTON_PTT);
        let mute_btn = btn_pressed(BUTTON_MUTE);
        let unmute_btn = btn_pressed(BUTTON_UNMUTE);

        if mute_btn && !last_mute {
            muted = true;
            CANCEL_PLAYBACK.store(true, Ordering::Relaxed);
            display.set_state(IndicatorState::Muted);
            write_usb_line("EVT;muted=1");
        }
        if unmute_btn && !last_unmute {
            muted = false;
            CANCEL_PLAYBACK.store(false, Ordering::Relaxed);
            let next_fallback = if ip.is_empty() || cfg.server_url.is_empty() {
                IndicatorState::Setup
            } else {
                IndicatorState::Idle
            };
            restore_or_fallback(&mut display, &mut card_state, next_fallback);
            write_usb_line("EVT;muted=0");
        }
        if ptt && !last_ptt && !muted {
            run_voice_session(
                &cfg,
                &mut audio,
                &mut display,
                &mut card_state,
                &ip,
                fallback,
            );
        }

        last_ptt = ptt;
        last_mute = mute_btn;
        last_unmute = unmute_btn;

        // 4. Expire or re-render live countdown cards locally on device.
        let mut expired = false;
        let mut needs_refresh = false;
        if let Some(cs) = &card_state {
            if let Some(exp) = cs.expires_at {
                if Instant::now() >= exp {
                    expired = true;
                }
            }
            if !expired && cs.countdown && cs.last_refresh.elapsed() >= Duration::from_secs(1) {
                needs_refresh = true;
            }
        }
        if expired {
            card_state = None;
            if !muted {
                display.clear_card(fallback);
            }
        } else if needs_refresh && !muted {
            if let Some(cs) = card_state.as_mut() {
                if let Some(rendered) = a2ui::render_card(&cs.card, now_unix_ms()) {
                    let _ = display.draw_rgb565_frame(&rendered.rgb565_be);
                }
                cs.last_refresh = Instant::now();
            }
        }

        if last_status.elapsed() >= Duration::from_secs(10) {
            last_status = Instant::now();
            print_status(&cfg, &ip, muted, mesh_ws.is_some(), &card_state);
        }

        std::thread::sleep(Duration::from_millis(20));
    }
}
