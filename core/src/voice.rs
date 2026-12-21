use crate::gemini::{
    build_gemini_live_setup, propose_scm_evolution, summarize_session_memory, TextLlmConfig,
    DEFAULT_GEMINI_LIVE_WS,
};
use crate::mesh::{broadcast_brain_updated, call_peer_tool};
use crate::node::{is_authorized, reload_brain, scm_ctx, unauthorized_response, ws_msg_to_json, AppState};
use crate::scm::{
    build_voice_instructions_with_context, eval_scm_string_with_prog, eval_scm_tool_with_prog,
    format_local_time, push_scm_to_peer, save_mayphus_scm, scm_rev_hash, ScmTool,
};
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
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{mpsc, RwLock};
use tokio_tungstenite::{connect_async, tungstenite::Message as TgMessage};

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

async fn sync_brain_to_peers(state: &AppState, rev: &str) {
    broadcast_brain_updated(state, rev).await;
    for peer in &state.config.peers {
        let _ = push_scm_to_peer(&state.http, &state.config.data_dir, peer, &state.config.admin_token).await;
    }
}

fn build_tool_card(name: &str, res: &Value) -> Option<Value> {
    #[cfg(feature = "copilot")]
    if name == "copilot_trip" || name == "copilot_status" {
        return Some(crate::copilot::build_nav_card(res));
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
    let title = match temp {
        Some(t) => format!("{location}  {t:.0}°C"),
        None => location.to_string(),
    };
    let body = match feels {
        Some(f) if !cond.is_empty() => format!("{cond} · Feels like {f:.0}°C"),
        _ => cond.to_string(),
    };
    let mut items = Vec::new();
    if let (Some(lo), Some(hi)) = (
        data.pointer("/today/low_c").and_then(|v| v.as_f64()),
        data.pointer("/today/high_c").and_then(|v| v.as_f64()),
    ) {
        let rain = data
            .pointer("/today/rain_prob_pct")
            .and_then(|v| v.as_f64())
            .map(|r| format!(" · Rain {r:.0}%"))
            .unwrap_or_default();
        items.push(format!("Today: {lo:.0}–{hi:.0}°C{rain}"));
    }
    if let (Some(lo), Some(hi)) = (
        data.pointer("/tomorrow/low_c").and_then(|v| v.as_f64()),
        data.pointer("/tomorrow/high_c").and_then(|v| v.as_f64()),
    ) {
        let rain = data
            .pointer("/tomorrow/rain_prob_pct")
            .and_then(|v| v.as_f64())
            .map(|r| format!(" · Rain {r:.0}%"))
            .unwrap_or_default();
        items.push(format!("Tomorrow: {lo:.0}–{hi:.0}°C{rain}"));
    }
    if let (Some(h), Some(w)) = (hum, wind) {
        items.push(format!("Humidity {h:.0}% · Wind {w:.0} km/h"));
    }
    Some(json!({
        "type": "show_card",
        "kind": "weather",
        "title": title,
        "body": body,
        "items": items,
        "ttlSecs": 20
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

fn spawn_display_forward(state: &AppState, tool: &'static str, args: Value) {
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
) -> (Vec<Value>, HashMap<String, String>) {
    let mut decls = vec![
        json!({
            "name": "scm_read",
            "description": "Read the current mayphus.scm source defining rules, memory, prompts, and tools.",
            "parameters": { "type": "OBJECT", "properties": {} }
        }),
        json!({
            "name": "peer_list",
            "description": "List connected Mayphus peer nodes and their capabilities.",
            "parameters": { "type": "OBJECT", "properties": {} }
        }),
        json!({
            "name": "rule_list",
            "description": "List all active declarative automation rules loaded from mayphus.scm.",
            "parameters": { "type": "OBJECT", "properties": {} }
        }),
        json!({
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
        }),
        json!({
            "name": "rule_remove",
            "description": "Remove an automation rule by id from mayphus.scm.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "id": { "type": "STRING", "description": "Rule id to remove" }
                },
                "required": ["id"]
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

    if voice_dev_tools_enabled() {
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

    let ha_configured =
        !state.config.ha_url.trim().is_empty() && !state.config.ha_token.trim().is_empty();

    let mut seen: HashSet<String> = decls
        .iter()
        .filter_map(|d| d.get("name").and_then(|v| v.as_str()).map(String::from))
        .collect();

    // Peer-registered tools (e.g. pi-tv's tv_speak / tv_calm, macbook's mac_*) take precedence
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
        "end_session" => {
            let reason = args
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("user_goodbye");
            json!({ "ok": true, "closing": true, "reason": reason })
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

async fn voice_ws_loop(mut client_ws: WebSocket, state: AppState) {
    let mut started = false;
    while let Some(Ok(msg)) = client_ws.next().await {
        let Message::Text(txt) = msg else { continue };
        let Ok(frame) = serde_json::from_str::<Value>(&txt) else {
            continue;
        };
        if frame.get("type").and_then(|v| v.as_str()) == Some("start") {
            started = true;
            break;
        }
    }
    if !started {
        return;
    }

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
    let gemini_ws = match tokio::time::timeout(Duration::from_secs(15), connect_async(&url)).await {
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

    let (mut g_tx, mut g_rx) = gemini_ws.split();
    let prog = state.brain.read().await.program.clone();
    let store_mems = state.store.list_memories(30).unwrap_or_default();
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
    let legacy_mem = std::fs::read_to_string(state.config.data_dir.join("MEMORY.md")).unwrap_or_default();
    let instructions = build_voice_instructions_with_context(
        &prog,
        &store_mems,
        &recent_msgs,
        &legacy_mem,
        &state.config.node_id,
        &local_time,
    );
    let scm_tools = prog.tools;
    let (tool_decls, tool_owners) = build_live_tools(&state, &scm_tools).await;
    let setup = build_gemini_live_setup(
        &state.config.gemini_live_model,
        &state.config.voice,
        &instructions,
        &tool_decls,
    );
    if g_tx
        .send(TgMessage::Text(setup.to_string().into()))
        .await
        .is_err()
    {
        return;
    }

    let mut setup_ok = false;
    let setup_wait = tokio::time::timeout(Duration::from_secs(15), async {
        while let Some(msg) = g_rx.next().await {
            match msg {
                Ok(TgMessage::Close(frame)) => {
                    let reason = frame.map(|f| f.reason.to_string()).unwrap_or_default();
                    let _ = client_ws
                        .send(Message::Text(
                            json!({
                                "type": "error",
                                "code": "gemini_closed",
                                "message": format!("Gemini closed during setup: {reason}")
                            })
                            .to_string()
                            .into(),
                        ))
                        .await;
                    return;
                }
                Ok(other) => {
                    if let Some(ev) = ws_msg_to_json(&other) {
                        if ev.get("setupComplete").is_some() {
                            setup_ok = true;
                            break;
                        }
                        if let Some(err) = ev.get("error") {
                            let _ = client_ws
                                .send(Message::Text(
                                    json!({
                                        "type": "error",
                                        "code": "gemini_setup_error",
                                        "message": err.to_string()
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                            return;
                        }
                    }
                }
                Err(err) => {
                    let _ = client_ws
                        .send(Message::Text(
                            json!({
                                "type": "error",
                                "code": "gemini_ws_error",
                                "message": err.to_string()
                            })
                            .to_string()
                            .into(),
                        ))
                        .await;
                    return;
                }
            }
        }
    })
    .await;
    if setup_wait.is_err() {
        let _ = client_ws
            .send(Message::Text(
                json!({
                    "type": "error",
                    "code": "gemini_setup_timeout",
                    "message": "Timed out waiting for Gemini Live setupComplete"
                })
                .to_string()
                .into(),
            ))
            .await;
        return;
    }
    if !setup_ok {
        return;
    }

    let _ = client_ws
        .send(Message::Text(
            json!({
                "type": "ready",
                "provider": "gemini",
                "engine": "mayphus",
                "omniModel": state.config.gemini_live_model,
                "voice": state.config.voice,
                "ttsSampleRate": 24000,
                "playbackSpeed": state.config.playback_speed,
                "volume": state.config.volume
            })
            .to_string()
            .into(),
        ))
        .await;
    tracing::info!("voice session ready (tools={})", tool_decls.len());

    let (g_out_tx, mut g_out_rx) = mpsc::unbounded_channel::<String>();
    let g_writer = tokio::spawn(async move {
        while let Some(txt) = g_out_rx.recv().await {
            if g_tx.send(TgMessage::Text(txt.into())).await.is_err() {
                break;
            }
        }
    });

    let (mut c_tx, mut c_rx) = client_ws.split();
    let g_in_tx = g_out_tx.clone();
    let mut to_gemini = tokio::spawn(async move {
        while let Some(Ok(msg)) = c_rx.next().await {
            match msg {
                Message::Binary(pcm) => {
                    let b64 = B64.encode(&pcm);
                    let mut payload = String::with_capacity(b64.len() + 80);
                    payload.push_str(
                        r#"{"realtimeInput":{"audio":{"mimeType":"audio/pcm;rate=16000","data":""#,
                    );
                    payload.push_str(&b64);
                    payload.push_str(r#""}}}"#);
                    if g_in_tx.send(payload).is_err() {
                        break;
                    }
                }
                Message::Text(txt) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                        if v.get("type").and_then(|t| t.as_str()) == Some("stop") {
                            break;
                        }
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    });

    let state_clone = state.clone();
    let g_tool_tx = g_out_tx.clone();
    let session_turns = Arc::new(RwLock::new(Vec::<String>::new()));
    let turns_clone = session_turns.clone();
    let mut from_gemini = tokio::spawn(async move {
        let mut tts_started = false;
        let mut showed_tool_card_this_turn = false;
        let mut user_buf = String::new();
        let mut assistant_buf = String::new();

        while let Some(res) = g_rx.next().await {
            let msg = match res {
                Ok(TgMessage::Close(frame)) => {
                    tracing::warn!("gemini ws closed: {frame:?}");
                    break;
                }
                Ok(m) => m,
                Err(err) => {
                    tracing::warn!("gemini ws error: {err}");
                    break;
                }
            };
            let Some(ev) = ws_msg_to_json(&msg) else {
                continue;
            };

            if let Some(calls) = ev
                .pointer("/toolCall/functionCalls")
                .and_then(|v| v.as_array())
            {
                let mut responses = Vec::new();
                for call in calls {
                    let call_id = call.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    let name = call.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    let args = call.get("args").cloned().unwrap_or_else(|| json!({}));
                    let _ = c_tx
                        .send(Message::Text(
                            json!({ "type": "tool_call", "name": name })
                                .to_string()
                                .into(),
                        ))
                        .await;
                    let res =
                        execute_live_tool(&state_clone, &scm_tools, &tool_owners, name, &args)
                            .await;
                    if res.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                        tracing::info!("voice tool call: {name} -> ok");
                        #[cfg(feature = "copilot")]
                        if name == "copilot_stop" {
                            let _ = c_tx
                                .send(Message::Text(
                                    json!({ "type": "clear_card" }).to_string().into(),
                                ))
                                .await;
                            spawn_display_forward(&state_clone, "tv_clear_card", json!({}));
                        }
                        if let Some(card) = build_tool_card(name, &res) {
                            showed_tool_card_this_turn = true;
                            let _ = c_tx
                                .send(Message::Text(card.to_string().into()))
                                .await;
                            spawn_display_forward(&state_clone, "tv_show_card", card);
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
                    responses.push(json!({
                        "id": call_id,
                        "name": name,
                        "response": res,
                    }));
                }
                if !responses.is_empty() {
                    let _ = g_tool_tx.send(
                        json!({ "toolResponse": { "functionResponses": responses } }).to_string(),
                    );
                }
            }

            let Some(sc) = ev.get("serverContent") else {
                continue;
            };
            if sc.get("interrupted").and_then(|v| v.as_bool()) == Some(true) {
                assistant_buf.clear();
                tts_started = false;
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
                user_buf.push_str(txt);
                if !txt.trim().is_empty() {
                    let _ = c_tx
                        .send(Message::Text(
                            json!({ "type": "transcript_interim", "text": txt })
                                .to_string()
                                .into(),
                        ))
                        .await;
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
                                return;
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
                    let _ = state_clone.store.append_message("general", "user", &u);
                }
                if !a.is_empty() {
                    let _ = state_clone.store.append_message("general", "assistant", &a);
                }
                if !u.is_empty() || !a.is_empty() {
                    tracing::info!("voice turn: user={u:?} assistant={a:?}");
                    turns_clone
                        .write()
                        .await
                        .push(format!("User: {u}\nMayphus: {a}"));
                    if !a.is_empty() && !showed_tool_card_this_turn {
                        spawn_display_forward(
                            &state_clone,
                            "tv_show_card",
                            json!({
                                "kind": "voice",
                                "state": "calm",
                                "title": if u.is_empty() { "Mayphus" } else { &u },
                                "body": a,
                                "ttlSecs": 12
                            }),
                        );
                    }
                }
                showed_tool_card_this_turn = false;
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
            }
        }
    });

    tokio::select! {
        _ = &mut to_gemini => {}
        _ = &mut from_gemini => {}
    }
    to_gemini.abort();
    from_gemini.abort();
    g_writer.abort();

    let _ = state.store.prune_old_messages("general", 2000);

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
            let (mut existing, current_custom, current_rev) = {
                let brain = state_bg.brain.read().await;
                (
                    brain.program.memories.clone(),
                    brain.custom_source.clone(),
                    brain.rev.clone(),
                )
            };
            if let Ok(dynamic) = state_bg.store.list_memories(50) {
                existing.extend(dynamic);
            }
            if let Ok(facts) = summarize_session_memory(
                &state_bg.http,
                llm,
                &transcript,
                &existing,
            )
            .await
            {
                for f in &facts {
                    let _ = state_bg.store.add_memory(f, "voice_synthesis");
                }
                existing.extend(facts);
            }

            if !state_bg.config.self_evolve {
                return;
            }
            match propose_scm_evolution(
                &state_bg.http,
                llm,
                &current_custom,
                &transcript,
                &existing,
            )
            .await
            {
                Ok(Some(candidate)) => {
                    let next_rev = scm_rev_hash(&candidate);
                    if next_rev == current_rev {
                        return;
                    }
                    // Reject suspicious wipes when a substantial custom brain already exists.
                    if current_custom.len() > 80 && candidate.trim().len() < 16 {
                        tracing::warn!("rejected self-evolution: candidate shrank too drastically");
                        return;
                    }
                    // Guard against concurrent edits made while the LLM was running.
                    if state_bg.brain.read().await.rev != current_rev {
                        tracing::warn!("skipped self-evolution: mayphus.scm changed concurrently");
                        return;
                    }
                    match save_mayphus_scm(&state_bg.config.data_dir, &candidate) {
                        Ok(_) => {
                            let rev = reload_brain(&state_bg).await;
                            sync_brain_to_peers(&state_bg, &rev).await;
                            tracing::info!("self-evolved mayphus.scm (rev={rev})");
                        }
                        Err(err) => {
                            tracing::warn!("rejected invalid self-evolved mayphus.scm: {err}");
                        }
                    }
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!("self-evolution pass failed: {err}");
                }
            }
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
    let prefix = format!("(rule {rule_id}");
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    let mut in_str = false;
    let mut esc = false;
    let mut in_comment = false;
    while i < bytes.len() {
        let ch = source[i..].chars().next().unwrap();
        if in_comment {
            out.push(ch);
            if ch == '\n' {
                in_comment = false;
            }
            i += ch.len_utf8();
            continue;
        }
        if in_str {
            out.push(ch);
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_str = false;
            }
            i += ch.len_utf8();
            continue;
        }
        if ch == ';' {
            in_comment = true;
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if ch == '"' {
            in_str = true;
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if source[i..].starts_with(&prefix) {
            let next = source[i + prefix.len()..].chars().next();
            if matches!(next, None | Some(' ' | '\t' | '\n' | '\r' | '(')) {
                let mut depth = 0i32;
                let mut r_str = false;
                let mut r_esc = false;
                let mut r_comment = false;
                let mut j = i;
                while j < bytes.len() {
                    let b = bytes[j];
                    if r_comment {
                        if b == b'\n' {
                            r_comment = false;
                        }
                    } else if r_str {
                        if r_esc {
                            r_esc = false;
                        } else if b == b'\\' {
                            r_esc = true;
                        } else if b == b'"' {
                            r_str = false;
                        }
                    } else if b == b';' {
                        r_comment = true;
                    } else if b == b'"' {
                        r_str = true;
                    } else if b == b'(' {
                        depth += 1;
                    } else if b == b')' {
                        depth -= 1;
                        if depth == 0 {
                            j += 1;
                            while j < bytes.len() && (bytes[j] == b'\r' || bytes[j] == b'\n') {
                                j += 1;
                            }
                            break;
                        }
                    }
                    j += 1;
                }
                i = j;
                continue;
            }
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn upsert_rule_in_scm(source: &str, rule_id: &str, rule_sexp: &str) -> String {
    let cleaned = remove_rule_from_scm(source, rule_id);
    let trimmed = cleaned.trim_end();
    if trimmed.is_empty() {
        format!("{rule_sexp}\n")
    } else {
        format!("{trimmed}\n\n{rule_sexp}\n")
    }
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
        assert_eq!(card["title"], "Hangzhou, China  3°C");
        assert_eq!(card["body"], "Overcast · Feels like 1°C");
        assert_eq!(card["items"].as_array().unwrap().len(), 3);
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
}
