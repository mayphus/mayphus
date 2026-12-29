//! Home Assistant WebSocket subscriber & reconnect loop for the trigger engine.

use super::{ha_ws_url, IncomingEvent, TriggerEngine};
use futures_util::{SinkExt, StreamExt};
use mayphus::node::AppState;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio_tungstenite::{connect_async, tungstenite::Message as TgMessage};
use tracing::{info, warn};

pub fn spawn_ha_ws_loop(
    engine: Arc<TriggerEngine>,
    state: AppState,
    ha_url: String,
    ha_token: String,
) {
    let Some(ws_url) = ha_ws_url(&ha_url) else {
        warn!("invalid MAYPHUS_HA_URL for trigger WebSocket: {ha_url}");
        return;
    };
    let mut shutdown_rx = state.shutdown_rx.clone();
    tokio::spawn(async move {
        let mut backoff_secs = 2u64;
        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            match run_ha_ws_once(&engine, &state, &ws_url, &ha_token, &mut shutdown_rx).await {
                Ok(()) => {
                    engine.set_ha_connected(false);
                    break;
                }
                Err(err) => {
                    engine.set_ha_connected(false);
                    warn!("HA trigger WS disconnected ({err}); retrying in {backoff_secs}s");
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                        _ = shutdown_rx.changed() => {
                            if *shutdown_rx.borrow() {
                                break;
                            }
                        }
                    }
                    backoff_secs = (backoff_secs * 2).min(30);
                }
            }
        }
    });
}

async fn run_ha_ws_once(
    engine: &Arc<TriggerEngine>,
    state: &AppState,
    ws_url: &str,
    ha_token: &str,
    shutdown_rx: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<(), String> {
    let (ws, _) = tokio::time::timeout(Duration::from_secs(10), connect_async(ws_url))
        .await
        .map_err(|_| "connect timeout".to_string())?
        .map_err(|e| format!("connect failed: {e}"))?;
    let (mut tx, mut rx) = ws.split();

    // Expect auth_required -> send auth -> expect auth_ok.
    let auth_frame = json!({ "type": "auth", "access_token": ha_token });
    tx.send(TgMessage::Text(auth_frame.to_string().into()))
        .await
        .map_err(|e| format!("send auth failed: {e}"))?;

    let mut authed = false;
    while let Some(msg) = tokio::time::timeout(Duration::from_secs(10), rx.next())
        .await
        .map_err(|_| "auth timeout".to_string())?
    {
        let msg = msg.map_err(|e| format!("ws error during auth: {e}"))?;
        let TgMessage::Text(txt) = msg else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&txt) else {
            continue;
        };
        match v.get("type").and_then(Value::as_str) {
            Some("auth_ok") => {
                authed = true;
                break;
            }
            Some("auth_invalid") => {
                return Err("HA auth_invalid".into());
            }
            _ => {}
        }
    }
    if !authed {
        return Err("closed before auth_ok".into());
    }

    engine.set_ha_connected(true);
    info!("HA trigger WebSocket connected: {ws_url}");

    let get_states = json!({ "id": 1, "type": "get_states" });
    tx.send(TgMessage::Text(get_states.to_string().into()))
        .await
        .map_err(|e| format!("send get_states failed: {e}"))?;

    let sub = json!({ "id": 2, "type": "subscribe_events", "event_type": "state_changed" });
    tx.send(TgMessage::Text(sub.to_string().into()))
        .await
        .map_err(|e| format!("send subscribe_events failed: {e}"))?;

    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    return Ok(());
                }
            }
            maybe_msg = rx.next() => {
                let Some(msg) = maybe_msg else {
                    return Err("stream closed".into());
                };
                let msg = msg.map_err(|e| format!("ws read error: {e}"))?;
                let TgMessage::Text(txt) = msg else {
                    if matches!(msg, TgMessage::Close(_)) {
                        return Err("server closed".into());
                    }
                    continue;
                };
                let Ok(v) = serde_json::from_str::<Value>(&txt) else { continue };
                match v.get("type").and_then(Value::as_str) {
                    Some("result") if v.get("id").and_then(Value::as_u64) == Some(1) => {
                        if let Some(arr) = v.get("result").and_then(Value::as_array) {
                            let entries: Vec<(String, String)> = arr
                                .iter()
                                .filter_map(|s| {
                                    Some((
                                        s.get("entity_id").and_then(Value::as_str)?.to_string(),
                                        s.get("state").and_then(Value::as_str)?.to_string(),
                                    ))
                                })
                                .collect();
                            let total = engine.seed_states(entries).await;
                            info!("HA trigger state cache seeded ({total} entities)");
                        }
                    }
                    Some("event") => {
                        let Some(data) = v.pointer("/event/data") else { continue };
                        let Some(entity) = data.get("entity_id").and_then(Value::as_str) else { continue };
                        let Some(new_st) = data.pointer("/new_state/state").and_then(Value::as_str) else { continue };
                        let old_st = data
                            .pointer("/old_state/state")
                            .and_then(Value::as_str)
                            .map(String::from);
                        let ev = IncomingEvent {
                            source: "ha".to_string(),
                            entity: entity.to_string(),
                            from: old_st,
                            to: new_st.to_string(),
                            payload: json!({}),
                        };
                        engine.process_event(state, ev).await;
                    }
                    _ => {}
                }
            }
        }
    }
}
