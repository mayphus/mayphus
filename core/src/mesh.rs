use crate::node::{now_unix_ms, ws_msg_to_json, AppState};
use crate::profile::{save_profile_patch, ProfilePatch};
use crate::store::{MemoryRecord, MessageSyncRecord, TimerRecord};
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
    collections::{HashMap, HashSet},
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncKind {
    Memories,
    Timers,
    Messages,
}

impl SyncKind {
    pub const ALL: [SyncKind; 3] = [
        SyncKind::Memories,
        SyncKind::Messages,
        SyncKind::Timers,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            SyncKind::Memories => "memories",
            SyncKind::Timers => "timers",
            SyncKind::Messages => "messages",
        }
    }
}

impl std::str::FromStr for SyncKind {
    type Err = ();

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "memories" | "memory" => Ok(SyncKind::Memories),
            "timers" | "timer" => Ok(SyncKind::Timers),
            "messages" | "message" => Ok(SyncKind::Messages),
            _ => Err(()),
        }
    }
}

pub fn peer_tool_timeout(tool_name: &str) -> Duration {
    match tool_name {
        "shell_exec" => Duration::from_secs(185),
        "file_read" | "file_write" | "media_play" => Duration::from_secs(30),
        _ => Duration::from_secs(15),
    }
}

pub fn tool_capability(tool_name: &str) -> Option<&'static str> {
    if tool_name.starts_with("display_") {
        Some("display")
    } else if tool_name.starts_with("media_") {
        Some("media")
    } else if tool_name.starts_with("speaker_") {
        Some("speaker")
    } else if tool_name.starts_with("led_") {
        Some("led")
    } else if matches!(tool_name, "shell_exec" | "file_read" | "file_write") {
        Some("shell")
    } else if tool_name.starts_with("camera_") {
        Some("camera")
    } else if tool_name.starts_with("mcp_") {
        Some("mcp")
    } else {
        None
    }
}

pub async fn find_tool_owner(state: &AppState, tool_name: &str) -> Option<String> {
    let preferred = state.profile.read().await.preferred_peers.clone();
    let display_env = std::env::var("MAYPHUS_DISPLAY_PEER").ok();
    let peers = state.peers.read().await;
    find_tool_owner_in_map(&peers, tool_name, &preferred, display_env.as_deref())
}

pub(crate) fn find_tool_owner_in_map(
    peers: &HashMap<String, Value>,
    tool_name: &str,
    preferred_peers: &std::collections::BTreeMap<String, String>,
    display_peer_env: Option<&str>,
) -> Option<String> {
    let cap = tool_capability(tool_name);
    let mut matches: Vec<(&str, bool, bool, bool)> = peers
        .iter()
        .filter_map(|(id, meta)| {
            let tool = meta
                .get("tools")
                .and_then(|v| v.as_array())?
                .iter()
                .find(|t| t.get("name").and_then(|n| n.as_str()) == Some(tool_name))?;
            let is_relayed = tool
                .get("relayed")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let lacks_feature = match cap {
                Some(c) if c != "mcp" => meta
                    .get("features")
                    .and_then(Value::as_array)
                    .filter(|arr| !arr.is_empty())
                    .map(|arr| !arr.iter().any(|f| f.as_str() == Some(c)))
                    .unwrap_or(false),
                _ => false,
            };
            let is_direct = meta.get("via").is_none();
            Some((id.as_str(), is_relayed, lacks_feature, is_direct))
        })
        .collect();
    if matches.is_empty() {
        return None;
    }

    let preferred_candidates = [
        preferred_peers.get(tool_name).map(String::as_str),
        cap.and_then(|c| preferred_peers.get(c).map(String::as_str)),
        if cap == Some("display") {
            display_peer_env
        } else {
            None
        },
    ];
    for pref in preferred_candidates.into_iter().flatten() {
        let pref = pref.trim();
        if !pref.is_empty() && matches.iter().any(|(id, _, _, _)| *id == pref) {
            return Some(pref.to_string());
        }
    }

    // Native owners always beat relayed copies; matching features beat non-matching;
    // then direct peers beat proxied peers, breaking remaining ties alphabetically.
    matches.sort_by_key(|(id, is_relayed, lacks_feature, is_direct)| {
        (*is_relayed, *lacks_feature, !*is_direct, *id)
    });
    matches.first().map(|(id, _, _, _)| (*id).to_string())
}

fn find_direct_tool_owner_in_map(
    peers: &HashMap<String, Value>,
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
    peers: &HashMap<String, Value>,
    exclude_peer_id: Option<&str>,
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
        .filter(|(id, meta)| meta.get("via").is_none() && exclude_peer_id != Some(id.as_str()))
        .map(|(id, _)| id.as_str())
        .collect();
    ids.sort();
    for id in ids {
        if let Some(tools) = peers
            .get(id)
            .and_then(|m| m.get("tools"))
            .and_then(|v| v.as_array())
        {
            for t in tools {
                let Some(name) = t.get("name").and_then(|v| v.as_str()) else {
                    continue;
                };
                // MCP tools belong strictly to the node hosting that MCP server.
                if name.starts_with("mcp_") {
                    continue;
                }
                // Never re-relay already-relayed tools to prevent bidirectional reflection.
                if t.get("relayed").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                if seen.insert(name.to_string()) {
                    let mut relayed = t.clone();
                    if let Some(obj) = relayed.as_object_mut() {
                        obj.insert("relayed".into(), json!(true));
                    }
                    out.push(relayed);
                }
            }
        }
    }
    out
}

async fn collect_advertised_tools(state: &AppState, exclude_peer_id: Option<&str>) -> Vec<Value> {
    let local = state.local_tools_snapshot();
    let peers = state.peers.read().await;
    collect_advertised_tools_from_maps(&local, &peers, exclude_peer_id)
}

pub(crate) async fn refresh_outbound_registrations(state: &AppState) {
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
    let profile_rev = state.profile.read().await.rev();
    for (hub_id, tx) in outbound_targets {
        let tools = collect_advertised_tools(state, hub_id.as_deref()).await;
        let reg = json!({
            "type": "node.register",
            "nodeId": state.config.node_id,
            "features": state.config.features,
            "tools": tools,
            "profileRev": profile_rev,
        })
        .to_string();
        let _ = tx.send(reg);
    }
}

async fn broadcast_frame(state: &AppState, frame: String) {
    let senders: Vec<_> = state.peer_senders.read().await.values().cloned().collect();
    for tx in senders {
        let _ = tx.send(frame.clone());
    }
}

pub async fn broadcast_profile_updated(state: &AppState, rev: &str) {
    let frame = json!({ "type": "profile.updated", "rev": rev }).to_string();
    broadcast_frame(state, frame).await;
}

pub async fn sync_profile_to_peers(state: &AppState, rev: &str) {
    broadcast_profile_updated(state, rev).await;
    let patch_path = crate::profile::profile_path(&state.config.data_dir);
    let Ok(raw) = std::fs::read_to_string(&patch_path) else {
        return;
    };
    let Ok(body) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    let futs = state.config.peers.iter().map(|peer| {
        let url = format!("{}/api/profile", peer.trim().trim_end_matches('/'));
        let mut req = state.http.post(&url).timeout(Duration::from_secs(3)).json(&body);
        let tok = state.config.admin_token.trim();
        if !tok.is_empty() {
            req = req.bearer_auth(tok);
        }
        async move {
            let _ = req.send().await;
        }
    });
    futures_util::future::join_all(futs).await;
}

pub async fn broadcast_state_updated(state: &AppState, kind: SyncKind) {
    let frame = json!({
        "type": "state.updated",
        "kind": kind.as_str(),
        "from": state.config.node_id
    })
    .to_string();
    broadcast_frame(state, frame).await;
}

pub async fn sync_kind_with_peer(
    state: &AppState,
    peer_url: &str,
    kind: SyncKind,
) -> Result<usize, String> {
    let base = peer_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Ok(0);
    }
    let payload = match kind {
        SyncKind::Memories => {
            let records = state
                .store
                .list_memory_records_for_sync(0, 500)
                .unwrap_or_default();
            json!({ "records": records, "sinceMs": 0 })
        }
        SyncKind::Timers => {
            let records = state
                .store
                .list_timers_for_sync(0, 500)
                .unwrap_or_default();
            json!({ "records": records, "sinceMs": 0 })
        }
        SyncKind::Messages => {
            let max_age_ms = 4 * 3_600_000i64;
            let limit = 20usize;
            let records = state
                .store
                .list_recent_message_records("general", max_age_ms, limit)
                .unwrap_or_default();
            json!({
                "records": records,
                "threadId": "general",
                "maxAgeMs": max_age_ms,
                "limit": limit,
            })
        }
    };

    let url = format!("{base}/api/sync/{}", kind.as_str());
    let mut req = state
        .http
        .post(&url)
        .timeout(Duration::from_secs(3))
        .json(&payload);
    let tok = state.config.admin_token.trim();
    if !tok.is_empty() {
        req = req.bearer_auth(tok);
    }
    let res = req.send().await.map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("peer /api/sync/{} HTTP {}", kind.as_str(), res.status()));
    }
    let body: Value = res.json().await.map_err(|e| e.to_string())?;
    let Some(arr) = body.get("records") else {
        return Ok(0);
    };
    match kind {
        SyncKind::Memories => {
            let records: Vec<MemoryRecord> =
                serde_json::from_value(arr.clone()).unwrap_or_default();
            state.store.merge_memories(&records)
        }
        SyncKind::Timers => {
            let records: Vec<TimerRecord> =
                serde_json::from_value(arr.clone()).unwrap_or_default();
            state.store.merge_timers(&records)
        }
        SyncKind::Messages => {
            let records: Vec<MessageSyncRecord> =
                serde_json::from_value(arr.clone()).unwrap_or_default();
            state.store.merge_messages(&records)
        }
    }
}

pub async fn broadcast_and_sync(state: AppState, kind: SyncKind) {
    broadcast_state_updated(&state, kind).await;
    let futs = state.config.peers.iter().map(|peer_url| {
        let state = &state;
        async move {
            if let Err(err) = sync_kind_with_peer(state, peer_url, kind).await {
                warn!("{} sync with {peer_url} failed: {err}", kind.as_str());
            }
        }
    });
    futures_util::future::join_all(futs).await;
}

pub async fn broadcast_peers_snapshot(state: &AppState) {
    let profile_rev = state.profile.read().await.rev();
    let mut snapshot: Vec<Value> = vec![json!({
        "nodeId": state.config.node_id,
        "features": state.config.features,
        "tools": state.local_tools_snapshot(),
        "profileRev": profile_rev,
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
    let timeout = frame
        .get("timeoutSecs")
        .and_then(|v| v.as_u64())
        .map(Duration::from_secs)
        .unwrap_or_else(|| peer_tool_timeout(&tool_name));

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
            "error": format!("tool executor unavailable on {}", st.config.node_id),
        })
    }
}

async fn refresh_peer_seen(state: &AppState, peer_id: Option<&str>, profile_rev: Option<&str>) {
    let Some(id) = peer_id else { return };
    let mut peers = state.peers.write().await;
    if let Some(meta) = peers.get_mut(id).and_then(|v| v.as_object_mut()) {
        meta.insert("lastSeenMs".into(), json!(now_unix_ms()));
        if let Some(rev) = profile_rev.filter(|s| !s.is_empty()) {
            meta.insert("profileRev".into(), json!(rev));
        }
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
                                    state.peers.write().await.insert(id.to_string(), meta);
                                    state.peer_senders.write().await.insert(id.to_string(), tx.clone());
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
                                let rev = frame.get("profileRev").and_then(|v| v.as_str());
                                refresh_peer_seen(&state, peer_id.as_deref(), rev).await;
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

async fn sync_profile_from_peer_if_needed(state: &AppState, peer_url: &str) {
    let url = format!("{}/api/profile", peer_url.trim().trim_end_matches('/'));
    let mut req = state.http.get(&url).timeout(Duration::from_secs(3));
    let tok = state.config.admin_token.trim();
    if !tok.is_empty() {
        req = req.bearer_auth(tok);
    }
    let Ok(res) = req.send().await else { return };
    if !res.status().is_success() {
        return;
    }
    let Ok(body) = res.json::<Value>().await else { return };
    let Some(remote_patch) = body.get("patch").cloned() else { return };
    let Ok(patch) = serde_json::from_value::<ProfilePatch>(remote_patch) else { return };
    if let Ok(updated) = save_profile_patch(&state.config.data_dir, &patch) {
        *state.profile.write().await = updated;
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
                        sync_profile_from_peer_if_needed(&state, &peer_url).await;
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

                        let profile_rev = state.profile.read().await.rev();
                        let advertised_tools = collect_advertised_tools(&state, None).await;
                        let reg = json!({
                            "type": "node.register",
                            "nodeId": state.config.node_id,
                            "features": state.config.features,
                            "tools": advertised_tools,
                            "profileRev": profile_rev,
                        });
                        let _ = out_tx.send(reg.to_string());

                        let hb_tx = out_tx.clone();
                        let hb_id = state.config.node_id.clone();
                        let hb_profile = state.profile.clone();
                        let hb = tokio::spawn(async move {
                            loop {
                                tokio::time::sleep(PING_INTERVAL).await;
                                let rev = hb_profile.read().await.rev();
                                if hb_tx
                                    .send(
                                        json!({
                                            "type": "node.heartbeat",
                                            "nodeId": hb_id,
                                            "profileRev": rev,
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
                                            if let Some(hub_id) = frame.get("nodeId").and_then(Value::as_str) {
                                                let mut peers = state.peers.write().await;
                                                if let Some(meta) = peers.get_mut(hub_id).and_then(Value::as_object_mut) {
                                                    meta.insert("hubFor".into(), json!(peer_url));
                                                }
                                            }
                                        }
                                        "profile.updated" => {
                                            let remote_rev = frame.get("rev").and_then(|v| v.as_str()).unwrap_or("");
                                            let local_rev = state.profile.read().await.rev();
                                            if !remote_rev.is_empty() && remote_rev != local_rev {
                                                sync_profile_from_peer_if_needed(&state, &peer_url).await;
                                                info!("synced profile update from peer (rev={remote_rev})");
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
    fn sync_kind_roundtrip_and_aliases() {
        for kind in SyncKind::ALL {
            assert_eq!(kind.as_str().parse::<SyncKind>().ok(), Some(kind));
        }
        assert_eq!("memory".parse::<SyncKind>().ok(), Some(SyncKind::Memories));
        assert_eq!("unknown".parse::<SyncKind>().ok(), None);
    }

    #[test]
    fn assigns_realistic_timeouts_per_tool() {
        assert_eq!(peer_tool_timeout("shell_exec"), Duration::from_secs(185));
        assert_eq!(peer_tool_timeout("file_read"), Duration::from_secs(30));
        assert_eq!(peer_tool_timeout("file_write"), Duration::from_secs(30));
        assert_eq!(peer_tool_timeout("media_play"), Duration::from_secs(30));
        assert_eq!(peer_tool_timeout("speaker_speak"), Duration::from_secs(15));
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
            "macbook".to_string(),
            json!({
                "nodeId": "macbook",
                "tools": [{ "name": "shell_exec" }]
            }),
        );
        let empty = std::collections::BTreeMap::new();
        assert_eq!(find_tool_owner_in_map(&peers, "speaker_speak", &empty, None).as_deref(), Some("pi4"));
        assert_eq!(find_tool_owner_in_map(&peers, "shell_exec", &empty, None).as_deref(), Some("macbook"));
        assert_eq!(find_tool_owner_in_map(&peers, "missing_tool", &empty, None), None);
    }

    #[test]
    fn routes_by_exact_override_capability_env_then_direct_alpha() {
        assert_eq!(tool_capability("display_show_card"), Some("display"));
        assert_eq!(tool_capability("media_play"), Some("media"));
        assert_eq!(tool_capability("speaker_tone"), Some("speaker"));
        assert_eq!(tool_capability("led_set"), Some("led"));
        assert_eq!(tool_capability("shell_exec"), Some("shell"));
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

        let empty = std::collections::BTreeMap::new();
        // Direct peers win over proxied ("alpha" has via), then alphabetical ("pi4" < "zeta").
        assert_eq!(
            find_tool_owner_in_map(&peers, "media_play", &empty, None).as_deref(),
            Some("pi4")
        );

        // Capability preference overrides default ordering.
        let mut pref = std::collections::BTreeMap::new();
        pref.insert("media".to_string(), "zeta".to_string());
        assert_eq!(
            find_tool_owner_in_map(&peers, "media_play", &pref, None).as_deref(),
            Some("zeta")
        );

        // Exact tool preference overrides capability preference.
        pref.insert("media_play".to_string(), "alpha".to_string());
        assert_eq!(
            find_tool_owner_in_map(&peers, "media_play", &pref, None).as_deref(),
            Some("alpha")
        );

        // Offline preferred peer falls back cleanly to direct alphabetical.
        let mut offline_pref = std::collections::BTreeMap::new();
        offline_pref.insert("media".to_string(), "offline-node".to_string());
        assert_eq!(
            find_tool_owner_in_map(&peers, "media_play", &offline_pref, None).as_deref(),
            Some("pi4")
        );

        // MAYPHUS_DISPLAY_PEER applies to display_* when profile has no override.
        assert_eq!(
            find_tool_owner_in_map(&peers, "display_show_card", &empty, Some("zeta")).as_deref(),
            Some("zeta")
        );
        let mut disp_pref = std::collections::BTreeMap::new();
        disp_pref.insert("display".to_string(), "alpha".to_string());
        assert_eq!(
            find_tool_owner_in_map(&peers, "display_show_card", &disp_pref, Some("zeta")).as_deref(),
            Some("alpha")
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
        let empty = std::collections::BTreeMap::new();
        assert_eq!(
            find_tool_owner_in_map(&peers, "display_show_card", &empty, None).as_deref(),
            Some("pi4")
        );
        assert_eq!(
            find_tool_owner_in_map(&peers, "mcp_homeassistant_intent__hassturnoff", &empty, None)
                .as_deref(),
            Some("pb62")
        );
    }
}
