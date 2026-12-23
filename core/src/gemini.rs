use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const DEFAULT_GEMINI_TTS_BASE: &str = "https://generativelanguage.googleapis.com/v1beta";
pub const DEFAULT_GEMINI_MEMORY_MODEL: &str = "gemini-3.8-flash";
pub const DEFAULT_GEMINI_LIVE_WS: &str =
    "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";

#[derive(Debug, Clone, Copy)]
pub struct TextLlmConfig<'a> {
    pub deepinfra_api_key: &'a str,
    pub deepinfra_base_url: &'a str,
    pub deepinfra_model: &'a str,
    pub gemini_api_key: &'a str,
    pub gemini_model: &'a str,
}

impl<'a> TextLlmConfig<'a> {
    pub fn is_configured(&self) -> bool {
        !self.deepinfra_api_key.trim().is_empty() || !self.gemini_api_key.trim().is_empty()
    }
}

pub async fn call_text_llm(
    client: &reqwest::Client,
    llm: TextLlmConfig<'_>,
    prompt: &str,
    timeout_secs: u64,
) -> Result<String, String> {
    if !llm.deepinfra_api_key.trim().is_empty() {
        let base = llm.deepinfra_base_url.trim().trim_end_matches('/');
        let url = format!("{base}/chat/completions");
        let deep_res: Result<String, String> = async {
            let res = client
                .post(&url)
                .timeout(std::time::Duration::from_secs(timeout_secs))
                .bearer_auth(llm.deepinfra_api_key.trim())
                .json(&json!({
                    "model": llm.deepinfra_model.trim(),
                    "messages": [{ "role": "user", "content": prompt }],
                    "temperature": 0.2
                }))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if !res.status().is_success() {
                let status = res.status();
                let body = res.text().await.unwrap_or_default();
                return Err(format!("DeepInfra HTTP {status}: {body}"));
            }
            let body: Value = res.json().await.map_err(|e| e.to_string())?;
            Ok(body
                .pointer("/choices/0/message/content")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string())
        }
        .await;
        match deep_res {
            Ok(text) => return Ok(text),
            Err(err) if !llm.gemini_api_key.trim().is_empty() => {
                tracing::warn!("DeepInfra text LLM failed ({err}); falling back to Gemini");
            }
            Err(err) => return Err(err),
        }
    }

    if llm.gemini_api_key.trim().is_empty() {
        return Err("Neither DEEPINFRA_API_KEY nor GEMINI_API_KEY is configured".into());
    }
    let model = llm.gemini_model.trim().trim_start_matches("models/");
    let url = format!("{DEFAULT_GEMINI_TTS_BASE}/models/{model}:generateContent");
    let res = client
        .post(&url)
        .timeout(std::time::Duration::from_secs(timeout_secs))
        .header("x-goog-api-key", llm.gemini_api_key.trim())
        .json(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": prompt }] }]
        }))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("Gemini text HTTP {}", res.status()));
    }
    let body: Value = res.json().await.map_err(|e| e.to_string())?;
    Ok(body
        .pointer("/candidates/0/content/parts/0/text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string())
}

#[derive(Debug, Clone, PartialEq)]
pub struct LlmToolCall {
    pub id: String,
    pub name: String,
    pub args: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LlmToolStep {
    FinalText(String),
    ToolCalls {
        assistant_message: Value,
        calls: Vec<LlmToolCall>,
    },
}

pub fn lowercase_json_schema(schema: &Value) -> Value {
    match schema {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                if k == "type" {
                    if let Some(s) = v.as_str() {
                        out.insert(k.clone(), Value::String(s.to_ascii_lowercase()));
                        continue;
                    }
                }
                out.insert(k.clone(), lowercase_json_schema(v));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(lowercase_json_schema).collect()),
        other => other.clone(),
    }
}

pub fn to_openai_tool_decls(decls: &[Value]) -> Vec<Value> {
    decls
        .iter()
        .filter_map(|d| {
            let name = d.get("name")?.as_str()?;
            let desc = d.get("description").and_then(|v| v.as_str()).unwrap_or(name);
            let params = d
                .get("parameters")
                .map(lowercase_json_schema)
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
        .collect()
}

pub fn parse_openai_tool_step(body: &Value) -> Result<LlmToolStep, String> {
    let msg = body
        .pointer("/choices/0/message")
        .cloned()
        .ok_or_else(|| "DeepInfra response missing choices[0].message".to_string())?;
    if let Some(tc_arr) = msg.get("tool_calls").and_then(|v| v.as_array()) {
        if !tc_arr.is_empty() {
            let mut calls = Vec::new();
            for (idx, tc) in tc_arr.iter().enumerate() {
                let Some(name) = tc
                    .pointer("/function/name")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let id = tc
                    .get("id")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .unwrap_or_else(|| format!("call_{idx}"));
                let args = match tc.pointer("/function/arguments") {
                    Some(Value::String(raw)) => {
                        serde_json::from_str::<Value>(raw).unwrap_or_else(|_| json!({}))
                    }
                    Some(Value::Object(obj)) => Value::Object(obj.clone()),
                    _ => json!({}),
                };
                calls.push(LlmToolCall {
                    id,
                    name: name.to_string(),
                    args,
                });
            }
            if !calls.is_empty() {
                return Ok(LlmToolStep::ToolCalls {
                    assistant_message: msg,
                    calls,
                });
            }
        }
    }
    let text = msg
        .get("content")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    Ok(LlmToolStep::FinalText(text))
}

fn openai_messages_to_gemini_contents(messages: &[Value]) -> Vec<Value> {
    let mut contents = Vec::new();
    for msg in messages {
        let role = msg.get("role").and_then(|v| v.as_str()).unwrap_or("user");
        match role {
            "user" => {
                let txt = msg.get("content").and_then(|v| v.as_str()).unwrap_or("");
                contents.push(json!({ "role": "user", "parts": [{ "text": txt }] }));
            }
            "assistant" => {
                let mut parts = Vec::new();
                if let Some(txt) = msg
                    .get("content")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                {
                    parts.push(json!({ "text": txt }));
                }
                if let Some(tc_arr) = msg.get("tool_calls").and_then(|v| v.as_array()) {
                    for tc in tc_arr {
                        let Some(name) = tc.pointer("/function/name").and_then(|v| v.as_str()) else {
                            continue;
                        };
                        let args = match tc.pointer("/function/arguments") {
                            Some(Value::String(raw)) => {
                                serde_json::from_str::<Value>(raw).unwrap_or_else(|_| json!({}))
                            }
                            Some(Value::Object(obj)) => Value::Object(obj.clone()),
                            _ => json!({}),
                        };
                        parts.push(json!({ "functionCall": { "name": name, "args": args } }));
                    }
                }
                if !parts.is_empty() {
                    contents.push(json!({ "role": "model", "parts": parts }));
                }
            }
            "tool" => {
                let name = msg.get("name").and_then(|v| v.as_str()).unwrap_or("tool");
                let raw = msg.get("content").and_then(|v| v.as_str()).unwrap_or("{}");
                let resp_obj = serde_json::from_str::<Value>(raw)
                    .ok()
                    .filter(|v| v.is_object())
                    .unwrap_or_else(|| json!({ "result": raw }));
                let part = json!({
                    "functionResponse": {
                        "name": name,
                        "response": resp_obj
                    }
                });
                let merged_into_prev = contents
                    .last_mut()
                    .and_then(|last| {
                        let is_user = last.get("role").and_then(|v| v.as_str()) == Some("user");
                        let parts = last.get_mut("parts")?.as_array_mut()?;
                        let is_tool_turn =
                            !parts.is_empty() && parts.iter().all(|p| p.get("functionResponse").is_some());
                        if is_user && is_tool_turn {
                            parts.push(part.clone());
                            Some(())
                        } else {
                            None
                        }
                    })
                    .is_some();
                if !merged_into_prev {
                    contents.push(json!({
                        "role": "user",
                        "parts": [part]
                    }));
                }
            }
            _ => {}
        }
    }
    contents
}

pub fn parse_gemini_tool_step(body: &Value) -> Result<LlmToolStep, String> {
    let parts = body
        .pointer("/candidates/0/content/parts")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "Gemini response missing candidates[0].content.parts".to_string())?;
    let mut calls = Vec::new();
    let mut oai_calls = Vec::new();
    let mut texts = Vec::new();
    for (idx, p) in parts.iter().enumerate() {
        if let Some(fc) = p.get("functionCall") {
            let Some(name) = fc
                .get("name")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
            let id = format!("gem_call_{idx}");
            oai_calls.push(json!({
                "id": id,
                "type": "function",
                "function": {
                    "name": name,
                    "arguments": args.to_string()
                }
            }));
            calls.push(LlmToolCall {
                id,
                name: name.to_string(),
                args,
            });
        } else if let Some(t) = p.get("text").and_then(|v| v.as_str()) {
            if !t.is_empty() {
                texts.push(t.to_string());
            }
        }
    }
    if !calls.is_empty() {
        let content = texts.join("\n").trim().to_string();
        return Ok(LlmToolStep::ToolCalls {
            assistant_message: json!({
                "role": "assistant",
                "content": if content.is_empty() { Value::Null } else { json!(content) },
                "tool_calls": oai_calls
            }),
            calls,
        });
    }
    Ok(LlmToolStep::FinalText(texts.join("\n").trim().to_string()))
}

pub async fn call_text_llm_tool_step(
    client: &reqwest::Client,
    llm: TextLlmConfig<'_>,
    system: &str,
    messages: &[Value],
    tools: &[Value],
    timeout_secs: u64,
) -> Result<LlmToolStep, String> {
    if !llm.deepinfra_api_key.trim().is_empty() {
        let base = llm.deepinfra_base_url.trim().trim_end_matches('/');
        let url = format!("{base}/chat/completions");
        let mut oai_msgs = Vec::with_capacity(messages.len() + 1);
        if !system.trim().is_empty() {
            oai_msgs.push(json!({ "role": "system", "content": system }));
        }
        oai_msgs.extend(messages.iter().cloned());
        let mut payload = json!({
            "model": llm.deepinfra_model.trim(),
            "messages": oai_msgs,
            "temperature": 0.1
        });
        if !tools.is_empty() {
            payload["tools"] = Value::Array(to_openai_tool_decls(tools));
            payload["tool_choice"] = json!("auto");
        }
        let deep_res: Result<LlmToolStep, String> = async {
            let res = client
                .post(&url)
                .timeout(std::time::Duration::from_secs(timeout_secs))
                .bearer_auth(llm.deepinfra_api_key.trim())
                .json(&payload)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if !res.status().is_success() {
                let status = res.status();
                let body = res.text().await.unwrap_or_default();
                return Err(format!("DeepInfra HTTP {status}: {body}"));
            }
            let body: Value = res.json().await.map_err(|e| e.to_string())?;
            parse_openai_tool_step(&body)
        }
        .await;
        match deep_res {
            Ok(step) => return Ok(step),
            Err(err) if !llm.gemini_api_key.trim().is_empty() => {
                tracing::warn!("DeepInfra tool-step LLM failed ({err}); falling back to Gemini");
            }
            Err(err) => return Err(err),
        }
    }

    if llm.gemini_api_key.trim().is_empty() {
        return Err("Neither DEEPINFRA_API_KEY nor GEMINI_API_KEY is configured".into());
    }
    let model = llm.gemini_model.trim().trim_start_matches("models/");
    let url = format!("{DEFAULT_GEMINI_TTS_BASE}/models/{model}:generateContent");
    let mut payload = json!({
        "contents": openai_messages_to_gemini_contents(messages)
    });
    if !system.trim().is_empty() {
        payload["systemInstruction"] = json!({ "parts": [{ "text": system }] });
    }
    if !tools.is_empty() {
        payload["tools"] = json!([{ "functionDeclarations": tools }]);
    }
    let res = client
        .post(&url)
        .timeout(std::time::Duration::from_secs(timeout_secs))
        .header("x-goog-api-key", llm.gemini_api_key.trim())
        .json(&payload)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("Gemini text HTTP {}", res.status()));
    }
    let body: Value = res.json().await.map_err(|e| e.to_string())?;
    parse_gemini_tool_step(&body)
}

pub fn normalize_gemini_model(model: &str) -> String {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        "models/gemini-live-1".into()
    } else if trimmed.starts_with("models/") {
        trimmed.into()
    } else {
        format!("models/{trimmed}")
    }
}

pub fn build_gemini_live_setup(
    model: &str,
    voice: &str,
    instructions: &str,
    tools: &[Value],
    resumption_handle: Option<&str>,
    enable_google_search: bool,
) -> Value {
    let session_resumption = match resumption_handle.map(str::trim).filter(|s| !s.is_empty()) {
        Some(h) => json!({ "handle": h }),
        None => json!({}),
    };
    let start_sensitivity = match std::env::var("MAYPHUS_VAD_START_SENSITIVITY")
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase()
        .as_str()
    {
        "HIGH" | "START_SENSITIVITY_HIGH" => "START_SENSITIVITY_HIGH",
        _ => "START_SENSITIVITY_LOW",
    };
    let silence_duration_ms = std::env::var("MAYPHUS_VAD_SILENCE_MS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|v| v.clamp(300, 2000))
        .unwrap_or(600);
    let mut setup = json!({
        "model": normalize_gemini_model(model),
        "generationConfig": {
            "responseModalities": ["AUDIO"],
            "speechConfig": {
                "voiceConfig": {
                    "prebuiltVoiceConfig": { "voiceName": voice }
                }
            }
        },
        "systemInstruction": {
            "parts": [{ "text": instructions }]
        },
        "sessionResumption": session_resumption,
        "contextWindowCompression": {
            "slidingWindow": {}
        },
        "realtimeInputConfig": {
            "automaticActivityDetection": {
                "disabled": false,
                "startOfSpeechSensitivity": start_sensitivity,
                "endOfSpeechSensitivity": "END_SENSITIVITY_LOW",
                "prefixPaddingMs": 120,
                "silenceDurationMs": silence_duration_ms
            }
        },
        "inputAudioTranscription": {},
        "outputAudioTranscription": {}
    });
    let mut tool_entries = Vec::new();
    if enable_google_search {
        tool_entries.push(json!({ "googleSearch": {} }));
    }
    if !tools.is_empty() {
        tool_entries.push(json!({ "functionDeclarations": tools }));
    }
    if !tool_entries.is_empty() {
        setup["tools"] = Value::Array(tool_entries);
    }
    json!({ "setup": setup })
}

pub fn encode_pcm16_wav(pcm: &[u8], sample_rate: u32, channels: u16) -> Vec<u8> {
    let byte_rate = sample_rate * (channels as u32) * 2;
    let block_align = channels * 2;
    let data_len = pcm.len() as u32;
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&channels.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(pcm);
    wav
}

pub async fn synthesize_gemini_tts_wav(
    client: &reqwest::Client,
    api_key: &str,
    model: &str,
    voice: &str,
    text: &str,
) -> Result<Vec<u8>, String> {
    if api_key.trim().is_empty() {
        return Err("GEMINI_API_KEY is not configured".into());
    }
    let clean_model = model.trim().trim_start_matches("models/");
    let url = format!("{DEFAULT_GEMINI_TTS_BASE}/models/{clean_model}:generateContent");
    let res = client
        .post(&url)
        .header("x-goog-api-key", api_key.trim())
        .json(&json!({
            "contents": [{ "role": "user", "parts": [{ "text": text }] }],
            "generationConfig": {
                "responseModalities": ["AUDIO"],
                "speechConfig": {
                    "voiceConfig": {
                        "prebuiltVoiceConfig": { "voiceName": voice }
                    }
                }
            }
        }))
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if !res.status().is_success() {
        let status = res.status();
        let body = res.text().await.unwrap_or_default();
        return Err(format!("Gemini TTS HTTP {status}: {body}"));
    }

    let body: Value = res.json().await.map_err(|e| e.to_string())?;
    let parts = body
        .pointer("/candidates/0/content/parts")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "Gemini TTS returned no parts".to_string())?;

    for part in parts {
        let Some(inline) = part.get("inlineData") else { continue };
        let Some(data_b64) = inline.get("data").and_then(|v| v.as_str()) else { continue };
        let raw = B64.decode(data_b64).map_err(|e| e.to_string())?;
        let mime = inline.get("mimeType").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
        if mime.contains("wav") || raw.starts_with(b"RIFF") {
            return Ok(raw);
        }
        let sample_rate = parse_rate_from_mime(&mime).unwrap_or(24_000);
        return Ok(encode_pcm16_wav(&raw, sample_rate, 1));
    }

    Err("Gemini TTS returned no inline audio".into())
}

fn parse_rate_from_mime(mime: &str) -> Option<u32> {
    let idx = mime.find("rate=")?;
    let rest = &mime[idx + 5..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u32>().ok().filter(|r| *r >= 8_000)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryUpdate {
    Add {
        tier: String,
        note: String,
    },
    Reinforce(String),
    Replace {
        old: String,
        new: String,
        tier: String,
    },
    Forget(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ConsolidationAction {
    Drop {
        note: String,
    },
    Merge {
        olds: Vec<String>,
        new: String,
        tier: String,
    },
    Retier {
        note: String,
        tier: String,
    },
}

pub fn is_rejected_memory_candidate(note: &str) -> bool {
    let clean = note.trim();
    if clean.chars().count() < 8 {
        return true;
    }
    let lower = clean
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('’', "'");
    let stripped = lower.trim_end_matches(['.', '!', '?', '。']);

    // Trivial / vague boilerplate with zero recall value.
    if matches!(
        stripped,
        "user has a tv"
            | "user has a television"
            | "the user has a tv"
            | "the user has a television"
            | "user has a phone"
            | "user has a computer"
    ) || lower.contains("project they want reviewed")
        || lower.contains("want reviewed, optimized, and fixed")
    {
        return true;
    }

    // Temporary assistant capability/limitation chatter.
    const CAPABILITY_MARKERS: &[&str] = &[
        "cannot access camera",
        "can't access camera",
        "no camera access",
        "camera is inaccessible",
        "does not support direct static image",
        "not direct static image display",
        "supports video playback through the assistant",
        "assistant cannot",
        "assistant is unable",
        "摄像头对助手不可访问",
        "无法查看摄像头",
        "助手无法",
    ];
    if CAPABILITY_MARKERS.iter().any(|m| lower.contains(m)) {
        return true;
    }

    // Self-debugging meta-chatter about Mayphus internals.
    const DEBUG_MARKERS: &[&str] = &[
        "amazon fire os",
        "fire os as its underlying",
        "underlying system is fire os",
        "alexa or direct speech",
        "activated via alexa",
        "connected to the assistant via an api",
        "private smart-home system is connected",
        "mayphus debugging",
        "wake word model",
    ];
    if DEBUG_MARKERS.iter().any(|m| lower.contains(m)) {
        return true;
    }

    false
}

fn split_tier_and_note(raw: &str) -> (String, String) {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some((tag, body)) = rest.split_once(']') {
            let norm = crate::store::normalize_memory_tier(tag).to_string();
            return (norm, body.trim().to_string());
        }
    }
    let lower = trimmed.to_lowercase();
    let inferred = if lower.starts_with("user prefers")
        || lower.starts_with("prefers ")
        || lower.starts_with("never ")
        || lower.starts_with("always ")
        || lower.contains("communicates in")
    {
        "preference"
    } else if lower.starts_with("user lives in")
        || lower.starts_with("user is in ")
        || lower.starts_with("user's family")
        || lower.starts_with("user has a daughter")
        || lower.starts_with("user has a son")
        || lower.starts_with("user is allergic")
    {
        "profile"
    } else {
        "working"
    };
    (inferred.to_string(), trimmed.to_string())
}

pub fn parse_memory_updates(raw: &str) -> Vec<MemoryUpdate> {
    let text = raw.trim();
    if text.is_empty() || text.eq_ignore_ascii_case("NONE") {
        return vec![];
    }
    let mut out = Vec::new();
    for line in text.lines() {
        let cleaned = line.trim().trim_start_matches(['-', '*', '•', ' ']).trim();
        if cleaned.is_empty() || cleaned.eq_ignore_ascii_case("NONE") {
            continue;
        }
        let upper = cleaned.to_uppercase();
        if let Some(rest) = cleaned
            .strip_prefix("ADD:")
            .or_else(|| upper.starts_with("ADD:").then(|| &cleaned[4..]))
        {
            let (tier, note) = split_tier_and_note(rest);
            if !note.is_empty() && !is_rejected_memory_candidate(&note) {
                out.push(MemoryUpdate::Add { tier, note });
            }
        } else if let Some(rest) = cleaned
            .strip_prefix("REINFORCE:")
            .or_else(|| upper.starts_with("REINFORCE:").then(|| &cleaned[10..]))
        {
            let q = rest.trim();
            if !q.is_empty() {
                out.push(MemoryUpdate::Reinforce(q.to_string()));
            }
        } else if let Some(rest) = cleaned
            .strip_prefix("REPLACE:")
            .or_else(|| upper.starts_with("REPLACE:").then(|| &cleaned[8..]))
        {
            let pair = rest.split_once("=>").or_else(|| rest.split_once("->"));
            if let Some((old, new_raw)) = pair {
                let o = old.trim();
                let (tier, new_note) = split_tier_and_note(new_raw);
                if !o.is_empty() && !new_note.is_empty() && !is_rejected_memory_candidate(&new_note) {
                    out.push(MemoryUpdate::Replace {
                        old: o.to_string(),
                        new: new_note,
                        tier,
                    });
                }
            }
        } else if let Some(rest) = cleaned
            .strip_prefix("FORGET:")
            .or_else(|| upper.starts_with("FORGET:").then(|| &cleaned[7..]))
        {
            let q = rest.trim();
            if !q.is_empty() {
                out.push(MemoryUpdate::Forget(q.to_string()));
            }
        }
        // Intentionally ignore unprefixed lines (commentary, markdown, prose).
        if out.len() >= 4 {
            break;
        }
    }
    out
}

pub fn parse_consolidation_actions(raw: &str) -> Vec<ConsolidationAction> {
    let text = raw.trim();
    if text.is_empty()
        || text.eq_ignore_ascii_case("NONE")
        || text.eq_ignore_ascii_case("NO_CHANGE")
    {
        return vec![];
    }
    let mut out = Vec::new();
    for line in text.lines() {
        let cleaned = line.trim().trim_start_matches(['-', '*', '•', ' ']).trim();
        if cleaned.is_empty()
            || cleaned.eq_ignore_ascii_case("NONE")
            || cleaned.eq_ignore_ascii_case("NO_CHANGE")
        {
            continue;
        }
        let upper = cleaned.to_uppercase();
        if let Some(rest) = cleaned
            .strip_prefix("DROP:")
            .or_else(|| upper.starts_with("DROP:").then(|| &cleaned[5..]))
        {
            let note = rest.trim();
            if note.chars().count() >= 2 {
                out.push(ConsolidationAction::Drop {
                    note: note.to_string(),
                });
            }
        } else if let Some(rest) = cleaned
            .strip_prefix("MERGE:")
            .or_else(|| upper.starts_with("MERGE:").then(|| &cleaned[6..]))
        {
            let pair = rest.split_once("=>").or_else(|| rest.split_once("->"));
            if let Some((olds_raw, new_raw)) = pair {
                let olds: Vec<String> = olds_raw
                    .split('|')
                    .map(|s| s.trim().to_string())
                    .filter(|s| s.chars().count() >= 2)
                    .collect();
                let (tier, new_note) = split_tier_and_note(new_raw);
                if !olds.is_empty() && !is_rejected_memory_candidate(&new_note) {
                    out.push(ConsolidationAction::Merge {
                        olds,
                        new: new_note,
                        tier,
                    });
                }
            }
        } else if let Some(rest) = cleaned
            .strip_prefix("RETIER:")
            .or_else(|| upper.starts_with("RETIER:").then(|| &cleaned[7..]))
        {
            let pair = rest.split_once("=>").or_else(|| rest.split_once("->"));
            if let Some((note_raw, tier_raw)) = pair {
                let note = note_raw.trim();
                let tier_clean = tier_raw.trim().trim_matches(['[', ']']);
                if note.chars().count() >= 2 && !tier_clean.is_empty() {
                    out.push(ConsolidationAction::Retier {
                        note: note.to_string(),
                        tier: crate::store::normalize_memory_tier(tier_clean).to_string(),
                    });
                }
            }
        }
    }
    out
}

pub async fn synthesize_session_memory_updates(
    client: &reqwest::Client,
    llm: TextLlmConfig<'_>,
    transcript: &str,
    existing_memories: &[String],
    known_context: &[String],
) -> Result<Vec<MemoryUpdate>, String> {
    if !llm.is_configured() || transcript.trim().len() < 12 {
        return Ok(vec![]);
    }
    let existing = existing_memories
        .iter()
        .take(40)
        .cloned()
        .collect::<Vec<_>>()
        .join("\n- ");
    let context_block = if known_context.is_empty() {
        "(none)".to_string()
    } else {
        known_context.join("\n- ")
    };
    let prompt = format!(
        "Maintain Mayphus's high-signal living personal memory from this voice conversation.\n\
         Return 0 to 4 lines using ONLY these exact prefixes (no numbering, no markdown, no commentary):\n\
         - ADD: [preference|profile|working] <concise durable fact in English>\n\
         - REINFORCE: <exact existing memory clearly confirmed again>\n\
         - REPLACE: <old conflicting existing memory> => [preference|profile|working] <updated fact in English>\n\
         - FORGET: <existing memory the user explicitly asked to forget or said is wrong>\n\n\
         Memory tiers:\n\
         - [preference]: lasting interaction style, language, or personal rules (e.g. never apologize, keep replies brief).\n\
         - [profile]: durable facts about the user, family/people, tastes, routines, health/diet.\n\
         - [working]: ongoing projects, trips, or multi-day topics.\n\n\
         Strict rejection rules (reply NONE instead):\n\
         - Write stored notes in concise canonical English.\n\
         - NEVER save temporary assistant capabilities or limitations (e.g. camera unavailable, display limitations).\n\
         - NEVER save debugging chatter about Mayphus internals (Fire OS, Alexa wake word, HA API setup).\n\
         - NEVER save trivial obvious facts (e.g. 'User has a TV') or vague statements ('User has a project').\n\
         - NEVER duplicate facts or automations already in Already Known Context.\n\
         - Skip weather checks, timers, alarms, TV controls, light toggles, trivia, and one-off questions.\n\
         - Do NOT infer language, nationality, or location from a single short or ambiguous foreign ASR snippet.\n\
         If nothing qualifies, reply with exactly: NONE\n\n\
         Already Known Context (do NOT duplicate):\n- {context_block}\n\n\
         Existing Memory:\n- {existing}\n\n\
         Conversation:\n{transcript}"
    );
    let text = call_text_llm(client, llm, &prompt, 15).await?;
    Ok(parse_memory_updates(&text))
}

pub async fn propose_memory_consolidation(
    client: &reqwest::Client,
    llm: TextLlmConfig<'_>,
    records: &[crate::store::MemoryRecord],
    known_context: &[String],
) -> Result<Vec<ConsolidationAction>, String> {
    if !llm.is_configured() || records.is_empty() {
        return Ok(vec![]);
    }
    let items = records
        .iter()
        .map(|r| format!("- [{}] (hits={}) {}", r.tier, r.hits, r.note))
        .collect::<Vec<_>>()
        .join("\n");
    let context_block = if known_context.is_empty() {
        "(none)".to_string()
    } else {
        known_context.join("\n- ")
    };
    let prompt = format!(
        "Perform a careful sleep consolidation pass over Mayphus's active personal memories.\n\
         Goal: keep memory small, accurate, non-duplicated, and strictly about the USER.\n\
         Reply with 0+ lines using ONLY these exact prefixes (no prose, no markdown):\n\
         - DROP: <exact note to remove because it is trivial, vague, outdated, assistant capability/limitation, debugging chatter, or duplicates Already Known Context>\n\
         - MERGE: <exact note 1> | <exact note 2> => [preference|profile|working] <single crisp English note>\n\
         - RETIER: <exact note> => [preference|profile|working]\n\
         If active memory is already clean, reply with exactly: NO_CHANGE\n\n\
         Already Known Context (duplicates should be DROPped):\n- {context_block}\n\n\
         Active Memories:\n{items}"
    );
    let raw = call_text_llm(client, llm, &prompt, 25).await?;
    Ok(parse_consolidation_actions(&raw))
}

pub fn apply_consolidation_actions(
    store: &crate::store::NodeStore,
    actions: &[ConsolidationAction],
) -> Result<Value, String> {
    let mut dropped = 0usize;
    let mut merged = 0usize;
    let mut retiered = 0usize;
    for action in actions {
        match action {
            ConsolidationAction::Drop { note } => {
                dropped += store.forget_memory(note).unwrap_or_default().len();
            }
            ConsolidationAction::Merge { olds, new, tier } => {
                for old in olds {
                    let _ = store.forget_memory(old);
                }
                if store
                    .add_memory_tiered(new, "consolidation", tier)
                    .unwrap_or(false)
                {
                    merged += 1;
                }
            }
            ConsolidationAction::Retier { note, tier } => {
                retiered += store.set_memory_tier(note, tier).unwrap_or(0);
            }
        }
    }
    Ok(json!({
        "dropped": dropped,
        "merged": merged,
        "retiered": retiered,
        "totalActions": actions.len()
    }))
}

pub async fn ask_gemini_text(
    client: &reqwest::Client,
    llm: TextLlmConfig<'_>,
    prompt: &str,
) -> Result<String, String> {
    call_text_llm(client, llm, prompt, 20).await
}

pub fn extract_scm_evolution(raw_reply: &str) -> Option<String> {
    let trimmed = raw_reply.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("NO_CHANGE") {
        return None;
    }
    let stripped = if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest.split_once('\n').map(|(_, b)| b).unwrap_or(rest);
        after_lang
            .trim_end()
            .strip_suffix("```")
            .unwrap_or(after_lang)
            .trim()
    } else {
        trimmed
    };
    if stripped.is_empty() || stripped.eq_ignore_ascii_case("NO_CHANGE") {
        return None;
    }
    Some(stripped.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_wav_header_and_setup_json() {
        let wav = encode_pcm16_wav(&[0u8; 480], 24_000, 1);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(wav.len(), 44 + 480);

        let setup = build_gemini_live_setup("gemini-live-1", "Charon", "Be concise.", &[], None, false);
        assert_eq!(setup["setup"]["model"], "models/gemini-live-1");
        assert_eq!(setup["setup"]["sessionResumption"], json!({}));
        assert_eq!(
            setup["setup"]["realtimeInputConfig"]["automaticActivityDetection"]["silenceDurationMs"],
            600
        );
        assert_eq!(
            setup["setup"]["realtimeInputConfig"]["automaticActivityDetection"]["endOfSpeechSensitivity"],
            "END_SENSITIVITY_LOW"
        );
        assert_eq!(
            setup["setup"]["realtimeInputConfig"]["automaticActivityDetection"]["startOfSpeechSensitivity"],
            "START_SENSITIVITY_LOW"
        );
        assert_eq!(
            setup["setup"]["contextWindowCompression"],
            json!({ "slidingWindow": {} })
        );
        assert_eq!(
            setup["setup"]["generationConfig"]["speechConfig"]["voiceConfig"]["prebuiltVoiceConfig"]["voiceName"],
            "Charon"
        );

        let resumed = build_gemini_live_setup(
            "gemini-live-1",
            "Charon",
            "Be concise.",
            &[],
            Some("tok-123"),
            false,
        );
        assert_eq!(resumed["setup"]["sessionResumption"]["handle"], "tok-123");
    }

    #[test]
    fn extracts_scm_evolution_candidates_safely() {
        assert_eq!(extract_scm_evolution("NO_CHANGE"), None);
        assert_eq!(extract_scm_evolution("   "), None);
        assert_eq!(extract_scm_evolution("```scheme\nNO_CHANGE\n```"), None);
        assert_eq!(
            extract_scm_evolution("```scheme\n(rule concise \"Keep replies brief\")\n```").as_deref(),
            Some("(rule concise \"Keep replies brief\")")
        );
        assert_eq!(
            extract_scm_evolution("(prompt voice \"Be warm\")").as_deref(),
            Some("(prompt voice \"Be warm\")")
        );
    }

    #[test]
    fn parses_memory_updates_for_add_reinforce_replace_and_forget() {
        assert!(parse_memory_updates("NONE").is_empty());
        assert!(parse_memory_updates("   ").is_empty());
        // Unprefixed commentary must be ignored (no else => Add fallback).
        assert!(parse_memory_updates("Sure! Nothing worth saving here.").is_empty());

        let raw = "\
Here are the updates:
- ADD: [preference] User drinks oolong tea in the afternoon.
- ADD: [profile] User has a television.
- ADD: 用户摄像头对助手不可访问，助手无法查看摄像头画面。
- REINFORCE: User is in Hangzhou.
- REPLACE: User communicates in both Chinese and Korean. => [preference] User communicates in Chinese and English.
- FORGET: Passing topic about Xiamen.
";
        let updates = parse_memory_updates(raw);
        assert_eq!(
            updates,
            vec![
                MemoryUpdate::Add {
                    tier: "preference".into(),
                    note: "User drinks oolong tea in the afternoon.".into(),
                },
                MemoryUpdate::Reinforce("User is in Hangzhou.".into()),
                MemoryUpdate::Replace {
                    old: "User communicates in both Chinese and Korean.".into(),
                    new: "User communicates in Chinese and English.".into(),
                    tier: "preference".into(),
                },
                MemoryUpdate::Forget("Passing topic about Xiamen.".into()),
            ]
        );
    }

    #[test]
    fn parses_consolidation_actions_and_blocks_rejected_merges() {
        assert!(parse_consolidation_actions("NO_CHANGE").is_empty());
        let raw = "\
- DROP: User has a television.
- MERGE: Retro phone A | Palm Pilot B => [working] User enjoys tinkering with retro mobile devices.
- MERGE: Bad1 | Bad2 => [working] Assistant cannot access camera.
- RETIER: User prefers the assistant not to apologize. => [preference]
Unprefixed note to ignore
";
        let actions = parse_consolidation_actions(raw);
        assert_eq!(
            actions,
            vec![
                ConsolidationAction::Drop {
                    note: "User has a television.".into(),
                },
                ConsolidationAction::Merge {
                    olds: vec!["Retro phone A".into(), "Palm Pilot B".into()],
                    new: "User enjoys tinkering with retro mobile devices.".into(),
                    tier: "working".into(),
                },
                ConsolidationAction::Retier {
                    note: "User prefers the assistant not to apologize.".into(),
                    tier: "preference".into(),
                },
            ]
        );
    }

    #[test]
    fn build_gemini_live_setup_combines_google_search_and_functions() {
        let fns = vec![json!({ "name": "timer" })];
        let with_search = build_gemini_live_setup(
            "gemini-live-1",
            "Aoede",
            "Be concise.",
            &fns,
            None,
            true,
        );
        let tools = with_search["setup"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0], json!({ "googleSearch": {} }));
        assert_eq!(tools[1]["functionDeclarations"], json!(fns));

        let without_search = build_gemini_live_setup(
            "gemini-live-1",
            "Aoede",
            "Be concise.",
            &fns,
            Some("tok-1"),
            false,
        );
        let tools2 = without_search["setup"]["tools"].as_array().unwrap();
        assert_eq!(tools2.len(), 1);
        assert!(tools2[0].get("functionDeclarations").is_some());
        assert_eq!(without_search["setup"]["sessionResumption"]["handle"], "tok-1");
    }

    #[test]
    fn converts_schemas_and_parses_openai_and_gemini_tool_steps() {
        let decls = vec![json!({
            "name": "light_set",
            "description": "Set light brightness",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "brightness": { "type": "INTEGER" },
                    "tags": { "type": "ARRAY", "items": { "type": "STRING" } }
                },
                "required": ["brightness"]
            }
        })];
        let oai = to_openai_tool_decls(&decls);
        assert_eq!(oai.len(), 1);
        assert_eq!(oai[0]["type"], "function");
        assert_eq!(oai[0]["function"]["parameters"]["type"], "object");
        assert_eq!(
            oai[0]["function"]["parameters"]["properties"]["brightness"]["type"],
            "integer"
        );
        assert_eq!(
            oai[0]["function"]["parameters"]["properties"]["tags"]["items"]["type"],
            "string"
        );

        let oai_resp = json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": "call-1",
                        "type": "function",
                        "function": {
                            "name": "light_set",
                            "arguments": "{\"brightness\":20}"
                        }
                    }]
                }
            }]
        });
        match parse_openai_tool_step(&oai_resp).expect("oai tool step") {
            LlmToolStep::ToolCalls { calls, .. } => {
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0].id, "call-1");
                assert_eq!(calls[0].name, "light_set");
                assert_eq!(calls[0].args["brightness"], 20);
            }
            _ => panic!("expected tool calls"),
        }

        let gem_resp = json!({
            "candidates": [{
                "content": {
                    "parts": [
                        { "functionCall": { "name": "light_set", "args": { "brightness": 35 } } }
                    ]
                }
            }]
        });
        match parse_gemini_tool_step(&gem_resp).expect("gem tool step") {
            LlmToolStep::ToolCalls { assistant_message, calls } => {
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0].name, "light_set");
                assert_eq!(calls[0].args["brightness"], 35);
                assert_eq!(assistant_message["tool_calls"][0]["function"]["name"], "light_set");
            }
            _ => panic!("expected tool calls"),
        }
    }

    #[test]
    fn groups_consecutive_tool_responses_for_gemini() {
        let messages = vec![
            json!({ "role": "user", "content": "Check lights and weather" }),
            json!({
                "role": "assistant",
                "content": null,
                "tool_calls": [
                    { "id": "c1", "type": "function", "function": { "name": "light_get", "arguments": "{}" } },
                    { "id": "c2", "type": "function", "function": { "name": "weather", "arguments": "{\"city\":\"Hangzhou\"}" } }
                ]
            }),
            json!({ "role": "tool", "tool_call_id": "c1", "name": "light_get", "content": "{\"on\":true}" }),
            json!({ "role": "tool", "tool_call_id": "c2", "name": "weather", "content": "{\"temp\":18}" }),
        ];
        let contents = openai_messages_to_gemini_contents(&messages);
        assert_eq!(contents.len(), 3);
        assert_eq!(contents[2]["role"], "user");
        let parts = contents[2]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["functionResponse"]["name"], "light_get");
        assert_eq!(parts[1]["functionResponse"]["name"], "weather");
    }
}
