mod duck;
mod events;
pub mod gemini_live;
pub mod qwen_realtime;
mod session;
mod tools;
pub mod tts;
mod turn;

pub use duck::{
    should_suppress_media_duck_restore_delegate_result, should_suppress_media_duck_restore_tool,
};
#[cfg(test)]
use duck::should_restore_ducked_media_from_status;
pub use gemini_live::{
    build_gemini_live_setup, normalize_gemini_model, synthesize_gemini_tts_wav,
    DEFAULT_GEMINI_LIVE_WS,
};
pub use qwen_realtime::{
    build_qwen_realtime_url, build_qwen_session_update, encode_qwen_audio_commit_frame,
    encode_qwen_image_frame, encode_qwen_pcm_frame, encode_qwen_tool_output_frames,
};
pub use tools::voice_mode_directive;
use mayphus::mesh::{broadcast_and_sync, SyncKind};
use mayphus::node::{spawn_display_forward, ws_msg_to_json, AppState, NodeDiagnostics};

pub fn routes() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/voice/stream", axum::routing::get(handle_voice_ws))
        .route("/api/voice/tts", axum::routing::post(tts::handle_tts))
}
use duck::MediaDuckGuard;
use events::{handle_gemini_event, handle_qwen_event, EventCtx, EventOutcome};
use session::{
    build_initial_voice_context, connect_and_setup_gemini, connect_qwen_ws, finish_gemini_setup,
    finish_qwen_setup, is_control_only_turn, is_noise_turn, spawn_post_session_memory_synthesis,
    SessionTurn,
};
use turn::TurnState;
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

pub(crate) type PendingCameraMap =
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


pub(crate) type GeminiWs = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

const MAX_RESUMES: u8 = 3;
const MAX_PERSONA_RELOADS: u8 = 12;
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

pub(crate) enum SessionLoopExit {
    ClientClosed,
    Resume { reason: String, is_go_away: bool },
    ReloadPersona { announce_greeting: Option<String> },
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
        mut instructions,
        mut tool_decls,
        mut tool_owners,
        mut active_persona_id,
        mut active_voice,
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
            let (conn_res, (instructions, tool_decls, tool_owners, active_persona_id, active_voice)) = tokio::join!(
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
                &active_voice,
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
                active_persona_id,
                active_voice,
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
            let (conn_res, (instructions, tool_decls, tool_owners, active_persona_id, active_voice)) = tokio::join!(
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
                &active_voice,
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
                active_persona_id,
                active_voice,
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
                "voice": active_voice,
                "persona": active_persona_id,
                "ttsSampleRate": 24000,
                "voiceMode": active_persona_id,
                "volume": state.config.volume
            })
            .to_string()
            .into(),
        ))
        .await;
    tracing::info!(
        "voice session ready (provider={}, model={active_model}, voice={active_voice}, persona={active_persona_id}, tools={}, googleSearch={enable_google_search}, camera={has_camera})",
        provider.as_str(),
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
    let mut persona_rx = state.store.subscribe_persona();
    let mut active_persona_ts: i64 = persona_rx.borrow().updated_at_ms;
    let mut persona_reloads: u8 = 0;
    let mut pending_greeting: Option<(String, String)> = None;
    let mut last_resumption_handle: Option<String> = None;
    let mut resume_attempts: u8 = 0;
    let mut pending_resume_pcm: VecDeque<Vec<u8>> = VecDeque::new();
    let mut pending_resume_bytes: usize = 0;

    loop {
        let (mut g_tx, mut g_rx) = active_gemini.split();
        if let Some((pname, greeting)) = pending_greeting.take() {
            if provider == VoiceProvider::Gemini {
                let prompt = if greeting.trim().is_empty() {
                    format!(
                        "System event: You have just been activated as {pname}. Give a very brief in-character activation greeting matching the user's language."
                    )
                } else {
                    format!(
                        "System event: You have just been activated as {pname}. Deliver your brief activation greeting in character now (match the user's language; signature line reference: {greeting})."
                    )
                };
                let frame = json!({
                    "clientContent": {
                        "turns": [{
                            "role": "user",
                            "parts": [{ "text": prompt }]
                        }],
                        "turnComplete": true
                    }
                })
                .to_string();
                let _ = g_tx.send(TgMessage::Text(frame.into())).await;
            }
        }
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
        let mut pending_persona_reload: Option<Option<String>> = None;
        let mut c_in_closed = false;
        let mut quiet_finish = false;
        let mut quiet_deadline: Option<tokio::time::Instant> = None;
        let mut in_flight_tools: HashMap<String, tokio::task::JoinHandle<()>> = HashMap::new();
        let mut cancelled_ids: HashSet<String> = HashSet::new();
        let (tool_done_tx, mut tool_done_rx) =
            mpsc::unbounded_channel::<(String, String, Value)>();
        let (a2ui_out_tx, mut a2ui_out_rx) = mpsc::unbounded_channel::<Value>();

        let exit = loop {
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
                                let res = st_bg.ui.execute_a2ui_action(&st_bg, &name, &context).await;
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
                _ = persona_rx.changed() => {
                    let cur = persona_rx.borrow_and_update().clone();
                    if cur.id == active_persona_id && cur.updated_at_ms == active_persona_ts {
                        continue;
                    }
                    active_persona_ts = cur.updated_at_ms;
                    let (new_instructions, new_tools, new_owners, new_persona_id, new_voice) =
                        build_initial_voice_context(&state, has_camera).await;
                    match provider {
                        VoiceProvider::Qwen => {
                            let upd = build_qwen_session_update(&new_voice, &new_instructions, &new_tools);
                            let _ = g_out_tx.send(upd.to_string());
                            instructions = new_instructions;
                            tool_decls = new_tools;
                            tool_owners = new_owners;
                            active_persona_id = new_persona_id;
                            active_voice = new_voice;
                            let _ = c_tx
                                .send(Message::Text(
                                    json!({
                                        "type": "voice_config",
                                        "persona": active_persona_id,
                                        "voice": active_voice,
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                        }
                        VoiceProvider::Gemini => {
                            if persona_reloads < MAX_PERSONA_RELOADS {
                                if !turn.has_activity && in_flight_tools.is_empty() {
                                    break SessionLoopExit::ReloadPersona {
                                        announce_greeting: None,
                                    };
                                }
                                pending_persona_reload = Some(None);
                            }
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
                        if let Some(card) = state.ui.build_tool_card(&name, &res) {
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
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                        }
                        if name == "persona"
                            && res.get("changed").and_then(Value::as_bool) == Some(true)
                        {
                            let new_id = res
                                .pointer("/persona/id")
                                .and_then(Value::as_str)
                                .unwrap_or("default")
                                .to_string();
                            let new_voice = res
                                .pointer("/persona/voice")
                                .and_then(Value::as_str)
                                .unwrap_or(&active_voice)
                                .to_string();
                            let greeting = res
                                .get("greeting")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            active_persona_ts = persona_rx.borrow_and_update().updated_at_ms;
                            let _ = c_tx
                                .send(Message::Text(
                                    json!({
                                        "type": "voice_config",
                                        "persona": new_id,
                                        "voice": new_voice,
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                            match provider {
                                VoiceProvider::Qwen => {
                                    let (new_instructions, new_tools, new_owners, pid, pv) =
                                        build_initial_voice_context(&state, has_camera).await;
                                    let upd = build_qwen_session_update(&pv, &new_instructions, &new_tools);
                                    let _ = g_out_tx.send(upd.to_string());
                                    instructions = new_instructions;
                                    tool_decls = new_tools;
                                    tool_owners = new_owners;
                                    active_persona_id = pid;
                                    active_voice = pv;
                                }
                                VoiceProvider::Gemini => {
                                    if persona_reloads < MAX_PERSONA_RELOADS {
                                        break SessionLoopExit::ReloadPersona {
                                            announce_greeting: Some(greeting),
                                        };
                                    }
                                }
                            }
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

                    let mut ctx = EventCtx {
                        state: &state,
                        c_tx: &mut c_tx,
                        turn: &mut turn,
                        media_duck: &media_duck,
                        pending_camera: &pending_camera,
                        tool_owners: &tool_owners,
                        tool_done_tx: &tool_done_tx,
                        in_flight_tools: &mut in_flight_tools,
                        cancelled_ids: &mut cancelled_ids,
                        session_turns: &session_turns,
                        session_had_completed_turn: &mut session_had_completed_turn,
                        last_resumption_handle: &mut last_resumption_handle,
                        pending_go_away_resume: &mut pending_go_away_resume,
                        pending_persona_reload: &mut pending_persona_reload,
                        quiet_deadline: &mut quiet_deadline,
                        quiet_finish,
                        has_camera,
                        resume_attempts,
                        max_resumes: MAX_RESUMES,
                    };
                    let outcome = if provider == VoiceProvider::Qwen {
                        handle_qwen_event(&ev, &mut ctx).await
                    } else {
                        handle_gemini_event(&ev, &mut ctx).await
                    };
                    if let EventOutcome::Break(exit) = outcome {
                        break exit;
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
            SessionLoopExit::ReloadPersona { announce_greeting } => {
                if provider != VoiceProvider::Gemini {
                    break;
                }
                persona_reloads = persona_reloads.saturating_add(1);
                let (new_instructions, new_tools, new_owners, new_persona_id, new_voice) =
                    build_initial_voice_context(&state, has_camera).await;
                let (new_spec, new_active) = state.active_persona();
                tracing::info!(
                    "reloading gemini live session for persona '{new_persona_id}' (voice={new_voice}, reload={persona_reloads}/{MAX_PERSONA_RELOADS})"
                );
                let mut reconnect_fut = Box::pin(connect_and_setup_gemini(
                    &url,
                    &state.config.gemini_live_model,
                    &new_voice,
                    &new_instructions,
                    &new_tools,
                    None,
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
                                        if let Some(tx) = pending_camera.lock().await.remove(req_id) {
                                            let _ = tx.send(Err("voice session switching persona".into()));
                                        }
                                    }
                                }
                                Some(ClientInput::A2uiAction { name, context }) => {
                                    let _ = state.ui.execute_a2ui_action(&state, &name, &context).await;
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
                drop(reconnect_fut);
                if client_stopped {
                    break;
                }
                match reconnected {
                    Some(Ok(ws)) => {
                        active_gemini = ws;
                        instructions = new_instructions;
                        tool_decls = new_tools;
                        tool_owners = new_owners;
                        active_persona_id = new_persona_id;
                        active_voice = new_voice;
                        active_persona_ts = new_active.updated_at_ms;
                        last_resumption_handle = None;
                        resume_attempts = 0;
                        let _ = c_tx
                            .send(Message::Text(
                                json!({
                                    "type": "voice_config",
                                    "persona": active_persona_id,
                                    "voice": active_voice,
                                })
                                .to_string()
                                .into(),
                            ))
                            .await;
                        if let Some(greeting) = announce_greeting {
                            pending_greeting = Some((new_spec.name, greeting));
                        }
                    }
                    Some(Err((code, msg))) => {
                        tracing::warn!("gemini live persona reload failed ({code}): {msg}");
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
                    &active_voice,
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
                                    let _ = state.ui.execute_a2ui_action(&state, &name, &context).await;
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
