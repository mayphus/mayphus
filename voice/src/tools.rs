use mayphus::agent::{
    builtin_agent_tool_decls, collect_mesh_tools, collect_peer_tool_owners, execute_core_tool,
    MeshToolFilter,
};
use mayphus::node::AppState;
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

pub(super) async fn build_live_tools(
    state: &AppState,
    has_camera: bool,
) -> (Vec<Value>, HashMap<String, String>) {
    let dev_tools = state.config.voice_dev_tools;
    let mut decls = vec![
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
            "description": "Take a sharp photo with the device camera (or another named fleet camera) and inspect it, OR open/close the live viewfinder with real-time object tracking. Call immediately when the user asks 'what is this', '这是什么', '看看这个', '帮宝宝认一下', '拉近看看' (zoom=2.0-4.0), OR use action='preview' for '打开取景器/打开摄像头/带宝宝看动物' and action='close' for '关掉摄像头/关闭取景器'.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "action": { "type": "STRING", "description": "look (default), preview (open live viewfinder with object tracking), close (close viewfinder), or list" },
                    "facing": { "type": "STRING", "description": "Optional camera lens: 'back' (default) or 'front'" },
                    "zoom": { "type": "NUMBER", "description": "Optional digital zoom factor 1.0 to 4.0 (default 1.0; use 2.0-3.5 for distant animals or signs)" },
                    "camera": { "type": "STRING", "description": "Optional remote camera name/node (omit to use this device's own camera)" },
                    "question": { "type": "STRING", "description": "Specific question or focus for what to identify/describe (e.g. 'what animal is this', 'read the sign', 'describe what you see')" }
                }
            }
        }));
    }

    let delegate_enabled = state.config.text_llm_config().is_configured();
    let mut seen: HashSet<String> = decls
        .iter()
        .filter_map(|d| d.get("name").and_then(|v| v.as_str()).map(String::from))
        .collect();

    let delegate_excludes: &[&str] = if delegate_enabled && !dev_tools {
        &[
            "media_play",
            "media_control",
            "photos_show",
            "photos_control",
            "desk_phone_call",
            "desk_phone_hangup",
            "camera_viewfinder",
        ]
    } else {
        &[]
    };
    let collected = collect_mesh_tools(
        state,
        &mut seen,
        &MeshToolFilter {
            dev_tools,
            include_mcp: !delegate_enabled,
            max_direct_voice_mcp: 3,
            max_desc_chars: None,
            inject_target_node: false,
            exclude_names: delegate_excludes,
        },
    )
    .await;
    let mcp_count = collected.skipped_mcp_count;
    decls.extend(collected.decls);
    let tool_owners = collect_peer_tool_owners(state).await;

    if delegate_enabled && seen.insert("delegate".to_string()) {
        let desc = if mcp_count > 0 {
            "Delegate backend actions in plain language: smart-home / Home Assistant / camera inspection (`camera_look` across Mi 8, 3D printer, living room) / MCP controls, Apple Photos TV slideshows (`photos_show`, `photos_control`), TV media playback & control (play shows/music, list local library, pause/resume/stop/next/volume/CEC power), dynamic room atmosphere & time travel (`atmosphere`: full-bleed scene image, PIP HUD, LEDs, chimes, room lights), displaying pictures or visual cards (`ui_show`), timers/alarms/reminders, saving/forgetting/searching memories, driving navigation/routes, or multi-step tasks. Returns a concise factual result to speak."
        } else {
            "Delegate backend actions in plain language: camera inspection (`camera_look` across fleet cameras), Apple Photos TV slideshows (`photos_show`, `photos_control`), TV media playback & control (play shows/music, list local library, pause/resume/stop/next/volume/CEC power), dynamic room atmosphere & time travel (`atmosphere`: full-bleed scene image, PIP HUD, LEDs, chimes, room lights), displaying pictures or visual cards (`ui_show`), timers/alarms/reminders, saving/forgetting/searching memories, driving navigation/routes, or multi-step tasks. Returns a concise factual result to speak."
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
        // Keep the live voice frontend ultra-lean: only `persona` stays direct; UI, memory, media, and timer route through `delegate`.
        if delegate_enabled
            && !dev_tools
            && matches!(name, "ui_show" | "memory_search" | "memory_write" | "memory_forget")
        {
            continue;
        }
        if seen.insert(name.to_string()) {
            decls.push(t);
        }
    }

    for module in &state.modules {
        for mut t in module.tool_decls() {
            let Some(name) = t.get("name").and_then(Value::as_str).map(String::from) else {
                continue;
            };
            if delegate_enabled
                && !dev_tools
                && (t.get("voice").and_then(Value::as_bool) == Some(false) || name == "timer")
            {
                continue;
            }
            if seen.insert(name) {
                if let Some(obj) = t.as_object_mut() {
                    obj.remove("voice");
                }
                decls.push(t);
            }
        }
    }

    if state.config.uses_qwen_voice()
        && !state.config.dashscope_api_key.trim().is_empty()
        && seen.insert("web_search".to_string())
    {
        decls.push(mayphus::llm::web_search_tool_decl());
    }

    (decls, tool_owners)
}

pub(super) async fn execute_live_tool(
    state: &AppState,
    tool_owners: &HashMap<String, String>,
    name: &str,
    args: &Value,
) -> Value {
    match name {
        "delegate" => {
            let task = args.get("task").and_then(Value::as_str).unwrap_or("");
            let res = mayphus::agent::run_agent_turn_with_route(state, task, true).await;
            let mut out = if res.ok {
                json!({
                    "ok": true,
                    "summary": res.reply,
                    "steps": res.steps,
                    "note": "Done. Briefly confirm to the user; do not call delegate again for this request.",
                })
            } else {
                json!({
                    "ok": false,
                    "error": res.error.unwrap_or_else(|| "delegate failed".into()),
                    "steps": res.steps,
                })
            };
            if res.clear_card {
                out["clearCard"] = json!(true);
            }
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
            json!({
                "ok": true,
                "mode": next_mode,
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
