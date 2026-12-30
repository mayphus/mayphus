use crate::duck::{should_suppress_media_duck_restore_delegate_result, ActiveMediaInfo, MediaDuckGuard};
use crate::events::{handle_gemini_event, handle_qwen_event, EventCtx, EventOutcome};
use crate::gemini_live::DEFAULT_GEMINI_LIVE_WS;
use crate::qwen_realtime::{
    build_qwen_realtime_url, build_qwen_session_update, encode_qwen_audio_commit_frame,
    encode_qwen_image_frame, encode_qwen_pcm_frame, encode_qwen_text_prompt_frames,
    encode_qwen_tool_output_frames,
};
use crate::session::{
    build_initial_voice_context, connect_and_setup_gemini, connect_qwen_ws, finish_gemini_setup,
    finish_qwen_setup, redact_url_key, spawn_post_session_memory_synthesis, SessionTurn,
};
use crate::turn::{flush_uncommitted_turn_on_exit, TurnState};
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    response::IntoResponse,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use futures_util::{stream::SplitSink, SinkExt, StreamExt};
use mayphus::node::{spawn_display_forward, ws_msg_to_json, AppState, NodeDiagnostics};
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

pub(crate) type GeminiWs = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

const MAX_RESUMES: u8 = 3;
const MAX_PERSONA_RELOADS: u8 = 12;
const RESUME_PCM_MAX_BYTES: usize = 64 * 1024;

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
        return Err(format!(
            "unsupported image mimeType '{mime_type}' (use image/jpeg or image/png)"
        ));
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
    SetPersona {
        role: String,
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

pub(crate) fn push_bounded_pcm(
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

pub(crate) fn encode_realtime_audio_end_frame() -> String {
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
pub(crate) enum VoiceProvider {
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

pub(crate) fn encode_pcm_for_provider(provider: VoiceProvider, pcm: &[u8]) -> String {
    match provider {
        VoiceProvider::Gemini => encode_realtime_pcm_frame(pcm),
        VoiceProvider::Qwen => encode_qwen_pcm_frame(pcm),
    }
}

pub(crate) fn encode_audio_end_for_provider(provider: VoiceProvider) -> String {
    match provider {
        VoiceProvider::Gemini => encode_realtime_audio_end_frame(),
        VoiceProvider::Qwen => encode_qwen_audio_commit_frame(),
    }
}

pub(crate) fn encode_image_for_provider(
    provider: VoiceProvider,
    data_b64: &str,
    mime_type: &str,
) -> Result<String, String> {
    match provider {
        VoiceProvider::Gemini => encode_realtime_image_frame(data_b64, mime_type),
        VoiceProvider::Qwen => encode_qwen_image_frame(data_b64),
    }
}

struct LiveSession {
    url: String,
    active_model: String,
    enable_google_search: bool,
    instructions: String,
    tool_decls: Vec<Value>,
    tool_owners: Arc<HashMap<String, String>>,
    active_persona_id: String,
    active_voice: String,
    context_hint: Option<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct StartOptions {
    has_camera: bool,
    context_hint: Option<String>,
    initial_prompt: Option<String>,
    suppress_media_duck: bool,
}

fn parse_start_options(frame: &Value) -> Option<StartOptions> {
    if frame.get("type").and_then(Value::as_str) != Some("start") {
        return None;
    }
    let has_camera = frame
        .get("capabilities")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().any(|c| c.as_str() == Some("camera")))
        .unwrap_or(false);
    let context_hint = frame
        .get("contextHint")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let initial_prompt = frame
        .get("initialPrompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let suppress_media_duck = frame
        .get("suppressMediaDuck")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Some(StartOptions {
        has_camera,
        context_hint,
        initial_prompt,
        suppress_media_duck,
    })
}

async fn wait_for_start_frame(client_ws: &mut WebSocket) -> Option<StartOptions> {
    while let Some(Ok(msg)) = client_ws.next().await {
        let Message::Text(txt) = msg else { continue };
        let Ok(frame) = serde_json::from_str::<Value>(&txt) else {
            continue;
        };
        if let Some(opts) = parse_start_options(&frame) {
            return Some(opts);
        }
    }
    None
}

async fn send_client_error(client_ws: &mut WebSocket, code: &str, message: &str) {
    let _ = client_ws
        .send(Message::Text(
            json!({ "type": "error", "code": code, "message": message })
                .to_string()
                .into(),
        ))
        .await;
}

async fn connect_initial_session(
    client_ws: &mut WebSocket,
    state: &AppState,
    provider: VoiceProvider,
    has_camera: bool,
    context_hint: Option<&str>,
    media_probe_rx: Option<oneshot::Receiver<Option<ActiveMediaInfo>>>,
) -> Option<(LiveSession, GeminiWs)> {
    match provider {
        VoiceProvider::Gemini => {
            if state.config.gemini_api_key.trim().is_empty() {
                send_client_error(
                    client_ws,
                    "gemini_live_unconfigured",
                    "GEMINI_API_KEY is not configured",
                )
                .await;
                return None;
            }
            let url = format!(
                "{DEFAULT_GEMINI_LIVE_WS}?key={}",
                state.config.gemini_api_key.trim()
            );
            let (conn_res, (instructions, tool_decls, tool_owners, active_persona_id, active_voice)) = tokio::join!(
                tokio::time::timeout(Duration::from_secs(15), connect_async(&url)),
                build_initial_voice_context(state, has_camera, context_hint, media_probe_rx),
            );
            let initial_ws = match conn_res {
                Ok(Ok((ws, _))) => ws,
                Ok(Err(err)) => {
                    send_client_error(
                        client_ws,
                        "gemini_connect_failed",
                        &format!(
                            "Failed to connect to Gemini Live: {}",
                            redact_url_key(&err.to_string())
                        ),
                    )
                    .await;
                    return None;
                }
                Err(_) => {
                    send_client_error(
                        client_ws,
                        "gemini_connect_timeout",
                        "Timed out connecting to Gemini Live",
                    )
                    .await;
                    return None;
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
                    send_client_error(client_ws, code, &message).await;
                    return None;
                }
            };
            Some((
                LiveSession {
                    url,
                    active_model: state.config.gemini_live_model.clone(),
                    enable_google_search,
                    instructions,
                    tool_decls,
                    tool_owners,
                    active_persona_id,
                    active_voice,
                    context_hint: context_hint.map(String::from),
                },
                active_ws,
            ))
        }
        VoiceProvider::Qwen => {
            if state.config.dashscope_api_key.trim().is_empty() {
                send_client_error(
                    client_ws,
                    "qwen_realtime_unconfigured",
                    "DASHSCOPE_API_KEY is not configured",
                )
                .await;
                return None;
            }
            let url = build_qwen_realtime_url(
                &state.config.qwen_realtime_url,
                &state.config.qwen_realtime_model,
            );
            let (conn_res, (instructions, tool_decls, tool_owners, active_persona_id, active_voice)) = tokio::join!(
                connect_qwen_ws(&url, &state.config.dashscope_api_key),
                build_initial_voice_context(state, has_camera, context_hint, media_probe_rx),
            );
            let initial_ws = match conn_res {
                Ok(ws) => ws,
                Err((code, message)) => {
                    send_client_error(client_ws, code, &message).await;
                    return None;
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
                    send_client_error(client_ws, code, &message).await;
                    return None;
                }
            };
            Some((
                LiveSession {
                    url,
                    active_model: state.config.qwen_realtime_model.clone(),
                    enable_google_search: false,
                    instructions,
                    tool_decls,
                    tool_owners,
                    active_persona_id,
                    active_voice,
                    context_hint: context_hint.map(String::from),
                },
                active_ws,
            ))
        }
    }
}

fn spawn_client_reader(
    mut c_rx: futures_util::stream::SplitStream<WebSocket>,
) -> (mpsc::UnboundedReceiver<ClientInput>, tokio::task::JoinHandle<()>) {
    let (c_in_tx, c_in_rx) = mpsc::unbounded_channel::<ClientInput>();
    let handle = tokio::spawn(async move {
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
                            Some("persona") => {
                                let role = v
                                    .get("role")
                                    .or_else(|| v.get("id"))
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("")
                                    .trim()
                                    .to_string();
                                if !role.is_empty() {
                                    let _ = c_in_tx.send(ClientInput::SetPersona { role });
                                }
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
    (c_in_rx, handle)
}

struct ReconnectRequest<'a> {
    url: &'a str,
    voice: &'a str,
    instructions: &'a str,
    tool_decls: &'a [Value],
    resume_handle: Option<&'a str>,
    enable_google_search: bool,
    camera_err_msg: &'static str,
}

async fn reconnect_gemini_while_buffering(
    state: &AppState,
    req: ReconnectRequest<'_>,
    c_in_rx: &mut mpsc::UnboundedReceiver<ClientInput>,
    pending_camera: &PendingCameraMap,
    pending_resume_pcm: &mut VecDeque<Vec<u8>>,
    pending_resume_bytes: &mut usize,
) -> Option<Result<GeminiWs, (&'static str, String)>> {
    let mut reconnect_fut = Box::pin(connect_and_setup_gemini(
        req.url,
        &state.config.gemini_live_model,
        req.voice,
        req.instructions,
        req.tool_decls,
        req.resume_handle,
        req.enable_google_search,
    ));
    loop {
        tokio::select! {
            res = &mut reconnect_fut => return Some(res),
            cin = c_in_rx.recv() => {
                match cin {
                    Some(ClientInput::Pcm(pcm)) => {
                        push_bounded_pcm(
                            pending_resume_pcm,
                            pending_resume_bytes,
                            pcm,
                            RESUME_PCM_MAX_BYTES,
                        );
                    }
                    Some(ClientInput::Image { id, .. }) => {
                        if let Some(req_id) = id.as_deref() {
                            if let Some(tx) = pending_camera.lock().await.remove(req_id) {
                                let _ = tx.send(Err(req.camera_err_msg.into()));
                            }
                        }
                    }
                    Some(ClientInput::A2uiAction { name, context }) => {
                        let _ = state.ui.execute_a2ui_action(state, &name, &context).await;
                    }
                    Some(ClientInput::SetPersona { role }) => {
                        let _ = state.apply_persona_update(Some(&role), None, false).await;
                    }
                    Some(ClientInput::BargeIn) => {}
                    Some(ClientInput::FinishQuietly)
                    | Some(ClientInput::Stop)
                    | None => {
                        return None;
                    }
                }
            }
        }
    }
}

fn build_persona_greeting_prompt(pname: &str, greeting: &str) -> String {
    if greeting.trim().is_empty() {
        format!(
            "System event: You have just been activated as {pname}. Give a very brief in-character activation greeting matching the user's language."
        )
    } else {
        format!(
            "System event: You have just been activated as {pname}. Deliver your brief activation greeting in character now (match the user's language; signature line reference: {greeting})."
        )
    }
}

fn should_auto_end_session_after_tool(name: &str, res: &Value) -> bool {
    if res.get("ok").and_then(Value::as_bool) != Some(true) {
        return false;
    }
    match name {
        "media_play" => true,
        "media_control" => {
            let action = res
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            action.eq_ignore_ascii_case("resume")
                || (action.eq_ignore_ascii_case("play_pause")
                    && res.get("playing").and_then(Value::as_bool) == Some(true))
        }
        "delegate" => {
            let Some(steps) = res.get("steps").and_then(Value::as_array) else {
                return false;
            };
            let mut started_media = false;
            for step in steps {
                if step.get("ok").and_then(Value::as_bool) != Some(true) {
                    continue;
                }
                let tool = step
                    .get("tool")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                if tool.eq_ignore_ascii_case("media_play") {
                    started_media = true;
                } else if tool.eq_ignore_ascii_case("media_control") {
                    let act = step
                        .get("action")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    if act.eq_ignore_ascii_case("resume") {
                        started_media = true;
                    } else if act.eq_ignore_ascii_case("pause") || act.eq_ignore_ascii_case("stop")
                    {
                        started_media = false;
                    }
                }
            }
            started_media
        }
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_tool_done(
    state: &AppState,
    provider: VoiceProvider,
    has_camera: bool,
    suppress_media_duck: bool,
    session: &mut LiveSession,
    c_tx: &mut SplitSink<WebSocket, Message>,
    g_out_tx: &mpsc::UnboundedSender<String>,
    turn: &mut TurnState,
    media_duck: &MediaDuckGuard,
    persona_rx: &mut tokio::sync::watch::Receiver<mayphus::persona::ActivePersona>,
    active_persona_ts: &mut i64,
    persona_reloads: u8,
    call_id: String,
    name: String,
    res: Value,
) -> Option<SessionLoopExit> {
    let ok = res.get("ok").and_then(|v| v.as_bool()) == Some(true);
    let mut entry = json!({ "name": name, "ok": ok });
    if ok {
        let brief = match name.as_str() {
            "delegate" => {
                if let Some(steps) = res.get("steps").filter(|v| v.is_array()) {
                    entry["steps"] = steps.clone();
                }
                res.get("summary")
                    .and_then(Value::as_str)
                    .map(|s| s.to_string())
            }
            "media_play" => res
                .get("title")
                .and_then(Value::as_str)
                .map(|t| format!("playing \"{t}\"")),
            "media_control" => res
                .get("action")
                .and_then(Value::as_str)
                .map(|a| format!("action={a}")),
            "ui_show" => res
                .pointer("/a2uiCard/createSurface/dataModel/title")
                .and_then(Value::as_str)
                .map(|t| format!("shown \"{t}\"")),
            _ => None,
        };
        if let Some(s) = brief.filter(|s| !s.trim().is_empty()) {
            entry["summary"] = json!(s.trim());
        }
    }
    if name == "delegate" && res.get("deduplicated").and_then(Value::as_bool) != Some(true) {
        turn.record_delegate_done(&res);
    }
    if name == "delegate" && should_suppress_media_duck_restore_delegate_result(&res) {
        media_duck.suppress_media_restore();
    }
    turn.tools.push(entry);
    if ok {
        tracing::info!("voice tool call: {name} -> ok");
        if res.get("clearCard").and_then(|v| v.as_bool()) == Some(true) {
            turn.emitted_card = true;
            let _ = c_tx
                .send(Message::Text(json!({ "type": "clear_card" }).to_string().into()))
                .await;
            spawn_display_forward(state, "display_clear_card", json!({}));
        }
        if let Some(card) = state.ui.build_tool_card(&name, &res) {
            turn.emitted_card = true;
            let _ = c_tx.send(Message::Text(card.to_string().into())).await;
            spawn_display_forward(state, "display_show_card", card);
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
        if name == "persona" && res.get("changed").and_then(Value::as_bool) == Some(true) {
            let new_id = res
                .pointer("/persona/id")
                .and_then(Value::as_str)
                .unwrap_or("default")
                .to_string();
            let new_voice = res
                .pointer("/persona/voice")
                .and_then(Value::as_str)
                .unwrap_or(&session.active_voice)
                .to_string();
            let greeting = res
                .get("greeting")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            *active_persona_ts = persona_rx.borrow_and_update().updated_at_ms;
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
                        build_initial_voice_context(
                            state,
                            has_camera,
                            session.context_hint.as_deref(),
                            None,
                        )
                        .await;
                    let upd = build_qwen_session_update(&pv, &new_instructions, &new_tools);
                    let _ = g_out_tx.send(upd.to_string());
                    session.instructions = new_instructions;
                    session.tool_decls = new_tools;
                    session.tool_owners = new_owners;
                    session.active_persona_id = pid;
                    session.active_voice = pv;
                }
                VoiceProvider::Gemini => {
                    if persona_reloads < MAX_PERSONA_RELOADS {
                        return Some(SessionLoopExit::ReloadPersona {
                            announce_greeting: Some(greeting),
                        });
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
        } else if !suppress_media_duck && should_auto_end_session_after_tool(&name, &res) {
            tracing::info!("voice session auto-ending after media playback tool: {name}");
            let _ = c_tx
                .send(Message::Text(
                    json!({ "type": "end_session", "reason": "media_playing" })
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
    None
}

async fn voice_ws_loop(mut client_ws: WebSocket, state: AppState) {
    let Some(start_opts) = wait_for_start_frame(&mut client_ws).await else {
        return;
    };
    let has_camera = start_opts.has_camera;

    let (media_duck, media_probe_rx) = if start_opts.suppress_media_duck {
        (MediaDuckGuard::noop(), None)
    } else {
        let (guard, rx) = MediaDuckGuard::start_with_probe(state.clone());
        (guard, Some(rx))
    };
    let provider = if state.config.uses_qwen_voice() {
        VoiceProvider::Qwen
    } else {
        VoiceProvider::Gemini
    };

    let Some((mut session, mut active_ws)) = connect_initial_session(
        &mut client_ws,
        &state,
        provider,
        has_camera,
        start_opts.context_hint.as_deref(),
        media_probe_rx,
    )
    .await
    else {
        return;
    };

    let (mut c_tx, c_rx) = client_ws.split();
    let _ = c_tx
        .send(Message::Text(
            json!({
                "type": "ready",
                "provider": provider.as_str(),
                "engine": "mayphus",
                "model": session.active_model,
                "voice": session.active_voice,
                "persona": session.active_persona_id,
                "ttsSampleRate": 24000,
                "voiceMode": session.active_persona_id,
                "volume": state.config.volume
            })
            .to_string()
            .into(),
        ))
        .await;
    tracing::info!(
        "voice session ready (provider={}, model={}, voice={}, persona={}, tools={}, googleSearch={}, camera={has_camera})",
        provider.as_str(),
        session.active_model,
        session.active_voice,
        session.active_persona_id,
        session.tool_decls.len(),
        session.enable_google_search,
    );
    let _session_guard = VoiceSessionGuard::enter(state.diagnostics.clone()).await;

    let (mut c_in_rx, client_reader) = spawn_client_reader(c_rx);
    let pending_camera: PendingCameraMap = Arc::new(tokio::sync::Mutex::new(HashMap::new()));
    let session_turns = Arc::new(RwLock::new(Vec::<SessionTurn>::new()));
    let mut persona_rx = state.store.subscribe_persona();
    let mut active_persona_ts: i64 = persona_rx.borrow().updated_at_ms;
    let mut persona_reloads: u8 = 0;
    let mut pending_greeting: Option<(String, String)> = None;
    let mut pending_initial_prompt: Option<String> = start_opts.initial_prompt.clone();
    let mut last_resumption_handle: Option<String> = None;
    let mut resume_attempts: u8 = 0;
    let mut pending_resume_pcm: VecDeque<Vec<u8>> = VecDeque::new();
    let mut pending_resume_bytes: usize = 0;

    loop {
        let (mut g_tx, mut g_rx) = active_ws.split();
        if let Some(prompt) = pending_initial_prompt.take() {
            match provider {
                VoiceProvider::Gemini => {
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
                VoiceProvider::Qwen => {
                    for frame in encode_qwen_text_prompt_frames(&prompt) {
                        let _ = g_tx.send(TgMessage::Text(frame.into())).await;
                    }
                }
            }
        }
        if let Some((pname, greeting)) = pending_greeting.take() {
            if provider == VoiceProvider::Gemini {
                let prompt = build_persona_greeting_prompt(&pname, &greeting);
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
                        Some(ClientInput::SetPersona { role }) => {
                            match state.apply_persona_update(Some(&role), None, false).await {
                                Ok((spec, active, _changed)) => {
                                    active_persona_ts = active.updated_at_ms;
                                    let _ = persona_rx.borrow_and_update();
                                    let (
                                        new_instructions,
                                        new_tools,
                                        new_owners,
                                        new_persona_id,
                                        new_voice,
                                    ) = build_initial_voice_context(
                                        &state,
                                        has_camera,
                                        session.context_hint.as_deref(),
                                        None,
                                    )
                                    .await;
                                    match provider {
                                        VoiceProvider::Qwen => {
                                            let _ = g_out_tx
                                                .send(r#"{"type":"response.cancel"}"#.to_string());
                                            let upd = build_qwen_session_update(
                                                &new_voice,
                                                &new_instructions,
                                                &new_tools,
                                            );
                                            let _ = g_out_tx.send(upd.to_string());
                                            session.instructions = new_instructions;
                                            session.tool_decls = new_tools;
                                            session.tool_owners = new_owners;
                                            session.active_persona_id = new_persona_id;
                                            session.active_voice = new_voice;
                                            let _ = c_tx
                                                .send(Message::Text(
                                                    json!({
                                                        "type": "voice_config",
                                                        "persona": session.active_persona_id,
                                                        "voice": session.active_voice,
                                                    })
                                                    .to_string()
                                                    .into(),
                                                ))
                                                .await;
                                            let prompt = build_persona_greeting_prompt(
                                                &spec.name,
                                                &spec.greeting,
                                            );
                                            for frame in encode_qwen_text_prompt_frames(&prompt) {
                                                let _ = g_out_tx.send(frame);
                                            }
                                        }
                                        VoiceProvider::Gemini => {
                                            if session.active_persona_id != new_persona_id
                                                && persona_reloads < MAX_PERSONA_RELOADS
                                            {
                                                break SessionLoopExit::ReloadPersona {
                                                    announce_greeting: Some(spec.greeting),
                                                };
                                            }
                                            let prompt = build_persona_greeting_prompt(
                                                &spec.name,
                                                &spec.greeting,
                                            );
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
                                            let _ = g_out_tx.send(frame);
                                        }
                                    }
                                }
                                Err(err) => {
                                    tracing::warn!(
                                        "voice client persona switch '{role}' failed: {err}"
                                    );
                                }
                            }
                        }
                        Some(ClientInput::BargeIn) => {
                            if provider == VoiceProvider::Qwen {
                                let _ = g_out_tx.send(r#"{"type":"response.cancel"}"#.to_string());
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
                            .send(Message::Text(json!({ "type": "clear_card" }).to_string().into()))
                            .await;
                        spawn_display_forward(&state, "display_clear_card", json!({}));
                    } else if let Some(card) = res.get("card").cloned() {
                        let _ = c_tx.send(Message::Text(card.to_string().into())).await;
                        spawn_display_forward(&state, "display_show_card", card);
                    }
                }
                _ = persona_rx.changed() => {
                    let cur = persona_rx.borrow_and_update().clone();
                    if cur.id == session.active_persona_id && cur.updated_at_ms == active_persona_ts {
                        continue;
                    }
                    active_persona_ts = cur.updated_at_ms;
                    let (new_instructions, new_tools, new_owners, new_persona_id, new_voice) =
                        build_initial_voice_context(
                            &state,
                            has_camera,
                            session.context_hint.as_deref(),
                            None,
                        )
                        .await;
                    match provider {
                        VoiceProvider::Qwen => {
                            let upd = build_qwen_session_update(&new_voice, &new_instructions, &new_tools);
                            let _ = g_out_tx.send(upd.to_string());
                            session.instructions = new_instructions;
                            session.tool_decls = new_tools;
                            session.tool_owners = new_owners;
                            session.active_persona_id = new_persona_id;
                            session.active_voice = new_voice;
                            let _ = c_tx
                                .send(Message::Text(
                                    json!({
                                        "type": "voice_config",
                                        "persona": session.active_persona_id,
                                        "voice": session.active_voice,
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
                    if let Some(exit) = handle_tool_done(
                        &state,
                        provider,
                        has_camera,
                        start_opts.suppress_media_duck,
                        &mut session,
                        &mut c_tx,
                        &g_out_tx,
                        &mut turn,
                        &media_duck,
                        &mut persona_rx,
                        &mut active_persona_ts,
                        persona_reloads,
                        call_id,
                        name,
                        res,
                    ).await {
                        break exit;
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
                        tool_owners: &session.tool_owners,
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
        flush_uncommitted_turn_on_exit(&state, &mut turn, &session_turns).await;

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
                    build_initial_voice_context(
                        &state,
                        has_camera,
                        session.context_hint.as_deref(),
                        None,
                    )
                    .await;
                let (new_spec, new_active) = state.active_persona();
                tracing::info!(
                    "reloading gemini live session for persona '{new_persona_id}' (voice={new_voice}, reload={persona_reloads}/{MAX_PERSONA_RELOADS})"
                );
                match reconnect_gemini_while_buffering(
                    &state,
                    ReconnectRequest {
                        url: &session.url,
                        voice: &new_voice,
                        instructions: &new_instructions,
                        tool_decls: &new_tools,
                        resume_handle: None,
                        enable_google_search: session.enable_google_search,
                        camera_err_msg: "voice session switching persona",
                    },
                    &mut c_in_rx,
                    &pending_camera,
                    &mut pending_resume_pcm,
                    &mut pending_resume_bytes,
                )
                .await
                {
                    Some(Ok(ws)) => {
                        active_ws = ws;
                        session.instructions = new_instructions;
                        session.tool_decls = new_tools;
                        session.tool_owners = new_owners;
                        session.active_persona_id = new_persona_id;
                        session.active_voice = new_voice;
                        active_persona_ts = new_active.updated_at_ms;
                        last_resumption_handle = None;
                        resume_attempts = 0;
                        let _ = c_tx
                            .send(Message::Text(
                                json!({
                                    "type": "voice_config",
                                    "persona": session.active_persona_id,
                                    "voice": session.active_voice,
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
                match reconnect_gemini_while_buffering(
                    &state,
                    ReconnectRequest {
                        url: &session.url,
                        voice: &session.active_voice,
                        instructions: &session.instructions,
                        tool_decls: &session.tool_decls,
                        resume_handle: Some(&handle),
                        enable_google_search: session.enable_google_search,
                        camera_err_msg: "voice session reconnecting",
                    },
                    &mut c_in_rx,
                    &pending_camera,
                    &mut pending_resume_pcm,
                    &mut pending_resume_bytes,
                )
                .await
                {
                    Some(Ok(ws)) => {
                        active_ws = ws;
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
    if let Some(cur) = state.display.active_card() {
        let kind = cur.get("kind").and_then(Value::as_str).unwrap_or("");
        if !matches!(kind, "standby" | "timer" | "nav" | "") {
            state.display.extend_active_ttl(25);
            let mut ka = json!({ "type": "show_card", "keepAlive": true, "ttlSecs": 25 });
            if let Some(cid) = cur.get("cardId").and_then(Value::as_str) {
                ka["cardId"] = json!(cid);
            }
            let st_bg = state.clone();
            tokio::spawn(async move {
                let owners = {
                    let peers = st_bg.peers.read().await;
                    mayphus::node::pick_display_peers_from_map(
                        &peers,
                        st_bg.config.display_peer.as_deref(),
                    )
                };
                let mut join_set = tokio::task::JoinSet::new();
                for owner in owners {
                    let st = st_bg.clone();
                    let c = ka.clone();
                    join_set.spawn(async move {
                        let _ = mayphus::mesh::call_peer_tool(
                            &st,
                            &owner,
                            "display_show_card",
                            &c,
                        )
                        .await;
                    });
                }
                while join_set.join_next().await.is_some() {}
            });
        }
    }
    let _ = state.store.maintenance(1000);
    let turns = session_turns.read().await.clone();
    spawn_post_session_memory_synthesis(state, turns);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_start_options_defaults_and_call_fields() {
        assert_eq!(parse_start_options(&json!({ "type": "ping" })), None);

        let def = parse_start_options(&json!({ "type": "start" })).unwrap();
        assert!(!def.has_camera);
        assert_eq!(def.context_hint, None);
        assert_eq!(def.initial_prompt, None);
        assert!(!def.suppress_media_duck);

        let full = parse_start_options(&json!({
            "type": "start",
            "capabilities": ["camera"],
            "contextHint": "  Phone call mode  ",
            "initialPrompt": "Say hello briefly.",
            "suppressMediaDuck": true
        }))
        .unwrap();
        assert!(full.has_camera);
        assert_eq!(full.context_hint.as_deref(), Some("Phone call mode"));
        assert_eq!(full.initial_prompt.as_deref(), Some("Say hello briefly."));
        assert!(full.suppress_media_duck);

        let blank = parse_start_options(&json!({
            "type": "start",
            "contextHint": "   ",
            "initialPrompt": ""
        }))
        .unwrap();
        assert_eq!(blank.context_hint, None);
        assert_eq!(blank.initial_prompt, None);
    }

    #[test]
    fn auto_ends_voice_session_only_when_media_starts_or_resumes() {
        // Direct media_play
        assert!(should_auto_end_session_after_tool(
            "media_play",
            &json!({ "ok": true, "title": "Movie" })
        ));
        assert!(!should_auto_end_session_after_tool(
            "media_play",
            &json!({ "ok": false, "error": "not found" })
        ));

        // Direct media_control
        assert!(should_auto_end_session_after_tool(
            "media_control",
            &json!({ "ok": true, "action": "resume" })
        ));
        assert!(should_auto_end_session_after_tool(
            "media_control",
            &json!({ "ok": true, "action": "play_pause", "playing": true })
        ));
        assert!(!should_auto_end_session_after_tool(
            "media_control",
            &json!({ "ok": true, "action": "play_pause", "playing": false })
        ));
        for act in ["pause", "stop", "status", "volume_up"] {
            assert!(!should_auto_end_session_after_tool(
                "media_control",
                &json!({ "ok": true, "action": act })
            ));
        }

        // Delegate chains
        assert!(should_auto_end_session_after_tool(
            "delegate",
            &json!({
                "ok": true,
                "steps": [{ "tool": "media_play", "ok": true }]
            })
        ));
        assert!(!should_auto_end_session_after_tool(
            "delegate",
            &json!({
                "ok": true,
                "steps": [{ "tool": "media_play", "ok": false }]
            })
        ));
        assert!(should_auto_end_session_after_tool(
            "delegate",
            &json!({
                "ok": true,
                "steps": [{ "tool": "media_control", "ok": true, "action": "resume" }]
            })
        ));
        assert!(!should_auto_end_session_after_tool(
            "delegate",
            &json!({
                "ok": true,
                "steps": [
                    { "tool": "media_play", "ok": true },
                    { "tool": "media_control", "ok": true, "action": "pause" }
                ]
            })
        ));
        assert!(!should_auto_end_session_after_tool(
            "delegate",
            &json!({
                "ok": true,
                "steps": [{ "tool": "mcp_homeassistant_turn_on", "ok": true }]
            })
        ));
    }
}
