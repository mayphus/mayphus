use super::{
    audio::decode_pcm16_le,
    build_asr_request, build_llm_request, parse_asr_response,
    sse::{
        build_tts_request, parse_llm_sse_data, parse_tts_sse_data, split_tts_chunks,
        LlmStreamEvent, ToolCallAccumulator,
    },
    standalone_tool_decls, ChatMsg, PipelineConfig,
};
use crate::a2ui::{build_timer_surface, build_weather_surface};
use crate::profile::{
    build_voice_instructions_with_context, build_voice_tool_guidance, AgentProfile,
};
use crate::timers::TimerRecord;
use crate::types::ThreadMessage;
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipelineState {
    Thinking,
    Speaking,
}

/// Synchronous HTTP/SSE transport implemented by platform targets (e.g. ESP-IDF `EspHttpConnection`).
pub trait HttpTransport {
    fn get_text(&mut self, url: &str) -> Result<String, String>;
    fn post_json(
        &mut self,
        url: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> Result<(u16, String), String>;
    /// Stream SSE `data:` payloads to `on_data`. Return `Ok(false)` from callback to stop early.
    fn post_sse(
        &mut self,
        url: &str,
        headers: &[(&str, &str)],
        body: &str,
        on_data: &mut dyn FnMut(&str) -> Result<bool, String>,
    ) -> Result<u16, String>;
}

/// Device callbacks invoked by the shared synchronous ASR -> LLM -> TTS orchestrator.
pub trait PipelineHost {
    fn on_state(&mut self, state: PipelineState);
    fn on_card(&mut self, card: &Value);
    fn on_pcm24k(&mut self, samples: &[i16]) -> bool;
    fn flush_audio(&mut self);
    fn exec_tool(&mut self, name: &str, args: &Value) -> Value;
    fn is_cancelled(&self) -> bool;
    fn on_log(&mut self, msg: &str);
}

pub fn transcribe_wav<T: HttpTransport>(
    http: &mut T,
    cfg: &PipelineConfig,
    wav_bytes: &[u8],
) -> Result<String, String> {
    let url = format!(
        "{}/compatible-mode/v1/chat/completions",
        cfg.base_url.trim_end_matches('/')
    );
    let body = build_asr_request(&cfg.asr_model, wav_bytes);
    let auth = format!("Bearer {}", cfg.api_key.trim());
    let headers = [
        ("Content-Type", "application/json"),
        ("Authorization", auth.as_str()),
    ];
    let (status, resp) = http.post_json(&url, &headers, &body)?;
    if !(200..300).contains(&status) {
        return Err(format!("ASR HTTP {status}: {}", truncate_utf8(&resp, 240)));
    }
    parse_asr_response(&resp)
}

pub fn speak_text<T: HttpTransport, H: PipelineHost>(
    http: &mut T,
    cfg: &PipelineConfig,
    text: &str,
    host: &mut H,
) -> Result<bool, String> {
    let clean = text.trim();
    if clean.is_empty() {
        return Ok(true);
    }
    if host.is_cancelled() {
        return Ok(false);
    }
    let url = format!(
        "{}/api/v1/services/aigc/multimodal-generation/generation",
        cfg.base_url.trim_end_matches('/')
    );
    let body = build_tts_request(&cfg.tts_model, clean, &cfg.voice);
    let auth = format!("Bearer {}", cfg.api_key.trim());
    let headers = [
        ("Content-Type", "application/json"),
        ("Authorization", auth.as_str()),
        ("X-DashScope-SSE", "enable"),
    ];

    host.on_state(PipelineState::Speaking);
    let t0 = std::time::Instant::now();
    let mut ttfa_ms: Option<u128> = None;
    let mut pcm_carry: Option<u8> = None;
    let mut samples: Vec<i16> = Vec::with_capacity(8192);
    let mut cancelled = false;
    let mut chunks = 0usize;

    let status = http.post_sse(&url, &headers, &body, &mut |data| {
        if host.is_cancelled() {
            cancelled = true;
            return Ok(false);
        }
        match parse_tts_sse_data(data) {
            Ok((Some(pcm_bytes), is_done)) => {
                if ttfa_ms.is_none() {
                    ttfa_ms = Some(t0.elapsed().as_millis());
                }
                samples.clear();
                decode_pcm16_le(&pcm_bytes, &mut pcm_carry, &mut samples);
                chunks += 1;
                if !host.on_pcm24k(&samples) {
                    cancelled = true;
                    return Ok(false);
                }
                Ok(!is_done)
            }
            Ok((None, is_done)) => Ok(!is_done),
            Err(e) => {
                host.on_log(&format!("TTS SSE parse error: {e}"));
                Ok(true)
            }
        }
    })?;
    if !(200..300).contains(&status) {
        return Err(format!("TTS HTTP {status}"));
    }
    host.flush_audio();
    host.on_log(&format!(
        "TTS finished ({chunks} chunks, ttfa={}ms, total={}ms)",
        ttfa_ms.unwrap_or(0),
        t0.elapsed().as_millis()
    ));
    Ok(!cancelled)
}

pub fn build_standalone_system_prompt(
    profile: &AgentProfile,
    node_id: &str,
    local_time: &str,
    memories: &[String],
    recent_messages: &[ThreadMessage],
    tool_names: &[&str],
) -> String {
    let mut sys = build_voice_instructions_with_context(
        profile,
        memories,
        recent_messages,
        node_id,
        local_time,
    );
    sys.push_str(&build_voice_tool_guidance(tool_names, false));
    sys
}

pub fn card_from_tool_result(
    name: &str,
    res: &Value,
    now_ms: i64,
    tz_offset_secs: i64,
) -> Option<Value> {
    match name {
        "weather" if res.get("ok").and_then(Value::as_bool) == Some(true) => {
            build_weather_surface(res)
        }
        "timer" => {
            let rec: TimerRecord = serde_json::from_value(res.get("timer")?.clone()).ok()?;
            Some(build_timer_surface(&rec, now_ms, tz_offset_secs, false))
        }
        _ => None,
    }
}

/// Shared standalone ASR-text -> LLM (with tool loop + A2UI cards) -> sentence-chunked TTS turn.
#[allow(clippy::too_many_arguments)]
pub fn run_text_turn<T: HttpTransport, H: PipelineHost>(
    http: &mut T,
    cfg: &PipelineConfig,
    profile: &AgentProfile,
    node_id: &str,
    local_time: &str,
    now_ms: i64,
    tz_offset_secs: i64,
    memories: &[String],
    history: &mut Vec<ChatMsg>,
    user_text: &str,
    host: &mut H,
) -> Result<String, String> {
    let user_text = user_text.trim();
    if user_text.is_empty() {
        return Ok(String::new());
    }
    let has_peer = !cfg.peer_url.trim().is_empty();
    let (tool_decls, tool_names) = standalone_tool_decls(profile, has_peer);
    let sys_prompt =
        build_standalone_system_prompt(profile, node_id, local_time, memories, &[], &tool_names);

    history.push(ChatMsg::user(user_text));
    trim_history(history, cfg.max_history);

    let mut msgs = Vec::with_capacity(history.len() + 1);
    msgs.push(ChatMsg::system(sys_prompt));
    msgs.extend(history.iter().cloned());

    let url = format!(
        "{}/compatible-mode/v1/chat/completions",
        cfg.base_url.trim_end_matches('/')
    );
    let auth = format!("Bearer {}", cfg.api_key.trim());
    let headers = [
        ("Content-Type", "application/json"),
        ("Authorization", auth.as_str()),
    ];

    let mut reply_text = String::new();
    let t_llm = std::time::Instant::now();
    for round in 0..2 {
        host.on_state(PipelineState::Thinking);
        let tools_opt = if round == 0 { Some(&tool_decls) } else { None };
        let body = build_llm_request(&cfg.llm_model, &msgs, cfg.enable_search, tools_opt);
        let mut text = String::new();
        let mut tc_acc = ToolCallAccumulator::default();
        let status = http.post_sse(&url, &headers, &body, &mut |data| {
            match parse_llm_sse_data(data) {
                Ok(events) => {
                    for ev in events {
                        match ev {
                            LlmStreamEvent::TextDelta(d) => text.push_str(&d),
                            LlmStreamEvent::ToolCallDelta {
                                index,
                                id,
                                name,
                                args_chunk,
                            } => tc_acc.apply(index, id, name, &args_chunk),
                            LlmStreamEvent::Done => return Ok(false),
                        }
                    }
                    Ok(true)
                }
                Err(e) => {
                    host.on_log(&format!("LLM SSE parse error: {e}"));
                    Ok(true)
                }
            }
        })?;
        if !(200..300).contains(&status) {
            return Err(format!("LLM HTTP {status}"));
        }
        let tool_calls = tc_acc.finish();
        if tool_calls.is_empty() {
            reply_text = text;
            break;
        }
        host.on_log(&format!("LLM requested {} tool call(s)", tool_calls.len()));
        msgs.push(ChatMsg::assistant_tool_calls(
            ToolCallAccumulator::to_openai_value(&tool_calls),
        ));
        for tc in tool_calls {
            let args: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
            let res = host.exec_tool(&tc.name, &args);
            host.on_log(&format!(
                "tool {} -> {}",
                tc.name,
                truncate_utf8(&res.to_string(), 160)
            ));
            if let Some(card) = card_from_tool_result(&tc.name, &res, now_ms, tz_offset_secs) {
                host.on_card(&card);
            }
            msgs.push(ChatMsg::tool_result(tc.id, tc.name, res.to_string()));
        }
    }
    host.on_log(&format!("LLM done in {}ms", t_llm.elapsed().as_millis()));

    let reply_clean = reply_text.trim().to_string();
    if !reply_clean.is_empty() {
        history.push(ChatMsg::assistant(&reply_clean));
        trim_history(history, cfg.max_history);

        for chunk in split_tts_chunks(&reply_clean, 180) {
            if !speak_text(http, cfg, &chunk, host)? {
                break;
            }
        }
    }
    Ok(reply_clean)
}

fn trim_history(history: &mut Vec<ChatMsg>, max: usize) {
    if history.len() > max {
        let drop_n = history.len() - max;
        history.drain(0..drop_n);
    }
}

pub fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) && end > 0 {
        end -= 1;
    }
    &s[..end]
}
