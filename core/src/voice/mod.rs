mod duck;
mod session;
mod tools;

pub use duck::{
    should_suppress_media_duck_restore_delegate_result, should_suppress_media_duck_restore_tool,
};
#[cfg(test)]
use duck::should_restore_ducked_media_from_status;
pub use tools::{build_tool_card, resolve_voice_speed, voice_mode_directive};
use crate::node::{now_unix_ms, spawn_display_forward, ws_msg_to_json, AppState, NodeDiagnostics};
use crate::llm::{
    build_qwen_realtime_url, encode_qwen_audio_commit_frame, encode_qwen_image_frame,
    encode_qwen_pcm_frame, encode_qwen_tool_output_frames, DEFAULT_GEMINI_LIVE_WS,
};
use crate::mesh::{broadcast_and_sync, SyncKind};
use duck::MediaDuckGuard;
use session::{
    build_initial_voice_context, connect_and_setup_gemini, connect_qwen_ws, finish_gemini_setup,
    finish_qwen_setup, is_control_only_turn, is_noise_turn, spawn_post_session_memory_synthesis,
    SessionTurn,
};
use tools::execute_live_tool;
#[cfg(test)]
use tools::build_live_tools;
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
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

type PendingCameraMap =
    Arc<tokio::sync::Mutex<HashMap<String, oneshot::Sender<Result<(String, String), String>>>>>;

pub async fn handle_voice_ws(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
) -> impl IntoResponse {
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
    BargeIn,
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
    FinishQuietly,
    Stop,
}

struct TurnState {
    tts_started: bool,
    has_activity: bool,
    tools: Vec<Value>,
    emitted_card: bool,
    early_director_fired: bool,
    early_director_emitted: Arc<std::sync::atomic::AtomicBool>,
    user_buf: String,
    assistant_buf: String,
    pending_user_turn: Option<(String, tokio::time::Instant)>,
}

impl TurnState {
    fn new() -> Self {
        Self {
            tts_started: false,
            has_activity: false,
            tools: Vec::new(),
            emitted_card: false,
            early_director_fired: false,
            early_director_emitted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            user_buf: String::new(),
            assistant_buf: String::new(),
            pending_user_turn: None,
        }
    }

    fn reset_turn(&mut self) {
        self.has_activity = false;
        self.tools.clear();
        self.emitted_card = false;
        self.early_director_fired = false;
        self.early_director_emitted = Arc::new(std::sync::atomic::AtomicBool::new(false));
    }

    fn on_interrupted(&mut self) {
        self.early_director_fired = false;
        self.early_director_emitted = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.assistant_buf.clear();
        self.tts_started = false;
    }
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

fn encode_realtime_audio_end_frame() -> String {
    r#"{"realtimeInput":{"audioStreamEnd":true}}"#.to_string()
}

fn encode_realtime_pcm_frame(pcm: &[u8]) -> String {
    let b64 = B64.encode(pcm);
    let mut payload = String::with_capacity(b64.len() + 80);
    payload.push_str(r#"{"realtimeInput":{"audio":{"mimeType":"audio/pcm;rate=16000","data":""#);
    payload.push_str(&b64);
    payload.push_str(r#""}}}"#);
    payload
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VoiceProvider {
    Gemini,
    Qwen,
}

impl VoiceProvider {
    fn as_str(self) -> &'static str {
        match self {
            Self::Gemini => "gemini",
            Self::Qwen => "qwen",
        }
    }
}

fn encode_pcm_for_provider(provider: VoiceProvider, pcm: &[u8]) -> String {
    match provider {
        VoiceProvider::Gemini => encode_realtime_pcm_frame(pcm),
        VoiceProvider::Qwen => encode_qwen_pcm_frame(pcm),
    }
}

fn encode_audio_end_for_provider(provider: VoiceProvider) -> String {
    match provider {
        VoiceProvider::Gemini => encode_realtime_audio_end_frame(),
        VoiceProvider::Qwen => encode_qwen_audio_commit_frame(),
    }
}

fn encode_image_for_provider(
    provider: VoiceProvider,
    data_b64: &str,
    mime_type: &str,
) -> Result<String, String> {
    match provider {
        VoiceProvider::Gemini => encode_realtime_image_frame(data_b64, mime_type),
        VoiceProvider::Qwen => encode_qwen_image_frame(data_b64),
    }
}

#[allow(clippy::too_many_arguments)]
async fn finalize_voice_turn(
    state: &AppState,
    c_tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    turn: &mut TurnState,
    session_turns: &Arc<RwLock<Vec<SessionTurn>>>,
    session_had_completed_turn: &mut bool,
    allow_split_defer: bool,
) {
    let mut u = turn.user_buf.trim().to_string();
    let a = turn.assistant_buf.trim().to_string();
    turn.user_buf.clear();
    turn.assistant_buf.clear();
    let now_inst = tokio::time::Instant::now();
    let has_tools = !turn.tools.is_empty();

    let mut defer_record = false;
    if allow_split_defer && !u.is_empty() && a.is_empty() && !has_tools {
        turn.pending_user_turn = Some((u.clone(), now_inst));
        defer_record = true;
    } else if allow_split_defer && u.is_empty() && (has_tools || !a.is_empty()) {
        if let Some((prev_u, ts)) = turn.pending_user_turn.take() {
            if now_inst.saturating_duration_since(ts) < Duration::from_secs(15) {
                u = prev_u;
            }
        }
    } else {
        turn.pending_user_turn = None;
    }

    if !defer_record {
        *session_had_completed_turn = true;
    }
    if !defer_record && !is_noise_turn(&u, &a, has_tools) {
        if !u.is_empty() {
            let _ = state.store.append_message("general", "user", &u);
        }
        if !a.is_empty() {
            let _ = state.store.append_message("general", "assistant", &a);
        }
        tracing::info!("voice turn: user={u:?} assistant={a:?}");
        let st_sync = state.clone();
        tokio::spawn(async move {
            broadcast_and_sync(st_sync, SyncKind::Messages).await;
        });
        let control_only = is_control_only_turn(&turn.tools);
        let early_emitted = turn
            .early_director_emitted
            .load(std::sync::atomic::Ordering::Relaxed);
        let is_weather = crate::display_director::looks_like_weather_query(&u);
        let allow_director = !control_only || is_weather;
        let should_run_post_director =
            !turn.early_director_fired || is_weather || a.chars().count() >= 60;
        if !turn.emitted_card && allow_director && !early_emitted && should_run_post_director {
            let expected_gen = state.display.generation();
            crate::display_director::spawn_visual_director(
                state.clone(),
                u.clone(),
                a.clone(),
                expected_gen,
            );
        }
        session_turns.write().await.push(SessionTurn {
            user: u,
            assistant: a,
            control_only,
        });
    }
    turn.reset_turn();
    if turn.tts_started {
        turn.tts_started = false;
        let _ = c_tx
            .send(Message::Text(json!({ "type": "tts_end" }).to_string().into()))
            .await;
    }
    let _ = c_tx
        .send(Message::Text(
            json!({ "type": "turn_done", "ok": true }).to_string().into(),
        ))
        .await;
}

#[allow(clippy::too_many_arguments)]
async fn emit_tts_audio_chunk(
    state: &AppState,
    c_tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    turn: &mut TurnState,
    pcm: Vec<u8>,
) -> bool {
    if !turn.tts_started {
        turn.tts_started = true;
        let _ = c_tx
            .send(Message::Text(
                json!({ "type": "tts_start", "sampleRate": 24000 })
                    .to_string()
                    .into(),
            ))
            .await;
        if !turn.emitted_card && !turn.early_director_fired && !is_control_only_turn(&turn.tools) {
            let early_u = {
                let cur = turn.user_buf.trim();
                if !cur.is_empty() {
                    cur.to_string()
                } else if let Some((prev_u, ts)) = &turn.pending_user_turn {
                    if tokio::time::Instant::now().saturating_duration_since(*ts)
                        < Duration::from_secs(15)
                    {
                        prev_u.clone()
                    } else {
                        String::new()
                    }
                } else {
                    String::new()
                }
            };
            if !early_u.is_empty() {
                turn.early_director_fired = true;
                crate::display_director::spawn_visual_director_with_flag(
                    state.clone(),
                    early_u,
                    String::new(),
                    state.display.generation(),
                    turn.early_director_emitted.clone(),
                );
            }
        }
    }
    c_tx.send(Message::Binary(pcm.into())).await.is_ok()
}

#[allow(clippy::too_many_arguments)]
async fn spawn_voice_tool_call(
    state: &AppState,
    c_tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    media_duck: &MediaDuckGuard,
    pending_camera: &PendingCameraMap,
    tool_owners: &Arc<HashMap<String, String>>,
    tool_done_tx: &mpsc::UnboundedSender<(String, String, Value)>,
    in_flight_tools: &mut HashMap<String, tokio::task::JoinHandle<()>>,
    has_camera: bool,
    call_id: String,
    name: String,
    args: Value,
) {
    if should_suppress_media_duck_restore_tool(&name, &args) {
        media_duck.suppress_media_restore();
    }
    let _ = c_tx
        .send(Message::Text(
            json!({ "type": "tool_call", "name": name })
                .to_string()
                .into(),
        ))
        .await;
    let st = state.clone();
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
                let res = match tokio::time::timeout(Duration::from_secs(6), img_rx).await {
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
            let res = execute_live_tool(&st, &owners_arc, &name_bg, &args).await;
            let _ = done_tx.send((cid, name_bg, res));
        })
    };
    if !call_id.is_empty() {
        in_flight_tools.insert(call_id, handle);
    }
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
    let provider = if state.config.uses_qwen_voice() {
        VoiceProvider::Qwen
    } else {
        VoiceProvider::Gemini
    };

    let (
        url,
        active_model,
        enable_google_search,
        mut active_gemini,
        instructions,
        tool_decls,
        tool_owners,
        active_mode,
        effective_speed,
    ) = match provider {
        VoiceProvider::Gemini => {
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
            let (conn_res, (instructions, tool_decls, tool_owners, active_mode, effective_speed)) = tokio::join!(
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
            let enable_google_search = true;
            let active_ws = match finish_gemini_setup(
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
            (
                url,
                state.config.gemini_live_model.clone(),
                enable_google_search,
                active_ws,
                instructions,
                tool_decls,
                tool_owners,
                active_mode,
                effective_speed,
            )
        }
        VoiceProvider::Qwen => {
            if state.config.dashscope_api_key.trim().is_empty() {
                let _ = client_ws
                    .send(Message::Text(
                        json!({
                            "type": "error",
                            "code": "qwen_realtime_unconfigured",
                            "message": "DASHSCOPE_API_KEY is not configured"
                        })
                        .to_string()
                        .into(),
                    ))
                    .await;
                return;
            }
            let url = build_qwen_realtime_url(
                &state.config.qwen_realtime_url,
                &state.config.qwen_realtime_model,
            );
            let (conn_res, (instructions, tool_decls, tool_owners, active_mode, effective_speed)) = tokio::join!(
                connect_qwen_ws(&url, &state.config.dashscope_api_key),
                build_initial_voice_context(&state, has_camera),
            );
            let initial_ws = match conn_res {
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
            let active_ws = match finish_qwen_setup(
                initial_ws,
                &state.config.voice,
                &instructions,
                &tool_decls,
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
            (
                url,
                state.config.qwen_realtime_model.clone(),
                false,
                active_ws,
                instructions,
                tool_decls,
                tool_owners,
                active_mode,
                effective_speed,
            )
        }
    };

    let (mut c_tx, mut c_rx) = client_ws.split();
    let _ = c_tx
        .send(Message::Text(
            json!({
                "type": "ready",
                "provider": provider.as_str(),
                "engine": "mayphus",
                "model": active_model,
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
        "voice session ready (provider={}, model={active_model}, voice={}, tools={}, googleSearch={enable_google_search}, mode={active_mode}, camera={has_camera})",
        provider.as_str(),
        state.config.voice,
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
                            Some("finish_quietly") => {
                                let _ = c_in_tx.send(ClientInput::FinishQuietly);
                            }
                            Some("barge_in") => {
                                let _ = c_in_tx.send(ClientInput::BargeIn);
                            }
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

    let pending_camera: PendingCameraMap = Arc::new(tokio::sync::Mutex::new(HashMap::new()));

    let session_turns = Arc::new(RwLock::new(Vec::<SessionTurn>::new()));
    let mut last_resumption_handle: Option<String> = None;
    let mut resume_attempts: u8 = 0;
    let mut pending_resume_pcm: VecDeque<Vec<u8>> = VecDeque::new();
    let mut pending_resume_bytes: usize = 0;

    loop {
        let (mut g_tx, mut g_rx) = active_gemini.split();
        while let Some(pcm) = pending_resume_pcm.pop_front() {
            pending_resume_bytes = pending_resume_bytes.saturating_sub(pcm.len());
            let payload = encode_pcm_for_provider(provider, &pcm);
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

        let mut turn = TurnState::new();
        let mut session_had_completed_turn = false;
        let mut pending_go_away_resume = false;
        let mut c_in_closed = false;
        let mut quiet_finish = false;
        let mut quiet_deadline: Option<tokio::time::Instant> = None;
        let mut in_flight_tools: HashMap<String, tokio::task::JoinHandle<()>> = HashMap::new();
        let mut cancelled_ids: HashSet<String> = HashSet::new();
        let (tool_done_tx, mut tool_done_rx) =
            mpsc::unbounded_channel::<(String, String, Value)>();
        let (a2ui_out_tx, mut a2ui_out_rx) = mpsc::unbounded_channel::<Value>();

        let exit = 'session: loop {
            tokio::select! {
                _ = async {
                    if let Some(dl) = quiet_deadline {
                        tokio::time::sleep_until(dl).await;
                    }
                }, if quiet_deadline.is_some() => {
                    tracing::info!(
                        "voice session quiet finish deadline reached (in_flight_tools={})",
                        in_flight_tools.len()
                    );
                    let u = turn.user_buf.trim().to_string();
                    let a = turn.assistant_buf.trim().to_string();
                    let has_tools = !turn.tools.is_empty();
                    if (!u.is_empty() || !a.is_empty() || has_tools) && !is_noise_turn(&u, &a, has_tools) {
                        if !u.is_empty() {
                            let _ = state.store.append_message("general", "user", &u);
                        }
                        if !a.is_empty() {
                            let _ = state.store.append_message("general", "assistant", &a);
                        }
                        let st_sync = state.clone();
                        tokio::spawn(async move {
                            broadcast_and_sync(st_sync, SyncKind::Messages).await;
                        });
                        let control_only = is_control_only_turn(&turn.tools);
                        session_turns.write().await.push(SessionTurn {
                            user: u,
                            assistant: a,
                            control_only,
                        });
                    }
                    break SessionLoopExit::CleanClose;
                }
                cin = c_in_rx.recv(), if !c_in_closed => {
                    match cin {
                        Some(ClientInput::Pcm(pcm)) => {
                            if quiet_finish {
                                continue;
                            }
                            let payload = encode_pcm_for_provider(provider, &pcm);
                            if g_out_tx.send(payload).is_err() {
                                push_bounded_pcm(
                                    &mut pending_resume_pcm,
                                    &mut pending_resume_bytes,
                                    pcm,
                                    RESUME_PCM_MAX_BYTES,
                                );
                                if provider == VoiceProvider::Gemini
                                    && last_resumption_handle.is_some()
                                    && resume_attempts < MAX_RESUMES
                                {
                                    break SessionLoopExit::Resume {
                                        reason: "upstream send closed".into(),
                                        is_go_away: false,
                                    };
                                }
                                break SessionLoopExit::Fatal {
                                    code: if provider == VoiceProvider::Qwen {
                                        "qwen_disconnected"
                                    } else {
                                        "gemini_disconnected"
                                    },
                                    message: "Upstream voice connection closed".into(),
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
                                match encode_image_for_provider(provider, &data_b64, &mime_type) {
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
                            let st_bg = state.clone();
                            let out_tx = a2ui_out_tx.clone();
                            tokio::spawn(async move {
                                let res = crate::a2ui::execute_a2ui_action(&st_bg, &name, &context).await;
                                let _ = out_tx.send(res);
                            });
                        }
                        Some(ClientInput::BargeIn) => {
                            if provider == VoiceProvider::Qwen {
                                let _ = g_out_tx
                                    .send(r#"{"type":"response.cancel"}"#.to_string());
                            }
                        }
                        Some(ClientInput::FinishQuietly) => {
                            if session_had_completed_turn
                                && !turn.has_activity
                                && in_flight_tools.is_empty()
                                && turn.pending_user_turn.is_none()
                            {
                                tracing::info!(
                                    "voice session quiet finish: previous turn already complete; closing immediately"
                                );
                                break SessionLoopExit::CleanClose;
                            }
                            if !quiet_finish {
                                quiet_finish = true;
                                let wait_secs = if in_flight_tools.is_empty() { 6 } else { 15 };
                                quiet_deadline = Some(
                                    tokio::time::Instant::now() + Duration::from_secs(wait_secs),
                                );
                                tracing::info!(
                                    "voice session entering quiet finish (in_flight_tools={}, wait_secs={})",
                                    in_flight_tools.len(),
                                    wait_secs
                                );
                                let _ = g_out_tx.send(encode_audio_end_for_provider(provider));
                            }
                        }
                        Some(ClientInput::Stop) => {
                            if !quiet_finish {
                                break SessionLoopExit::ClientClosed;
                            }
                        }
                        None => {
                            c_in_closed = true;
                            if !quiet_finish {
                                break SessionLoopExit::ClientClosed;
                            }
                        }
                    }
                }
                a2ui_res = a2ui_out_rx.recv() => {
                    let Some(res) = a2ui_res else { continue };
                    if res.get("clearCard").and_then(|v| v.as_bool()) == Some(true) {
                        let _ = c_tx
                            .send(Message::Text(
                                json!({ "type": "clear_card" }).to_string().into(),
                            ))
                            .await;
                        spawn_display_forward(&state, "display_clear_card", json!({}));
                    } else if let Some(card) = res.get("card").cloned() {
                        let _ = c_tx
                            .send(Message::Text(card.to_string().into()))
                            .await;
                        spawn_display_forward(&state, "display_show_card", card);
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
                    let mut entry = json!({ "name": name, "ok": ok });
                    if name == "delegate" {
                        if let Some(steps) = res.get("steps").filter(|v| v.is_array()) {
                            entry["steps"] = steps.clone();
                        }
                        if should_suppress_media_duck_restore_delegate_result(&res) {
                            media_duck.suppress_media_restore();
                        }
                    }
                    turn.tools.push(entry);
                    if ok {
                        tracing::info!("voice tool call: {name} -> ok");
                        if res.get("clearCard").and_then(|v| v.as_bool()) == Some(true) {
                            turn.emitted_card = true;
                            let _ = c_tx
                                .send(Message::Text(
                                    json!({ "type": "clear_card" }).to_string().into(),
                                ))
                                .await;
                            spawn_display_forward(&state, "display_clear_card", json!({}));
                        }
                        if let Some(card) = build_tool_card(&name, &res) {
                            turn.emitted_card = true;
                            let _ = c_tx
                                .send(Message::Text(card.to_string().into()))
                                .await;
                            spawn_display_forward(&state, "display_show_card", card);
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
                    match provider {
                        VoiceProvider::Gemini => {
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
                        VoiceProvider::Qwen => {
                            for frame in encode_qwen_tool_output_frames(&call_id, &res) {
                                let _ = g_out_tx.send(frame);
                            }
                        }
                    }
                    if quiet_finish && in_flight_tools.is_empty() {
                        quiet_deadline =
                            Some(tokio::time::Instant::now() + Duration::from_secs(2));
                    }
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

                    if provider == VoiceProvider::Qwen {
                        match ev.get("type").and_then(Value::as_str).unwrap_or("") {
                            "input_audio_buffer.speech_started" => {
                                state.display.bump_generation();
                                if turn.tts_started {
                                    turn.on_interrupted();
                                    let _ = c_tx
                                        .send(Message::Text(
                                            json!({ "type": "tts_end", "interrupted": true })
                                                .to_string()
                                                .into(),
                                        ))
                                        .await;
                                }
                                turn.has_activity = true;
                                let _ = c_tx
                                    .send(Message::Text(
                                        json!({ "type": "speech_started" }).to_string().into(),
                                    ))
                                    .await;
                            }
                            "conversation.item.input_audio_transcription.completed" => {
                                if let Some(txt) = ev.get("transcript").and_then(Value::as_str) {
                                    if !txt.trim().is_empty() {
                                        if !turn.user_buf.is_empty() {
                                            turn.user_buf.push(' ');
                                        }
                                        turn.user_buf.push_str(txt.trim());
                                        turn.has_activity = true;
                                        let _ = c_tx
                                            .send(Message::Text(
                                                json!({ "type": "transcript_interim", "text": txt })
                                                    .to_string()
                                                    .into(),
                                            ))
                                            .await;
                                    }
                                }
                            }
                            "response.audio_transcript.delta"
                            | "response.output_audio_transcript.delta" => {
                                if let Some(txt) = ev.get("delta").and_then(Value::as_str) {
                                    turn.assistant_buf.push_str(txt);
                                    if !txt.trim().is_empty() {
                                        turn.has_activity = true;
                                    }
                                }
                            }
                            "response.audio.delta" | "response.output_audio.delta" => {
                                if quiet_finish {
                                    continue;
                                }
                                if let Some(data) = ev.get("delta").and_then(Value::as_str) {
                                    if let Ok(pcm) = B64.decode(data) {
                                        turn.has_activity = true;
                                        if !emit_tts_audio_chunk(&state, &mut c_tx, &mut turn, pcm)
                                            .await
                                            && !quiet_finish
                                        {
                                            break 'session SessionLoopExit::ClientClosed;
                                        }
                                    }
                                }
                            }
                            "response.function_call_arguments.done" => {
                                let call_id = ev
                                    .get("call_id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                let name = ev
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                let args = ev
                                    .get("arguments")
                                    .and_then(Value::as_str)
                                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                                    .unwrap_or_else(|| json!({}));
                                if !name.is_empty() {
                                    turn.has_activity = true;
                                    if quiet_finish {
                                        quiet_deadline = Some(
                                            tokio::time::Instant::now() + Duration::from_secs(15),
                                        );
                                    }
                                    spawn_voice_tool_call(
                                        &state,
                                        &mut c_tx,
                                        &media_duck,
                                        &pending_camera,
                                        &tool_owners,
                                        &tool_done_tx,
                                        &mut in_flight_tools,
                                        has_camera,
                                        call_id,
                                        name,
                                        args,
                                    )
                                    .await;
                                }
                            }
                            "response.done" => {
                                let has_output_fc = ev
                                    .pointer("/response/output")
                                    .and_then(Value::as_array)
                                    .map(|items| {
                                        items.iter().any(|it| {
                                            it.get("type").and_then(Value::as_str)
                                                == Some("function_call")
                                        })
                                    })
                                    .unwrap_or(false);
                                if has_output_fc || !in_flight_tools.is_empty() {
                                    continue;
                                }
                                finalize_voice_turn(
                                    &state,
                                    &mut c_tx,
                                    &mut turn,
                                    &session_turns,
                                    &mut session_had_completed_turn,
                                    false,
                                )
                                .await;
                                if quiet_finish && in_flight_tools.is_empty() {
                                    break SessionLoopExit::CleanClose;
                                }
                            }
                            "error" => {
                                let msg = ev
                                    .pointer("/error/message")
                                    .and_then(Value::as_str)
                                    .unwrap_or("Qwen realtime error")
                                    .to_string();
                                let code = ev
                                    .pointer("/error/code")
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                let fatal = msg.contains("InvalidParameter")
                                    || msg.contains("InvalidApiKey")
                                    || msg.contains("Unauthorized")
                                    || msg.contains("AccessDenied")
                                    || msg.contains("Arrearage")
                                    || msg.contains("ModelNotFound")
                                    || code.contains("InvalidApiKey")
                                    || code.contains("Unauthorized");
                                if fatal {
                                    tracing::warn!("qwen realtime fatal error: {ev}");
                                    break SessionLoopExit::Fatal {
                                        code: "qwen_error",
                                        message: msg,
                                    };
                                }
                                // Non-fatal/transient errors (e.g. "Response request cancelled by new input",
                                // "Cancellation failed", empty buffer commit) must NOT emit a client error
                                // frame because edge_audio terminates the whole voice session on `type: "error"`.
                                tracing::warn!("qwen realtime non-fatal error: {ev}");
                            }
                            _ => {}
                        }
                        continue;
                    }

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
                            "gemini live goAway received (has_handle={}, tts_started={})",
                            last_resumption_handle.is_some(),
                            turn.tts_started
                        );
                        if last_resumption_handle.is_some() && resume_attempts < MAX_RESUMES {
                            if !turn.tts_started {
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
                        if !calls.is_empty() {
                            turn.has_activity = true;
                        }
                        if quiet_finish {
                            quiet_deadline =
                                Some(tokio::time::Instant::now() + Duration::from_secs(15));
                        }
                        for call in calls {
                            let call_id = call.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                            let name = call.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                            let args = call.get("args").cloned().unwrap_or_else(|| json!({}));
                            spawn_voice_tool_call(
                                &state,
                                &mut c_tx,
                                &media_duck,
                                &pending_camera,
                                &tool_owners,
                                &tool_done_tx,
                                &mut in_flight_tools,
                                has_camera,
                                call_id,
                                name,
                                args,
                            )
                            .await;
                        }
                    }

                    let Some(sc) = ev.get("serverContent") else {
                        continue;
                    };
                    if sc.get("interrupted").and_then(|v| v.as_bool()) == Some(true) {
                        state.display.bump_generation();
                        turn.on_interrupted();
                        turn.has_activity = true;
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
                        turn.user_buf.push_str(txt);
                        if !txt.trim().is_empty() {
                            turn.has_activity = true;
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
                        turn.assistant_buf.push_str(txt);
                    }
                    if let Some(parts) = sc.pointer("/modelTurn/parts").and_then(|v| v.as_array()) {
                        for p in parts {
                            if let Some(data) = p.pointer("/inlineData/data").and_then(|v| v.as_str()) {
                                if quiet_finish {
                                    continue;
                                }
                                if let Ok(pcm) = B64.decode(data) {
                                    if !emit_tts_audio_chunk(&state, &mut c_tx, &mut turn, pcm)
                                        .await
                                        && !quiet_finish
                                    {
                                        break 'session SessionLoopExit::ClientClosed;
                                    }
                                }
                            }
                        }
                    }
                    if sc.get("turnComplete").and_then(|v| v.as_bool()) == Some(true) {
                        let prev_pending = turn.pending_user_turn.is_some();
                        finalize_voice_turn(
                            &state,
                            &mut c_tx,
                            &mut turn,
                            &session_turns,
                            &mut session_had_completed_turn,
                            true,
                        )
                        .await;
                        let defer_record = !prev_pending && turn.pending_user_turn.is_some();
                        if quiet_finish && !defer_record && in_flight_tools.is_empty() {
                            break SessionLoopExit::CleanClose;
                        }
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
                                Some(ClientInput::BargeIn) => {}
                                Some(ClientInput::FinishQuietly)
                                | Some(ClientInput::Stop)
                                | None => {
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

    let _ = state.store.maintenance(1000);

    let turns = session_turns.read().await.clone();
    spawn_post_session_memory_synthesis(state, turns);
}

#[cfg(test)]
mod tests;
