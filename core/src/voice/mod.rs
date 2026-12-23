mod duck;
mod session;
mod tools;

pub use duck::{should_suppress_tv_duck_restore_reflex, should_suppress_tv_duck_restore_tool};
#[cfg(test)]
use duck::should_restore_ducked_tv_from_status;
pub use tools::{build_tool_card, resolve_voice_speed, voice_mode_directive};
use crate::node::{
    is_authorized, now_unix_ms, scm_ctx, spawn_display_forward, unauthorized_response,
    ws_msg_to_json, AppState, NodeDiagnostics,
};
use crate::gemini::DEFAULT_GEMINI_LIVE_WS;
use crate::mesh::{broadcast_and_sync, SyncKind};
use crate::scm::{eval_scm_block_with_prog, match_reflex};
use duck::MediaDuckGuard;
use session::{build_initial_voice_context, connect_and_setup_gemini, finish_gemini_setup, spawn_post_session_memory_synthesis};
use tools::execute_live_tool;
#[cfg(test)]
use tools::build_live_tools;
#[cfg(all(test, feature = "jobs"))]
use session::append_pending_decisions_context;
use crate::store::EpisodeInput;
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
    collections::{HashMap, HashSet, VecDeque},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{mpsc, oneshot, RwLock};
use tokio_tungstenite::{
    connect_async, tungstenite::Message as TgMessage, MaybeTlsStream, WebSocketStream,
};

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

struct VoiceSessionGuard(Arc<RwLock<NodeDiagnostics>>);

impl VoiceSessionGuard {
    async fn enter(diag: Arc<RwLock<NodeDiagnostics>>) -> Self {
        diag.write().await.active_voice_sessions += 1;
        Self(diag)
    }
}

impl Drop for VoiceSessionGuard {
    fn drop(&mut self) {
        if let Ok(mut g) = self.0.try_write() {
            g.active_voice_sessions = g.active_voice_sessions.saturating_sub(1);
        } else {
            let diag = self.0.clone();
            tokio::spawn(async move {
                let mut g = diag.write().await;
                g.active_voice_sessions = g.active_voice_sessions.saturating_sub(1);
            });
        }
    }
}


pub fn encode_realtime_image_frame(data_b64: &str, mime_type: &str) -> Result<String, String> {
    let clean_mime = mime_type.trim().to_ascii_lowercase();
    if !matches!(clean_mime.as_str(), "image/jpeg" | "image/png") {
        return Err(format!("unsupported image mimeType '{mime_type}' (use image/jpeg or image/png)"));
    }
    let clean_data = data_b64.trim();
    if clean_data.is_empty() {
        return Err("image data is empty".into());
    }
    if clean_data.len() > 2_800_000 {
        return Err("image payload exceeds 2 MB limit".into());
    }
    Ok(json!({
        "realtimeInput": {
            "video": {
                "mimeType": clean_mime,
                "data": clean_data
            }
        }
    })
    .to_string())
}


pub(super) type GeminiWs = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

const MAX_RESUMES: u8 = 3;
const RESUME_PCM_MAX_BYTES: usize = 64 * 1024;

enum ClientInput {
    Pcm(Vec<u8>),
    Image {
        id: Option<String>,
        mime_type: String,
        data_b64: String,
        error: Option<String>,
    },
    A2uiAction {
        name: String,
        context: Value,
    },
    Stop,
}

enum SessionLoopExit {
    ClientClosed,
    Resume { reason: String, is_go_away: bool },
    Fatal { code: &'static str, message: String },
    CleanClose,
}

fn push_bounded_pcm(
    buf: &mut VecDeque<Vec<u8>>,
    total_bytes: &mut usize,
    chunk: Vec<u8>,
    max_bytes: usize,
) {
    if chunk.is_empty() || max_bytes == 0 {
        return;
    }
    if chunk.len() >= max_bytes {
        buf.clear();
        let keep_start = chunk.len() - max_bytes;
        buf.push_back(chunk[keep_start..].to_vec());
        *total_bytes = max_bytes;
        return;
    }
    while *total_bytes + chunk.len() > max_bytes {
        if let Some(old) = buf.pop_front() {
            *total_bytes = total_bytes.saturating_sub(old.len());
        } else {
            break;
        }
    }
    *total_bytes += chunk.len();
    buf.push_back(chunk);
}

fn encode_realtime_pcm_frame(pcm: &[u8]) -> String {
    let b64 = B64.encode(pcm);
    let mut payload = String::with_capacity(b64.len() + 80);
    payload.push_str(r#"{"realtimeInput":{"audio":{"mimeType":"audio/pcm;rate=16000","data":""#);
    payload.push_str(&b64);
    payload.push_str(r#""}}}"#);
    payload
}

async fn voice_ws_loop(mut client_ws: WebSocket, state: AppState) {
    let mut started = false;
    let mut has_camera = false;
    while let Some(Ok(msg)) = client_ws.next().await {
        let Message::Text(txt) = msg else { continue };
        let Ok(frame) = serde_json::from_str::<Value>(&txt) else {
            continue;
        };
        if frame.get("type").and_then(|v| v.as_str()) == Some("start") {
            has_camera = frame
                .get("capabilities")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().any(|c| c.as_str() == Some("camera")))
                .unwrap_or(false);
            started = true;
            break;
        }
    }
    if !started {
        return;
    }

    let media_duck = MediaDuckGuard::start(state.clone());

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

    // Overlap TLS/WebSocket handshake with local brain/SQLite/tools assembly.
    let (conn_res, (prog, instructions, scm_tools, tool_decls, tool_owners, active_mode, effective_speed)) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(15), connect_async(&url)),
        build_initial_voice_context(&state, has_camera),
    );

    let initial_ws = match conn_res {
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

    let enable_google_search = prog.tool_allowed("web_search");
    let mut active_gemini = match finish_gemini_setup(
        initial_ws,
        &state.config.gemini_live_model,
        &state.config.voice,
        &instructions,
        &tool_decls,
        None,
        enable_google_search,
    )
    .await
    {
        Ok(ws) => ws,
        Err((code, message)) => {
            let _ = client_ws
                .send(Message::Text(
                    json!({ "type": "error", "code": code, "message": message })
                        .to_string()
                        .into(),
                ))
                .await;
            return;
        }
    };

    let (mut c_tx, mut c_rx) = client_ws.split();
    let _ = c_tx
        .send(Message::Text(
            json!({
                "type": "ready",
                "provider": "gemini",
                "engine": "mayphus",
                "omniModel": state.config.gemini_live_model,
                "voice": state.config.voice,
                "ttsSampleRate": 24000,
                "playbackSpeed": effective_speed,
                "voiceMode": active_mode,
                "volume": state.config.volume
            })
            .to_string()
            .into(),
        ))
        .await;
    tracing::info!(
        "voice session ready (tools={}, googleSearch={enable_google_search}, mode={active_mode}, camera={has_camera})",
        tool_decls.len()
    );
    let _session_guard = VoiceSessionGuard::enter(state.diagnostics.clone()).await;

    let (c_in_tx, mut c_in_rx) = mpsc::unbounded_channel::<ClientInput>();
    let client_reader = tokio::spawn(async move {
        while let Some(Ok(msg)) = c_rx.next().await {
            match msg {
                Message::Binary(pcm) => {
                    if c_in_tx.send(ClientInput::Pcm(pcm.to_vec())).is_err() {
                        break;
                    }
                }
                Message::Text(txt) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                        match v.get("type").and_then(|t| t.as_str()) {
                            Some("stop") => {
                                let _ = c_in_tx.send(ClientInput::Stop);
                                break;
                            }
                            Some("image") => {
                                let id = v.get("id").and_then(|x| x.as_str()).map(String::from);
                                let mime_type = v
                                    .get("mimeType")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("image/jpeg")
                                    .to_string();
                                let data_b64 = v
                                    .get("data")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                let error =
                                    v.get("error").and_then(|x| x.as_str()).map(String::from);
                                let _ = c_in_tx.send(ClientInput::Image {
                                    id,
                                    mime_type,
                                    data_b64,
                                    error,
                                });
                            }
                            Some("a2ui_action") => {
                                let name = v
                                    .get("name")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                let context =
                                    v.get("context").cloned().unwrap_or_else(|| json!({}));
                                let _ = c_in_tx.send(ClientInput::A2uiAction { name, context });
                            }
                            _ => {}
                        }
                    }
                }
                Message::Close(_) => {
                    let _ = c_in_tx.send(ClientInput::Stop);
                    break;
                }
                _ => {}
            }
        }
        let _ = c_in_tx.send(ClientInput::Stop);
    });

    let pending_camera: Arc<
        tokio::sync::Mutex<HashMap<String, oneshot::Sender<Result<(String, String), String>>>>,
    > = Arc::new(tokio::sync::Mutex::new(HashMap::new()));

    let session_turns = Arc::new(RwLock::new(Vec::<String>::new()));
    let mut last_resumption_handle: Option<String> = None;
    let mut resume_attempts: u8 = 0;
    let mut pending_resume_pcm: VecDeque<Vec<u8>> = VecDeque::new();
    let mut pending_resume_bytes: usize = 0;

    loop {
        let (mut g_tx, mut g_rx) = active_gemini.split();
        while let Some(pcm) = pending_resume_pcm.pop_front() {
            pending_resume_bytes = pending_resume_bytes.saturating_sub(pcm.len());
            let payload = encode_realtime_pcm_frame(&pcm);
            if g_tx.send(TgMessage::Text(payload.into())).await.is_err() {
                break;
            }
        }

        let (g_out_tx, mut g_out_rx) = mpsc::unbounded_channel::<String>();
        let g_writer = tokio::spawn(async move {
            while let Some(txt) = g_out_rx.recv().await {
                if g_tx.send(TgMessage::Text(txt.into())).await.is_err() {
                    break;
                }
            }
        });

        let mut tts_started = false;
        let mut reflex_fired_this_turn = false;
        let mut pending_go_away_resume = false;
        let mut turn_tools: Vec<Value> = Vec::new();
        let mut turn_tool_errors: u32 = 0;
        let mut turn_interrupted = false;
        let mut turn_reflex_id: Option<String> = None;
        let mut turn_started_at: Option<tokio::time::Instant> = None;
        let mut user_buf = String::new();
        let mut assistant_buf = String::new();
        let mut in_flight_tools: HashMap<String, tokio::task::JoinHandle<()>> = HashMap::new();
        let mut cancelled_ids: HashSet<String> = HashSet::new();
        let (tool_done_tx, mut tool_done_rx) =
            mpsc::unbounded_channel::<(String, String, Value)>();

        let exit = 'session: loop {
            tokio::select! {
                cin = c_in_rx.recv() => {
                    match cin {
                        Some(ClientInput::Pcm(pcm)) => {
                            let payload = encode_realtime_pcm_frame(&pcm);
                            if g_out_tx.send(payload).is_err() {
                                push_bounded_pcm(
                                    &mut pending_resume_pcm,
                                    &mut pending_resume_bytes,
                                    pcm,
                                    RESUME_PCM_MAX_BYTES,
                                );
                                if last_resumption_handle.is_some() && resume_attempts < MAX_RESUMES {
                                    break SessionLoopExit::Resume {
                                        reason: "upstream send closed".into(),
                                        is_go_away: false,
                                    };
                                }
                                break SessionLoopExit::Fatal {
                                    code: "gemini_disconnected",
                                    message: "Gemini upstream closed".into(),
                                };
                            }
                        }
                        Some(ClientInput::Image {
                            id,
                            mime_type,
                            data_b64,
                            error,
                        }) => {
                            let waiter = if let Some(req_id) = id.as_deref() {
                                pending_camera.lock().await.remove(req_id)
                            } else {
                                None
                            };
                            if let Some(err_msg) = error {
                                if let Some(tx) = waiter {
                                    let _ = tx.send(Err(err_msg));
                                }
                            } else {
                                match encode_realtime_image_frame(&data_b64, &mime_type) {
                                    Ok(frame) => {
                                        let _ = g_out_tx.send(frame);
                                        if let Some(tx) = waiter {
                                            let _ = tx.send(Ok((mime_type, data_b64)));
                                        }
                                    }
                                    Err(err_msg) => {
                                        if let Some(tx) = waiter {
                                            let _ = tx.send(Err(err_msg));
                                        }
                                    }
                                }
                            }
                        }
                        Some(ClientInput::A2uiAction { name, context }) => {
                            let res = crate::a2ui::execute_a2ui_action(&state, &name, &context).await;
                            if res.get("clearCard").and_then(|v| v.as_bool()) == Some(true) {
                                let _ = c_tx
                                    .send(Message::Text(
                                        json!({ "type": "clear_card" }).to_string().into(),
                                    ))
                                    .await;
                                spawn_display_forward(&state, "tv_clear_card", json!({}));
                            } else if let Some(card) = res.get("card").cloned() {
                                let _ = c_tx
                                    .send(Message::Text(card.to_string().into()))
                                    .await;
                                spawn_display_forward(&state, "tv_show_card", card);
                            }
                        }
                        Some(ClientInput::Stop) | None => {
                            break SessionLoopExit::ClientClosed;
                        }
                    }
                }
                done = tool_done_rx.recv() => {
                    let Some((call_id, name, res)) = done else { continue };
                    in_flight_tools.remove(&call_id);
                    if cancelled_ids.remove(&call_id) {
                        tracing::info!("ignored cancelled voice tool call: {name} ({call_id})");
                        continue;
                    }
                    let ok = res.get("ok").and_then(|v| v.as_bool()) == Some(true);
                    turn_tools.push(json!({ "name": name, "ok": ok }));
                    if !ok {
                        turn_tool_errors = turn_tool_errors.saturating_add(1);
                    }
                    if ok {
                        tracing::info!("voice tool call: {name} -> ok");
                        if res.get("clearCard").and_then(|v| v.as_bool()) == Some(true) {
                            let _ = c_tx
                                .send(Message::Text(
                                    json!({ "type": "clear_card" }).to_string().into(),
                                ))
                                .await;
                            spawn_display_forward(&state, "tv_clear_card", json!({}));
                        }
                        if let Some(card) = build_tool_card(&name, &res) {
                            let _ = c_tx
                                .send(Message::Text(card.to_string().into()))
                                .await;
                            spawn_display_forward(&state, "tv_show_card", card);
                        }
                        if name == "voice_mode" {
                            let _ = c_tx
                                .send(Message::Text(
                                    json!({
                                        "type": "voice_config",
                                        "mode": res.get("mode").cloned().unwrap_or(Value::Null),
                                        "playbackSpeed": res.get("playbackSpeed").cloned().unwrap_or(Value::Null),
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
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
                    let resp = json!({
                        "toolResponse": {
                            "functionResponses": [{
                                "id": call_id,
                                "name": name,
                                "response": res,
                            }]
                        }
                    });
                    let _ = g_out_tx.send(resp.to_string());
                }
                next = g_rx.next() => {
                    let Some(res) = next else {
                        if last_resumption_handle.is_some() && resume_attempts < MAX_RESUMES {
                            break SessionLoopExit::Resume {
                                reason: "stream ended".into(),
                                is_go_away: false,
                            };
                        }
                        break SessionLoopExit::CleanClose;
                    };
                    let msg = match res {
                        Ok(TgMessage::Close(frame)) => {
                            tracing::warn!("gemini ws closed: {frame:?}");
                            let is_normal = frame
                                .as_ref()
                                .map(|f| f.code == tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode::Normal)
                                .unwrap_or(false);
                            if is_normal {
                                break SessionLoopExit::CleanClose;
                            }
                            let reason = frame
                                .map(|f| f.reason.to_string())
                                .unwrap_or_else(|| "connection closed".into());
                            if last_resumption_handle.is_some() && resume_attempts < MAX_RESUMES {
                                break SessionLoopExit::Resume { reason, is_go_away: false };
                            }
                            break SessionLoopExit::Fatal {
                                code: "gemini_disconnected",
                                message: reason,
                            };
                        }
                        Ok(m) => m,
                        Err(err) => {
                            tracing::warn!("gemini ws error: {err}");
                            if last_resumption_handle.is_some() && resume_attempts < MAX_RESUMES {
                                break SessionLoopExit::Resume {
                                    reason: err.to_string(),
                                    is_go_away: false,
                                };
                            }
                            break SessionLoopExit::Fatal {
                                code: "gemini_disconnected",
                                message: err.to_string(),
                            };
                        }
                    };
                    let Some(ev) = ws_msg_to_json(&msg) else {
                        continue;
                    };

                    if let Some(new_handle) = ev
                        .pointer("/sessionResumptionUpdate/newHandle")
                        .and_then(|v| v.as_str())
                    {
                        if !new_handle.trim().is_empty() {
                            last_resumption_handle = Some(new_handle.to_string());
                            tracing::debug!("gemini session resumption handle updated");
                        }
                    }

                    if ev.get("goAway").is_some() {
                        tracing::warn!(
                            "gemini live goAway received (has_handle={}, tts_started={tts_started})",
                            last_resumption_handle.is_some()
                        );
                        if last_resumption_handle.is_some() && resume_attempts < MAX_RESUMES {
                            if !tts_started {
                                break SessionLoopExit::Resume {
                                    reason: "goAway".into(),
                                    is_go_away: true,
                                };
                            }
                            pending_go_away_resume = true;
                        } else {
                            let _ = c_tx
                                .send(Message::Text(
                                    json!({
                                        "type": "notice",
                                        "code": "gemini_go_away",
                                        "message": "Voice session expiring soon"
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                        }
                    }

                    if let Some(ids) = ev
                        .pointer("/toolCallCancellation/ids")
                        .and_then(|v| v.as_array())
                    {
                        for id_val in ids {
                            if let Some(cid) = id_val.as_str() {
                                cancelled_ids.insert(cid.to_string());
                                if let Some(handle) = in_flight_tools.remove(cid) {
                                    handle.abort();
                                }
                            }
                        }
                    }

                    if let Some(calls) = ev
                        .pointer("/toolCall/functionCalls")
                        .and_then(|v| v.as_array())
                    {
                        for call in calls {
                            let call_id = call.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                            let name = call.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                            let args = call.get("args").cloned().unwrap_or_else(|| json!({}));
                            if should_suppress_tv_duck_restore_tool(&name, &args) {
                                media_duck.suppress_tv_restore();
                            }
                            let _ = c_tx
                                .send(Message::Text(
                                    json!({ "type": "tool_call", "name": name })
                                        .to_string()
                                        .into(),
                                ))
                                .await;
                            let st = state.clone();
                            let tools_arc = scm_tools.clone();
                            let owners_arc = tool_owners.clone();
                            let done_tx = tool_done_tx.clone();
                            let cid = call_id.clone();
                            let name_bg = name.clone();
                            let handle = if name_bg == "camera_look" {
                                if !has_camera {
                                    tokio::spawn(async move {
                                        let _ = done_tx.send((
                                            cid,
                                            name_bg,
                                            json!({ "ok": false, "error": "client has no camera capability" }),
                                        ));
                                    })
                                } else {
                                    let facing = args
                                        .get("facing")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("back");
                                    let (img_tx, img_rx) = oneshot::channel();
                                    let req_id = if cid.is_empty() {
                                        format!("cam-{}", now_unix_ms())
                                    } else {
                                        cid.clone()
                                    };
                                    pending_camera.lock().await.insert(req_id.clone(), img_tx);
                                    let _ = c_tx
                                        .send(Message::Text(
                                            json!({
                                                "type": "capture_image",
                                                "id": req_id,
                                                "facing": facing,
                                            })
                                            .to_string()
                                            .into(),
                                        ))
                                        .await;
                                    let pending_bg = pending_camera.clone();
                                    tokio::spawn(async move {
                                        let res = match tokio::time::timeout(
                                            Duration::from_secs(6),
                                            img_rx,
                                        )
                                        .await
                                        {
                                            Ok(Ok(Ok((mime, b64)))) => json!({
                                                "ok": true,
                                                "captured": true,
                                                "mimeType": mime,
                                                "bytes": (b64.len() * 3) / 4,
                                                "note": "Image frame sent to your vision input; describe what you see directly."
                                            }),
                                            Ok(Ok(Err(e))) => json!({ "ok": false, "error": e }),
                                            Ok(Err(_)) => json!({ "ok": false, "error": "camera capture cancelled" }),
                                            Err(_) => {
                                                pending_bg.lock().await.remove(&req_id);
                                                json!({ "ok": false, "error": "camera capture timed out" })
                                            }
                                        };
                                        let _ = done_tx.send((cid, name_bg, res));
                                    })
                                }
                            } else {
                                tokio::spawn(async move {
                                    let res = execute_live_tool(&st, &tools_arc, &owners_arc, &name_bg, &args).await;
                                    let _ = done_tx.send((cid, name_bg, res));
                                })
                            };
                            if !call_id.is_empty() {
                                in_flight_tools.insert(call_id, handle);
                            }
                        }
                    }

                    let Some(sc) = ev.get("serverContent") else {
                        continue;
                    };
                    if sc.get("interrupted").and_then(|v| v.as_bool()) == Some(true) {
                        assistant_buf.clear();
                        tts_started = false;
                        reflex_fired_this_turn = false;
                        turn_interrupted = true;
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
                        if turn_started_at.is_none() && !txt.trim().is_empty() {
                            turn_started_at = Some(tokio::time::Instant::now());
                        }
                        user_buf.push_str(txt);
                        if !txt.trim().is_empty() {
                            let _ = c_tx
                                .send(Message::Text(
                                    json!({ "type": "transcript_interim", "text": txt })
                                        .to_string()
                                        .into(),
                                ))
                                .await;
                            if !reflex_fired_this_turn {
                                if let Some(reflex) = match_reflex(&prog, &user_buf) {
                                    reflex_fired_this_turn = true;
                                    turn_reflex_id = Some(reflex.id.clone());
                                    let rid = reflex.id.clone();
                                    if should_suppress_tv_duck_restore_reflex(&rid) {
                                        media_duck.suppress_tv_restore();
                                    }
                                    let body = reflex.body.clone();
                                    let prog_bg = prog.clone();
                                    let st_bg = state.clone();
                                    tracing::info!("voice reflex fired: {rid}");
                                    let _ = c_tx
                                        .send(Message::Text(
                                            json!({ "type": "reflex", "id": rid })
                                                .to_string()
                                                .into(),
                                        ))
                                        .await;
                                    tokio::spawn(async move {
                                        let ctx = scm_ctx(&st_bg, st_bg.config.allow_eval_shell);
                                        if let Err(err) =
                                            eval_scm_block_with_prog(&prog_bg, &body, &[], &ctx)
                                                .await
                                        {
                                            tracing::warn!("voice reflex '{rid}' failed: {err}");
                                        }
                                    });
                                }
                            }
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
                                        break 'session SessionLoopExit::ClientClosed;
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
                            let _ = state.store.append_message("general", "user", &u);
                        }
                        if !a.is_empty() {
                            let _ = state.store.append_message("general", "assistant", &a);
                        }
                        if !u.is_empty() || !a.is_empty() {
                            tracing::info!("voice turn: user={u:?} assistant={a:?}");
                            let latency_ms = turn_started_at
                                .map(|t| t.elapsed().as_millis() as u64)
                                .unwrap_or(0);
                            let friction_score = crate::store::compute_friction_score(
                                turn_tool_errors,
                                turn_interrupted,
                                latency_ms,
                                &u,
                            );
                            let brain_rev = state.brain.read().await.rev.clone();
                            let _ = state.store.record_episode(&EpisodeInput {
                                brain_rev,
                                node_id: state.config.node_id.clone(),
                                user_text: u.clone(),
                                assistant_text: a.clone(),
                                tools_json: Value::Array(turn_tools.clone()).to_string(),
                                tool_errors: turn_tool_errors,
                                reflex_id: turn_reflex_id.clone(),
                                interrupted: turn_interrupted,
                                latency_ms,
                                friction_score,
                            });
                            let st_sync = state.clone();
                            tokio::spawn(async move {
                                broadcast_and_sync(st_sync.clone(), SyncKind::Messages).await;
                                broadcast_and_sync(st_sync, SyncKind::Episodes).await;
                            });
                            session_turns
                                .write()
                                .await
                                .push(format!("User: {u}\nMayphus: {a}"));
                        }
                        reflex_fired_this_turn = false;
                        turn_tools.clear();
                        turn_tool_errors = 0;
                        turn_interrupted = false;
                        turn_reflex_id = None;
                        turn_started_at = None;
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
                        if pending_go_away_resume
                            && last_resumption_handle.is_some()
                            && resume_attempts < MAX_RESUMES
                        {
                            break SessionLoopExit::Resume {
                                reason: "goAway after turnComplete".into(),
                                is_go_away: true,
                            };
                        }
                    }
                }
            }
        };

        for (_, h) in in_flight_tools.drain() {
            h.abort();
        }
        g_writer.abort();

        match exit {
            SessionLoopExit::ClientClosed | SessionLoopExit::CleanClose => break,
            SessionLoopExit::Fatal { code, message } => {
                let _ = c_tx
                    .send(Message::Text(
                        json!({ "type": "error", "code": code, "message": message })
                            .to_string()
                            .into(),
                    ))
                    .await;
                break;
            }
            SessionLoopExit::Resume { reason, is_go_away } => {
                let Some(handle) = last_resumption_handle.clone() else {
                    break;
                };
                if !is_go_away {
                    resume_attempts = resume_attempts.saturating_add(1);
                }
                tracing::info!(
                    "resuming gemini live session (attempt {resume_attempts}/{MAX_RESUMES}, reason={reason})"
                );
                let mut reconnect_fut = Box::pin(connect_and_setup_gemini(
                    &url,
                    &state.config.gemini_live_model,
                    &state.config.voice,
                    &instructions,
                    &tool_decls,
                    Some(&handle),
                    enable_google_search,
                ));
                let mut client_stopped = false;
                let reconnected = loop {
                    tokio::select! {
                        res = &mut reconnect_fut => break Some(res),
                        cin = c_in_rx.recv() => {
                            match cin {
                                Some(ClientInput::Pcm(pcm)) => {
                                    push_bounded_pcm(
                                        &mut pending_resume_pcm,
                                        &mut pending_resume_bytes,
                                        pcm,
                                        RESUME_PCM_MAX_BYTES,
                                    );
                                }
                                Some(ClientInput::Image { id, .. }) => {
                                    if let Some(req_id) = id.as_deref() {
                                        if let Some(tx) = pending_camera.lock().await.remove(req_id)
                                        {
                                            let _ = tx.send(Err(
                                                "voice session reconnecting".into(),
                                            ));
                                        }
                                    }
                                }
                                Some(ClientInput::A2uiAction { name, context }) => {
                                    let _ = crate::a2ui::execute_a2ui_action(&state, &name, &context).await;
                                }
                                Some(ClientInput::Stop) | None => {
                                    client_stopped = true;
                                    break None;
                                }
                            }
                        }
                    }
                };
                if client_stopped {
                    break;
                }
                match reconnected {
                    Some(Ok(ws)) => {
                        active_gemini = ws;
                        tracing::info!("gemini live session resumed cleanly");
                    }
                    Some(Err((code, msg))) => {
                        tracing::warn!("gemini live resume failed ({code}): {msg}");
                        let _ = c_tx
                            .send(Message::Text(
                                json!({ "type": "error", "code": code, "message": msg })
                                    .to_string()
                                    .into(),
                            ))
                            .await;
                        break;
                    }
                    None => break,
                }
            }
        }
    }

    client_reader.abort();

    let (keep_msgs, keep_eps, keep_bus) = if state.config.self_evolve {
        (2000, 2000, 1000)
    } else {
        (500, 500, 300)
    };
    let _ = state.store.maintenance(keep_msgs, keep_eps, keep_bus);

    let transcript = session_turns.read().await.join("\n\n");
    spawn_post_session_memory_synthesis(state, transcript);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::normalize_tool_schema;
    use crate::scm::save_mayphus_scm;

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
        assert_eq!(card["a2ui"]["version"], "0.8");
        assert!(card.get("title").is_none());
        let comps = card["a2ui"]["components"].as_array().unwrap();
        assert!(comps.iter().any(|c| c["id"] == "temp" && c["component"]["Text"]["text"] == "3°"));
        assert!(comps.iter().any(|c| c["id"] == "sub" && c["component"]["Text"]["text"].as_str().unwrap().contains("Hangzhou, China")));
        assert!(comps.iter().any(|c| c["component"]["Badge"]["text"] == "Rain 10%"));
        assert!(build_tool_card("memory_write", &wrapped).is_none());
    }

    #[test]
    fn normalizes_both_flat_and_full_json_tool_schemas() {
        let flat = normalize_tool_schema(json!({
            "items": { "type": "array" },
            "title": { "type": "string" }
        }));
        assert_eq!(flat["type"], "OBJECT");
        assert_eq!(flat["properties"]["items"]["items"]["type"], "STRING");
        assert_eq!(flat["properties"]["title"]["type"], "STRING");

        let full = normalize_tool_schema(json!({
            "type": "object",
            "properties": {
                "state": { "type": "string" },
                "items": { "type": "array" }
            },
            "required": ["state"]
        }));
        assert_eq!(full["type"], "OBJECT");
        assert_eq!(full["required"], json!(["state"]));
        assert_eq!(full["properties"]["state"]["type"], "STRING");
        assert_eq!(full["properties"]["items"]["items"]["type"], "STRING");
        assert!(full["properties"].get("properties").is_none());
    }

    #[test]
    fn bounded_pcm_buffer_drops_oldest_and_caps_size() {
        let mut buf = VecDeque::new();
        let mut total = 0usize;
        push_bounded_pcm(&mut buf, &mut total, vec![1; 4], 10);
        push_bounded_pcm(&mut buf, &mut total, vec![2; 4], 10);
        assert_eq!(total, 8);
        assert_eq!(buf.len(), 2);

        push_bounded_pcm(&mut buf, &mut total, vec![3; 4], 10);
        assert_eq!(total, 8);
        assert_eq!(buf[0], vec![2; 4]);
        assert_eq!(buf[1], vec![3; 4]);

        push_bounded_pcm(&mut buf, &mut total, (0u8..16).collect(), 10);
        assert_eq!(total, 10);
        assert_eq!(buf.len(), 1);
        assert_eq!(buf[0], (6u8..16).collect::<Vec<_>>());
    }

    #[cfg(feature = "jobs")]
    #[test]
    fn appends_pending_decisions_context_safely() {
        let mut base = "Base instructions".to_string();
        append_pending_decisions_context(&mut base, &[]);
        assert_eq!(base, "Base instructions");

        let long_cn = "拟议规则：".to_string() + &"夜".repeat(200);
        let decisions = vec![
            crate::jobs::DecisionRecord {
                id: 7,
                job_id: 42,
                question: format!("\n  {long_cn}\n(rule test (at sunrise))"),
                status: "pending".into(),
                answer: None,
                created_at_ms: 0,
                resolved_at_ms: None,
            },
            crate::jobs::DecisionRecord {
                id: 8,
                job_id: 43,
                question: "Approve new reflex?".into(),
                status: "pending".into(),
                answer: None,
                created_at_ms: 0,
                resolved_at_ms: None,
            },
        ];
        append_pending_decisions_context(&mut base, &decisions);
        assert!(base.contains("## Pending Human Decisions (2)"));
        assert!(base.contains("- Decision #7 (job #42): 拟议规则："));
        assert!(base.contains("..."));
        assert!(base.contains("- Decision #8 (job #43): Approve new reflex?"));
        assert!(base.contains("mayphus decisions"));
        assert!(base.contains("decision_resolve"));
    }

    #[test]
    fn suppresses_media_duck_restore_on_user_playback_actions() {
        assert!(should_suppress_tv_duck_restore_tool("tv_play", &json!({})));
        assert!(should_suppress_tv_duck_restore_tool("tv_calm", &json!({})));
        for act in ["stop", "pause", "play_pause", "next", "resume"] {
            assert!(
                should_suppress_tv_duck_restore_tool("tv_control", &json!({ "action": act })),
                "expected tv_control {act} to suppress TV duck restore"
            );
        }
        assert!(!should_suppress_tv_duck_restore_tool("tv_control", &json!({ "action": "status" })));
        assert!(!should_suppress_tv_duck_restore_tool("tv_control", &json!({ "action": "volume_up" })));
        assert!(!should_suppress_tv_duck_restore_tool("weather", &json!({})));

        for rid in ["tv-stop", "tv-pause", "tv-resume", "tv-play-pause", "tv-next"] {
            assert!(should_suppress_tv_duck_restore_reflex(rid), "rid={rid}");
        }
        assert!(!should_suppress_tv_duck_restore_reflex("tv-volume-up"));
        assert!(!should_suppress_tv_duck_restore_reflex("tv-mute"));

        assert!(should_restore_ducked_tv_from_status(&json!({
            "output": { "active": true, "playing": false }
        })));
        assert!(!should_restore_ducked_tv_from_status(&json!({
            "output": { "active": true, "playing": true }
        })));
        assert!(!should_restore_ducked_tv_from_status(&json!({
            "output": { "active": false }
        })));
        assert!(!should_restore_ducked_tv_from_status(&json!({
            "result": { "active": false, "playing": false }
        })));
    }

    #[tokio::test]
    async fn execute_live_tool_rejects_disallowed_policy_tools() {
        let dir = std::env::temp_dir().join(format!("mayphus-voice-policy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(crate::store::NodeStore::open(&dir).expect("store"));
        save_mayphus_scm(&dir, "(tools-deny scm_read)").expect("save scm");
        let mut cfg = crate::config::NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        let state = AppState {
            config: cfg,
            store,
            #[cfg(feature = "jobs")]
            jobs: Arc::new(crate::jobs::JobStore::open(&dir).expect("jobs")),
            brain: Arc::new(tokio::sync::RwLock::new(
                crate::scm::CompiledBrain::load(&dir),
            )),
            http: reqwest::Client::new(),
            peers: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            peer_senders: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            pending_calls: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            diagnostics: Arc::new(tokio::sync::RwLock::new(
                crate::node::NodeDiagnostics::default(),
            )),
            local_tools: Arc::new(vec![]),
            tool_executor: None,
            display_tx: tokio::sync::broadcast::channel(16).0,
        };
        let res = execute_live_tool(&state, &[], &HashMap::new(), "scm_read", &json!({})).await;
        assert_eq!(res.get("ok").and_then(|v| v.as_bool()), Some(false));
        assert!(res
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .contains("disabled by active policy"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn default_voice_toolset_stays_lean() {
        let dir = std::env::temp_dir().join(format!("mayphus-voice-lean-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(crate::store::NodeStore::open(&dir).expect("store"));
        let mut cfg = crate::config::NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.deepinfra_api_key = "test-deepinfra-key".into();
        let local_mcp: Vec<Value> = (0..10)
            .map(|i| {
                json!({
                    "name": format!("mcp_homeassistant_local_{i}"),
                    "description": "Local HA tool",
                    "parameters": {}
                })
            })
            .collect();
        let state = AppState {
            config: cfg,
            store,
            #[cfg(feature = "jobs")]
            jobs: Arc::new(crate::jobs::JobStore::open(&dir).expect("jobs")),
            brain: Arc::new(tokio::sync::RwLock::new(
                crate::scm::CompiledBrain::load(&dir),
            )),
            http: reqwest::Client::new(),
            peers: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            peer_senders: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            pending_calls: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            diagnostics: Arc::new(tokio::sync::RwLock::new(
                crate::node::NodeDiagnostics::default(),
            )),
            local_tools: Arc::new(local_mcp),
            tool_executor: None,
            display_tx: tokio::sync::broadcast::channel(16).0,
        };
        // Register peer tools including voice:false internal/dev tools and 10 peer mcp_* tools.
        let mut pi_tools = vec![
            json!({ "name": "tv_play", "description": "Play", "parameters": {} }),
            json!({ "name": "tv_control", "description": "Control", "parameters": {} }),
            json!({ "name": "tv_show_card", "description": "Card", "voice": false, "parameters": {} }),
            json!({ "name": "tv_speak", "description": "Speak", "voice": false, "parameters": {} }),
        ];
        for i in 0..10 {
            pi_tools.push(json!({
                "name": format!("mcp_homeassistant_peer_{i}"),
                "description": "Peer HA tool",
                "parameters": {}
            }));
        }
        state.peers.write().await.insert(
            "pi-tv".into(),
            json!({ "tools": pi_tools }),
        );
        state.peers.write().await.insert(
            "macbook".into(),
            json!({
                "tools": [
                    { "name": "shell_exec", "description": "Shell", "voice": false, "dev": true, "parameters": {} }
                ]
            }),
        );
        let scm_tools = state.brain.read().await.program.tools.clone();
        let (decls, tool_owners) = build_live_tools(&state, &scm_tools, false).await;
        let names: Vec<&str> = decls
            .iter()
            .filter_map(|d| d.get("name").and_then(|v| v.as_str()))
            .collect();
        #[cfg_attr(not(feature = "jobs"), allow(unused_mut))]
        let mut max_tools = 10usize;
        #[cfg(feature = "jobs")]
        {
            max_tools += 3;
        }
        assert!(
            names.len() <= max_tools,
            "default voice toolset bloated ({} > {max_tools} tools): {names:?}",
            names.len()
        );
        assert!(names.contains(&"timer"));
        assert!(names.contains(&"tv_play"));
        assert!(names.contains(&"tv_control"));
        assert!(names.contains(&"delegate"));
        assert!(
            !names.iter().any(|n| n.starts_with("mcp_")),
            "mcp_* tools must stay hidden behind delegate: {names:?}"
        );
        assert_eq!(
            tool_owners.get("mcp_homeassistant_peer_0").map(String::as_str),
            Some("pi-tv")
        );
        for hidden in ["web_search", "scm_read", "scm_save", "scm_eval", "peer_list", "web_fetch", "rule", "tv_show_card", "tv_speak", "shell_exec"] {
            assert!(
                !names.contains(&hidden),
                "hidden/dev tool '{hidden}' should not be in default voice toolset: {names:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
