mod audio;
mod board;
mod config;
mod display;
mod font;
mod net;

use anyhow::Result;
use audio::AudioIo;
use board::{BUTTON_MUTE, BUTTON_PTT, BUTTON_UNMUTE};
use config::{ConfigStore, RuntimeConfig};
use display::{Display, IndicatorState};
use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::peripherals::Peripherals;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_sys as sys;
use mayphus_core::a2ui::{build_notice_surface, build_timer_surface};
use mayphus_core::pipeline::{
    call_peer_tool, encode_wav_16k_mono, pull_peer_memories, run_text_turn, speak_text,
    transcribe_wav, ChatMsg, PipelineHost, PipelineState,
};
use mayphus_core::scm::{format_local_time, load_embedded_program, ScmProgram, BUILD_PROFILE};
use mayphus_core::timers::LocalTimerStore;
use mayphus_core::weather::fetch_weather_with;
use net::EspHttpTransport;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const TZ_OFFSET_SECS: i64 = 28_800; // UTC+8
const NODE_ID: &str = "esp32-cube";

static CANCEL_PLAYBACK: AtomicBool = AtomicBool::new(false);

enum SerialCmd {
    Status,
    Set { key: String, value: String },
    Say(String),
    Tts(String),
    Mic,
    Card(String),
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
        "CLEAR" => Some(SerialCmd::Clear),
        "REBOOT" => Some(SerialCmd::Reboot),
        "SET" => {
            let (k, v) = rest.split_once(' ')?;
            Some(SerialCmd::Set {
                key: k.trim().to_ascii_lowercase(),
                value: v.trim().to_string(),
            })
        }
        "SAY" if !rest.is_empty() => Some(SerialCmd::Say(rest.to_string())),
        "TTS" if !rest.is_empty() => Some(SerialCmd::Tts(rest.to_string())),
        "CARD" if !rest.is_empty() => Some(SerialCmd::Card(rest.to_string())),
        _ => None,
    }
}

struct EspHost<'a> {
    cfg: &'a mut RuntimeConfig,
    store: &'a mut ConfigStore,
    timers: &'a mut LocalTimerStore,
    audio: &'a mut AudioIo,
    display: &'a mut Display,
    now_ms: i64,
}

impl<'a> PipelineHost for EspHost<'a> {
    fn on_state(&mut self, state: PipelineState) {
        match state {
            PipelineState::Thinking => self.display.set_state(IndicatorState::Think),
            PipelineState::Speaking => self.display.set_state(IndicatorState::Speak(0)),
        }
    }

    fn on_card(&mut self, card: &Value) {
        if let Some(kind) = self.display.show_a2ui_card(card, self.now_ms) {
            write_usb_line(&format!("EVT;card={kind}"));
        }
    }

    fn on_pcm24k(&mut self, samples: &[i16]) -> bool {
        let disp = &mut *self.display;
        let has_card = disp.active_card_kind().is_some();
        self.audio
            .write_pcm24k(samples, &CANCEL_PLAYBACK, |lv| {
                if !has_card {
                    disp.set_state(IndicatorState::Speak(lv));
                }
            })
            .unwrap_or(false)
    }

    fn flush_audio(&mut self) {
        self.audio.flush_and_stop_tx();
    }

    fn exec_tool(&mut self, name: &str, args: &Value) -> Value {
        match name {
            "timer" => {
                let action = args.get("action").and_then(Value::as_str).unwrap_or("list");
                match action {
                    "set" => {
                        let kind = args.get("kind").and_then(Value::as_str).unwrap_or("timer");
                        let label = args.get("label").and_then(Value::as_str).unwrap_or("Timer");
                        let secs = args
                            .get("in_seconds")
                            .and_then(Value::as_u64)
                            .unwrap_or(60)
                            .max(1);
                        let rec = self.timers.set(kind, label, secs, self.now_ms);
                        json!({ "ok": true, "timer": rec })
                    }
                    "cancel" => {
                        let q = args.get("query").and_then(Value::as_str).unwrap_or("all");
                        let removed = self.timers.cancel(q);
                        self.display.clear_card(IndicatorState::Idle);
                        json!({ "ok": true, "removed": removed })
                    }
                    _ => {
                        let list: Vec<Value> = self
                            .timers
                            .list()
                            .iter()
                            .map(|t| {
                                let rem = ((t.fire_at_ms - self.now_ms) / 1000).max(0);
                                json!({ "id": t.id, "label": t.label, "remaining_seconds": rem })
                            })
                            .collect();
                        json!({ "ok": true, "timers": list })
                    }
                }
            }
            "weather" => {
                let city = args
                    .get("city")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&self.cfg.city);
                let mut wx_http = EspHttpTransport::new();
                match fetch_weather_with(&mut wx_http, city) {
                    Ok(v) => v,
                    Err(e) => json!({ "ok": false, "city": city, "error": e }),
                }
            }
            "memory_write" => {
                let note = args.get("note").and_then(Value::as_str).unwrap_or("").trim();
                if note.is_empty() {
                    return json!({ "ok": false, "error": "empty note" });
                }
                if !self
                    .cfg
                    .memories
                    .iter()
                    .any(|m| m.eq_ignore_ascii_case(note))
                {
                    self.cfg.memories.push(note.to_string());
                    let _ = self.store.save_memories(&self.cfg.memories);
                }
                if !self.cfg.peer_url.trim().is_empty() {
                    let mut peer_http = EspHttpTransport::new();
                    let _ = call_peer_tool(
                        &mut peer_http,
                        &self.cfg.peer_url,
                        &self.cfg.peer_token,
                        "memory_write",
                        args,
                    );
                }
                json!({ "ok": true, "saved": note })
            }
            "tv_control" | "tv_play" | "delegate" => {
                let mut peer_http = EspHttpTransport::new();
                call_peer_tool(
                    &mut peer_http,
                    &self.cfg.peer_url,
                    &self.cfg.peer_token,
                    name,
                    args,
                )
            }
            other => json!({ "ok": false, "error": format!("unknown tool: {other}") }),
        }
    }

    fn is_cancelled(&self) -> bool {
        CANCEL_PLAYBACK.load(Ordering::Relaxed)
    }

    fn on_log(&mut self, msg: &str) {
        log::info!("{msg}");
    }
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

fn print_status(cfg: &RuntimeConfig, ip: &str, muted: bool, timers: &LocalTimerStore, display: &Display) {
    let int_heap = unsafe { sys::esp_get_free_internal_heap_size() };
    let total_heap = unsafe { sys::esp_get_free_heap_size() };
    let psram_free = unsafe { sys::heap_caps_get_free_size(sys::MALLOC_CAP_SPIRAM) };
    let key_set = if cfg.api_key.is_empty() { 0 } else { 1 };
    let wifi_ok = if ip.is_empty() { 0 } else { 1 };
    let card = display.active_card_kind().unwrap_or("none");
    write_usb_line(&format!(
        "MAYPHUS_ESP32;core=unified;profile={};wifi={};ip={};ssid={};api_key={};peer={};asr={};llm={};tts={};voice={};city={};muted={};card={};mem={};timers={};heap_int={};heap={};psram={}",
        BUILD_PROFILE,
        wifi_ok,
        ip,
        cfg.ssid,
        key_set,
        cfg.peer_url,
        cfg.asr_model,
        cfg.llm_model,
        cfg.tts_model,
        cfg.voice,
        cfg.city,
        if muted { 1 } else { 0 },
        card,
        cfg.memories.len(),
        timers.list().len(),
        int_heap,
        total_heap,
        psram_free
    ));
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

    let prog = load_embedded_program();
    let default_city = prog
        .facts
        .get("city")
        .map(String::as_str)
        .unwrap_or("Hangzhou");
    let mut store = ConfigStore::open(nvs_partition.clone())?;
    let mut cfg = store.load(default_city);
    let mut timers = LocalTimerStore::new(NODE_ID);
    let mut history: Vec<ChatMsg> = Vec::new();
    let mut dashscope_http = EspHttpTransport::new();
    let mut muted = false;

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
                if !cfg.peer_url.trim().is_empty() {
                    let mut peer_http = EspHttpTransport::new();
                    match pull_peer_memories(&mut peer_http, &cfg.peer_url, &cfg.peer_token, 20) {
                        Ok(mems) if !mems.is_empty() => {
                            cfg.memories = mems;
                            let _ = store.save_memories(&cfg.memories);
                            write_usb_line(&format!("EVT;mem_sync={}", cfg.memories.len()));
                        }
                        Ok(_) => {}
                        Err(e) => log::warn!("peer memory sync skipped: {e}"),
                    }
                }
                display.set_state(IndicatorState::Idle);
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

    print_status(&cfg, &ip, muted, &timers, &display);

    let mut rx_buf = [0u8; 256];
    let mut line_buf = String::new();
    let mut last_status = Instant::now();
    let mut last_ptt = false;
    let mut last_mute = false;
    let mut last_unmute = false;

    loop {
        let now_ms = net::now_unix_ms();

        // 1. Poll USB-Serial/JTAG non-blockingly for provisioning/test commands.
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
                        handle_serial_cmd(
                            &cmd_str,
                            &mut cfg,
                            &mut store,
                            &prog,
                            &mut history,
                            &mut timers,
                            &mut audio,
                            &mut display,
                            &mut dashscope_http,
                            &ip,
                            muted,
                        );
                    } else {
                        line_buf.clear();
                    }
                } else if line_buf.len() < 1024 {
                    line_buf.push(ch);
                }
            }
        }

        // 2. Poll buttons (active-low).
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
            display.clear_card(if ip.is_empty() {
                IndicatorState::Setup
            } else {
                IndicatorState::Idle
            });
            write_usb_line("EVT;muted=0");
        }
        if ptt && !last_ptt && !muted {
            run_voice_turn(
                &mut cfg,
                &mut store,
                &prog,
                &mut history,
                &mut timers,
                &mut audio,
                &mut display,
                &mut dashscope_http,
                &ip,
            );
        }

        last_ptt = ptt;
        last_mute = mute_btn;
        last_unmute = unmute_btn;

        // 3. Fire due timers with shared A2UI fired timer card + chime + TTS.
        for rec in timers.pop_due(now_ms) {
            write_usb_line(&format!("EVT;timer_due={}", rec.label));
            let card = build_timer_surface(&rec, now_ms, TZ_OFFSET_SECS, true);
            display.show_a2ui_card(&card, now_ms);
            audio.play_chime(880.0, 180);
            audio.play_chime(1174.0, 220);
            if !cfg.api_key.is_empty() && !ip.is_empty() && !muted {
                CANCEL_PLAYBACK.store(false, Ordering::Relaxed);
                let msg = format!("时间到了，{}。", rec.label);
                let p_cfg = cfg.pipeline_config();
                let mut host = EspHost {
                    cfg: &mut cfg,
                    store: &mut store,
                    timers: &mut timers,
                    audio: &mut audio,
                    display: &mut display,
                    now_ms,
                };
                let _ = speak_text(&mut dashscope_http, &p_cfg, &msg, &mut host);
            }
        }

        // 4. Refresh live A2UI countdown timer / auto-expire cards back to quiet black Idle.
        let fallback = if muted {
            IndicatorState::Muted
        } else if ip.is_empty() {
            IndicatorState::Setup
        } else {
            IndicatorState::Idle
        };
        display.tick(now_ms, fallback);

        if last_status.elapsed() >= Duration::from_secs(10) {
            last_status = Instant::now();
            print_status(&cfg, &ip, muted, &timers, &display);
        }

        std::thread::sleep(Duration::from_millis(20));
    }
}

fn current_local_time_label() -> String {
    let secs = net::now_unix_ms() / 1000;
    if secs < 1_700_000_000 {
        String::new()
    } else {
        format_local_time(secs, TZ_OFFSET_SECS)
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_serial_cmd(
    raw: &str,
    cfg: &mut RuntimeConfig,
    store: &mut ConfigStore,
    prog: &ScmProgram,
    history: &mut Vec<ChatMsg>,
    timers: &mut LocalTimerStore,
    audio: &mut AudioIo,
    display: &mut Display,
    http: &mut EspHttpTransport,
    ip: &str,
    muted: bool,
) {
    let Some(cmd) = parse_serial_cmd(raw) else {
        write_usb_line("ERR;unknown_cmd");
        return;
    };
    let now_ms = net::now_unix_ms();
    match cmd {
        SerialCmd::Status => print_status(cfg, ip, muted, timers, display),
        SerialCmd::Set { key, value } => match store.set_field(cfg, &key, &value) {
            Ok(true) => {
                let safe = if matches!(key.as_str(), "api_key" | "pass" | "peer_token") {
                    "***"
                } else {
                    &value
                };
                write_usb_line(&format!("OK;set={key};val={safe}"));
            }
            Ok(false) => write_usb_line(&format!("ERR;unknown_key={key}")),
            Err(e) => write_usb_line(&format!("ERR;nvs={e}")),
        },
        SerialCmd::Clear => {
            history.clear();
            let _ = store.clear_memories(cfg);
            timers.cancel("all");
            display.clear_card(if muted { IndicatorState::Muted } else { IndicatorState::Idle });
            write_usb_line("OK;cleared");
        }
        SerialCmd::Card(text) => {
            let card = build_notice_surface("notice", "Mayphus", &text, "", "#3B82F6", 15);
            display.show_a2ui_card(&card, now_ms);
            write_usb_line("OK;card=notice");
        }
        SerialCmd::Mic => match audio.sample_mic_level(600) {
            Ok((avg, peak)) => write_usb_line(&format!("OK;mic_avg={avg};mic_peak={peak}")),
            Err(e) => write_usb_line(&format!("ERR;mic={e}")),
        },
        SerialCmd::Tts(text) => {
            if ip.is_empty() || cfg.api_key.is_empty() {
                write_usb_line("ERR;not_ready");
                return;
            }
            CANCEL_PLAYBACK.store(false, Ordering::Relaxed);
            let p_cfg = cfg.pipeline_config();
            let mut host = EspHost {
                cfg,
                store,
                timers,
                audio,
                display,
                now_ms,
            };
            match speak_text(http, &p_cfg, &text, &mut host) {
                Ok(done) => write_usb_line(&format!("OK;tts={}", if done { "done" } else { "cancelled" })),
                Err(e) => write_usb_line(&format!("ERR;tts={e}")),
            }
            display.set_state(if muted { IndicatorState::Muted } else { IndicatorState::Idle });
        }
        SerialCmd::Say(text) => {
            if ip.is_empty() || cfg.api_key.is_empty() {
                write_usb_line("ERR;not_ready");
                return;
            }
            CANCEL_PLAYBACK.store(false, Ordering::Relaxed);
            let t0 = Instant::now();
            let p_cfg = cfg.pipeline_config();
            let memories = cfg.memories.clone();
            let local_time = current_local_time_label();
            let mut host = EspHost {
                cfg,
                store,
                timers,
                audio,
                display,
                now_ms,
            };
            match run_text_turn(
                http,
                &p_cfg,
                prog,
                NODE_ID,
                &local_time,
                now_ms,
                TZ_OFFSET_SECS,
                &memories,
                history,
                &text,
                &mut host,
            ) {
                Ok(reply) => {
                    let ms = t0.elapsed().as_millis();
                    if let Some(rid) = reply.strip_prefix("reflex:") {
                        audio.play_chime(1046.0, 70);
                        write_usb_line(&format!("EVT;reflex={rid}"));
                    }
                    write_usb_line(&format!("OK;say_ms={ms};reply={reply}"));
                }
                Err(e) => {
                    display.set_state(IndicatorState::Error);
                    write_usb_line(&format!("ERR;say={e}"));
                }
            }
            display.set_state(if muted { IndicatorState::Muted } else { IndicatorState::Idle });
        }
        SerialCmd::Reboot => {
            write_usb_line("OK;rebooting");
            std::thread::sleep(Duration::from_millis(100));
            unsafe { sys::esp_restart() };
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_voice_turn(
    cfg: &mut RuntimeConfig,
    store: &mut ConfigStore,
    prog: &ScmProgram,
    history: &mut Vec<ChatMsg>,
    timers: &mut LocalTimerStore,
    audio: &mut AudioIo,
    display: &mut Display,
    http: &mut EspHttpTransport,
    ip: &str,
) {
    if ip.is_empty() || cfg.api_key.is_empty() {
        write_usb_line("ERR;voice_not_ready");
        display.set_state(IndicatorState::Error);
        return;
    }

    CANCEL_PLAYBACK.store(false, Ordering::Relaxed);
    audio.play_chime(660.0, 90);
    display.set_state(IndicatorState::Listen);

    let pcm = match audio.record_utterance(&CANCEL_PLAYBACK) {
        Ok(p) => p,
        Err(e) => {
            write_usb_line(&format!("ERR;record={e}"));
            display.set_state(IndicatorState::Error);
            return;
        }
    };
    if pcm.is_empty() {
        write_usb_line("EVT;no_speech");
        display.set_state(IndicatorState::Idle);
        return;
    }

    display.set_state(IndicatorState::Think);
    let t0 = Instant::now();
    let wav = encode_wav_16k_mono(&pcm);
    let p_cfg = cfg.pipeline_config();
    let text = match transcribe_wav(http, &p_cfg, &wav) {
        Ok(t) => t,
        Err(e) => {
            write_usb_line(&format!("ERR;asr={e}"));
            display.set_state(IndicatorState::Error);
            return;
        }
    };
    let asr_ms = t0.elapsed().as_millis();
    write_usb_line(&format!("EVT;asr_ms={asr_ms};text={text}"));
    if text.trim().is_empty() {
        display.set_state(IndicatorState::Idle);
        return;
    }

    let now_ms = net::now_unix_ms();
    let memories = cfg.memories.clone();
    let local_time = current_local_time_label();
    let mut host = EspHost {
        cfg,
        store,
        timers,
        audio,
        display,
        now_ms,
    };
    match run_text_turn(
        http,
        &p_cfg,
        prog,
        NODE_ID,
        &local_time,
        now_ms,
        TZ_OFFSET_SECS,
        &memories,
        history,
        &text,
        &mut host,
    ) {
        Ok(reply) => {
            let total_ms = t0.elapsed().as_millis();
            if let Some(rid) = reply.strip_prefix("reflex:") {
                audio.play_chime(1046.0, 70);
                write_usb_line(&format!("EVT;reflex={rid}"));
            }
            write_usb_line(&format!("EVT;turn_ms={total_ms};reply={reply}"));
            display.set_state(IndicatorState::Idle);
        }
        Err(e) => {
            write_usb_line(&format!("ERR;llm={e}"));
            display.set_state(IndicatorState::Error);
        }
    }
}
