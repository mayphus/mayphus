use crate::config::{civil_date_time, tz_offset_secs};
use crate::node::{now_unix_ms, record_automation_run, scm_ctx, AppState};
use crate::scm::{eval_scm_block_with_prog, RuleTrigger, ScmRule};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use tracing::{info, warn};

static IN_FLIGHT_RULES: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn in_flight_rules() -> &'static Mutex<HashSet<String>> {
    IN_FLIGHT_RULES.get_or_init(|| Mutex::new(HashSet::new()))
}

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

fn local_date_and_hhmm(tz_offset_secs: i64) -> (String, String) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (year, m, d, hour, minute, _) = civil_date_time(secs, tz_offset_secs);
    (format!("{year:04}-{m:02}-{d:02}"), format!("{hour:02}:{minute:02}"))
}

async fn fire_rule_once(state: &AppState, rule: &ScmRule, dedup_key: &str, reason: &str) {
    let kv_key = format!("rule:last_fired:{}", rule.id);
    {
        let mut guard = in_flight_rules().lock().unwrap_or_else(|e| e.into_inner());
        if !guard.insert(kv_key.clone()) {
            return;
        }
    }
    if state.store.kv_get(&kv_key).ok().flatten().as_deref() == Some(dedup_key) {
        in_flight_rules().lock().unwrap_or_else(|e| e.into_inner()).remove(&kv_key);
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
            record_automation_run(state, &rule.id, reason, true, None).await;
            info!("automation rule '{}' fired ({reason})", rule.id);
        }
        Err(err) => {
            let _ = state.store.publish_bus(
                "action",
                &state.config.node_id,
                &json!({ "rule": rule.id, "reason": reason, "ok": false, "error": err }).to_string(),
            );
            record_automation_run(state, &rule.id, reason, false, Some(err.clone())).await;
            warn!("automation rule '{}' failed ({reason}): {err}", rule.id);
        }
    }
    in_flight_rules().lock().unwrap_or_else(|e| e.into_inner()).remove(&kv_key);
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
                            let reason = format!("{entity_id}: {old_state} -> {new_state}");
                            record_automation_run(state, &rule.id, &reason, true, None).await;
                            info!("automation rule '{}' fired ({reason})", rule.id);
                        }
                        Err(err) => {
                            let reason = format!("{entity_id}: {old_state} -> {new_state}");
                            record_automation_run(state, &rule.id, &reason, false, Some(err.clone()))
                                .await;
                            warn!("automation rule '{}' failed ({reason}): {err}", rule.id);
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
        let mut backoff_secs = 5u64;
        match connect_async(&ws_url).await {
            Ok((ws, _)) => {
                info!("ha ws connected: {ws_url}");
                let (mut tx, mut rx) = ws.split();
                let mut authed = false;
                let mut ping_id: u64 = 100;
                let mut ping_iv = tokio::time::interval(Duration::from_secs(30));
                ping_iv.tick().await;
                let mut last_rx = tokio::time::Instant::now();
                loop {
                    tokio::select! {
                        _ = ping_iv.tick() => {
                            if last_rx.elapsed() > Duration::from_secs(75) {
                                warn!("ha ws silent >75s; forcing reconnect");
                                let mut diag = state.diagnostics.write().await;
                                diag.ha_ws_connected = false;
                                diag.ha_ws_last_error = Some("heartbeat timeout (>75s)".into());
                                break;
                            }
                            if authed {
                                ping_id += 1;
                                let ping = json!({ "id": ping_id, "type": "ping" });
                                if tx.send(Message::Text(ping.to_string().into())).await.is_err() {
                                    break;
                                }
                            }
                        }
                        next = rx.next() => {
                            let Some(Ok(msg)) = next else { break };
                            last_rx = tokio::time::Instant::now();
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
                                    {
                                        let mut diag = state.diagnostics.write().await;
                                        diag.ha_ws_connected = true;
                                        diag.ha_ws_last_error = None;
                                    }
                                    let http_seed = state.http.clone();
                                    let ha_url_seed = state.config.ha_url.clone();
                                    let ha_tok_seed = state.config.ha_token.clone();
                                    tokio::spawn(async move {
                                        let url = format!(
                                            "{}/api/states",
                                            ha_url_seed.trim().trim_end_matches('/')
                                        );
                                        if let Ok(res) = http_seed
                                            .get(&url)
                                            .bearer_auth(&ha_tok_seed)
                                            .send()
                                            .await
                                        {
                                            if res.status().is_success() {
                                                if let Ok(all) = res.json::<Vec<Value>>().await {
                                                    crate::devices::seed_ha_state_cache(
                                                        &ha_url_seed,
                                                        &all,
                                                        true,
                                                    );
                                                }
                                            }
                                        }
                                    });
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
                                    warn!("ha ws auth_invalid; check MAYPHUS_HA_TOKEN (retrying in 60s)");
                                    crate::devices::mark_ha_ws_disconnected(&state.config.ha_url);
                                    {
                                        let mut diag = state.diagnostics.write().await;
                                        diag.ha_ws_connected = false;
                                        diag.ha_ws_last_error = Some("auth_invalid".into());
                                    }
                                    backoff_secs = 60;
                                    break;
                                }
                                "pong" => {}
                                "event" if authed => {
                                    state.diagnostics.write().await.ha_ws_last_event_ms = Some(now_unix_ms());
                                    let Some(data) = val.pointer("/event/data") else { continue };
                                    let entity_id = data.get("entity_id").and_then(|v| v.as_str()).unwrap_or("");
                                    let old_state = data.pointer("/old_state/state").and_then(|v| v.as_str()).unwrap_or("");
                                    let new_state = data.pointer("/new_state/state").and_then(|v| v.as_str()).unwrap_or("");
                                    if !entity_id.is_empty() {
                                        if let Some(new_obj) = data.get("new_state") {
                                            crate::devices::update_ha_state_cache(
                                                &state.config.ha_url,
                                                entity_id,
                                                new_obj,
                                            );
                                        }
                                    }
                                    if !entity_id.is_empty() && old_state != new_state {
                                        let state_bg = state.clone();
                                        let entity_owned = entity_id.to_string();
                                        let old_owned = old_state.to_string();
                                        let new_owned = new_state.to_string();
                                        tokio::spawn(async move {
                                            handle_state_changed(
                                                &state_bg,
                                                &entity_owned,
                                                &old_owned,
                                                &new_owned,
                                            )
                                            .await;
                                        });
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                crate::devices::mark_ha_ws_disconnected(&state.config.ha_url);
                {
                    let mut diag = state.diagnostics.write().await;
                    diag.ha_ws_connected = false;
                    if diag.ha_ws_last_error.is_none() {
                        diag.ha_ws_last_error = Some("disconnected".into());
                    }
                }
                warn!("ha ws disconnected; reconnecting in {backoff_secs}s");
            }
            Err(err) => {
                backoff_secs = 10;
                crate::devices::mark_ha_ws_disconnected(&state.config.ha_url);
                {
                    let mut diag = state.diagnostics.write().await;
                    diag.ha_ws_connected = false;
                    diag.ha_ws_last_error = Some(err.to_string());
                }
                warn!("ha ws connect failed ({ws_url}): {err}; retrying in {backoff_secs}s");
            }
        }
        tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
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
