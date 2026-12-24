mod audio;
mod sse;
mod turn;

pub use audio::*;
pub use sse::*;
pub use turn::*;

use crate::config::{
    DEFAULT_DASHSCOPE_BASE_URL, DEFAULT_PIPELINE_ASR_MODEL, DEFAULT_PIPELINE_LLM_MODEL,
    DEFAULT_PIPELINE_TTS_MODEL, DEFAULT_PIPELINE_VOICE,
};
use crate::profile::AgentProfile;
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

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

pub fn standalone_tool_decls(profile: &AgentProfile, has_peer: bool) -> (Value, Vec<&'static str>) {
    let mut tools = Vec::new();
    let mut names = Vec::new();
    if profile.tool_allowed("timer") {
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
    if profile.tool_allowed("weather") {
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
    if profile.tool_allowed("memory_write") {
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
    if has_peer && profile.tool_allowed("media_control") {
        names.push("media_control");
        tools.push(json!({
            "type": "function",
            "function": {
                "name": "media_control",
                "description": "Control playback, volume, HDMI CEC display power, or query status/library on the connected media/HDMI player.",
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
    if has_peer && profile.tool_allowed("media_play") {
        names.push("media_play");
        tools.push(json!({
            "type": "function",
            "function": {
                "name": "media_play",
                "description": "Play video, shows, or music fullscreen on the connected media/HDMI player. Searches local library first, then YouTube.",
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
    if has_peer && profile.tool_allowed("delegate") {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::a2ui::extract_card_summary;
    use crate::profile::ProfilePatch;

    #[test]
    fn parses_profile_and_builds_a2ui_summaries() {
        let patch: ProfilePatch =
            serde_json::from_str(include_str!("../../../profiles/old-man.json")).expect("old-man");
        let mut elder = AgentProfile::default();
        elder.apply_patch(&patch);
        assert_eq!(elder.language, "zh");
        let (_decls, names_no_peer) = standalone_tool_decls(&elder, false);
        assert!(names_no_peer.contains(&"weather"));
        assert!(names_no_peer.contains(&"timer"));
        assert!(!names_no_peer.contains(&"memory_write"));
        assert!(!names_no_peer.contains(&"media_control"));
        assert!(!names_no_peer.contains(&"media_play"));

        let (_decls_p, names_peer) = standalone_tool_decls(&elder, true);
        assert!(names_peer.contains(&"media_control"));
        assert!(names_peer.contains(&"media_play"));
        assert!(!names_peer.contains(&"delegate"));

        let default_profile = AgentProfile::default();
        let (_decls_d, names_default_peer) = standalone_tool_decls(&default_profile, true);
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
                assert!(body.contains(r#""tool":"media_control""#));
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
            "media_control",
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
        let mut vad = VadTracker::default().with_silence_hangover(4);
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
