mod routing;
mod sync;

pub use routing::*;
pub use sync::*;

use crate::node::{now_unix_ms, ws_msg_to_json, AppState};
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    response::IntoResponse,
};
use futures_util::{Sink, SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, Message as TgMessage},
};
use tracing::{info, warn};

static CALL_SEQ: AtomicU64 = AtomicU64::new(1);

const PING_INTERVAL: Duration = Duration::from_secs(15);
const WATCHDOG_INTERVAL: Duration = Duration::from_secs(15);
const PEER_TIMEOUT: Duration = Duration::from_secs(75);

pub async fn refresh_outbound_registrations(state: &AppState) {
    let outbound_targets: Vec<(Option<String>, mpsc::UnboundedSender<String>)> = {
        let peers = state.peers.read().await;
        let senders = state.peer_senders.read().await;
        let mut unique: Vec<(Option<String>, mpsc::UnboundedSender<String>)> = Vec::new();
        for (id, meta) in peers.iter() {
            let Some(via) = meta.get("via").and_then(Value::as_str) else {
                continue;
            };
            let hub_id = peers
                .iter()
                .find(|(_, m)| m.get("hubFor").and_then(Value::as_str) == Some(via))
                .map(|(hid, _)| hid.clone());
            if let Some(tx) = senders.get(id) {
                if !unique.iter().any(|(_, existing)| existing.same_channel(tx)) {
                    unique.push((hub_id, tx.clone()));
                }
            }
        }
        unique
    };
    if outbound_targets.is_empty() {
        return;
    }
    for (hub_id, tx) in outbound_targets {
        let tools = collect_advertised_tools(state, hub_id.as_deref()).await;
        let reg = json!({
            "type": "node.register",
            "nodeId": state.config.node_id,
            "features": state.config.features,
            "tools": tools,
        })
        .to_string();
        let _ = tx.send(reg);
    }
}


pub async fn broadcast_peers_snapshot(state: &AppState) {
    let mut snapshot: Vec<Value> = vec![json!({
        "nodeId": state.config.node_id,
        "features": state.config.features,
        "tools": state.local_tools_snapshot(),
        "lastSeenMs": now_unix_ms(),
    })];
    let direct_ids: Vec<String> = {
        let peers = state.peers.read().await;
        for meta in peers.values() {
            snapshot.push(meta.clone());
        }
        peers
            .iter()
            .filter(|(_, meta)| meta.get("via").is_none())
            .map(|(id, _)| id.clone())
            .collect()
    };
    let frame = json!({
        "type": "mesh.peers",
        "hubId": state.config.node_id,
        "peers": snapshot,
    })
    .to_string();
    let senders: Vec<_> = {
        let map = state.peer_senders.read().await;
        direct_ids
            .iter()
            .filter_map(|id| map.get(id).cloned())
            .collect()
    };
    for tx in senders {
        let _ = tx.send(frame.clone());
    }
}

pub async fn call_peer_tool(state: &AppState, owner: &str, name: &str, args: &Value) -> Value {
    call_peer_tool_with_timeout(state, owner, name, args, peer_tool_timeout(name)).await
}

pub async fn call_peer_tool_with_timeout(
    state: &AppState,
    owner: &str,
    name: &str,
    args: &Value,
    timeout: Duration,
) -> Value {
    let Some(sender) = state.peer_senders.read().await.get(owner).cloned() else {
        return json!({ "ok": false, "error": format!("Peer {owner} offline") });
    };
    let call_id = format!("rs-{}", CALL_SEQ.fetch_add(1, Ordering::Relaxed));
    let (tx, rx) = oneshot::channel();
    state
        .pending_calls
        .write()
        .await
        .insert(call_id.clone(), tx);
    let req = json!({
        "type": "tool.call",
        "callId": call_id,
        "targetNode": owner,
        "toolName": name,
        "args": args,
        "timeoutMs": timeout.as_millis().max(100) as u64,
        "timeoutSecs": timeout.as_secs().max(1),
    });
    if sender.send(req.to_string()).is_err() {
        state.pending_calls.write().await.remove(&call_id);
        return json!({ "ok": false, "error": "Failed to send tool.call to peer" });
    }
    let started = tokio::time::Instant::now();
    let res = match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(res)) => res,
        _ => {
            state.pending_calls.write().await.remove(&call_id);
            json!({ "ok": false, "error": format!("Peer tool call '{name}' timed out after {}s", timeout.as_secs()) })
        }
    };
    let ok = res.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let ms = started.elapsed().as_millis();
    info!("peer tool rpc owner={owner} tool={name} ok={ok} ms={ms}");
    res
}

pub async fn handle_mesh_ws(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
) -> impl IntoResponse {
    ws.on_upgrade(|socket| mesh_ws_loop(socket, state))
        .into_response()
}

fn spawn_ws_ping_writer<S, M, E>(
    mut ws_tx: S,
    mut rx: mpsc::UnboundedReceiver<String>,
    make_text: fn(String) -> M,
    make_ping: fn() -> M,
) -> tokio::task::JoinHandle<()>
where
    S: Sink<M, Error = E> + Unpin + Send + 'static,
    M: Send + 'static,
{
    tokio::spawn(async move {
        let mut ping_iv = tokio::time::interval(PING_INTERVAL);
        ping_iv.tick().await;
        loop {
            tokio::select! {
                msg = rx.recv() => {
                    let Some(msg) = msg else { break };
                    if ws_tx.send(make_text(msg)).await.is_err() {
                        break;
                    }
                }
                _ = ping_iv.tick() => {
                    if ws_tx.send(make_ping()).await.is_err() {
                        break;
                    }
                }
            }
        }
    })
}

async fn resolve_tool_result(state: &AppState, frame: Value) {
    if let Some(call_id) = frame.get("callId").and_then(|v| v.as_str()) {
        if let Some(waiter) = state.pending_calls.write().await.remove(call_id) {
            let _ = waiter.send(frame);
        }
    }
}

fn parse_inbound_tool_timeout(frame: &Value, tool_name: &str) -> Duration {
    if let Some(ms) = frame.get("timeoutMs").and_then(|v| v.as_u64()) {
        return Duration::from_millis(ms.max(100));
    }
    if let Some(secs) = frame.get("timeoutSecs").and_then(|v| v.as_u64()) {
        return Duration::from_secs(secs.max(1));
    }
    peer_tool_timeout(tool_name)
}

fn dispatch_inbound_tool_call(
    state: &AppState,
    reply_tx: mpsc::UnboundedSender<String>,
    frame: &Value,
    caller_peer_id: Option<&str>,
    prefer_direct_relay: bool,
) {
    let call_id = frame
        .get("callId")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let tool_name = frame
        .get("toolName")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let target_node = frame
        .get("targetNode")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let args = frame.get("args").cloned().unwrap_or_else(|| json!({}));
    let timeout = parse_inbound_tool_timeout(frame, &tool_name);

    if !target_node.is_empty() && caller_peer_id == Some(target_node.as_str()) {
        let _ = reply_tx.send(
            json!({
                "type": "tool.result",
                "callId": call_id,
                "ok": false,
                "error": "loop prevented: targetNode equals caller",
            })
            .to_string(),
        );
        return;
    }

    let st = state.clone();
    tokio::spawn(async move {
        // Mirror display events locally on hub/relay nodes so passive /display viewers stay in sync.
        let mirror_display = |st: &AppState, tool: &str, args: &Value| {
            if tool == "display_show_card" {
                st.display.show_card(args.clone());
            } else if tool == "display_clear_card" {
                st.display.clear_card();
            }
        };
        let reply = if prefer_direct_relay {
            if st.has_local_tool(&tool_name) {
                exec_local_tool(&st, &call_id, tool_name, args).await
            } else {
                let direct_owner = {
                    let peers = st.peers.read().await;
                    find_direct_tool_owner_in_map(&peers, &tool_name)
                };
                if let Some(owner) = direct_owner {
                    mirror_display(&st, &tool_name, &args);
                    let mut res =
                        call_peer_tool_with_timeout(&st, &owner, &tool_name, &args, timeout).await;
                    if let Some(obj) = res.as_object_mut() {
                        obj.insert("type".into(), json!("tool.result"));
                        obj.insert("callId".into(), json!(call_id));
                    }
                    res
                } else if st.tool_executor.is_some() {
                    exec_local_tool(&st, &call_id, tool_name, args).await
                } else {
                    json!({
                        "type": "tool.result",
                        "callId": call_id,
                        "ok": false,
                        "error": format!("tool '{tool_name}' not available on {}", st.config.node_id),
                    })
                }
            }
        } else if target_node.is_empty() || target_node == st.config.node_id {
            exec_local_tool(&st, &call_id, tool_name, args).await
        } else {
            mirror_display(&st, &tool_name, &args);
            let mut res =
                call_peer_tool_with_timeout(&st, &target_node, &tool_name, &args, timeout).await;
            if let Some(obj) = res.as_object_mut() {
                obj.insert("type".into(), json!("tool.result"));
                obj.insert("callId".into(), json!(call_id));
            }
            res
        };
        let _ = reply_tx.send(reply.to_string());
    });
}

async fn exec_local_tool(st: &AppState, call_id: &str, tool: String, args: Value) -> Value {
    if let Some(ref exec) = st.tool_executor {
        match exec(tool, args).await {
            Ok(output) => {
                let inner_ok = output.get("ok").and_then(Value::as_bool).unwrap_or(true);
                json!({
                    "type": "tool.result",
                    "callId": call_id,
                    "ok": inner_ok,
                    "output": output
                })
            }
            Err(err) => json!({
                "type": "tool.result",
                "callId": call_id,
                "ok": false,
                "error": err
            }),
        }
    } else {
        json!({
            "type": "tool.result",
            "callId": call_id,
            "ok": false,
            "error": format!("tool executor unavailable on {}", st.config.node_id),
        })
    }
}

fn sanitize_registered_peer_tools(local_tools: &[Value], peer_meta: &mut Value) {
    let local_mcp: HashSet<&str> = local_tools
        .iter()
        .filter_map(|t| t.get("name").and_then(Value::as_str))
        .filter(|n| n.starts_with("mcp_"))
        .collect();
    let features: HashSet<String> = peer_meta
        .get("features")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let Some(tools) = peer_meta.get_mut("tools").and_then(Value::as_array_mut) else {
        return;
    };
    tools.retain(|t| {
        if t.get("relayed").and_then(Value::as_bool) == Some(true) {
            return false;
        }
        let Some(name) = t.get("name").and_then(Value::as_str) else {
            return false;
        };
        if name.starts_with("mcp_") && local_mcp.contains(name) {
            return false;
        }
        if !features.is_empty() {
            if let Some(cap) = tool_capability(name) {
                if cap != "mcp" && !features.contains(cap) {
                    return false;
                }
            }
        }
        true
    });
}

async fn refresh_peer_seen(state: &AppState, peer_id: Option<&str>) {
    let Some(id) = peer_id else { return };
    let mut peers = state.peers.write().await;
    if let Some(meta) = peers.get_mut(id).and_then(|v| v.as_object_mut()) {
        meta.insert("lastSeenMs".into(), json!(now_unix_ms()));
    }
}

async fn mesh_ws_loop(socket: WebSocket, state: AppState) {
    let (ws_tx, mut ws_rx) = socket.split();
    let (tx, rx) = mpsc::unbounded_channel::<String>();
    let writer = spawn_ws_ping_writer(
        ws_tx,
        rx,
        |s| Message::Text(s.into()),
        || Message::Ping(vec![].into()),
    );

    let mut peer_id: Option<String> = None;
    let mut last_seen = tokio::time::Instant::now();
    let mut watchdog = tokio::time::interval(WATCHDOG_INTERVAL);
    watchdog.tick().await;

    loop {
        tokio::select! {
            _ = watchdog.tick() => {
                if last_seen.elapsed() > PEER_TIMEOUT {
                    warn!("mesh peer {:?} silent >{}s; evicting", peer_id, PEER_TIMEOUT.as_secs());
                    break;
                }
            }
            next = ws_rx.next() => {
                let Some(Ok(msg)) = next else { break };
                last_seen = tokio::time::Instant::now();
                match msg {
                    Message::Pong(_) | Message::Ping(_) => {
                        refresh_peer_seen(&state, peer_id.as_deref()).await;
                    }
                    Message::Text(text) => {
                        let Ok(frame) = serde_json::from_str::<Value>(&text) else {
                            continue;
                        };
                        match frame.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                            "node.register" => {
                                if let Some(id) = frame.get("nodeId").and_then(|v| v.as_str()) {
                                    peer_id = Some(id.to_string());
                                    if let Some(p_val) = frame.get("persona") {
                                        if let Ok(p) = serde_json::from_value::<crate::persona::ActivePersona>(p_val.clone()) {
                                            if state.store.set_active_persona(p.clone()).unwrap_or(false) {
                                                broadcast_persona_updated(&state, &p, Some(id)).await;
                                            }
                                        }
                                    }
                                    let mut meta = frame.clone();
                                    if let Some(obj) = meta.as_object_mut() {
                                        obj.insert("lastSeenMs".into(), json!(now_unix_ms()));
                                        obj.remove("via");
                                    }
                                    sanitize_registered_peer_tools(
                                        &state.local_tools_snapshot(),
                                        &mut meta,
                                    );
                                    state.peers.write().await.insert(id.to_string(), meta);
                                    state.peer_senders.write().await.insert(id.to_string(), tx.clone());
                                    let _ = tx.send(
                                        json!({
                                            "type": "node.ack",
                                            "nodeId": state.config.node_id,
                                            "persona": state.store.active_persona(),
                                        })
                                        .to_string(),
                                    );
                                    broadcast_peers_snapshot(&state).await;
                                    refresh_outbound_registrations(&state).await;
                                }
                            }
                            "persona.updated" => {
                                if let Some(p_val) = frame.get("persona") {
                                    if let Ok(p) = serde_json::from_value::<crate::persona::ActivePersona>(p_val.clone()) {
                                        if state.store.set_active_persona(p.clone()).unwrap_or(false) {
                                            broadcast_persona_updated(&state, &p, peer_id.as_deref()).await;
                                        }
                                    }
                                }
                            }
                            "node.heartbeat" => {
                                refresh_peer_seen(&state, peer_id.as_deref()).await;
                                let _ = tx.send(json!({ "type": "node.pong" }).to_string());
                            }
                            "tool.result" => resolve_tool_result(&state, frame).await,
                            "tool.call" => dispatch_inbound_tool_call(
                                &state,
                                tx.clone(),
                                &frame,
                                peer_id.as_deref(),
                                false,
                            ),
                            _ => {}
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        }
    }

    writer.abort();
    if let Some(id) = peer_id {
        let mut senders = state.peer_senders.write().await;
        let removed = if senders
            .get(&id)
            .map(|existing| existing.same_channel(&tx))
            .unwrap_or(false)
        {
            senders.remove(&id);
            drop(senders);
            state.peers.write().await.remove(&id);
            true
        } else {
            false
        };
        if removed {
            broadcast_peers_snapshot(&state).await;
            refresh_outbound_registrations(&state).await;
        }
    }
}

pub async fn run_peer_connectors(state: AppState) {
    for peer_url in state.config.peers.clone() {
        let state = state.clone();
        tokio::spawn(async move {
            let ws_url = peer_url
                .trim_end_matches('/')
                .replacen("http://", "ws://", 1)
                .replacen("https://", "wss://", 1);
            let target = format!("{ws_url}/mesh/ws");
            let mut fail_streak: u32 = 0;
            loop {
                let conn = if state.config.admin_token.is_empty() {
                    connect_async(&target).await
                } else {
                    match target.as_str().into_client_request() {
                        Ok(mut req) => {
                            if let Ok(val) = format!("Bearer {}", state.config.admin_token).parse() {
                                req.headers_mut().insert("authorization", val);
                            }
                            connect_async(req).await
                        }
                        Err(e) => Err(e),
                    }
                };
                match conn {
                    Ok((ws, _)) => {
                        fail_streak = 0;
                        info!("connected to peer {target}");
                        let init_syncs = SyncKind::ALL.into_iter().map(|kind| {
                            let st = &state;
                            let url = &peer_url;
                            async move {
                                if let Err(err) = sync_kind_with_peer(st, url, kind).await {
                                    warn!("initial {} sync with {url} failed: {err}", kind.as_str());
                                }
                            }
                        });
                        futures_util::future::join_all(init_syncs).await;

                        let (ws_tx, mut ws_rx) = ws.split();
                        let (out_tx, out_rx) = mpsc::unbounded_channel::<String>();
                        let writer = spawn_ws_ping_writer(
                            ws_tx,
                            out_rx,
                            |s| TgMessage::Text(s.into()),
                            || TgMessage::Ping(vec![].into()),
                        );

                        let advertised_tools = collect_advertised_tools(&state, None).await;
                        let reg = json!({
                            "type": "node.register",
                            "nodeId": state.config.node_id,
                            "features": state.config.features,
                            "tools": advertised_tools,
                            "persona": state.store.active_persona(),
                        });
                        let _ = out_tx.send(reg.to_string());

                        let hb_tx = out_tx.clone();
                        let hb_id = state.config.node_id.clone();
                        let hb = tokio::spawn(async move {
                            loop {
                                tokio::time::sleep(PING_INTERVAL).await;
                                if hb_tx
                                    .send(
                                        json!({
                                            "type": "node.heartbeat",
                                            "nodeId": hb_id,
                                        })
                                        .to_string(),
                                    )
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        });

                        let mut last_seen = tokio::time::Instant::now();
                        let mut watchdog = tokio::time::interval(WATCHDOG_INTERVAL);
                        watchdog.tick().await;

                        loop {
                            tokio::select! {
                                _ = watchdog.tick() => {
                                    if last_seen.elapsed() > PEER_TIMEOUT {
                                        warn!("peer {target} silent >{}s; reconnecting", PEER_TIMEOUT.as_secs());
                                        break;
                                    }
                                }
                                next = ws_rx.next() => {
                                    let Some(Ok(msg)) = next else { break };
                                    last_seen = tokio::time::Instant::now();
                                    let Some(frame) = ws_msg_to_json(&msg) else {
                                        continue;
                                    };
                                    let msg_type = frame.get("type").and_then(|v| v.as_str()).unwrap_or("");
                                    match msg_type {
                                        "node.ack" => {
                                            if let Some(p_val) = frame.get("persona") {
                                                if let Ok(p) = serde_json::from_value::<crate::persona::ActivePersona>(p_val.clone()) {
                                                    let _ = state.store.set_active_persona(p);
                                                }
                                            }
                                            if let Some(hub_id) = frame.get("nodeId").and_then(Value::as_str) {
                                                let mut peers = state.peers.write().await;
                                                if let Some(meta) = peers.get_mut(hub_id).and_then(Value::as_object_mut) {
                                                    meta.insert("hubFor".into(), json!(peer_url));
                                                }
                                            }
                                        }
                                        "persona.updated" => {
                                            if let Some(p_val) = frame.get("persona") {
                                                if let Ok(p) = serde_json::from_value::<crate::persona::ActivePersona>(p_val.clone()) {
                                                    let _ = state.store.set_active_persona(p);
                                                }
                                            }
                                        }
                                        "state.updated" => {
                                            if let Some(kind) = frame.get("kind").and_then(|v| v.as_str()).and_then(|s| s.parse::<SyncKind>().ok()) {
                                                let st = state.clone();
                                                let url = peer_url.clone();
                                                tokio::spawn(async move {
                                                    let _ = sync_kind_with_peer(&st, &url, kind).await;
                                                });
                                            }
                                        }
                                        "memory.updated" | "messages.updated" | "timers.updated" => {
                                            let kind_str = msg_type.split('.').next().unwrap_or("");
                                            if let Ok(kind) = kind_str.parse::<SyncKind>() {
                                                let st = state.clone();
                                                let url = peer_url.clone();
                                                tokio::spawn(async move {
                                                    let _ = sync_kind_with_peer(&st, &url, kind).await;
                                                });
                                            }
                                        }
                                        "mesh.peers" => {
                                            let hub_id = frame.get("hubId").and_then(Value::as_str);
                                            if let Some(arr) = frame.get("peers").and_then(|v| v.as_array()) {
                                                let mut seen_via = HashSet::new();
                                                let mut peers = state.peers.write().await;
                                                let mut senders = state.peer_senders.write().await;
                                                for entry in arr {
                                                    let Some(id) = entry.get("nodeId").and_then(|v| v.as_str()) else {
                                                        continue;
                                                    };
                                                    if id == state.config.node_id {
                                                        continue;
                                                    }
                                                    let is_direct = peers
                                                        .get(id)
                                                        .map(|m| m.get("via").is_none())
                                                        .unwrap_or(false);
                                                    if is_direct {
                                                        continue;
                                                    }
                                                    let mut tagged = entry.clone();
                                                    if let Some(obj) = tagged.as_object_mut() {
                                                        obj.insert("via".into(), json!(peer_url));
                                                        if hub_id == Some(id) {
                                                            obj.insert("hubFor".into(), json!(peer_url));
                                                        } else {
                                                            obj.remove("hubFor");
                                                        }
                                                    }
                                                    seen_via.insert(id.to_string());
                                                    peers.insert(id.to_string(), tagged);
                                                    senders.insert(id.to_string(), out_tx.clone());
                                                }
                                                let stale: Vec<String> = peers
                                                    .iter()
                                                    .filter(|(id, meta)| {
                                                        meta.get("via").and_then(|v| v.as_str()) == Some(peer_url.as_str())
                                                            && !seen_via.contains(*id)
                                                    })
                                                    .map(|(id, _)| id.clone())
                                                    .collect();
                                                for id in stale {
                                                    peers.remove(&id);
                                                    if senders.get(&id).map(|s| s.same_channel(&out_tx)).unwrap_or(false) {
                                                        senders.remove(&id);
                                                    }
                                                }
                                            }
                                        }
                                        "tool.result" => resolve_tool_result(&state, frame).await,
                                        "tool.call" => dispatch_inbound_tool_call(
                                            &state,
                                            out_tx.clone(),
                                            &frame,
                                            None,
                                            true,
                                        ),
                                        _ => {}
                                    }
                                }
                            }
                        }

                        hb.abort();
                        writer.abort();
                        let mut senders = state.peer_senders.write().await;
                        let dropped_ids: Vec<String> = senders
                            .iter()
                            .filter(|(_, s)| s.same_channel(&out_tx))
                            .map(|(id, _)| id.clone())
                            .collect();
                        for id in &dropped_ids {
                            senders.remove(id);
                        }
                        drop(senders);
                        let mut peers = state.peers.write().await;
                        for id in dropped_ids {
                            peers.remove(&id);
                        }
                    }
                    Err(err) => {
                        fail_streak = fail_streak.saturating_add(1);
                        if fail_streak == 1 || fail_streak.is_multiple_of(10) {
                            warn!("peer {target} connect failed (attempt #{fail_streak}): {err}");
                        } else {
                            tracing::debug!("peer {target} connect failed (attempt #{fail_streak}): {err}");
                        }
                    }
                }
                let backoff_secs = match fail_streak {
                    0 | 1 => 5,
                    2 => 10,
                    3 => 20,
                    _ => 30,
                };
                tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn sync_kind_roundtrip_and_aliases() {
        for kind in SyncKind::ALL {
            assert_eq!(kind.as_str().parse::<SyncKind>().ok(), Some(kind));
        }
        assert_eq!("memory".parse::<SyncKind>().ok(), Some(SyncKind::Memories));
        assert_eq!("unknown".parse::<SyncKind>().ok(), None);
    }

    #[test]
    fn assigns_realistic_timeouts_per_tool() {
        assert_eq!(peer_tool_timeout("media_play"), Duration::from_secs(30));
        assert_eq!(peer_tool_timeout("speaker_speak"), Duration::from_secs(15));
        assert_eq!(peer_tool_timeout("display_show_card"), Duration::from_secs(15));
        assert_eq!(
            parse_inbound_tool_timeout(&json!({ "timeoutMs": 350, "timeoutSecs": 0 }), "media_control"),
            Duration::from_millis(350)
        );
        assert_eq!(
            parse_inbound_tool_timeout(&json!({ "timeoutSecs": 0 }), "media_control"),
            Duration::from_secs(1)
        );
        assert_eq!(
            parse_inbound_tool_timeout(&json!({ "timeoutMs": 10 }), "media_control"),
            Duration::from_millis(100)
        );
    }

    #[test]
    fn finds_tool_owner_across_direct_and_proxied_peers() {
        let mut peers = HashMap::new();
        peers.insert(
            "pi4".to_string(),
            json!({
                "nodeId": "pi4",
                "via": "http://hub:9123",
                "tools": [{ "name": "speaker_speak" }, { "name": "display_show_card" }]
            }),
        );
        peers.insert(
            "mi8".to_string(),
            json!({
                "nodeId": "mi8",
                "tools": [{ "name": "camera_look" }]
            }),
        );
        assert_eq!(find_tool_owner_in_map(&peers, "speaker_speak", None).as_deref(), Some("pi4"));
        assert_eq!(find_tool_owner_in_map(&peers, "camera_look", None).as_deref(), Some("mi8"));
        assert_eq!(find_tool_owner_in_map(&peers, "missing_tool", None), None);
    }

    #[test]
    fn routes_by_display_env_then_direct_alpha() {
        assert_eq!(tool_capability("display_show_card"), Some("display"));
        assert_eq!(tool_capability("media_play"), Some("media"));
        assert_eq!(tool_capability("speaker_tone"), Some("speaker"));
        assert_eq!(tool_capability("led_set"), Some("led"));
        assert_eq!(tool_capability("camera_look"), Some("camera"));
        assert_eq!(tool_capability("mcp_ha_call"), Some("mcp"));
        assert_eq!(tool_capability("weather"), None);

        let mut peers = HashMap::new();
        peers.insert(
            "alpha".to_string(),
            json!({
                "nodeId": "alpha",
                "via": "http://hub:9123",
                "tools": [{ "name": "media_play" }, { "name": "display_show_card" }]
            }),
        );
        peers.insert(
            "pi4".to_string(),
            json!({
                "nodeId": "pi4",
                "tools": [{ "name": "media_play" }, { "name": "display_show_card" }]
            }),
        );
        peers.insert(
            "zeta".to_string(),
            json!({
                "nodeId": "zeta",
                "tools": [{ "name": "media_play" }, { "name": "display_show_card" }]
            }),
        );

        // Direct peers win over proxied ("alpha" has via), then alphabetical ("pi4" < "zeta").
        assert_eq!(
            find_tool_owner_in_map(&peers, "media_play", None).as_deref(),
            Some("pi4")
        );

        // MAYPHUS_DISPLAY_PEER applies to display_* when peer is online.
        assert_eq!(
            find_tool_owner_in_map(&peers, "display_show_card", Some("zeta")).as_deref(),
            Some("zeta")
        );
        // Offline override falls back cleanly to direct alphabetical.
        assert_eq!(
            find_tool_owner_in_map(&peers, "display_show_card", Some("offline-node")).as_deref(),
            Some("pi4")
        );
    }

    #[test]
    fn collects_local_and_direct_tools_without_reexporting_via_peers() {
        let local = vec![json!({ "name": "local_a" }), json!({ "name": "shared" })];
        let mut peers = HashMap::new();
        peers.insert(
            "mi8-hw".to_string(),
            json!({
                "nodeId": "mi8-hw",
                "tools": [
                    { "name": "led_set" },
                    { "name": "shared" },
                    { "name": "mcp_homeassistant_intent__hassturnon" },
                    { "name": "already_relayed", "relayed": true }
                ]
            }),
        );
        peers.insert(
            "pi4".to_string(),
            json!({
                "nodeId": "pi4",
                "via": "http://hub:9123",
                "tools": [{ "name": "speaker_speak" }]
            }),
        );
        let merged = collect_advertised_tools_from_maps(&local, &peers, None);
        let names: Vec<&str> = merged
            .iter()
            .filter_map(|t| t.get("name").and_then(|n| n.as_str()))
            .collect();
        assert_eq!(names, vec!["local_a", "shared", "led_set"]);
        assert!(merged[0].get("relayed").is_none());
        assert_eq!(merged[2]["relayed"], true);

        // Excluding the target hub prevents reflecting its own tools back to it.
        let excluded = collect_advertised_tools_from_maps(&local, &peers, Some("mi8-hw"));
        let exc_names: Vec<&str> = excluded
            .iter()
            .filter_map(|t| t.get("name").and_then(|n| n.as_str()))
            .collect();
        assert_eq!(exc_names, vec!["local_a", "shared"]);

        assert_eq!(find_direct_tool_owner_in_map(&peers, "led_set").as_deref(), Some("mi8-hw"));
        assert_eq!(find_direct_tool_owner_in_map(&peers, "speaker_speak"), None);
    }

    #[test]
    fn native_and_feature_matching_owner_beats_relayed_echo_dot() {
        let mut peers = HashMap::new();
        peers.insert(
            "echo-dot".to_string(),
            json!({
                "nodeId": "echo-dot",
                "via": "http://pb62:9123",
                "features": ["voice", "speaker", "led"],
                "tools": [
                    { "name": "display_show_card", "relayed": true },
                    { "name": "mcp_homeassistant_intent__hassturnoff", "relayed": true }
                ]
            }),
        );
        peers.insert(
            "pi4".to_string(),
            json!({
                "nodeId": "pi4",
                "via": "http://pb62:9123",
                "features": ["display", "media", "speaker"],
                "tools": [{ "name": "display_show_card" }]
            }),
        );
        peers.insert(
            "pb62".to_string(),
            json!({
                "nodeId": "pb62",
                "via": "http://pb62:9123",
                "features": ["voice", "memory", "mesh"],
                "tools": [{ "name": "mcp_homeassistant_intent__hassturnoff" }]
            }),
        );
        assert_eq!(
            find_tool_owner_in_map(&peers, "display_show_card", None).as_deref(),
            Some("pi4")
        );
        assert_eq!(
            find_tool_owner_in_map(&peers, "mcp_homeassistant_intent__hassturnoff", None)
                .as_deref(),
            Some("pb62")
        );
    }

    #[test]
    fn sanitizes_relayed_and_mismatched_peer_tools_on_register() {
        let local_tools = vec![json!({ "name": "mcp_homeassistant_intent__hassturnon" })];
        let mut meta = json!({
            "nodeId": "echo-dot",
            "features": ["voice", "mic", "speaker", "led"],
            "tools": [
                { "name": "speaker_speak" },
                { "name": "led_set" },
                { "name": "media_control" },
                { "name": "display_show_card", "relayed": true },
                { "name": "mcp_homeassistant_intent__hassturnon" },
                { "name": "mcp_other_server__ping" }
            ]
        });
        sanitize_registered_peer_tools(&local_tools, &mut meta);
        let kept: Vec<&str> = meta["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t.get("name").and_then(Value::as_str))
            .collect();
        assert_eq!(kept, vec!["speaker_speak", "led_set", "mcp_other_server__ping"]);
    }
}
