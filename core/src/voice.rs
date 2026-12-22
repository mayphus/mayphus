use crate::devices::ha_call_service;
use crate::gemini::{
    build_gemini_live_setup_with_resumption, synthesize_session_memory_updates, MemoryUpdate,
    TextLlmConfig, DEFAULT_GEMINI_LIVE_WS,
};
use crate::mesh::{
    broadcast_and_sync_episodes, broadcast_and_sync_memories, broadcast_and_sync_messages,
    broadcast_brain_updated, call_peer_tool, call_peer_tool_with_timeout,
};
use crate::node::{
    is_authorized, now_unix_ms, reload_brain, scm_ctx, unauthorized_response, ws_msg_to_json,
    AppState, NodeDiagnostics,
};
use crate::scm::{
    build_voice_instructions_with_context, eval_scm_block_with_prog, eval_scm_string_with_prog,
    eval_scm_tool_with_prog, format_local_time, match_reflex, push_scm_to_peer,
    remove_top_level_form, save_mayphus_scm, upsert_top_level_form, ScmProgram, ScmTool,
};
use crate::store::EpisodeInput;
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    http::HeaderMap,
    response::IntoResponse,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{mpsc, oneshot, RwLock};
use tokio_tungstenite::{
    connect_async, tungstenite::Message as TgMessage, MaybeTlsStream, WebSocketStream,
};

pub async fn handle_voice_ws(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    ws.on_upgrade(|socket| voice_ws_loop(socket, state))
        .into_response()
}

pub(crate) async fn sync_brain_to_peers(state: &AppState, rev: &str) {
    let custom = crate::scm::read_custom_scm_source(&state.config.data_dir);
    let _ = state.store.kv_set("scm:last_synced", &custom);
    broadcast_brain_updated(state, rev).await;
    for peer in &state.config.peers {
        let _ = push_scm_to_peer(&state.http, &state.config.data_dir, peer, &state.config.admin_token).await;
    }
}

struct VoiceSessionGuard(Arc<RwLock<NodeDiagnostics>>);

impl VoiceSessionGuard {
    async fn enter(diag: Arc<RwLock<NodeDiagnostics>>) -> Self {
        diag.write().await.active_voice_sessions += 1;
        Self(diag)
    }
}

impl Drop for VoiceSessionGuard {
    fn drop(&mut self) {
        if let Ok(mut g) = self.0.try_write() {
            g.active_voice_sessions = g.active_voice_sessions.saturating_sub(1);
        } else {
            let diag = self.0.clone();
            tokio::spawn(async move {
                let mut g = diag.write().await;
                g.active_voice_sessions = g.active_voice_sessions.saturating_sub(1);
            });
        }
    }
}

const HA_FEATURE_PAUSE: u64 = 1;
const HA_FEATURE_VOLUME_SET: u64 = 4;
const HA_FEATURE_VOLUME_MUTE: u64 = 8;

fn media_duck_enabled() -> bool {
    match std::env::var("MAYPHUS_DUCK_MEDIA") {
        Ok(v) => !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"),
        Err(_) => true,
    }
}

#[derive(Debug, Clone, PartialEq)]
enum HaMediaDuckAction {
    DuckVolume {
        entity_id: String,
        target: f64,
        prev: f64,
    },
    Mute {
        entity_id: String,
    },
    Pause {
        entity_id: String,
    },
}

fn plan_ha_media_ducks(states: &[Value]) -> Vec<HaMediaDuckAction> {
    let mut actions = Vec::new();
    for s in states {
        let Some(entity_id) = s.get("entity_id").and_then(|v| v.as_str()) else {
            continue;
        };
        if !entity_id.starts_with("media_player.") {
            continue;
        }
        if s.get("state").and_then(|v| v.as_str()) != Some("playing") {
            continue;
        }
        let attrs = s.get("attributes");
        if attrs
            .and_then(|a| a.get("is_volume_muted"))
            .and_then(|v| v.as_bool())
            == Some(true)
        {
            continue;
        }
        let sf = attrs
            .and_then(|a| a.get("supported_features"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let vol = attrs
            .and_then(|a| a.get("volume_level"))
            .and_then(|v| v.as_f64());

        if (sf & HA_FEATURE_VOLUME_SET) != 0 {
            if let Some(prev) = vol.filter(|v| *v > 0.15) {
                let target = (prev * 0.25).clamp(0.05, 0.15);
                actions.push(HaMediaDuckAction::DuckVolume {
                    entity_id: entity_id.to_string(),
                    target,
                    prev,
                });
                continue;
            }
        }
        if (sf & HA_FEATURE_VOLUME_MUTE) != 0 {
            actions.push(HaMediaDuckAction::Mute {
                entity_id: entity_id.to_string(),
            });
        } else if (sf & HA_FEATURE_PAUSE) != 0 {
            actions.push(HaMediaDuckAction::Pause {
                entity_id: entity_id.to_string(),
            });
        }
    }
    actions
}

pub fn should_suppress_tv_duck_restore_tool(name: &str) -> bool {
    matches!(
        name,
        "tv_stop" | "tv_pause" | "tv_play_pause" | "tv_calm" | "tv_play" | "tv_next" | "tv_resume"
    )
}

pub fn should_suppress_tv_duck_restore_reflex(id: &str) -> bool {
    matches!(
        id,
        "tv-stop" | "tv-pause" | "tv-resume" | "tv-play-pause" | "tv-next"
    )
}

fn should_suppress_ha_duck_restore_tool(name: &str, args: &Value) -> bool {
    if name != "ha_service" {
        return false;
    }
    let domain = args.get("domain").and_then(|v| v.as_str()).unwrap_or("");
    let service = args.get("service").and_then(|v| v.as_str()).unwrap_or("");
    domain == "media_player"
        && matches!(
            service,
            "media_pause" | "media_stop" | "turn_off" | "media_play_pause" | "volume_mute" | "media_play"
        )
}

fn should_restore_ducked_tv_from_status(status: &Value) -> bool {
    let data = status
        .get("output")
        .or_else(|| status.get("result"))
        .unwrap_or(status);
    let active = data.get("active").and_then(|v| v.as_bool()) == Some(true);
    let playing = data.get("playing").and_then(|v| v.as_bool()) == Some(true);
    active && !playing
}

struct MediaDuckState {
    paused_peers: Vec<String>,
    ha_actions: Vec<HaMediaDuckAction>,
}

struct MediaDuckGuard {
    task: Option<tokio::task::JoinHandle<MediaDuckState>>,
    state: Option<AppState>,
    suppress_tv: Arc<std::sync::atomic::AtomicBool>,
    suppress_ha: Arc<std::sync::atomic::AtomicBool>,
}

impl MediaDuckGuard {
    fn suppress_tv_restore(&self) {
        self.suppress_tv
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    fn suppress_ha_restore(&self) {
        self.suppress_ha
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    fn start(state: AppState) -> Self {
        let suppress_tv = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let suppress_ha = Arc::new(std::sync::atomic::AtomicBool::new(false));
        if !media_duck_enabled() {
            return Self {
                task: None,
                state: None,
                suppress_tv,
                suppress_ha,
            };
        }
        let s = state.clone();
        let task = tokio::spawn(async move {
            let mut paused_peers = Vec::new();
            let mut ha_actions = Vec::new();
            let duck_timeout = Duration::from_millis(1200);

            let tv_peers: Vec<String> = {
                let peers = s.peers.read().await;
                peers
                    .iter()
                    .filter_map(|(id, meta)| {
                        let tools = meta.get("tools")?.as_array()?;
                        let has = |want: &str| {
                            tools
                                .iter()
                                .any(|t| t.get("name").and_then(|v| v.as_str()) == Some(want))
                        };
                        if has("tv_status") && has("tv_pause") && has("tv_resume") {
                            Some(id.clone())
                        } else {
                            None
                        }
                    })
                    .collect()
            };

            for peer_id in tv_peers {
                let status = call_peer_tool_with_timeout(
                    &s,
                    &peer_id,
                    "tv_status",
                    &json!({}),
                    duck_timeout,
                )
                .await;
                let data = status
                    .get("output")
                    .or_else(|| status.get("result"))
                    .unwrap_or(&status);
                let playing = data.get("playing").and_then(|v| v.as_bool()) == Some(true);
                let paused = data.get("paused").and_then(|v| v.as_bool()) == Some(true);
                if playing && !paused {
                    let res = call_peer_tool_with_timeout(
                        &s,
                        &peer_id,
                        "tv_pause",
                        &json!({}),
                        duck_timeout,
                    )
                    .await;
                    if res.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                        paused_peers.push(peer_id);
                    }
                }
            }

            let ha_url = s.config.ha_url.trim().trim_end_matches('/');
            let ha_token = s.config.ha_token.trim();
            if !ha_url.is_empty() && !ha_token.is_empty() {
                let resp = s
                    .http
                    .get(format!("{ha_url}/api/states"))
                    .bearer_auth(ha_token)
                    .timeout(duck_timeout)
                    .send()
                    .await;
                if let Ok(r) = resp {
                    if r.status().is_success() {
                        if let Ok(states) = r.json::<Vec<Value>>().await {
                            for action in plan_ha_media_ducks(&states) {
                                let (service, entity_id, data) = match &action {
                                    HaMediaDuckAction::DuckVolume {
                                        entity_id, target, ..
                                    } => (
                                        "volume_set",
                                        entity_id.as_str(),
                                        Some(json!({ "volume_level": target })),
                                    ),
                                    HaMediaDuckAction::Mute { entity_id } => (
                                        "volume_mute",
                                        entity_id.as_str(),
                                        Some(json!({ "is_volume_muted": true })),
                                    ),
                                    HaMediaDuckAction::Pause { entity_id } => {
                                        ("media_pause", entity_id.as_str(), None)
                                    }
                                };
                                let call = ha_call_service(
                                    &s.http,
                                    ha_url,
                                    ha_token,
                                    "media_player",
                                    service,
                                    Some(entity_id),
                                    data.as_ref(),
                                );
                                if matches!(tokio::time::timeout(duck_timeout, call).await, Ok(Ok(_))) {
                                    ha_actions.push(action);
                                }
                            }
                        }
                    }
                }
            }

            if !paused_peers.is_empty() || !ha_actions.is_empty() {
                tracing::info!(
                    "voice media duck: peers={:?} ha={:?}",
                    paused_peers,
                    ha_actions
                );
            }
            MediaDuckState {
                paused_peers,
                ha_actions,
            }
        });
        Self {
            task: Some(task),
            state: Some(state),
            suppress_tv,
            suppress_ha,
        }
    }
}

impl Drop for MediaDuckGuard {
    fn drop(&mut self) {
        let Some(task) = self.task.take() else { return };
        let Some(s) = self.state.take() else { return };
        let suppress_tv = self.suppress_tv.clone();
        let suppress_ha = self.suppress_ha.clone();
        tokio::spawn(async move {
            let Ok(ducked) = task.await else { return };
            if ducked.paused_peers.is_empty() && ducked.ha_actions.is_empty() {
                return;
            }
            let restore_timeout = Duration::from_millis(1500);
            let tv_suppressed = suppress_tv.load(std::sync::atomic::Ordering::Relaxed);
            let ha_suppressed = suppress_ha.load(std::sync::atomic::Ordering::Relaxed);
            let mut restored_peers = Vec::new();
            let mut skipped_peers = Vec::new();
            for peer_id in &ducked.paused_peers {
                if tv_suppressed {
                    skipped_peers.push((peer_id.clone(), "suppressed"));
                    continue;
                }
                let status = call_peer_tool_with_timeout(
                    &s,
                    peer_id,
                    "tv_status",
                    &json!({}),
                    restore_timeout,
                )
                .await;
                if !should_restore_ducked_tv_from_status(&status) {
                    skipped_peers.push((peer_id.clone(), "not_paused"));
                    continue;
                }
                let _ = call_peer_tool_with_timeout(
                    &s,
                    peer_id,
                    "tv_resume",
                    &json!({}),
                    restore_timeout,
                )
                .await;
                restored_peers.push(peer_id.clone());
            }
            let mut restored_ha = 0usize;
            if !ha_suppressed {
                let ha_url = s.config.ha_url.trim().trim_end_matches('/');
                let ha_token = s.config.ha_token.trim();
                if !ha_url.is_empty() && !ha_token.is_empty() {
                    for action in &ducked.ha_actions {
                        let (service, entity_id, data) = match action {
                            HaMediaDuckAction::DuckVolume {
                                entity_id, prev, ..
                            } => (
                                "volume_set",
                                entity_id.as_str(),
                                Some(json!({ "volume_level": prev })),
                            ),
                            HaMediaDuckAction::Mute { entity_id } => (
                                "volume_mute",
                                entity_id.as_str(),
                                Some(json!({ "is_volume_muted": false })),
                            ),
                            HaMediaDuckAction::Pause { entity_id } => {
                                ("media_play", entity_id.as_str(), None)
                            }
                        };
                        let call = ha_call_service(
                            &s.http,
                            ha_url,
                            ha_token,
                            "media_player",
                            service,
                            Some(entity_id),
                            data.as_ref(),
                        );
                        if tokio::time::timeout(restore_timeout, call).await.is_ok() {
                            restored_ha += 1;
                        }
                    }
                }
            }
            tracing::info!(
                "voice media restore: restored_peers={:?} skipped_peers={:?} restored_ha={} ha_suppressed={}",
                restored_peers,
                skipped_peers,
                restored_ha,
                ha_suppressed
            );
        });
    }
}

pub(crate) fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub fn voice_mode_directive(mode: &str) -> Option<(&'static str, &'static str)> {
    match mode.trim().to_ascii_lowercase().as_str() {
        "default" | "normal" | "assistant" => Some(("default", "")),
        "brief" | "concise" | "short" => Some((
            "brief",
            "Reply in a single ultra-concise spoken sentence with direct facts and zero filler.",
        )),
        "storyteller" | "story" => Some((
            "storyteller",
            "Adopt a warm, vivid, imaginative storytelling tone. Take your time with flowing spoken paragraphs.",
        )),
        "tutor" | "teacher" | "explain" => Some((
            "tutor",
            "Act as a patient, encouraging teacher. Break concepts down step by step and check understanding naturally.",
        )),
        "playful" | "fun" | "witty" => Some((
            "playful",
            "Be witty, warm, and light-hearted with natural banter while staying accurate and helpful.",
        )),
        "calm" | "gentle" | "soothing" => Some((
            "calm",
            "Speak gently, softly, and unhurriedly in a soothing, reassuring tone.",
        )),
        _ => None,
    }
}

pub fn resolve_voice_speed(speed_arg: Option<&Value>, current: f32) -> Option<f32> {
    let val = speed_arg?;
    if let Some(n) = val.as_f64() {
        if n.is_finite() {
            return Some((n as f32).clamp(0.65, 1.4));
        }
    }
    if let Some(s) = val.as_str() {
        let lower = s.trim().to_ascii_lowercase();
        if let Ok(n) = lower.parse::<f32>() {
            if n.is_finite() {
                return Some(n.clamp(0.65, 1.4));
            }
        }
        return match lower.as_str() {
            "slower" | "slow" => Some((current - 0.12).clamp(0.65, 1.4)),
            "normal" | "default" | "reset" => Some(0.85),
            "faster" | "fast" => Some((current + 0.12).clamp(0.65, 1.4)),
            _ => None,
        };
    }
    None
}

pub fn encode_realtime_image_frame(data_b64: &str, mime_type: &str) -> Result<String, String> {
    let clean_mime = mime_type.trim().to_ascii_lowercase();
    if !matches!(clean_mime.as_str(), "image/jpeg" | "image/png") {
        return Err(format!("unsupported image mimeType '{mime_type}' (use image/jpeg or image/png)"));
    }
    let clean_data = data_b64.trim();
    if clean_data.is_empty() {
        return Err("image data is empty".into());
    }
    if clean_data.len() > 2_800_000 {
        return Err("image payload exceeds 2 MB limit".into());
    }
    Ok(json!({
        "realtimeInput": {
            "video": {
                "mimeType": clean_mime,
                "data": clean_data
            }
        }
    })
    .to_string())
}

fn wrap_svg_lines(text: &str, max_width_units: usize, max_lines: usize) -> Vec<String> {
    let clean: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() || max_lines == 0 {
        return vec![];
    }
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut width = 0usize;
    let char_w = |c: char| if c.is_ascii() { 1 } else { 2 };

    for ch in clean.chars() {
        let w = char_w(ch);
        if width + w > max_width_units && !current.is_empty() {
            if let Some(sp) = current.rfind(' ') {
                if sp > current.len() / 2 {
                    let tail = current[sp + 1..].to_string();
                    current.truncate(sp);
                    lines.push(current.trim_end().to_string());
                    if lines.len() == max_lines {
                        if let Some(last) = lines.last_mut() {
                            last.push_str("...");
                        }
                        return lines;
                    }
                    width = tail.chars().map(char_w).sum();
                    current = tail;
                    if !(ch == ' ' && current.is_empty()) {
                        current.push(ch);
                        width += w;
                    }
                    continue;
                }
            }
            lines.push(current.trim_end().to_string());
            if lines.len() == max_lines {
                if let Some(last) = lines.last_mut() {
                    last.push_str("...");
                }
                return lines;
            }
            current.clear();
            width = 0;
            if ch == ' ' {
                continue;
            }
        }
        current.push(ch);
        width += w;
    }
    if !current.trim().is_empty() && lines.len() < max_lines {
        lines.push(current.trim().to_string());
    }
    lines
}

fn build_search_card(res: &Value) -> Option<Value> {
    let data = res.get("result").unwrap_or(res);
    let query = data.get("query").and_then(|v| v.as_str()).unwrap_or("").trim();
    let mut body_text = data
        .get("answer")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let results = data
        .get("results")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if body_text.is_empty() {
        if let Some(first) = results.first() {
            let t = first.get("title").and_then(|v| v.as_str()).unwrap_or("");
            let s = first.get("snippet").and_then(|v| v.as_str()).unwrap_or("");
            body_text = if !s.is_empty() {
                format!("{t} — {s}")
            } else {
                t.to_string()
            };
        }
    }
    if query.is_empty() && body_text.is_empty() {
        return None;
    }
    let query_line = wrap_svg_lines(query, 44, 1).into_iter().next().unwrap_or_default();
    let answer_lines = wrap_svg_lines(&body_text, 48, 4);
    let mut sources = Vec::new();
    for r in results.iter().take(3) {
        let label = r
            .get("url")
            .and_then(|v| v.as_str())
            .and_then(|u| reqwest::Url::parse(u).ok())
            .and_then(|u| u.host_str().map(|h| h.trim_start_matches("www.").to_string()))
            .or_else(|| r.get("title").and_then(|v| v.as_str()).map(|s| s.to_string()))
            .unwrap_or_default();
        if !label.is_empty() && !sources.contains(&label) {
            sources.push(label);
        }
    }
    let source_line = sources.join("   ·   ");
    let mut tspans = String::new();
    for (idx, line) in answer_lines.iter().enumerate() {
        let y = 410 + idx * 92;
        tspans.push_str(&format!(
            r##"  <text x="132" y="{y}" font-family="Noto Sans, DejaVu Sans, sans-serif" font-size="60" font-weight="500" fill="#FFFFFF">{}</text>
"##,
            xml_escape(line)
        ));
    }
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="1920" height="1080" viewBox="0 0 1920 1080">
  <rect width="1920" height="1080" fill="#000000"/>
  <rect x="92" y="190" width="10" height="620" rx="5" fill="#3B82F6"/>
  <text x="132" y="255" font-family="Noto Sans, DejaVu Sans, sans-serif" font-size="44" font-weight="400" fill="#93C5FD">{}</text>
{tspans}  <text x="132" y="920" font-family="Noto Sans, DejaVu Sans, sans-serif" font-size="34" font-weight="400" fill="#7A7A7A">{}</text>
</svg>"##,
        xml_escape(&query_line),
        xml_escape(&source_line),
    );
    Some(json!({
        "type": "show_card",
        "kind": "search",
        "svg": svg,
        "ttlSecs": 25
    }))
}

fn weather_accent_color(cond: &str, temp_c: Option<f64>) -> &'static str {
    let lower = cond.to_ascii_lowercase();
    if lower.contains("rain") || lower.contains("drizzle") || lower.contains("shower") || lower.contains("storm") {
        "#4E8FD9"
    } else if lower.contains("snow") || lower.contains("ice") || lower.contains("sleet") {
        "#CFD8E3"
    } else if lower.contains("cloud") || lower.contains("overcast") || lower.contains("fog") || lower.contains("mist") {
        "#7E8794"
    } else if temp_c.unwrap_or(18.0) <= 5.0 {
        "#6FA8DC"
    } else {
        "#F25C43"
    }
}

pub fn build_tool_card(name: &str, res: &Value) -> Option<Value> {
    #[cfg(feature = "copilot")]
    if name == "copilot_trip" || name == "copilot_status" {
        return Some(crate::copilot::build_nav_card(res));
    }
    if name == "web_search" {
        return build_search_card(res);
    }
    if name == "timer_set" || name == "timer_snooze" {
        let timer_val = res.get("timer").cloned()?;
        let rec: crate::store::TimerRecord = serde_json::from_value(timer_val).ok()?;
        return Some(crate::timers::build_timer_card(
            &rec,
            now_unix_ms(),
            crate::config::tz_offset_secs(),
            false,
        ));
    }
    if name != "weather" {
        return None;
    }
    let data = res.get("result").unwrap_or(res);
    let location = data.get("location").and_then(|v| v.as_str()).unwrap_or("Weather");
    let cond = data.get("condition").and_then(|v| v.as_str()).unwrap_or("");
    let temp = data.get("temperature_c").and_then(|v| v.as_f64());
    let feels = data.get("feels_like_c").and_then(|v| v.as_f64());
    let hum = data.get("humidity_pct").and_then(|v| v.as_f64());
    let wind = data.get("wind_kmh").and_then(|v| v.as_f64());

    let big_temp = match temp {
        Some(t) => format!("{t:.0}°"),
        None => "--°".to_string(),
    };
    let subtitle = match (cond.is_empty(), feels) {
        (false, Some(f)) => format!("{cond}  ·  {location}  ·  Feels {f:.0}°"),
        (false, None) => format!("{cond}  ·  {location}"),
        (true, _) => location.to_string(),
    };
    let mut metrics = Vec::new();
    if let (Some(lo), Some(hi)) = (
        data.pointer("/today/low_c").and_then(|v| v.as_f64()),
        data.pointer("/today/high_c").and_then(|v| v.as_f64()),
    ) {
        let rain = data
            .pointer("/today/rain_prob_pct")
            .and_then(|v| v.as_f64())
            .map(|r| format!("  ·  Rain {r:.0}%"))
            .unwrap_or_default();
        metrics.push(format!("{lo:.0}°–{hi:.0}°{rain}"));
    }
    if let Some(h) = hum {
        metrics.push(format!("Humidity {h:.0}%"));
    }
    if let Some(w) = wind {
        metrics.push(format!("Wind {w:.0} km/h"));
    }
    let meta_line = metrics.join("   ·   ");
    let accent = weather_accent_color(cond, temp);

    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="1920" height="1080" viewBox="0 0 1920 1080">
  <rect width="1920" height="1080" fill="#000000"/>
  <circle cx="1440" cy="490" r="280" fill="{accent}"/>
  <text x="120" y="560" font-family="Noto Sans, DejaVu Sans, sans-serif" font-size="320" font-weight="700" fill="#FFFFFF">{}</text>
  <text x="132" y="672" font-family="Noto Sans, DejaVu Sans, sans-serif" font-size="52" font-weight="400" fill="#C4C4C4">{}</text>
  <text x="132" y="920" font-family="Noto Sans, DejaVu Sans, sans-serif" font-size="38" font-weight="400" fill="#767676">{}</text>
</svg>"##,
        xml_escape(&big_temp),
        xml_escape(&subtitle),
        xml_escape(&meta_line),
    );

    Some(json!({
        "type": "show_card",
        "kind": "weather",
        "svg": svg,
        "ttlSecs": 25
    }))
}

fn pick_display_peer_from_map(peers: &HashMap<String, Value>, preferred: Option<&str>) -> Option<String> {
    if let Some(pref) = preferred.map(str::trim).filter(|s| !s.is_empty()) {
        if peers.contains_key(pref) {
            return Some(pref.to_string());
        }
    }
    // Prefer any node advertising the `display` capability.
    let mut display_peers: Vec<&str> = peers
        .iter()
        .filter(|(_, meta)| {
            meta.get("features")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().any(|f| f.as_str() == Some("display")))
                .unwrap_or(false)
        })
        .map(|(id, _)| id.as_str())
        .collect();
    display_peers.sort();
    if let Some(first) = display_peers.first() {
        return Some((*first).to_string());
    }
    // Fallback for legacy peers that expose `tv_show_card` without the `display` feature tag.
    for (id, meta) in peers {
        if let Some(tools) = meta.get("tools").and_then(|v| v.as_array()) {
            if tools
                .iter()
                .any(|t| t.get("name").and_then(|n| n.as_str()) == Some("tv_show_card"))
            {
                return Some(id.clone());
            }
        }
    }
    if peers.contains_key("pi-tv") {
        return Some("pi-tv".to_string());
    }
    None
}

pub(crate) fn spawn_display_forward(state: &AppState, tool: &'static str, args: Value) {
    let state = state.clone();
    tokio::spawn(async move {
        let preferred = std::env::var("MAYPHUS_DISPLAY_PEER").ok();
        let owner = {
            let peers = state.peers.read().await;
            pick_display_peer_from_map(&peers, preferred.as_deref())
        };
        if let Some(owner) = owner {
            let _ = call_peer_tool(&state, &owner, tool, &args).await;
        }
    });
}

fn voice_dev_tools_enabled() -> bool {
    matches!(
        std::env::var("MAYPHUS_VOICE_DEV_TOOLS")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes"
    )
}

async fn build_live_tools(
    state: &AppState,
    scm_tools: &[ScmTool],
    has_camera: bool,
) -> (Vec<Value>, HashMap<String, String>) {
    let ha_configured =
        !state.config.ha_url.trim().is_empty() && !state.config.ha_token.trim().is_empty();
    let dev_tools = voice_dev_tools_enabled();
    let mut decls = vec![
        json!({
            "name": "web_search",
            "description": "Search the live web for current facts, news, documentation, or URLs. Returns concise results with URLs.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "query": { "type": "STRING", "description": "Search query" },
                    "maxResults": { "type": "INTEGER", "description": "Max results (1-10, default 5)" }
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "timer_set",
            "description": "Set a one-shot timer, alarm, or reminder synced across all Mayphus devices. Use inMinutes/inSeconds for countdowns or at ('HH:MM' or 'YYYY-MM-DD HH:MM') for clock times.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "kind": { "type": "STRING", "description": "One of: timer, alarm, reminder" },
                    "label": { "type": "STRING", "description": "Short label, e.g. Tea, Wake up, Take medicine" },
                    "inMinutes": { "type": "NUMBER", "description": "Relative duration in minutes (e.g. 10 or 0.5)" },
                    "inSeconds": { "type": "INTEGER", "description": "Relative duration in seconds (e.g. 90)" },
                    "at": { "type": "STRING", "description": "Local wall-clock time 'HH:MM' (auto rolls to tomorrow if passed) or 'YYYY-MM-DD HH:MM'" }
                }
            }
        }),
        json!({
            "name": "timer_list",
            "description": "List all active timers, alarms, and reminders with remaining time.",
            "parameters": { "type": "OBJECT", "properties": {} }
        }),
        json!({
            "name": "timer_cancel",
            "description": "Cancel active timer(s), alarm(s), or reminder(s) matching a label, kind, id, or 'all'.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "query": { "type": "STRING", "description": "Label, kind ('timer'/'alarm'/'reminder'), id, or 'all' (optional if only one is active)" }
                }
            }
        }),
        json!({
            "name": "timer_snooze",
            "description": "Snooze a recently fired or active timer/alarm/reminder by a number of minutes (default 5).",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "query": { "type": "STRING", "description": "Optional label, kind, or id" },
                    "minutes": { "type": "INTEGER", "description": "Minutes to snooze (default 5)" }
                }
            }
        }),
        json!({
            "name": "voice_mode",
            "description": "Switch the assistant's speaking mode/mood or playback speed on the fly (e.g. 'be brief', 'storyteller mode', 'speak slower/faster').",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "mode": { "type": "STRING", "description": "One of: default, brief, storyteller, tutor, playful, calm" },
                    "speed": { "type": "STRING", "description": "Optional speed: 'slower', 'normal', 'faster', or number between 0.65 and 1.4" }
                }
            }
        }),
        json!({
            "name": "end_session",
            "description": "Close the current voice conversation and return to wake-word standby mode. Call this whenever the user intends to end the conversation (e.g. goodbye, bye, see you, good night, stop listening, never mind, that's all). Give a brief farewell reply right after calling this tool.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "reason": { "type": "STRING", "description": "Short reason, e.g. goodbye" }
                }
            }
        }),
    ];

    if ha_configured || dev_tools {
        decls.push(json!({
            "name": "rule_list",
            "description": "List all active declarative automation rules loaded from mayphus.scm.",
            "parameters": { "type": "OBJECT", "properties": {} }
        }));
        decls.push(json!({
            "name": "rule_add",
            "description": "Add or replace a real automation rule in mayphus.scm (hot-reloaded immediately). Use this for any schedule, sunrise/sunset, or entity-triggered automation instead of memory_write.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "id": { "type": "STRING", "description": "Short kebab-case rule id, e.g. desk-lamp-sunrise" },
                    "trigger": { "type": "STRING", "description": "Trigger S-expression body inside parens, e.g. 'at sunrise', 'at sunset', 'at \"07:30\"', or 'on \"binary_sensor.door\" \"on\"'" },
                    "action": { "type": "STRING", "description": "Scheme action expression, e.g. '(ha-call \"light\" \"turn_on\" \"light.desk_lamp\" \"{\\\"brightness_pct\\\":1}\")'" }
                },
                "required": ["id", "trigger", "action"]
            }
        }));
        decls.push(json!({
            "name": "rule_remove",
            "description": "Remove an automation rule by id from mayphus.scm.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "id": { "type": "STRING", "description": "Rule id to remove" }
                },
                "required": ["id"]
            }
        }));
    }

    if dev_tools {
        decls.push(json!({
            "name": "scm_read",
            "description": "Read the current mayphus.scm source defining rules, memory, prompts, and tools.",
            "parameters": { "type": "OBJECT", "properties": {} }
        }));
        decls.push(json!({
            "name": "peer_list",
            "description": "List connected Mayphus peer nodes and their capabilities.",
            "parameters": { "type": "OBJECT", "properties": {} }
        }));
        decls.push(json!({
            "name": "web_fetch",
            "description": "Fetch a public HTTP/HTTPS web page and extract clean readable text (no JS execution). Use for articles, docs, and simple pages.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "url": { "type": "STRING", "description": "Public http:// or https:// URL" },
                    "maxChars": { "type": "INTEGER", "description": "Max extracted chars (500-24000, default 8000)" }
                },
                "required": ["url"]
            }
        }));
        decls.push(json!({
            "name": "scm_save",
            "description": "Update mayphus.scm (validated before saving; hot-reloaded on next turn).",
            "parameters": {
                "type": "OBJECT",
                "properties": { "content": { "type": "STRING", "description": "Full valid Scheme content for mayphus.scm" } },
                "required": ["content"]
            }
        }));
        decls.push(json!({
            "name": "scm_eval",
            "description": "Evaluate a Scheme expression in mayphus.scm runtime (can call ha-call, tv-speak, remember, search-memory, ask, http-get, sh).",
            "parameters": {
                "type": "OBJECT",
                "properties": { "code": { "type": "STRING", "description": "Scheme S-expression to evaluate" } },
                "required": ["code"]
            }
        }));
    }

    #[cfg(feature = "jobs")]
    {
        decls.push(json!({
            "name": "job_enqueue",
            "description": "Queue a long-running background job (e.g. shell_exec, scm_eval, or browser_task) so voice stays responsive. Completion is announced automatically.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "title": { "type": "STRING", "description": "Short human-readable job title" },
                    "kind": { "type": "STRING", "description": "Job kind: 'peer_tool', 'scm_eval', or 'browser_task'" },
                    "tool": { "type": "STRING", "description": "For peer_tool: tool name to run (e.g. shell_exec)" },
                    "node": { "type": "STRING", "description": "Optional target node id (leave empty to auto-resolve)" },
                    "args": { "type": "STRING", "description": "Optional JSON object string of tool arguments" },
                    "code": { "type": "STRING", "description": "For scm_eval: Scheme expression to evaluate" },
                    "goal": { "type": "STRING", "description": "For browser_task: what to look up or accomplish on the web" },
                    "url": { "type": "STRING", "description": "For browser_task: optional starting URL" }
                },
                "required": ["title", "kind"]
            }
        }));
        decls.push(json!({
            "name": "job_list",
            "description": "List recent background jobs and pending human decisions.",
            "parameters": { "type": "OBJECT", "properties": {} }
        }));
        decls.push(json!({
            "name": "decision_resolve",
            "description": "Approve or reject a pending decision by id.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "id": { "type": "INTEGER", "description": "Pending decision id" },
                    "approved": { "type": "BOOLEAN", "description": "true to approve, false to reject" },
                    "answer": { "type": "STRING", "description": "Optional short note or answer" }
                },
                "required": ["id", "approved"]
            }
        }));
    }

    #[cfg(feature = "copilot")]
    {
        decls.push(json!({
            "name": "copilot_trip",
            "description": "Plan a driving trip: ETA, distance, traffic lights, next steps, and destination weather (uses Amap when MAYPHUS_AMAP_KEY is set). Live GPS origin is filled in automatically — do NOT ask the user for their current location. Shows a minimal glanceable nav card on screen.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "destination": { "type": "STRING", "description": "Destination address, place, or 'lon,lat'" },
                    "origin": { "type": "STRING", "description": "Optional origin address or 'lon,lat' (leave empty to use live GPS)" }
                },
                "required": ["destination"]
            }
        }));
        decls.push(json!({
            "name": "get_location",
            "description": "Get the user's current live GPS location (coordinates and street address via Amap when configured). Use this whenever the user asks where they are or before assuming location is unavailable.",
            "parameters": { "type": "OBJECT", "properties": {} }
        }));
        decls.push(json!({
            "name": "copilot_status",
            "description": "Check live progress on the active driving trip using current GPS: remaining distance, next turn cue, off-route check, and updated nav card.",
            "parameters": { "type": "OBJECT", "properties": {} }
        }));
        decls.push(json!({
            "name": "copilot_stop",
            "description": "Cancel active driving navigation and clear the nav card back to pure black.",
            "parameters": { "type": "OBJECT", "properties": {} }
        }));
    }

    if has_camera {
        decls.push(json!({
            "name": "camera_look",
            "description": "Take a single snapshot with the device camera and inspect it directly. Use when the user says 'look at this', 'what is this', or asks you to read/identify something visually.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "facing": { "type": "STRING", "description": "Optional camera lens: 'back' (default) or 'front'" }
                }
            }
        }));
    }

    let mut seen: HashSet<String> = decls
        .iter()
        .filter_map(|d| d.get("name").and_then(|v| v.as_str()).map(String::from))
        .collect();

    // Peer-registered tools (e.g. tv_speak, shell_exec) take precedence
    // over declarative fallback definitions in DEFAULT_TOOLS_SCM to avoid duplicate declarations.
    let mut tool_owners = HashMap::new();
    let peers = state.peers.read().await;
    for (node_id, meta) in peers.iter() {
        let Some(tools) = meta.get("tools").and_then(|v| v.as_array()) else {
            continue;
        };
        for t in tools {
            let Some(name) = t.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            if !seen.insert(name.to_string()) {
                continue;
            }
            let desc = t.get("description").and_then(|v| v.as_str()).unwrap_or(name);
            tool_owners.insert(name.to_string(), node_id.clone());
            let raw_params = t.get("parameters").cloned().unwrap_or_else(|| json!({}));
            let schema = normalize_tool_parameters_schema(raw_params);
            decls.push(json!({
                "name": name,
                "description": desc,
                "parameters": schema
            }));
        }
    }
    drop(peers);

    for t in scm_tools {
        if !ha_configured && matches!(t.name.as_str(), "ha_states" | "ha_service") {
            continue;
        }
        if !seen.insert(t.name.clone()) {
            continue;
        }
        let mut props = serde_json::Map::new();
        for p in &t.params {
            props.insert(
                p.name.clone(),
                json!({ "type": "STRING", "description": p.description }),
            );
        }
        decls.push(json!({
            "name": t.name,
            "description": t.description,
            "parameters": { "type": "OBJECT", "properties": props }
        }));
    }

    (decls, tool_owners)
}

async fn execute_live_tool(
    state: &AppState,
    scm_tools: &[ScmTool],
    tool_owners: &HashMap<String, String>,
    name: &str,
    args: &Value,
) -> Value {
    if !state.brain.read().await.program.tool_allowed(name) {
        return json!({
            "ok": false,
            "error": format!("tool '{name}' is disabled by active policy")
        });
    }
    match name {
        "scm_read" => {
            let brain = state.brain.read().await;
            json!({
                "ok": true,
                "rev": brain.rev,
                "content": brain.effective_source
            })
        }
        "scm_save" => {
            let content = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
            match save_mayphus_scm(&state.config.data_dir, content) {
                Ok(path) => {
                    let rev = reload_brain(state).await;
                    sync_brain_to_peers(state, &rev).await;
                    json!({ "ok": true, "path": path, "rev": rev })
                }
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "scm_eval" => {
            let code = args.get("code").and_then(|v| v.as_str()).unwrap_or("");
            let ctx = scm_ctx(state, state.config.allow_eval_shell);
            let prog = state.brain.read().await.program.clone();
            match eval_scm_string_with_prog(&prog, code, &ctx).await {
                Ok(val) => json!({ "ok": true, "result": val }),
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "peer_list" => {
            let peers: Vec<Value> = state.peers.read().await.values().cloned().collect();
            json!({ "ok": true, "self": state.config.node_id, "peers": peers })
        }
        "rule_list" => {
            let brain = state.brain.read().await;
            let rules: Vec<Value> = brain
                .program
                .auto_rules
                .iter()
                .map(|r| json!({ "id": r.id, "trigger": format!("{:?}", r.trigger) }))
                .collect();
            json!({ "ok": true, "rev": brain.rev, "rules": rules })
        }
        "rule_add" => {
            let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
            let trigger = args.get("trigger").and_then(|v| v.as_str()).unwrap_or("").trim();
            let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("").trim();
            if id.is_empty() || trigger.is_empty() || action.is_empty() {
                return json!({ "ok": false, "error": "id, trigger, and action are required" });
            }
            if !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
                return json!({ "ok": false, "error": "rule id must contain only ASCII letters, digits, '-' or '_'" });
            }
            let trig_form = if trigger.starts_with('(') {
                trigger.to_string()
            } else {
                format!("({trigger})")
            };
            let rule_sexp = format!("(rule {id}\n  {trig_form}\n  (do {action}))");
            let current = state.brain.read().await.custom_source.clone();
            let updated = upsert_rule_in_scm(&current, id, &rule_sexp);
            match save_mayphus_scm(&state.config.data_dir, &updated) {
                Ok(path) => {
                    let rev = reload_brain(state).await;
                    sync_brain_to_peers(state, &rev).await;
                    json!({ "ok": true, "id": id, "path": path, "rev": rev, "rule": rule_sexp })
                }
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "rule_remove" => {
            let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
            if id.is_empty() {
                return json!({ "ok": false, "error": "id is required" });
            }
            let current = state.brain.read().await.custom_source.clone();
            let updated = remove_rule_from_scm(&current, id);
            match save_mayphus_scm(&state.config.data_dir, &updated) {
                Ok(path) => {
                    let rev = reload_brain(state).await;
                    sync_brain_to_peers(state, &rev).await;
                    json!({ "ok": true, "id": id, "path": path, "rev": rev })
                }
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "web_search" => {
            let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let max_results = args
                .get("maxResults")
                .and_then(|v| v.as_u64())
                .unwrap_or(5) as usize;
            match crate::web::web_search(
                &state.http,
                &state.config.gemini_api_key,
                &state.config.gemini_memory_model,
                query,
                max_results,
            )
            .await
            {
                Ok(v) => v,
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "web_fetch" => {
            let url = args.get("url").and_then(|v| v.as_str()).unwrap_or("");
            let max_chars = args
                .get("maxChars")
                .and_then(|v| v.as_u64())
                .unwrap_or(8_000) as usize;
            match crate::web::web_fetch(&state.http, url, max_chars).await {
                Ok(v) => v,
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "timer_set" => {
            let kind = args.get("kind").and_then(|v| v.as_str()).unwrap_or("timer");
            let label = args.get("label").and_then(|v| v.as_str()).unwrap_or("");
            let at = args.get("at").and_then(|v| v.as_str());
            let in_seconds = args
                .get("inSeconds")
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())));
            let in_minutes = args
                .get("inMinutes")
                .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())));
            let now = now_unix_ms();
            let tz = crate::config::tz_offset_secs();
            match crate::timers::parse_timer_schedule(kind, at, in_seconds, in_minutes, now, tz) {
                Ok((fire_at_ms, duration_ms)) => match state.store.create_timer(
                    kind,
                    label,
                    fire_at_ms,
                    duration_ms,
                    &state.config.node_id,
                ) {
                    Ok(timer) => {
                        let st_bg = state.clone();
                        tokio::spawn(async move {
                            crate::mesh::broadcast_and_sync_timers(st_bg).await;
                        });
                        json!({
                            "ok": true,
                            "timer": timer,
                            "fireAtLocal": crate::timers::format_local_hhmm(fire_at_ms, tz),
                            "remaining": crate::timers::format_remaining(duration_ms),
                        })
                    }
                    Err(e) => json!({ "ok": false, "error": e }),
                },
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "timer_list" => {
            let now = now_unix_ms();
            let tz = crate::config::tz_offset_secs();
            match state.store.list_timers(false) {
                Ok(list) => {
                    let items: Vec<Value> = list
                        .into_iter()
                        .map(|t| {
                            json!({
                                "id": t.id,
                                "kind": t.kind,
                                "label": t.label,
                                "fireAtLocal": crate::timers::format_local_hhmm(t.fire_at_ms, tz),
                                "remaining": crate::timers::format_remaining(t.fire_at_ms - now),
                            })
                        })
                        .collect();
                    json!({ "ok": true, "timers": items, "count": items.len() })
                }
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "timer_cancel" => {
            let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            match state.store.cancel_timers(query) {
                Ok(cancelled) => {
                    if !cancelled.is_empty() {
                        let st_bg = state.clone();
                        tokio::spawn(async move {
                            crate::mesh::broadcast_and_sync_timers(st_bg).await;
                        });
                    }
                    json!({ "ok": true, "cancelled": cancelled, "count": cancelled.len() })
                }
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "timer_snooze" => {
            let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let minutes = args
                .get("minutes")
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                .unwrap_or(5);
            let tz = crate::config::tz_offset_secs();
            match state.store.snooze_timer(query, minutes) {
                Ok(Some(timer)) => {
                    let st_bg = state.clone();
                    tokio::spawn(async move {
                        crate::mesh::broadcast_and_sync_timers(st_bg).await;
                    });
                    json!({
                        "ok": true,
                        "timer": timer,
                        "fireAtLocal": crate::timers::format_local_hhmm(timer.fire_at_ms, tz),
                    })
                }
                Ok(None) => json!({ "ok": false, "error": "no matching timer to snooze" }),
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "voice_mode" => {
            let cur_mode = state
                .store
                .kv_get("voice:mode")
                .ok()
                .flatten()
                .unwrap_or_else(|| "default".into());
            let cur_speed = state
                .store
                .kv_get("voice:speed")
                .ok()
                .flatten()
                .and_then(|s| s.parse::<f32>().ok())
                .unwrap_or(state.config.playback_speed);

            let mut next_mode = cur_mode;
            let mut directive = "";
            if let Some(raw_mode) = args.get("mode").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
                let Some((canonical, dir)) = voice_mode_directive(raw_mode) else {
                    return json!({
                        "ok": false,
                        "error": format!("unknown voice mode '{raw_mode}' (use default, brief, storyteller, tutor, playful, calm)")
                    });
                };
                next_mode = canonical.to_string();
                directive = dir;
                let _ = state.store.kv_set("voice:mode", &next_mode);
            }
            let next_speed = if let Some(sp) = resolve_voice_speed(args.get("speed"), cur_speed) {
                let _ = state.store.kv_set("voice:speed", &format!("{sp:.2}"));
                sp
            } else {
                cur_speed
            };
            json!({
                "ok": true,
                "mode": next_mode,
                "playbackSpeed": (next_speed * 100.0).round() / 100.0,
                "directive": directive,
                "note": "Applied immediately; match this mode and tone starting with this reply."
            })
        }
        "end_session" => {
            let reason = args
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("user_goodbye");
            json!({ "ok": true, "closing": true, "reason": reason })
        }
        #[cfg(feature = "jobs")]
        "job_enqueue" => {
            let title = args.get("title").and_then(|v| v.as_str()).unwrap_or("").trim();
            let kind = args.get("kind").and_then(|v| v.as_str()).unwrap_or("peer_tool").trim();
            if title.is_empty() {
                return json!({ "ok": false, "error": "title is required" });
            }
            let payload = match kind {
                "peer_tool" => {
                    let tool = args.get("tool").and_then(|v| v.as_str()).unwrap_or("").trim();
                    if tool.is_empty() {
                        return json!({ "ok": false, "error": "tool is required for peer_tool jobs" });
                    }
                    let node = args.get("node").and_then(|v| v.as_str()).unwrap_or("").trim();
                    let tool_args = args
                        .get("args")
                        .and_then(|v| v.as_str())
                        .and_then(|s| serde_json::from_str::<Value>(s).ok())
                        .unwrap_or_else(|| json!({}));
                    json!({
                        "tool": tool,
                        "node": if node.is_empty() { Value::Null } else { json!(node) },
                        "args": tool_args,
                        "announce": true
                    })
                }
                "scm_eval" => {
                    let code = args.get("code").and_then(|v| v.as_str()).unwrap_or("").trim();
                    if code.is_empty() {
                        return json!({ "ok": false, "error": "code is required for scm_eval jobs" });
                    }
                    json!({ "code": code })
                }
                "browser_task" => {
                    let goal = args
                        .get("goal")
                        .and_then(|v| v.as_str())
                        .unwrap_or(title)
                        .trim();
                    if goal.is_empty() {
                        return json!({ "ok": false, "error": "goal is required for browser_task jobs" });
                    }
                    let url = args.get("url").and_then(|v| v.as_str()).unwrap_or("").trim();
                    json!({
                        "goal": goal,
                        "url": if url.is_empty() { Value::Null } else { json!(url) },
                        "maxSteps": 6,
                        "announce": true
                    })
                }
                other => return json!({ "ok": false, "error": format!("unsupported job kind: {other}") }),
            };
            match state.jobs.enqueue_job(title, kind, &payload.to_string(), 2) {
                Ok(id) => json!({ "ok": true, "id": id, "status": "queued" }),
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        #[cfg(feature = "jobs")]
        "job_list" => {
            let jobs = state.jobs.list_jobs(15).unwrap_or_default();
            let decisions = state.jobs.list_pending_decisions(15).unwrap_or_default();
            json!({ "ok": true, "jobs": jobs, "pendingDecisions": decisions })
        }
        #[cfg(feature = "jobs")]
        "decision_resolve" => {
            let id = args
                .get("id")
                .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                .unwrap_or(0);
            let approved = args
                .get("approved")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let answer = args.get("answer").and_then(|v| v.as_str()).unwrap_or("");
            if id <= 0 {
                return json!({ "ok": false, "error": "valid decision id is required" });
            }
            match state.jobs.resolve_decision(id, approved, answer) {
                Ok(job_id) => json!({ "ok": true, "jobId": job_id, "approved": approved }),
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        #[cfg(feature = "copilot")]
        "copilot_trip" => {
            let dest = args.get("destination").and_then(|v| v.as_str()).unwrap_or("");
            let origin_arg = args.get("origin").and_then(|v| v.as_str()).unwrap_or("").trim();
            let live_gps = crate::copilot::get_origin_lonlat();
            let use_live = origin_arg.is_empty()
                || matches!(
                    origin_arg.to_ascii_lowercase().as_str(),
                    "current" | "here" | "my location" | "current location" | "gps"
                )
                || (!live_gps.trim().is_empty() && origin_arg.contains(','));
            let origin = if use_live && !live_gps.trim().is_empty() {
                live_gps
            } else {
                origin_arg.to_string()
            };
            let amap_key = crate::copilot::get_amap_key();
            match crate::copilot::plan_trip(&state.http, &origin, dest, &amap_key).await {
                Ok(r) => json!({ "ok": true, "result": r }),
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        #[cfg(feature = "copilot")]
        "get_location" => {
            let origin = crate::copilot::get_origin_lonlat();
            let amap_key = crate::copilot::get_amap_key();
            match crate::copilot::describe_location(&state.http, &origin, &amap_key).await {
                Ok(r) => json!({ "ok": true, "result": r }),
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        #[cfg(feature = "copilot")]
        "copilot_status" => {
            let origin = crate::copilot::get_origin_lonlat();
            match crate::copilot::check_active_trip_status(&origin) {
                Ok(r) => json!({ "ok": true, "result": r }),
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        #[cfg(feature = "copilot")]
        "copilot_stop" => {
            crate::copilot::set_active_trip(None);
            json!({ "ok": true, "active": false })
        }
        _ => {
            if let Some(owner) = tool_owners.get(name) {
                return call_peer_tool(state, owner, name, args).await;
            }
            if let Some(scm_tool) = scm_tools.iter().find(|t| t.name == name) {
                let ctx = scm_ctx(state, state.config.allow_eval_shell);
                let prog = state.brain.read().await.program.clone();
                return match eval_scm_tool_with_prog(&prog, scm_tool, args, &ctx).await {
                    Ok(res) => json!({ "ok": true, "result": res }),
                    Err(e) => json!({ "ok": false, "error": e }),
                };
            }
            json!({ "ok": false, "error": format!("Unknown tool: {name}") })
        }
    }
}

type GeminiWs = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

const MAX_RESUMES: u8 = 3;
const RESUME_PCM_MAX_BYTES: usize = 64 * 1024;

enum ClientInput {
    Pcm(Vec<u8>),
    Image {
        id: Option<String>,
        mime_type: String,
        data_b64: String,
        error: Option<String>,
    },
    Stop,
}

enum SessionLoopExit {
    ClientClosed,
    Resume { reason: String, is_go_away: bool },
    Fatal { code: &'static str, message: String },
    CleanClose,
}

fn push_bounded_pcm(
    buf: &mut VecDeque<Vec<u8>>,
    total_bytes: &mut usize,
    chunk: Vec<u8>,
    max_bytes: usize,
) {
    if chunk.is_empty() || max_bytes == 0 {
        return;
    }
    if chunk.len() >= max_bytes {
        buf.clear();
        let keep_start = chunk.len() - max_bytes;
        buf.push_back(chunk[keep_start..].to_vec());
        *total_bytes = max_bytes;
        return;
    }
    while *total_bytes + chunk.len() > max_bytes {
        if let Some(old) = buf.pop_front() {
            *total_bytes = total_bytes.saturating_sub(old.len());
        } else {
            break;
        }
    }
    *total_bytes += chunk.len();
    buf.push_back(chunk);
}

fn encode_realtime_pcm_frame(pcm: &[u8]) -> String {
    let b64 = B64.encode(pcm);
    let mut payload = String::with_capacity(b64.len() + 80);
    payload.push_str(r#"{"realtimeInput":{"audio":{"mimeType":"audio/pcm;rate=16000","data":""#);
    payload.push_str(&b64);
    payload.push_str(r#""}}}"#);
    payload
}

async fn finish_gemini_setup(
    mut ws: GeminiWs,
    model: &str,
    voice: &str,
    instructions: &str,
    tool_decls: &[Value],
    resumption_handle: Option<&str>,
) -> Result<GeminiWs, (&'static str, String)> {
    let setup = build_gemini_live_setup_with_resumption(
        model,
        voice,
        instructions,
        tool_decls,
        resumption_handle,
    );
    ws.send(TgMessage::Text(setup.to_string().into()))
        .await
        .map_err(|e| ("gemini_ws_error", format!("Failed to send setup: {e}")))?;

    let setup_res = tokio::time::timeout(Duration::from_secs(15), async {
        while let Some(msg) = ws.next().await {
            match msg {
                Ok(TgMessage::Close(frame)) => {
                    let reason = frame.map(|f| f.reason.to_string()).unwrap_or_default();
                    return Err((
                        "gemini_closed",
                        format!("Gemini closed during setup: {reason}"),
                    ));
                }
                Ok(other) => {
                    if let Some(ev) = ws_msg_to_json(&other) {
                        if ev.get("setupComplete").is_some() {
                            return Ok(());
                        }
                        if let Some(err) = ev.get("error") {
                            return Err(("gemini_setup_error", err.to_string()));
                        }
                    }
                }
                Err(err) => {
                    return Err(("gemini_ws_error", err.to_string()));
                }
            }
        }
        Err(("gemini_closed", "Gemini closed before setupComplete".into()))
    })
    .await;

    match setup_res {
        Ok(Ok(())) => Ok(ws),
        Ok(Err(e)) => Err(e),
        Err(_) => Err((
            "gemini_setup_timeout",
            "Timed out waiting for Gemini Live setupComplete".into(),
        )),
    }
}

async fn connect_and_setup_gemini(
    url: &str,
    model: &str,
    voice: &str,
    instructions: &str,
    tool_decls: &[Value],
    resumption_handle: Option<&str>,
) -> Result<GeminiWs, (&'static str, String)> {
    let ws = match tokio::time::timeout(Duration::from_secs(15), connect_async(url)).await {
        Ok(Ok((ws, _))) => ws,
        Ok(Err(err)) => {
            return Err((
                "gemini_connect_failed",
                format!("Failed to connect to Gemini Live: {err}"),
            ));
        }
        Err(_) => {
            return Err((
                "gemini_connect_timeout",
                "Timed out connecting to Gemini Live".into(),
            ));
        }
    };
    finish_gemini_setup(ws, model, voice, instructions, tool_decls, resumption_handle).await
}

#[cfg(feature = "jobs")]
fn append_pending_decisions_context(
    instructions: &mut String,
    decisions: &[crate::jobs::DecisionRecord],
) {
    if decisions.is_empty() {
        return;
    }
    instructions.push_str(&format!(
        "\n\n## Pending Human Decisions ({})\n",
        decisions.len()
    ));
    instructions.push_str(
        "Handle the user's current request first. When natural, briefly mention that pending approval(s) are waiting; only read details or call `decision_resolve` if the user asks, or remind them they can also review via `mayphus decisions` in the CLI.\n",
    );
    for d in decisions {
        let first_line = d
            .question
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("");
        let mut summary: String = first_line.chars().take(160).collect();
        if first_line.chars().count() > 160 {
            summary.push_str("...");
        }
        instructions.push_str(&format!(
            "- Decision #{} (job #{}): {}\n",
            d.id, d.job_id, summary
        ));
    }
}

async fn build_initial_voice_context(
    state: &AppState,
    has_camera: bool,
) -> (
    Arc<ScmProgram>,
    String,
    Arc<Vec<ScmTool>>,
    Vec<Value>,
    Arc<HashMap<String, String>>,
    String,
    f32,
) {
    let prog = state.brain.read().await.program.clone();
    let store_mems = state.store.list_active_memories_ranked(30).unwrap_or_default();
    let recent_msgs = state
        .store
        .list_recent_messages("general", 8, 4 * 3600 * 1000)
        .unwrap_or_default();
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let tz_offset_secs = crate::config::tz_offset_secs();
    let local_time = format_local_time(now_secs, tz_offset_secs);
    let legacy_mem =
        std::fs::read_to_string(state.config.data_dir.join("MEMORY.md")).unwrap_or_default();
    #[cfg_attr(not(feature = "jobs"), allow(unused_mut))]
    let mut instructions = build_voice_instructions_with_context(
        &prog,
        &store_mems,
        &recent_msgs,
        &legacy_mem,
        &state.config.node_id,
        &local_time,
    );
    let active_mode = state
        .store
        .kv_get("voice:mode")
        .ok()
        .flatten()
        .and_then(|m| voice_mode_directive(&m).map(|(c, _)| c.to_string()))
        .unwrap_or_else(|| "default".into());
    if let Some((_, dir)) = voice_mode_directive(&active_mode) {
        if !dir.is_empty() {
            instructions.push_str(&format!("\n\nActive voice mode ({active_mode}): {dir}\n"));
        }
    }
    let effective_speed = state
        .store
        .kv_get("voice:speed")
        .ok()
        .flatten()
        .and_then(|s| s.parse::<f32>().ok())
        .map(|s| s.clamp(0.65, 1.4))
        .unwrap_or(state.config.playback_speed);
    if let Ok(active_timers) = state.store.list_timers(false) {
        if !active_timers.is_empty() {
            let now_ms = now_unix_ms();
            instructions.push_str("\n\nActive timers/alarms/reminders:\n");
            for t in active_timers.iter().take(10) {
                let hhmm = crate::timers::format_local_hhmm(t.fire_at_ms, tz_offset_secs);
                let rem = crate::timers::format_remaining(t.fire_at_ms - now_ms);
                instructions.push_str(&format!(
                    "- [{}] {} (at {hhmm}, {rem} left)\n",
                    t.kind, t.label
                ));
            }
        }
    }
    #[cfg(feature = "jobs")]
    {
        let pending = state.jobs.list_pending_decisions(5).unwrap_or_default();
        append_pending_decisions_context(&mut instructions, &pending);
    }
    let scm_tools = Arc::new(prog.tools.clone());
    let (mut tool_decls, tool_owners_map) =
        build_live_tools(state, &scm_tools, has_camera).await;
    tool_decls.retain(|decl| {
        decl.get("name")
            .and_then(|v| v.as_str())
            .map(|name| prog.tool_allowed(name))
            .unwrap_or(false)
    });
    (
        Arc::new(prog),
        instructions,
        scm_tools,
        tool_decls,
        Arc::new(tool_owners_map),
        active_mode,
        effective_speed,
    )
}

async fn voice_ws_loop(mut client_ws: WebSocket, state: AppState) {
    let mut started = false;
    let mut has_camera = false;
    while let Some(Ok(msg)) = client_ws.next().await {
        let Message::Text(txt) = msg else { continue };
        let Ok(frame) = serde_json::from_str::<Value>(&txt) else {
            continue;
        };
        if frame.get("type").and_then(|v| v.as_str()) == Some("start") {
            has_camera = frame
                .get("capabilities")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().any(|c| c.as_str() == Some("camera")))
                .unwrap_or(false);
            started = true;
            break;
        }
    }
    if !started {
        return;
    }

    let media_duck = MediaDuckGuard::start(state.clone());

    if state.config.gemini_api_key.trim().is_empty() {
        let _ = client_ws
            .send(Message::Text(
                json!({
                    "type": "error",
                    "code": "gemini_live_unconfigured",
                    "message": "GEMINI_API_KEY is not configured"
                })
                .to_string()
                .into(),
            ))
            .await;
        return;
    }

    let url = format!(
        "{DEFAULT_GEMINI_LIVE_WS}?key={}",
        state.config.gemini_api_key.trim()
    );

    // Overlap TLS/WebSocket handshake with local brain/SQLite/tools assembly.
    let (conn_res, (prog, instructions, scm_tools, tool_decls, tool_owners, active_mode, effective_speed)) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(15), connect_async(&url)),
        build_initial_voice_context(&state, has_camera),
    );

    let initial_ws = match conn_res {
        Ok(Ok((ws, _))) => ws,
        Ok(Err(err)) => {
            let _ = client_ws
                .send(Message::Text(
                    json!({
                        "type": "error",
                        "code": "gemini_connect_failed",
                        "message": format!("Failed to connect to Gemini Live: {err}")
                    })
                    .to_string()
                    .into(),
                ))
                .await;
            return;
        }
        Err(_) => {
            let _ = client_ws
                .send(Message::Text(
                    json!({
                        "type": "error",
                        "code": "gemini_connect_timeout",
                        "message": "Timed out connecting to Gemini Live"
                    })
                    .to_string()
                    .into(),
                ))
                .await;
            return;
        }
    };

    let mut active_gemini = match finish_gemini_setup(
        initial_ws,
        &state.config.gemini_live_model,
        &state.config.voice,
        &instructions,
        &tool_decls,
        None,
    )
    .await
    {
        Ok(ws) => ws,
        Err((code, message)) => {
            let _ = client_ws
                .send(Message::Text(
                    json!({ "type": "error", "code": code, "message": message })
                        .to_string()
                        .into(),
                ))
                .await;
            return;
        }
    };

    let (mut c_tx, mut c_rx) = client_ws.split();
    let _ = c_tx
        .send(Message::Text(
            json!({
                "type": "ready",
                "provider": "gemini",
                "engine": "mayphus",
                "omniModel": state.config.gemini_live_model,
                "voice": state.config.voice,
                "ttsSampleRate": 24000,
                "playbackSpeed": effective_speed,
                "voiceMode": active_mode,
                "volume": state.config.volume
            })
            .to_string()
            .into(),
        ))
        .await;
    tracing::info!("voice session ready (tools={}, mode={active_mode}, camera={has_camera})", tool_decls.len());
    let _session_guard = VoiceSessionGuard::enter(state.diagnostics.clone()).await;

    let (c_in_tx, mut c_in_rx) = mpsc::unbounded_channel::<ClientInput>();
    let client_reader = tokio::spawn(async move {
        while let Some(Ok(msg)) = c_rx.next().await {
            match msg {
                Message::Binary(pcm) => {
                    if c_in_tx.send(ClientInput::Pcm(pcm.to_vec())).is_err() {
                        break;
                    }
                }
                Message::Text(txt) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                        match v.get("type").and_then(|t| t.as_str()) {
                            Some("stop") => {
                                let _ = c_in_tx.send(ClientInput::Stop);
                                break;
                            }
                            Some("image") => {
                                let id = v.get("id").and_then(|x| x.as_str()).map(String::from);
                                let mime_type = v
                                    .get("mimeType")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("image/jpeg")
                                    .to_string();
                                let data_b64 = v
                                    .get("data")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                let error =
                                    v.get("error").and_then(|x| x.as_str()).map(String::from);
                                let _ = c_in_tx.send(ClientInput::Image {
                                    id,
                                    mime_type,
                                    data_b64,
                                    error,
                                });
                            }
                            _ => {}
                        }
                    }
                }
                Message::Close(_) => {
                    let _ = c_in_tx.send(ClientInput::Stop);
                    break;
                }
                _ => {}
            }
        }
        let _ = c_in_tx.send(ClientInput::Stop);
    });

    let pending_camera: Arc<
        tokio::sync::Mutex<HashMap<String, oneshot::Sender<Result<(String, String), String>>>>,
    > = Arc::new(tokio::sync::Mutex::new(HashMap::new()));

    let session_turns = Arc::new(RwLock::new(Vec::<String>::new()));
    let mut last_resumption_handle: Option<String> = None;
    let mut resume_attempts: u8 = 0;
    let mut pending_resume_pcm: VecDeque<Vec<u8>> = VecDeque::new();
    let mut pending_resume_bytes: usize = 0;

    loop {
        let (mut g_tx, mut g_rx) = active_gemini.split();
        while let Some(pcm) = pending_resume_pcm.pop_front() {
            pending_resume_bytes = pending_resume_bytes.saturating_sub(pcm.len());
            let payload = encode_realtime_pcm_frame(&pcm);
            if g_tx.send(TgMessage::Text(payload.into())).await.is_err() {
                break;
            }
        }

        let (g_out_tx, mut g_out_rx) = mpsc::unbounded_channel::<String>();
        let g_writer = tokio::spawn(async move {
            while let Some(txt) = g_out_rx.recv().await {
                if g_tx.send(TgMessage::Text(txt.into())).await.is_err() {
                    break;
                }
            }
        });

        let mut tts_started = false;
        let mut reflex_fired_this_turn = false;
        let mut pending_go_away_resume = false;
        let mut turn_tools: Vec<Value> = Vec::new();
        let mut turn_tool_errors: u32 = 0;
        let mut turn_interrupted = false;
        let mut turn_reflex_id: Option<String> = None;
        let mut turn_started_at: Option<tokio::time::Instant> = None;
        let mut user_buf = String::new();
        let mut assistant_buf = String::new();
        let mut in_flight_tools: HashMap<String, tokio::task::JoinHandle<()>> = HashMap::new();
        let mut cancelled_ids: HashSet<String> = HashSet::new();
        let (tool_done_tx, mut tool_done_rx) =
            mpsc::unbounded_channel::<(String, String, Value)>();

        let exit = 'session: loop {
            tokio::select! {
                cin = c_in_rx.recv() => {
                    match cin {
                        Some(ClientInput::Pcm(pcm)) => {
                            let payload = encode_realtime_pcm_frame(&pcm);
                            if g_out_tx.send(payload).is_err() {
                                push_bounded_pcm(
                                    &mut pending_resume_pcm,
                                    &mut pending_resume_bytes,
                                    pcm,
                                    RESUME_PCM_MAX_BYTES,
                                );
                                if last_resumption_handle.is_some() && resume_attempts < MAX_RESUMES {
                                    break SessionLoopExit::Resume {
                                        reason: "upstream send closed".into(),
                                        is_go_away: false,
                                    };
                                }
                                break SessionLoopExit::Fatal {
                                    code: "gemini_disconnected",
                                    message: "Gemini upstream closed".into(),
                                };
                            }
                        }
                        Some(ClientInput::Image {
                            id,
                            mime_type,
                            data_b64,
                            error,
                        }) => {
                            let waiter = if let Some(req_id) = id.as_deref() {
                                pending_camera.lock().await.remove(req_id)
                            } else {
                                None
                            };
                            if let Some(err_msg) = error {
                                if let Some(tx) = waiter {
                                    let _ = tx.send(Err(err_msg));
                                }
                            } else {
                                match encode_realtime_image_frame(&data_b64, &mime_type) {
                                    Ok(frame) => {
                                        let _ = g_out_tx.send(frame);
                                        if let Some(tx) = waiter {
                                            let _ = tx.send(Ok((mime_type, data_b64)));
                                        }
                                    }
                                    Err(err_msg) => {
                                        if let Some(tx) = waiter {
                                            let _ = tx.send(Err(err_msg));
                                        }
                                    }
                                }
                            }
                        }
                        Some(ClientInput::Stop) | None => {
                            break SessionLoopExit::ClientClosed;
                        }
                    }
                }
                done = tool_done_rx.recv() => {
                    let Some((call_id, name, res)) = done else { continue };
                    in_flight_tools.remove(&call_id);
                    if cancelled_ids.remove(&call_id) {
                        tracing::info!("ignored cancelled voice tool call: {name} ({call_id})");
                        continue;
                    }
                    let ok = res.get("ok").and_then(|v| v.as_bool()) == Some(true);
                    turn_tools.push(json!({ "name": name, "ok": ok }));
                    if !ok {
                        turn_tool_errors = turn_tool_errors.saturating_add(1);
                    }
                    if ok {
                        tracing::info!("voice tool call: {name} -> ok");
                        #[cfg(feature = "copilot")]
                        if name == "copilot_stop" {
                            let _ = c_tx
                                .send(Message::Text(
                                    json!({ "type": "clear_card" }).to_string().into(),
                                ))
                                .await;
                            spawn_display_forward(&state, "tv_clear_card", json!({}));
                        }
                        if let Some(card) = build_tool_card(&name, &res) {
                            let _ = c_tx
                                .send(Message::Text(card.to_string().into()))
                                .await;
                            spawn_display_forward(&state, "tv_show_card", card);
                        }
                        if name == "voice_mode" {
                            let _ = c_tx
                                .send(Message::Text(
                                    json!({
                                        "type": "voice_config",
                                        "mode": res.get("mode").cloned().unwrap_or(Value::Null),
                                        "playbackSpeed": res.get("playbackSpeed").cloned().unwrap_or(Value::Null),
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                        }
                        if name == "end_session" {
                            let reason = res
                                .get("reason")
                                .and_then(|v| v.as_str())
                                .unwrap_or("user_goodbye");
                            let _ = c_tx
                                .send(Message::Text(
                                    json!({ "type": "end_session", "reason": reason })
                                        .to_string()
                                        .into(),
                                ))
                                .await;
                        }
                    } else {
                        tracing::warn!("voice tool call failed: {name} -> {res}");
                    }
                    let resp = json!({
                        "toolResponse": {
                            "functionResponses": [{
                                "id": call_id,
                                "name": name,
                                "response": res,
                            }]
                        }
                    });
                    let _ = g_out_tx.send(resp.to_string());
                }
                next = g_rx.next() => {
                    let Some(res) = next else {
                        if last_resumption_handle.is_some() && resume_attempts < MAX_RESUMES {
                            break SessionLoopExit::Resume {
                                reason: "stream ended".into(),
                                is_go_away: false,
                            };
                        }
                        break SessionLoopExit::CleanClose;
                    };
                    let msg = match res {
                        Ok(TgMessage::Close(frame)) => {
                            tracing::warn!("gemini ws closed: {frame:?}");
                            let is_normal = frame
                                .as_ref()
                                .map(|f| f.code == tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode::Normal)
                                .unwrap_or(false);
                            if is_normal {
                                break SessionLoopExit::CleanClose;
                            }
                            let reason = frame
                                .map(|f| f.reason.to_string())
                                .unwrap_or_else(|| "connection closed".into());
                            if last_resumption_handle.is_some() && resume_attempts < MAX_RESUMES {
                                break SessionLoopExit::Resume { reason, is_go_away: false };
                            }
                            break SessionLoopExit::Fatal {
                                code: "gemini_disconnected",
                                message: reason,
                            };
                        }
                        Ok(m) => m,
                        Err(err) => {
                            tracing::warn!("gemini ws error: {err}");
                            if last_resumption_handle.is_some() && resume_attempts < MAX_RESUMES {
                                break SessionLoopExit::Resume {
                                    reason: err.to_string(),
                                    is_go_away: false,
                                };
                            }
                            break SessionLoopExit::Fatal {
                                code: "gemini_disconnected",
                                message: err.to_string(),
                            };
                        }
                    };
                    let Some(ev) = ws_msg_to_json(&msg) else {
                        continue;
                    };

                    if let Some(new_handle) = ev
                        .pointer("/sessionResumptionUpdate/newHandle")
                        .and_then(|v| v.as_str())
                    {
                        if !new_handle.trim().is_empty() {
                            last_resumption_handle = Some(new_handle.to_string());
                            tracing::debug!("gemini session resumption handle updated");
                        }
                    }

                    if ev.get("goAway").is_some() {
                        tracing::warn!(
                            "gemini live goAway received (has_handle={}, tts_started={tts_started})",
                            last_resumption_handle.is_some()
                        );
                        if last_resumption_handle.is_some() && resume_attempts < MAX_RESUMES {
                            if !tts_started {
                                break SessionLoopExit::Resume {
                                    reason: "goAway".into(),
                                    is_go_away: true,
                                };
                            }
                            pending_go_away_resume = true;
                        } else {
                            let _ = c_tx
                                .send(Message::Text(
                                    json!({
                                        "type": "notice",
                                        "code": "gemini_go_away",
                                        "message": "Voice session expiring soon"
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                        }
                    }

                    if let Some(ids) = ev
                        .pointer("/toolCallCancellation/ids")
                        .and_then(|v| v.as_array())
                    {
                        for id_val in ids {
                            if let Some(cid) = id_val.as_str() {
                                cancelled_ids.insert(cid.to_string());
                                if let Some(handle) = in_flight_tools.remove(cid) {
                                    handle.abort();
                                }
                            }
                        }
                    }

                    if let Some(calls) = ev
                        .pointer("/toolCall/functionCalls")
                        .and_then(|v| v.as_array())
                    {
                        for call in calls {
                            let call_id = call.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                            let name = call.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                            let args = call.get("args").cloned().unwrap_or_else(|| json!({}));
                            if should_suppress_tv_duck_restore_tool(&name) {
                                media_duck.suppress_tv_restore();
                            }
                            if should_suppress_ha_duck_restore_tool(&name, &args) {
                                media_duck.suppress_ha_restore();
                            }
                            let _ = c_tx
                                .send(Message::Text(
                                    json!({ "type": "tool_call", "name": name })
                                        .to_string()
                                        .into(),
                                ))
                                .await;
                            let st = state.clone();
                            let tools_arc = scm_tools.clone();
                            let owners_arc = tool_owners.clone();
                            let done_tx = tool_done_tx.clone();
                            let cid = call_id.clone();
                            let name_bg = name.clone();
                            let handle = if name_bg == "camera_look" {
                                if !has_camera {
                                    tokio::spawn(async move {
                                        let _ = done_tx.send((
                                            cid,
                                            name_bg,
                                            json!({ "ok": false, "error": "client has no camera capability" }),
                                        ));
                                    })
                                } else {
                                    let facing = args
                                        .get("facing")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("back");
                                    let (img_tx, img_rx) = oneshot::channel();
                                    let req_id = if cid.is_empty() {
                                        format!("cam-{}", now_unix_ms())
                                    } else {
                                        cid.clone()
                                    };
                                    pending_camera.lock().await.insert(req_id.clone(), img_tx);
                                    let _ = c_tx
                                        .send(Message::Text(
                                            json!({
                                                "type": "capture_image",
                                                "id": req_id,
                                                "facing": facing,
                                            })
                                            .to_string()
                                            .into(),
                                        ))
                                        .await;
                                    let pending_bg = pending_camera.clone();
                                    tokio::spawn(async move {
                                        let res = match tokio::time::timeout(
                                            Duration::from_secs(6),
                                            img_rx,
                                        )
                                        .await
                                        {
                                            Ok(Ok(Ok((mime, b64)))) => json!({
                                                "ok": true,
                                                "captured": true,
                                                "mimeType": mime,
                                                "bytes": (b64.len() * 3) / 4,
                                                "note": "Image frame sent to your vision input; describe what you see directly."
                                            }),
                                            Ok(Ok(Err(e))) => json!({ "ok": false, "error": e }),
                                            Ok(Err(_)) => json!({ "ok": false, "error": "camera capture cancelled" }),
                                            Err(_) => {
                                                pending_bg.lock().await.remove(&req_id);
                                                json!({ "ok": false, "error": "camera capture timed out" })
                                            }
                                        };
                                        let _ = done_tx.send((cid, name_bg, res));
                                    })
                                }
                            } else {
                                tokio::spawn(async move {
                                    let res = execute_live_tool(&st, &tools_arc, &owners_arc, &name_bg, &args).await;
                                    let _ = done_tx.send((cid, name_bg, res));
                                })
                            };
                            if !call_id.is_empty() {
                                in_flight_tools.insert(call_id, handle);
                            }
                        }
                    }

                    let Some(sc) = ev.get("serverContent") else {
                        continue;
                    };
                    if sc.get("interrupted").and_then(|v| v.as_bool()) == Some(true) {
                        assistant_buf.clear();
                        tts_started = false;
                        reflex_fired_this_turn = false;
                        turn_interrupted = true;
                        let _ = c_tx
                            .send(Message::Text(
                                json!({ "type": "tts_end", "interrupted": true })
                                    .to_string()
                                    .into(),
                            ))
                            .await;
                        let _ = c_tx
                            .send(Message::Text(
                                json!({ "type": "speech_started" }).to_string().into(),
                            ))
                            .await;
                    }
                    if let Some(txt) = sc.pointer("/inputTranscription/text").and_then(|v| v.as_str()) {
                        if turn_started_at.is_none() && !txt.trim().is_empty() {
                            turn_started_at = Some(tokio::time::Instant::now());
                        }
                        user_buf.push_str(txt);
                        if !txt.trim().is_empty() {
                            let _ = c_tx
                                .send(Message::Text(
                                    json!({ "type": "transcript_interim", "text": txt })
                                        .to_string()
                                        .into(),
                                ))
                                .await;
                            if !reflex_fired_this_turn {
                                if let Some(reflex) = match_reflex(&prog, &user_buf) {
                                    reflex_fired_this_turn = true;
                                    turn_reflex_id = Some(reflex.id.clone());
                                    let rid = reflex.id.clone();
                                    if should_suppress_tv_duck_restore_reflex(&rid) {
                                        media_duck.suppress_tv_restore();
                                    }
                                    let body = reflex.body.clone();
                                    let prog_bg = prog.clone();
                                    let st_bg = state.clone();
                                    tracing::info!("voice reflex fired: {rid}");
                                    let _ = c_tx
                                        .send(Message::Text(
                                            json!({ "type": "reflex", "id": rid })
                                                .to_string()
                                                .into(),
                                        ))
                                        .await;
                                    tokio::spawn(async move {
                                        let ctx = scm_ctx(&st_bg, st_bg.config.allow_eval_shell);
                                        if let Err(err) =
                                            eval_scm_block_with_prog(&prog_bg, &body, &[], &ctx)
                                                .await
                                        {
                                            tracing::warn!("voice reflex '{rid}' failed: {err}");
                                        }
                                    });
                                }
                            }
                        }
                    }
                    if let Some(txt) = sc
                        .pointer("/outputTranscription/text")
                        .and_then(|v| v.as_str())
                    {
                        assistant_buf.push_str(txt);
                    }
                    if let Some(parts) = sc.pointer("/modelTurn/parts").and_then(|v| v.as_array()) {
                        for p in parts {
                            if let Some(data) = p.pointer("/inlineData/data").and_then(|v| v.as_str()) {
                                if let Ok(pcm) = B64.decode(data) {
                                    if !tts_started {
                                        tts_started = true;
                                        let _ = c_tx
                                            .send(Message::Text(
                                                json!({ "type": "tts_start", "sampleRate": 24000 })
                                                    .to_string()
                                                    .into(),
                                            ))
                                            .await;
                                    }
                                    if c_tx.send(Message::Binary(pcm.into())).await.is_err() {
                                        break 'session SessionLoopExit::ClientClosed;
                                    }
                                }
                            }
                        }
                    }
                    if sc.get("turnComplete").and_then(|v| v.as_bool()) == Some(true) {
                        let u = user_buf.trim().to_string();
                        let a = assistant_buf.trim().to_string();
                        user_buf.clear();
                        assistant_buf.clear();
                        if !u.is_empty() {
                            let _ = state.store.append_message("general", "user", &u);
                        }
                        if !a.is_empty() {
                            let _ = state.store.append_message("general", "assistant", &a);
                        }
                        if !u.is_empty() || !a.is_empty() {
                            tracing::info!("voice turn: user={u:?} assistant={a:?}");
                            let latency_ms = turn_started_at
                                .map(|t| t.elapsed().as_millis() as u64)
                                .unwrap_or(0);
                            let friction_score = crate::store::compute_friction_score(
                                turn_tool_errors,
                                turn_interrupted,
                                latency_ms,
                                &u,
                            );
                            let brain_rev = state.brain.read().await.rev.clone();
                            let _ = state.store.record_episode(&EpisodeInput {
                                brain_rev,
                                node_id: state.config.node_id.clone(),
                                user_text: u.clone(),
                                assistant_text: a.clone(),
                                tools_json: Value::Array(turn_tools.clone()).to_string(),
                                tool_errors: turn_tool_errors,
                                reflex_id: turn_reflex_id.clone(),
                                interrupted: turn_interrupted,
                                latency_ms,
                                friction_score,
                            });
                            let st_sync = state.clone();
                            tokio::spawn(async move {
                                broadcast_and_sync_messages(st_sync.clone()).await;
                                broadcast_and_sync_episodes(st_sync).await;
                            });
                            session_turns
                                .write()
                                .await
                                .push(format!("User: {u}\nMayphus: {a}"));
                        }
                        reflex_fired_this_turn = false;
                        turn_tools.clear();
                        turn_tool_errors = 0;
                        turn_interrupted = false;
                        turn_reflex_id = None;
                        turn_started_at = None;
                        if tts_started {
                            tts_started = false;
                            let _ = c_tx
                                .send(Message::Text(
                                    json!({ "type": "tts_end" }).to_string().into(),
                                ))
                                .await;
                        }
                        let _ = c_tx
                            .send(Message::Text(
                                json!({ "type": "turn_done", "ok": true })
                                    .to_string()
                                    .into(),
                            ))
                            .await;
                        if pending_go_away_resume
                            && last_resumption_handle.is_some()
                            && resume_attempts < MAX_RESUMES
                        {
                            break SessionLoopExit::Resume {
                                reason: "goAway after turnComplete".into(),
                                is_go_away: true,
                            };
                        }
                    }
                }
            }
        };

        for (_, h) in in_flight_tools.drain() {
            h.abort();
        }
        g_writer.abort();

        match exit {
            SessionLoopExit::ClientClosed | SessionLoopExit::CleanClose => break,
            SessionLoopExit::Fatal { code, message } => {
                let _ = c_tx
                    .send(Message::Text(
                        json!({ "type": "error", "code": code, "message": message })
                            .to_string()
                            .into(),
                    ))
                    .await;
                break;
            }
            SessionLoopExit::Resume { reason, is_go_away } => {
                let Some(handle) = last_resumption_handle.clone() else {
                    break;
                };
                if !is_go_away {
                    resume_attempts = resume_attempts.saturating_add(1);
                }
                tracing::info!(
                    "resuming gemini live session (attempt {resume_attempts}/{MAX_RESUMES}, reason={reason})"
                );
                let mut reconnect_fut = Box::pin(connect_and_setup_gemini(
                    &url,
                    &state.config.gemini_live_model,
                    &state.config.voice,
                    &instructions,
                    &tool_decls,
                    Some(&handle),
                ));
                let mut client_stopped = false;
                let reconnected = loop {
                    tokio::select! {
                        res = &mut reconnect_fut => break Some(res),
                        cin = c_in_rx.recv() => {
                            match cin {
                                Some(ClientInput::Pcm(pcm)) => {
                                    push_bounded_pcm(
                                        &mut pending_resume_pcm,
                                        &mut pending_resume_bytes,
                                        pcm,
                                        RESUME_PCM_MAX_BYTES,
                                    );
                                }
                                Some(ClientInput::Image { id, .. }) => {
                                    if let Some(req_id) = id.as_deref() {
                                        if let Some(tx) = pending_camera.lock().await.remove(req_id)
                                        {
                                            let _ = tx.send(Err(
                                                "voice session reconnecting".into(),
                                            ));
                                        }
                                    }
                                }
                                Some(ClientInput::Stop) | None => {
                                    client_stopped = true;
                                    break None;
                                }
                            }
                        }
                    }
                };
                if client_stopped {
                    break;
                }
                match reconnected {
                    Some(Ok(ws)) => {
                        active_gemini = ws;
                        tracing::info!("gemini live session resumed cleanly");
                    }
                    Some(Err((code, msg))) => {
                        tracing::warn!("gemini live resume failed ({code}): {msg}");
                        let _ = c_tx
                            .send(Message::Text(
                                json!({ "type": "error", "code": code, "message": msg })
                                    .to_string()
                                    .into(),
                            ))
                            .await;
                        break;
                    }
                    None => break,
                }
            }
        }
    }

    client_reader.abort();

    let (keep_msgs, keep_eps, keep_bus) = if state.config.self_evolve {
        (2000, 2000, 1000)
    } else {
        (500, 500, 300)
    };
    let _ = state.store.maintenance(keep_msgs, keep_eps, keep_bus);

    let transcript = session_turns.read().await.join("\n\n");
    let has_text_llm = !state.config.deepinfra_api_key.trim().is_empty()
        || !state.config.gemini_api_key.trim().is_empty();
    if !transcript.trim().is_empty() && has_text_llm {
        let state_bg = state.clone();
        tokio::spawn(async move {
            let llm = TextLlmConfig {
                deepinfra_api_key: &state_bg.config.deepinfra_api_key,
                deepinfra_base_url: &state_bg.config.deepinfra_base_url,
                deepinfra_model: &state_bg.config.deepinfra_model,
                gemini_api_key: &state_bg.config.gemini_api_key,
                gemini_model: &state_bg.config.gemini_memory_model,
            };
            let (mut existing, known_context) = {
                let brain = state_bg.brain.read().await;
                let mut known: Vec<String> = brain
                    .program
                    .facts
                    .iter()
                    .map(|(k, v)| format!("fact {k} = {v}"))
                    .collect();
                for r in &brain.program.auto_rules {
                    known.push(format!("automation rule {} ({:?})", r.id, r.trigger));
                }
                (brain.program.memories.clone(), known)
            };
            if let Ok(dynamic) = state_bg.store.list_memories(50) {
                existing.extend(dynamic);
            }
            if let Ok(updates) = synthesize_session_memory_updates(
                &state_bg.http,
                llm,
                &transcript,
                &existing,
                &known_context,
            )
            .await
            {
                let mut mutated = false;
                for u in updates {
                    match u {
                        MemoryUpdate::Add { tier, note } => {
                            if state_bg
                                .store
                                .add_memory_tiered(&note, "voice_synthesis", &tier)
                                .unwrap_or(false)
                            {
                                mutated = true;
                            }
                            existing.push(note);
                        }
                        MemoryUpdate::Reinforce(q) => {
                            if state_bg.store.reinforce_memory(&q).unwrap_or(0) > 0 {
                                mutated = true;
                            }
                        }
                        MemoryUpdate::Replace { old, new, tier } => {
                            if !state_bg
                                .store
                                .forget_memory(&old)
                                .unwrap_or_default()
                                .is_empty()
                            {
                                mutated = true;
                            }
                            if state_bg
                                .store
                                .add_memory_tiered(&new, "voice_synthesis", &tier)
                                .unwrap_or(false)
                            {
                                mutated = true;
                            }
                            existing.push(new);
                        }
                        MemoryUpdate::Forget(q) => {
                            if !state_bg
                                .store
                                .forget_memory(&q)
                                .unwrap_or_default()
                                .is_empty()
                            {
                                mutated = true;
                            }
                        }
                    }
                }
                if mutated {
                    let st_sync = state_bg.clone();
                    tokio::spawn(async move {
                        broadcast_and_sync_memories(st_sync).await;
                    });
                }
            }
            // Scheme evolution is owned solely by the overnight RSI scheduler (core/src/rsi.rs).
        });
    }
}

fn normalize_tool_parameters_schema(mut raw: Value) -> Value {
    let is_json_schema = raw
        .get("properties")
        .map(|p| p.is_object())
        .unwrap_or(false);
    let mut schema = if is_json_schema {
        if let Some(obj) = raw.as_object_mut() {
            obj.insert("type".to_string(), json!("OBJECT"));
        }
        raw
    } else {
        json!({
            "type": "OBJECT",
            "properties": raw
        })
    };
    if let Some(props) = schema.get_mut("properties").and_then(|v| v.as_object_mut()) {
        for prop in props.values_mut() {
            if let Some(p) = prop.as_object_mut() {
                let is_array = p
                    .get("type")
                    .and_then(|v| v.as_str())
                    .map(|s| s.eq_ignore_ascii_case("array"))
                    .unwrap_or(false);
                if is_array && !p.contains_key("items") {
                    p.insert("items".to_string(), json!({ "type": "string" }));
                }
            }
        }
    }
    schema
}

fn remove_rule_from_scm(source: &str, rule_id: &str) -> String {
    remove_top_level_form(source, "rule", rule_id)
}

fn upsert_rule_in_scm(source: &str, rule_id: &str, rule_sexp: &str) -> String {
    upsert_top_level_form(source, "rule", rule_id, rule_sexp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_weather_card_from_wrapped_tool_result() {
        let wrapped = json!({
            "ok": true,
            "result": {
                "location": "Hangzhou, China",
                "condition": "Overcast",
                "temperature_c": 2.9,
                "feels_like_c": 1.0,
                "humidity_pct": 80.0,
                "wind_kmh": 9.0,
                "today": { "low_c": -6.0, "high_c": 4.8, "rain_prob_pct": 10.0 },
                "tomorrow": { "low_c": -3.0, "high_c": 7.0, "rain_prob_pct": 20.0 }
            }
        });
        let card = build_tool_card("weather", &wrapped).expect("weather card");
        assert_eq!(card["type"], "show_card");
        assert_eq!(card["kind"], "weather");
        let svg = card["svg"].as_str().expect("weather svg");
        assert!(svg.contains("<svg"));
        assert!(svg.contains("3°"));
        assert!(svg.contains("Hangzhou, China"));
        assert!(svg.contains("Overcast"));
        assert!(svg.contains("Rain 10%"));
        assert!(build_tool_card("memory_write", &wrapped).is_none());
    }

    #[test]
    fn upserts_and_removes_rules_cleanly() {
        let src = "(fact city \"Hangzhou\")\n";
        let r1 = "(rule desk-lamp-sunrise\n  (at sunrise)\n  (do (ha-call \"light\" \"turn_on\" \"light.a\")))";
        let added = upsert_rule_in_scm(src, "desk-lamp-sunrise", r1);
        assert!(added.contains("desk-lamp-sunrise"));
        assert!(added.contains("(fact city \"Hangzhou\")"));

        let r2 = "(rule desk-lamp-sunrise\n  (at sunset)\n  (do (ha-call \"light\" \"turn_off\" \"light.a\")))";
        let replaced = upsert_rule_in_scm(&added, "desk-lamp-sunrise", r2);
        assert_eq!(replaced.matches("(rule desk-lamp-sunrise").count(), 1);
        assert!(replaced.contains("(at sunset)"));

        let removed = remove_rule_from_scm(&replaced, "desk-lamp-sunrise");
        assert!(!removed.contains("desk-lamp-sunrise"));
        assert!(removed.contains("(fact city \"Hangzhou\")"));

        // Comments and string literals mentioning the rule must stay untouched,
        // and parens inside comments within a rule body must not confuse depth tracking.
        let tricky = "; keep (rule foo \"doc\")\n(fact note \"mention (rule foo)\")\n(rule foo\n  (at sunrise) ; extra )\n  (do (ha-call \"light\" \"turn_on\" \"light.b\")))\n(fact after \"ok\")\n";
        let cleaned = remove_rule_from_scm(tricky, "foo");
        assert!(cleaned.contains("; keep (rule foo \"doc\")"));
        assert!(cleaned.contains("(fact note \"mention (rule foo)\")"));
        assert!(cleaned.contains("(fact after \"ok\")"));
        assert!(!cleaned.contains("(at sunrise)"));
    }

    #[test]
    fn normalizes_both_flat_and_full_json_tool_schemas() {
        let flat = normalize_tool_parameters_schema(json!({
            "items": { "type": "array" },
            "title": { "type": "string" }
        }));
        assert_eq!(flat["type"], "OBJECT");
        assert_eq!(flat["properties"]["items"]["items"]["type"], "string");
        assert_eq!(flat["properties"]["title"]["type"], "string");

        let full = normalize_tool_parameters_schema(json!({
            "type": "object",
            "properties": {
                "state": { "type": "string" },
                "items": { "type": "array" }
            },
            "required": ["state"]
        }));
        assert_eq!(full["type"], "OBJECT");
        assert_eq!(full["required"], json!(["state"]));
        assert_eq!(full["properties"]["state"]["type"], "string");
        assert_eq!(full["properties"]["items"]["items"]["type"], "string");
        assert!(full["properties"].get("properties").is_none());
    }

    #[test]
    fn plans_ha_media_duck_for_playing_players_only() {
        let states = vec![
            json!({
                "entity_id": "media_player.speaker",
                "state": "playing",
                "attributes": {
                    "supported_features": 152461,
                    "volume_level": 0.6,
                    "is_volume_muted": false
                }
            }),
            json!({
                "entity_id": "media_player.living_room_streaming_stick_4k",
                "state": "playing",
                "attributes": {
                    "supported_features": 151481,
                    "is_volume_muted": false
                }
            }),
            json!({
                "entity_id": "media_player.muted_tv",
                "state": "playing",
                "attributes": {
                    "supported_features": 152461,
                    "volume_level": 0.8,
                    "is_volume_muted": true
                }
            }),
            json!({
                "entity_id": "media_player.pause_only",
                "state": "playing",
                "attributes": {
                    "supported_features": 1
                }
            }),
            json!({
                "entity_id": "media_player.idle_tv",
                "state": "idle",
                "attributes": {
                    "supported_features": 152461,
                    "volume_level": 0.5
                }
            }),
            json!({
                "entity_id": "media_player.off_tv",
                "state": "off",
                "attributes": {
                    "supported_features": 152461,
                    "volume_level": 0.5
                }
            }),
            json!({
                "entity_id": "light.living_room",
                "state": "on",
                "attributes": {
                    "supported_features": 152461
                }
            }),
        ];
        let plan = plan_ha_media_ducks(&states);
        assert_eq!(
            plan,
            vec![
                HaMediaDuckAction::DuckVolume {
                    entity_id: "media_player.speaker".into(),
                    target: 0.15,
                    prev: 0.6,
                },
                HaMediaDuckAction::Mute {
                    entity_id: "media_player.living_room_streaming_stick_4k".into(),
                },
                HaMediaDuckAction::Pause {
                    entity_id: "media_player.pause_only".into(),
                },
            ]
        );
    }

    #[test]
    fn bounded_pcm_buffer_drops_oldest_and_caps_size() {
        let mut buf = VecDeque::new();
        let mut total = 0usize;
        push_bounded_pcm(&mut buf, &mut total, vec![1; 4], 10);
        push_bounded_pcm(&mut buf, &mut total, vec![2; 4], 10);
        assert_eq!(total, 8);
        assert_eq!(buf.len(), 2);

        push_bounded_pcm(&mut buf, &mut total, vec![3; 4], 10);
        assert_eq!(total, 8);
        assert_eq!(buf[0], vec![2; 4]);
        assert_eq!(buf[1], vec![3; 4]);

        push_bounded_pcm(&mut buf, &mut total, (0u8..16).collect(), 10);
        assert_eq!(total, 10);
        assert_eq!(buf.len(), 1);
        assert_eq!(buf[0], (6u8..16).collect::<Vec<_>>());
    }

    #[cfg(feature = "jobs")]
    #[test]
    fn appends_pending_decisions_context_safely() {
        let mut base = "Base instructions".to_string();
        append_pending_decisions_context(&mut base, &[]);
        assert_eq!(base, "Base instructions");

        let long_cn = "拟议规则：".to_string() + &"夜".repeat(200);
        let decisions = vec![
            crate::jobs::DecisionRecord {
                id: 7,
                job_id: 42,
                question: format!("\n  {long_cn}\n(rule test (at sunrise))"),
                status: "pending".into(),
                answer: None,
                created_at_ms: 0,
                resolved_at_ms: None,
            },
            crate::jobs::DecisionRecord {
                id: 8,
                job_id: 43,
                question: "Approve new reflex?".into(),
                status: "pending".into(),
                answer: None,
                created_at_ms: 0,
                resolved_at_ms: None,
            },
        ];
        append_pending_decisions_context(&mut base, &decisions);
        assert!(base.contains("## Pending Human Decisions (2)"));
        assert!(base.contains("- Decision #7 (job #42): 拟议规则："));
        assert!(base.contains("..."));
        assert!(base.contains("- Decision #8 (job #43): Approve new reflex?"));
        assert!(base.contains("mayphus decisions"));
        assert!(base.contains("decision_resolve"));
    }

    #[test]
    fn suppresses_media_duck_restore_on_user_playback_actions() {
        for tool in [
            "tv_stop",
            "tv_pause",
            "tv_play_pause",
            "tv_calm",
            "tv_play",
            "tv_next",
            "tv_resume",
        ] {
            assert!(should_suppress_tv_duck_restore_tool(tool), "tool={tool}");
        }
        assert!(!should_suppress_tv_duck_restore_tool("tv_status"));
        assert!(!should_suppress_tv_duck_restore_tool("tv_volume_up"));
        assert!(!should_suppress_tv_duck_restore_tool("weather"));

        for rid in ["tv-stop", "tv-pause", "tv-resume", "tv-play-pause", "tv-next"] {
            assert!(should_suppress_tv_duck_restore_reflex(rid), "rid={rid}");
        }
        assert!(!should_suppress_tv_duck_restore_reflex("tv-volume-up"));
        assert!(!should_suppress_tv_duck_restore_reflex("tv-mute"));

        assert!(should_suppress_ha_duck_restore_tool(
            "ha_service",
            &json!({ "domain": "media_player", "service": "media_pause" })
        ));
        assert!(should_suppress_ha_duck_restore_tool(
            "ha_service",
            &json!({ "domain": "media_player", "service": "media_stop" })
        ));
        assert!(!should_suppress_ha_duck_restore_tool(
            "ha_service",
            &json!({ "domain": "light", "service": "turn_off" })
        ));

        assert!(should_restore_ducked_tv_from_status(&json!({
            "output": { "active": true, "playing": false }
        })));
        assert!(!should_restore_ducked_tv_from_status(&json!({
            "output": { "active": true, "playing": true }
        })));
        assert!(!should_restore_ducked_tv_from_status(&json!({
            "output": { "active": false }
        })));
        assert!(!should_restore_ducked_tv_from_status(&json!({
            "result": { "active": false, "playing": false }
        })));
    }

    #[tokio::test]
    async fn execute_live_tool_rejects_disallowed_policy_tools() {
        let dir = std::env::temp_dir().join(format!("mayphus-voice-policy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(crate::store::NodeStore::open(&dir).expect("store"));
        save_mayphus_scm(&dir, "(tools-deny scm_read)").expect("save scm");
        let mut cfg = crate::config::NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        let state = AppState {
            config: cfg,
            store,
            #[cfg(feature = "jobs")]
            jobs: Arc::new(crate::jobs::JobStore::open(&dir).expect("jobs")),
            brain: Arc::new(tokio::sync::RwLock::new(
                crate::scm::CompiledBrain::load(&dir),
            )),
            http: reqwest::Client::new(),
            peers: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            peer_senders: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            pending_calls: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            diagnostics: Arc::new(tokio::sync::RwLock::new(
                crate::node::NodeDiagnostics::default(),
            )),
            local_tools: Arc::new(vec![]),
            tool_executor: None,
        };
        let res = execute_live_tool(&state, &[], &HashMap::new(), "scm_read", &json!({})).await;
        assert_eq!(res.get("ok").and_then(|v| v.as_bool()), Some(false));
        assert!(res
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .contains("disabled by active policy"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn default_voice_toolset_stays_lean() {
        let dir = std::env::temp_dir().join(format!("mayphus-voice-lean-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(crate::store::NodeStore::open(&dir).expect("store"));
        let mut cfg = crate::config::NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.ha_url.clear();
        cfg.ha_token.clear();
        let state = AppState {
            config: cfg,
            store,
            #[cfg(feature = "jobs")]
            jobs: Arc::new(crate::jobs::JobStore::open(&dir).expect("jobs")),
            brain: Arc::new(tokio::sync::RwLock::new(
                crate::scm::CompiledBrain::load(&dir),
            )),
            http: reqwest::Client::new(),
            peers: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            peer_senders: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            pending_calls: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            diagnostics: Arc::new(tokio::sync::RwLock::new(
                crate::node::NodeDiagnostics::default(),
            )),
            local_tools: Arc::new(vec![]),
            tool_executor: None,
        };
        let scm_tools = state.brain.read().await.program.tools.clone();
        let (decls, _) = build_live_tools(&state, &scm_tools, false).await;
        let names: Vec<&str> = decls
            .iter()
            .filter_map(|d| d.get("name").and_then(|v| v.as_str()))
            .collect();
        let mut max_tools = 12usize;
        #[cfg(feature = "jobs")]
        {
            max_tools += 3;
        }
        #[cfg(feature = "copilot")]
        {
            max_tools += 4;
        }
        assert!(
            names.len() <= max_tools,
            "default voice toolset bloated ({} > {max_tools} tools): {names:?}",
            names.len()
        );
        for dev_only in ["scm_read", "scm_save", "scm_eval", "peer_list", "web_fetch", "rule_add"] {
            assert!(
                !names.contains(&dev_only),
                "dev/admin tool '{dev_only}' should not be in default voice toolset: {names:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
