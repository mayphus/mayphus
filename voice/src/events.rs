use super::{
    duck::MediaDuckGuard,
    session::SessionTurn,
    turn::{emit_tts_audio_chunk, finalize_voice_turn, spawn_voice_tool_call, TurnState},
    PendingCameraMap, SessionLoopExit,
};
use mayphus::node::AppState;
use axum::extract::ws::{Message, WebSocket};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use futures_util::{stream::SplitSink, SinkExt};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{mpsc, RwLock};

pub(super) struct EventCtx<'a> {
    pub(super) state: &'a AppState,
    pub(super) c_tx: &'a mut SplitSink<WebSocket, Message>,
    pub(super) turn: &'a mut TurnState,
    pub(super) media_duck: &'a MediaDuckGuard,
    pub(super) pending_camera: &'a PendingCameraMap,
    pub(super) tool_owners: &'a Arc<HashMap<String, String>>,
    pub(super) tool_done_tx: &'a mpsc::UnboundedSender<(String, String, Value)>,
    pub(super) in_flight_tools: &'a mut HashMap<String, tokio::task::JoinHandle<()>>,
    pub(super) cancelled_ids: &'a mut HashSet<String>,
    pub(super) session_turns: &'a Arc<RwLock<Vec<SessionTurn>>>,
    pub(super) session_had_completed_turn: &'a mut bool,
    pub(super) last_resumption_handle: &'a mut Option<String>,
    pub(super) pending_go_away_resume: &'a mut bool,
    pub(super) pending_persona_reload: &'a mut Option<Option<String>>,
    pub(super) quiet_deadline: &'a mut Option<tokio::time::Instant>,
    pub(super) quiet_finish: bool,
    pub(super) has_camera: bool,
    pub(super) resume_attempts: u8,
    pub(super) max_resumes: u8,
}

pub(super) enum EventOutcome {
    Continue,
    Break(SessionLoopExit),
}

pub(super) async fn handle_qwen_event(ev: &Value, ctx: &mut EventCtx<'_>) -> EventOutcome {
    match ev.get("type").and_then(Value::as_str).unwrap_or("") {
        "input_audio_buffer.speech_started" => {
            ctx.state.display.bump_generation();
            if ctx.turn.tts_started {
                ctx.turn.on_interrupted();
                let _ = ctx
                    .c_tx
                    .send(Message::Text(
                        json!({ "type": "tts_end", "interrupted": true })
                            .to_string()
                            .into(),
                    ))
                    .await;
            }
            ctx.turn.has_activity = true;
            let _ = ctx
                .c_tx
                .send(Message::Text(
                    json!({ "type": "speech_started" }).to_string().into(),
                ))
                .await;
        }
        "conversation.item.input_audio_transcription.completed" => {
            if let Some(txt) = ev.get("transcript").and_then(Value::as_str) {
                if !txt.trim().is_empty() {
                    if ctx.turn.user_buf.trim().is_empty() {
                        ctx.turn.last_delegate = None;
                    }
                    if !ctx.turn.user_buf.is_empty() {
                        ctx.turn.user_buf.push(' ');
                    }
                    ctx.turn.user_buf.push_str(txt.trim());
                    ctx.turn.has_activity = true;
                    let _ = ctx
                        .c_tx
                        .send(Message::Text(
                            json!({ "type": "transcript_interim", "text": txt })
                                .to_string()
                                .into(),
                        ))
                        .await;
                }
            }
        }
        "response.audio_transcript.delta" | "response.output_audio_transcript.delta" => {
            if let Some(txt) = ev.get("delta").and_then(Value::as_str) {
                ctx.turn.assistant_buf.push_str(txt);
                if !txt.trim().is_empty() {
                    ctx.turn.has_activity = true;
                    crate::turn::maybe_trigger_mid_speech_director(ctx.state, ctx.turn);
                }
            }
        }
        "response.audio.delta" | "response.output_audio.delta" => {
            if ctx.quiet_finish {
                return EventOutcome::Continue;
            }
            if let Some(data) = ev.get("delta").and_then(Value::as_str) {
                if let Ok(pcm) = B64.decode(data) {
                    ctx.turn.has_activity = true;
                    if !emit_tts_audio_chunk(ctx.state, ctx.c_tx, ctx.turn, pcm).await
                        && !ctx.quiet_finish
                    {
                        return EventOutcome::Break(SessionLoopExit::ClientClosed);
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
                ctx.turn.has_activity = true;
                if ctx.quiet_finish {
                    *ctx.quiet_deadline =
                        Some(tokio::time::Instant::now() + Duration::from_secs(15));
                }
                spawn_voice_tool_call(
                    ctx.state,
                    ctx.turn,
                    ctx.c_tx,
                    ctx.media_duck,
                    ctx.pending_camera,
                    ctx.tool_owners,
                    ctx.tool_done_tx,
                    ctx.in_flight_tools,
                    ctx.has_camera,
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
                    items
                        .iter()
                        .any(|it| it.get("type").and_then(Value::as_str) == Some("function_call"))
                })
                .unwrap_or(false);
            if has_output_fc || !ctx.in_flight_tools.is_empty() {
                return EventOutcome::Continue;
            }
            finalize_voice_turn(
                ctx.state,
                ctx.c_tx,
                ctx.turn,
                ctx.session_turns,
                ctx.session_had_completed_turn,
                false,
            )
            .await;
            if ctx.quiet_finish && ctx.in_flight_tools.is_empty() {
                return EventOutcome::Break(SessionLoopExit::CleanClose);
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
                return EventOutcome::Break(SessionLoopExit::Fatal {
                    code: "qwen_error",
                    message: msg,
                });
            }
            // Non-fatal cancellation / empty-buffer notices must not kill the whole session.
            tracing::warn!("qwen realtime non-fatal error: {ev}");
        }
        _ => {}
    }
    EventOutcome::Continue
}

pub(super) async fn handle_gemini_event(ev: &Value, ctx: &mut EventCtx<'_>) -> EventOutcome {
    if let Some(new_handle) = ev
        .pointer("/sessionResumptionUpdate/newHandle")
        .and_then(|v| v.as_str())
    {
        if !new_handle.trim().is_empty() {
            *ctx.last_resumption_handle = Some(new_handle.to_string());
            tracing::debug!("gemini session resumption handle updated");
        }
    }

    if ev.get("goAway").is_some() {
        tracing::warn!(
            "gemini live goAway received (has_handle={}, tts_started={})",
            ctx.last_resumption_handle.is_some(),
            ctx.turn.tts_started
        );
        if ctx.last_resumption_handle.is_some() && ctx.resume_attempts < ctx.max_resumes {
            if !ctx.turn.tts_started {
                return EventOutcome::Break(SessionLoopExit::Resume {
                    reason: "goAway".into(),
                    is_go_away: true,
                });
            }
            *ctx.pending_go_away_resume = true;
        } else {
            let _ = ctx
                .c_tx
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
                ctx.cancelled_ids.insert(cid.to_string());
                if let Some(handle) = ctx.in_flight_tools.remove(cid) {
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
            ctx.turn.has_activity = true;
        }
        if ctx.quiet_finish {
            *ctx.quiet_deadline = Some(tokio::time::Instant::now() + Duration::from_secs(15));
        }
        for call in calls {
            let call_id = call
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let name = call
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let args = call.get("args").cloned().unwrap_or_else(|| json!({}));
            spawn_voice_tool_call(
                ctx.state,
                ctx.turn,
                ctx.c_tx,
                ctx.media_duck,
                ctx.pending_camera,
                ctx.tool_owners,
                ctx.tool_done_tx,
                ctx.in_flight_tools,
                ctx.has_camera,
                call_id,
                name,
                args,
            )
            .await;
        }
    }

    let Some(sc) = ev.get("serverContent") else {
        return EventOutcome::Continue;
    };
    if sc.get("interrupted").and_then(|v| v.as_bool()) == Some(true) {
        ctx.state.display.bump_generation();
        ctx.turn.on_interrupted();
        ctx.turn.has_activity = true;
        let _ = ctx
            .c_tx
            .send(Message::Text(
                json!({ "type": "tts_end", "interrupted": true })
                    .to_string()
                    .into(),
            ))
            .await;
        let _ = ctx
            .c_tx
            .send(Message::Text(
                json!({ "type": "speech_started" }).to_string().into(),
            ))
            .await;
    }
    if let Some(txt) = sc
        .pointer("/inputTranscription/text")
        .and_then(|v| v.as_str())
    {
        if !txt.trim().is_empty() && ctx.turn.user_buf.trim().is_empty() {
            ctx.turn.last_delegate = None;
        }
        ctx.turn.user_buf.push_str(txt);
        if !txt.trim().is_empty() {
            ctx.turn.has_activity = true;
            let _ = ctx
                .c_tx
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
        ctx.turn.assistant_buf.push_str(txt);
        if !txt.trim().is_empty() {
            crate::turn::maybe_trigger_mid_speech_director(ctx.state, ctx.turn);
        }
    }
    if let Some(parts) = sc.pointer("/modelTurn/parts").and_then(|v| v.as_array()) {
        for p in parts {
            if let Some(data) = p.pointer("/inlineData/data").and_then(|v| v.as_str()) {
                if ctx.quiet_finish {
                    continue;
                }
                if let Ok(pcm) = B64.decode(data) {
                    if !emit_tts_audio_chunk(ctx.state, ctx.c_tx, ctx.turn, pcm).await
                        && !ctx.quiet_finish
                    {
                        return EventOutcome::Break(SessionLoopExit::ClientClosed);
                    }
                }
            }
        }
    }
    if sc.get("turnComplete").and_then(|v| v.as_bool()) == Some(true) {
        let prev_pending = ctx.turn.pending_user_turn.is_some();
        finalize_voice_turn(
            ctx.state,
            ctx.c_tx,
            ctx.turn,
            ctx.session_turns,
            ctx.session_had_completed_turn,
            true,
        )
        .await;
        let defer_record = !prev_pending && ctx.turn.pending_user_turn.is_some();
        if ctx.quiet_finish && !defer_record && ctx.in_flight_tools.is_empty() {
            return EventOutcome::Break(SessionLoopExit::CleanClose);
        }
        if let Some(greeting) = ctx.pending_persona_reload.take() {
            return EventOutcome::Break(SessionLoopExit::ReloadPersona {
                announce_greeting: greeting,
            });
        }
        if *ctx.pending_go_away_resume
            && ctx.last_resumption_handle.is_some()
            && ctx.resume_attempts < ctx.max_resumes
        {
            return EventOutcome::Break(SessionLoopExit::Resume {
                reason: "goAway after turnComplete".into(),
                is_go_away: true,
            });
        }
    }
    EventOutcome::Continue
}
