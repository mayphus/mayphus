use crate::node::{is_authorized, now_unix_ms, unauthorized_response, ws_msg_to_json, AppState};
use crate::scm::{sync_scm_with_peer_merged, CompiledBrain};
use crate::store::{EpisodeRecord, MemoryRecord, MessageSyncRecord, TimerRecord};
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    http::HeaderMap,
    response::IntoResponse,
};
use futures_util::{SinkExt, StreamExt};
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

const PING_INTERVAL: Duration = Duration::from_secs(25);
const WATCHDOG_INTERVAL: Duration = Duration::from_secs(15);
const PEER_TIMEOUT: Duration = Duration::from_secs(75);

pub fn peer_tool_timeout(tool_name: &str) -> Duration {
    match tool_name {
        "shell_exec" => Duration::from_secs(185),
        "browser_open" | "browser_snapshot" | "browser_act" | "browser_close" => {
            Duration::from_secs(45)
        }
        "file_read" | "file_write" | "tv_play" => Duration::from_secs(30),
        _ => Duration::from_secs(15),
    }
}

pub async fn find_tool_owner(state: &AppState, tool_name: &str) -> Option<String> {
    let peers = state.peers.read().await;
    find_tool_owner_in_map(&peers, tool_name)
}

fn find_tool_owner_in_map(
    peers: &std::collections::HashMap<String, Value>,
    tool_name: &str,
) -> Option<String> {
    let mut matches: Vec<&str> = peers
        .iter()
        .filter(|(_, meta)| {
            meta.get("tools")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .any(|t| t.get("name").and_then(|n| n.as_str()) == Some(tool_name))
                })
                .unwrap_or(false)
        })
        .map(|(id, _)| id.as_str())
        .collect();
    matches.sort();
    matches.first().map(|s| (*s).to_string())
}

fn find_direct_tool_owner_in_map(
    peers: &std::collections::HashMap<String, Value>,
    tool_name: &str,
) -> Option<String> {
    let mut matches: Vec<&str> = peers
        .iter()
        .filter(|(_, meta)| {
            meta.get("via").is_none()
                && meta
                    .get("tools")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .any(|t| t.get("name").and_then(|n| n.as_str()) == Some(tool_name))
                    })
                    .unwrap_or(false)
        })
        .map(|(id, _)| id.as_str())
        .collect();
    matches.sort();
    matches.first().map(|s| (*s).to_string())
}

fn collect_advertised_tools_from_maps(
    local_tools: &[Value],
    peers: &std::collections::HashMap<String, Value>,
) -> Vec<Value> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for t in local_tools {
        if let Some(name) = t.get("name").and_then(|v| v.as_str()) {
            if seen.insert(name.to_string()) {
                out.push(t.clone());
            }
        }
    }
    let mut ids: Vec<&str> = peers
        .iter()
        .filter(|(_, meta)| meta.get("via").is_none())
        .map(|(id, _)| id.as_str())
        .collect();
    ids.sort();
    for id in ids {
        if let Some(tools) = peers.get(id).and_then(|m| m.get("tools")).and_then(|v| v.as_array()) {
            for t in tools {
                if let Some(name) = t.get("name").and_then(|v| v.as_str()) {
                    if seen.insert(name.to_string()) {
                        out.push(t.clone());
                    }
                }
            }
        }
    }
    out
}

async fn collect_advertised_tools(state: &AppState) -> Vec<Value> {
    let peers = state.peers.read().await;
    collect_advertised_tools_from_maps(&state.local_tools, &peers)
}

async fn refresh_outbound_registrations(state: &AppState) {
    let outbound_senders: Vec<mpsc::UnboundedSender<String>> = {
        let peers = state.peers.read().await;
        let senders = state.peer_senders.read().await;
        let mut unique: Vec<mpsc::UnboundedSender<String>> = Vec::new();
        for (id, meta) in peers.iter() {
            if meta.get("via").is_none() {
                continue;
            }
            if let Some(tx) = senders.get(id) {
                if !unique.iter().any(|existing| existing.same_channel(tx)) {
                    unique.push(tx.clone());
                }
            }
        }
        unique
    };
    if outbound_senders.is_empty() {
        return;
    }
    let tools = collect_advertised_tools(state).await;
    let brain_rev = state.brain.read().await.rev.clone();
    let reg = json!({
        "type": "node.register",
        "nodeId": state.config.node_id,
        "features": state.config.features,
        "tools": tools,
        "brainRev": brain_rev,
    })
    .to_string();
    for tx in outbound_senders {
        let _ = tx.send(reg.clone());
    }
}

pub async fn broadcast_brain_updated(state: &AppState, rev: &str) {
    let frame = json!({ "type": "brain.updated", "rev": rev }).to_string();
    let senders: Vec<_> = state.peer_senders.read().await.values().cloned().collect();
    for tx in senders {
        let _ = tx.send(frame.clone());
    }
}

pub async fn broadcast_memory_updated(state: &AppState) {
    let frame = json!({ "type": "memory.updated", "from": state.config.node_id }).to_string();
    let senders: Vec<_> = state.peer_senders.read().await.values().cloned().collect();
    for tx in senders {
        let _ = tx.send(frame.clone());
    }
}

pub async fn sync_memories_with_peer(state: &AppState, peer_url: &str) -> Result<usize, String> {
    let base = peer_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Ok(0);
    }
    let local_records = state.store.list_memory_records_for_sync(0, 500).unwrap_or_default();
    let mut req = state
        .http
        .post(format!("{base}/api/memory/sync"))
        .timeout(Duration::from_secs(3))
        .json(&json!({ "records": local_records, "sinceMs": 0 }));
    let tok = state.config.admin_token.trim();
    if !tok.is_empty() {
        req = req.bearer_auth(tok);
    }
    let res = req.send().await.map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("peer /api/memory/sync HTTP {}", res.status()));
    }
    let body: Value = res.json().await.map_err(|e| e.to_string())?;
    let Some(arr) = body.get("records") else {
        return Ok(0);
    };
    let remote_records: Vec<MemoryRecord> =
        serde_json::from_value(arr.clone()).unwrap_or_default();
    state.store.merge_memories(&remote_records)
}

pub async fn broadcast_and_sync_memories(state: AppState) {
    broadcast_memory_updated(&state).await;
    for peer_url in state.config.peers.clone() {
        if let Err(err) = sync_memories_with_peer(&state, &peer_url).await {
            warn!("memory sync with {peer_url} failed: {err}");
        }
    }
}

pub async fn broadcast_messages_updated(state: &AppState) {
    let frame = json!({ "type": "messages.updated", "from": state.config.node_id }).to_string();
    let senders: Vec<_> = state.peer_senders.read().await.values().cloned().collect();
    for tx in senders {
        let _ = tx.send(frame.clone());
    }
}

pub async fn broadcast_timers_updated(state: &AppState) {
    let frame = json!({ "type": "timers.updated", "from": state.config.node_id }).to_string();
    let senders: Vec<_> = state.peer_senders.read().await.values().cloned().collect();
    for tx in senders {
        let _ = tx.send(frame.clone());
    }
}

pub async fn sync_timers_with_peer(state: &AppState, peer_url: &str) -> Result<usize, String> {
    let base = peer_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Ok(0);
    }
    let local_records = state.store.list_timers_for_sync(0, 500).unwrap_or_default();
    let mut req = state
        .http
        .post(format!("{base}/api/timers/sync"))
        .timeout(Duration::from_secs(3))
        .json(&json!({ "records": local_records, "sinceMs": 0 }));
    let tok = state.config.admin_token.trim();
    if !tok.is_empty() {
        req = req.bearer_auth(tok);
    }
    let res = req.send().await.map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("peer /api/timers/sync HTTP {}", res.status()));
    }
    let body: Value = res.json().await.map_err(|e| e.to_string())?;
    let Some(arr) = body.get("records") else {
        return Ok(0);
    };
    let remote_records: Vec<TimerRecord> =
        serde_json::from_value(arr.clone()).unwrap_or_default();
    state.store.merge_timers(&remote_records)
}

pub async fn broadcast_and_sync_timers(state: AppState) {
    broadcast_timers_updated(&state).await;
    for peer_url in state.config.peers.clone() {
        if let Err(err) = sync_timers_with_peer(&state, &peer_url).await {
            warn!("timer sync with {peer_url} failed: {err}");
        }
    }
}

pub async fn broadcast_episodes_updated(state: &AppState) {
    let frame = json!({ "type": "episodes.updated", "from": state.config.node_id }).to_string();
    let senders: Vec<_> = state.peer_senders.read().await.values().cloned().collect();
    for tx in senders {
        let _ = tx.send(frame.clone());
    }
}

pub async fn sync_messages_with_peer(state: &AppState, peer_url: &str) -> Result<usize, String> {
    let base = peer_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Ok(0);
    }
    let max_age_ms = 4 * 3_600_000i64;
    let limit = 20usize;
    let local_records = state
        .store
        .list_recent_message_records("general", max_age_ms, limit)
        .unwrap_or_default();
    let mut req = state
        .http
        .post(format!("{base}/api/messages/sync"))
        .timeout(Duration::from_secs(3))
        .json(&json!({
            "records": local_records,
            "threadId": "general",
            "maxAgeMs": max_age_ms,
            "limit": limit,
        }));
    let tok = state.config.admin_token.trim();
    if !tok.is_empty() {
        req = req.bearer_auth(tok);
    }
    let res = req.send().await.map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("peer /api/messages/sync HTTP {}", res.status()));
    }
    let body: Value = res.json().await.map_err(|e| e.to_string())?;
    let Some(arr) = body.get("records") else {
        return Ok(0);
    };
    let remote_records: Vec<MessageSyncRecord> =
        serde_json::from_value(arr.clone()).unwrap_or_default();
    state.store.merge_messages(&remote_records)
}

pub async fn broadcast_and_sync_messages(state: AppState) {
    broadcast_messages_updated(&state).await;
    for peer_url in state.config.peers.clone() {
        if let Err(err) = sync_messages_with_peer(&state, &peer_url).await {
            warn!("message sync with {peer_url} failed: {err}");
        }
    }
}

pub async fn sync_episodes_with_peer(
    state: &AppState,
    peer_url: &str,
    pull: bool,
) -> Result<usize, String> {
    let base = peer_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Ok(0);
    }
    let since_ms = now_unix_ms().saturating_sub(2 * 86_400_000);
    let mut local_records = state.store.list_episodes(since_ms, 100).unwrap_or_default();
    if !state.config.self_evolve {
        local_records.retain(|ep| ep.node_id == state.config.node_id);
    }
    let mut req = state
        .http
        .post(format!("{base}/api/episodes/sync"))
        .timeout(Duration::from_secs(3))
        .json(&json!({
            "records": local_records,
            "sinceMs": since_ms,
            "pull": pull,
            "limit": 100,
        }));
    let tok = state.config.admin_token.trim();
    if !tok.is_empty() {
        req = req.bearer_auth(tok);
    }
    let res = req.send().await.map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("peer /api/episodes/sync HTTP {}", res.status()));
    }
    if !pull {
        return Ok(0);
    }
    let body: Value = res.json().await.map_err(|e| e.to_string())?;
    let Some(arr) = body.get("records") else {
        return Ok(0);
    };
    let remote_records: Vec<EpisodeRecord> =
        serde_json::from_value(arr.clone()).unwrap_or_default();
    state.store.merge_episodes(&remote_records)
}

pub async fn broadcast_and_sync_episodes(state: AppState) {
    broadcast_episodes_updated(&state).await;
    for peer_url in state.config.peers.clone() {
        if let Err(err) = sync_episodes_with_peer(&state, &peer_url, state.config.self_evolve).await
        {
            warn!("episode sync with {peer_url} failed: {err}");
        }
    }
}

pub async fn broadcast_peers_snapshot(state: &AppState) {
    let brain_rev = state.brain.read().await.rev.clone();
    let mut snapshot: Vec<Value> = vec![json!({
        "nodeId": state.config.node_id,
        "features": state.config.features,
        "tools": *state.local_tools,
        "brainRev": brain_rev,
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
        "timeoutSecs": timeout.as_secs(),
    });
    if sender.send(req.to_string()).is_err() {
        state.pending_calls.write().await.remove(&call_id);
        return json!({ "ok": false, "error": "Failed to send tool.call to peer" });
    }
    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(res)) => res,
        _ => {
            state.pending_calls.write().await.remove(&call_id);
            json!({ "ok": false, "error": format!("Peer tool call '{name}' timed out after {}s", timeout.as_secs()) })
        }
    }
}

pub async fn handle_mesh_ws(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    ws.on_upgrade(|socket| mesh_ws_loop(socket, state))
        .into_response()
}

async fn refresh_peer_seen(state: &AppState, peer_id: Option<&str>, brain_rev: Option<&str>) {
    let Some(id) = peer_id else { return };
    let mut peers = state.peers.write().await;
    if let Some(meta) = peers.get_mut(id).and_then(|v| v.as_object_mut()) {
        meta.insert("lastSeenMs".into(), json!(now_unix_ms()));
        if let Some(rev) = brain_rev.filter(|s| !s.is_empty()) {
            meta.insert("brainRev".into(), json!(rev));
        }
    }
}

async fn mesh_ws_loop(socket: WebSocket, state: AppState) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        let mut ping_iv = tokio::time::interval(PING_INTERVAL);
        ping_iv.tick().await;
        loop {
            tokio::select! {
                msg = rx.recv() => {
                    let Some(msg) = msg else { break };
                    if ws_tx.send(Message::Text(msg.into())).await.is_err() {
                        break;
                    }
                }
                _ = ping_iv.tick() => {
                    if ws_tx.send(Message::Ping(vec![].into())).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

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
                        refresh_peer_seen(&state, peer_id.as_deref(), None).await;
                    }
                    Message::Text(text) => {
                        let Ok(frame) = serde_json::from_str::<Value>(&text) else {
                            continue;
                        };
                        match frame.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                            "node.register" => {
                                if let Some(id) = frame.get("nodeId").and_then(|v| v.as_str()) {
                                    peer_id = Some(id.to_string());
                                    let mut meta = frame.clone();
                                    if let Some(obj) = meta.as_object_mut() {
                                        obj.insert("lastSeenMs".into(), json!(now_unix_ms()));
                                        obj.remove("via");
                                    }
                                    state
                                        .peers
                                        .write()
                                        .await
                                        .insert(id.to_string(), meta);
                                    state
                                        .peer_senders
                                        .write()
                                        .await
                                        .insert(id.to_string(), tx.clone());
                                    let _ = tx.send(
                                        json!({
                                            "type": "node.ack",
                                            "nodeId": state.config.node_id,
                                        })
                                        .to_string(),
                                    );
                                    broadcast_peers_snapshot(&state).await;
                                    refresh_outbound_registrations(&state).await;
                                }
                            }
                            "node.heartbeat" => {
                                let rev = frame.get("brainRev").and_then(|v| v.as_str());
                                refresh_peer_seen(&state, peer_id.as_deref(), rev).await;
                                let _ = tx.send(json!({ "type": "node.pong" }).to_string());
                            }
                            "tool.result" => {
                                if let Some(call_id) = frame.get("callId").and_then(|v| v.as_str()) {
                                    if let Some(waiter) =
                                        state.pending_calls.write().await.remove(call_id)
                                    {
                                        let _ = waiter.send(frame);
                                    }
                                }
                            }
                            "tool.call" => {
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
                                let args = frame
                                    .get("args")
                                    .cloned()
                                    .unwrap_or_else(|| json!({}));
                                let timeout = frame
                                    .get("timeoutSecs")
                                    .and_then(|v| v.as_u64())
                                    .map(Duration::from_secs)
                                    .unwrap_or_else(|| peer_tool_timeout(&tool_name));

                                if !target_node.is_empty()
                                    && peer_id.as_deref() == Some(target_node.as_str())
                                {
                                    let _ = tx.send(
                                        json!({
                                            "type": "tool.result",
                                            "callId": call_id,
                                            "ok": false,
                                            "error": "loop prevented: targetNode equals caller",
                                        })
                                        .to_string(),
                                    );
                                    continue;
                                }

                                let state_bg = state.clone();
                                let reply_tx = tx.clone();
                                tokio::spawn(async move {
                                    let reply = if target_node.is_empty()
                                        || target_node == state_bg.config.node_id
                                    {
                                        if let Some(ref exec) = state_bg.tool_executor {
                                            match exec(tool_name, args).await {
                                                Ok(output) => json!({
                                                    "type": "tool.result",
                                                    "callId": call_id,
                                                    "ok": true,
                                                    "output": output
                                                }),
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
                                                "error": format!("tool executor unavailable on {}", state_bg.config.node_id),
                                            })
                                        }
                                    } else {
                                        let mut res = call_peer_tool_with_timeout(
                                            &state_bg,
                                            &target_node,
                                            &tool_name,
                                            &args,
                                            timeout,
                                        )
                                        .await;
                                        if let Some(obj) = res.as_object_mut() {
                                            obj.insert("type".into(), json!("tool.result"));
                                            obj.insert("callId".into(), json!(call_id));
                                        }
                                        res
                                    };
                                    let _ = reply_tx.send(reply.to_string());
                                });
                            }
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
                        info!("connected to peer {target}");
                        if let Ok(Some(_rev)) = sync_scm_with_peer_merged(
                            &state.http,
                            &state.config.data_dir,
                            &state.store,
                            &peer_url,
                            &state.config.admin_token,
                        )
                        .await
                        {
                            *state.brain.write().await = CompiledBrain::load(&state.config.data_dir);
                        }
                        if let Err(err) = sync_memories_with_peer(&state, &peer_url).await {
                            warn!("initial memory sync with {peer_url} failed: {err}");
                        }
                        if let Err(err) = sync_messages_with_peer(&state, &peer_url).await {
                            warn!("initial message sync with {peer_url} failed: {err}");
                        }
                        if let Err(err) = sync_timers_with_peer(&state, &peer_url).await {
                            warn!("initial timer sync with {peer_url} failed: {err}");
                        }
                        if let Err(err) =
                            sync_episodes_with_peer(&state, &peer_url, state.config.self_evolve)
                                .await
                        {
                            warn!("initial episode sync with {peer_url} failed: {err}");
                        }
                        let (mut ws_tx, mut ws_rx) = ws.split();
                        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
                        let writer = tokio::spawn(async move {
                            let mut ping_iv = tokio::time::interval(PING_INTERVAL);
                            ping_iv.tick().await;
                            loop {
                                tokio::select! {
                                    txt = out_rx.recv() => {
                                        let Some(txt) = txt else { break };
                                        if ws_tx.send(TgMessage::Text(txt.into())).await.is_err() {
                                            break;
                                        }
                                    }
                                    _ = ping_iv.tick() => {
                                        if ws_tx.send(TgMessage::Ping(vec![].into())).await.is_err() {
                                            break;
                                        }
                                    }
                                }
                            }
                        });

                        let brain_rev = state.brain.read().await.rev.clone();
                        let advertised_tools = collect_advertised_tools(&state).await;
                        let reg = json!({
                            "type": "node.register",
                            "nodeId": state.config.node_id,
                            "features": state.config.features,
                            "tools": advertised_tools,
                            "brainRev": brain_rev,
                        });
                        let _ = out_tx.send(reg.to_string());

                        let hb_tx = out_tx.clone();
                        let hb_id = state.config.node_id.clone();
                        let hb_brain = state.brain.clone();
                        let hb = tokio::spawn(async move {
                            loop {
                                tokio::time::sleep(PING_INTERVAL).await;
                                let rev = hb_brain.read().await.rev.clone();
                                if hb_tx
                                    .send(
                                        json!({
                                            "type": "node.heartbeat",
                                            "nodeId": hb_id,
                                            "brainRev": rev,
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
                                    match frame.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                                        "brain.updated" => {
                                            let remote_rev = frame
                                                .get("rev")
                                                .and_then(|v| v.as_str())
                                                .unwrap_or("");
                                            let local_rev = state.brain.read().await.rev.clone();
                                            if !remote_rev.is_empty() && remote_rev != local_rev {
                                                if let Ok(Some(_)) = sync_scm_with_peer_merged(
                                                    &state.http,
                                                    &state.config.data_dir,
                                                    &state.store,
                                                    &peer_url,
                                                    &state.config.admin_token,
                                                )
                                                .await
                                                {
                                                    *state.brain.write().await =
                                                        CompiledBrain::load(&state.config.data_dir);
                                                    info!("hot-reloaded mayphus.scm from peer (rev={remote_rev})");
                                                }
                                            }
                                        }
                                        "memory.updated" => {
                                            let st = state.clone();
                                            let url = peer_url.clone();
                                            tokio::spawn(async move {
                                                let _ = sync_memories_with_peer(&st, &url).await;
                                            });
                                        }
                                        "messages.updated" => {
                                            let st = state.clone();
                                            let url = peer_url.clone();
                                            tokio::spawn(async move {
                                                let _ = sync_messages_with_peer(&st, &url).await;
                                            });
                                        }
                                        "timers.updated" => {
                                            let st = state.clone();
                                            let url = peer_url.clone();
                                            tokio::spawn(async move {
                                                let _ = sync_timers_with_peer(&st, &url).await;
                                            });
                                        }
                                        "episodes.updated" => {
                                            if state.config.self_evolve {
                                                let st = state.clone();
                                                let url = peer_url.clone();
                                                tokio::spawn(async move {
                                                    let _ = sync_episodes_with_peer(&st, &url, true)
                                                        .await;
                                                });
                                            }
                                        }
                                        "mesh.peers" => {
                                            if let Some(arr) =
                                                frame.get("peers").and_then(|v| v.as_array())
                                            {
                                                let mut seen_via = HashSet::new();
                                                let mut peers = state.peers.write().await;
                                                let mut senders = state.peer_senders.write().await;
                                                for entry in arr {
                                                    let Some(id) = entry
                                                        .get("nodeId")
                                                        .and_then(|v| v.as_str())
                                                    else {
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
                                                    }
                                                    seen_via.insert(id.to_string());
                                                    peers.insert(id.to_string(), tagged);
                                                    senders.insert(id.to_string(), out_tx.clone());
                                                }
                                                let stale: Vec<String> = peers
                                                    .iter()
                                                    .filter(|(id, meta)| {
                                                        meta.get("via").and_then(|v| v.as_str())
                                                            == Some(peer_url.as_str())
                                                            && !seen_via.contains(*id)
                                                    })
                                                    .map(|(id, _)| id.clone())
                                                    .collect();
                                                for id in stale {
                                                    peers.remove(&id);
                                                    if senders
                                                        .get(&id)
                                                        .map(|s| s.same_channel(&out_tx))
                                                        .unwrap_or(false)
                                                    {
                                                        senders.remove(&id);
                                                    }
                                                }
                                            }
                                        }
                                        "tool.result" => {
                                            if let Some(call_id) =
                                                frame.get("callId").and_then(|v| v.as_str())
                                            {
                                                if let Some(waiter) =
                                                    state.pending_calls.write().await.remove(call_id)
                                                {
                                                    let _ = waiter.send(frame);
                                                }
                                            }
                                        }
                                        "tool.call" => {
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
                                            let args = frame
                                                .get("args")
                                                .cloned()
                                                .unwrap_or_else(|| json!({}));
                                            let timeout = frame
                                                .get("timeoutSecs")
                                                .and_then(|v| v.as_u64())
                                                .map(Duration::from_secs)
                                                .unwrap_or_else(|| peer_tool_timeout(&tool_name));
                                            let has_local = state
                                                .local_tools
                                                .iter()
                                                .any(|t| t.get("name").and_then(|n| n.as_str()) == Some(tool_name.as_str()));
                                            if has_local {
                                                if let Some(ref handler) = state.tool_executor {
                                                    let handler = handler.clone();
                                                    let reply_tx = out_tx.clone();
                                                    tokio::spawn(async move {
                                                        let res = handler(tool_name, args).await;
                                                        let reply = match res {
                                                            Ok(output) => json!({ "type": "tool.result", "callId": call_id, "ok": true, "output": output }),
                                                            Err(err) => json!({ "type": "tool.result", "callId": call_id, "ok": false, "error": err }),
                                                        };
                                                        let _ = reply_tx.send(reply.to_string());
                                                    });
                                                }
                                            } else {
                                                let st_relay = state.clone();
                                                let reply_tx = out_tx.clone();
                                                tokio::spawn(async move {
                                                    let direct_owner = {
                                                        let peers = st_relay.peers.read().await;
                                                        find_direct_tool_owner_in_map(&peers, &tool_name)
                                                    };
                                                    let reply = if let Some(owner) = direct_owner {
                                                        let mut res = call_peer_tool_with_timeout(
                                                            &st_relay,
                                                            &owner,
                                                            &tool_name,
                                                            &args,
                                                            timeout,
                                                        )
                                                        .await;
                                                        if let Some(obj) = res.as_object_mut() {
                                                            obj.insert("type".into(), json!("tool.result"));
                                                            obj.insert("callId".into(), json!(call_id));
                                                        }
                                                        res
                                                    } else if let Some(ref handler) = st_relay.tool_executor {
                                                        match handler(tool_name, args).await {
                                                            Ok(output) => json!({ "type": "tool.result", "callId": call_id, "ok": true, "output": output }),
                                                            Err(err) => json!({ "type": "tool.result", "callId": call_id, "ok": false, "error": err }),
                                                        }
                                                    } else {
                                                        json!({
                                                            "type": "tool.result",
                                                            "callId": call_id,
                                                            "ok": false,
                                                            "error": format!("tool '{tool_name}' not available on {}", st_relay.config.node_id),
                                                        })
                                                    };
                                                    let _ = reply_tx.send(reply.to_string());
                                                });
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }

                        hb.abort();
                        writer.abort();
                        // Remove all proxied peers tied to this hub channel.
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
                        warn!("peer {target} connect failed: {err}");
                    }
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assigns_realistic_timeouts_per_tool() {
        assert_eq!(peer_tool_timeout("shell_exec"), Duration::from_secs(185));
        assert_eq!(peer_tool_timeout("browser_open"), Duration::from_secs(45));
        assert_eq!(peer_tool_timeout("browser_act"), Duration::from_secs(45));
        assert_eq!(peer_tool_timeout("file_read"), Duration::from_secs(30));
        assert_eq!(peer_tool_timeout("file_write"), Duration::from_secs(30));
        assert_eq!(peer_tool_timeout("tv_speak"), Duration::from_secs(15));
    }

    #[test]
    fn finds_tool_owner_across_direct_and_proxied_peers() {
        let mut peers = std::collections::HashMap::new();
        peers.insert(
            "pi-tv".to_string(),
            json!({
                "nodeId": "pi-tv",
                "via": "http://hub:9123",
                "tools": [{ "name": "tv_speak" }, { "name": "tv_show_card" }]
            }),
        );
        peers.insert(
            "macbook".to_string(),
            json!({
                "nodeId": "macbook",
                "tools": [{ "name": "shell_exec" }]
            }),
        );
        assert_eq!(find_tool_owner_in_map(&peers, "tv_speak").as_deref(), Some("pi-tv"));
        assert_eq!(find_tool_owner_in_map(&peers, "shell_exec").as_deref(), Some("macbook"));
        assert_eq!(find_tool_owner_in_map(&peers, "missing_tool"), None);
    }

    #[test]
    fn collects_local_and_direct_tools_without_reexporting_via_peers() {
        let local = vec![json!({ "name": "local_a" }), json!({ "name": "shared" })];
        let mut peers = std::collections::HashMap::new();
        peers.insert(
            "mi8-hw".to_string(),
            json!({
                "nodeId": "mi8-hw",
                "tools": [{ "name": "mi8_led" }, { "name": "shared" }]
            }),
        );
        peers.insert(
            "pi-tv".to_string(),
            json!({
                "nodeId": "pi-tv",
                "via": "http://hub:9123",
                "tools": [{ "name": "tv_speak" }]
            }),
        );
        let merged = collect_advertised_tools_from_maps(&local, &peers);
        let names: Vec<&str> = merged
            .iter()
            .filter_map(|t| t.get("name").and_then(|n| n.as_str()))
            .collect();
        assert_eq!(names, vec!["local_a", "shared", "mi8_led"]);
        assert_eq!(find_direct_tool_owner_in_map(&peers, "mi8_led").as_deref(), Some("mi8-hw"));
        assert_eq!(find_direct_tool_owner_in_map(&peers, "tv_speak"), None);
    }
}
