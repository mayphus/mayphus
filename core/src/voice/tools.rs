use crate::agent::{builtin_agent_tool_decls, execute_core_tool, run_agent_turn};
use crate::mcp::normalize_tool_schema;
use crate::node::{now_unix_ms, AppState};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

pub fn voice_mode_directive(mode: &str) -> Option<(&'static str, &'static str)> {
    match mode.trim().to_ascii_lowercase().as_str() {
        "default" | "normal" | "assistant" => Some(("default", "")),
        "brief" | "concise" | "short" => Some((
            "brief",
            "Reply in a single ultra-concise spoken sentence with direct facts and zero filler.",
        )),
        "storyteller" | "story" => Some((
            "storyteller",
            "Adopt a warm, vivid, imaginative storytelling tone. Take your time with flowing spoken paragraphs.",
        )),
        "tutor" | "teacher" | "explain" => Some((
            "tutor",
            "Act as a patient, encouraging teacher. Break concepts down step by step and check understanding naturally.",
        )),
        "playful" | "fun" | "witty" => Some((
            "playful",
            "Be witty, warm, and light-hearted with natural banter while staying accurate and helpful.",
        )),
        "calm" | "gentle" | "soothing" => Some((
            "calm",
            "Speak gently, softly, and unhurriedly in a soothing, reassuring tone.",
        )),
        _ => None,
    }
}

pub fn resolve_voice_speed(speed_arg: Option<&Value>, current: f32) -> Option<f32> {
    let val = speed_arg?;
    if let Some(n) = val.as_f64() {
        if n.is_finite() {
            return Some((n as f32).clamp(0.65, 1.4));
        }
    }
    if let Some(s) = val.as_str() {
        let lower = s.trim().to_ascii_lowercase();
        if let Ok(n) = lower.parse::<f32>() {
            if n.is_finite() {
                return Some(n.clamp(0.65, 1.4));
            }
        }
        return match lower.as_str() {
            "slower" | "slow" => Some((current - 0.12).clamp(0.65, 1.4)),
            "normal" | "default" | "reset" => Some(crate::config::DEFAULT_PLAYBACK_SPEED),
            "faster" | "fast" => Some((current + 0.12).clamp(0.65, 1.4)),
            _ => None,
        };
    }
    None
}

pub fn build_tool_card(name: &str, res: &Value) -> Option<Value> {
    if let Some(card) = res.get("a2uiCard").cloned() {
        if card.is_object() {
            return Some(card);
        }
    }
    if name == "timer" {
        let timer_val = res.get("timer").cloned()?;
        let rec: crate::store::TimerRecord = serde_json::from_value(timer_val).ok()?;
        return Some(crate::timers::build_timer_card(
            &rec,
            now_unix_ms(),
            crate::config::tz_offset_secs(),
            false,
        ));
    }
    if name != "weather" {
        return None;
    }
    crate::a2ui::build_weather_surface(res)
}

fn voice_dev_tools_enabled() -> bool {
    matches!(
        std::env::var("MAYPHUS_VOICE_DEV_TOOLS")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes"
    )
}

pub(super) async fn build_live_tools(
    state: &AppState,
    has_camera: bool,
) -> (Vec<Value>, HashMap<String, String>) {
    let dev_tools = voice_dev_tools_enabled();
    let mut decls = vec![
        json!({
            "name": "voice_mode",
            "description": "Switch the assistant's speaking mode/mood or playback speed on the fly (e.g. 'be brief', 'storyteller mode', 'speak slower/faster').",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "mode": { "type": "STRING", "description": "One of: default, brief, storyteller, tutor, playful, calm" },
                    "speed": { "type": "STRING", "description": "Optional speed: 'slower', 'normal', 'faster', or number between 0.65 and 1.4" }
                }
            }
        }),
        json!({
            "name": "end_session",
            "description": "Close the current voice conversation and return to wake-word standby mode. Call this whenever the user intends to end the conversation (e.g. goodbye, bye, see you, good night, stop listening, never mind, that's all). Reply with at most one word or stay silent.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "reason": { "type": "STRING", "description": "Short reason, e.g. goodbye" }
                }
            }
        }),
    ];

    if dev_tools {
        decls.push(json!({
            "name": "peer_list",
            "description": "List connected Mayphus peer nodes and their capabilities.",
            "parameters": { "type": "OBJECT", "properties": {} }
        }));
    }

    if has_camera {
        decls.push(json!({
            "name": "camera_look",
            "description": "Take a single snapshot with the device camera and inspect it directly. Use when the user says 'look at this', 'what is this', or asks you to read/identify something visually.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "facing": { "type": "STRING", "description": "Optional camera lens: 'back' (default) or 'front'" }
                }
            }
        }));
    }

    let delegate_enabled = state.config.text_llm_config().is_configured()
        && state.profile.read().await.tool_allowed("delegate");
    const MAX_DIRECT_MCP_TOOLS: usize = 3;
    let mut direct_mcp_count = 0usize;
    let mut mcp_count = 0usize;

    let mut seen: HashSet<String> = decls
        .iter()
        .filter_map(|d| d.get("name").and_then(|v| v.as_str()).map(String::from))
        .collect();

    for t in state.local_tools_snapshot().iter() {
        let Some(name) = t.get("name").and_then(Value::as_str) else {
            continue;
        };
        let is_voice_hidden = t.get("voice").and_then(Value::as_bool) == Some(false);
        let is_dev_tool = t.get("dev").and_then(Value::as_bool) == Some(true);
        if is_voice_hidden && !(dev_tools && is_dev_tool) {
            continue;
        }
        let is_direct_mcp = name.starts_with("mcp_")
            && t.get("directVoice").and_then(Value::as_bool) == Some(true)
            && direct_mcp_count < MAX_DIRECT_MCP_TOOLS;
        if name.starts_with("mcp_") && delegate_enabled && !is_direct_mcp {
            mcp_count += 1;
            continue;
        }
        if !seen.insert(name.to_string()) {
            continue;
        }
        if is_direct_mcp {
            direct_mcp_count += 1;
        }
        let desc = t.get("description").and_then(Value::as_str).unwrap_or(name);
        let schema = normalize_tool_schema(t.get("parameters").cloned().unwrap_or_else(|| json!({})));
        decls.push(json!({ "name": name, "description": desc, "parameters": schema }));
    }

    let tool_owners = crate::agent::collect_peer_tool_owners(state).await;
    let peers = state.peers.read().await;
    let mut peer_ids: Vec<&String> = peers.keys().collect();
    peer_ids.sort();
    for id in peer_ids {
        let Some(tools) = peers.get(id).and_then(|m| m.get("tools")).and_then(Value::as_array) else {
            continue;
        };
        for t in tools {
            let Some(name) = t.get("name").and_then(Value::as_str) else {
                continue;
            };
            let is_voice_hidden = t.get("voice").and_then(Value::as_bool) == Some(false);
            let is_dev_tool = t.get("dev").and_then(Value::as_bool) == Some(true);
            if is_voice_hidden && !(dev_tools && is_dev_tool) {
                continue;
            }
            let is_direct_mcp = name.starts_with("mcp_")
                && t.get("directVoice").and_then(Value::as_bool) == Some(true)
                && direct_mcp_count < MAX_DIRECT_MCP_TOOLS;
            if name.starts_with("mcp_") && delegate_enabled && !is_direct_mcp {
                mcp_count += 1;
                continue;
            }
            if !seen.insert(name.to_string()) {
                continue;
            }
            if is_direct_mcp {
                direct_mcp_count += 1;
            }
            let desc = t.get("description").and_then(Value::as_str).unwrap_or(name);
            let schema =
                normalize_tool_schema(t.get("parameters").cloned().unwrap_or_else(|| json!({})));
            decls.push(json!({ "name": name, "description": desc, "parameters": schema }));
        }
    }
    drop(peers);

    if delegate_enabled && seen.insert("delegate".to_string()) {
        let desc = if mcp_count > 0 {
            "Delegate smart-home / Home Assistant / camera-NVR / MCP actions, displaying visual cards/dashboards on screen ('show me ...'), or multi-step cross-tool requests to the backend personal agent. Pass the user's request in plain language; it will inspect state, run the needed tools, and return a concise factual result to speak."
        } else {
            "Delegate displaying visual cards/dashboards on screen ('show me ...') or multi-step cross-tool tasks (e.g. checking weather before setting an alarm, searching older memories, combining lookups/actions) to the backend personal agent. Pass the request in plain language."
        };
        decls.push(json!({
            "name": "delegate",
            "description": desc,
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "task": { "type": "STRING", "description": "Clear natural-language description of the task to perform" }
                },
                "required": ["task"]
            }
        }));
    }

    for t in builtin_agent_tool_decls() {
        let Some(name) = t.get("name").and_then(Value::as_str) else {
            continue;
        };
        // Keep the live voice toolset lean: `ui_show` and `memory_search` route through `delegate`.
        if name == "ui_show" || (name == "memory_search" && delegate_enabled && !dev_tools) {
            continue;
        }
        if seen.insert(name.to_string()) {
            decls.push(t);
        }
    }

    (decls, tool_owners)
}

pub(super) async fn execute_live_tool(
    state: &AppState,
    tool_owners: &HashMap<String, String>,
    name: &str,
    args: &Value,
) -> Value {
    if !state.profile.read().await.tool_allowed(name) {
        return json!({
            "ok": false,
            "error": format!("tool '{name}' is blocked by active profile policy")
        });
    }
    match name {
        "delegate" => {
            let task = args.get("task").and_then(Value::as_str).unwrap_or("");
            let res = run_agent_turn(state, task).await;
            let mut out = if res.ok {
                json!({
                    "ok": true,
                    "summary": res.reply,
                    "steps": res.steps,
                })
            } else {
                json!({
                    "ok": false,
                    "error": res.error.unwrap_or_else(|| "delegate failed".into()),
                    "steps": res.steps,
                })
            };
            if let Some(card) = res.a2ui_card {
                out["a2uiCard"] = card;
            }
            out
        }
        "voice_mode" => {
            let cur_mode = state
                .store
                .kv_get("voice:mode")
                .ok()
                .flatten()
                .unwrap_or_else(|| "default".into());
            let cur_speed = state
                .store
                .kv_get("voice:speed")
                .ok()
                .flatten()
                .and_then(|s| s.parse::<f32>().ok())
                .unwrap_or(state.config.playback_speed);

            let mut next_mode = cur_mode;
            let mut directive = "";
            if let Some(raw_mode) = args
                .get("mode")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                let Some((canonical, dir)) = voice_mode_directive(raw_mode) else {
                    return json!({
                        "ok": false,
                        "error": format!("unknown voice mode '{raw_mode}' (use default, brief, storyteller, tutor, playful, calm)")
                    });
                };
                next_mode = canonical.to_string();
                directive = dir;
                let _ = state.store.kv_set("voice:mode", &next_mode);
            }
            let next_speed = if let Some(sp) = resolve_voice_speed(args.get("speed"), cur_speed) {
                let _ = state.store.kv_set("voice:speed", &format!("{sp:.2}"));
                sp
            } else {
                cur_speed
            };
            json!({
                "ok": true,
                "mode": next_mode,
                "playbackSpeed": (next_speed * 100.0).round() / 100.0,
                "directive": directive,
                "note": "Applied immediately; match this mode and tone starting with this reply."
            })
        }
        "end_session" => {
            let reason = args
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("user_goodbye");
            json!({ "ok": true, "closing": true, "reason": reason })
        }
        _ => execute_core_tool(state, tool_owners, name, args).await,
    }
}
