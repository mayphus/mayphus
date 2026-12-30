mod proto;
mod routing;
mod sync;

pub use proto::*;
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
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, Message as TgMessage},
};
use tracing::{info, warn};

static CALL_SEQ: AtomicU64 = AtomicU64::new(1);
static CONN_SEQ: AtomicU64 = AtomicU64::new(1);

const PING_INTERVAL: Duration = Duration::from_secs(15);
const WATCHDOG_INTERVAL: Duration = Duration::from_secs(15);
const PEER_TIMEOUT: Duration = Duration::from_secs(75);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const RPC_SEND_WAIT: Duration = Duration::from_millis(1500);
const PRIMARY_PROBE_INTERVAL: Duration = Duration::from_secs(60);
const PRIMARY_PROBE_TIMEOUT: Duration = Duration::from_millis(1500);

struct InflightEntry {
    abort: tokio::task::AbortHandle,
    relay_target: Option<String>,
}

type InflightCalls = Arc<Mutex<HashMap<String, InflightEntry>>>;

fn encode_ping_payload() -> Vec<u8> {
    now_unix_ms().to_be_bytes().to_vec()
}

fn decode_pong_rtt_ms(payload: &[u8]) -> Option<i64> {
    let bytes: [u8; 8] = payload.try_into().ok()?;
    let sent = i64::from_be_bytes(bytes);
    let rtt = now_unix_ms().saturating_sub(sent);
    (0..60_000).contains(&rtt).then_some(rtt)
}

pub async fn refresh_outbound_registrations(state: &AppState) {
    let outbound_targets: Vec<(Option<String>, PeerSender)> = {
        let peers = state.peers.read().await;
        let senders = state.peer_senders.read().await;
        let mut unique: Vec<(Option<String>, PeerSender)> = Vec::new();
        for (id, meta) in peers.iter() {
            let Some(via) = meta.get("via").and_then(Value::as_str) else {
                continue;
            };
            let hub_id = peers
                .iter()
                .find(|(_, m)| m.get("hubFor").and_then(Value::as_str) == Some(via))
                .map(|(hid, _)| hid.clone());
            if let Some(tx) = senders.get(id) {
                if !unique.iter().any(|(_, existing)| existing.same_conn(tx.conn_id)) {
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
        let reg = MeshFrame::NodeRegister {
            node_id: state.config.node_id.clone(),
            features: state.config.features.clone(),
            tools,
            persona: None,
            protocol_version: Some(MESH_PROTOCOL_VERSION),
        }
        .to_json_string();
        let _ = tx.try_send(reg);
    }
}

pub async fn broadcast_peers_snapshot(state: &AppState) {
    let mut snapshot: Vec<Value> = vec![json!({
        "nodeId": state.config.node_id,
        "features": state.config.features,
        "tools": state.local_tools_snapshot(),
        "lastSeenMs": now_unix_ms(),
        "protocolVersion": MESH_PROTOCOL_VERSION,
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
    let frame = MeshFrame::MeshPeers {
        hub_id: state.config.node_id.clone(),
        peers: snapshot,
    }
    .to_json_string();
    let senders: Vec<_> = {
        let map = state.peer_senders.read().await;
        direct_ids
            .iter()
            .filter_map(|id| map.get(id).map(|tx| (id.clone(), tx.clone())))
            .collect()
    };
    for (id, tx) in senders {
        if let Err(code) = tx.try_send(frame.clone()) {
            if code == "queue_full" {
                warn!("mesh.peers dropped for slow peer {id} (queue_full)");
            }
        }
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
        return json!({
            "ok": false,
            "errorCode": "offline",
            "error": format!("Peer {owner} offline")
        });
    };
    let call_id = format!("rs-{}", CALL_SEQ.fetch_add(1, Ordering::Relaxed));
    let (tx, rx) = oneshot::channel();
    state
        .pending_calls
        .write()
        .await
        .insert(call_id.clone(), tx);
    let req = MeshFrame::ToolCall {
        call_id: call_id.clone(),
        target_node: owner.to_string(),
        tool_name: name.to_string(),
        args: args.clone(),
        timeout_ms: Some(timeout.as_millis().max(100) as u64),
        timeout_secs: Some(timeout.as_secs().max(1)),
    }
    .to_json_string();
    if let Err(code) = sender.send_bounded(req, RPC_SEND_WAIT).await {
        state.pending_calls.write().await.remove(&call_id);
        return json!({
            "ok": false,
            "errorCode": code,
            "error": format!("Failed to send tool.call to peer {owner} ({code})")
        });
    }
    let started = tokio::time::Instant::now();
    let res = match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(res)) => res,
        Ok(Err(_)) => {
            state.pending_calls.write().await.remove(&call_id);
            json!({
                "ok": false,
                "errorCode": "cancelled",
                "error": format!("Peer tool call '{name}' was cancelled")
            })
        }
        Err(_) => {
            state.pending_calls.write().await.remove(&call_id);
            let cancel = MeshFrame::ToolCancel {
                call_id: call_id.clone(),
                target_node: owner.to_string(),
            }
            .to_json_string();
            let _ = sender.try_send(cancel);
            json!({
                "ok": false,
                "errorCode": "timeout",
                "error": format!("Peer tool call '{name}' timed out after {}s", timeout.as_secs())
            })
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
    mut rx: mpsc::Receiver<String>,
    make_text: fn(String) -> M,
    make_ping: fn(Vec<u8>) -> M,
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
                    if ws_tx.send(make_ping(encode_ping_payload())).await.is_err() {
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

async fn handle_tool_cancel(state: &AppState, inflight: &InflightCalls, frame: &Value) {
    let Some(call_id) = frame
        .get("callId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    let entry = inflight.lock().await.remove(call_id);
    if let Some(entry) = entry {
        entry.abort.abort();
        info!("cancelled in-flight mesh tool call_id={call_id}");
        if let Some(target) = entry.relay_target {
            if let Some(tx) = state.peer_senders.read().await.get(&target).cloned() {
                let fwd = MeshFrame::ToolCancel {
                    call_id: call_id.to_string(),
                    target_node: target,
                }
                .to_json_string();
                let _ = tx.try_send(fwd);
            }
        }
    }
}

async fn abort_all_inflight(inflight: &InflightCalls) {
    let mut map = inflight.lock().await;
    for (_, entry) in map.drain() {
        entry.abort.abort();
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
    reply_tx: PeerSender,
    inflight: InflightCalls,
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
        let _ = reply_tx.try_send(
            MeshFrame::ToolResult {
                call_id,
                ok: false,
                output: None,
                error: Some("loop prevented: targetNode equals caller".into()),
                error_code: Some("loop_prevented".into()),
            }
            .to_json_string(),
        );
        return;
    }

    let relay_target = if !prefer_direct_relay
        && !target_node.is_empty()
        && target_node != state.config.node_id
    {
        Some(target_node.clone())
    } else {
        None
    };

    let st = state.clone();
    let inflight_cleanup = inflight.clone();
    let cid_for_task = call_id.clone();
    let handle = tokio::spawn(async move {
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
                exec_local_tool(&st, &cid_for_task, tool_name, args).await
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
                        obj.insert("callId".into(), json!(cid_for_task));
                    }
                    res
                } else if st.tool_executor.is_some() {
                    exec_local_tool(&st, &cid_for_task, tool_name, args).await
                } else {
                    json!({
                        "type": "tool.result",
                        "callId": cid_for_task,
                        "ok": false,
                        "errorCode": "unavailable",
                        "error": format!("tool '{tool_name}' not available on {}", st.config.node_id),
                    })
                }
            }
        } else if target_node.is_empty() || target_node == st.config.node_id {
            exec_local_tool(&st, &cid_for_task, tool_name, args).await
        } else {
            mirror_display(&st, &tool_name, &args);
            let mut res =
                call_peer_tool_with_timeout(&st, &target_node, &tool_name, &args, timeout).await;
            if let Some(obj) = res.as_object_mut() {
                obj.insert("type".into(), json!("tool.result"));
                obj.insert("callId".into(), json!(cid_for_task));
            }
            res
        };
        if !cid_for_task.is_empty() {
            inflight_cleanup.lock().await.remove(&cid_for_task);
        }
        let _ = reply_tx.send_bounded(reply.to_string(), RPC_SEND_WAIT).await;
    });

    if !call_id.is_empty() {
        let abort = handle.abort_handle();
        tokio::spawn(async move {
            inflight.lock().await.insert(
                call_id,
                InflightEntry {
                    abort,
                    relay_target,
                },
            );
        });
    }
}

async fn exec_local_tool(st: &AppState, call_id: &str, tool: String, args: Value) -> Value {
    if let Some(ref exec) = st.tool_executor {
        match exec(tool, args).await {
            Ok(output) => {
                let inner_ok = output.get("ok").and_then(Value::as_bool).unwrap_or(true);
                let mut res = json!({
                    "type": "tool.result",
                    "callId": call_id,
                    "ok": inner_ok,
                    "output": output
                });
                if !inner_ok {
                    if let Some(obj) = res.as_object_mut() {
                        obj.insert("errorCode".into(), json!("tool_error"));
                    }
                }
                res
            }
            Err(err) => json!({
                "type": "tool.result",
                "callId": call_id,
                "ok": false,
                "errorCode": "tool_error",
                "error": err
            }),
        }
    } else {
        json!({
            "type": "tool.result",
            "callId": call_id,
            "ok": false,
            "errorCode": "unavailable",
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

async fn refresh_peer_seen(state: &AppState, peer_id: Option<&str>, rtt_ms: Option<i64>) {
    let Some(id) = peer_id else { return };
    let mut peers = state.peers.write().await;
    if let Some(meta) = peers.get_mut(id).and_then(|v| v.as_object_mut()) {
        meta.insert("lastSeenMs".into(), json!(now_unix_ms()));
        if let Some(rtt) = rtt_ms {
            meta.insert("rttMs".into(), json!(rtt));
        }
    }
}

async fn mesh_ws_loop(socket: WebSocket, state: AppState) {
    let conn_id = CONN_SEQ.fetch_add(1, Ordering::Relaxed);
    let (ws_tx, mut ws_rx) = socket.split();
    let (tx, rx) = PeerSender::channel(conn_id);
    let writer = spawn_ws_ping_writer(
        ws_tx,
        rx,
        |s| Message::Text(s.into()),
        |payload| Message::Ping(payload.into()),
    );
    let inflight: InflightCalls = Arc::new(Mutex::new(HashMap::new()));

    let mut peer_id: Option<String> = None;
    let mut last_seen = tokio::time::Instant::now();
    let mut watchdog = tokio::time::interval(WATCHDOG_INTERVAL);
    watchdog.tick().await;

    loop {
        tokio::select! {
            _ = watchdog.tick() => {
                if last_seen.elapsed() > PEER_TIMEOUT {
                    warn!("mesh peer {:?} (conn={conn_id}) silent >{}s; evicting", peer_id, PEER_TIMEOUT.as_secs());
                    break;
                }
            }
            next = ws_rx.next() => {
                let Some(Ok(msg)) = next else { break };
                last_seen = tokio::time::Instant::now();
                match msg {
                    Message::Pong(payload) => {
                        refresh_peer_seen(&state, peer_id.as_deref(), decode_pong_rtt_ms(&payload)).await;
                    }
                    Message::Ping(_) => {
                        refresh_peer_seen(&state, peer_id.as_deref(), None).await;
                    }
                    Message::Text(text) => {
                        let Ok(frame) = serde_json::from_str::<Value>(&text) else {
                            continue;
                        };
                        match frame.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                            "node.register" => {
                                if let Some(id) = frame.get("nodeId").and_then(|v| v.as_str()) {
                                    let is_new_conn_reg = peer_id.as_deref() != Some(id);
                                    peer_id = Some(id.to_string());
                                    if let Some(p_val) = frame.get("persona") {
                                        if let Ok(p) = serde_json::from_value::<crate::persona::ActivePersona>(p_val.clone()) {
                                            if state.store.set_active_persona(p.clone()).unwrap_or(false) {
                                                broadcast_persona_updated(&state, &p, Some(id)).await;
                                            }
                                        }
                                    }
                                    let now_ms = now_unix_ms();
                                    let reconnects = {
                                        let mut counts = state.peer_reconnects.write().await;
                                        let entry = counts.entry(id.to_string()).or_insert(0);
                                        if is_new_conn_reg {
                                            *entry += 1;
                                        }
                                        entry.saturating_sub(1)
                                    };
                                    let prev_rtt = state
                                        .peers
                                        .read()
                                        .await
                                        .get(id)
                                        .and_then(|m| m.get("rttMs").cloned());
                                    let prev_since = if !is_new_conn_reg {
                                        state
                                            .peers
                                            .read()
                                            .await
                                            .get(id)
                                            .and_then(|m| m.get("connectedSinceMs").and_then(Value::as_i64))
                                    } else {
                                        None
                                    };
                                    let mut meta = frame.clone();
                                    if let Some(obj) = meta.as_object_mut() {
                                        obj.insert("lastSeenMs".into(), json!(now_ms));
                                        obj.insert("connectedSinceMs".into(), json!(prev_since.unwrap_or(now_ms)));
                                        obj.insert("reconnects".into(), json!(reconnects));
                                        obj.insert("connId".into(), json!(conn_id));
                                        if let Some(rtt) = prev_rtt {
                                            obj.insert("rttMs".into(), rtt);
                                        }
                                        obj.remove("via");
                                    }
                                    sanitize_registered_peer_tools(
                                        &state.local_tools_snapshot(),
                                        &mut meta,
                                    );
                                    state.peers.write().await.insert(id.to_string(), meta);
                                    state.peer_senders.write().await.insert(id.to_string(), tx.clone());
                                    let _ = tx.try_send(
                                        MeshFrame::NodeAck {
                                            node_id: state.config.node_id.clone(),
                                            persona: Some(state.store.active_persona()),
                                            protocol_version: Some(MESH_PROTOCOL_VERSION),
                                        }
                                        .to_json_string(),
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
                                refresh_peer_seen(&state, peer_id.as_deref(), None).await;
                                let sent_at_ms = frame.get("sentAtMs").and_then(Value::as_i64);
                                let _ = tx.try_send(
                                    MeshFrame::NodePong { sent_at_ms }.to_json_string(),
                                );
                            }
                            "node.pong" => {
                                let rtt = frame
                                    .get("sentAtMs")
                                    .and_then(Value::as_i64)
                                    .map(|s| now_unix_ms().saturating_sub(s))
                                    .filter(|r| (0..60_000).contains(r));
                                refresh_peer_seen(&state, peer_id.as_deref(), rtt).await;
                            }
                            "tool.result" => resolve_tool_result(&state, frame).await,
                            "tool.call" => dispatch_inbound_tool_call(
                                &state,
                                tx.clone(),
                                inflight.clone(),
                                &frame,
                                peer_id.as_deref(),
                                false,
                            ),
                            "tool.cancel" => handle_tool_cancel(&state, &inflight, &frame).await,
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
    abort_all_inflight(&inflight).await;
    if let Some(id) = peer_id {
        let mut senders = state.peer_senders.write().await;
        let removed = if senders
            .get(&id)
            .map(|existing| existing.same_conn(conn_id))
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

async fn connect_ws_candidate(
    candidate_url: &str,
    admin_token: &str,
) -> Result<
    (
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        String,
    ),
    String,
> {
    let ws_url = candidate_url
        .trim_end_matches('/')
        .replacen("http://", "ws://", 1)
        .replacen("https://", "wss://", 1);
    let target = format!("{ws_url}/mesh/ws");
    let fut = async {
        if admin_token.is_empty() {
            connect_async(&target).await
        } else {
            match target.as_str().into_client_request() {
                Ok(mut req) => {
                    if let Ok(val) = format!("Bearer {admin_token}").parse() {
                        req.headers_mut().insert("authorization", val);
                    }
                    connect_async(req).await
                }
                Err(e) => Err(e),
            }
        }
    };
    match tokio::time::timeout(CONNECT_TIMEOUT, fut).await {
        Ok(Ok((ws, _))) => Ok((ws, target)),
        Ok(Err(err)) => Err(err.to_string()),
        Err(_) => Err(format!("connect timed out after {}s", CONNECT_TIMEOUT.as_secs())),
    }
}

async fn probe_primary_reachable(http: &reqwest::Client, primary_url: &str) -> bool {
    let url = format!("{}/health", primary_url.trim_end_matches('/'));
    match http.get(&url).timeout(PRIMARY_PROBE_TIMEOUT).send().await {
        Ok(res) => res.status().is_success(),
        Err(_) => false,
    }
}

pub async fn run_peer_connectors(state: AppState) {
    for peer_spec in state.config.peers.clone() {
        let candidates = parse_peer_candidates(&peer_spec);
        if candidates.is_empty() {
            continue;
        }
        let state = state.clone();
        tokio::spawn(async move {
            let mut fail_streak: u32 = 0;
            loop {
                let mut connected = None;
                let mut last_err = String::new();
                for (idx, candidate_url) in candidates.iter().enumerate() {
                    match connect_ws_candidate(candidate_url, &state.config.admin_token).await {
                        Ok((ws, target)) => {
                            connected = Some((idx, candidate_url.clone(), target, ws));
                            break;
                        }
                        Err(err) => {
                            last_err = format!("{candidate_url}: {err}");
                            if candidates.len() > 1 {
                                tracing::debug!("peer candidate #{idx} {candidate_url} failed: {err}");
                            }
                        }
                    }
                }

                if let Some((candidate_idx, active_url, target, ws)) = connected {
                    fail_streak = 0;
                    let conn_id = CONN_SEQ.fetch_add(1, Ordering::Relaxed);
                    let path_tag = if candidate_idx == 0 { "primary" } else { "fallback" };
                    info!("connected to peer {target} (path={path_tag}, conn={conn_id})");
                    state
                        .active_peer_urls
                        .write()
                        .await
                        .insert(peer_spec.clone(), active_url.clone());

                    let (ws_tx, mut ws_rx) = ws.split();
                    let (out_tx, out_rx) = PeerSender::channel(conn_id);
                    let writer = spawn_ws_ping_writer(
                        ws_tx,
                        out_rx,
                        |s| TgMessage::Text(s.into()),
                        |payload| TgMessage::Ping(payload.into()),
                    );
                    let inflight: InflightCalls = Arc::new(Mutex::new(HashMap::new()));

                    // Register immediately so the peer is routable within milliseconds (non-blocking).
                    let advertised_tools = collect_advertised_tools(&state, None).await;
                    let reg = MeshFrame::NodeRegister {
                        node_id: state.config.node_id.clone(),
                        features: state.config.features.clone(),
                        tools: advertised_tools,
                        persona: Some(state.store.active_persona()),
                        protocol_version: Some(MESH_PROTOCOL_VERSION),
                    }
                    .to_json_string();
                    let _ = out_tx.try_send(reg);

                    // Run initial HTTP state sync asynchronously in the background.
                    let sync_state = state.clone();
                    let sync_url = active_url.clone();
                    let init_sync_handle = tokio::spawn(async move {
                        let init_syncs = SyncKind::ALL.into_iter().map(|kind| {
                            let st = &sync_state;
                            let url = &sync_url;
                            async move {
                                if let Err(err) = sync_kind_with_peer(st, url, kind).await {
                                    warn!("initial {} sync with {url} failed: {err}", kind.as_str());
                                }
                            }
                        });
                        futures_util::future::join_all(init_syncs).await;
                    });

                    let hb_tx = out_tx.clone();
                    let hb_id = state.config.node_id.clone();
                    let hb = tokio::spawn(async move {
                        loop {
                            tokio::time::sleep(PING_INTERVAL).await;
                            let frame = MeshFrame::NodeHeartbeat {
                                node_id: hb_id.clone(),
                                sent_at_ms: Some(now_unix_ms()),
                            }
                            .to_json_string();
                            if hb_tx.try_send(frame) == Err("offline") {
                                break;
                            }
                        }
                    });

                    let mut hub_node_id: Option<String> = None;
                    let mut last_seen = tokio::time::Instant::now();
                    let mut watchdog = tokio::time::interval(WATCHDOG_INTERVAL);
                    watchdog.tick().await;
                    let mut primary_probe = tokio::time::interval(PRIMARY_PROBE_INTERVAL);
                    primary_probe.tick().await;

                    loop {
                        tokio::select! {
                            _ = watchdog.tick() => {
                                if last_seen.elapsed() > PEER_TIMEOUT {
                                    warn!("peer {target} silent >{}s; reconnecting", PEER_TIMEOUT.as_secs());
                                    break;
                                }
                            }
                            _ = primary_probe.tick(), if candidate_idx > 0 => {
                                if probe_primary_reachable(&state.http, &candidates[0]).await {
                                    info!("primary peer {} recovered; switching back from {active_url}", candidates[0]);
                                    break;
                                }
                            }
                            next = ws_rx.next() => {
                                let Some(Ok(msg)) = next else { break };
                                last_seen = tokio::time::Instant::now();
                                if let TgMessage::Pong(ref payload) = msg {
                                    if let Some(rtt) = decode_pong_rtt_ms(payload) {
                                        refresh_peer_seen(&state, hub_node_id.as_deref(), Some(rtt)).await;
                                    }
                                    continue;
                                }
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
                                            hub_node_id = Some(hub_id.to_string());
                                            let mut peers = state.peers.write().await;
                                            if let Some(meta) = peers.get_mut(hub_id).and_then(Value::as_object_mut) {
                                                meta.insert("hubFor".into(), json!(peer_spec));
                                                meta.insert("activeUrl".into(), json!(active_url));
                                            }
                                        }
                                    }
                                    "node.pong" => {
                                        let rtt = frame
                                            .get("sentAtMs")
                                            .and_then(Value::as_i64)
                                            .map(|s| now_unix_ms().saturating_sub(s))
                                            .filter(|r| (0..60_000).contains(r));
                                        refresh_peer_seen(&state, hub_node_id.as_deref(), rtt).await;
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
                                            let url = active_url.clone();
                                            tokio::spawn(async move {
                                                let _ = sync_kind_with_peer(&st, &url, kind).await;
                                            });
                                        }
                                    }
                                    "memory.updated" | "messages.updated" | "timers.updated" => {
                                        let kind_str = msg_type.split('.').next().unwrap_or("");
                                        if let Ok(kind) = kind_str.parse::<SyncKind>() {
                                            let st = state.clone();
                                            let url = active_url.clone();
                                            tokio::spawn(async move {
                                                let _ = sync_kind_with_peer(&st, &url, kind).await;
                                            });
                                        }
                                    }
                                    "mesh.peers" => {
                                        let hub_id = frame.get("hubId").and_then(Value::as_str);
                                        if let Some(hid) = hub_id {
                                            hub_node_id = Some(hid.to_string());
                                        }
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
                                                    obj.insert("via".into(), json!(peer_spec));
                                                    obj.insert("activeUrl".into(), json!(active_url));
                                                    obj.insert("connId".into(), json!(conn_id));
                                                    if hub_id == Some(id) {
                                                        obj.insert("hubFor".into(), json!(peer_spec));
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
                                                    meta.get("via").and_then(|v| v.as_str()) == Some(peer_spec.as_str())
                                                        && !seen_via.contains(*id)
                                                })
                                                .map(|(id, _)| id.clone())
                                                .collect();
                                            for id in stale {
                                                peers.remove(&id);
                                                if senders.get(&id).map(|s| s.same_conn(conn_id)).unwrap_or(false) {
                                                    senders.remove(&id);
                                                }
                                            }
                                        }
                                    }
                                    "tool.result" => resolve_tool_result(&state, frame).await,
                                    "tool.call" => dispatch_inbound_tool_call(
                                        &state,
                                        out_tx.clone(),
                                        inflight.clone(),
                                        &frame,
                                        None,
                                        true,
                                    ),
                                    "tool.cancel" => handle_tool_cancel(&state, &inflight, &frame).await,
                                    _ => {}
                                }
                            }
                        }
                    }

                    init_sync_handle.abort();
                    hb.abort();
                    writer.abort();
                    abort_all_inflight(&inflight).await;
                    let mut senders = state.peer_senders.write().await;
                    let dropped_ids: Vec<String> = senders
                        .iter()
                        .filter(|(_, s)| s.same_conn(conn_id))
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
                } else {
                    fail_streak = fail_streak.saturating_add(1);
                    if fail_streak == 1 || fail_streak.is_multiple_of(10) {
                        warn!("peer {peer_spec} connect failed (attempt #{fail_streak}): {last_err}");
                    } else {
                        tracing::debug!("peer {peer_spec} connect failed (attempt #{fail_streak}): {last_err}");
                    }
                }
                let salt = (now_unix_ms() as u64) ^ CONN_SEQ.load(Ordering::Relaxed);
                let delay_ms = backoff_with_jitter_ms(fail_streak, salt);
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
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

    #[test]
    fn parses_multipath_peer_candidates_and_jittered_backoff() {
        assert_eq!(
            parse_peer_candidates("http://192.168.1.10:9123/|http://100.64.0.1:9123 | http://192.168.1.10:9123"),
            vec![
                "http://192.168.1.10:9123".to_string(),
                "http://100.64.0.1:9123".to_string()
            ]
        );
        assert!(parse_peer_candidates(" | ").is_empty());

        for streak in 0..=6 {
            let ms = backoff_with_jitter_ms(streak, 12345 + streak as u64);
            assert!((1600..=36_000).contains(&ms), "streak={streak} ms={ms}");
        }
    }

    #[test]
    fn mesh_frame_roundtrip_and_legacy_compat() {
        let cancel = MeshFrame::ToolCancel {
            call_id: "rs-42".into(),
            target_node: "mi8".into(),
        };
        let encoded = cancel.to_json_string();
        let val: Value = serde_json::from_str(&encoded).unwrap();
        assert_eq!(val["type"], "tool.cancel");
        assert_eq!(val["callId"], "rs-42");
        assert_eq!(val["targetNode"], "mi8");

        // Legacy v1 node.register without protocolVersion still deserializes cleanly.
        let legacy: MeshFrame = serde_json::from_value(json!({
            "type": "node.register",
            "nodeId": "esp32",
            "features": ["display"],
            "tools": []
        }))
        .expect("legacy register");
        match legacy {
            MeshFrame::NodeRegister {
                node_id,
                protocol_version,
                ..
            } => {
                assert_eq!(node_id, "esp32");
                assert_eq!(protocol_version, None);
            }
            other => panic!("unexpected frame: {other:?}"),
        }
    }

    #[test]
    fn peer_sender_enforces_bounded_backpressure_and_conn_id() {
        let (tx1, _rx1) = PeerSender::channel(10);
        let (tx2, _rx2) = PeerSender::channel(11);
        assert!(tx1.same_conn(10));
        assert!(!tx1.same_conn(11));
        assert!(!tx2.same_conn(10));

        for i in 0..PEER_SEND_QUEUE {
            assert_eq!(tx1.try_send(format!("msg-{i}")), Ok(()));
        }
        assert_eq!(tx1.try_send("overflow".into()), Err("queue_full"));
    }
}
