mod memory;

pub use memory::*;

use serde_json::{json, Value};

pub const DEFAULT_GEMINI_TTS_BASE: &str = "https://generativelanguage.googleapis.com/v1beta";
pub const DEFAULT_FAST_GEMINI_MODEL: &str = "gemini-3.5-flash-lite";

#[derive(Debug, Clone, Copy)]
pub struct TextLlmConfig<'a> {
    pub llm_api_key: &'a str,
    pub llm_base_url: &'a str,
    pub llm_model: &'a str,
    pub gemini_api_key: &'a str,
    pub gemini_model: &'a str,
    pub gemini_hard_model: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmRoute {
    /// Non-real-time daily agent & background work (prefers DeepInfra DeepSeek when configured).
    Daily,
    /// Real-time voice delegation (prefers snappy Gemini 3.6 Flash when configured).
    Fast,
    /// Hard reasoning / multi-step recovery (prefers Gemini 4 Helium when configured).
    Hard,
}

impl LlmRoute {
    pub fn as_str(&self) -> &'static str {
        match self {
            LlmRoute::Daily => "daily",
            LlmRoute::Fast => "fast",
            LlmRoute::Hard => "hard",
        }
    }
}

pub fn resolve_tool_step_target<'a>(
    llm: TextLlmConfig<'a>,
    route: LlmRoute,
) -> Result<(&'static str, &'a str), String> {
    let has_openai = !llm.llm_api_key.trim().is_empty();
    let has_gemini = !llm.gemini_api_key.trim().is_empty();
    let gemini_fast = llm.gemini_model.trim().trim_start_matches("models/");
    let gemini_hard = {
        let h = llm.gemini_hard_model.trim().trim_start_matches("models/");
        if h.is_empty() { gemini_fast } else { h }
    };
    let openai_model = llm.llm_model.trim();
    match route {
        LlmRoute::Daily => {
            if has_openai {
                Ok(("openai", openai_model))
            } else {
                Err("MAYPHUS_LLM_API_KEY is required for daily route".into())
            }
        }
        LlmRoute::Fast => {
            if has_gemini {
                Ok(("gemini", gemini_fast))
            } else {
                Err("GEMINI_API_KEY is required for fast route".into())
            }
        }
        LlmRoute::Hard => {
            if has_gemini {
                Ok(("gemini", gemini_hard))
            } else {
                Err("GEMINI_API_KEY is required for hard route".into())
            }
        }
    }
}

impl<'a> TextLlmConfig<'a> {
    pub fn is_configured(&self) -> bool {
        !self.llm_api_key.trim().is_empty() || !self.gemini_api_key.trim().is_empty()
    }
}

fn extract_gemini_text(body: &Value) -> String {
    body.pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter(|p| p.get("thought").and_then(Value::as_bool) != Some(true))
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
                .to_string()
        })
        .unwrap_or_default()
}

async fn post_json_with_retry(
    client: &reqwest::Client,
    url: &str,
    auth_header: (&str, &str),
    payload: &Value,
    timeout_secs: u64,
) -> Result<reqwest::Response, String> {
    let mut last_err = String::new();
    for attempt in 0..2 {
        let mut req = client
            .post(url)
            .timeout(std::time::Duration::from_secs(timeout_secs))
            .json(payload);
        if !auth_header.1.is_empty() {
            req = req.header(auth_header.0, auth_header.1);
        }
        match req.send().await {
            Ok(resp) => return Ok(resp),
            Err(err) => {
                last_err = err.to_string();
                if attempt == 0 {
                    tracing::debug!("HTTP POST transport error to {url} ({last_err}); retrying once");
                    tokio::time::sleep(std::time::Duration::from_millis(350)).await;
                }
            }
        }
    }
    Err(last_err)
}

pub async fn call_fast_json_llm(
    client: &reqwest::Client,
    llm: TextLlmConfig<'_>,
    prompt: &str,
    timeout_secs: u64,
) -> Result<String, String> {
    if llm.gemini_api_key.trim().is_empty() {
        return Err("GEMINI_API_KEY is required for fast JSON LLM".into());
    }
    let model = std::env::var("MAYPHUS_FAST_LLM_MODEL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_FAST_GEMINI_MODEL.into());
    let model = model.trim_start_matches("models/");
    let url = format!("{DEFAULT_GEMINI_TTS_BASE}/models/{model}:generateContent");
    let payload = json!({
        "contents": [{ "role": "user", "parts": [{ "text": prompt }] }],
        "generationConfig": {
            "thinkingConfig": { "thinkingLevel": "MINIMAL" },
            "responseMimeType": "application/json",
            "temperature": 0.1,
            "maxOutputTokens": 800
        }
    });
    let res = post_json_with_retry(
        client,
        &url,
        ("x-goog-api-key", llm.gemini_api_key.trim()),
        &payload,
        timeout_secs,
    )
    .await?;
    if !res.status().is_success() {
        let status = res.status();
        let body = res.text().await.unwrap_or_default();
        return Err(format!("Gemini fast JSON HTTP {status}: {body}"));
    }
    let body: Value = res.json().await.map_err(|e| e.to_string())?;
    let text = extract_gemini_text(&body);
    if text.is_empty() {
        return Err("Gemini fast JSON returned empty text".into());
    }
    Ok(text)
}

pub async fn call_text_llm(
    client: &reqwest::Client,
    llm: TextLlmConfig<'_>,
    prompt: &str,
    timeout_secs: u64,
) -> Result<String, String> {
    if !llm.llm_api_key.trim().is_empty() {
        let base = llm.llm_base_url.trim().trim_end_matches('/');
        let url = format!("{base}/chat/completions");
        return async {
            let bearer = format!("Bearer {}", llm.llm_api_key.trim());
            let payload = json!({
                "model": llm.llm_model.trim(),
                "messages": [{ "role": "user", "content": prompt }],
                "temperature": 0.2
            });
            let res = post_json_with_retry(
                client,
                &url,
                ("authorization", &bearer),
                &payload,
                timeout_secs,
            )
            .await?;
            if !res.status().is_success() {
                let status = res.status();
                let body = res.text().await.unwrap_or_default();
                return Err(format!("OpenAI-compatible LLM HTTP {status}: {body}"));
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
    }

    if llm.gemini_api_key.trim().is_empty() {
        return Err("Neither MAYPHUS_LLM_API_KEY nor GEMINI_API_KEY is configured".into());
    }
    let model = llm.gemini_model.trim().trim_start_matches("models/");
    let url = format!("{DEFAULT_GEMINI_TTS_BASE}/models/{model}:generateContent");
    let payload = json!({
        "contents": [{ "role": "user", "parts": [{ "text": prompt }] }]
    });
    let res = post_json_with_retry(
        client,
        &url,
        ("x-goog-api-key", llm.gemini_api_key.trim()),
        &payload,
        timeout_secs,
    )
    .await?;
    if !res.status().is_success() {
        let status = res.status();
        let body = res.text().await.unwrap_or_default();
        let snippet = crate::types::truncate_chars_ellipsis(body.trim(), 300);
        return Err(if snippet.is_empty() {
            format!("Gemini text HTTP {status}")
        } else {
            format!("Gemini text HTTP {status}: {snippet}")
        });
    }
    let body: Value = res.json().await.map_err(|e| e.to_string())?;
    Ok(extract_gemini_text(&body))
}

/// Analyze a single base64-encoded image (JPEG/PNG/WebP) with a text prompt using
/// Gemini multimodal (preferred when `GEMINI_API_KEY` is configured) or an
/// OpenAI-compatible vision chat-completions endpoint.
pub async fn call_vision_llm(
    client: &reqwest::Client,
    llm: TextLlmConfig<'_>,
    mime_type: &str,
    data_b64: &str,
    prompt: &str,
    timeout_secs: u64,
) -> Result<String, String> {
    let clean_mime = mime_type.trim();
    let clean_b64 = data_b64.trim();
    if clean_b64.is_empty() {
        return Err("empty image data for vision LLM".into());
    }
    let clean_prompt = if prompt.trim().is_empty() {
        "Describe what you see concisely."
    } else {
        prompt.trim()
    };

    if !llm.gemini_api_key.trim().is_empty() {
        let model = std::env::var("MAYPHUS_VISION_MODEL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| llm.gemini_model.trim().to_string());
        let model = model.trim_start_matches("models/");
        let url = format!("{DEFAULT_GEMINI_TTS_BASE}/models/{model}:generateContent");
        let payload = json!({
            "contents": [{
                "role": "user",
                "parts": [
                    { "text": clean_prompt },
                    { "inline_data": { "mime_type": clean_mime, "data": clean_b64 } }
                ]
            }],
            "generationConfig": {
                "temperature": 0.2,
                "maxOutputTokens": 600
            }
        });
        let res = post_json_with_retry(
            client,
            &url,
            ("x-goog-api-key", llm.gemini_api_key.trim()),
            &payload,
            timeout_secs,
        )
        .await?;
        if !res.status().is_success() {
            let status = res.status();
            let body = res.text().await.unwrap_or_default();
            let snippet = crate::types::truncate_chars_ellipsis(body.trim(), 300);
            return Err(if snippet.is_empty() {
                format!("Gemini vision HTTP {status}")
            } else {
                format!("Gemini vision HTTP {status}: {snippet}")
            });
        }
        let body: Value = res.json().await.map_err(|e| e.to_string())?;
        let text = extract_gemini_text(&body);
        if text.is_empty() {
            return Err("Gemini vision returned empty text".into());
        }
        return Ok(text);
    }

    if !llm.llm_api_key.trim().is_empty() {
        let base = llm.llm_base_url.trim().trim_end_matches('/');
        let url = format!("{base}/chat/completions");
        let bearer = format!("Bearer {}", llm.llm_api_key.trim());
        let data_uri = format!("data:{clean_mime};base64,{clean_b64}");
        let payload = json!({
            "model": llm.llm_model.trim(),
            "messages": [{
                "role": "user",
                "content": [
                    { "type": "text", "text": clean_prompt },
                    { "type": "image_url", "image_url": { "url": data_uri } }
                ]
            }],
            "temperature": 0.2
        });
        let res = post_json_with_retry(
            client,
            &url,
            ("authorization", &bearer),
            &payload,
            timeout_secs,
        )
        .await?;
        if !res.status().is_success() {
            let status = res.status();
            let body = res.text().await.unwrap_or_default();
            return Err(format!("OpenAI-compatible vision HTTP {status}: {body}"));
        }
        let body: Value = res.json().await.map_err(|e| e.to_string())?;
        return Ok(body
            .pointer("/choices/0/message/content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string());
    }

    Err("Neither GEMINI_API_KEY nor MAYPHUS_LLM_API_KEY is configured for vision".into())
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

pub use crate::types::{lowercase_json_schema, to_openai_tool_decls};

pub fn parse_openai_tool_step(body: &Value) -> Result<LlmToolStep, String> {
    let msg = body
        .pointer("/choices/0/message")
        .cloned()
        .ok_or_else(|| "OpenAI-compatible LLM response missing choices[0].message".to_string())?;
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
                if let Some(raw_parts) = msg
                    .get("_gemini_parts")
                    .and_then(|v| v.as_array())
                    .filter(|arr| !arr.is_empty())
                {
                    contents.push(json!({ "role": "model", "parts": raw_parts.clone() }));
                    continue;
                }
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
        } else if p.get("thought").and_then(Value::as_bool) != Some(true) {
            if let Some(t) = p.get("text").and_then(|v| v.as_str()) {
                if !t.is_empty() {
                    texts.push(t.to_string());
                }
            }
        }
    }
    if !calls.is_empty() {
        let content = texts.join("\n").trim().to_string();
        return Ok(LlmToolStep::ToolCalls {
            assistant_message: json!({
                "role": "assistant",
                "content": if content.is_empty() { Value::Null } else { json!(content) },
                "tool_calls": oai_calls,
                "_gemini_parts": Value::Array(parts.clone())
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
    call_text_llm_tool_step_routed(
        client,
        llm,
        system,
        messages,
        tools,
        LlmRoute::Daily,
        timeout_secs,
    )
    .await
}

pub async fn call_text_llm_tool_step_routed(
    client: &reqwest::Client,
    llm: TextLlmConfig<'_>,
    system: &str,
    messages: &[Value],
    tools: &[Value],
    route: LlmRoute,
    timeout_secs: u64,
) -> Result<LlmToolStep, String> {
    let (provider, model) = resolve_tool_step_target(llm, route)?;
    if provider == "openai" {
        let base = llm.llm_base_url.trim().trim_end_matches('/');
        let url = format!("{base}/chat/completions");
        let mut oai_msgs = Vec::with_capacity(messages.len() + 1);
        if !system.trim().is_empty() {
            oai_msgs.push(json!({ "role": "system", "content": system }));
        }
        oai_msgs.extend(messages.iter().cloned().map(|mut m| {
            if let Some(obj) = m.as_object_mut() {
                obj.remove("_gemini_parts");
            }
            m
        }));
        let mut payload = json!({
            "model": model,
            "messages": oai_msgs,
            "temperature": 0.1
        });
        if !tools.is_empty() {
            payload["tools"] = Value::Array(to_openai_tool_decls(tools));
            payload["tool_choice"] = json!("auto");
        }
        return async {
            let bearer = format!("Bearer {}", llm.llm_api_key.trim());
            let res = post_json_with_retry(
                client,
                &url,
                ("authorization", &bearer),
                &payload,
                timeout_secs,
            )
            .await?;
            if !res.status().is_success() {
                let status = res.status();
                let body = res.text().await.unwrap_or_default();
                return Err(format!("OpenAI-compatible LLM HTTP {status}: {body}"));
            }
            let body: Value = res.json().await.map_err(|e| e.to_string())?;
            parse_openai_tool_step(&body)
        }
        .await;
    }

    let url = format!("{DEFAULT_GEMINI_TTS_BASE}/models/{model}:generateContent");
    let mut payload = json!({
        "contents": openai_messages_to_gemini_contents(messages),
        "generationConfig": {
            "temperature": 0.1,
            "thinkingConfig": { "thinkingLevel": "MINIMAL" }
        }
    });
    if !system.trim().is_empty() {
        payload["systemInstruction"] = json!({ "parts": [{ "text": system }] });
    }
    if !tools.is_empty() {
        payload["tools"] = json!([{ "functionDeclarations": crate::types::to_gemini_tool_decls(tools) }]);
    }
    let res = post_json_with_retry(
        client,
        &url,
        ("x-goog-api-key", llm.gemini_api_key.trim()),
        &payload,
        timeout_secs,
    )
    .await?;
    if !res.status().is_success() {
        let status = res.status();
        let body = res.text().await.unwrap_or_default();
        let snippet = crate::types::truncate_chars_ellipsis(body.trim(), 300);
        return Err(if snippet.is_empty() {
            format!("Gemini text HTTP {status}")
        } else {
            format!("Gemini text HTTP {status}: {snippet}")
        });
    }
    let body: Value = res.json().await.map_err(|e| e.to_string())?;
    parse_gemini_tool_step(&body)
}

pub fn web_search_tool_decl() -> Value {
    json!({
        "name": "web_search",
        "description": "Search the live web for current news, prices, sports, facts, or up-to-date information. Do not use for weather (use weather tool).",
        "parameters": {
            "type": "OBJECT",
            "properties": {
                "query": { "type": "STRING", "description": "Concise search query" }
            },
            "required": ["query"]
        }
    })
}

pub async fn search_web_dashscope(
    client: &reqwest::Client,
    api_key: &str,
    query: &str,
) -> Result<String, String> {
    let key = api_key.trim();
    if key.is_empty() {
        return Err("DASHSCOPE_API_KEY is not configured".into());
    }
    let q = query.trim();
    if q.is_empty() {
        return Err("query is empty".into());
    }
    let model = std::env::var("MAYPHUS_QWEN_SEARCH_MODEL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| crate::config::DEFAULT_DASHSCOPE_LLM_MODEL.into());
    let url = format!("{}/chat/completions", crate::config::DEFAULT_DASHSCOPE_LLM_BASE_URL);
    let bearer = format!("Bearer {key}");
    let payload = json!({
        "model": model,
        "enable_search": true,
        "search_options": {
            "forced_search": true,
            "search_strategy": "turbo"
        },
        "messages": [
            {
                "role": "system",
                "content": "Answer concisely and factually in plain text based on live web search results. Include specific dates/numbers when relevant. No markdown or URLs."
            },
            {
                "role": "user",
                "content": q
            }
        ]
    });
    let res = post_json_with_retry(
        client,
        &url,
        ("Authorization", &bearer),
        &payload,
        15,
    )
    .await?;
    if !res.status().is_success() {
        let status = res.status();
        let body = res.text().await.unwrap_or_default();
        return Err(format!("DashScope web search HTTP {status}: {body}"));
    }
    let body: Value = res.json().await.map_err(|e| e.to_string())?;
    let text = body
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    if text.is_empty() {
        return Err("DashScope web search returned empty content".into());
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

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
- ADD: User camera is inaccessible to the assistant and cannot be viewed.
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

    #[test]
    fn preserves_gemini_thought_signature_and_hides_thought_text() {
        let final_resp = json!({
            "candidates": [{
                "content": {
                    "parts": [
                        { "thought": true, "text": "internal reasoning" },
                        { "text": "It's 8°C and drizzling." }
                    ]
                }
            }]
        });
        match parse_gemini_tool_step(&final_resp).expect("final text step") {
            LlmToolStep::FinalText(t) => assert_eq!(t, "It's 8°C and drizzling."),
            _ => panic!("expected final text"),
        }

        let tool_resp = json!({
            "candidates": [{
                "content": {
                    "parts": [
                        { "thought": true, "text": "calling weather tool" },
                        {
                            "functionCall": { "name": "weather", "args": { "city": "Hangzhou" } },
                            "thoughtSignature": "sig_abc"
                        }
                    ]
                }
            }]
        });
        let assistant_msg = match parse_gemini_tool_step(&tool_resp).expect("tool call step") {
            LlmToolStep::ToolCalls { assistant_message, calls } => {
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0].name, "weather");
                assert!(assistant_message["content"].is_null());
                assistant_message
            }
            _ => panic!("expected tool calls"),
        };

        let contents = openai_messages_to_gemini_contents(&[
            json!({ "role": "user", "content": "Weather?" }),
            assistant_msg,
            json!({ "role": "tool", "tool_call_id": "gem_call_1", "name": "weather", "content": "{\"temp\":8}" }),
        ]);
        assert_eq!(contents.len(), 3);
        assert_eq!(contents[1]["role"], "model");
        assert_eq!(contents[1]["parts"][0]["thought"], true);
        assert_eq!(contents[1]["parts"][1]["thoughtSignature"], "sig_abc");
        assert_eq!(contents[1]["parts"][1]["functionCall"]["name"], "weather");
    }

    #[test]
    fn extract_gemini_text_skips_thought_parts() {
        let body = json!({
            "candidates": [{
                "content": {
                    "parts": [
                        { "thought": true, "text": "let me think..." },
                        { "text": "{\"action\":\"picture\",\"query\":\"Cat\"}" }
                    ]
                }
            }]
        });
        assert_eq!(
            extract_gemini_text(&body),
            "{\"action\":\"picture\",\"query\":\"Cat\"}"
        );
    }

    #[test]
    fn resolves_three_tier_tool_step_targets() {
        let both = TextLlmConfig {
            llm_api_key: "di-key",
            llm_base_url: "https://api.deepinfra.com/v1/openai",
            llm_model: "deepseek-ai/DeepSeek-V4.1-Flash-1214",
            gemini_api_key: "gem-key",
            gemini_model: "gemini-3.6-flash",
            gemini_hard_model: "gemini-4-helium",
        };
        assert_eq!(
            resolve_tool_step_target(both, LlmRoute::Daily).unwrap(),
            ("openai", "deepseek-ai/DeepSeek-V4.1-Flash-1214")
        );
        assert_eq!(
            resolve_tool_step_target(both, LlmRoute::Fast).unwrap(),
            ("gemini", "gemini-3.6-flash")
        );
        assert_eq!(
            resolve_tool_step_target(both, LlmRoute::Hard).unwrap(),
            ("gemini", "gemini-4-helium")
        );

        let gem_only = TextLlmConfig {
            llm_api_key: "",
            ..both
        };
        assert_eq!(
            resolve_tool_step_target(gem_only, LlmRoute::Daily),
            Err("MAYPHUS_LLM_API_KEY is required for daily route".into())
        );
        assert_eq!(
            resolve_tool_step_target(gem_only, LlmRoute::Fast).unwrap(),
            ("gemini", "gemini-3.6-flash")
        );
        assert_eq!(
            resolve_tool_step_target(gem_only, LlmRoute::Hard).unwrap(),
            ("gemini", "gemini-4-helium")
        );

        let oai_only = TextLlmConfig {
            gemini_api_key: "",
            ..both
        };
        assert_eq!(
            resolve_tool_step_target(oai_only, LlmRoute::Daily).unwrap(),
            ("openai", "deepseek-ai/DeepSeek-V4.1-Flash-1214")
        );
        assert_eq!(
            resolve_tool_step_target(oai_only, LlmRoute::Fast),
            Err("GEMINI_API_KEY is required for fast route".into())
        );
        assert_eq!(
            resolve_tool_step_target(oai_only, LlmRoute::Hard),
            Err("GEMINI_API_KEY is required for hard route".into())
        );
    }
}
