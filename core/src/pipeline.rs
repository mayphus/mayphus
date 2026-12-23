use crate::a2ui::{build_timer_surface, build_weather_surface};
use crate::config::{
    DEFAULT_DASHSCOPE_BASE_URL, DEFAULT_PIPELINE_ASR_MODEL, DEFAULT_PIPELINE_LLM_MODEL,
    DEFAULT_PIPELINE_TTS_MODEL, DEFAULT_PIPELINE_VOICE,
};
use crate::scm::{
    build_voice_instructions_with_context, build_voice_tool_guidance, match_reflex, ScmProgram,
    ScmReflex, Sexp,
};
use crate::timers::TimerRecord;
use crate::types::ThreadMessage;
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const MIC_SAMPLE_RATE: u32 = 16_000;
pub const SPK_SAMPLE_RATE: u32 = 24_000;
pub const FRAME_SAMPLES_20MS: usize = 320;
pub const MAX_UTTERANCE_SAMPLES: usize = (MIC_SAMPLE_RATE as usize) * 10; // 10 s = 320 KB PCM16

#[derive(Debug, Clone)]
pub struct PipelineConfig {
    pub base_url: String,
    pub api_key: String,
    pub asr_model: String,
    pub llm_model: String,
    pub tts_model: String,
    pub voice: String,
    pub peer_url: String,
    pub peer_token: String,
    pub enable_search: bool,
    pub max_history: usize,
}

impl Default for PipelineConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_DASHSCOPE_BASE_URL.into(),
            api_key: String::new(),
            asr_model: DEFAULT_PIPELINE_ASR_MODEL.into(),
            llm_model: DEFAULT_PIPELINE_LLM_MODEL.into(),
            tts_model: DEFAULT_PIPELINE_TTS_MODEL.into(),
            voice: DEFAULT_PIPELINE_VOICE.into(),
            peer_url: String::new(),
            peer_token: String::new(),
            enable_search: false,
            max_history: 12,
        }
    }
}

/// Encode mono 16-bit PCM @ 16 kHz into a standard 44-byte RIFF/WAVE payload.
pub fn encode_wav_16k_mono(pcm: &[i16]) -> Vec<u8> {
    let data_bytes = (pcm.len() * 2) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);
    let byte_rate = MIC_SAMPLE_RATE * 2;
    let mut out = Vec::with_capacity(44 + pcm.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&MIC_SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in pcm {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// Strip the leading 44-byte RIFF/WAVE header emitted on chunk 1 of DashScope `qwen3-tts-flash` SSE.
pub fn strip_wav_header_if_present(chunk: &[u8]) -> &[u8] {
    if chunk.len() >= 44 && &chunk[0..4] == b"RIFF" && &chunk[8..12] == b"WAVE" {
        &chunk[44..]
    } else {
        chunk
    }
}

/// Convert little-endian PCM16 bytes into `i16` samples, carrying over an odd trailing byte if any.
pub fn decode_pcm16_le(bytes: &[u8], carry: &mut Option<u8>, out: &mut Vec<i16>) {
    let mut i = 0;
    if let Some(prev) = carry.take() {
        if let Some(&first) = bytes.first() {
            out.push(i16::from_le_bytes([prev, first]));
            i = 1;
        } else {
            *carry = Some(prev);
            return;
        }
    }
    while i + 1 < bytes.len() {
        out.push(i16::from_le_bytes([bytes[i], bytes[i + 1]]));
        i += 2;
    }
    if i < bytes.len() {
        *carry = Some(bytes[i]);
    }
}

pub fn frame_rms(frame: &[i16]) -> u32 {
    if frame.is_empty() {
        return 0;
    }
    let sum: u64 = frame.iter().map(|&s| (s as i64 * s as i64) as u64).sum();
    ((sum / frame.len() as u64) as f64).sqrt() as u32
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VadState {
    Continue,
    SpeechEnded,
    NoSpeechTimeout,
    MaxLengthReached,
}

/// Lightweight energy VAD for 20 ms frames (320 samples @ 16 kHz).
#[derive(Debug, Clone)]
pub struct VadTracker {
    pub rms_threshold: u32,
    pub onset_frames_required: u32,
    pub silence_hangover_frames: u32,
    pub no_speech_timeout_frames: u32,
    pub max_frames: u32,
    total_frames: u32,
    consecutive_loud: u32,
    consecutive_silent: u32,
    speech_started: bool,
}

impl Default for VadTracker {
    fn default() -> Self {
        Self {
            rms_threshold: 450,
            onset_frames_required: 3,
            silence_hangover_frames: 25,
            no_speech_timeout_frames: 200,
            max_frames: 500,
            total_frames: 0,
            consecutive_loud: 0,
            consecutive_silent: 0,
            speech_started: false,
        }
    }
}

impl VadTracker {
    pub fn speech_started(&self) -> bool {
        self.speech_started
    }

    pub fn push_frame(&mut self, frame: &[i16]) -> VadState {
        self.total_frames += 1;
        let rms = frame_rms(frame);
        if rms >= self.rms_threshold {
            self.consecutive_loud += 1;
            self.consecutive_silent = 0;
            if !self.speech_started && self.consecutive_loud >= self.onset_frames_required {
                self.speech_started = true;
            }
        } else {
            self.consecutive_loud = 0;
            self.consecutive_silent += 1;
        }

        if self.total_frames >= self.max_frames {
            return VadState::MaxLengthReached;
        }
        if self.speech_started {
            if self.consecutive_silent >= self.silence_hangover_frames {
                return VadState::SpeechEnded;
            }
        } else if self.total_frames >= self.no_speech_timeout_frames {
            return VadState::NoSpeechTimeout;
        }
        VadState::Continue
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatMsg {
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Value>,
}

impl ChatMsg {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".into(),
            content: Some(content.into()),
            tool_call_id: None,
            name: None,
            tool_calls: None,
        }
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".into(),
            content: Some(content.into()),
            tool_call_id: None,
            name: None,
            tool_calls: None,
        }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".into(),
            content: Some(content.into()),
            tool_call_id: None,
            name: None,
            tool_calls: None,
        }
    }
    pub fn assistant_tool_calls(tool_calls: Value) -> Self {
        Self {
            role: "assistant".into(),
            content: None,
            tool_call_id: None,
            name: None,
            tool_calls: Some(tool_calls),
        }
    }
    pub fn tool_result(
        id: impl Into<String>,
        name: impl Into<String>,
        content: impl Into<String>,
    ) -> Self {
        Self {
            role: "tool".into(),
            content: Some(content.into()),
            tool_call_id: Some(id.into()),
            name: Some(name.into()),
            tool_calls: None,
        }
    }
}

pub fn build_asr_request(model: &str, wav_bytes: &[u8]) -> String {
    let b64 = B64.encode(wav_bytes);
    let data_url = format!("data:audio/wav;base64,{b64}");
    json!({
        "model": model,
        "messages": [{
            "role": "user",
            "content": [{
                "type": "input_audio",
                "input_audio": { "data": data_url }
            }]
        }]
    })
    .to_string()
}

pub fn parse_asr_response(body: &str) -> Result<String, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("ASR JSON error: {e}"))?;
    if let Some(err) = v.pointer("/error/message").and_then(Value::as_str) {
        return Err(format!("ASR error: {err}"));
    }
    Ok(v.pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string())
}

pub fn standalone_tool_decls(prog: &ScmProgram, has_peer: bool) -> (Value, Vec<&'static str>) {
    let mut tools = Vec::new();
    let mut names = Vec::new();
    if prog.tool_allowed("timer") {
        names.push("timer");
        tools.push(json!({
            "type": "function",
            "function": {
                "name": "timer",
                "description": "Manage countdown timers, alarms, and reminders on this device. Actions: set, list, cancel.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["set", "list", "cancel"] },
                        "kind": { "type": "string", "enum": ["timer", "alarm", "reminder"] },
                        "label": { "type": "string", "description": "Short label, e.g. 喝水 or Tea" },
                        "in_seconds": { "type": "integer", "description": "Duration in seconds for set" },
                        "query": { "type": "string", "description": "Label or 'all' for cancel" }
                    },
                    "required": ["action"]
                }
            }
        }));
    }
    if prog.tool_allowed("weather") {
        names.push("weather");
        tools.push(json!({
            "type": "function",
            "function": {
                "name": "weather",
                "description": "Get current weather and today/tomorrow high/low temperature for a city.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "city": { "type": "string", "description": "City name, e.g. Hangzhou" }
                    }
                }
            }
        }));
    }
    if prog.tool_allowed("memory_write") {
        names.push("memory_write");
        tools.push(json!({
            "type": "function",
            "function": {
                "name": "memory_write",
                "description": "Save a concise durable fact or preference about the user to device memory.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "note": { "type": "string", "description": "Concise fact to remember" }
                    },
                    "required": ["note"]
                }
            }
        }));
    }
    if has_peer && prog.tool_allowed("tv_control") {
        names.push("tv_control");
        tools.push(json!({
            "type": "function",
            "function": {
                "name": "tv_control",
                "description": "Control TV power (CEC), media playback, volume, or query status/library on pi-tv.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "action": {
                            "type": "string",
                            "enum": [
                                "pause", "resume", "play_pause", "stop", "next",
                                "mute", "volume_up", "volume_down",
                                "power_on", "power_off", "status", "library"
                            ]
                        }
                    },
                    "required": ["action"]
                }
            }
        }));
    }
    if has_peer && prog.tool_allowed("tv_play") {
        names.push("tv_play");
        tools.push(json!({
            "type": "function",
            "function": {
                "name": "tv_play",
                "description": "Play video, shows, or music fullscreen on the TV (pi-tv). Searches local library first, then YouTube.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Show, video, or music search query" },
                        "url": { "type": "string", "description": "Optional direct media URL" }
                    }
                }
            }
        }));
    }
    if has_peer && prog.tool_allowed("delegate") {
        names.push("delegate");
        tools.push(json!({
            "type": "function",
            "function": {
                "name": "delegate",
                "description": "Delegate smart-home control (Home Assistant/MCP), cross-device actions, or multi-step queries to the hub reasoning backend. Returns a concise spoken summary.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "task": { "type": "string", "description": "Clear natural-language task description" }
                    },
                    "required": ["task"]
                }
            }
        }));
    }
    (Value::Array(tools), names)
}

/// Extract a direct `(peer-call "tool" (dict "k" "v" ...))` action from a `.scm` reflex body.
pub fn extract_reflex_peer_call(reflex: &ScmReflex) -> Option<(String, Value)> {
    fn walk(expr: &Sexp) -> Option<(String, Value)> {
        let Sexp::List(items) = expr else {
            return None;
        };
        if let Some(Sexp::Atom(head)) = items.first() {
            if head == "peer-call" {
                let tool = match items.get(1) {
                    Some(Sexp::Str(s)) | Some(Sexp::Atom(s)) => s.clone(),
                    _ => return None,
                };
                let mut map = serde_json::Map::new();
                if let Some(Sexp::List(dict_items)) = items.get(2) {
                    if matches!(dict_items.first(), Some(Sexp::Atom(d)) if d == "dict") {
                        let mut i = 1;
                        while i + 1 < dict_items.len() {
                            let k = match &dict_items[i] {
                                Sexp::Str(s) | Sexp::Atom(s) => s.clone(),
                                _ => break,
                            };
                            let v = match &dict_items[i + 1] {
                                Sexp::Str(s) => Value::String(s.clone()),
                                Sexp::Atom(a) => {
                                    if a == "true" {
                                        Value::Bool(true)
                                    } else if a == "false" {
                                        Value::Bool(false)
                                    } else if let Ok(n) = a.parse::<i64>() {
                                        Value::Number(n.into())
                                    } else {
                                        Value::String(a.clone())
                                    }
                                }
                                _ => Value::Null,
                            };
                            map.insert(k, v);
                            i += 2;
                        }
                    }
                }
                return Some((tool, Value::Object(map)));
            }
        }
        for sub in items {
            if let Some(found) = walk(sub) {
                return Some(found);
            }
        }
        None
    }

    for expr in &reflex.body {
        if let Some(found) = walk(expr) {
            return Some(found);
        }
    }
    None
}

/// Invoke a tool on a Mayphus hub peer via `POST {peer_url}/api/tools/call`.
pub fn call_peer_tool<T: HttpTransport>(
    http: &mut T,
    peer_url: &str,
    peer_token: &str,
    tool: &str,
    args: &Value,
) -> Value {
    let base = peer_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return json!({ "ok": false, "error": "no peer_url configured" });
    }
    let url = format!("{base}/api/tools/call");
    let body = json!({ "tool": tool, "args": args }).to_string();
    let tok = peer_token.trim();
    let auth_header;
    let headers: Vec<(&str, &str)> = if tok.is_empty() {
        vec![("Content-Type", "application/json")]
    } else {
        auth_header = format!("Bearer {tok}");
        vec![
            ("Content-Type", "application/json"),
            ("Authorization", auth_header.as_str()),
        ]
    };
    match http.post_json(&url, &headers, &body) {
        Ok((status, resp)) if (200..300).contains(&status) => {
            serde_json::from_str::<Value>(&resp).unwrap_or_else(|e| {
                json!({ "ok": false, "error": format!("peer json error: {e}") })
            })
        }
        Ok((status, resp)) => {
            json!({ "ok": false, "error": format!("peer HTTP {status}: {}", truncate_utf8(&resp, 160)) })
        }
        Err(e) => json!({ "ok": false, "error": format!("peer request failed: {e}") }),
    }
}

/// Pull active durable memories from a Mayphus hub peer via `POST {peer_url}/api/sync/memories`.
pub fn pull_peer_memories<T: HttpTransport>(
    http: &mut T,
    peer_url: &str,
    peer_token: &str,
    limit: usize,
) -> Result<Vec<String>, String> {
    let base = peer_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("no peer_url configured".into());
    }
    let url = format!("{base}/api/sync/memories");
    let body = r#"{"records":[],"sinceMs":0}"#;
    let tok = peer_token.trim();
    let auth_header;
    let headers: Vec<(&str, &str)> = if tok.is_empty() {
        vec![("Content-Type", "application/json")]
    } else {
        auth_header = format!("Bearer {tok}");
        vec![
            ("Content-Type", "application/json"),
            ("Authorization", auth_header.as_str()),
        ]
    };
    let (status, resp) = http.post_json(&url, &headers, body)?;
    if !(200..300).contains(&status) {
        return Err(format!(
            "peer /api/sync/memories HTTP {status}: {}",
            truncate_utf8(&resp, 160)
        ));
    }
    let v: Value =
        serde_json::from_str(&resp).map_err(|e| format!("peer memories json error: {e}"))?;
    let Some(records) = v.get("records").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let cap = limit.max(1);
    let mut seen = std::collections::HashSet::new();
    let mut notes = Vec::new();
    for rec in records.iter().rev() {
        if rec.get("deletedAtMs").is_some_and(|d| !d.is_null()) {
            continue;
        }
        let note = rec.get("note").and_then(Value::as_str).unwrap_or("").trim();
        if note.is_empty() {
            continue;
        }
        let key = note.to_lowercase();
        if seen.insert(key) {
            notes.push(note.to_string());
            if notes.len() >= cap {
                break;
            }
        }
    }
    notes.reverse();
    Ok(notes)
}

/// Convert Mayphus/Gemini-style uppercase JSON schema tool declarations into OpenAI `tools` format.
pub fn openai_tools_from_decls(decls: &[Value]) -> Value {
    fn lower_types(v: &Value) -> Value {
        match v {
            Value::Object(map) => {
                let mut out = serde_json::Map::new();
                for (k, val) in map {
                    if k == "type" {
                        if let Some(s) = val.as_str() {
                            out.insert(k.clone(), Value::String(s.to_ascii_lowercase()));
                            continue;
                        }
                    }
                    out.insert(k.clone(), lower_types(val));
                }
                Value::Object(out)
            }
            Value::Array(arr) => Value::Array(arr.iter().map(lower_types).collect()),
            other => other.clone(),
        }
    }

    Value::Array(
        decls
            .iter()
            .filter_map(|d| {
                let name = d.get("name")?.as_str()?;
                let desc = d.get("description").and_then(Value::as_str).unwrap_or("");
                let params = d
                    .get("parameters")
                    .map(lower_types)
                    .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
                Some(json!({
                    "type": "function",
                    "function": {
                        "name": name,
                        "description": desc,
                        "parameters": params
                    }
                }))
            })
            .collect(),
    )
}

pub fn build_llm_request(
    model: &str,
    messages: &[ChatMsg],
    enable_search: bool,
    tools: Option<&Value>,
) -> String {
    let mut payload = json!({
        "model": model,
        "messages": messages,
        "stream": true,
        "enable_thinking": false,
        "temperature": 0.4,
        "max_tokens": 180,
    });
    if enable_search {
        payload["enable_search"] = json!(true);
    }
    if let Some(t) = tools {
        if t.as_array().map(|a| !a.is_empty()).unwrap_or(false) {
            payload["tools"] = t.clone();
        }
    }
    payload.to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LlmStreamEvent {
    TextDelta(String),
    ToolCallDelta {
        index: usize,
        id: Option<String>,
        name: Option<String>,
        args_chunk: String,
    },
    Done,
}

#[derive(Debug, Default)]
pub struct SseLineDecoder {
    buf: String,
}

impl SseLineDecoder {
    pub fn push_str(&mut self, chunk: &str) -> Vec<String> {
        self.buf.push_str(chunk);
        let mut out = Vec::new();
        while let Some(pos) = self.buf.find('\n') {
            let line = self.buf[..pos].trim_end_matches('\r').to_string();
            self.buf.drain(..=pos);
            if let Some(rest) = line.strip_prefix("data:") {
                let data = rest.trim();
                if !data.is_empty() {
                    out.push(data.to_string());
                }
            }
        }
        out
    }

    pub fn flush(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        let line = std::mem::take(&mut self.buf);
        let line = line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("data:") {
            let data = rest.trim();
            if !data.is_empty() {
                out.push(data.to_string());
            }
        }
        out
    }
}

pub fn parse_llm_sse_data(data: &str) -> Result<Vec<LlmStreamEvent>, String> {
    if data.trim() == "[DONE]" {
        return Ok(vec![LlmStreamEvent::Done]);
    }
    let v: Value = serde_json::from_str(data).map_err(|e| format!("LLM SSE JSON error: {e}"))?;
    if let Some(err) = v.pointer("/error/message").and_then(Value::as_str) {
        return Err(format!("LLM error: {err}"));
    }
    let mut events = Vec::new();
    let Some(delta) = v.pointer("/choices/0/delta") else {
        return Ok(events);
    };
    if let Some(txt) = delta.get("content").and_then(Value::as_str) {
        if !txt.is_empty() {
            events.push(LlmStreamEvent::TextDelta(txt.to_string()));
        }
    }
    if let Some(tcs) = delta.get("tool_calls").and_then(Value::as_array) {
        for tc in tcs {
            let index = tc.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
            let id = tc.get("id").and_then(Value::as_str).map(String::from);
            let name = tc
                .pointer("/function/name")
                .and_then(Value::as_str)
                .map(String::from);
            let args_chunk = tc
                .pointer("/function/arguments")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            events.push(LlmStreamEvent::ToolCallDelta {
                index,
                id,
                name,
                args_chunk,
            });
        }
    }
    Ok(events)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccumulatedToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Default)]
pub struct ToolCallAccumulator {
    calls: Vec<AccumulatedToolCall>,
}

impl ToolCallAccumulator {
    pub fn apply(
        &mut self,
        index: usize,
        id: Option<String>,
        name: Option<String>,
        args_chunk: &str,
    ) {
        while self.calls.len() <= index {
            self.calls.push(AccumulatedToolCall {
                id: String::new(),
                name: String::new(),
                arguments: String::new(),
            });
        }
        let slot = &mut self.calls[index];
        if let Some(i) = id {
            if !i.is_empty() {
                slot.id = i;
            }
        }
        if let Some(n) = name {
            if !n.is_empty() {
                slot.name = n;
            }
        }
        slot.arguments.push_str(args_chunk);
    }

    pub fn is_empty(&self) -> bool {
        self.calls.iter().all(|c| c.name.is_empty())
    }

    pub fn finish(self) -> Vec<AccumulatedToolCall> {
        self.calls
            .into_iter()
            .filter(|c| !c.name.is_empty())
            .collect()
    }

    pub fn to_openai_value(calls: &[AccumulatedToolCall]) -> Value {
        Value::Array(
            calls
                .iter()
                .map(|c| {
                    json!({
                        "id": c.id,
                        "type": "function",
                        "function": {
                            "name": c.name,
                            "arguments": if c.arguments.is_empty() { "{}" } else { &c.arguments }
                        }
                    })
                })
                .collect(),
        )
    }
}

#[derive(Debug)]
pub struct SentenceChunker {
    buf: String,
    min_chars: usize,
}

impl Default for SentenceChunker {
    fn default() -> Self {
        Self::new(8)
    }
}

impl SentenceChunker {
    pub fn new(min_chars: usize) -> Self {
        Self {
            buf: String::new(),
            min_chars,
        }
    }

    pub fn push(&mut self, delta: &str) -> Vec<String> {
        let mut ready = Vec::new();
        for ch in delta.chars() {
            self.buf.push(ch);
            let is_boundary = matches!(ch, '。' | '！' | '？' | '.' | '!' | '?' | '\n');
            if is_boundary && self.buf.trim().chars().count() >= self.min_chars {
                let s = self.buf.trim().to_string();
                self.buf.clear();
                if !s.is_empty() {
                    ready.push(s);
                }
            }
        }
        ready
    }

    pub fn flush(&mut self) -> Option<String> {
        let s = self.buf.trim().to_string();
        self.buf.clear();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }
}

/// Keep short/normal replies in ONE streaming TTS SSE request (`max_chars`, default 180)
/// to avoid per-sentence TLS/HTTP roundtrips and inter-sentence gaps.
pub fn split_tts_chunks(text: &str, max_chars: usize) -> Vec<String> {
    let clean = text.trim();
    if clean.is_empty() {
        return Vec::new();
    }
    let limit = max_chars.max(16);
    if clean.chars().count() <= limit {
        return vec![clean.to_string()];
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut last_boundary: Option<usize> = None;
    for ch in clean.chars() {
        cur.push(ch);
        if matches!(ch, '。' | '！' | '？' | '.' | '!' | '?' | '\n') {
            last_boundary = Some(cur.len());
        }
        if cur.chars().count() >= limit {
            let cut = last_boundary.unwrap_or(cur.len());
            let head = cur[..cut].trim().to_string();
            let tail = cur[cut..].trim_start().to_string();
            if !head.is_empty() {
                out.push(head);
            }
            cur = tail;
            last_boundary = None;
        }
    }
    let rest = cur.trim();
    if !rest.is_empty() {
        out.push(rest.to_string());
    }
    out
}

pub fn build_tts_request(model: &str, text: &str, voice: &str) -> String {
    json!({
        "model": model,
        "input": {
            "text": text,
            "voice": voice,
            "language_type": "Auto"
        }
    })
    .to_string()
}

/// Parse one `data:` JSON line from DashScope `qwen3-tts-flash` SSE stream.
/// Returns `(Some(raw_pcm16_24k_bytes), is_finished)`.
pub fn parse_tts_sse_data(json_line: &str) -> Result<(Option<Vec<u8>>, bool), String> {
    let v: Value =
        serde_json::from_str(json_line).map_err(|e| format!("TTS SSE JSON error: {e}"))?;
    if let Some(code) = v.get("code").and_then(Value::as_str) {
        let msg = v.get("message").and_then(Value::as_str).unwrap_or(code);
        return Err(format!("TTS error {code}: {msg}"));
    }
    let finished = v
        .pointer("/output/finish_reason")
        .and_then(Value::as_str)
        .map(|r| r == "stop")
        .unwrap_or(false);
    let b64 = v
        .pointer("/output/audio/data")
        .and_then(Value::as_str)
        .unwrap_or("");
    if b64.is_empty() {
        return Ok((None, finished));
    }
    let decoded = B64
        .decode(b64)
        .map_err(|e| format!("TTS base64 decode error: {e}"))?;
    let pcm = strip_wav_header_if_present(&decoded);
    if pcm.is_empty() {
        Ok((None, finished))
    } else {
        Ok((Some(pcm.to_vec()), finished))
    }
}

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
    prog: &ScmProgram,
    node_id: &str,
    local_time: &str,
    memories: &[String],
    recent_messages: &[ThreadMessage],
    tool_names: &[&str],
) -> String {
    let mut sys = build_voice_instructions_with_context(
        prog,
        memories,
        recent_messages,
        "",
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
    prog: &ScmProgram,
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
    if let Some(reflex) = match_reflex(prog, user_text) {
        host.on_log(&format!("reflex matched: {}", reflex.id));
        if has_peer {
            if let Some((tool, args)) = extract_reflex_peer_call(reflex) {
                if prog.tool_allowed(&tool) {
                    let res = host.exec_tool(&tool, &args);
                    host.on_log(&format!(
                        "reflex_exec {} ({tool}) -> {}",
                        reflex.id,
                        truncate_utf8(&res.to_string(), 160)
                    ));
                    return Ok(format!("reflex:{}", reflex.id));
                }
            }
        }
    }

    let (tool_decls, tool_names) = standalone_tool_decls(prog, has_peer);
    let sys_prompt =
        build_standalone_system_prompt(prog, node_id, local_time, memories, &[], &tool_names);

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::a2ui::extract_card_summary;
    use crate::scm::parse_program;

    #[test]
    fn parses_real_life_and_builds_a2ui_summaries() {
        let life = include_str!("../life.scm");
        let old_man = include_str!("../../profiles/old-man.scm");
        let prog = parse_program(&format!("{life}\n\n{old_man}"));
        assert_eq!(prog.facts.get("language").map(String::as_str), Some("zh"));
        let r_pause = match_reflex(&prog, "Pause the TV!").expect("tv-pause EN");
        assert_eq!(
            extract_reflex_peer_call(r_pause),
            Some(("tv_control".into(), json!({ "action": "pause" })))
        );
        let r_vol = match_reflex(&prog, "电视声音大一点").expect("tv-volume-up ZH");
        assert_eq!(
            extract_reflex_peer_call(r_vol),
            Some(("tv_control".into(), json!({ "action": "volume_up" })))
        );
        assert!(match_reflex(&prog, "暂停电视").is_some());
        let (_decls, names_no_peer) = standalone_tool_decls(&prog, false);
        assert!(names_no_peer.contains(&"weather"));
        assert!(names_no_peer.contains(&"timer"));
        assert!(!names_no_peer.contains(&"memory_write"));
        assert!(!names_no_peer.contains(&"tv_control"));
        assert!(!names_no_peer.contains(&"tv_play"));

        let (_decls_p, names_peer) = standalone_tool_decls(&prog, true);
        assert!(names_peer.contains(&"tv_control"));
        assert!(names_peer.contains(&"tv_play"));
        assert!(!names_peer.contains(&"delegate"));

        let default_prog = parse_program(life);
        let (_decls_d, names_default_peer) = standalone_tool_decls(&default_prog, true);
        assert!(names_default_peer.contains(&"delegate"));

        struct MockHttp;
        impl HttpTransport for MockHttp {
            fn get_text(&mut self, _url: &str) -> Result<String, String> {
                unreachable!()
            }
            fn post_json(
                &mut self,
                url: &str,
                _headers: &[(&str, &str)],
                body: &str,
            ) -> Result<(u16, String), String> {
                if url.ends_with("/api/sync/memories") {
                    assert_eq!(body, r#"{"records":[],"sinceMs":0}"#);
                    return Ok((
                        200,
                        r#"{"ok":true,"records":[{"note":"Keep answers brief.","deletedAtMs":null},{"note":"Old deleted note","deletedAtMs":123},{"note":"keep answers brief.","deletedAtMs":null},{"note":"Lives in Hangzhou.","deletedAtMs":null}]}"#
                            .into(),
                    ));
                }
                assert_eq!(url, "http://192.168.66.170:9123/api/tools/call");
                assert!(body.contains(r#""tool":"tv_control""#));
                Ok((200, r#"{"ok":true,"status":"idle"}"#.into()))
            }
            fn post_sse(
                &mut self,
                _url: &str,
                _headers: &[(&str, &str)],
                _body: &str,
                _on_data: &mut dyn FnMut(&str) -> Result<bool, String>,
            ) -> Result<u16, String> {
                unreachable!()
            }
        }
        let mut mock = MockHttp;
        let synced =
            pull_peer_memories(&mut mock, "http://192.168.66.170:9123", "", 10).expect("sync mems");
        assert_eq!(synced, vec!["keep answers brief.", "Lives in Hangzhou."]);
        let peer_res = call_peer_tool(
            &mut mock,
            "http://192.168.66.170:9123",
            "",
            "tv_control",
            &json!({ "action": "status" }),
        );
        assert_eq!(peer_res["ok"], true);
        assert_eq!(peer_res["status"], "idle");

        let wx = json!({
            "ok": true,
            "location": "Hangzhou, China",
            "condition": "Overcast",
            "temperature_c": 10.4,
            "humidity_pct": 65.0,
            "today": { "low_c": 3.6, "high_c": 11.3, "rain_prob_pct": 10.0 }
        });
        let wx_card = card_from_tool_result("weather", &wx, 0, 28_800).expect("wx card");
        let sum = extract_card_summary(&wx_card).expect("wx summary");
        assert_eq!(sum.kind, "weather");
        assert_eq!(sum.hero.as_deref(), Some("10°"));
        assert!(sum.subtitle.as_deref().unwrap().contains("Hangzhou"));
        assert!(sum.badges.iter().any(|b| b == "Humidity 65%"));
    }

    #[test]
    fn wav_vad_and_sse_roundtrip() {
        let wav = encode_wav_16k_mono(&[100, -100, 200]);
        assert_eq!(strip_wav_header_if_present(&wav).len(), 6);

        let silent = vec![0i16; FRAME_SAMPLES_20MS];
        let loud = vec![2000i16; FRAME_SAMPLES_20MS];
        let mut vad = VadTracker::default();
        vad.silence_hangover_frames = 4;
        assert_eq!(vad.push_frame(&loud), VadState::Continue);
        assert_eq!(vad.push_frame(&loud), VadState::Continue);
        assert_eq!(vad.push_frame(&loud), VadState::Continue);
        assert!(vad.speech_started());
        for _ in 0..3 {
            assert_eq!(vad.push_frame(&silent), VadState::Continue);
        }
        assert_eq!(vad.push_frame(&silent), VadState::SpeechEnded);

        let mut dec = SseLineDecoder::default();
        let lines = dec.push_str(
            "data: {\"choices\":[{\"delta\":{\"content\":\"你好\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"function\":{\"name\":\"weather\",\"arguments\":\"{\\\"city\\\":\"}}]}}]}\ndata: [DONE]\n",
        );
        assert_eq!(lines.len(), 3);
        let mut acc = ToolCallAccumulator::default();
        for ev in parse_llm_sse_data(&lines[1]).unwrap() {
            if let LlmStreamEvent::ToolCallDelta {
                index,
                id,
                name,
                args_chunk,
            } = ev
            {
                acc.apply(index, id, name, &args_chunk);
            }
        }
        acc.apply(0, None, None, "\"Hangzhou\"}");
        let calls = acc.finish();
        assert_eq!(calls[0].name, "weather");
        assert_eq!(calls[0].arguments, r#"{"city":"Hangzhou"}"#);

        let mut chunker = SentenceChunker::new(6);
        let mut got = chunker.push("你好！今天杭州晴，");
        got.extend(chunker.push("气温二十度左右。明天会下雨"));
        assert_eq!(got, vec!["你好！今天杭州晴，气温二十度左右。"]);
        assert_eq!(chunker.flush(), Some("明天会下雨".into()));

        let b64 = B64.encode(&wav);
        let tts_line =
            format!(r#"{{"output":{{"audio":{{"data":"{b64}"}},"finish_reason":null}}}}"#);
        let (pcm, done) = parse_tts_sse_data(&tts_line).unwrap();
        assert!(!done);
        assert_eq!(pcm.unwrap().len(), 6);

        let mut carry = None;
        let mut samples = Vec::new();
        decode_pcm16_le(&[0x34, 0x12, 0x78], &mut carry, &mut samples);
        decode_pcm16_le(&[0x56], &mut carry, &mut samples);
        assert_eq!(samples, vec![0x1234, 0x5678]);

        // Latency defaults & single-stream TTS chunking
        let cfg = PipelineConfig::default();
        assert!(!cfg.enable_search);
        assert_eq!(VadTracker::default().silence_hangover_frames, 25);
        let llm_req = build_llm_request("qwen-flash", &[ChatMsg::user("hi")], false, None);
        assert!(llm_req.contains(r#""enable_thinking":false"#));
        assert!(llm_req.contains(r#""max_tokens":180"#));
        assert!(!llm_req.contains(r#""enable_search""#));
        assert_eq!(split_tts_chunks("你好。今天杭州晴。", 180), vec!["你好。今天杭州晴。"]);
        let multi = split_tts_chunks("第一句话比较长。第二句话也比较长。", 12);
        assert_eq!(multi, vec!["第一句话比较长。", "第二句话也比较长。"]);
    }
}
