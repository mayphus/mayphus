//! Dynamic Room Atmosphere module — extends Mayphus's Dynamic UI from one screen to the
//! whole physical room: full-bleed 16:9 scene imagery, optional warp transition, floating
//! PIP HUD (Time PIP / Orbit HUD / Ambient clock), Echo Dot RGB rings & chimes, Mi 8 LED,
//! and Home Assistant room lighting. Works with any active persona.

use crate::a2ui::{
    build_atmosphere_surface, parse_hex_rgb, AtmosphereCardSpec, AtmospherePipSpec,
};
use mayphus::config::{civil_date_time, tz_offset_secs};
use mayphus::mesh::{call_peer_tool_with_timeout, peer_has_feature};
use mayphus::node::{now_unix_ms, AppState, AtmospherePip, AtmosphereState, Module};
use mayphus::prompt::{is_in_quiet_hours, DEFAULT_QUIET_HOURS};
use serde_json::{json, Value};
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;
use tokio::sync::oneshot;
use tracing::{info, warn};

const HA_CONTEXT_TOOL: &str = "mcp_homeassistant_homeassistant__getlivecontext";
const HA_LIGHT_SET_TOOL: &str = "mcp_homeassistant_light__hasslightset";
const HA_TURN_OFF_TOOL: &str = "mcp_homeassistant_intent__hassturnoff";
const HA_TURN_ON_TOOL: &str = "mcp_homeassistant_intent__hassturnon";

pub struct AtmosphereModule;

impl Module for AtmosphereModule {
    fn tool_decls(&self) -> Vec<Value> {
        vec![json!({
            "name": "atmosphere",
            "description": "Transform the whole room into a dynamic atmosphere (time travel, cozy environments, space, sci-fi worlds, focus moods) for ANY active persona. Orchestrates all screens (16:9 atmospheric scene backdrop, optional warp transition, floating PIP HUD), Echo Dot LED rings & chimes, Mi 8 LED, and Home Assistant room lighting. Pass `year` for time travel (auto-enables warp transition + TIME PIP). Use `action='clear'` to return to normal.",
            "voice": false,
            "parameters": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "description": "set (default), clear (return to normal), or status"
                    },
                    "title": {
                        "type": "string",
                        "description": "Scene title or destination (e.g. 'Shanghai', 'Rainy Kyoto Tea House', 'Saturn Orbit')."
                    },
                    "location": {
                        "type": "string",
                        "description": "Alias for title when describing a place/destination."
                    },
                    "mood": {
                        "type": "string",
                        "description": "Atmospheric description of era, weather, lighting, and surroundings."
                    },
                    "year": {
                        "type": "string",
                        "description": "Optional target year for time travel (e.g. '2060', '1988', '742', '221 BCE'). Auto-enables warp transition and TIME PIP."
                    },
                    "date": {
                        "type": "string",
                        "description": "Optional date or season label (e.g. 'Jul 20', 'Spring')."
                    },
                    "transition": {
                        "type": "string",
                        "description": "Visual/room transition: 'warp' (auto when year is set) or 'fade' (default for ambient moods)."
                    },
                    "pip": {
                        "type": "object",
                        "description": "Optional floating corner PIP HUD ({ label, value, meta, delta, showClock }). Auto-populated for time travel or ambient clock."
                    },
                    "imagePrompt": {
                        "type": "string",
                        "description": "Optional English cinematic 16:9 scene prompt for generating the atmospheric backdrop."
                    },
                    "accent": {
                        "type": "string",
                        "description": "Optional hex accent color (e.g. '#38BDF8', '#F59E0B'). Auto-picked from era/mood if omitted."
                    },
                    "ledPattern": {
                        "type": "string",
                        "description": "Echo Dot LED pattern: 'vortex' (auto for warp), 'breathe' (auto for fade), 'solid', or 'off'."
                    },
                    "sound": {
                        "type": "string",
                        "description": "Speaker cue: 'warp' (auto for warp), 'chime' (auto for fade), or 'none'."
                    },
                    "lightBrightness": {
                        "type": "integer",
                        "description": "Optional room light brightness percentage (0-100). Auto-inferred from mood/era if omitted."
                    },
                    "lights": {
                        "type": "boolean",
                        "description": "Whether to adjust Home Assistant room lights (default true, skipped during quiet hours)."
                    }
                }
            }
        })]
    }

    fn handles(&self, tool_name: &str) -> bool {
        tool_name == "atmosphere"
    }

    fn execute(
        &self,
        state: &AppState,
        _tool_name: &str,
        args: &Value,
    ) -> Pin<Box<dyn Future<Output = Value> + Send>> {
        let state = state.clone();
        let args = args.clone();
        Box::pin(async move { execute_atmosphere(&state, &args).await })
    }
}

pub fn parse_target_year(val: &Value) -> Option<i32> {
    if let Some(n) = val.as_i64() {
        return i32::try_from(n).ok();
    }
    if let Some(f) = val.as_f64() {
        if f.is_finite() {
            return Some(f.round() as i32);
        }
    }
    let raw = val.as_str()?.trim();
    if raw.is_empty() {
        return None;
    }
    let low = raw.to_ascii_lowercase();
    let is_bce =
        low.contains("bce") || low.contains("bc") || raw.contains("公元前") || raw.starts_with('-');
    let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
    let num: i32 = digits.parse().ok()?;
    if is_bce {
        if raw.starts_with('-') {
            Some(-num)
        } else {
            Some(-(num.saturating_sub(1)))
        }
    } else {
        Some(num)
    }
}

pub fn format_year_label(year: i32) -> String {
    if year <= 0 {
        format!("{} BCE", year.saturating_abs() + 1)
    } else {
        format!("{year}")
    }
}

pub fn format_delta_label(target_year: i32, present_year: i32) -> String {
    let diff = (target_year as i64) - (present_year as i64);
    if diff == 0 {
        "PRESENT".to_string()
    } else if diff > 0 {
        format!("+{diff} YRS")
    } else {
        format!("{diff} YRS")
    }
}

pub fn infer_accent(year: Option<i32>, present_year: i32, title: &str, mood: &str) -> &'static str {
    if let Some(y) = year {
        if y > present_year + 5 {
            return "#38BDF8";
        } else if (1975..=1999).contains(&y) {
            return "#F472B6";
        } else if (1900..1975).contains(&y) {
            return "#F59E0B";
        } else if y < 1900 {
            return "#D97706";
        }
    }
    let hay = format!("{title} {mood}").to_ascii_lowercase();
    if hay.contains("fire")
        || hay.contains("candle")
        || hay.contains("cabin")
        || hay.contains("sunset")
        || hay.contains("autumn")
        || hay.contains("cozy")
        || hay.contains("warm")
        || hay.contains("壁炉")
        || hay.contains("暖")
    {
        "#F59E0B"
    } else if hay.contains("forest")
        || hay.contains("jungle")
        || hay.contains("tea")
        || hay.contains("bamboo")
        || hay.contains("garden")
        || hay.contains("nature")
        || hay.contains("森林")
        || hay.contains("茶")
    {
        "#34D399"
    } else if hay.contains("neon") || hay.contains("synth") || hay.contains("retro") || hay.contains("80s") {
        "#F472B6"
    } else if hay.contains("space")
        || hay.contains("orbit")
        || hay.contains("saturn")
        || hay.contains("galaxy")
        || hay.contains("cosmos")
        || hay.contains("太空")
        || hay.contains("宇宙")
    {
        "#A78BFA"
    } else {
        "#38BDF8"
    }
}

pub fn infer_light_brightness(year: Option<i32>, present_year: i32, title: &str, mood: &str) -> u8 {
    let hay = format!("{title} {mood}").to_ascii_lowercase();
    if hay.contains("night")
        || hay.contains("space")
        || hay.contains("orbit")
        || hay.contains("candle")
        || hay.contains("fire")
        || hay.contains("noir")
        || hay.contains("dark")
        || hay.contains("夜")
        || hay.contains("宇宙")
    {
        return 28;
    }
    if hay.contains("rain") || hay.contains("cozy") || hay.contains("tea") || hay.contains("雨") {
        return 42;
    }
    if let Some(y) = year {
        if y > present_year + 5 {
            return 80;
        } else if (1975..=1999).contains(&y) {
            return 55;
        } else if y < 1900 {
            return 30;
        }
    }
    60
}

/// Generate a 72-character hex frame (12 RGB LEDs) with a bright comet spinning around the ring.
pub fn build_vortex_ring_frame(step: usize, r: u8, g: u8, b: u8, reverse: bool) -> String {
    let head = if reverse {
        (12 - (step % 12)) % 12
    } else {
        step % 12
    };
    let tail1 = if reverse { (head + 1) % 12 } else { (head + 11) % 12 };
    let tail2 = if reverse { (head + 2) % 12 } else { (head + 10) % 12 };
    let opp = (head + 6) % 12;

    let mut out = String::with_capacity(72);
    for i in 0..12 {
        let (cr, cg, cb) = if i == head {
            (
                r.saturating_add((255 - r) / 2),
                g.saturating_add((255 - g) / 2),
                b.saturating_add((255 - b) / 2),
            )
        } else if i == tail1 || i == opp {
            (r, g, b)
        } else if i == tail2 {
            (r / 3, g / 3, b / 3)
        } else {
            (r / 12, g / 12, b / 12)
        };
        out.push_str(&format!("{cr:02x}{cg:02x}{cb:02x}"));
    }
    out
}

pub fn build_solid_ring_frame(r: u8, g: u8, b: u8) -> String {
    let seg = format!("{r:02x}{g:02x}{b:02x}");
    seg.repeat(12)
}

/// Parse the first controllable (non-unavailable) `domain: light` entity from HA GetLiveContext output.
pub fn parse_controllable_light(ha_text: &str) -> Option<(String, String)> {
    let mut cur_name: Option<String> = None;
    let mut cur_domain: Option<String> = None;
    let mut cur_state: Option<String> = None;

    let flush = |name: &Option<String>, domain: &Option<String>, st: &Option<String>| {
        if domain.as_deref() == Some("light") {
            if let (Some(n), Some(s)) = (name.as_deref(), st.as_deref()) {
                let low = s.trim_matches('\'').trim_matches('"').to_ascii_lowercase();
                if matches!(low.as_str(), "on" | "off") {
                    return Some((n.to_string(), low));
                }
            }
        }
        None
    };

    for raw in ha_text.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("- names:") {
            if let Some(found) = flush(&cur_name, &cur_domain, &cur_state) {
                return Some(found);
            }
            cur_name = Some(rest.trim().trim_matches('\'').trim_matches('"').to_string());
            cur_domain = None;
            cur_state = None;
        } else if let Some(rest) = line.strip_prefix("domain:") {
            cur_domain = Some(rest.trim().to_ascii_lowercase());
        } else if let Some(rest) = line.strip_prefix("state:") {
            cur_state = Some(rest.trim().to_string());
        }
    }
    flush(&cur_name, &cur_domain, &cur_state)
}

fn current_civil_parts() -> (i32, String, bool) {
    const MON: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let now_secs = now_unix_ms() / 1000;
    let tz = tz_offset_secs();
    let (y, m, d, hour, min, _) = civil_date_time(now_secs, tz);
    let mon = MON[(m.saturating_sub(1) as usize).min(11)];
    let date_label = format!("{mon} {d}");
    let now_mins = (hour * 60 + min).clamp(0, 1439) as u16;
    let quiet = is_in_quiet_hours(now_mins, Some(DEFAULT_QUIET_HOURS));
    (y as i32, date_label, quiet)
}

fn pip_to_spec(pip: &AtmospherePip) -> AtmospherePipSpec<'_> {
    AtmospherePipSpec {
        label: &pip.label,
        value: &pip.value,
        meta: &pip.meta,
        delta: &pip.delta,
        show_clock: pip.show_clock,
    }
}

async fn broadcast_card_to_all_displays(state: &AppState, card: &Value) {
    state.display.show_card(card.clone());
    let display_peers: Vec<String> = {
        let peers = state.peers.read().await;
        let mut ids: Vec<String> = peers
            .iter()
            .filter(|(_, meta)| peer_has_feature(meta, "display"))
            .map(|(id, _)| id.clone())
            .collect();
        ids.sort();
        ids
    };
    let mut join_set = tokio::task::JoinSet::new();
    for peer in display_peers {
        let st = state.clone();
        let c = card.clone();
        join_set.spawn(async move {
            let _ = call_peer_tool_with_timeout(
                &st,
                &peer,
                "display_show_card",
                &c,
                Duration::from_secs(5),
            )
            .await;
        });
    }
    while join_set.join_next().await.is_some() {}
}

async fn clear_all_displays(state: &AppState) {
    state.display.clear_card();
    let display_peers: Vec<String> = {
        let peers = state.peers.read().await;
        peers
            .iter()
            .filter(|(_, meta)| peer_has_feature(meta, "display"))
            .map(|(id, _)| id.clone())
            .collect()
    };
    let mut join_set = tokio::task::JoinSet::new();
    for peer in display_peers {
        let st = state.clone();
        join_set.spawn(async move {
            let _ = call_peer_tool_with_timeout(
                &st,
                &peer,
                "display_clear_card",
                &json!({}),
                Duration::from_secs(4),
            )
            .await;
        });
    }
    while join_set.join_next().await.is_some() {}
}

async fn collect_led_and_tone_peers(state: &AppState) -> (Vec<String>, Vec<String>, Vec<String>) {
    let peers = state.peers.read().await;
    let mut ring_peers = Vec::new();
    let mut android_led_peers = Vec::new();
    let mut tone_peers = Vec::new();
    for (id, meta) in peers.iter() {
        let has_led = peer_has_feature(meta, "led");
        let tools = meta.get("tools").and_then(Value::as_array);
        let has_tone = tools
            .map(|arr| {
                arr.iter()
                    .any(|t| t.get("name").and_then(Value::as_str) == Some("speaker_tone"))
            })
            .unwrap_or(false);
        let is_android = peer_has_feature(meta, "android");
        if has_led {
            if is_android {
                android_led_peers.push(id.clone());
            } else {
                ring_peers.push(id.clone());
            }
        }
        if has_tone {
            tone_peers.push(id.clone());
        }
    }
    ring_peers.sort();
    android_led_peers.sort();
    tone_peers.sort();
    (ring_peers, android_led_peers, tone_peers)
}

async fn snapshot_ha_light(state: &AppState) -> Option<(String, String)> {
    if !state.has_local_tool(HA_CONTEXT_TOOL) {
        return None;
    }
    let res = state
        .invoke_tool(None, HA_CONTEXT_TOOL, &json!({}), Some(Duration::from_secs(5)))
        .await;
    let text = res
        .get("text")
        .and_then(Value::as_str)
        .or_else(|| res.pointer("/raw/content/0/text").and_then(Value::as_str))?;
    let inner = serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| v.get("result").and_then(Value::as_str).map(String::from))
        .unwrap_or_else(|| text.to_string());
    parse_controllable_light(&inner)
}

struct SensorySpec {
    accent: String,
    led_pattern: String, // "vortex" | "breathe" | "solid" | "off"
    sound: String,       // "warp" | "chime" | "none"
    reverse: bool,
    ha_light_target: Option<(String, u8)>,
    ha_restore_off: bool,
}

async fn run_sensory_effects(state: AppState, spec: SensorySpec) {
    let (r, g, b) = parse_hex_rgb(&spec.accent).unwrap_or((56, 189, 248));
    let (ring_peers, android_leds, tone_peers) = collect_led_and_tone_peers(&state).await;

    // 1. Mi 8 white breath LED
    if spec.led_pattern != "off" {
        for peer in &android_leds {
            let st = state.clone();
            let p = peer.clone();
            tokio::spawn(async move {
                let _ = call_peer_tool_with_timeout(
                    &st,
                    &p,
                    "led_set",
                    &json!({ "state": "pulse" }),
                    Duration::from_secs(2),
                )
                .await;
            });
        }
    }

    // 2. Home Assistant room light arc / mood dim / restore
    if let Some((light_name, target_brightness)) = spec.ha_light_target {
        let st = state.clone();
        let is_warp = spec.led_pattern == "vortex";
        let reverse = spec.reverse;
        let restore_off = spec.ha_restore_off;
        tokio::spawn(async move {
            if st.has_local_tool(HA_LIGHT_SET_TOOL) {
                if is_warp {
                    let _ = st
                        .invoke_tool(
                            None,
                            HA_LIGHT_SET_TOOL,
                            &json!({ "name": light_name, "brightness": 12 }),
                            Some(Duration::from_secs(4)),
                        )
                        .await;
                    tokio::time::sleep(Duration::from_millis(if reverse { 1200 } else { 2000 }))
                        .await;
                }
                if restore_off {
                    if st.has_local_tool(HA_TURN_OFF_TOOL) {
                        let _ = st
                            .invoke_tool(
                                None,
                                HA_TURN_OFF_TOOL,
                                &json!({ "name": light_name }),
                                Some(Duration::from_secs(4)),
                            )
                            .await;
                    }
                } else {
                    if is_warp {
                        let _ = st
                            .invoke_tool(
                                None,
                                HA_LIGHT_SET_TOOL,
                                &json!({ "name": light_name, "brightness": 90 }),
                                Some(Duration::from_secs(4)),
                            )
                            .await;
                        tokio::time::sleep(Duration::from_millis(700)).await;
                    }
                    let _ = st
                        .invoke_tool(
                            None,
                            HA_LIGHT_SET_TOOL,
                            &json!({ "name": light_name, "brightness": target_brightness }),
                            Some(Duration::from_secs(4)),
                        )
                        .await;
                }
            } else if restore_off && st.has_local_tool(HA_TURN_OFF_TOOL) {
                let _ = st
                    .invoke_tool(
                        None,
                        HA_TURN_OFF_TOOL,
                        &json!({ "name": light_name }),
                        Some(Duration::from_secs(4)),
                    )
                    .await;
            } else if !restore_off && st.has_local_tool(HA_TURN_ON_TOOL) {
                let _ = st
                    .invoke_tool(
                        None,
                        HA_TURN_ON_TOOL,
                        &json!({ "name": light_name }),
                        Some(Duration::from_secs(4)),
                    )
                    .await;
            }
        });
    }

    // 3. Echo Dot speaker cues
    if spec.sound != "none" && !tone_peers.is_empty() {
        let st = state.clone();
        let tp = tone_peers.clone();
        let sound_kind = spec.sound.clone();
        let reverse = spec.reverse;
        tokio::spawn(async move {
            let notes: &[(u32, u64, u64)] = match (sound_kind.as_str(), reverse) {
                ("warp", true) => &[
                    (1046, 95, 160),
                    (784, 95, 160),
                    (587, 100, 170),
                    (440, 110, 190),
                    (330, 180, 0),
                ],
                ("warp", false) => &[
                    (262, 110, 260),
                    (330, 100, 230),
                    (440, 95, 200),
                    (587, 90, 180),
                    (784, 85, 160),
                    (1046, 110, 180),
                    (523, 240, 0),
                ],
                ("chime", true) => &[(587, 100, 140), (440, 160, 0)],
                _ => &[(440, 100, 140), (659, 180, 0)],
            };
            for &(freq, ms, pause) in notes {
                let mut js = tokio::task::JoinSet::new();
                for peer in &tp {
                    let s = st.clone();
                    let p = peer.clone();
                    js.spawn(async move {
                        let _ = call_peer_tool_with_timeout(
                            &s,
                            &p,
                            "speaker_tone",
                            &json!({ "freq": freq, "ms": ms }),
                            Duration::from_secs(2),
                        )
                        .await;
                    });
                }
                while js.join_next().await.is_some() {}
                if pause > 0 {
                    tokio::time::sleep(Duration::from_millis(pause)).await;
                }
            }
        });
    }

    // 4. Echo Dot 12-LED RGB ring animation
    if !ring_peers.is_empty() && spec.led_pattern != "off" {
        match spec.led_pattern.as_str() {
            "vortex" => {
                let steps: usize = if spec.reverse { 8 } else { 11 };
                for step in 0..steps {
                    let frame = build_vortex_ring_frame(step, r, g, b, spec.reverse);
                    push_ring_frame(&state, &ring_peers, &frame).await;
                    let delay_ms = if spec.reverse {
                        130 + (step as u64) * 14
                    } else {
                        230u64.saturating_sub((step as u64) * 14).max(95)
                    };
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
                let flash = build_solid_ring_frame(
                    r.saturating_add((255 - r) * 2 / 3),
                    g.saturating_add((255 - g) * 2 / 3),
                    b.saturating_add((255 - b) * 2 / 3),
                );
                push_ring_frame(&state, &ring_peers, &flash).await;
                tokio::time::sleep(Duration::from_millis(380)).await;
                let glow = build_solid_ring_frame(r / 4, g / 4, b / 4);
                push_ring_frame(&state, &ring_peers, &glow).await;
                tokio::time::sleep(Duration::from_millis(1200)).await;
            }
            "solid" => {
                let glow = build_solid_ring_frame(r / 3, g / 3, b / 3);
                push_ring_frame(&state, &ring_peers, &glow).await;
                tokio::time::sleep(Duration::from_millis(1600)).await;
            }
            _ => {
                // "breathe": gentle organic glow swell and settle
                let levels: &[u16] = &[20, 45, 75, 100, 75, 45, 25];
                for &pct in levels {
                    let frame = build_solid_ring_frame(
                        ((r as u16 * pct) / 200) as u8,
                        ((g as u16 * pct) / 200) as u8,
                        ((b as u16 * pct) / 200) as u8,
                    );
                    push_ring_frame(&state, &ring_peers, &frame).await;
                    tokio::time::sleep(Duration::from_millis(240)).await;
                }
            }
        }
        for peer in &ring_peers {
            let _ = call_peer_tool_with_timeout(
                &state,
                peer,
                "led_set",
                &json!({ "state": "idle" }),
                Duration::from_secs(2),
            )
            .await;
        }
    }

    // 5. Settle Mi 8 LED
    if spec.led_pattern != "off" {
        for peer in &android_leds {
            let _ = call_peer_tool_with_timeout(
                &state,
                peer,
                "led_set",
                &json!({ "state": "idle" }),
                Duration::from_secs(2),
            )
            .await;
        }
    }
}

async fn push_ring_frame(state: &AppState, ring_peers: &[String], frame: &str) {
    let mut js = tokio::task::JoinSet::new();
    for peer in ring_peers {
        let st = state.clone();
        let p = peer.clone();
        let f = frame.to_string();
        js.spawn(async move {
            let _ = call_peer_tool_with_timeout(
                &st,
                &p,
                "led_set",
                &json!({ "frame": f }),
                Duration::from_secs(2),
            )
            .await;
        });
    }
    while js.join_next().await.is_some() {}
}

async fn resolve_atmosphere_image(
    state: &AppState,
    prompt: &str,
    fallback_query: &str,
) -> Option<String> {
    let api_key = state.config.gemini_api_key.trim();
    if !api_key.is_empty() {
        match crate::visuals::generate_picture_with_aspect(
            &state.http,
            &state.config.data_dir,
            api_key,
            prompt,
            "16:9",
        )
        .await
        {
            Ok(pic) => return Some(pic.image_src),
            Err(err) => warn!("atmosphere image generation failed, falling back to photo: {err}"),
        }
    }
    crate::visuals::fetch_real_picture(&state.http, &state.config.data_dir, fallback_query)
        .await
        .ok()
        .map(|p| p.image_src)
}

fn parse_custom_pip(val: &Value) -> Option<AtmospherePip> {
    let obj = val.as_object()?;
    let label = obj
        .get("label")
        .and_then(Value::as_str)
        .unwrap_or("ATMOSPHERE")
        .trim()
        .to_string();
    let value = obj
        .get("value")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let meta = obj
        .get("meta")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let delta = obj
        .get("delta")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let show_clock = obj
        .get("showClock")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    if value.is_empty() && !show_clock {
        return None;
    }
    Some(AtmospherePip {
        label,
        value,
        meta,
        delta,
        show_clock,
    })
}

async fn execute_atmosphere(state: &AppState, args: &Value) -> Value {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("set")
        .trim()
        .to_ascii_lowercase();
    let (present_year, today_label, is_quiet) = current_civil_parts();
    let phone_call_active = state.diagnostics.read().await.phone_call_active;
    let allow_sound = !is_quiet && !phone_call_active;
    let allow_lights = args.get("lights").and_then(Value::as_bool).unwrap_or(true) && !is_quiet;

    if action == "status" {
        let cur = state.atmosphere.read().await.clone();
        return match cur {
            Some(atm) => json!({
                "ok": true,
                "active": true,
                "title": atm.title,
                "mood": atm.mood,
                "year": atm.year,
                "accent": atm.accent,
                "pip": atm.pip,
            }),
            None => json!({
                "ok": true,
                "active": false,
                "year": present_year,
                "date": today_label,
            }),
        };
    }

    if matches!(
        action.as_str(),
        "clear" | "return" | "back" | "reset" | "exit" | "stop" | "off"
    ) {
        let prev = state.atmosphere.write().await.take();
        let Some(prev) = prev else {
            return json!({
                "ok": true,
                "cleared": true,
                "alreadyNormal": true,
                "year": present_year,
                "clearCard": true
            });
        };
        let was_time_travel = prev.year.is_some();
        if was_time_travel {
            let present_label = format_year_label(present_year);
            let home = mayphus_tools::weather::resolve_default_city(state)
                .unwrap_or_else(|| "Home".to_string());
            let clearing_card = build_atmosphere_surface(&AtmosphereCardSpec {
                phase: "clearing",
                transition: "warp",
                title: &home,
                mood: "Returning to present timeline",
                accent: &prev.accent,
                from_year: prev.year,
                to_year: Some(present_year),
                year_label: Some(&present_label),
                pip: None,
                image_src: None,
                loading_image: false,
                started_at_ms: now_unix_ms(),
            });
            broadcast_card_to_all_displays(state, &clearing_card).await;
        }

        let ha_target = if allow_lights {
            snapshot_ha_light(state).await.map(|(name, _)| (name, 70u8))
        } else {
            None
        };
        let restore_off = prev.saved_light_state.as_deref() == Some("off");
        let st_fx = state.clone();
        let accent = prev.accent.clone();
        tokio::spawn(async move {
            run_sensory_effects(
                st_fx.clone(),
                SensorySpec {
                    accent,
                    led_pattern: if was_time_travel { "vortex" } else { "breathe" }.into(),
                    sound: if !allow_sound {
                        "none"
                    } else if was_time_travel {
                        "warp"
                    } else {
                        "chime"
                    }
                    .into(),
                    reverse: true,
                    ha_light_target: ha_target,
                    ha_restore_off: restore_off,
                },
            )
            .await;
            clear_all_displays(&st_fx).await;
        });

        info!("atmosphere: cleared '{}'", prev.title);
        return json!({
            "ok": true,
            "cleared": true,
            "previousTitle": prev.title,
            "year": present_year,
            "date": today_label,
            "clearCard": true
        });
    }

    // Default: action == "set" / "jump" / "enter"
    let target_year = args.get("year").and_then(parse_target_year);
    let year_label = target_year.map(format_year_label);
    let date_label = args
        .get("date")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| today_label.clone());

    let raw_title = args
        .get("title")
        .or_else(|| args.get("location"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);

    let title = match raw_title {
        Some(t) => t,
        None if target_year.is_some() => mayphus_tools::weather::resolve_default_city(state)
            .unwrap_or_else(|| "Shanghai".to_string()),
        None => {
            return json!({
                "ok": false,
                "error": "title (or year) is required to set an atmosphere"
            });
        }
    };

    let mood = args
        .get("mood")
        .or_else(|| args.get("atmosphere"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| match (target_year, year_label.as_deref()) {
            (Some(y), Some(yl)) if y > present_year + 5 => {
                format!("Futuristic {title} in {yl}, luminous skyline and holographic mist")
            }
            (Some(y), Some(yl)) if y < 1900 => {
                format!("Historic {title} in {yl}, lantern glow and atmospheric twilight")
            }
            (Some(_), Some(yl)) => format!("Atmospheric view of {title} in {yl}"),
            _ => format!("Immersive cinematic atmosphere of {title}"),
        });

    let transition = args
        .get("transition")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| matches!(s.as_str(), "warp" | "fade"))
        .unwrap_or_else(|| {
            if target_year.is_some() {
                "warp".to_string()
            } else {
                "fade".to_string()
            }
        });
    let is_warp = transition == "warp";

    let accent = args
        .get("accent")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| parse_hex_rgb(s).is_some())
        .map(String::from)
        .unwrap_or_else(|| infer_accent(target_year, present_year, &title, &mood).to_string());

    let led_pattern = args
        .get("ledPattern")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| matches!(s.as_str(), "vortex" | "breathe" | "solid" | "off"))
        .unwrap_or_else(|| {
            if is_warp {
                "vortex".to_string()
            } else {
                "breathe".to_string()
            }
        });

    let sound = if !allow_sound {
        "none".to_string()
    } else {
        args.get("sound")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| matches!(s.as_str(), "warp" | "chime" | "none"))
            .unwrap_or_else(|| {
                if is_warp {
                    "warp".to_string()
                } else {
                    "chime".to_string()
                }
            })
    };

    let target_brightness = args
        .get("lightBrightness")
        .and_then(Value::as_u64)
        .map(|v| v.clamp(5, 100) as u8)
        .unwrap_or_else(|| infer_light_brightness(target_year, present_year, &title, &mood));

    let pip: Option<AtmospherePip> = if args.get("pip").and_then(Value::as_bool) == Some(false) {
        None
    } else if let Some(custom) = args.get("pip").and_then(parse_custom_pip) {
        Some(custom)
    } else if let (Some(y), Some(yl)) = (target_year, year_label.as_deref()) {
        Some(AtmospherePip {
            label: "TIME PIP".to_string(),
            value: yl.to_string(),
            meta: format!("{date_label} · {title}"),
            delta: format_delta_label(y, present_year),
            show_clock: true,
        })
    } else {
        Some(AtmospherePip {
            label: "ATMOSPHERE".to_string(),
            value: String::new(),
            meta: format!("{date_label} · {title}"),
            delta: String::new(),
            show_clock: true,
        })
    };

    let image_prompt = args
        .get("imagePrompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| match year_label.as_deref() {
            Some(yl) => format!(
                "Wide cinematic atmospheric photograph of {title} in the year {yl}, {mood}. Rich volumetric lighting, authentic period architecture and mood, deeply immersive wide establishing shot, dark dramatic edges"
            ),
            None => format!(
                "Wide cinematic atmospheric photograph of {title}, {mood}. Rich volumetric lighting, deeply immersive establishing shot, serene dark dramatic edges"
            ),
        });
    let fallback_query = match year_label.as_deref() {
        Some(yl) => format!("{title} {yl}"),
        None => title.clone(),
    };

    let (from_year, prev_saved_light) = {
        let cur = state.atmosphere.read().await;
        match cur.as_ref() {
            Some(prev) => (prev.year.unwrap_or(present_year), prev.saved_light_state.clone()),
            None => (present_year, None),
        }
    };
    let started_at_ms = now_unix_ms();

    // 1. Snapshot HA light state (only on first entry from normal) & spawn sensory effects.
    let (ha_target, saved_light_state) = if allow_lights {
        match snapshot_ha_light(state).await {
            Some((name, cur_state)) => {
                let saved = prev_saved_light.or(Some(cur_state));
                (Some((name, target_brightness)), saved)
            }
            None => (None, prev_saved_light),
        }
    } else {
        (None, prev_saved_light)
    };

    let st_fx = state.clone();
    let fx_spec = SensorySpec {
        accent: accent.clone(),
        led_pattern,
        sound,
        reverse: false,
        ha_light_target: ha_target,
        ha_restore_off: false,
    };

    // 2. Kick off 16:9 atmospheric scene generation in parallel!
    let (img_tx, mut img_rx) = oneshot::channel::<Option<String>>();
    let st_img = state.clone();
    let prompt_img = image_prompt.clone();
    let fallback_img = fallback_query.clone();
    let title_bg = title.clone();
    let mood_bg = mood.clone();
    let accent_bg = accent.clone();
    let year_label_bg = year_label.clone();
    let pip_bg = pip.clone();
    let transition_bg = transition.clone();
    tokio::spawn(async move {
        let img = resolve_atmosphere_image(&st_img, &prompt_img, &fallback_img).await;
        if let Err(Some(src)) = img_tx.send(img) {
            let still_same = {
                let mut guard = st_img.atmosphere.write().await;
                if let Some(atm) = guard.as_mut().filter(|a| a.started_at_ms == started_at_ms) {
                    atm.image_src = Some(src.clone());
                    true
                } else {
                    false
                }
            };
            if still_same {
                let updated = build_atmosphere_surface(&AtmosphereCardSpec {
                    phase: "active",
                    transition: &transition_bg,
                    title: &title_bg,
                    mood: &mood_bg,
                    accent: &accent_bg,
                    from_year: target_year.map(|_| from_year),
                    to_year: target_year,
                    year_label: year_label_bg.as_deref(),
                    pip: pip_bg.as_ref().map(pip_to_spec),
                    image_src: Some(&src),
                    loading_image: false,
                    started_at_ms,
                });
                broadcast_card_to_all_displays(&st_img, &updated).await;
            }
        }
    });

    // 3. Push transition (warp) or immediate active scene (fade), and run sensory effects.
    let ready_image = if is_warp {
        let warp_card = build_atmosphere_surface(&AtmosphereCardSpec {
            phase: "transition",
            transition: "warp",
            title: &title,
            mood: &mood,
            accent: &accent,
            from_year: target_year.map(|_| from_year),
            to_year: target_year,
            year_label: year_label.as_deref(),
            pip: None,
            image_src: None,
            loading_image: true,
            started_at_ms,
        });
        broadcast_card_to_all_displays(state, &warp_card).await;
        tokio::spawn(run_sensory_effects(st_fx, fx_spec));
        tokio::time::sleep(Duration::from_millis(2600)).await;
        img_rx.try_recv().ok().flatten()
    } else {
        tokio::spawn(run_sensory_effects(st_fx, fx_spec));
        // Wait briefly so disk-cached scenes land in a single frame without flash.
        tokio::time::timeout(Duration::from_millis(350), &mut img_rx)
            .await
            .ok()
            .and_then(Result::ok)
            .flatten()
    };
    let loading_image = ready_image.is_none();

    let new_state = AtmosphereState {
        title: title.clone(),
        mood: mood.clone(),
        accent: accent.clone(),
        started_at_ms,
        year: target_year,
        pip: pip.clone(),
        image_src: ready_image.clone(),
        saved_light_state,
    };
    *state.atmosphere.write().await = Some(new_state);
    // Drop receiver AFTER installing AtmosphereState so any late background image sees started_at_ms.
    drop(img_rx);

    let active_card = build_atmosphere_surface(&AtmosphereCardSpec {
        phase: "active",
        transition: &transition,
        title: &title,
        mood: &mood,
        accent: &accent,
        from_year: target_year.map(|_| from_year),
        to_year: target_year,
        year_label: year_label.as_deref(),
        pip: pip.as_ref().map(pip_to_spec),
        image_src: ready_image.as_deref(),
        loading_image,
        started_at_ms,
    });
    broadcast_card_to_all_displays(state, &active_card).await;

    info!(
        "atmosphere: active '{}' (transition={}, year={:?}, image_ready={})",
        title,
        transition,
        target_year,
        !loading_image
    );

    json!({
        "ok": true,
        "active": true,
        "title": title,
        "mood": mood,
        "transition": transition,
        "year": target_year,
        "yearLabel": year_label,
        "pip": pip,
        "imageReady": !loading_image,
        "a2uiCard": active_card
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ce_bce_and_chinese_years() {
        assert_eq!(parse_target_year(&json!(2060)), Some(2060));
        assert_eq!(parse_target_year(&json!("1988")), Some(1988));
        assert_eq!(parse_target_year(&json!("2060年")), Some(2060));
        assert_eq!(parse_target_year(&json!("221 BCE")), Some(-220));
        assert_eq!(parse_target_year(&json!("公元前221年")), Some(-220));
        assert_eq!(format_year_label(-220), "221 BCE");
        assert_eq!(format_delta_label(2060, 2026), "+34 YRS");
        assert_eq!(format_delta_label(1988, 2026), "-38 YRS");
    }

    #[test]
    fn infers_accent_and_brightness_for_eras_and_moods() {
        assert_eq!(infer_accent(Some(2060), 2026, "Shanghai", ""), "#38BDF8");
        assert_eq!(infer_accent(Some(1988), 2026, "Tokyo", ""), "#F472B6");
        assert_eq!(infer_accent(None, 2026, "Kyoto Tea House", "rainy bamboo"), "#34D399");
        assert_eq!(infer_accent(None, 2026, "Winter Cabin", "cozy fireplace"), "#F59E0B");
        assert_eq!(infer_accent(None, 2026, "Saturn Orbit", "deep space"), "#A78BFA");
        assert_eq!(infer_light_brightness(None, 2026, "Saturn Orbit", "deep space"), 28);
        assert_eq!(infer_light_brightness(None, 2026, "Kyoto", "rainy"), 42);
    }

    #[test]
    fn builds_valid_72_char_vortex_ring_frames() {
        let f = build_vortex_ring_frame(3, 56, 189, 248, false);
        assert_eq!(f.len(), 72);
        assert!(f.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(build_solid_ring_frame(255, 255, 255).len(), 72);
    }

    #[test]
    fn parses_controllable_ha_light_skipping_unavailable() {
        let sample = "\
- names: A1MINI Chamber light
  domain: light
  state: unavailable
- names: Desk lamp Light
  domain: light
  state: 'off'
  areas: Second Bedroom
";
        assert_eq!(
            parse_controllable_light(sample),
            Some(("Desk lamp Light".to_string(), "off".to_string()))
        );
    }

    #[test]
    fn builds_atmosphere_surface_for_time_travel_and_ambient_moods() {
        let tt = build_atmosphere_surface(&AtmosphereCardSpec {
            phase: "active",
            transition: "warp",
            title: "Shanghai",
            mood: "Neon cyberpunk rain",
            accent: "#38BDF8",
            from_year: Some(2026),
            to_year: Some(2060),
            year_label: Some("2060"),
            pip: Some(AtmospherePipSpec {
                label: "TIME PIP",
                value: "2060",
                meta: "Dec 30 · Shanghai",
                delta: "+34 YRS",
                show_clock: true,
            }),
            image_src: Some("data:image/jpeg;base64,AA=="),
            loading_image: false,
            started_at_ms: 12345,
        });
        assert_eq!(tt["kind"], "atmosphere");
        assert_eq!(tt["sticky"], true);
        assert_eq!(tt["atmosphere"]["pip"]["label"], "TIME PIP");
        assert_eq!(tt["atmosphere"]["pip"]["value"], "2060");
        assert!(tt["a2ui"]["createSurface"]["components"].is_array());

        let cozy = build_atmosphere_surface(&AtmosphereCardSpec {
            phase: "active",
            transition: "fade",
            title: "Rainy Kyoto Tea House",
            mood: "Warm lantern glow and gentle rain",
            accent: "#34D399",
            from_year: None,
            to_year: None,
            year_label: None,
            pip: Some(AtmospherePipSpec {
                label: "ATMOSPHERE",
                value: "",
                meta: "Dec 30 · Rainy Kyoto Tea House",
                delta: "",
                show_clock: true,
            }),
            image_src: None,
            loading_image: true,
            started_at_ms: 12346,
        });
        assert_eq!(cozy["kind"], "atmosphere");
        assert_eq!(cozy["atmosphere"]["transition"], "fade");
        assert_eq!(cozy["atmosphere"]["pip"]["showClock"], true);
    }
}
