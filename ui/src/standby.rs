use mayphus::config::{civil_date_time, tz_offset_secs};
use mayphus::mesh::call_peer_tool;
use mayphus::node::{now_unix_ms, AppState};
use mayphus::prompt::{is_in_quiet_hours, DEFAULT_QUIET_HOURS};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use tracing::{info, warn};

const INITIAL_DELAY: Duration = Duration::from_secs(4);
const TICK_INTERVAL: Duration = Duration::from_secs(5);

pub fn partition_standby_peers(
    peers: &HashMap<String, Value>,
    quiet_hours: bool,
) -> (Vec<String>, Vec<String>) {
    let mut show_peers = Vec::new();
    let mut clear_peers = Vec::new();

    for (id, meta) in peers {
        let features = meta.get("features").and_then(Value::as_array);
        let has_feature = |name: &str| {
            features
                .map(|arr| arr.iter().any(|f| f.as_str() == Some(name)))
                .unwrap_or(false)
        };
        if !has_feature("display") {
            continue;
        }
        if quiet_hours && has_feature("media") {
            clear_peers.push(id.clone());
        } else {
            show_peers.push(id.clone());
        }
    }

    show_peers.sort();
    clear_peers.sort();
    (show_peers, clear_peers)
}

pub fn spawn_standby_loop(state: AppState) {
    let is_leader = std::env::var("MAYPHUS_AUTOMATION_LEADER")
        .ok()
        .map(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "YES"))
        .unwrap_or(false);
    let enabled = std::env::var("MAYPHUS_STANDBY_DISPLAY")
        .ok()
        .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"))
        .unwrap_or(true);
    if !is_leader || !enabled {
        return;
    }

    tokio::spawn(async move {
        let mut shutdown_rx = state.shutdown_rx.clone();
        tokio::select! {
            _ = tokio::time::sleep(INITIAL_DELAY) => {}
            _ = shutdown_rx.changed() => return,
        }

        let city = std::env::var("MAYPHUS_WEATHER_CITY")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        info!(
            "standby display loop active (city={:?}, tv_quiet=23:00-06:00)",
            city.as_deref()
        );

        let mut last_pushed_minute: Option<i64> = None;
        let mut last_pushed_peers: Vec<String> = Vec::new();
        let mut last_persona_key: Option<(String, i64)> = None;
        let mut tv_cleared_for_quiet: HashSet<String> = HashSet::new();
        let mut was_interrupted = false;
        let mut persona_rx = state.store.subscribe_persona();

        loop {
            if *shutdown_rx.borrow() {
                break;
            }

            let (persona_spec, active_persona) = state.active_persona();
            let persona_key = (persona_spec.id.clone(), active_persona.updated_at_ms);
            let persona_changed = last_persona_key.as_ref() != Some(&persona_key);

            let active_voice = state.diagnostics.read().await.active_voice_sessions > 0;
            if active_voice && !persona_changed {
                was_interrupted = true;
            } else {
                let active_card = state.display.active_card();
                let non_standby_active = active_card
                    .as_ref()
                    .and_then(|c| c.get("kind").and_then(Value::as_str))
                    .map(|k| k != "standby")
                    .unwrap_or(false);

                if non_standby_active && !persona_changed {
                    was_interrupted = true;
                } else {
                    let now_secs = now_unix_ms() / 1000;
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
                            let res =
                                call_peer_tool(&state, &peer, "display_clear_card", &json!({}))
                                    .await;
                            if res.get("ok").and_then(Value::as_bool) == Some(true) {
                                info!("standby: overnight dim cleared TV peer '{peer}'");
                                tv_cleared_for_quiet.insert(peer);
                            } else {
                                warn!("standby: failed to clear TV peer '{peer}': {res}");
                            }
                        }
                    }

                    let need_push = persona_changed
                        || was_interrupted
                        || last_pushed_minute != Some(cur_minute)
                        || show_peers != last_pushed_peers;

                    if need_push {
                        let weather = match city.as_deref() {
                            Some(c) => mayphus_skills::weather::fetch_weather(&state.http, c)
                                .await
                                .ok(),
                            None => None,
                        };
                        let card = crate::a2ui::build_standby_surface_for_persona(
                            now_secs,
                            tz_offset,
                            weather.as_ref(),
                            Some(&persona_spec),
                            Some(&active_persona),
                        );
                        state.display.show_card(card.clone());

                        let mut join_set = tokio::task::JoinSet::new();
                        for peer in &show_peers {
                            let st = state.clone();
                            let card_c = card.clone();
                            let peer_id = peer.clone();
                            join_set.spawn(async move {
                                let res = call_peer_tool(
                                    &st,
                                    &peer_id,
                                    "display_show_card",
                                    &card_c,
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
                        was_interrupted = false;
                    }
                }
            }

            tokio::select! {
                _ = tokio::time::sleep(TICK_INTERVAL) => {}
                Ok(()) = persona_rx.changed() => {
                    let _ = persona_rx.borrow_and_update();
                }
                _ = shutdown_rx.changed() => break,
            }
        }
    });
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
}
