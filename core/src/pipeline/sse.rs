use super::audio::strip_wav_header_if_present;
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde_json::{json, Value};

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
