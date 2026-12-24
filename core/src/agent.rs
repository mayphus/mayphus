use crate::config::tz_offset_secs;
use crate::llm::{
    apply_consolidation_actions, call_text_llm_tool_step, propose_memory_consolidation, LlmToolStep,
};
use crate::mcp::normalize_tool_schema;
use crate::mesh::{broadcast_and_sync, call_peer_tool, SyncKind};
use crate::node::{local_hhmm_mins, now_unix_ms, AppState};
use crate::profile::{format_local_time, is_in_quiet_hours};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use tracing::{info, warn};

pub use crate::types::builtin_agent_tool_decls;
use crate::types::truncate_chars_ellipsis;

const MAX_AGENT_STEPS: usize = 6;
const AGENT_TOTAL_BUDGET: Duration = Duration::from_secs(25);
const AGENT_STEP_MAX_TIMEOUT_SECS: u64 = 12;
const MAX_TOOL_OUTPUT_CHARS: usize = 6000;
const MAX_DESC_CHARS: usize = 220;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentResult {
    pub ok: bool,
    pub reply: String,
    pub steps: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub a2ui_card: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub async fn collect_peer_tool_owners(state: &AppState) -> HashMap<String, String> {
    let mut owners = HashMap::new();
    let peers = state.peers.read().await;
    for (node_id, meta) in peers.iter() {
        let Some(tools) = meta.get("tools").and_then(Value::as_array) else {
            continue;
        };
        for t in tools {
            if let Some(name) = t.get("name").and_then(Value::as_str) {
                owners
                    .entry(name.to_string())
                    .or_insert_with(|| node_id.clone());
            }
        }
    }
    owners
}

pub async fn build_agent_tools(state: &AppState) -> Vec<Value> {
    let profile = state.profile.read().await.clone();
    let allowed = |n: &str| {
        !matches!(n, "delegate" | "end_session" | "voice_mode" | "camera_look")
            && profile.tool_allowed(n)
    };
    let mut seen = HashSet::new();
    let mut decls = Vec::new();

    for t in state.local_tools.iter() {
        let Some(name) = t.get("name").and_then(Value::as_str) else {
            continue;
        };
        if t.get("voice").and_then(Value::as_bool) == Some(false) || !allowed(name) {
            continue;
        }
        if !seen.insert(name.to_string()) {
            continue;
        }
        let desc = truncate_chars_ellipsis(
            t.get("description").and_then(Value::as_str).unwrap_or(name),
            MAX_DESC_CHARS,
        );
        let schema = normalize_tool_schema(t.get("parameters").cloned().unwrap_or_else(|| json!({})));
        decls.push(json!({ "name": name, "description": desc, "parameters": schema }));
    }

    let peers = state.peers.read().await;
    for meta in peers.values() {
        let Some(tools) = meta.get("tools").and_then(Value::as_array) else {
            continue;
        };
        for t in tools {
            let Some(name) = t.get("name").and_then(Value::as_str) else {
                continue;
            };
            if t.get("voice").and_then(Value::as_bool) == Some(false) || !allowed(name) {
                continue;
            }
            if !seen.insert(name.to_string()) {
                continue;
            }
            let desc = truncate_chars_ellipsis(
                t.get("description").and_then(Value::as_str).unwrap_or(name),
                MAX_DESC_CHARS,
            );
            let schema =
                normalize_tool_schema(t.get("parameters").cloned().unwrap_or_else(|| json!({})));
            decls.push(json!({ "name": name, "description": desc, "parameters": schema }));
        }
    }
    drop(peers);

    for t in builtin_agent_tool_decls() {
        if let Some(name) = t.get("name").and_then(Value::as_str) {
            if allowed(name) && seen.insert(name.to_string()) {
                decls.push(t);
            }
        }
    }

    decls
}

pub async fn execute_core_tool(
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
        "peer_list" => {
            let peers: Vec<Value> = state.peers.read().await.values().cloned().collect();
            json!({ "ok": true, "self": state.config.node_id, "peers": peers })
        }
        "timer" => execute_timer_tool(state, args),
        "weather" => {
            let default_city = state.profile.read().await.city.clone();
            let city = args
                .get("city")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&default_city);
            match crate::weather::fetch_weather(&state.http, city).await {
                Ok(v) => v,
                Err(e) => json!({
                    "ok": false,
                    "error": format!("weather lookup failed for '{city}': {e}")
                }),
            }
        }
        "memory_search" => {
            let query = args.get("query").and_then(Value::as_str).unwrap_or("").trim();
            if query.is_empty() {
                let memories = state.store.list_active_memories_ranked(12).unwrap_or_default();
                return json!({ "ok": true, "memories": memories, "messages": [] });
            }
            let memories = state.store.search_memories(query, 8).unwrap_or_default();
            let messages = state
                .store
                .search_messages(query, 6)
                .unwrap_or_default();
            json!({ "ok": true, "query": query, "memories": memories, "messages": messages })
        }
        "memory_write" => {
            let note = args.get("note").and_then(Value::as_str).unwrap_or("").trim();
            if note.is_empty() {
                return json!({ "ok": false, "error": "note is required" });
            }
            let res = match args.get("tier").and_then(Value::as_str) {
                Some(t) if !t.trim().is_empty() => state.store.add_memory_tiered(note, "agent", t),
                _ => state.store.add_memory(note, "agent"),
            };
            match res {
                Ok(changed) => {
                    if changed {
                        let st_bg = state.clone();
                        tokio::spawn(async move {
                            broadcast_and_sync(st_bg, SyncKind::Memories).await;
                        });
                    }
                    json!({ "ok": true, "saved": note, "changed": changed })
                }
                Err(e) => json!({ "ok": false, "error": format!("memory save failed: {e}") }),
            }
        }
        "memory_forget" => {
            let query = args.get("query").and_then(Value::as_str).unwrap_or("").trim();
            match state.store.forget_memory(query) {
                Ok(forgotten) => {
                    if !forgotten.is_empty() {
                        let st_bg = state.clone();
                        tokio::spawn(async move {
                            broadcast_and_sync(st_bg, SyncKind::Memories).await;
                        });
                    }
                    json!({ "ok": true, "forgotten": forgotten, "count": forgotten.len() })
                }
                Err(e) => json!({ "ok": false, "error": format!("memory forget failed: {e}") }),
            }
        }
        "ui_show" => match crate::a2ui::build_dynamic_surface(args) {
            Ok(card) => json!({ "ok": true, "shown": true, "a2uiCard": card }),
            Err(e) => json!({ "ok": false, "error": e }),
        },
        _ => {
            if state.has_local_tool(name) {
                return state
                    .invoke_tool(Some(&state.config.node_id), name, args, None)
                    .await;
            }
            if let Some(owner) = tool_owners.get(name) {
                return call_peer_tool(state, owner, name, args).await;
            }
            json!({
                "ok": false,
                "error": format!("unknown tool '{name}'; use only tools listed in your schema")
            })
        }
    }
}

fn execute_timer_tool(state: &AppState, args: &Value) -> Value {
    let op = args.get("action").and_then(Value::as_str).unwrap_or("").trim();
    let tz = tz_offset_secs();
    match op {
        "set" => {
            let kind = args.get("kind").and_then(Value::as_str).unwrap_or("timer");
            let label = args.get("label").and_then(Value::as_str).unwrap_or("");
            let at = args.get("at").and_then(Value::as_str);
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
            let query = args.get("query").and_then(Value::as_str).unwrap_or("");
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
            let query = args.get("query").and_then(Value::as_str).unwrap_or("");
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
        other => json!({
            "ok": false,
            "error": format!("unknown timer action '{other}' (use set, list, cancel, or snooze)")
        }),
    }
}

pub async fn run_agent_turn(state: &AppState, task: &str) -> AgentResult {
    let task = task.trim();
    if task.is_empty() {
        return AgentResult {
            ok: false,
            reply: String::new(),
            steps: vec![],
            a2ui_card: None,
            error: Some("task is required".into()),
        };
    }
    let profile = state.profile.read().await.clone();
    if !profile.tool_allowed("delegate") {
        return AgentResult {
            ok: false,
            reply: String::new(),
            steps: vec![],
            a2ui_card: None,
            error: Some("tool 'delegate' is blocked by active profile policy".into()),
        };
    }
    let llm = state.config.text_llm_config();
    if !llm.is_configured() {
        return AgentResult {
            ok: false,
            reply: String::new(),
            steps: vec![],
            a2ui_card: None,
            error: Some("no backend text LLM configured".into()),
        };
    }

    let tools = build_agent_tools(state).await;
    let tool_owners = collect_peer_tool_owners(state).await;
    let local_time = format_local_time(now_unix_ms() / 1000, tz_offset_secs());
    let top_mems = state
        .store
        .list_active_memories_for_voice(6)
        .unwrap_or_default();
    let recent_msgs = state
        .store
        .list_recent_messages("general", 6, 30 * 60 * 1000)
        .unwrap_or_default();

    let mut system = format!(
        "You are the user's personal agent.\n\
         Local time: {local_time}\n\
         Owner: {}\n\
         City: {}\n\
         Language: {}\n\
         Complete requests accurately using available tools, chaining calls as needed. \
         Use `memory_search` when past context may help. \
         When the answer involves multiple metrics, device states, schedules, lists, comparisons, or useful quick-action buttons, call ui_show to display a clean visual card alongside your brief spoken summary. Keep displays quiet for simple conversational replies. \
         Never claim an action succeeded if its tool returned ok=false or was not called. \
         When done, respond with ONE concise plain-text factual summary suitable to speak aloud (no markdown, no filler).",
        profile.owner, profile.city, profile.language
    );
    if let Some(ref persona) = profile.persona {
        system.push_str(&format!("\nPersona: {persona}"));
    }
    if !top_mems.is_empty() {
        system.push_str("\n\nMemories:\n");
        for m in &top_mems {
            system.push_str(&format!("- {m}\n"));
        }
    }
    if !recent_msgs.is_empty() {
        let mut lines = Vec::new();
        let mut total_chars = 0usize;
        for msg in &recent_msgs {
            let speaker = if msg.role == "user" { "User" } else { "Assistant" };
            let text = truncate_chars_ellipsis(msg.text.trim(), 140);
            if text.is_empty() {
                continue;
            }
            let line = format!("- {speaker}: {text}\n");
            if total_chars + line.len() > 500 && !lines.is_empty() {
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
    let mut steps = Vec::new();
    let mut last_card: Option<Value> = None;

    for _ in 0..MAX_AGENT_STEPS {
        let rem_secs = AGENT_TOTAL_BUDGET
            .saturating_sub(started.elapsed())
            .as_secs();
        if rem_secs < 2 {
            info!(
                "agent turn ok=false steps={} ms={} err=timeout",
                steps.len(),
                started.elapsed().as_millis()
            );
            return AgentResult {
                ok: false,
                reply: String::new(),
                steps,
                a2ui_card: last_card,
                error: Some("agent timed out".into()),
            };
        }
        let step_timeout = rem_secs.min(AGENT_STEP_MAX_TIMEOUT_SECS);
        let step = match call_text_llm_tool_step(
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
                info!(
                    "agent turn ok=false steps={} ms={} err=llm_step",
                    steps.len(),
                    started.elapsed().as_millis()
                );
                return AgentResult {
                    ok: false,
                    reply: String::new(),
                    steps,
                    a2ui_card: last_card,
                    error: Some(e),
                };
            }
        };

        match step {
            LlmToolStep::FinalText(text) => {
                info!(
                    "agent turn ok=true steps={} ms={}",
                    steps.len(),
                    started.elapsed().as_millis()
                );
                return AgentResult {
                    ok: true,
                    reply: if text.trim().is_empty() {
                        "Done.".into()
                    } else {
                        text.trim().to_string()
                    },
                    steps,
                    a2ui_card: last_card,
                    error: None,
                };
            }
            LlmToolStep::ToolCalls {
                assistant_message,
                calls,
            } => {
                messages.push(assistant_message);
                let futs = calls.into_iter().map(|call| {
                    let owners_ref = &tool_owners;
                    async move {
                        let res = if call.name == "delegate" {
                            json!({ "ok": false, "error": "cannot recurse into delegate" })
                        } else {
                            execute_core_tool(state, owners_ref, &call.name, &call.args).await
                        };
                        (call, res)
                    }
                });
                let results = futures_util::future::join_all(futs).await;
                for (call, res) in results {
                    let ok = res.get("ok").and_then(Value::as_bool).unwrap_or(true);
                    if let Some(card) = crate::voice::build_tool_card(&call.name, &res) {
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

    info!(
        "agent turn ok=false steps={} ms={} err=max_steps",
        steps.len(),
        started.elapsed().as_millis()
    );
    AgentResult {
        ok: false,
        reply: String::new(),
        steps,
        a2ui_card: last_card,
        error: Some("reached max reasoning steps before finishing".into()),
    }
}

/// Sleep-time memory maintenance: once per 24h during quiet hours, consolidate duplicates
/// via the configured text LLM and prune decayed working memories.
pub fn spawn_memory_maintenance_loop(state: AppState) {
    tokio::spawn(async move {
        let mut last_run_ms: i64 = 0;
        loop {
            tokio::time::sleep(Duration::from_secs(3600)).await;
            let now = now_unix_ms();
            if now.saturating_sub(last_run_ms) < 20 * 3_600_000 {
                continue;
            }
            let qh = state.profile.read().await.quiet_hours_mins();
            if !is_in_quiet_hours(local_hhmm_mins(tz_offset_secs()), qh) {
                continue;
            }
            last_run_ms = now;

            let mut changed = state.store.prune_decayed_memories().unwrap_or(0) > 0;
            let llm = state.config.text_llm_config();
            if llm.is_configured() {
                let records = state.store.list_memory_records(0, 200).unwrap_or_default();
                let known = state.known_context().await;
                match propose_memory_consolidation(&state.http, llm, &records, &known).await {
                    Ok(actions) if !actions.is_empty() => {
                        match apply_consolidation_actions(&state.store, &actions) {
                            Ok(summary) => {
                                info!("sleep-time memory consolidation: {summary}");
                                changed = true;
                            }
                            Err(e) => warn!("memory consolidation apply failed: {e}"),
                        }
                    }
                    Ok(_) => {}
                    Err(e) => warn!("memory consolidation skipped: {e}"),
                }
            }
            if changed {
                broadcast_and_sync(state.clone(), SyncKind::Memories).await;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::NodeConfig;
    use crate::node::NodeDiagnostics;
    use crate::profile::{save_profile_patch, ProfilePatch};
    use crate::store::NodeStore;
    use axum::{routing::post, Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::sync::{broadcast, RwLock};

    #[tokio::test]
    async fn agent_turn_runs_parallel_tools_enforces_policy_and_recovers() {
        let round = Arc::new(AtomicUsize::new(0));
        let round_srv = round.clone();
        let app = Router::new().route(
            "/chat/completions",
            post(move |Json(body): Json<Value>| {
                let round = round_srv.clone();
                async move {
                    let r = round.fetch_add(1, Ordering::SeqCst);
                    if r == 0 {
                        Json(json!({
                            "choices": [{
                                "message": {
                                    "role": "assistant",
                                    "content": Value::Null,
                                    "tool_calls": [
                                        {
                                            "id": "call-mem",
                                            "type": "function",
                                            "function": {
                                                "name": "memory_search",
                                                "arguments": "{\"query\":\"oolong\"}"
                                            }
                                        },
                                        {
                                            "id": "call-weather",
                                            "type": "function",
                                            "function": {
                                                "name": "weather",
                                                "arguments": "{\"city\":\"Hangzhou\"}"
                                            }
                                        }
                                    ]
                                }
                            }]
                        }))
                    } else {
                        let msgs = body
                            .get("messages")
                            .and_then(Value::as_array)
                            .expect("messages array");
                        let joined = serde_json::to_string(msgs).unwrap_or_default();
                        assert!(
                            joined.contains("oolong tea"),
                            "expected memory search output in tool messages: {joined}"
                        );
                        assert!(
                            joined.contains("blocked by active profile policy"),
                            "expected policy block in tool messages: {joined}"
                        );
                        Json(json!({
                            "choices": [{
                                "message": {
                                    "role": "assistant",
                                    "content": "You drink oolong tea."
                                }
                            }]
                        }))
                    }
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock llm");
        let addr = listener.local_addr().expect("mock addr");
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = std::env::temp_dir().join(format!("mayphus-agent-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(NodeStore::open(&dir).expect("store"));
        store
            .add_memory("User drinks oolong tea.", "profile")
            .expect("seed memory");

        let profile = save_profile_patch(
            &dir,
            &ProfilePatch {
                tools_deny: Some(vec!["weather".into()]),
                ..Default::default()
            },
        )
        .expect("save profile patch");

        let mut cfg = NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.llm_base_url = format!("http://{addr}");
        cfg.llm_api_key = "mock-key".into();
        cfg.llm_model = "mock-model".into();
        cfg.gemini_api_key.clear();
        cfg.peers.clear();

        let state = AppState {
            config: cfg,
            store,
            profile: Arc::new(RwLock::new(profile)),
            http: reqwest::Client::new(),
            peers: Arc::new(RwLock::new(HashMap::new())),
            peer_senders: Arc::new(RwLock::new(HashMap::new())),
            pending_calls: Arc::new(RwLock::new(HashMap::new())),
            diagnostics: Arc::new(RwLock::new(NodeDiagnostics::default())),
            local_tools: Arc::new(vec![]),
            tool_executor: None,
            display_tx: broadcast::channel(16).0,
        };

        let res = run_agent_turn(&state, "What tea do I drink and how is the weather?").await;
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(res.ok, "agent turn failed: {:?}", res.error);
        assert_eq!(res.steps.len(), 2);
        assert_eq!(res.reply, "You drink oolong tea.");
    }

    #[tokio::test]
    async fn agent_turn_can_emit_dynamic_ui_card() {
        let round = Arc::new(AtomicUsize::new(0));
        let round_srv = round.clone();
        let app = Router::new().route(
            "/chat/completions",
            post(move |Json(_body): Json<Value>| {
                let round = round_srv.clone();
                async move {
                    let r = round.fetch_add(1, Ordering::SeqCst);
                    if r == 0 {
                        let ui_args = json!({
                            "kind": "home",
                            "title": "Living Room",
                            "metrics": [{ "value": "23°C", "label": "Temp" }],
                            "items": [{ "title": "Desk Lamp", "trailing": "On" }],
                            "actions": [
                                { "label": "Turn Off", "variant": "danger", "name": "agent", "context": { "task": "turn off desk lamp" } },
                                { "label": "Unsafe", "name": "shell_exec", "context": { "command": "id" } }
                            ]
                        });
                        Json(json!({
                            "choices": [{
                                "message": {
                                    "role": "assistant",
                                    "content": Value::Null,
                                    "tool_calls": [{
                                        "id": "call-ui",
                                        "type": "function",
                                        "function": {
                                            "name": "ui_show",
                                            "arguments": ui_args.to_string()
                                        }
                                    }]
                                }
                            }]
                        }))
                    } else {
                        Json(json!({
                            "choices": [{
                                "message": {
                                    "role": "assistant",
                                    "content": "Living room is 23 degrees with the desk lamp on."
                                }
                            }]
                        }))
                    }
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock llm");
        let addr = listener.local_addr().expect("mock addr");
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = std::env::temp_dir().join(format!("mayphus-agent-ui-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(NodeStore::open(&dir).expect("store"));
        let mut cfg = NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.llm_base_url = format!("http://{addr}");
        cfg.llm_api_key = "mock-key".into();
        cfg.llm_model = "mock-model".into();
        cfg.gemini_api_key.clear();
        cfg.peers.clear();

        let state = AppState {
            config: cfg,
            store,
            profile: Arc::new(RwLock::new(crate::profile::AgentProfile::default())),
            http: reqwest::Client::new(),
            peers: Arc::new(RwLock::new(HashMap::new())),
            peer_senders: Arc::new(RwLock::new(HashMap::new())),
            pending_calls: Arc::new(RwLock::new(HashMap::new())),
            diagnostics: Arc::new(RwLock::new(NodeDiagnostics::default())),
            local_tools: Arc::new(vec![]),
            tool_executor: None,
            display_tx: broadcast::channel(16).0,
        };

        let res = run_agent_turn(&state, "Show living room status").await;
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(res.ok, "agent turn failed: {:?}", res.error);
        let card = res.a2ui_card.expect("expected dynamic a2ui card");
        let comps = card["a2ui"]["components"].as_array().unwrap();
        assert!(comps.iter().any(|c| c["component"].get("Metric").is_some()));
        assert!(comps.iter().any(|c| c["component"].get("ListItem").is_some()));
        assert!(comps
            .iter()
            .any(|c| c["component"]["Button"]["action"]["name"] == "agent"));
        assert!(!comps
            .iter()
            .any(|c| c["component"]["Button"]["action"]["name"] == "shell_exec"));
    }
}
