use crate::node::{is_authorized, now_unix_ms, unauthorized_response, ws_msg_to_json, AppState};
use crate::scm::{push_scm_to_peer, sync_scm_with_peer_merged, CompiledBrain};
use crate::store::{EpisodeRecord, MemoryRecord, MessageSyncRecord, TimerRecord};
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    http::HeaderMap,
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
    Episodes,
}

impl SyncKind {
    pub const ALL: [SyncKind; 4] = [
        SyncKind::Memories,
        SyncKind::Messages,
        SyncKind::Timers,
        SyncKind::Episodes,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            SyncKind::Memories => "memories",
            SyncKind::Timers => "timers",
            SyncKind::Messages => "messages",
            SyncKind::Episodes => "episodes",
        }
    }

    pub fn from_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "memories" | "memory" => Some(SyncKind::Memories),
            "timers" | "timer" => Some(SyncKind::Timers),
            "messages" | "message" => Some(SyncKind::Messages),
            "episodes" | "episode" => Some(SyncKind::Episodes),
            _ => None,
        }
    }
}

pub fn peer_tool_timeout(tool_name: &str) -> Duration {
    match tool_name {
        "shell_exec" => Duration::from_secs(185),
        "file_read" | "file_write" | "tv_play" => Duration::from_secs(30),
        _ => Duration::from_secs(15),
    }
}

pub async fn find_tool_owner(state: &AppState, tool_name: &str) -> Option<String> {
    let peers = state.peers.read().await;
    find_tool_owner_in_map(&peers, tool_name)
}

fn find_tool_owner_in_map(peers: &HashMap<String, Value>, tool_name: &str) -> Option<String> {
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
        if let Some(tools) = peers
            .get(id)
            .and_then(|m| m.get("tools"))
            .and_then(|v| v.as_array())
        {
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

async fn broadcast_frame(state: &AppState, frame: String) {
    let senders: Vec<_> = state.peer_senders.read().await.values().cloned().collect();
    for tx in senders {
        let _ = tx.send(frame.clone());
    }
}

pub async fn broadcast_brain_updated(state: &AppState, rev: &str) {
    let frame = json!({ "type": "brain.updated", "rev": rev }).to_string();
    broadcast_frame(state, frame).await;
}

pub async fn sync_brain_to_peers(state: &AppState, rev: &str) {
    let custom = crate::scm::read_custom_scm_source(&state.config.data_dir);
    let _ = state.store.kv_set("scm:last_synced", &custom);
    broadcast_brain_updated(state, rev).await;
    for peer in &state.config.peers {
        let _ = push_scm_to_peer(
            &state.http,
            &state.config.data_dir,
            peer,
            &state.config.admin_token,
        )
        .await;
    }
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
    let pull = state.config.self_evolve;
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
        SyncKind::Episodes => {
            let since_ms = now_unix_ms().saturating_sub(2 * 86_400_000);
            let mut records = state.store.list_episodes(since_ms, 100).unwrap_or_default();
            if !pull {
                records.retain(|ep| ep.node_id == state.config.node_id);
            }
            json!({
                "records": records,
                "sinceMs": since_ms,
                "pull": pull,
                "limit": 100,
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
    if kind == SyncKind::Episodes && !pull {
        return Ok(0);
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
        SyncKind::Episodes => {
            let records: Vec<EpisodeRecord> =
                serde_json::from_value(arr.clone()).unwrap_or_default();
            state.store.merge_episodes(&records)
        }
    }
}

pub async fn broadcast_and_sync(state: AppState, kind: SyncKind) {
    broadcast_state_updated(&state, kind).await;
    for peer_url in state.config.peers.clone() {
        if let Err(err) = sync_kind_with_peer(&state, &peer_url, kind).await {
            warn!("{} sync with {peer_url} failed: {err}", kind.as_str());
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
        let reply = if prefer_direct_relay {
            if st.has_local_tool(&tool_name) {
                exec_local_tool(&st, &call_id, tool_name, args).await
            } else {
                let direct_owner = {
                    let peers = st.peers.read().await;
                    find_direct_tool_owner_in_map(&peers, &tool_name)
                };
                if let Some(owner) = direct_owner {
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
                                let rev = frame.get("brainRev").and_then(|v| v.as_str());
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

async fn sync_brain_from_peer_if_needed(state: &AppState, peer_url: &str) {
    if let Ok(Some(_)) = sync_scm_with_peer_merged(
        &state.http,
        &state.config.data_dir,
        &state.store,
        peer_url,
        &state.config.admin_token,
    )
    .await
    {
        *state.brain.write().await = CompiledBrain::load(&state.config.data_dir);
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
                        sync_brain_from_peer_if_needed(&state, &peer_url).await;
                        for kind in SyncKind::ALL {
                            if let Err(err) = sync_kind_with_peer(&state, &peer_url, kind).await {
                                warn!("initial {} sync with {peer_url} failed: {err}", kind.as_str());
                            }
                        }

                        let (ws_tx, mut ws_rx) = ws.split();
                        let (out_tx, out_rx) = mpsc::unbounded_channel::<String>();
                        let writer = spawn_ws_ping_writer(
                            ws_tx,
                            out_rx,
                            |s| TgMessage::Text(s.into()),
                            || TgMessage::Ping(vec![].into()),
                        );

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
                                    let msg_type = frame.get("type").and_then(|v| v.as_str()).unwrap_or("");
                                    match msg_type {
                                        "brain.updated" => {
                                            let remote_rev = frame.get("rev").and_then(|v| v.as_str()).unwrap_or("");
                                            let local_rev = state.brain.read().await.rev.clone();
                                            if !remote_rev.is_empty() && remote_rev != local_rev {
                                                sync_brain_from_peer_if_needed(&state, &peer_url).await;
                                                info!("checked brain update from peer (rev={remote_rev})");
                                            }
                                        }
                                        "state.updated" => {
                                            if let Some(kind) = frame.get("kind").and_then(|v| v.as_str()).and_then(SyncKind::from_str) {
                                                if kind != SyncKind::Episodes || state.config.self_evolve {
                                                    let st = state.clone();
                                                    let url = peer_url.clone();
                                                    tokio::spawn(async move {
                                                        let _ = sync_kind_with_peer(&st, &url, kind).await;
                                                    });
                                                }
                                            }
                                        }
                                        "memory.updated" | "messages.updated" | "timers.updated" | "episodes.updated" => {
                                            let kind_str = msg_type.split('.').next().unwrap_or("");
                                            if let Some(kind) = SyncKind::from_str(kind_str) {
                                                if kind != SyncKind::Episodes || state.config.self_evolve {
                                                    let st = state.clone();
                                                    let url = peer_url.clone();
                                                    tokio::spawn(async move {
                                                        let _ = sync_kind_with_peer(&st, &url, kind).await;
                                                    });
                                                }
                                            }
                                        }
                                        "mesh.peers" => {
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
            assert_eq!(SyncKind::from_str(kind.as_str()), Some(kind));
        }
        assert_eq!(SyncKind::from_str("memory"), Some(SyncKind::Memories));
        assert_eq!(SyncKind::from_str("unknown"), None);
    }

    #[test]
    fn assigns_realistic_timeouts_per_tool() {
        assert_eq!(peer_tool_timeout("shell_exec"), Duration::from_secs(185));
        assert_eq!(peer_tool_timeout("file_read"), Duration::from_secs(30));
        assert_eq!(peer_tool_timeout("file_write"), Duration::from_secs(30));
        assert_eq!(peer_tool_timeout("tv_play"), Duration::from_secs(30));
        assert_eq!(peer_tool_timeout("tv_speak"), Duration::from_secs(15));
    }

    #[test]
    fn finds_tool_owner_across_direct_and_proxied_peers() {
        let mut peers = HashMap::new();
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
        let mut peers = HashMap::new();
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
