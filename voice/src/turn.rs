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

const DUPLICATE_DELEGATE_WINDOW: Duration = Duration::from_secs(8);

pub(super) fn delegate_tasks_duplicate(a: &str, b: &str) -> bool {
    let normalize = |s: &str| -> String {
        s.to_lowercase()
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || ('\u{4e00}'..='\u{9fff}').contains(&c) {
                    c
                } else {
                    ' '
                }
            })
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let na = normalize(a);
    let nb = normalize(b);
    if na.is_empty() || nb.is_empty() {
        return false;
    }
    if na == nb {
        return true;
    }
    let ta: std::collections::HashSet<&str> = na.split_whitespace().collect();
    let tb: std::collections::HashSet<&str> = nb.split_whitespace().collect();
    if ta.len() >= 2 && tb.len() >= 2 {
        let inter = ta.intersection(&tb).count();
        let union = ta.union(&tb).count();
        return union > 0 && inter * 3 >= union * 2;
    }
    false
}

pub(super) struct TurnState {
    pub(super) tts_started: bool,
    pub(super) has_activity: bool,
    pub(super) tools: Vec<Value>,
    pub(super) emitted_card: bool,
    pub(super) director_fired: bool,
    pub(super) user_buf: String,
    pub(super) assistant_buf: String,
    pub(super) pending_user_turn: Option<(String, tokio::time::Instant)>,
    pub(super) last_delegate: Option<(String, tokio::time::Instant, Option<Value>)>,
}

impl TurnState {
    pub(super) fn new() -> Self {
        Self {
            tts_started: false,
            has_activity: false,
            tools: Vec::new(),
            emitted_card: false,
            director_fired: false,
            user_buf: String::new(),
            assistant_buf: String::new(),
            pending_user_turn: None,
            last_delegate: None,
        }
    }

    pub(super) fn reset_turn(&mut self) {
        self.has_activity = false;
        self.tools.clear();
        self.emitted_card = false;
        self.director_fired = false;
    }

    pub(super) fn on_interrupted(&mut self) {
        self.director_fired = false;
        self.assistant_buf.clear();
        self.tts_started = false;
    }

    pub(super) fn check_duplicate_delegate(&self, task: &str) -> Option<Value> {
        let (prev_task, started_at, cached_res) = self.last_delegate.as_ref()?;
        if tokio::time::Instant::now().saturating_duration_since(*started_at)
            >= DUPLICATE_DELEGATE_WINDOW
        {
            return None;
        }
        if !delegate_tasks_duplicate(prev_task, task) {
            return None;
        }
        let mut out = cached_res.clone().unwrap_or_else(|| {
            json!({
                "ok": true,
                "summary": "Already running the same request.",
            })
        });
        if let Some(obj) = out.as_object_mut() {
            obj.insert("deduplicated".into(), json!(true));
            obj.insert(
                "note".into(),
                json!("Already handled; do not call delegate again for this request."),
            );
        }
        Some(out)
    }

    pub(super) fn record_delegate_start(&mut self, task: &str) {
        self.last_delegate = Some((task.trim().to_string(), tokio::time::Instant::now(), None));
    }

    pub(super) fn record_delegate_done(&mut self, res: &Value) {
        if res.get("ok").and_then(Value::as_bool) == Some(true) {
            if let Some((_, ts, cached)) = self.last_delegate.as_mut() {
                *ts = tokio::time::Instant::now();
                *cached = Some(res.clone());
            }
        } else {
            self.last_delegate = None;
        }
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
    if len >= 56 {
        return true;
    }
    len >= 28
        && trimmed
            .chars()
            .any(|c| matches!(c, '.' | '!' | '?' | '。' | '！' | '？' | '\n' | ';' | '；' | '—'))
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
    if turn.emitted_card || turn.director_fired || is_control_only_turn(&turn.tools) {
        return;
    }
    if !has_first_sentence_for_director(&turn.assistant_buf) {
        return;
    }
    let u = resolve_turn_user_text(turn);
    if u.is_empty() {
        return;
    }
    turn.director_fired = true;
    state.ui.spawn_visual_director(
        state.clone(),
        u,
        turn.assistant_buf.trim().to_string(),
        state.display.generation(),
        None,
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
        let is_weather = state.ui.looks_like_weather_query(&u);
        let allow_director = !control_only || is_weather;
        if !turn.emitted_card && allow_director && !turn.director_fired {
            turn.director_fired = true;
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
        if !turn.emitted_card && !turn.director_fired && !is_control_only_turn(&turn.tools) {
            let early_u = resolve_turn_user_text(turn);
            let is_weather = !early_u.is_empty() && state.ui.looks_like_weather_query(&early_u);
            if !early_u.is_empty() && should_fire_early_director(&early_u, is_weather) {
                turn.director_fired = true;
                state.ui.spawn_visual_director(
                    state.clone(),
                    early_u,
                    String::new(),
                    state.display.generation(),
                    None,
                );
            }
        }
    }
    c_tx.send(Message::Binary(pcm.into())).await.is_ok()
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn spawn_voice_tool_call(
    state: &AppState,
    turn: &mut TurnState,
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
    if name == "delegate" {
        let task = args.get("task").and_then(Value::as_str).unwrap_or("");
        if let Some(dup_res) = turn.check_duplicate_delegate(task) {
            tracing::info!("voice tool call: deduplicated repeat delegate");
            let _ = tool_done_tx.send((call_id, name, dup_res));
            return;
        }
        turn.record_delegate_start(task);
    }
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
    let remote_cam_requested = args
        .get("camera")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some_and(|c| !c.eq_ignore_ascii_case(&state.config.node_id));
    // Prefer the unified CameraModule (`camera_capture` + vision LLM) whenever this node owns a
    // local `camera_capture` tool and has a configured vision LLM, so Gemini Live receives a
    // crisp factual description directly in `toolResponse` instead of relying on `realtimeInput.video`.
    let use_unified_camera_module =
        state.has_local_tool("camera_capture") && state.config.text_llm_config().is_configured();
    let handle = if name_bg == "camera_look"
        && has_camera
        && !remote_cam_requested
        && !use_unified_camera_module
    {
        let facing = args
            .get("facing")
            .and_then(|v| v.as_str())
            .unwrap_or("back");
        let zoom = args
            .get("zoom")
            .and_then(|v| v.as_f64())
            .unwrap_or(1.0)
            .clamp(1.0, 4.0);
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
                    "zoom": zoom,
                })
                .to_string()
                .into(),
            ))
            .await;
        let pending_bg = pending_camera.clone();
        tokio::spawn(async move {
            let res = match tokio::time::timeout(Duration::from_secs(9), img_rx).await {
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
        assert!(should_fire_early_director("Draw a cat", false));
        assert!(should_fire_early_director("cat", false));
        assert!(should_fire_early_director("dog", false));
        assert!(!should_fire_early_director("Why do airplanes stay in the sky?", false));
        assert!(!should_fire_early_director("Tell me something interesting about space", false));
        assert!(!should_fire_early_director("Why is the sky blue?", false));
    }

    #[test]
    fn mid_speech_director_triggers_after_first_sentence() {
        assert!(!has_first_sentence_for_director("Sure, let me"));
        assert!(!has_first_sentence_for_director("Sure, one second."));
        assert!(!has_first_sentence_for_director("Yes."));
        assert!(!has_first_sentence_for_director("That's a great question!"));
        assert!(!has_first_sentence_for_director("Okay, let me explain."));
        assert!(has_first_sentence_for_director(
            "It travels through the dark, over twenty-five billion kilometers"
        ));
        assert!(has_first_sentence_for_director(
            "Airplanes fly because wings deflect air downward and create lift."
        ));
        assert!(has_first_sentence_for_director(
            "The sky appears blue due to Rayleigh scattering, which scatters shorter blue wavelengths more strongly."
        ));
        assert!(has_first_sentence_for_director(
            "This is a long continuous explanation without punctuation that keeps going past eighty five characters easily"
        ));
    }

    #[test]
    fn deduplicates_repeat_delegate_tasks_without_blocking_distinct_tasks() {
        assert!(delegate_tasks_duplicate(
            "Turn off the light and play Sarah and Duck.",
            "turn off the light and play sarah and duck"
        ));
        assert!(delegate_tasks_duplicate(
            "Turn off the desk lamp and play Sarah and Duck",
            "turn off desk lamp and play Sarah and Duck now"
        ));
        assert!(!delegate_tasks_duplicate(
            "Turn off the light and play Sarah and Duck",
            "Stop playing media"
        ));
        assert!(!delegate_tasks_duplicate("", ""));

        let mut turn = TurnState::new();
        assert!(turn.check_duplicate_delegate("Play Sarah and Duck").is_none());
        turn.record_delegate_start("Play Sarah and Duck");
        let inflight = turn
            .check_duplicate_delegate("play sarah and duck")
            .expect("in-flight duplicate");
        assert_eq!(inflight["deduplicated"], true);
        assert_eq!(inflight["ok"], true);

        turn.record_delegate_done(&json!({ "ok": true, "summary": "Playing S02E22." }));
        let done = turn
            .check_duplicate_delegate("Play Sarah and Duck.")
            .expect("completed duplicate");
        assert_eq!(done["deduplicated"], true);
        assert_eq!(done["summary"], "Playing S02E22.");

        // Distinct tasks still run.
        assert!(turn.check_duplicate_delegate("Turn on the desk lamp").is_none());

        // Real failures clear the cache so retries are allowed.
        turn.record_delegate_done(&json!({ "ok": false, "error": "timeout" }));
        assert!(turn.check_duplicate_delegate("Play Sarah and Duck").is_none());
    }
}
