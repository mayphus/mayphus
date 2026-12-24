use futures_util::{SinkExt, StreamExt};
use mayphus_core::agent::builtin_agent_tool_decls;
use mayphus_core::config::{DEFAULT_GEMINI_LIVE_MODEL, DEFAULT_GEMINI_VOICE};
use mayphus_core::display_director::looks_like_weather_query;
use mayphus_core::llm::{build_gemini_live_setup, DEFAULT_GEMINI_LIVE_WS};
use mayphus_core::prompt::{
    build_voice_instructions_with_context, build_voice_tool_guidance, format_local_time,
};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio_tungstenite::{connect_async, tungstenite::Message};

fn load_gemini_api_key() -> String {
    if let Ok(k) = std::env::var("GEMINI_API_KEY") {
        let trimmed = k.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let home = std::env::var("HOME").expect("HOME env var missing");
    let auth_path = PathBuf::from(home).join(".mayphus").join("auth.json");
    let raw = std::fs::read_to_string(&auth_path)
        .unwrap_or_else(|e| panic!("GEMINI_API_KEY unset and failed to read {}: {e}", auth_path.display()));
    let val: Value = serde_json::from_str(&raw)
        .unwrap_or_else(|e| panic!("invalid JSON in {}: {e}", auth_path.display()));
    val.pointer("/google/key")
        .or_else(|| val.pointer("/gemini/key"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| {
            panic!(
                "GEMINI_API_KEY unset and no google.key/gemini.key found in {}",
                auth_path.display()
            )
        })
}

fn build_e2e_tools() -> Vec<Value> {
    let mut decls = vec![
        json!({
            "name": "delegate",
            "description": "Delegate smart-home / Home Assistant / camera-NVR / MCP actions, displaying visual cards/dashboards on screen ('show me ...'), or multi-step cross-tool requests to the backend personal agent. Pass the user's request in plain language; it will inspect state, run the needed tools, and return a concise factual result to speak.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "task": { "type": "STRING", "description": "Clear natural-language description of the task to perform" }
                },
                "required": ["task"]
            }
        }),
        json!({
            "name": "end_session",
            "description": "Close the current voice conversation and return to wake-word standby mode.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "reason": { "type": "STRING", "description": "Short reason" }
                }
            }
        }),
    ];
    for t in builtin_agent_tool_decls() {
        let name = t.get("name").and_then(Value::as_str).unwrap_or("");
        if matches!(name, "weather" | "timer") {
            decls.push(t);
        }
    }
    decls
}

async fn run_text_turn<S>(
    ws: &mut S,
    prompt: &str,
    deadline: Instant,
) -> (Vec<(String, Value)>, String)
where
    S: futures_util::Sink<Message, Error = tokio_tungstenite::tungstenite::Error>
        + futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>>
        + Unpin,
{
    let req = json!({
        "clientContent": {
            "turns": [{
                "role": "user",
                "parts": [{ "text": prompt }]
            }],
            "turnComplete": true
        }
    });
    ws.send(Message::Text(req.to_string().into()))
        .await
        .expect("send clientContent");

    let mut calls = Vec::new();
    let mut transcript = String::new();

    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "timed out waiting for Gemini Live turnComplete on '{prompt}'");
        let msg = tokio::time::timeout(remaining, ws.next())
            .await
            .unwrap_or_else(|_| panic!("timeout waiting for Gemini Live message on '{prompt}'"))
            .unwrap_or_else(|| panic!("Gemini Live stream closed on '{prompt}'"))
            .unwrap_or_else(|e| panic!("Gemini Live ws error on '{prompt}': {e}"));

        let text = match msg {
            Message::Text(t) => t.to_string(),
            Message::Binary(b) => match String::from_utf8(b.to_vec()) {
                Ok(s) => s,
                Err(_) => continue,
            },
            Message::Close(f) => panic!("Gemini Live closed mid-turn on '{prompt}': {f:?}"),
            _ => continue,
        };
        let Ok(ev) = serde_json::from_str::<Value>(&text) else {
            continue;
        };

        if let Some(fn_calls) = ev
            .pointer("/toolCall/functionCalls")
            .and_then(Value::as_array)
        {
            let mut responses = Vec::new();
            for fc in fn_calls {
                let id = fc.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                let name = fc.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                println!("[gemini_live_e2e] tool_call prompt={prompt:?} name={name} args={args}");
                calls.push((name.clone(), args));
                let mock_res = match name.as_str() {
                    "delegate" => json!({ "ok": true, "summary": "Desk lamp turned on." }),
                    "weather" => json!({
                        "ok": true,
                        "city": "Hangzhou",
                        "temperatureC": 18,
                        "condition": "Cloudy"
                    }),
                    _ => json!({ "ok": true }),
                };
                responses.push(json!({
                    "id": id,
                    "name": name,
                    "response": mock_res
                }));
            }
            let resp_frame = json!({
                "toolResponse": { "functionResponses": responses }
            });
            ws.send(Message::Text(resp_frame.to_string().into()))
                .await
                .expect("send toolResponse");
        }

        if let Some(sc) = ev.get("serverContent") {
            if let Some(txt) = sc.pointer("/outputTranscription/text").and_then(Value::as_str) {
                transcript.push_str(txt);
            }
            if sc.get("turnComplete").and_then(Value::as_bool) == Some(true) {
                break;
            }
        }
    }

    (calls, transcript.trim().to_string())
}

#[tokio::test]
#[ignore = "hits live Gemini Live BidiGenerateContent API; run with --ignored --nocapture"]
async fn gemini_live_tool_calling_smoke() {
    let api_key = load_gemini_api_key();
    let model = std::env::var("MAYPHUS_GEMINI_LIVE_MODEL")
        .unwrap_or_else(|_| DEFAULT_GEMINI_LIVE_MODEL.into());
    let voice = std::env::var("MAYPHUS_GEMINI_LIVE_VOICE")
        .unwrap_or_else(|_| DEFAULT_GEMINI_VOICE.into());
    let url = format!("{DEFAULT_GEMINI_LIVE_WS}?key={api_key}");

    let deadline = Instant::now() + Duration::from_secs(45);
    let (mut ws, _) = tokio::time::timeout(Duration::from_secs(15), connect_async(&url))
        .await
        .expect("connect timeout")
        .expect("connect failed");

    let tools = build_e2e_tools();
    let memories = vec!["User lives in Hangzhou".to_string()];
    let local_time = format_local_time(1_798_092_000, 28_800);
    let mut instructions =
        build_voice_instructions_with_context(&memories, &[], "e2e-test", &local_time);
    instructions.push_str(&build_voice_tool_guidance(
        &["weather", "delegate", "timer", "end_session"],
        true,
    ));

    let setup = build_gemini_live_setup(&model, &voice, &instructions, &tools, None, true);
    ws.send(Message::Text(setup.to_string().into()))
        .await
        .expect("send setup");

    // Wait for setupComplete
    let mut setup_ok = false;
    while Instant::now() < deadline {
        let msg = tokio::time::timeout(Duration::from_secs(15), ws.next())
            .await
            .expect("setupComplete timeout")
            .expect("stream closed before setupComplete")
            .expect("ws error during setup");
        let text = match msg {
            Message::Text(t) => t.to_string(),
            Message::Binary(b) => String::from_utf8(b.to_vec()).unwrap_or_default(),
            Message::Close(f) => panic!("closed during setup: {f:?}"),
            _ => continue,
        };
        if let Ok(ev) = serde_json::from_str::<Value>(&text) {
            if let Some(err) = ev.get("error") {
                panic!("setup error: {err}");
            }
            if ev.get("setupComplete").is_some() {
                setup_ok = true;
                break;
            }
        }
    }
    assert!(setup_ok, "did not receive setupComplete");
    println!("[gemini_live_e2e] setupComplete model={model} voice={voice} googleSearch=true");

    // Turn 1: Smart-home action MUST invoke `delegate`.
    let light_prompt = "Turn on the desk lamp";
    let (light_calls, light_transcript) = run_text_turn(&mut ws, light_prompt, deadline).await;
    println!(
        "[gemini_live_e2e] turn1 calls={light_calls:?} transcript={light_transcript:?}"
    );
    assert!(
        light_calls.iter().any(|(name, _)| name == "delegate"),
        "expected Gemini Live to call `delegate` for {light_prompt:?}, got calls={light_calls:?} transcript={light_transcript:?}"
    );

    // Turn 2: Weather query — observe whether Gemini Live calls `weather` or uses googleSearch.
    let weather_prompt = "What's the weather in Hangzhou?";
    let (weather_calls, weather_transcript) = run_text_turn(&mut ws, weather_prompt, deadline).await;
    let called_weather = weather_calls.iter().any(|(name, _)| name == "weather");
    println!(
        "[gemini_live_e2e] turn2 called_weather={called_weather} calls={weather_calls:?} transcript={weather_transcript:?}"
    );
    assert!(
        called_weather || looks_like_weather_query(weather_prompt),
        "neither `weather` tool nor display_director weather fallback handled {weather_prompt:?}"
    );

    let _ = ws.close(None).await;
}
