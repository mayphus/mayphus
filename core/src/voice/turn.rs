use super::{
    duck::{should_suppress_media_duck_restore_tool, MediaDuckGuard},
    session::{is_control_only_turn, is_noise_turn, SessionTurn},
    tools::execute_live_tool,
    PendingCameraMap,
};
use crate::mesh::{broadcast_and_sync, SyncKind};
use crate::node::{now_unix_ms, AppState};
use axum::extract::ws::{Message, WebSocket};
use futures_util::{stream::SplitSink, SinkExt};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::sync::{mpsc, oneshot, RwLock};

pub(super) struct TurnState {
    pub(super) tts_started: bool,
    pub(super) has_activity: bool,
    pub(super) tools: Vec<Value>,
    pub(super) emitted_card: bool,
    pub(super) early_director_fired: bool,
    pub(super) early_director_emitted: Arc<std::sync::atomic::AtomicBool>,
    pub(super) user_buf: String,
    pub(super) assistant_buf: String,
    pub(super) pending_user_turn: Option<(String, tokio::time::Instant)>,
}

impl TurnState {
    pub(super) fn new() -> Self {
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

    pub(super) fn reset_turn(&mut self) {
        self.has_activity = false;
        self.tools.clear();
        self.emitted_card = false;
        self.early_director_fired = false;
        self.early_director_emitted = Arc::new(std::sync::atomic::AtomicBool::new(false));
    }

    pub(super) fn on_interrupted(&mut self) {
        self.early_director_fired = false;
        self.early_director_emitted = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.assistant_buf.clear();
        self.tts_started = false;
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn finalize_voice_turn(
    state: &AppState,
    c_tx: &mut SplitSink<WebSocket, Message>,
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

pub(super) async fn emit_tts_audio_chunk(
    state: &AppState,
    c_tx: &mut SplitSink<WebSocket, Message>,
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
pub(super) async fn spawn_voice_tool_call(
    state: &AppState,
    c_tx: &mut SplitSink<WebSocket, Message>,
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
