use super::{
    duck::{should_suppress_media_duck_restore_tool, MediaDuckGuard},
    session::{is_control_only_turn, is_noise_turn, SessionTurn},
    tools::execute_live_tool,
    PendingCameraMap,
};
use mayphus::mesh::{broadcast_and_sync, SyncKind};
use mayphus::node::{now_unix_ms, AppState};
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
    pub(super) mid_director_fired: bool,
    pub(super) mid_director_emitted: Arc<std::sync::atomic::AtomicBool>,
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
            mid_director_fired: false,
            mid_director_emitted: Arc::new(std::sync::atomic::AtomicBool::new(false)),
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
        self.mid_director_fired = false;
        self.mid_director_emitted = Arc::new(std::sync::atomic::AtomicBool::new(false));
    }

    pub(super) fn on_interrupted(&mut self) {
        self.early_director_fired = false;
        self.early_director_emitted = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.mid_director_fired = false;
        self.mid_director_emitted = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.assistant_buf.clear();
        self.tts_started = false;
    }
}

pub(super) fn should_fire_early_director(user_text: &str, is_weather: bool) -> bool {
    if is_weather {
        return true;
    }
    let trimmed = user_text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_lowercase();
    const EXPLICIT_CUES: &[&str] = &[
        "show", "picture", "photo", "draw", "generate", "illustrate", "chart", "graph",
        "diagram", "compare", "display", "screen", "slide", "previous", "go back",
        "显示", "看", "画", "图", "对比", "上一页", "回退", "清屏",
    ];
    if EXPLICIT_CUES.iter().any(|c| lower.contains(c)) {
        return true;
    }
    let word_count = trimmed.split_whitespace().count();
    let char_count = trimmed.chars().count();
    word_count <= 2 && char_count <= 24 && !lower.contains('?') && !lower.contains('？')
}

pub(super) fn has_first_sentence_for_director(assistant_buf: &str) -> bool {
    let trimmed = assistant_buf.trim();
    let len = trimmed.chars().count();
    if len >= 85 {
        return true;
    }
    len >= 42
        && trimmed
            .chars()
            .any(|c| matches!(c, '.' | '!' | '?' | '。' | '！' | '？' | '\n'))
}

fn resolve_turn_user_text(turn: &TurnState) -> String {
    let cur = turn.user_buf.trim();
    if !cur.is_empty() {
        return cur.to_string();
    }
    if let Some((prev_u, ts)) = &turn.pending_user_turn {
        if tokio::time::Instant::now().saturating_duration_since(*ts) < Duration::from_secs(15) {
            return prev_u.clone();
        }
    }
    String::new()
}

pub(super) fn maybe_trigger_mid_speech_director(state: &AppState, turn: &mut TurnState) {
    if turn.emitted_card
        || turn.early_director_fired
        || turn.mid_director_fired
        || is_control_only_turn(&turn.tools)
    {
        return;
    }
    if !has_first_sentence_for_director(&turn.assistant_buf) {
        return;
    }
    let u = resolve_turn_user_text(turn);
    if u.is_empty() {
        return;
    }
    turn.mid_director_fired = true;
    state.ui.spawn_visual_director(
        state.clone(),
        u,
        turn.assistant_buf.trim().to_string(),
        state.display.generation(),
        Some(turn.mid_director_emitted.clone()),
    );
}

pub(super) fn format_tool_action_note(tools: &[Value]) -> Option<String> {
    let mut notes = Vec::new();
    for entry in tools {
        let name = entry.get("name").and_then(Value::as_str).unwrap_or("");
        if name.is_empty() || matches!(name, "end_session" | "voice_mode") {
            continue;
        }
        let ok = entry.get("ok").and_then(Value::as_bool) == Some(true);
        if let Some(summary) = entry
            .get("summary")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            notes.push(format!("{name}: {summary}"));
        } else if name == "delegate" {
            let steps = entry
                .get("steps")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|s| s.get("tool").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default();
            if !steps.is_empty() {
                notes.push(format!("delegate({steps})={}", if ok { "ok" } else { "err" }));
            }
        } else if ok {
            notes.push(format!("{name}=ok"));
        } else {
            notes.push(format!("{name}=err"));
        }
    }
    if notes.is_empty() {
        return None;
    }
    let joined = notes.join("; ");
    Some(mayphus::types::truncate_chars_ellipsis(&joined, 120))
}

pub(super) async fn persist_turn_messages(
    state: &AppState,
    session_turns: &Arc<RwLock<Vec<SessionTurn>>>,
    u: &str,
    a: &str,
    tools: &[Value],
) {
    let has_tools = !tools.is_empty();
    if (u.is_empty() && a.is_empty() && !has_tools) || is_noise_turn(u, a, has_tools) {
        return;
    }
    let saved_assistant = match format_tool_action_note(tools) {
        Some(note) if a.is_empty() => format!("[{note}]"),
        Some(note) if !a.contains(&note) => format!("{a} [{note}]"),
        _ => a.to_string(),
    };
    if !u.is_empty() {
        let _ = state.store.append_message("general", "user", u);
    }
    if !saved_assistant.is_empty() {
        let _ = state
            .store
            .append_message("general", "assistant", &saved_assistant);
    }
    tracing::info!("voice turn: user={u:?} assistant={saved_assistant:?}");
    let st_sync = state.clone();
    tokio::spawn(async move {
        broadcast_and_sync(st_sync, SyncKind::Messages).await;
    });
    let control_only = is_control_only_turn(tools);
    session_turns.write().await.push(SessionTurn {
        user: u.to_string(),
        assistant: saved_assistant,
        control_only,
    });
}

pub(super) async fn flush_uncommitted_turn_on_exit(
    state: &AppState,
    turn: &mut TurnState,
    session_turns: &Arc<RwLock<Vec<SessionTurn>>>,
) {
    let mut u = turn.user_buf.trim().to_string();
    let a = turn.assistant_buf.trim().to_string();
    turn.user_buf.clear();
    turn.assistant_buf.clear();
    if u.is_empty() {
        if let Some((prev_u, ts)) = turn.pending_user_turn.take() {
            if tokio::time::Instant::now().saturating_duration_since(ts) < Duration::from_secs(15) {
                u = prev_u;
            }
        }
    } else {
        turn.pending_user_turn = None;
    }
    let tools = std::mem::take(&mut turn.tools);
    persist_turn_messages(state, session_turns, &u, &a, &tools).await;
    turn.reset_turn();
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
        persist_turn_messages(state, session_turns, &u, &a, &turn.tools).await;
        let control_only = is_control_only_turn(&turn.tools);
        let early_emitted = turn
            .early_director_emitted
            .load(std::sync::atomic::Ordering::Relaxed);
        let mid_emitted = turn
            .mid_director_emitted
            .load(std::sync::atomic::Ordering::Relaxed);
        let is_weather = state.ui.looks_like_weather_query(&u);
        let allow_director = !control_only || is_weather;
        let any_stream_emitted = early_emitted || mid_emitted;
        if !turn.emitted_card
            && allow_director
            && !any_stream_emitted
            && (!turn.mid_director_fired || a.chars().count() >= 55)
        {
            let expected_gen = state.display.generation();
            state.ui.spawn_visual_director(
                state.clone(),
                u,
                a,
                expected_gen,
                None,
            );
        }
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
            let early_u = resolve_turn_user_text(turn);
            let is_weather = !early_u.is_empty() && state.ui.looks_like_weather_query(&early_u);
            if !early_u.is_empty() && should_fire_early_director(&early_u, is_weather) {
                turn.early_director_fired = true;
                state.ui.spawn_visual_director(
                    state.clone(),
                    early_u,
                    String::new(),
                    state.display.generation(),
                    Some(turn.early_director_emitted.clone()),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn early_director_only_fires_for_weather_explicit_cues_or_short_nouns() {
        assert!(should_fire_early_director("What's the weather?", true));
        assert!(should_fire_early_director("Show me a chart of power draw", false));
        assert!(should_fire_early_director("画一只猫", false));
        assert!(should_fire_early_director("cat", false));
        assert!(should_fire_early_director("猫", false));
        assert!(!should_fire_early_director("Why do airplanes stay in the sky?", false));
        assert!(!should_fire_early_director("Tell me something interesting about space", false));
        assert!(!should_fire_early_director("为什么天空是蓝色的？", false));
    }

    #[test]
    fn mid_speech_director_triggers_after_first_sentence() {
        assert!(!has_first_sentence_for_director("Sure, let me"));
        assert!(!has_first_sentence_for_director("Yes."));
        assert!(!has_first_sentence_for_director("That's a great question!"));
        assert!(!has_first_sentence_for_director("好的，我来介绍一下。"));
        assert!(has_first_sentence_for_director(
            "Airplanes fly because wings deflect air downward and create lift."
        ));
        assert!(has_first_sentence_for_director(
            "天空呈现蓝色是因为瑞利散射，短波蓝光比红光更容易在大气中散开，所以我们白天看到的都是蓝天。"
        ));
        assert!(has_first_sentence_for_director(
            "This is a long continuous explanation without punctuation that keeps going past eighty five characters easily"
        ));
    }
}
