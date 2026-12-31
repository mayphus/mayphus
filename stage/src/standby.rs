use crate::a2ui::{build_standby_surface_with_options, StandbyCue, StandbyOptions};
use mayphus::config::{civil_date_time, tz_offset_secs};
use mayphus::mesh::call_peer_tool_with_timeout;
use mayphus::node::{now_unix_ms, AppState, Module};
use mayphus::prompt::{is_in_quiet_hours, DEFAULT_QUIET_HOURS};
use mayphus::types::TimerRecord;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tracing::{info, warn};

const INITIAL_DELAY: Duration = Duration::from_secs(4);
const TICK_INTERVAL: Duration = Duration::from_secs(5);
const DEFAULT_GALLERY_INTERVAL_SECS: u64 = 300;
const TIMER_CUE_HORIZON_MS: i64 = 2 * 3_600_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum StandbyMode {
    #[default]
    Clock,
    Atmosphere,
    Gallery,
}

impl StandbyMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "clock" | "default" | "minimal" | "normal" => Some(Self::Clock),
            "atmosphere" | "scene" | "ambient" => Some(Self::Atmosphere),
            "gallery" | "photos" | "frame" | "photo" => Some(Self::Gallery),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Clock => "clock",
            Self::Atmosphere => "atmosphere",
            Self::Gallery => "gallery",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Clock => Self::Atmosphere,
            Self::Atmosphere => Self::Gallery,
            Self::Gallery => Self::Clock,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandbyConfig {
    #[serde(default)]
    pub mode: StandbyMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gallery_query: Option<String>,
    #[serde(default = "default_gallery_interval")]
    pub gallery_interval_secs: u64,
}

fn default_gallery_interval() -> u64 {
    DEFAULT_GALLERY_INTERVAL_SECS
}

impl Default for StandbyConfig {
    fn default() -> Self {
        let mode = std::env::var("MAYPHUS_STANDBY_MODE")
            .ok()
            .and_then(|s| StandbyMode::parse(&s))
            .unwrap_or(StandbyMode::Clock);
        Self {
            mode,
            gallery_query: None,
            gallery_interval_secs: DEFAULT_GALLERY_INTERVAL_SECS,
        }
    }
}

struct StandbyBus {
    cfg: RwLock<StandbyConfig>,
    tx: watch::Sender<u64>,
}

static STANDBY_BUS: OnceLock<StandbyBus> = OnceLock::new();

fn bus() -> &'static StandbyBus {
    STANDBY_BUS.get_or_init(|| {
        let (tx, _rx) = watch::channel(0u64);
        StandbyBus {
            cfg: RwLock::new(StandbyConfig::default()),
            tx,
        }
    })
}

pub fn load_standby_config(data_dir: &Path) -> StandbyConfig {
    let path = data_dir.join("standby.json");
    if let Ok(raw) = std::fs::read_to_string(&path) {
        if let Ok(mut parsed) = serde_json::from_str::<StandbyConfig>(&raw) {
            parsed.gallery_interval_secs = parsed.gallery_interval_secs.clamp(30, 3600);
            if let Ok(mut w) = bus().cfg.write() {
                *w = parsed.clone();
            }
            return parsed;
        }
    }
    current_standby_config()
}

pub fn current_standby_config() -> StandbyConfig {
    bus().cfg.read().map(|g| g.clone()).unwrap_or_default()
}

pub fn update_standby_config(data_dir: &Path, mut next: StandbyConfig) -> StandbyConfig {
    next.gallery_interval_secs = next.gallery_interval_secs.clamp(30, 3600);
    next.gallery_query = next
        .gallery_query
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Ok(mut w) = bus().cfg.write() {
        *w = next.clone();
    }
    let path = data_dir.join("standby.json");
    if let Ok(json_str) = serde_json::to_string_pretty(&next) {
        let _ = std::fs::write(&path, json_str);
    }
    bus().tx.send_modify(|v| *v = v.wrapping_add(1));
    next
}

pub fn subscribe_standby_changes() -> watch::Receiver<u64> {
    bus().tx.subscribe()
}

/// Select at most ONE calm contextual cue for standby so the screen stays #000000 minimalist
/// when everything is normal, and highlights only the single most noteworthy state.
pub fn pick_standby_cue(
    now_ms: i64,
    tz_offset: i64,
    timers: &[TimerRecord],
    weather: Option<&Value>,
    atmosphere_title: Option<&str>,
    atmosphere_accent: Option<&str>,
    mode: StandbyMode,
) -> Option<StandbyCue> {
    // 1. Highest priority: soonest active timer / alarm firing within 2 hours.
    let soonest = timers
        .iter()
        .filter(|t| t.status == "active" && t.fire_at_ms > now_ms && t.fire_at_ms - now_ms <= TIMER_CUE_HORIZON_MS)
        .min_by_key(|t| t.fire_at_ms);
    if let Some(t) = soonest {
        let clean_label = t.label.trim();
        let text = if t.kind == "timer" {
            let rem_mins = ((t.fire_at_ms - now_ms) + 59_999) / 60_000;
            if clean_label.is_empty() {
                format!("TIMER · {rem_mins}M")
            } else {
                format!("TIMER · {rem_mins}M — {}", clean_label.to_ascii_uppercase())
            }
        } else {
            let (_y, _m, _d, h, m, _dow) = civil_date_time(t.fire_at_ms / 1000, tz_offset);
            if clean_label.is_empty() {
                format!("ALARM · {h:02}:{m:02}")
            } else {
                format!("ALARM · {h:02}:{m:02} — {}", clean_label.to_ascii_uppercase())
            }
        };
        return Some(StandbyCue {
            label: text,
            accent: "#F59E0B".into(),
        });
    }

    // 2. Noteworthy weather heads-up only (high rain probability or extreme temperatures).
    if let Some(w) = weather {
        let rain_prob = w
            .pointer("/today/rain_prob_pct")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let cond = w
            .get("condition")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        if rain_prob >= 40.0 || cond.contains("rain") || cond.contains("storm") || cond.contains("thunder") || cond.contains("snow") {
            let label = if rain_prob >= 40.0 {
                format!("RAIN {}% TODAY", rain_prob.round() as i64)
            } else {
                cond.to_ascii_uppercase()
            };
            return Some(StandbyCue {
                label,
                accent: "#38BDF8".into(),
            });
        }
        if let Some(temp) = w.get("temperature_c").and_then(Value::as_f64) {
            if temp <= 2.0 {
                return Some(StandbyCue {
                    label: format!("COLD · {}°C", temp.round() as i64),
                    accent: "#60A5FA".into(),
                });
            }
            if temp >= 33.0 {
                return Some(StandbyCue {
                    label: format!("HEAT · {}°C", temp.round() as i64),
                    accent: "#F97316".into(),
                });
            }
        }
    }

    // 3. Active room atmosphere reminder when standby is in clock mode.
    if mode == StandbyMode::Clock {
        if let Some(title) = atmosphere_title.map(str::trim).filter(|s| !s.is_empty()) {
            return Some(StandbyCue {
                label: format!("SCENE · {}", title.to_ascii_uppercase()),
                accent: atmosphere_accent.unwrap_or("#38BDF8").into(),
            });
        }
    }

    None
}

pub fn partition_standby_peers(
    peers: &HashMap<String, Value>,
    quiet_hours: bool,
) -> (Vec<String>, Vec<String>) {
    let mut show_peers = Vec::new();
    let mut clear_peers = Vec::new();

    for (id, meta) in peers {
        if !mayphus::mesh::peer_has_feature(meta, "display") {
            continue;
        }
        if quiet_hours && mayphus::mesh::peer_has_feature(meta, "media") {
            clear_peers.push(id.clone());
        } else {
            show_peers.push(id.clone());
        }
    }

    show_peers.sort();
    clear_peers.sort();
    (show_peers, clear_peers)
}

struct CachedGalleryFrame {
    image_url: String,
    caption: String,
    subcaption: String,
    fetched_at: Instant,
    query_key: Option<String>,
}

async fn fetch_gallery_frame(state: &AppState, query: Option<&str>) -> Option<CachedGalleryFrame> {
    let owner = {
        let peers = state.peers.read().await;
        mayphus::mesh::find_peers_with_tool(&peers, "photos_show")
            .into_iter()
            .next()
    };
    let mut args = json!({
        "returnImageOnly": true,
        "shuffle": true,
        "limit": 1
    });
    if let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(obj) = args.as_object_mut() {
            if q.eq_ignore_ascii_case("favorites") || q.eq_ignore_ascii_case("favorite") {
                obj.insert("favorite".into(), json!(true));
            } else if !q.eq_ignore_ascii_case("all") && !q.eq_ignore_ascii_case("recent") {
                obj.insert("query".into(), json!(q));
            }
        }
    } else if let Some(obj) = args.as_object_mut() {
        obj.insert("favorite".into(), json!(true));
    }
    let res = if let Some(peer) = owner {
        call_peer_tool_with_timeout(state, &peer, "photos_show", &args, Duration::from_secs(30)).await
    } else if state.has_local_tool("photos_show") {
        state
            .invoke_tool(None, "photos_show", &args, Some(Duration::from_secs(30)))
            .await
    } else {
        return None;
    };
    let body = res.get("output").unwrap_or(&res);
    let image_url = body
        .get("imageUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let date_label = body.get("dateLabel").and_then(Value::as_str).unwrap_or("").trim();
    let place_label = body.get("placeLabel").and_then(Value::as_str).unwrap_or("").trim();
    let title = body.get("title").and_then(Value::as_str).unwrap_or("").trim();
    let caption = match (date_label.is_empty(), place_label.is_empty()) {
        (false, false) => format!("{date_label} · {place_label}"),
        (false, true) => date_label.to_string(),
        (true, false) => place_label.to_string(),
        (true, true) => title.to_string(),
    };
    Some(CachedGalleryFrame {
        image_url,
        caption,
        subcaption: query.unwrap_or("").trim().to_string(),
        fetched_at: Instant::now(),
        query_key: query.map(str::to_string),
    })
}

pub fn spawn_standby_loop(state: AppState) {
    if !state.config.automation_leader || !state.config.standby_display {
        return;
    }

    let _ = load_standby_config(&state.config.data_dir);

    tokio::spawn(async move {
        let mut shutdown_rx = state.shutdown_rx.clone();
        tokio::select! {
            _ = tokio::time::sleep(INITIAL_DELAY) => {}
            _ = shutdown_rx.changed() => return,
        }

        let city = state.config.weather_city.clone();
        let initial_cfg = current_standby_config();
        info!(
            "standby stage loop active (mode={}, city={:?}, tv_quiet=23:00-06:00)",
            initial_cfg.mode.as_str(),
            city.as_deref()
        );

        let mut last_pushed_minute: Option<i64> = None;
        let mut last_pushed_peers: Vec<String> = Vec::new();
        let mut last_persona_key: Option<(String, i64)> = None;
        let mut last_cfg_gen: u64 = *subscribe_standby_changes().borrow();
        let mut last_cue_key: Option<String> = None;
        let mut gallery_cache: Option<CachedGalleryFrame> = None;
        let mut tv_cleared_for_quiet: HashSet<String> = HashSet::new();
        let mut was_interrupted = false;
        let mut persona_rx = state.store.subscribe_persona();
        let mut standby_rx = subscribe_standby_changes();

        loop {
            if *shutdown_rx.borrow() {
                break;
            }

            let cfg = current_standby_config();
            let cur_cfg_gen = *standby_rx.borrow();
            let cfg_changed = cur_cfg_gen != last_cfg_gen;

            let (persona_spec, active_persona) = state.active_persona();
            let persona_key = (persona_spec.id.clone(), active_persona.updated_at_ms);
            let persona_changed = last_persona_key.as_ref() != Some(&persona_key);
            let force_update = persona_changed || cfg_changed;

            let active_voice = state.diagnostics.read().await.active_voice_sessions > 0;
            if active_voice && !force_update {
                was_interrupted = true;
            } else {
                let active_card = state.display.active_card();
                let non_standby_active = active_card
                    .as_ref()
                    .and_then(|c| c.get("kind").and_then(Value::as_str))
                    .map(|k| k != "standby")
                    .unwrap_or(false);

                if non_standby_active && !force_update {
                    was_interrupted = true;
                } else {
                    let now_ms = now_unix_ms();
                    let now_secs = now_ms / 1000;
                    let tz_offset = tz_offset_secs();
                    let (_y, _m, _d, hour, min, _dow) = civil_date_time(now_secs, tz_offset);
                    let now_mins = (hour * 60 + min).clamp(0, 1439) as u16;
                    let is_quiet = is_in_quiet_hours(now_mins, Some(DEFAULT_QUIET_HOURS));
                    let cur_minute = (now_secs + tz_offset).div_euclid(60);

                    let (show_peers, clear_peers) = {
                        let peers = state.peers.read().await;
                        partition_standby_peers(&peers, is_quiet)
                    };

                    if !is_quiet {
                        tv_cleared_for_quiet.clear();
                    } else {
                        for peer in clear_peers {
                            if tv_cleared_for_quiet.contains(&peer) {
                                continue;
                            }
                            let res = call_peer_tool_with_timeout(
                                &state,
                                &peer,
                                "display_clear_card",
                                &json!({}),
                                Duration::from_secs(5),
                            )
                            .await;
                            if res.get("ok").and_then(Value::as_bool) == Some(true) {
                                info!("standby: overnight dim cleared TV peer '{peer}'");
                                tv_cleared_for_quiet.insert(peer);
                            } else {
                                warn!("standby: failed to clear TV peer '{peer}': {res}");
                            }
                        }
                    }

                    let gallery_due = cfg.mode == StandbyMode::Gallery
                        && gallery_cache.as_ref().is_none_or(|g| {
                            g.query_key != cfg.gallery_query
                                || g.fetched_at.elapsed() >= Duration::from_secs(cfg.gallery_interval_secs)
                        });

                    let timers = state.store.list_timers(false).unwrap_or_default();
                    let atm_snapshot = state.atmosphere.read().await.clone();
                    let weather_probe = if force_update
                        || was_interrupted
                        || last_pushed_minute != Some(cur_minute)
                        || show_peers != last_pushed_peers
                        || gallery_due
                    {
                        match city.as_deref() {
                            Some(c) => mayphus_tools::weather::fetch_weather(&state.http, c).await.ok(),
                            None => None,
                        }
                    } else {
                        None
                    };

                    let cue = pick_standby_cue(
                        now_ms,
                        tz_offset,
                        &timers,
                        weather_probe.as_ref(),
                        atm_snapshot.as_ref().map(|a| a.title.as_str()),
                        atm_snapshot.as_ref().map(|a| a.accent.as_str()),
                        cfg.mode,
                    );
                    let cue_key = cue.as_ref().map(|c| c.label.clone());
                    let cue_changed = cue_key != last_cue_key;

                    let need_push = force_update
                        || was_interrupted
                        || last_pushed_minute != Some(cur_minute)
                        || show_peers != last_pushed_peers
                        || gallery_due
                        || cue_changed;

                    if need_push {
                        let weather = match weather_probe {
                            Some(w) => Some(w),
                            None => match city.as_deref() {
                                Some(c) => mayphus_tools::weather::fetch_weather(&state.http, c)
                                    .await
                                    .ok(),
                                None => None,
                            },
                        };

                        if cfg.mode == StandbyMode::Gallery && gallery_due {
                            if let Some(frame) =
                                fetch_gallery_frame(&state, cfg.gallery_query.as_deref()).await
                            {
                                gallery_cache = Some(frame);
                            }
                        }

                        let (eff_mode, backdrop_url, caption, subcaption) = match cfg.mode {
                            StandbyMode::Atmosphere => {
                                if let Some(ref atm) = atm_snapshot {
                                    (
                                        "atmosphere",
                                        atm.image_src.as_deref(),
                                        Some(atm.title.as_str()),
                                        Some(atm.mood.as_str()),
                                    )
                                } else {
                                    ("clock", None, None, None)
                                }
                            }
                            StandbyMode::Gallery => {
                                if let Some(ref frame) = gallery_cache {
                                    (
                                        "gallery",
                                        Some(frame.image_url.as_str()),
                                        Some(frame.caption.as_str()),
                                        Some(frame.subcaption.as_str()),
                                    )
                                } else {
                                    ("clock", None, None, None)
                                }
                            }
                            StandbyMode::Clock => ("clock", None, None, None),
                        };

                        let cue_final = pick_standby_cue(
                            now_ms,
                            tz_offset,
                            &timers,
                            weather.as_ref(),
                            atm_snapshot.as_ref().map(|a| a.title.as_str()),
                            atm_snapshot.as_ref().map(|a| a.accent.as_str()),
                            cfg.mode,
                        );
                        let options = StandbyOptions {
                            mode: eff_mode,
                            cue: cue_final.clone(),
                            backdrop_url,
                            caption,
                            subcaption,
                        };
                        let mut card = build_standby_surface_with_options(
                            now_secs,
                            tz_offset,
                            weather.as_ref(),
                            Some(&persona_spec),
                            Some(&active_persona),
                            &options,
                        );
                        if force_update {
                            card["force"] = json!(true);
                        }
                        state.display.show_card(card.clone());

                        let mut join_set = tokio::task::JoinSet::new();
                        for peer in &show_peers {
                            let st = state.clone();
                            let card_c = card.clone();
                            let peer_id = peer.clone();
                            join_set.spawn(async move {
                                let res = call_peer_tool_with_timeout(
                                    &st,
                                    &peer_id,
                                    "display_show_card",
                                    &card_c,
                                    Duration::from_secs(5),
                                )
                                .await;
                                if res.get("ok").and_then(Value::as_bool) != Some(true) {
                                    warn!("standby push -> {peer_id} failed: {res}");
                                }
                            });
                        }
                        while join_set.join_next().await.is_some() {}

                        last_pushed_minute = Some(cur_minute);
                        last_pushed_peers = show_peers;
                        last_persona_key = Some(persona_key);
                        last_cfg_gen = cur_cfg_gen;
                        last_cue_key = cue_final.map(|c| c.label);
                        was_interrupted = false;
                    }
                }
            }

            tokio::select! {
                _ = tokio::time::sleep(TICK_INTERVAL) => {}
                Ok(()) = persona_rx.changed() => {
                    let _ = persona_rx.borrow_and_update();
                }
                Ok(()) = standby_rx.changed() => {
                    let _ = standby_rx.borrow_and_update();
                }
                _ = shutdown_rx.changed() => break,
            }
        }
    });
}

pub fn execute_standby_tool(state: &AppState, args: &Value) -> Value {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("set")
        .trim()
        .to_ascii_lowercase();
    let mut cfg = current_standby_config();
    match action.as_str() {
        "get" | "status" => json!({
            "ok": true,
            "mode": cfg.mode.as_str(),
            "galleryQuery": cfg.gallery_query,
            "galleryIntervalSecs": cfg.gallery_interval_secs,
        }),
        "next" | "cycle" => {
            cfg.mode = cfg.mode.next();
            let saved = update_standby_config(&state.config.data_dir, cfg);
            json!({
                "ok": true,
                "mode": saved.mode.as_str(),
                "galleryQuery": saved.gallery_query,
                "galleryIntervalSecs": saved.gallery_interval_secs,
            })
        }
        "set" | "" => {
            if let Some(raw_mode) = args.get("mode").and_then(Value::as_str) {
                let Some(parsed) = StandbyMode::parse(raw_mode) else {
                    return json!({
                        "ok": false,
                        "error": format!("Unknown standby mode '{raw_mode}' (expected: clock | atmosphere | gallery)")
                    });
                };
                cfg.mode = parsed;
            }
            if let Some(q) = args.get("query").and_then(Value::as_str) {
                cfg.gallery_query = if q.trim().is_empty() {
                    None
                } else {
                    Some(q.trim().to_string())
                };
            }
            if let Some(iv) = args.get("intervalSecs").and_then(Value::as_u64) {
                cfg.gallery_interval_secs = iv;
            }
            let saved = update_standby_config(&state.config.data_dir, cfg);
            json!({
                "ok": true,
                "mode": saved.mode.as_str(),
                "galleryQuery": saved.gallery_query,
                "galleryIntervalSecs": saved.gallery_interval_secs,
            })
        }
        other => json!({
            "ok": false,
            "error": format!("Unknown standby action '{other}' (expected: set | get | next)")
        }),
    }
}

pub struct StandbyModule;

impl Module for StandbyModule {
    fn tool_decls(&self) -> Vec<Value> {
        vec![json!({
            "name": "standby",
            "description": "Switch or inspect the always-on standby display mode across connected screens: 'clock' (minimal #000000 clock with contextual focus cue), 'atmosphere' (persistent active room scene + clock PIP), or 'gallery' (ambient photo frame from Apple Photos + clock PIP).",
            "parameters": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "description": "set (default), get, or next"
                    },
                    "mode": {
                        "type": "string",
                        "description": "Target standby mode: clock | atmosphere | gallery"
                    },
                    "query": {
                        "type": "string",
                        "description": "Optional photo filter for gallery mode (e.g. 'favorites', person, or topic)"
                    },
                    "intervalSecs": {
                        "type": "integer",
                        "description": "Optional gallery rotation interval in seconds (30-3600, default 300)"
                    }
                }
            }
        })]
    }

    fn handles(&self, tool_name: &str) -> bool {
        tool_name == "standby"
    }

    fn execute(
        &self,
        state: &AppState,
        _tool_name: &str,
        args: &Value,
    ) -> Pin<Box<dyn Future<Output = Value> + Send>> {
        let state = state.clone();
        let args = args.clone();
        Box::pin(async move { execute_standby_tool(&state, &args) })
    }

    #[cfg(feature = "web")]
    fn routes(&self) -> axum::Router<AppState> {
        use axum::{
            extract::State,
            routing::get,
            Json, Router,
        };
        Router::new().route(
            "/api/standby",
            get(|State(st): State<AppState>| async move {
                Json(execute_standby_tool(&st, &json!({ "action": "get" })))
            })
            .post(|State(st): State<AppState>, Json(body): Json<Value>| async move {
                Json(execute_standby_tool(&st, &body))
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partitions_display_peers_for_day_and_overnight_tv_dim() {
        let mut peers = HashMap::new();
        peers.insert(
            "pi4".to_string(),
            json!({ "features": ["display", "media", "speaker"] }),
        );
        peers.insert(
            "mi8".to_string(),
            json!({ "features": ["voice", "memory", "mesh", "display"] }),
        );
        peers.insert(
            "esp32-cube".to_string(),
            json!({ "features": ["mic", "speaker", "display", "esp32"] }),
        );
        peers.insert(
            "echo-dot".to_string(),
            json!({ "features": ["voice", "mic", "speaker", "led"] }),
        );

        let (day_show, day_clear) = partition_standby_peers(&peers, false);
        assert_eq!(day_show, vec!["esp32-cube", "mi8", "pi4"]);
        assert!(day_clear.is_empty());

        let (night_show, night_clear) = partition_standby_peers(&peers, true);
        assert_eq!(night_show, vec!["esp32-cube", "mi8"]);
        assert_eq!(night_clear, vec!["pi4"]);
    }

    #[test]
    fn picks_single_highest_priority_contextual_cue_or_none_when_calm() {
        let now_ms = 1_798_213_680_000i64;
        let calm_wx = json!({
            "temperature_c": 21.0,
            "condition": "Clear",
            "today": { "rain_prob_pct": 10.0 }
        });
        assert!(pick_standby_cue(now_ms, 28_800, &[], Some(&calm_wx), None, None, StandbyMode::Clock).is_none());

        let rainy_wx = json!({
            "temperature_c": 18.0,
            "condition": "Light Rain",
            "today": { "rain_prob_pct": 65.0 }
        });
        let wx_cue = pick_standby_cue(now_ms, 28_800, &[], Some(&rainy_wx), None, None, StandbyMode::Clock).unwrap();
        assert_eq!(wx_cue.label, "RAIN 65% TODAY");

        let upcoming_timer = TimerRecord {
            id: "t1".into(),
            kind: "timer".into(),
            label: "Tea".into(),
            fire_at_ms: now_ms + 12 * 60_000,
            duration_ms: 15 * 60_000,
            status: "active".into(),
            node_id: "pb62".into(),
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        let timer_cue = pick_standby_cue(
            now_ms,
            28_800,
            &[upcoming_timer],
            Some(&rainy_wx),
            Some("Kyoto"),
            Some("#38BDF8"),
            StandbyMode::Clock,
        )
        .unwrap();
        assert_eq!(timer_cue.label, "TIMER · 12M — TEA");

        let scene_cue = pick_standby_cue(
            now_ms,
            28_800,
            &[],
            Some(&calm_wx),
            Some("Kyoto Rain"),
            Some("#38BDF8"),
            StandbyMode::Clock,
        )
        .unwrap();
        assert_eq!(scene_cue.label, "SCENE · KYOTO RAIN");
    }

    #[test]
    fn standby_mode_parse_and_cycle() {
        assert_eq!(StandbyMode::parse("clock"), Some(StandbyMode::Clock));
        assert_eq!(StandbyMode::parse("scene"), Some(StandbyMode::Atmosphere));
        assert_eq!(StandbyMode::parse("frame"), Some(StandbyMode::Gallery));
        assert_eq!(StandbyMode::Clock.next(), StandbyMode::Atmosphere);
        assert_eq!(StandbyMode::Atmosphere.next(), StandbyMode::Gallery);
        assert_eq!(StandbyMode::Gallery.next(), StandbyMode::Clock);
    }
}
