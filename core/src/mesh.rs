use crate::config::NodeConfig;
use crate::node::{is_authorized, unauthorized_response, ws_msg_to_json, AppState, ToolExecutor};
use crate::scm::{sync_scm_from_peer, CompiledBrain};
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
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot, RwLock};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, Message as TgMessage},
};
use tracing::{info, warn};

static CALL_SEQ: AtomicU64 = AtomicU64::new(1);

pub async fn broadcast_brain_updated(state: &AppState, rev: &str) {
    let frame = json!({ "type": "brain.updated", "rev": rev }).to_string();
    let senders: Vec<_> = state.peer_senders.read().await.values().cloned().collect();
    for tx in senders {
        let _ = tx.send(frame.clone());
    }
}

pub async fn call_peer_tool(state: &AppState, owner: &str, name: &str, args: &Value) -> Value {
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
        "toolName": name,
        "args": args,
    });
    if sender.send(req.to_string()).is_err() {
        state.pending_calls.write().await.remove(&call_id);
        return json!({ "ok": false, "error": "Failed to send tool.call to peer" });
    }
    match tokio::time::timeout(Duration::from_secs(10), rx).await {
        Ok(Ok(res)) => res,
        _ => {
            state.pending_calls.write().await.remove(&call_id);
            json!({ "ok": false, "error": "Peer tool call timed out" })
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

async fn mesh_ws_loop(socket: WebSocket, state: AppState) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if ws_tx.send(Message::Text(msg.into())).await.is_err() {
                break;
            }
        }
    });

    let mut peer_id: Option<String> = None;
    while let Some(Ok(msg)) = ws_rx.next().await {
        let Message::Text(text) = msg else { continue };
        let Ok(frame) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        match frame.get("type").and_then(|v| v.as_str()).unwrap_or("") {
            "node.register" => {
                if let Some(id) = frame.get("nodeId").and_then(|v| v.as_str()) {
                    peer_id = Some(id.to_string());
                    state
                        .peers
                        .write()
                        .await
                        .insert(id.to_string(), frame.clone());
                    state
                        .peer_senders
                        .write()
                        .await
                        .insert(id.to_string(), tx.clone());
                    let _ = tx.send(
                        json!({ "type": "node.ack", "nodeId": state.config.node_id }).to_string(),
                    );
                }
            }
            "node.heartbeat" => {
                let _ = tx.send(json!({ "type": "node.pong" }).to_string());
            }
            "tool.result" => {
                if let Some(call_id) = frame.get("callId").and_then(|v| v.as_str()) {
                    if let Some(waiter) = state.pending_calls.write().await.remove(call_id) {
                        let _ = waiter.send(frame);
                    }
                }
            }
            _ => {}
        }
    }

    writer.abort();
    if let Some(id) = peer_id {
        let mut senders = state.peer_senders.write().await;
        if senders
            .get(&id)
            .map(|existing| existing.same_channel(&tx))
            .unwrap_or(false)
        {
            senders.remove(&id);
            drop(senders);
            state.peers.write().await.remove(&id);
        }
    }
}

pub async fn run_peer_connectors(
    config: NodeConfig,
    http: reqwest::Client,
    brain: Arc<RwLock<CompiledBrain>>,
    local_tools: Vec<Value>,
    tool_executor: Option<ToolExecutor>,
) {
    for peer_url in config.peers.clone() {
        let cfg = config.clone();
        let http = http.clone();
        let brain = brain.clone();
        let tools = local_tools.clone();
        let exec = tool_executor.clone();
        tokio::spawn(async move {
            let ws_url = peer_url
                .trim_end_matches('/')
                .replacen("http://", "ws://", 1)
                .replacen("https://", "wss://", 1);
            let target = format!("{ws_url}/mesh/ws");
            loop {
                let conn = if cfg.admin_token.is_empty() {
                    connect_async(&target).await
                } else {
                    match target.as_str().into_client_request() {
                        Ok(mut req) => {
                            if let Ok(val) = format!("Bearer {}", cfg.admin_token).parse() {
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
                        if let Ok(Some(_rev)) =
                            sync_scm_from_peer(&http, &cfg.data_dir, &peer_url, &cfg.admin_token)
                                .await
                        {
                            *brain.write().await = CompiledBrain::load(&cfg.data_dir);
                        }
                        let (mut ws_tx, mut ws_rx) = ws.split();
                        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
                        let writer = tokio::spawn(async move {
                            while let Some(txt) = out_rx.recv().await {
                                if ws_tx.send(TgMessage::Text(txt.into())).await.is_err() {
                                    break;
                                }
                            }
                        });

                        let reg = json!({
                            "type": "node.register",
                            "nodeId": cfg.node_id,
                            "features": cfg.features,
                            "tools": tools,
                        });
                        let _ = out_tx.send(reg.to_string());

                        let hb_tx = out_tx.clone();
                        let hb_id = cfg.node_id.clone();
                        let hb = tokio::spawn(async move {
                            loop {
                                tokio::time::sleep(Duration::from_secs(30)).await;
                                if hb_tx
                                    .send(
                                        json!({ "type": "node.heartbeat", "nodeId": hb_id })
                                            .to_string(),
                                    )
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        });

                        while let Some(Ok(msg)) = ws_rx.next().await {
                            let Some(frame) = ws_msg_to_json(&msg) else {
                                continue;
                            };
                            match frame.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                                "brain.updated" => {
                                    let remote_rev =
                                        frame.get("rev").and_then(|v| v.as_str()).unwrap_or("");
                                    let local_rev = brain.read().await.rev.clone();
                                    if !remote_rev.is_empty() && remote_rev != local_rev {
                                        if let Ok(Some(_)) = sync_scm_from_peer(
                                            &http,
                                            &cfg.data_dir,
                                            &peer_url,
                                            &cfg.admin_token,
                                        )
                                        .await
                                        {
                                            *brain.write().await =
                                                CompiledBrain::load(&cfg.data_dir);
                                            info!("hot-reloaded mayphus.scm from peer (rev={remote_rev})");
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
                                    if let Some(ref handler) = exec {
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
                                }
                                _ => {}
                            }
                        }
                        hb.abort();
                        writer.abort();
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
