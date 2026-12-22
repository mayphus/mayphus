use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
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
        return Ok(body
            .pointer("/choices/0/message/content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string());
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
) -> Value {
    build_gemini_live_setup_with_resumption(model, voice, instructions, tools, None)
}

pub fn build_gemini_live_setup_with_resumption(
    model: &str,
    voice: &str,
    instructions: &str,
    tools: &[Value],
    resumption_handle: Option<&str>,
) -> Value {
    let session_resumption = match resumption_handle.map(str::trim).filter(|s| !s.is_empty()) {
        Some(h) => json!({ "handle": h }),
        None => json!({}),
    };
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
        "realtimeInputConfig": {
            "automaticActivityDetection": {
                "disabled": false,
                "startOfSpeechSensitivity": "START_SENSITIVITY_HIGH",
                "endOfSpeechSensitivity": "END_SENSITIVITY_LOW",
                "prefixPaddingMs": 120,
                "silenceDurationMs": 600
            }
        },
        "inputAudioTranscription": {},
        "outputAudioTranscription": {}
    });
    if !tools.is_empty() {
        setup["tools"] = json!([{ "functionDeclarations": tools }]);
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
    Add(String),
    Reinforce(String),
    Replace { old: String, new: String },
    Forget(String),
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
        if let Some(rest) = cleaned.strip_prefix("ADD:").or_else(|| upper.starts_with("ADD:").then(|| &cleaned[4..])) {
            let fact = rest.trim();
            if !fact.is_empty() {
                out.push(MemoryUpdate::Add(fact.to_string()));
            }
        } else if let Some(rest) = cleaned.strip_prefix("REINFORCE:").or_else(|| upper.starts_with("REINFORCE:").then(|| &cleaned[10..])) {
            let q = rest.trim();
            if !q.is_empty() {
                out.push(MemoryUpdate::Reinforce(q.to_string()));
            }
        } else if let Some(rest) = cleaned.strip_prefix("REPLACE:").or_else(|| upper.starts_with("REPLACE:").then(|| &cleaned[8..])) {
            let pair = rest.split_once("=>").or_else(|| rest.split_once("->"));
            if let Some((old, new)) = pair {
                let o = old.trim();
                let n = new.trim();
                if !o.is_empty() && !n.is_empty() {
                    out.push(MemoryUpdate::Replace {
                        old: o.to_string(),
                        new: n.to_string(),
                    });
                }
            }
        } else if let Some(rest) = cleaned.strip_prefix("FORGET:").or_else(|| upper.starts_with("FORGET:").then(|| &cleaned[7..])) {
            let q = rest.trim();
            if !q.is_empty() {
                out.push(MemoryUpdate::Forget(q.to_string()));
            }
        } else {
            out.push(MemoryUpdate::Add(cleaned.to_string()));
        }
        if out.len() >= 4 {
            break;
        }
    }
    out
}

pub async fn synthesize_session_memory_updates(
    client: &reqwest::Client,
    llm: TextLlmConfig<'_>,
    transcript: &str,
    existing_memories: &[String],
) -> Result<Vec<MemoryUpdate>, String> {
    if !llm.is_configured() || transcript.trim().len() < 12 {
        return Ok(vec![]);
    }
    let existing = existing_memories
        .iter()
        .rev()
        .take(25)
        .rev()
        .cloned()
        .collect::<Vec<_>>()
        .join("\n- ");
    let prompt = format!(
        "Maintain Mayphus's living personal memory from this voice conversation.\n\
         Return 0 to 4 lines using ONLY these prefixes (no numbering, no markdown):\n\
         - ADD: <new durable fact, preference, routine, device, or ongoing project>\n\
         - REINFORCE: <exact existing memory that was clearly confirmed or relevant again>\n\
         - REPLACE: <old conflicting existing memory> => <updated fact>\n\
         - FORGET: <existing memory the user explicitly asked to forget or said is wrong>\n\
         Skip transient questions, trivia, stories, time checks, or one-off light toggles. \
         Do NOT infer language preferences, nationality, or location from a single short, ambiguous, or stray foreign-language ASR snippet (which may be a speech-recognition mishearing). \
         Only record language preferences if the user explicitly states them or sustains clear multi-turn conversation in that language. \
         If nothing should change, reply with exactly: NONE\n\n\
         Existing Memory:\n- {existing}\n\n\
         Conversation:\n{transcript}"
    );
    let text = call_text_llm(client, llm, &prompt, 15).await?;
    Ok(parse_memory_updates(&text))
}

pub async fn summarize_session_memory(
    client: &reqwest::Client,
    llm: TextLlmConfig<'_>,
    transcript: &str,
    existing_memories: &[String],
) -> Result<Vec<String>, String> {
    let updates = synthesize_session_memory_updates(client, llm, transcript, existing_memories).await?;
    Ok(updates
        .into_iter()
        .filter_map(|u| match u {
            MemoryUpdate::Add(f) | MemoryUpdate::Replace { new: f, .. } => Some(f),
            _ => None,
        })
        .collect())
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

pub async fn propose_scm_evolution(
    client: &reqwest::Client,
    llm: TextLlmConfig<'_>,
    current_scm: &str,
    transcript: &str,
    memories: &[String],
) -> Result<Option<String>, String> {
    if !llm.is_configured() || transcript.trim().is_empty() {
        return Ok(None);
    }
    let mem_text = memories
        .iter()
        .rev()
        .take(20)
        .rev()
        .cloned()
        .collect::<Vec<_>>()
        .join("\n- ");
    let prompt = format!(
        "You maintain Mayphus's living Scheme brain (`mayphus.scm`).\n\
         Decide whether this recent voice conversation warrants adding or updating a top-level Scheme form in `mayphus.scm`.\n\
         Only propose changes when there is a durable behavioral improvement, preference rule, voice prompt refinement, \
         useful `(tool ...)`, `(rule id (at/on ...) (do ...))`, `(on \"bus:...\" ...)`, `(every \"...\" ...)`, `(gate ...)`, or `(quiet-hours \"HH:MM\" \"HH:MM\")`.\n\
         Do NOT add one-off facts/memories here (those are stored separately in SQLite).\n\
         If no update is needed, reply with exactly: NO_CHANGE\n\
         If an update IS needed, reply with ONLY the new or updated top-level Scheme form(s) to merge (no prose, no markdown fences). \
         Do NOT repeat unchanged existing forms — they are preserved automatically.\n\n\
         Supported top-level forms:\n\
         - (prompt voice \"...\")\n\
         - (rule id \"description\")\n\
         - (principle id \"description\")\n\
         - (rule id (at sunrise|sunset|\"HH:MM\") (do ...)) or (rule id (on \"entity_id\" \"state\") (do ...))\n\
         - (fact key value)\n\
         - (tool name \"desc\" (params (arg \"desc\")) body...)\n\
         - (on \"bus:event\" body...)\n\
         - (every \"5m\" body...)\n\
         - (gate id (priority N) (when ...) (redirect target) (reason \"...\"))\n\
         - (quiet-hours \"HH:MM\" \"HH:MM\")\n\n\
         Current custom mayphus.scm:\n{current_scm}\n\n\
         Recent memories:\n- {mem_text}\n\n\
         Conversation:\n{transcript}"
    );
    let text = call_text_llm(client, llm, &prompt, 25).await?;
    Ok(extract_scm_evolution(&text))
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

        let setup = build_gemini_live_setup("gemini-live-1", "Charon", "Be concise.", &[]);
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
            setup["setup"]["generationConfig"]["speechConfig"]["voiceConfig"]["prebuiltVoiceConfig"]["voiceName"],
            "Charon"
        );

        let resumed = build_gemini_live_setup_with_resumption(
            "gemini-live-1",
            "Charon",
            "Be concise.",
            &[],
            Some("tok-123"),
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
        let raw = "\
- ADD: User drinks oolong tea in the afternoon.
- REINFORCE: User is in Hangzhou.
- REPLACE: User communicates in both Chinese and Korean. => User communicates in Chinese and English.
- FORGET: Passing topic about Xiamen.
";
        let updates = parse_memory_updates(raw);
        assert_eq!(
            updates,
            vec![
                MemoryUpdate::Add("User drinks oolong tea in the afternoon.".into()),
                MemoryUpdate::Reinforce("User is in Hangzhou.".into()),
                MemoryUpdate::Replace {
                    old: "User communicates in both Chinese and Korean.".into(),
                    new: "User communicates in Chinese and English.".into(),
                },
                MemoryUpdate::Forget("Passing topic about Xiamen.".into()),
            ]
        );
    }
}
