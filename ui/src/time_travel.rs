//! Persona-agnostic simulated Time Travel module orchestrating screens (warp portal,
//! atmospheric era scene, floating Time PIP), Echo Dot RGB rings & chimes, Mi 8 LED,
//! and Home Assistant room lighting.

use crate::a2ui::{build_time_travel_surface, parse_hex_rgb, TimeTravelCardSpec};
use mayphus::config::{civil_date_time, tz_offset_secs};
use mayphus::mesh::{call_peer_tool_with_timeout, peer_has_feature};
use mayphus::node::{now_unix_ms, AppState, Module, TimeTravelState};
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

pub struct TimeTravelModule;

impl Module for TimeTravelModule {
    fn tool_decls(&self) -> Vec<Value> {
        vec![json!({
            "name": "time_travel",
            "description": "Simulate time travel to any past or future year/location for ANY active persona. Orchestrates all displays (warp animation, floating Time PIP chronometer, generated/fetched atmospheric era scene), Echo Dot LED rings & warp chimes, Mi 8 LED, and Home Assistant room lights. Use action='return' to travel back to the present.",
            "voice": false,
            "parameters": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "description": "jump (default), return (back to present), or status"
                    },
                    "year": {
                        "type": "string",
                        "description": "Target year (e.g. '2060', '1988', '742', '221 BCE'). Required for action='jump'."
                    },
                    "date": {
                        "type": "string",
                        "description": "Optional date or season label (e.g. 'Jul 20', 'Spring', 'Dec 30')."
                    },
                    "location": {
                        "type": "string",
                        "description": "Destination city or place (e.g. 'Shanghai', 'Tokyo', 'Chang'an', 'Moon')."
                    },
                    "atmosphere": {
                        "type": "string",
                        "description": "Short atmospheric description of the era, weather, lighting, and mood."
                    },
                    "imagePrompt": {
                        "type": "string",
                        "description": "Optional English cinematic scene prompt for generating the 16:9 atmospheric backdrop."
                    },
                    "accent": {
                        "type": "string",
                        "description": "Optional hex accent color (e.g. '#38BDF8', '#F59E0B'). Auto-picked by era if omitted."
                    },
                    "lights": {
                        "type": "boolean",
                        "description": "Whether to shift room lights for atmosphere (default true, auto-disabled during quiet hours)."
                    }
                }
            }
        })]
    }

    fn handles(&self, tool_name: &str) -> bool {
        tool_name == "time_travel"
    }

    fn execute(
        &self,
        state: &AppState,
        _tool_name: &str,
        args: &Value,
    ) -> Pin<Box<dyn Future<Output = Value> + Send>> {
        let state = state.clone();
        let args = args.clone();
        Box::pin(async move { execute_time_travel(&state, &args).await })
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
    let is_bce = low.contains("bce") || low.contains("bc") || raw.contains("公元前") || raw.starts_with('-');
    let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
    let num: i32 = digits.parse().ok()?;
    if is_bce {
        if raw.starts_with('-') {
            Some(-num)
        } else {
            // Astronomical year numbering: 1 BCE -> 0, 221 BCE -> -220.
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

pub fn default_era_accent(year: i32, present_year: i32) -> &'static str {
    if year > present_year + 5 {
        "#38BDF8" // Future cyan
    } else if (1975..=1999).contains(&year) {
        "#F472B6" // 80s/90s neon magenta
    } else if (1900..1975).contains(&year) {
        "#F59E0B" // Vintage warm amber
    } else if year < 1900 {
        "#D97706" // Ancient golden candlelight
    } else {
        "#A78BFA" // Near-present temporal violet
    }
}

pub fn era_light_brightness(year: i32, present_year: i32) -> u8 {
    if year > present_year + 5 {
        80
    } else if (1975..=1999).contains(&year) {
        55
    } else if year < 1900 {
        30
    } else {
        60
    }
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
    // Unwrap JSON-encoded `{"result": "..."}` if HA MCP wrapped it.
    let inner = serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| v.get("result").and_then(Value::as_str).map(String::from))
        .unwrap_or_else(|| text.to_string());
    parse_controllable_light(&inner)
}

async fn run_sensory_warp_effects(
    state: AppState,
    accent: String,
    reverse: bool,
    allow_sound: bool,
    ha_light_target: Option<(String, u8)>,
    ha_restore_off: bool,
) {
    let (r, g, b) = parse_hex_rgb(&accent).unwrap_or((56, 189, 248));
    let (ring_peers, android_leds, tone_peers) = collect_led_and_tone_peers(&state).await;

    // 1. Mi 8 LED pulse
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

    // 2. HA room light smooth arc (departure dim -> arrival surge -> era settle or restore)
    if let Some((light_name, target_brightness)) = ha_light_target {
        let st = state.clone();
        tokio::spawn(async move {
            if st.has_local_tool(HA_LIGHT_SET_TOOL) {
                let _ = st
                    .invoke_tool(
                        None,
                        HA_LIGHT_SET_TOOL,
                        &json!({ "name": light_name, "brightness": 12 }),
                        Some(Duration::from_secs(4)),
                    )
                    .await;
                tokio::time::sleep(Duration::from_millis(if reverse { 1200 } else { 2000 })).await;
                if ha_restore_off {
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
                    let _ = st
                        .invoke_tool(
                            None,
                            HA_LIGHT_SET_TOOL,
                            &json!({ "name": light_name, "brightness": 90 }),
                            Some(Duration::from_secs(4)),
                        )
                        .await;
                    tokio::time::sleep(Duration::from_millis(700)).await;
                    let _ = st
                        .invoke_tool(
                            None,
                            HA_LIGHT_SET_TOOL,
                            &json!({ "name": light_name, "brightness": target_brightness }),
                            Some(Duration::from_secs(4)),
                        )
                        .await;
                }
            } else if ha_restore_off && st.has_local_tool(HA_TURN_OFF_TOOL) {
                let _ = st
                    .invoke_tool(
                        None,
                        HA_TURN_OFF_TOOL,
                        &json!({ "name": light_name }),
                        Some(Duration::from_secs(4)),
                    )
                    .await;
            } else if !ha_restore_off && st.has_local_tool(HA_TURN_ON_TOOL) {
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

    // 3. Echo Dot speaker warp arpeggio (skipped in quiet hours or during phone calls)
    if allow_sound && !tone_peers.is_empty() {
        let st = state.clone();
        let tp = tone_peers.clone();
        tokio::spawn(async move {
            let notes: &[(u32, u64, u64)] = if reverse {
                &[
                    (1046, 95, 160),
                    (784, 95, 160),
                    (587, 100, 170),
                    (440, 110, 190),
                    (330, 180, 0),
                ]
            } else {
                &[
                    (262, 110, 260),
                    (330, 100, 230),
                    (440, 95, 200),
                    (587, 90, 180),
                    (784, 85, 160),
                    (1046, 110, 180),
                    (523, 240, 0),
                ]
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

    // 4. Echo Dot 12-LED RGB ring vortex animation
    if !ring_peers.is_empty() {
        let steps: usize = if reverse { 8 } else { 11 };
        for step in 0..steps {
            let frame = build_vortex_ring_frame(step, r, g, b, reverse);
            let mut js = tokio::task::JoinSet::new();
            for peer in &ring_peers {
                let st = state.clone();
                let p = peer.clone();
                let f = frame.clone();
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
            let delay_ms = if reverse {
                130 + (step as u64) * 14
            } else {
                230u64.saturating_sub((step as u64) * 14).max(95)
            };
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        }

        // Arrival flash -> soft era glow -> idle
        let flash = build_solid_ring_frame(
            r.saturating_add((255 - r) * 2 / 3),
            g.saturating_add((255 - g) * 2 / 3),
            b.saturating_add((255 - b) * 2 / 3),
        );
        for peer in &ring_peers {
            let _ = call_peer_tool_with_timeout(
                &state,
                peer,
                "led_set",
                &json!({ "frame": flash }),
                Duration::from_secs(2),
            )
            .await;
        }
        tokio::time::sleep(Duration::from_millis(380)).await;
        let glow = build_solid_ring_frame(r / 4, g / 4, b / 4);
        for peer in &ring_peers {
            let _ = call_peer_tool_with_timeout(
                &state,
                peer,
                "led_set",
                &json!({ "frame": glow }),
                Duration::from_secs(2),
            )
            .await;
        }
        tokio::time::sleep(Duration::from_millis(1200)).await;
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
    for peer in &android_leds {
        let _ = call_peer_tool_with_timeout(
            &state,
            peer,
            "led_set",
            &json!({ "state": "alert" }),
            Duration::from_secs(2),
        )
        .await;
    }
    tokio::time::sleep(Duration::from_millis(600)).await;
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
            Err(err) => warn!("time_travel image generation failed, falling back to photo: {err}"),
        }
    }
    crate::visuals::fetch_real_picture(&state.http, &state.config.data_dir, fallback_query)
        .await
        .ok()
        .map(|p| p.image_src)
}

async fn execute_time_travel(state: &AppState, args: &Value) -> Value {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("jump")
        .trim()
        .to_ascii_lowercase();
    let (present_year, today_label, is_quiet) = current_civil_parts();
    let phone_call_active = state.diagnostics.read().await.phone_call_active;
    let allow_sound = !is_quiet && !phone_call_active;
    let allow_lights = args.get("lights").and_then(Value::as_bool).unwrap_or(true) && !is_quiet;

    if action == "status" {
        let cur = state.time_travel.read().await.clone();
        return match cur {
            Some(tt) => json!({
                "ok": true,
                "active": true,
                "year": tt.target_year,
                "yearLabel": tt.year_label(),
                "date": tt.date_label,
                "location": tt.location,
                "atmosphere": tt.atmosphere,
                "delta": format_delta_label(tt.target_year, present_year),
            }),
            None => json!({
                "ok": true,
                "active": false,
                "year": present_year,
                "date": today_label,
            }),
        };
    }

    if matches!(action.as_str(), "return" | "back" | "reset" | "exit" | "stop") {
        let prev = state.time_travel.write().await.take();
        let Some(prev) = prev else {
            return json!({
                "ok": true,
                "returned": true,
                "alreadyPresent": true,
                "year": present_year,
                "clearCard": true
            });
        };
        let returning_card = build_time_travel_surface(&TimeTravelCardSpec {
            phase: "returning",
            from_year: prev.target_year,
            to_year: present_year,
            year_label: &format_year_label(present_year),
            date_label: &today_label,
            location: mayphus_tools::weather::resolve_default_city(state)
                .as_deref()
                .unwrap_or("Home"),
            atmosphere: "Returning to present timeline",
            delta_label: "PRESENT",
            accent: &prev.accent,
            image_src: None,
            loading_image: false,
            started_at_ms: now_unix_ms(),
        });
        broadcast_card_to_all_displays(state, &returning_card).await;

        let ha_target = if allow_lights {
            snapshot_ha_light(state).await.map(|(name, _)| (name, 70u8))
        } else {
            None
        };
        let restore_off = prev.saved_light_state.as_deref() == Some("off");
        let st_fx = state.clone();
        let accent = prev.accent.clone();
        tokio::spawn(async move {
            run_sensory_warp_effects(st_fx.clone(), accent, true, allow_sound, ha_target, restore_off)
                .await;
            clear_all_displays(&st_fx).await;
        });

        info!(
            "time_travel: returning from {} ({}) -> {}",
            prev.year_label(),
            prev.location,
            present_year
        );
        return json!({
            "ok": true,
            "returned": true,
            "fromYear": prev.target_year,
            "year": present_year,
            "date": today_label,
            "clearCard": true
        });
    }

    // Default: action == "jump"
    let Some(target_year) = args.get("year").and_then(parse_target_year) else {
        return json!({ "ok": false, "error": "year is required for time_travel jump (e.g. '2060', '1988', '742')" });
    };
    let year_label = format_year_label(target_year);
    let date_label = args
        .get("date")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| today_label.clone());
    let location = args
        .get("location")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| mayphus_tools::weather::resolve_default_city(state))
        .unwrap_or_else(|| "Shanghai".to_string());
    let atmosphere = args
        .get("atmosphere")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| {
            if target_year > present_year + 5 {
                format!("Futuristic {location} in {year_label}, luminous skyline and holographic mist")
            } else if target_year < 1900 {
                format!("Historic {location} in {year_label}, lantern glow and atmospheric twilight")
            } else {
                format!("Atmospheric street view of {location} in {year_label}")
            }
        });
    let accent = args
        .get("accent")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| parse_hex_rgb(s).is_some())
        .map(String::from)
        .unwrap_or_else(|| default_era_accent(target_year, present_year).to_string());
    let image_prompt = args
        .get("imagePrompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| {
            format!(
                "Wide cinematic atmospheric photograph of {location} in the year {year_label}, {atmosphere}. Rich volumetric lighting, authentic period architecture and mood, deeply immersive wide establishing shot, dark dramatic edges"
            )
        });
    let fallback_query = format!("{location} {year_label}");
    let delta_label = format_delta_label(target_year, present_year);

    let (from_year, prev_saved_light) = {
        let cur = state.time_travel.read().await;
        match cur.as_ref() {
            Some(prev) => (prev.target_year, prev.saved_light_state.clone()),
            None => (present_year, None),
        }
    };
    let started_at_ms = now_unix_ms();

    // 1. Immediately broadcast jumping portal card to all displays.
    let jump_card = build_time_travel_surface(&TimeTravelCardSpec {
        phase: "jumping",
        from_year,
        to_year: target_year,
        year_label: &year_label,
        date_label: &date_label,
        location: &location,
        atmosphere: &atmosphere,
        delta_label: &delta_label,
        accent: &accent,
        image_src: None,
        loading_image: true,
        started_at_ms,
    });
    broadcast_card_to_all_displays(state, &jump_card).await;

    // 2. Snapshot HA light state (only on first jump from present) & launch multi-device sensory effects.
    let (ha_target, saved_light_state) = if allow_lights {
        match snapshot_ha_light(state).await {
            Some((name, cur_state)) => {
                let saved = prev_saved_light.or(Some(cur_state));
                (Some((name, era_light_brightness(target_year, present_year))), saved)
            }
            None => (None, prev_saved_light),
        }
    } else {
        (None, prev_saved_light)
    };

    let st_fx = state.clone();
    let accent_fx = accent.clone();
    tokio::spawn(async move {
        run_sensory_warp_effects(st_fx, accent_fx, false, allow_sound, ha_target, false).await;
    });

    // 3. Kick off 16:9 atmospheric scene generation in parallel with the 2.6s warp animation.
    let (img_tx, mut img_rx) = oneshot::channel::<Option<String>>();
    let st_img = state.clone();
    let prompt_img = image_prompt.clone();
    let fallback_img = fallback_query.clone();
    let year_label_bg = year_label.clone();
    let date_label_bg = date_label.clone();
    let location_bg = location.clone();
    let atmosphere_bg = atmosphere.clone();
    let delta_bg = delta_label.clone();
    let accent_bg = accent.clone();
    tokio::spawn(async move {
        let img = resolve_atmosphere_image(&st_img, &prompt_img, &fallback_img).await;
        if let Err(Some(src)) = img_tx.send(img) {
            // Receiver already timed out at 2.6s and moved to arrived card; patch image in-place!
            let still_same = {
                let mut guard = st_img.time_travel.write().await;
                if let Some(tt) = guard.as_mut().filter(|t| t.started_at_ms == started_at_ms) {
                    tt.image_src = Some(src.clone());
                    true
                } else {
                    false
                }
            };
            if still_same {
                let updated_card = build_time_travel_surface(&TimeTravelCardSpec {
                    phase: "arrived",
                    from_year,
                    to_year: target_year,
                    year_label: &year_label_bg,
                    date_label: &date_label_bg,
                    location: &location_bg,
                    atmosphere: &atmosphere_bg,
                    delta_label: &delta_bg,
                    accent: &accent_bg,
                    image_src: Some(&src),
                    loading_image: false,
                    started_at_ms,
                });
                broadcast_card_to_all_displays(&st_img, &updated_card).await;
            }
        }
    });

    // 4. Wait for the 2.6s warp animation (and collect image if already ready).
    tokio::time::sleep(Duration::from_millis(2600)).await;
    let ready_image = img_rx.try_recv().ok().flatten();
    let loading_image = ready_image.is_none();

    let new_state = TimeTravelState {
        target_year,
        date_label: date_label.clone(),
        location: location.clone(),
        atmosphere: atmosphere.clone(),
        accent: accent.clone(),
        started_at_ms,
        image_src: ready_image.clone(),
        saved_light_state,
    };
    *state.time_travel.write().await = Some(new_state);

    let arrived_card = build_time_travel_surface(&TimeTravelCardSpec {
        phase: "arrived",
        from_year,
        to_year: target_year,
        year_label: &year_label,
        date_label: &date_label,
        location: &location,
        atmosphere: &atmosphere,
        delta_label: &delta_label,
        accent: &accent,
        image_src: ready_image.as_deref(),
        loading_image,
        started_at_ms,
    });
    broadcast_card_to_all_displays(state, &arrived_card).await;

    info!(
        "time_travel: arrived at {year_label} ({date_label}) in {location} (delta={delta_label}, image_ready={})",
        !loading_image
    );

    json!({
        "ok": true,
        "arrived": true,
        "fromYear": from_year,
        "year": target_year,
        "yearLabel": year_label,
        "date": date_label,
        "location": location,
        "atmosphere": atmosphere,
        "delta": delta_label,
        "imageReady": !loading_image,
        "a2uiCard": arrived_card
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
        assert_eq!(format_year_label(2060), "2060");
        assert_eq!(format_delta_label(2060, 2026), "+34 YRS");
        assert_eq!(format_delta_label(1988, 2026), "-38 YRS");
    }

    #[test]
    fn builds_valid_72_char_vortex_ring_frames() {
        let f = build_vortex_ring_frame(3, 56, 189, 248, false);
        assert_eq!(f.len(), 72);
        assert!(f.chars().all(|c| c.is_ascii_hexdigit()));
        let solid = build_solid_ring_frame(255, 255, 255);
        assert_eq!(solid.len(), 72);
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
    fn builds_time_travel_surface_with_pip_metadata() {
        let card = build_time_travel_surface(&TimeTravelCardSpec {
            phase: "arrived",
            from_year: 2026,
            to_year: 2060,
            year_label: "2060",
            date_label: "Dec 30",
            location: "Shanghai",
            atmosphere: "Neon cyberpunk rain",
            delta_label: "+34 YRS",
            accent: "#38BDF8",
            image_src: Some("data:image/jpeg;base64,AA=="),
            loading_image: false,
            started_at_ms: 12345,
        });
        assert_eq!(card["kind"], "time_travel");
        assert_eq!(card["sticky"], true);
        assert_eq!(card["timeTravel"]["yearLabel"], "2060");
        assert_eq!(card["timeTravel"]["deltaLabel"], "+34 YRS");
        assert!(card["a2ui"]["createSurface"]["components"].is_array());
    }
}
