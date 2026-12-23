use super::duck::MediaDuckGuard;
use super::session::{
    build_initial_voice_context, is_control_only_turn, spawn_post_session_memory_synthesis,
    SessionTurn,
};
use super::tools::{build_tool_card, execute_live_tool};
use super::VoiceSessionGuard;
use crate::node::{scm_ctx, spawn_display_forward, AppState};
use crate::pipeline::{
    build_asr_request, build_llm_request, build_tts_request, encode_wav_16k_mono,
    openai_tools_from_decls, parse_asr_response, parse_llm_sse_data, parse_tts_sse_data,
    split_tts_chunks, ChatMsg, LlmStreamEvent, PipelineConfig, SseLineDecoder,
    ToolCallAccumulator, VadState, VadTracker, FRAME_SAMPLES_20MS, MAX_UTTERANCE_SAMPLES,
};
use crate::scm::{eval_scm_block_with_prog, match_reflex};
use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::time::Duration;

fn pipeline_cfg_from_state(state: &AppState) -> PipelineConfig {
    let enable_search = matches!(
        std::env::var("MAYPHUS_PIPELINE_SEARCH")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes"
    );
    PipelineConfig {
        base_url: state.config.dashscope_base_url.clone(),
        api_key: state.config.dashscope_api_key.clone(),
        asr_model: state.config.pipeline_asr_model.clone(),
        llm_model: state.config.pipeline_llm_model.clone(),
        tts_model: state.config.pipeline_tts_model.clone(),
        voice: state.config.pipeline_voice.clone(),
        peer_url: String::new(),
        peer_token: String::new(),
        enable_search,
        max_history: 12,
    }
}

pub(super) async fn run_pipeline_ws_loop(
    mut client_ws: WebSocket,
    state: AppState,
    has_camera: bool,
) {
    let _media_duck = MediaDuckGuard::start(state.clone());
    let cfg = pipeline_cfg_from_state(&state);
    if cfg.api_key.trim().is_empty() {
        let _ = client_ws
            .send(Message::Text(
                json!({
                    "type": "error",
                    "code": "pipeline_unconfigured",
                    "message": "DASHSCOPE_API_KEY is not configured"
                })
                .to_string()
                .into(),
            ))
            .await;
        return;
    }

    let (prog, instructions, scm_tools, tool_decls, tool_owners, active_mode, effective_speed) =
        build_initial_voice_context(&state, has_camera).await;
    let openai_tools = openai_tools_from_decls(&tool_decls);

    let (mut c_tx, mut c_rx) = client_ws.split();
    let _ = c_tx
        .send(Message::Text(
            json!({
                "type": "ready",
                "provider": "pipeline",
                "engine": "mayphus",
                "omniModel": cfg.llm_model,
                "voice": cfg.voice,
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
        "voice pipeline session ready (asr={}, llm={}, tts={}, tools={})",
        cfg.asr_model,
        cfg.llm_model,
        cfg.tts_model,
        tool_decls.len()
    );
    let _session_guard = VoiceSessionGuard::enter(state.diagnostics.clone()).await;

    let mut history: Vec<ChatMsg> = Vec::new();
    let mut session_turns: Vec<SessionTurn> = Vec::new();
    let mut vad = VadTracker::default();
    let mut utt_pcm: Vec<i16> = Vec::new();
    let mut leftover_pcm: Vec<u8> = Vec::new();

    while let Some(Ok(msg)) = c_rx.next().await {
        match msg {
            Message::Text(txt) => {
                let Ok(v) = serde_json::from_str::<Value>(&txt) else {
                    continue;
                };
                match v.get("type").and_then(Value::as_str) {
                    Some("stop") => break,
                    Some("a2ui_action") => {
                        let name = v.get("name").and_then(Value::as_str).unwrap_or("");
                        let ctx = v.get("context").cloned().unwrap_or_else(|| json!({}));
                        let res = crate::a2ui::execute_a2ui_action(&state, name, &ctx).await;
                        if res.get("clearCard").and_then(Value::as_bool) == Some(true) {
                            let _ = c_tx
                                .send(Message::Text(
                                    json!({ "type": "clear_card" }).to_string().into(),
                                ))
                                .await;
                            spawn_display_forward(&state, "tv_clear_card", json!({}));
                        } else if let Some(card) = res.get("card").cloned() {
                            let _ = c_tx.send(Message::Text(card.to_string().into())).await;
                            spawn_display_forward(&state, "tv_show_card", card);
                        }
                    }
                    _ => {}
                }
            }
            Message::Binary(bin) => {
                leftover_pcm.extend_from_slice(&bin);
                let frame_bytes = FRAME_SAMPLES_20MS * 2;
                let mut flush_utt = false;
                while leftover_pcm.len() >= frame_bytes {
                    let chunk: Vec<u8> = leftover_pcm.drain(..frame_bytes).collect();
                    let mut frame = Vec::with_capacity(FRAME_SAMPLES_20MS);
                    for pair in chunk.chunks_exact(2) {
                        frame.push(i16::from_le_bytes([pair[0], pair[1]]));
                    }
                    if utt_pcm.len() + frame.len() <= MAX_UTTERANCE_SAMPLES {
                        utt_pcm.extend_from_slice(&frame);
                    }
                    match vad.push_frame(&frame) {
                        VadState::Continue => {}
                        VadState::SpeechEnded | VadState::MaxLengthReached => {
                            flush_utt = vad.speech_started();
                            if !flush_utt {
                                utt_pcm.clear();
                                vad = VadTracker::default();
                            }
                            break;
                        }
                        VadState::NoSpeechTimeout => {
                            utt_pcm.clear();
                            vad = VadTracker::default();
                        }
                    }
                }
                if !flush_utt || utt_pcm.is_empty() {
                    continue;
                }
                let wav = encode_wav_16k_mono(&utt_pcm);
                utt_pcm.clear();
                vad = VadTracker::default();

                let user_text = match asr_call(&state.http, &cfg, &wav).await {
                    Ok(t) => t,
                    Err(e) => {
                        tracing::warn!("pipeline ASR failed: {e}");
                        continue;
                    }
                };
                let user_text = user_text.trim().to_string();
                if user_text.is_empty() {
                    continue;
                }
                let _ = c_tx
                    .send(Message::Text(
                        json!({ "type": "transcript_interim", "text": user_text })
                            .to_string()
                            .into(),
                    ))
                    .await;

                let mut turn_tools = Vec::new();
                let mut has_reflex = false;
                if let Some(reflex) = match_reflex(&prog, &user_text) {
                    has_reflex = true;
                    let rid = reflex.id.clone();
                    let body = reflex.body.clone();
                    let prog_bg = prog.clone();
                    let st_bg = state.clone();
                    let _ = c_tx
                        .send(Message::Text(
                            json!({ "type": "reflex", "id": rid }).to_string().into(),
                        ))
                        .await;
                    tokio::spawn(async move {
                        let ctx = scm_ctx(&st_bg, st_bg.config.allow_eval_shell);
                        let _ = eval_scm_block_with_prog(&prog_bg, &body, &[], &ctx).await;
                    });
                }

                history.push(ChatMsg::user(&user_text));
                if history.len() > cfg.max_history {
                    let drop_n = history.len() - cfg.max_history;
                    history.drain(0..drop_n);
                }
                let mut msgs = Vec::with_capacity(history.len() + 1);
                msgs.push(ChatMsg::system(&instructions));
                msgs.extend(history.iter().cloned());

                let mut reply = String::new();
                for round in 0..2 {
                    let tools_opt = if round == 0 { Some(&openai_tools) } else { None };
                    let (txt, tcs) = match llm_sse_call(&state.http, &cfg, &msgs, tools_opt).await {
                        Ok(r) => r,
                        Err(e) => {
                            let _ = c_tx
                                .send(Message::Text(
                                    json!({
                                        "type": "error",
                                        "code": "pipeline_llm_error",
                                        "message": e
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                            break;
                        }
                    };
                    if tcs.is_empty() {
                        reply = txt;
                        break;
                    }
                    msgs.push(ChatMsg::assistant_tool_calls(
                        ToolCallAccumulator::to_openai_value(&tcs),
                    ));
                    for tc in tcs {
                        let args: Value =
                            serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
                        let res = execute_live_tool(&state, &scm_tools, &tool_owners, &tc.name, &args)
                            .await;
                        let ok = res.get("ok").and_then(Value::as_bool) == Some(true);
                        turn_tools.push(json!({ "name": tc.name, "ok": ok }));
                        if ok {
                            if let Some(card) = build_tool_card(&tc.name, &res) {
                                let _ = c_tx.send(Message::Text(card.to_string().into())).await;
                                spawn_display_forward(&state, "tv_show_card", card);
                            }
                        }
                        msgs.push(ChatMsg::tool_result(tc.id, tc.name, res.to_string()));
                    }
                }

                let reply_clean = reply.trim().to_string();
                if !reply_clean.is_empty() {
                    history.push(ChatMsg::assistant(&reply_clean));
                    let _ = c_tx
                        .send(Message::Text(
                            json!({ "type": "tts_start", "sampleRate": 24000 })
                                .to_string()
                                .into(),
                        ))
                        .await;
                    for sentence in split_tts_chunks(&reply_clean, 180) {
                        if let Err(e) = tts_sse_stream(&state.http, &cfg, &sentence, &mut c_tx).await
                        {
                            tracing::warn!("pipeline TTS failed: {e}");
                            break;
                        }
                    }
                    let _ = c_tx
                        .send(Message::Text(
                            json!({ "type": "tts_end", "interrupted": false })
                                .to_string()
                                .into(),
                        ))
                        .await;
                }
                session_turns.push(SessionTurn {
                    user: user_text,
                    assistant: reply_clean,
                    control_only: is_control_only_turn(&turn_tools, has_reflex),
                });
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    if !session_turns.is_empty() {
        spawn_post_session_memory_synthesis(state, session_turns);
    }
}

async fn asr_call(
    http: &reqwest::Client,
    cfg: &PipelineConfig,
    wav: &[u8],
) -> Result<String, String> {
    let url = format!(
        "{}/compatible-mode/v1/chat/completions",
        cfg.base_url.trim_end_matches('/')
    );
    let body = build_asr_request(&cfg.asr_model, wav);
    let resp = http
        .post(&url)
        .timeout(Duration::from_secs(20))
        .bearer_auth(cfg.api_key.trim())
        .header("Content-Type", "application/json")
        .body(body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = resp.status();
    let txt = resp.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!("ASR HTTP {status}: {txt}"));
    }
    parse_asr_response(&txt)
}

async fn llm_sse_call(
    http: &reqwest::Client,
    cfg: &PipelineConfig,
    msgs: &[ChatMsg],
    tools: Option<&Value>,
) -> Result<(String, Vec<crate::pipeline::AccumulatedToolCall>), String> {
    let url = format!(
        "{}/compatible-mode/v1/chat/completions",
        cfg.base_url.trim_end_matches('/')
    );
    let body = build_llm_request(&cfg.llm_model, msgs, cfg.enable_search, tools);
    let mut resp = http
        .post(&url)
        .timeout(Duration::from_secs(30))
        .bearer_auth(cfg.api_key.trim())
        .header("Content-Type", "application/json")
        .body(body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        let status = resp.status();
        let err = resp.text().await.unwrap_or_default();
        return Err(format!("LLM HTTP {status}: {err}"));
    }

    let mut dec = SseLineDecoder::default();
    let mut text = String::new();
    let mut acc = ToolCallAccumulator::default();
    let mut done = false;
    while !done {
        let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? else {
            break;
        };
        for line in dec.push_str(&String::from_utf8_lossy(&chunk)) {
            if let Ok(events) = parse_llm_sse_data(&line) {
                for ev in events {
                    match ev {
                        LlmStreamEvent::TextDelta(d) => text.push_str(&d),
                        LlmStreamEvent::ToolCallDelta {
                            index,
                            id,
                            name,
                            args_chunk,
                        } => acc.apply(index, id, name, &args_chunk),
                        LlmStreamEvent::Done => done = true,
                    }
                }
            }
        }
    }
    Ok((text, acc.finish()))
}

async fn tts_sse_stream(
    http: &reqwest::Client,
    cfg: &PipelineConfig,
    text: &str,
    c_tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
) -> Result<(), String> {
    let url = format!(
        "{}/api/v1/services/aigc/multimodal-generation/generation",
        cfg.base_url.trim_end_matches('/')
    );
    let body = build_tts_request(&cfg.tts_model, text, &cfg.voice);
    let mut resp = http
        .post(&url)
        .timeout(Duration::from_secs(30))
        .bearer_auth(cfg.api_key.trim())
        .header("Content-Type", "application/json")
        .header("X-DashScope-SSE", "enable")
        .body(body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        let status = resp.status();
        let err = resp.text().await.unwrap_or_default();
        return Err(format!("TTS HTTP {status}: {err}"));
    }

    let mut dec = SseLineDecoder::default();
    let mut done = false;
    while !done {
        let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? else {
            break;
        };
        for line in dec.push_str(&String::from_utf8_lossy(&chunk)) {
            match parse_tts_sse_data(&line) {
                Ok((Some(pcm), is_done)) => {
                    if c_tx.send(Message::Binary(pcm.into())).await.is_err() {
                        return Ok(());
                    }
                    if is_done {
                        done = true;
                        break;
                    }
                }
                Ok((None, is_done)) => {
                    if is_done {
                        done = true;
                        break;
                    }
                }
                Err(e) => tracing::warn!("pipeline TTS SSE parse error: {e}"),
            }
        }
    }
    Ok(())
}
