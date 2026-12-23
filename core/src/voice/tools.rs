use crate::mesh::{broadcast_and_sync, call_peer_tool, sync_brain_to_peers, SyncKind};
use crate::mcp::normalize_tool_schema;
use crate::node::{now_unix_ms, reload_brain, scm_ctx, AppState};
use crate::scm::{eval_scm_string_with_prog, eval_scm_tool_with_prog, save_mayphus_scm, ScmTool};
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
    scm_tools: &[ScmTool],
    has_camera: bool,
) -> (Vec<Value>, HashMap<String, String>) {
    let dev_tools = voice_dev_tools_enabled();
    let mut decls = vec![
        json!({
            "name": "timer",
            "description": "Manage one-shot timers, alarms, and reminders synced across Mayphus devices. Use action='set' (with inMinutes/inSeconds or at='HH:MM'/'YYYY-MM-DD HH:MM'), 'list', 'cancel' (query), or 'snooze' (query, minutes).",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "action": { "type": "STRING", "description": "One of: set, list, cancel, snooze" },
                    "kind": { "type": "STRING", "description": "For set: timer, alarm, or reminder" },
                    "label": { "type": "STRING", "description": "For set: short label, e.g. Tea, Wake up, Take medicine" },
                    "inMinutes": { "type": "NUMBER", "description": "For set: relative duration in minutes" },
                    "inSeconds": { "type": "INTEGER", "description": "For set: relative duration in seconds" },
                    "at": { "type": "STRING", "description": "For set: local wall-clock 'HH:MM' or 'YYYY-MM-DD HH:MM'" },
                    "query": { "type": "STRING", "description": "For cancel/snooze: label, kind, id, or 'all'" },
                    "minutes": { "type": "INTEGER", "description": "For snooze: minutes to snooze (default 5)" }
                },
                "required": ["action"]
            }
        }),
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
            "name": "scm_read",
            "description": "Read the current mayphus.scm source defining rules, memory, prompts, and tools.",
            "parameters": { "type": "OBJECT", "properties": {} }
        }));
        decls.push(json!({
            "name": "peer_list",
            "description": "List connected Mayphus peer nodes and their capabilities.",
            "parameters": { "type": "OBJECT", "properties": {} }
        }));
        decls.push(json!({
            "name": "scm_save",
            "description": "Update mayphus.scm (validated before saving; hot-reloaded on next turn).",
            "parameters": {
                "type": "OBJECT",
                "properties": { "content": { "type": "STRING", "description": "Full valid Scheme content for mayphus.scm" } },
                "required": ["content"]
            }
        }));
        decls.push(json!({
            "name": "scm_eval",
            "description": "Evaluate a Scheme expression in mayphus.scm runtime (can call peer-call, tv-speak, remember, search-memory, ask, http-get, sh).",
            "parameters": {
                "type": "OBJECT",
                "properties": { "code": { "type": "STRING", "description": "Scheme S-expression to evaluate" } },
                "required": ["code"]
            }
        }));
    }

    #[cfg(feature = "jobs")]
    {
        decls.push(json!({
            "name": "job_enqueue",
            "description": "Queue a long-running background job (peer_tool or scm_eval) so voice stays responsive. Completion is announced automatically.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "title": { "type": "STRING", "description": "Short human-readable job title" },
                    "kind": { "type": "STRING", "description": "Job kind: 'peer_tool' or 'scm_eval'" },
                    "tool": { "type": "STRING", "description": "For peer_tool: tool name to run (e.g. shell_exec)" },
                    "node": { "type": "STRING", "description": "Optional target node id (leave empty to auto-resolve)" },
                    "args": { "type": "STRING", "description": "Optional JSON object string of tool arguments" },
                    "code": { "type": "STRING", "description": "For scm_eval: Scheme expression to evaluate" }
                },
                "required": ["title", "kind"]
            }
        }));
        decls.push(json!({
            "name": "job_list",
            "description": "List recent background jobs and pending human decisions.",
            "parameters": { "type": "OBJECT", "properties": {} }
        }));
        decls.push(json!({
            "name": "decision_resolve",
            "description": "Approve or reject a pending decision by id.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "id": { "type": "INTEGER", "description": "Pending decision id" },
                    "approved": { "type": "BOOLEAN", "description": "true to approve, false to reject" },
                    "answer": { "type": "STRING", "description": "Optional short note or answer" }
                },
                "required": ["id", "approved"]
            }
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
        && state.brain.read().await.program.tool_allowed("delegate");
    const MAX_DIRECT_MCP_TOOLS: usize = 3;
    let mut direct_mcp_count = 0usize;
    let mut mcp_count = 0usize;

    let mut seen: HashSet<String> = decls
        .iter()
        .filter_map(|d| d.get("name").and_then(|v| v.as_str()).map(String::from))
        .collect();

    // Local tools (MCP servers from ~/.mayphus/mcp.json + platform tools like Android copilot_*)
    // work standalone without any hub or peers. When a backend text LLM is configured,
    // all mcp_* tools sit behind the single `delegate` tool to keep Gemini Live fast and sharp.
    for t in state.local_tools.iter() {
        let Some(name) = t.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        let is_voice_hidden = t.get("voice").and_then(|v| v.as_bool()) == Some(false);
        let is_dev_tool = t.get("dev").and_then(|v| v.as_bool()) == Some(true);
        if is_voice_hidden && !(dev_tools && is_dev_tool) {
            continue;
        }
        let is_direct_mcp = name.starts_with("mcp_")
            && t.get("directVoice").and_then(|v| v.as_bool()) == Some(true)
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
        let desc = t.get("description").and_then(|v| v.as_str()).unwrap_or(name);
        let raw_params = t.get("parameters").cloned().unwrap_or_else(|| json!({}));
        let schema = normalize_tool_schema(raw_params);
        decls.push(json!({
            "name": name,
            "description": desc,
            "parameters": schema
        }));
    }

    // Peer-registered tools (e.g. tv_speak, shell_exec) take precedence
    // over declarative fallback definitions in DEFAULT_TOOLS_SCM to avoid duplicate declarations.
    // Record tool_owners for peer mcp_* tools even when hidden from live voice so `delegate` can route them.
    let mut tool_owners = HashMap::new();
    let peers = state.peers.read().await;
    for (node_id, meta) in peers.iter() {
        let Some(tools) = meta.get("tools").and_then(|v| v.as_array()) else {
            continue;
        };
        for t in tools {
            let Some(name) = t.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let is_voice_hidden = t.get("voice").and_then(|v| v.as_bool()) == Some(false);
            let is_dev_tool = t.get("dev").and_then(|v| v.as_bool()) == Some(true);
            if is_voice_hidden && !(dev_tools && is_dev_tool) {
                continue;
            }
            let is_direct_mcp = name.starts_with("mcp_")
                && t.get("directVoice").and_then(|v| v.as_bool()) == Some(true)
                && direct_mcp_count < MAX_DIRECT_MCP_TOOLS;
            if name.starts_with("mcp_") && delegate_enabled && !is_direct_mcp {
                tool_owners.entry(name.to_string()).or_insert_with(|| node_id.clone());
                mcp_count += 1;
                continue;
            }
            if !seen.insert(name.to_string()) {
                continue;
            }
            if is_direct_mcp {
                direct_mcp_count += 1;
            }
            let desc = t.get("description").and_then(|v| v.as_str()).unwrap_or(name);
            tool_owners.insert(name.to_string(), node_id.clone());
            let raw_params = t.get("parameters").cloned().unwrap_or_else(|| json!({}));
            let schema = normalize_tool_schema(raw_params);
            decls.push(json!({
                "name": name,
                "description": desc,
                "parameters": schema
            }));
        }
    }
    drop(peers);

    if delegate_enabled && seen.insert("delegate".to_string()) {
        let desc = if mcp_count > 0 {
            "Delegate smart-home / Home Assistant / camera-NVR / MCP actions or multi-step cross-tool requests to the backend reasoning executor. Pass the user's request in plain language; it will inspect state, run the needed tools, and return a concise factual result to speak."
        } else {
            "Delegate multi-step or cross-tool tasks (e.g. checking weather before setting an alarm, combining multiple lookups/actions) to the backend reasoning executor. Pass the request in plain language."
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

    for t in scm_tools {
        if !seen.insert(t.name.clone()) {
            continue;
        }
        let mut props = serde_json::Map::new();
        for p in &t.params {
            props.insert(
                p.name.clone(),
                json!({ "type": "STRING", "description": p.description }),
            );
        }
        decls.push(json!({
            "name": t.name,
            "description": t.description,
            "parameters": { "type": "OBJECT", "properties": props }
        }));
    }

    (decls, tool_owners)
}

pub async fn execute_delegate_rpc(state: &AppState, args: &Value) -> Value {
    let (allowed, scm_tools) = {
        let brain = state.brain.read().await;
        (brain.program.tool_allowed("delegate"), brain.program.tools.clone())
    };
    if !allowed {
        return json!({
            "ok": false,
            "error": "tool 'delegate' is disabled by active policy"
        });
    }
    let mut tool_owners = HashMap::new();
    let peers = state.peers.read().await;
    for (node_id, meta) in peers.iter() {
        let Some(tools) = meta.get("tools").and_then(|v| v.as_array()) else {
            continue;
        };
        for t in tools {
            if let Some(name) = t.get("name").and_then(|v| v.as_str()) {
                tool_owners.entry(name.to_string()).or_insert_with(|| node_id.clone());
            }
        }
    }
    drop(peers);
    run_delegated_task(state, &scm_tools, &tool_owners, args).await
}

pub(super) async fn execute_live_tool(
    state: &AppState,
    scm_tools: &[ScmTool],
    tool_owners: &HashMap<String, String>,
    name: &str,
    args: &Value,
) -> Value {
    if !state.brain.read().await.program.tool_allowed(name) {
        return json!({
            "ok": false,
            "error": format!("tool '{name}' is disabled by active policy")
        });
    }
    if name == "delegate" {
        return run_delegated_task(state, scm_tools, tool_owners, args).await;
    }
    execute_single_tool(state, scm_tools, tool_owners, name, args).await
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let out: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{out}...")
    } else {
        out
    }
}

async fn build_delegate_tools(state: &AppState, scm_tools: &[ScmTool]) -> Vec<Value> {
    const MAX_DESC_CHARS: usize = 220;
    let prog = state.brain.read().await.program.clone();
    let allowed = |n: &str| {
        !matches!(n, "delegate" | "end_session" | "voice_mode" | "camera_look")
            && prog.tool_allowed(n)
    };
    let mut seen = HashSet::new();
    let mut decls = Vec::new();

    for t in state.local_tools.iter() {
        let Some(name) = t.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        if t.get("voice").and_then(|v| v.as_bool()) == Some(false) || !allowed(name) {
            continue;
        }
        if !seen.insert(name.to_string()) {
            continue;
        }
        let desc = truncate_chars(
            t.get("description").and_then(|v| v.as_str()).unwrap_or(name),
            MAX_DESC_CHARS,
        );
        let schema = normalize_tool_schema(t.get("parameters").cloned().unwrap_or_else(|| json!({})));
        decls.push(json!({ "name": name, "description": desc, "parameters": schema }));
    }

    let peers = state.peers.read().await;
    for meta in peers.values() {
        let Some(tools) = meta.get("tools").and_then(|v| v.as_array()) else {
            continue;
        };
        for t in tools {
            let Some(name) = t.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            if t.get("voice").and_then(|v| v.as_bool()) == Some(false) || !allowed(name) {
                continue;
            }
            if !seen.insert(name.to_string()) {
                continue;
            }
            let desc = truncate_chars(
                t.get("description").and_then(|v| v.as_str()).unwrap_or(name),
                MAX_DESC_CHARS,
            );
            let schema = normalize_tool_schema(t.get("parameters").cloned().unwrap_or_else(|| json!({})));
            decls.push(json!({ "name": name, "description": desc, "parameters": schema }));
        }
    }
    drop(peers);

    if allowed("timer") && seen.insert("timer".to_string()) {
        decls.push(json!({
            "name": "timer",
            "description": "Manage one-shot timers, alarms, and reminders (action: set/list/cancel/snooze).",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "action": { "type": "STRING" },
                    "kind": { "type": "STRING" },
                    "label": { "type": "STRING" },
                    "inMinutes": { "type": "NUMBER" },
                    "inSeconds": { "type": "INTEGER" },
                    "at": { "type": "STRING" },
                    "query": { "type": "STRING" },
                    "minutes": { "type": "INTEGER" }
                },
                "required": ["action"]
            }
        }));
    }

    for t in scm_tools {
        if !allowed(&t.name) || !seen.insert(t.name.clone()) {
            continue;
        }
        let mut props = serde_json::Map::new();
        for p in &t.params {
            props.insert(
                p.name.clone(),
                json!({ "type": "STRING", "description": p.description }),
            );
        }
        decls.push(json!({
            "name": t.name,
            "description": t.description,
            "parameters": { "type": "OBJECT", "properties": props }
        }));
    }

    decls
}

async fn run_delegated_task(
    state: &AppState,
    scm_tools: &[ScmTool],
    tool_owners: &HashMap<String, String>,
    args: &Value,
) -> Value {
    const MAX_DELEGATE_STEPS: usize = 5;
    const MAX_TOOL_OUTPUT_CHARS: usize = 8000;
    const DELEGATE_TOTAL_BUDGET: std::time::Duration = std::time::Duration::from_secs(25);
    const DELEGATE_STEP_MAX_TIMEOUT_SECS: u64 = 12;

    let task = args.get("task").and_then(|v| v.as_str()).unwrap_or("").trim();
    if task.is_empty() {
        return json!({ "ok": false, "error": "task is required" });
    }
    let llm = state.config.text_llm_config();
    if !llm.is_configured() {
        return json!({ "ok": false, "error": "no backend text LLM configured for delegate" });
    }

    let tools = build_delegate_tools(state, scm_tools).await;
    let now_secs = now_unix_ms() / 1000;
    let local_time = crate::scm::format_local_time(now_secs, crate::config::tz_offset_secs());
    let city = state
        .brain
        .read()
        .await
        .program
        .facts
        .get("city")
        .cloned()
        .unwrap_or_default();
    let top_mems = state
        .store
        .list_active_memories_for_voice(6)
        .unwrap_or_default();
    let recent_msgs = state
        .store
        .list_recent_messages("general", 4, 30 * 60 * 1000)
        .unwrap_or_default();
    let mut system = format!(
        "You are the backend tool executor for a personal voice system.\n\
         Local time: {local_time}\n\
         City: {city}\n\
         Complete the user's task by calling tools as needed (chain multiple calls if required).\n\
         Never claim an action succeeded if its tool returned ok=false or was not called.\n\
         When done, respond with ONE concise plain-text factual summary suitable to speak aloud (no markdown, no filler)."
    );
    if !top_mems.is_empty() {
        system.push_str("\n\nUser memories:\n");
        for m in &top_mems {
            system.push_str(&format!("- {m}\n"));
        }
    }
    if !recent_msgs.is_empty() {
        let mut lines = Vec::new();
        let mut total_chars = 0usize;
        for msg in &recent_msgs {
            let speaker = if msg.role == "user" { "User" } else { "Assistant" };
            let text = truncate_chars(msg.text.trim(), 140);
            if text.is_empty() {
                continue;
            }
            let line = format!("- {speaker}: {text}\n");
            if total_chars + line.len() > 400 && !lines.is_empty() {
                break;
            }
            total_chars += line.len();
            lines.push(line);
        }
        if !lines.is_empty() {
            system.push_str("\nRecent turns (last 30m):\n");
            for l in lines {
                system.push_str(&l);
            }
        }
    }

    let started = tokio::time::Instant::now();
    let mut messages = vec![json!({ "role": "user", "content": task })];
    let mut steps: Vec<Value> = Vec::new();
    let mut last_card: Option<Value> = None;

    for _ in 0..MAX_DELEGATE_STEPS {
        let elapsed = started.elapsed();
        let rem_secs = DELEGATE_TOTAL_BUDGET
            .saturating_sub(elapsed)
            .as_secs();
        if rem_secs < 2 {
            return json!({
                "ok": false,
                "error": "delegate timed out",
                "steps": steps
            });
        }
        let step_timeout = rem_secs.min(DELEGATE_STEP_MAX_TIMEOUT_SECS);
        let step = match crate::gemini::call_text_llm_tool_step(
            &state.http,
            llm,
            &system,
            &messages,
            &tools,
            step_timeout,
        )
        .await
        {
            Ok(s) => s,
            Err(e) => {
                return json!({ "ok": false, "error": e, "steps": steps });
            }
        };

        match step {
            crate::gemini::LlmToolStep::FinalText(text) => {
                let mut out = json!({
                    "ok": true,
                    "summary": if text.is_empty() { "Done.".to_string() } else { text },
                    "steps": steps,
                });
                if let Some(card) = last_card {
                    out["a2uiCard"] = card;
                }
                return out;
            }
            crate::gemini::LlmToolStep::ToolCalls {
                assistant_message,
                calls,
            } => {
                messages.push(assistant_message);
                let futs = calls.into_iter().map(|call| async move {
                    let allowed_now = call.name != "delegate"
                        && state.brain.read().await.program.tool_allowed(&call.name);
                    let res = if !allowed_now {
                        json!({ "ok": false, "error": format!("tool '{}' is disabled by active policy", call.name) })
                    } else {
                        execute_single_tool(state, scm_tools, tool_owners, &call.name, &call.args)
                            .await
                    };
                    (call, res)
                });
                let results = futures_util::future::join_all(futs).await;
                for (call, res) in results {
                    let ok = res.get("ok").and_then(|v| v.as_bool()).unwrap_or(true);
                    if let Some(card) = build_tool_card(&call.name, &res) {
                        last_card = Some(card);
                    }
                    steps.push(json!({ "tool": call.name, "ok": ok }));
                    let mut content = res.to_string();
                    if content.chars().count() > MAX_TOOL_OUTPUT_CHARS {
                        content = content.chars().take(MAX_TOOL_OUTPUT_CHARS).collect();
                        content.push_str("...[truncated]");
                    }
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": call.id,
                        "name": call.name,
                        "content": content
                    }));
                }
            }
        }
    }

    let mut out = json!({
        "ok": false,
        "error": "Reached max reasoning steps before finishing.",
        "steps": steps,
    });
    if let Some(card) = last_card {
        out["a2uiCard"] = card;
    }
    out
}

async fn execute_single_tool(
    state: &AppState,
    scm_tools: &[ScmTool],
    tool_owners: &HashMap<String, String>,
    name: &str,
    args: &Value,
) -> Value {
    match name {
        "scm_read" => {
            let brain = state.brain.read().await;
            json!({
                "ok": true,
                "rev": brain.rev,
                "content": brain.effective_source
            })
        }
        "scm_save" => {
            let content = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
            match save_mayphus_scm(&state.config.data_dir, content) {
                Ok(path) => {
                    let rev = reload_brain(state).await;
                    sync_brain_to_peers(state, &rev).await;
                    json!({ "ok": true, "path": path, "rev": rev })
                }
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "scm_eval" => {
            let code = args.get("code").and_then(|v| v.as_str()).unwrap_or("");
            let ctx = scm_ctx(state, state.config.allow_eval_shell);
            let prog = state.brain.read().await.program.clone();
            match eval_scm_string_with_prog(&prog, code, &ctx).await {
                Ok(val) => json!({ "ok": true, "result": val }),
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "peer_list" => {
            let peers: Vec<Value> = state.peers.read().await.values().cloned().collect();
            json!({ "ok": true, "self": state.config.node_id, "peers": peers })
        }
        "timer" => {
            let op = args.get("action").and_then(|v| v.as_str()).unwrap_or("").trim();
            let tz = crate::config::tz_offset_secs();
            match op {
                "set" => {
                    let kind = args.get("kind").and_then(|v| v.as_str()).unwrap_or("timer");
                    let label = args.get("label").and_then(|v| v.as_str()).unwrap_or("");
                    let at = args.get("at").and_then(|v| v.as_str());
                    let in_seconds = args
                        .get("inSeconds")
                        .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())));
                    let in_minutes = args
                        .get("inMinutes")
                        .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())));
                    let now = now_unix_ms();
                    match crate::timers::parse_timer_schedule(kind, at, in_seconds, in_minutes, now, tz) {
                        Ok((fire_at_ms, duration_ms)) => match state.store.create_timer(
                            kind,
                            label,
                            fire_at_ms,
                            duration_ms,
                            &state.config.node_id,
                        ) {
                            Ok(timer) => {
                                let st_bg = state.clone();
                                tokio::spawn(async move {
                                    broadcast_and_sync(st_bg, SyncKind::Timers).await;
                                });
                                json!({
                                    "ok": true,
                                    "timer": timer,
                                    "fireAtLocal": crate::timers::format_local_hhmm(fire_at_ms, tz),
                                    "remaining": crate::timers::format_remaining(duration_ms),
                                })
                            }
                            Err(e) => json!({ "ok": false, "error": e }),
                        },
                        Err(e) => json!({ "ok": false, "error": e }),
                    }
                }
                "list" => {
                    let now = now_unix_ms();
                    match state.store.list_timers(false) {
                        Ok(list) => {
                            let items: Vec<Value> = list
                                .into_iter()
                                .map(|t| {
                                    json!({
                                        "id": t.id,
                                        "kind": t.kind,
                                        "label": t.label,
                                        "fireAtLocal": crate::timers::format_local_hhmm(t.fire_at_ms, tz),
                                        "remaining": crate::timers::format_remaining(t.fire_at_ms - now),
                                    })
                                })
                                .collect();
                            json!({ "ok": true, "timers": items, "count": items.len() })
                        }
                        Err(e) => json!({ "ok": false, "error": e }),
                    }
                }
                "cancel" => {
                    let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
                    match state.store.cancel_timers(query) {
                        Ok(cancelled) => {
                            if !cancelled.is_empty() {
                                let st_bg = state.clone();
                                tokio::spawn(async move {
                                    broadcast_and_sync(st_bg, SyncKind::Timers).await;
                                });
                            }
                            json!({ "ok": true, "cancelled": cancelled, "count": cancelled.len() })
                        }
                        Err(e) => json!({ "ok": false, "error": e }),
                    }
                }
                "snooze" => {
                    let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
                    let minutes = args
                        .get("minutes")
                        .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                        .unwrap_or(5);
                    match state.store.snooze_timer(query, minutes) {
                        Ok(Some(timer)) => {
                            let st_bg = state.clone();
                            tokio::spawn(async move {
                                broadcast_and_sync(st_bg, SyncKind::Timers).await;
                            });
                            json!({
                                "ok": true,
                                "timer": timer,
                                "fireAtLocal": crate::timers::format_local_hhmm(timer.fire_at_ms, tz),
                            })
                        }
                        Ok(None) => json!({ "ok": false, "error": "no matching timer to snooze" }),
                        Err(e) => json!({ "ok": false, "error": e }),
                    }
                }
                other => json!({ "ok": false, "error": format!("unknown timer action: {other}") }),
            }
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
            if let Some(raw_mode) = args.get("mode").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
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
                .and_then(|v| v.as_str())
                .unwrap_or("user_goodbye");
            json!({ "ok": true, "closing": true, "reason": reason })
        }
        #[cfg(feature = "jobs")]
        "job_enqueue" => {
            let title = args.get("title").and_then(|v| v.as_str()).unwrap_or("").trim();
            let kind = args.get("kind").and_then(|v| v.as_str()).unwrap_or("peer_tool").trim();
            if title.is_empty() {
                return json!({ "ok": false, "error": "title is required" });
            }
            let payload = match kind {
                "peer_tool" => {
                    let tool = args.get("tool").and_then(|v| v.as_str()).unwrap_or("").trim();
                    if tool.is_empty() {
                        return json!({ "ok": false, "error": "tool is required for peer_tool jobs" });
                    }
                    let node = args.get("node").and_then(|v| v.as_str()).unwrap_or("").trim();
                    let tool_args = args
                        .get("args")
                        .and_then(|v| v.as_str())
                        .and_then(|s| serde_json::from_str::<Value>(s).ok())
                        .unwrap_or_else(|| json!({}));
                    json!({
                        "tool": tool,
                        "node": if node.is_empty() { Value::Null } else { json!(node) },
                        "args": tool_args,
                        "announce": true
                    })
                }
                "scm_eval" => {
                    let code = args.get("code").and_then(|v| v.as_str()).unwrap_or("").trim();
                    if code.is_empty() {
                        return json!({ "ok": false, "error": "code is required for scm_eval jobs" });
                    }
                    json!({ "code": code })
                }
                other => return json!({ "ok": false, "error": format!("unsupported job kind: {other}") }),
            };
            match state.jobs.enqueue_job(title, kind, &payload.to_string(), 2) {
                Ok(id) => json!({ "ok": true, "id": id, "status": "queued" }),
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        #[cfg(feature = "jobs")]
        "job_list" => {
            let jobs = state.jobs.list_jobs(15).unwrap_or_default();
            let decisions = state.jobs.list_pending_decisions(15).unwrap_or_default();
            json!({ "ok": true, "jobs": jobs, "pendingDecisions": decisions })
        }
        #[cfg(feature = "jobs")]
        "decision_resolve" => {
            let id = args
                .get("id")
                .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                .unwrap_or(0);
            let approved = args
                .get("approved")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let answer = args.get("answer").and_then(|v| v.as_str()).unwrap_or("");
            if id <= 0 {
                return json!({ "ok": false, "error": "valid decision id is required" });
            }
            match state.jobs.resolve_decision(id, approved, answer) {
                Ok(job_id) => json!({ "ok": true, "jobId": job_id, "approved": approved }),
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        _ => {
            if state.has_local_tool(name) {
                return state.invoke_tool(Some(&state.config.node_id), name, args, None).await;
            }
            if let Some(owner) = tool_owners.get(name) {
                return call_peer_tool(state, owner, name, args).await;
            }
            if let Some(scm_tool) = scm_tools.iter().find(|t| t.name == name) {
                let ctx = scm_ctx(state, state.config.allow_eval_shell);
                let prog = state.brain.read().await.program.clone();
                return match eval_scm_tool_with_prog(&prog, scm_tool, args, &ctx).await {
                    Ok(res) => json!({ "ok": true, "result": res }),
                    Err(e) => json!({ "ok": false, "error": e }),
                };
            }
            json!({ "ok": false, "error": format!("Unknown tool: {name}") })
        }
    }
}

