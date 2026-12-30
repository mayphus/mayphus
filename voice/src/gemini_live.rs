use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use mayphus::audio::encode_pcm16_wav;
use mayphus::llm::DEFAULT_GEMINI_TTS_BASE;
use serde_json::{json, Value};

pub const DEFAULT_GEMINI_LIVE_WS: &str =
    "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";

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
        tool_entries.push(json!({ "functionDeclarations": mayphus::types::to_gemini_tool_decls(tools) }));
    }
    if !tool_entries.is_empty() {
        setup["tools"] = Value::Array(tool_entries);
    }
    json!({ "setup": setup })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_gemini_live_setup_json() {
        let setup =
            build_gemini_live_setup("gemini-live-1", "Charon", "Be concise.", &[], None, false);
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
        assert_eq!(tools[1]["functionDeclarations"][0]["name"], "timer");
        assert_eq!(
            tools[1]["functionDeclarations"][0]["parameters"]["type"],
            "OBJECT"
        );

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
}
