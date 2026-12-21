use crate::node::{scm_ctx, AppState};
use crate::scm::{eval_scm_block_with_prog, RuleTrigger, ScmRule};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tracing::{info, warn};

fn is_automation_leader(state: &AppState) -> bool {
    if state.config.ha_url.trim().is_empty() || state.config.ha_token.trim().is_empty() {
        return false;
    }
    if let Ok(raw) = std::env::var("MAYPHUS_AUTOMATION_LEADER") {
        return matches!(raw.trim().to_lowercase().as_str(), "1" | "true" | "yes");
    }
    false
}

fn ha_ws_url(ha_url: &str) -> String {
    let trimmed = ha_url.trim().trim_end_matches('/');
    if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}/api/websocket")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}/api/websocket")
    } else {
        format!("ws://{trimmed}/api/websocket")
    }
}

fn tz_offset_secs() -> i64 {
    std::env::var("MAYPHUS_TZ_OFFSET_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(8 * 3600)
}

fn local_date_and_hhmm(tz_offset_secs: i64) -> (String, String) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
        + tz_offset_secs;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;

    // Civil date from days since 1970-01-01 (Howard Hinnant algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (format!("{year:04}-{m:02}-{d:02}"), format!("{hour:02}:{minute:02}"))
}

async fn fire_rule_once(state: &AppState, rule: &ScmRule, dedup_key: &str, reason: &str) {
    let kv_key = format!("rule:last_fired:{}", rule.id);
    if state.store.kv_get(&kv_key).ok().flatten().as_deref() == Some(dedup_key) {
        return;
    }
    let prog = state.brain.read().await.program.clone();
    let ctx = scm_ctx(state, state.config.allow_eval_shell);
    match eval_scm_block_with_prog(&prog, &rule.body, &[], &ctx).await {
        Ok(_) => {
            let _ = state.store.kv_set(&kv_key, dedup_key);
            let _ = state.store.publish_bus(
                "action",
                &state.config.node_id,
                &json!({ "rule": rule.id, "reason": reason, "ok": true }).to_string(),
            );
            info!("automation rule '{}' fired ({reason})", rule.id);
        }
        Err(err) => {
            let _ = state.store.publish_bus(
                "action",
                &state.config.node_id,
                &json!({ "rule": rule.id, "reason": reason, "ok": false, "error": err }).to_string(),
            );
            warn!("automation rule '{}' failed ({reason}): {err}", rule.id);
        }
    }
}

async fn handle_state_changed(
    state: &AppState,
    entity_id: &str,
    old_state: &str,
    new_state: &str,
) {
    let (today, _) = local_date_and_hhmm(tz_offset_secs());
    let prog = state.brain.read().await.program.clone();
    if prog.auto_rules.is_empty() {
        return;
    }

    for rule in &prog.auto_rules {
        match &rule.trigger {
            RuleTrigger::AtSunrise
                if entity_id == "sun.sun"
                    && old_state == "below_horizon"
                    && new_state == "above_horizon" =>
            {
                fire_rule_once(state, rule, &today, "sun.sun sunrise").await;
            }
            RuleTrigger::AtSunset
                if entity_id == "sun.sun"
                    && old_state == "above_horizon"
                    && new_state == "below_horizon" =>
            {
                fire_rule_once(state, rule, &today, "sun.sun sunset").await;
            }
            RuleTrigger::OnState { entity, state: want } if entity == entity_id => {
                let matched = match want {
                    Some(w) => new_state == w && old_state != w,
                    None => new_state != old_state,
                };
                if matched {
                    let ctx = scm_ctx(state, state.config.allow_eval_shell);
                    match eval_scm_block_with_prog(&prog, &rule.body, &[], &ctx).await {
                        Ok(_) => {
                            let _ = state.store.publish_bus(
                                "action",
                                &state.config.node_id,
                                &json!({
                                    "rule": rule.id,
                                    "entity": entity_id,
                                    "state": new_state,
                                    "ok": true
                                })
                                .to_string(),
                            );
                            info!("automation rule '{}' fired ({entity_id}: {old_state} -> {new_state})", rule.id);
                        }
                        Err(err) => {
                            warn!("automation rule '{}' failed ({entity_id} -> {new_state}): {err}", rule.id);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

async fn run_ha_ws_loop(state: AppState) {
    let ws_url = ha_ws_url(&state.config.ha_url);
    loop {
        match connect_async(&ws_url).await {
            Ok((ws, _)) => {
                info!("ha ws connected: {ws_url}");
                let (mut tx, mut rx) = ws.split();
                let mut authed = false;
                while let Some(Ok(msg)) = rx.next().await {
                    let Message::Text(text) = msg else { continue };
                    let Ok(val) = serde_json::from_str::<Value>(&text) else { continue };
                    match val.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                        "auth_required" => {
                            let auth = json!({
                                "type": "auth",
                                "access_token": state.config.ha_token,
                            });
                            if tx.send(Message::Text(auth.to_string().into())).await.is_err() {
                                break;
                            }
                        }
                        "auth_ok" => {
                            authed = true;
                            let sub = json!({
                                "id": 1,
                                "type": "subscribe_events",
                                "event_type": "state_changed",
                            });
                            if tx.send(Message::Text(sub.to_string().into())).await.is_err() {
                                break;
                            }
                            info!("ha ws subscribed to state_changed");
                        }
                        "auth_invalid" => {
                            warn!("ha ws auth_invalid; check MAYPHUS_HA_TOKEN");
                            break;
                        }
                        "event" if authed => {
                            let Some(data) = val.pointer("/event/data") else { continue };
                            let entity_id = data.get("entity_id").and_then(|v| v.as_str()).unwrap_or("");
                            let old_state = data.pointer("/old_state/state").and_then(|v| v.as_str()).unwrap_or("");
                            let new_state = data.pointer("/new_state/state").and_then(|v| v.as_str()).unwrap_or("");
                            if !entity_id.is_empty() && old_state != new_state {
                                handle_state_changed(&state, entity_id, old_state, new_state).await;
                            }
                        }
                        _ => {}
                    }
                }
                warn!("ha ws disconnected; reconnecting in 5s");
            }
            Err(err) => {
                warn!("ha ws connect failed ({ws_url}): {err}; retrying in 10s");
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

async fn run_clock_rule_loop(state: AppState) {
    loop {
        tokio::time::sleep(Duration::from_secs(15)).await;
        let prog = state.brain.read().await.program.clone();
        if prog.auto_rules.is_empty() {
            continue;
        }
        let (today, hhmm) = local_date_and_hhmm(tz_offset_secs());
        for rule in &prog.auto_rules {
            if let RuleTrigger::AtTime(ref target) = rule.trigger {
                if target == &hhmm {
                    fire_rule_once(&state, rule, &today, &format!("at {target}")).await;
                }
            }
        }
    }
}

pub fn spawn_automation_engine(state: AppState) {
    if !is_automation_leader(&state) {
        return;
    }
    info!(
        "starting automation leader (HA WS + clock rules) on node '{}'",
        state.config.node_id
    );
    tokio::spawn(run_ha_ws_loop(state.clone()));
    tokio::spawn(run_clock_rule_loop(state));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_http_url_to_ha_ws_url() {
        assert_eq!(ha_ws_url("http://192.168.1.10:8123"), "ws://192.168.1.10:8123/api/websocket");
        assert_eq!(ha_ws_url("https://ha.example.com/"), "wss://ha.example.com/api/websocket");
    }

    #[test]
    fn formats_local_date_and_hhmm() {
        let (date, hhmm) = local_date_and_hhmm(8 * 3600);
        assert_eq!(date.len(), 10);
        assert_eq!(hhmm.len(), 5);
        assert!(hhmm.contains(':'));
    }
}
