use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde_json::{json, Value};

pub fn build_qwen_realtime_url(base_ws: &str, model: &str) -> String {
    let base = base_ws.trim().trim_end_matches('/');
    let sep = if base.contains('?') { '&' } else { '?' };
    format!("{base}{sep}model={}", model.trim())
}

fn lowercase_schema_types(val: &mut Value) {
    match val {
        Value::Object(map) => {
            if let Some(Value::String(t)) = map.get_mut("type") {
                *t = t.to_ascii_lowercase();
            }
            for v in map.values_mut() {
                lowercase_schema_types(v);
            }
        }
        Value::Array(arr) => {
            for v in arr.iter_mut() {
                lowercase_schema_types(v);
            }
        }
        _ => {}
    }
}

pub fn to_qwen_tool_decl(gemini_decl: &Value) -> Value {
    let name = gemini_decl
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("");
    let description = gemini_decl
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or(name);
    let mut parameters = gemini_decl
        .get("parameters")
        .cloned()
        .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
    lowercase_schema_types(&mut parameters);
    if !parameters.is_object() {
        parameters = json!({ "type": "object", "properties": {} });
    }
    json!({
        "type": "function",
        "name": name,
        "description": description,
        "parameters": parameters
    })
}

pub fn build_qwen_session_update(
    voice: &str,
    instructions: &str,
    tool_decls: &[Value],
) -> Value {
    let silence_duration_ms = std::env::var("MAYPHUS_VAD_SILENCE_MS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|v| v.clamp(300, 2000))
        .unwrap_or(800);
    let vad_threshold = std::env::var("MAYPHUS_QWEN_VAD_THRESHOLD")
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .map(|v| v.clamp(0.1, 0.99))
        .unwrap_or(0.75);
    let mut session = json!({
        "modalities": ["text", "audio"],
        "voice": voice.trim(),
        "instructions": instructions,
        "input_audio_format": "pcm",
        "output_audio_format": "pcm",
        "turn_detection": {
            "type": "server_vad",
            "threshold": vad_threshold,
            "prefix_padding_ms": 300,
            "silence_duration_ms": silence_duration_ms,
            "create_response": true,
            "interrupt_response": true
        }
    });
    if !tool_decls.is_empty() {
        let tools: Vec<Value> = tool_decls.iter().map(to_qwen_tool_decl).collect();
        session["tools"] = Value::Array(tools);
    }
    json!({
        "type": "session.update",
        "session": session
    })
}

pub fn encode_qwen_pcm_frame(pcm: &[u8]) -> String {
    let b64 = B64.encode(pcm);
    let mut payload = String::with_capacity(b64.len() + 64);
    payload.push_str(r#"{"type":"input_audio_buffer.append","audio":""#);
    payload.push_str(&b64);
    payload.push_str(r#""}"#);
    payload
}

pub fn encode_qwen_audio_commit_frame() -> String {
    r#"{"type":"input_audio_buffer.commit"}"#.to_string()
}

pub fn encode_qwen_image_frame(data_b64: &str) -> Result<String, String> {
    let clean_data = data_b64.trim();
    if clean_data.is_empty() {
        return Err("image data is empty".into());
    }
    if clean_data.len() > 2_800_000 {
        return Err("image payload exceeds 2 MB limit".into());
    }
    Ok(json!({
        "type": "input_image_buffer.append",
        "image": clean_data
    })
    .to_string())
}

pub fn encode_qwen_tool_output_frames(call_id: &str, res: &Value) -> [String; 2] {
    let output_str = serde_json::to_string(res).unwrap_or_else(|_| "{}".into());
    let item_frame = json!({
        "type": "conversation.item.create",
        "item": {
            "type": "function_call_output",
            "call_id": call_id,
            "output": output_str
        }
    })
    .to_string();
    let create_frame = r#"{"type":"response.create"}"#.to_string();
    [item_frame, create_frame]
}

pub fn encode_qwen_text_prompt_frames(text: &str) -> [String; 2] {
    let item_frame = json!({
        "type": "conversation.item.create",
        "item": {
            "type": "message",
            "role": "user",
            "content": [{
                "type": "input_text",
                "text": text
            }]
        }
    })
    .to_string();
    let create_frame = r#"{"type":"response.create"}"#.to_string();
    [item_frame, create_frame]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_qwen_realtime_url_with_model() {
        assert_eq!(
            build_qwen_realtime_url("wss://dashscope.aliyuncs.com/api-ws/v1/realtime/", "qwen3.8-omni-flash-realtime"),
            "wss://dashscope.aliyuncs.com/api-ws/v1/realtime?model=qwen3.8-omni-flash-realtime"
        );
        assert_eq!(
            build_qwen_realtime_url("wss://example.com/ws?foo=1", "qwen3.8-omni-flash-realtime"),
            "wss://example.com/ws?foo=1&model=qwen3.8-omni-flash-realtime"
        );
    }

    #[test]
    fn lowercases_gemini_schema_types_for_qwen() {
        let g = json!({
            "name": "timer",
            "description": "Set a timer",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "action": { "type": "STRING" },
                    "tags": { "type": "ARRAY", "items": { "type": "STRING" } }
                },
                "required": ["action"]
            }
        });
        let q = to_qwen_tool_decl(&g);
        assert_eq!(q["type"], "function");
        assert_eq!(q["name"], "timer");
        assert_eq!(q["parameters"]["type"], "object");
        assert_eq!(q["parameters"]["properties"]["action"]["type"], "string");
        assert_eq!(q["parameters"]["properties"]["tags"]["type"], "array");
        assert_eq!(q["parameters"]["properties"]["tags"]["items"]["type"], "string");
    }

    #[test]
    fn builds_qwen_session_update_and_frames() {
        let upd = build_qwen_session_update("Tina", "Be concise.", &[json!({
            "name": "weather",
            "description": "Get weather",
            "parameters": { "type": "OBJECT", "properties": { "city": { "type": "STRING" } } }
        })]);
        assert_eq!(upd["type"], "session.update");
        assert_eq!(upd["session"]["voice"], "Tina");
        assert_eq!(upd["session"]["input_audio_format"], "pcm");
        assert_eq!(upd["session"]["output_audio_format"], "pcm");
        assert_eq!(upd["session"]["turn_detection"]["type"], "server_vad");
        assert_eq!(upd["session"]["turn_detection"]["threshold"], 0.75);
        assert_eq!(upd["session"]["turn_detection"]["silence_duration_ms"], 800);
        assert_eq!(upd["session"]["tools"][0]["type"], "function");
        assert_eq!(upd["session"]["tools"][0]["parameters"]["type"], "object");

        let pcm: Value = serde_json::from_str(&encode_qwen_pcm_frame(&[1, 2, 3, 4])).unwrap();
        assert_eq!(pcm["type"], "input_audio_buffer.append");
        assert_eq!(pcm["audio"], B64.encode([1, 2, 3, 4]));

        let commit: Value = serde_json::from_str(&encode_qwen_audio_commit_frame()).unwrap();
        assert_eq!(commit["type"], "input_audio_buffer.commit");

        let [out_item, resp_create] = encode_qwen_tool_output_frames("call_1", &json!({ "ok": true }));
        let v1: Value = serde_json::from_str(&out_item).unwrap();
        let v2: Value = serde_json::from_str(&resp_create).unwrap();
        assert_eq!(v1["type"], "conversation.item.create");
        assert_eq!(v1["item"]["type"], "function_call_output");
        assert_eq!(v1["item"]["call_id"], "call_1");
        assert_eq!(v1["item"]["output"], r#"{"ok":true}"#);
        assert_eq!(v2["type"], "response.create");

        let [p_item, p_resp] = encode_qwen_text_prompt_frames("Greet owner");
        let pv1: Value = serde_json::from_str(&p_item).unwrap();
        let pv2: Value = serde_json::from_str(&p_resp).unwrap();
        assert_eq!(pv1["type"], "conversation.item.create");
        assert_eq!(pv1["item"]["role"], "user");
        assert_eq!(pv1["item"]["content"][0]["type"], "input_text");
        assert_eq!(pv1["item"]["content"][0]["text"], "Greet owner");
        assert_eq!(pv2["type"], "response.create");
    }
}
