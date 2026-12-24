mod consolidation;
mod tools;

pub use consolidation::*;
pub use tools::*;

use crate::config::tz_offset_secs;
use crate::llm::{call_text_llm_tool_step, LlmToolStep};
use crate::node::{now_unix_ms, AppState};
use crate::prompt::format_local_time;
use crate::types::truncate_chars_ellipsis;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::time::Duration;
use tracing::info;

const MAX_AGENT_STEPS: usize = 6;
const AGENT_TOTAL_BUDGET: Duration = Duration::from_secs(25);
const AGENT_STEP_MAX_TIMEOUT_SECS: u64 = 12;
const MAX_TOOL_OUTPUT_CHARS: usize = 6000;

const CONTEXT_RESET_CUES: &[&str] = &[
    "new topic",
    "fresh topic",
    "start over",
    "start fresh",
    "reset context",
    "clear context",
    "换个话题",
    "新话题",
    "重新开始聊",
    "清空上下文",
];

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


pub fn parse_context_reset_intent(task: &str) -> Option<&str> {
    let trimmed = task.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    for cue in CONTEXT_RESET_CUES {
        if lower == *cue {
            return Some("");
        }
        if lower.starts_with(cue) {
            // Find the byte boundary in `trimmed` matching `cue.len()` safely (all cues are ASCII
            // or UTF-8 phrases unchanged by `to_ascii_lowercase`).
            if let Some(rest) = trimmed.get(cue.len()..) {
                if let Some(first) = rest.chars().next() {
                    if first.is_whitespace()
                        || matches!(first, ',' | '，' | ':' | '：' | '.' | '。' | ';' | '；' | '!' | '！' | '?' | '？' | '-' | '—')
                    {
                        let cleaned = rest.trim_start_matches(|c: char| {
                            c.is_whitespace()
                                || matches!(c, ',' | '，' | ':' | '：' | '.' | '。' | ';' | '；' | '!' | '！' | '-' | '—')
                        });
                        return Some(cleaned);
                    }
                }
            }
        }
    }
    None
}

fn canonical_call_key(name: &str, args: &Value) -> (String, String) {
    (name.to_string(), args.to_string())
}

fn contains_cjk(s: &str) -> bool {
    s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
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
    let effective_task = if let Some(remainder) = parse_context_reset_intent(task) {
        let _ = state.store.reset_conversation_context();
        if remainder.is_empty() {
            let reply = if contains_cjk(task) {
                "好的，已开启新话题。"
            } else {
                "Fresh topic."
            };
            return AgentResult {
                ok: true,
                reply: reply.into(),
                steps: vec![json!({ "tool": "context_reset", "ok": true })],
                a2ui_card: None,
                error: None,
            };
        }
        remainder
    } else {
        task
    };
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
        .list_recent_context_messages("general", 6, crate::store::CONTEXT_WINDOW_MS)
        .unwrap_or_default();

    let mut system = format!(
        "You are the user's personal agent.\n\
         Local time: {local_time}\n\
         Complete requests accurately using available tools, chaining calls as needed. \
         ALWAYS call `weather` for weather, temperature, rain, or forecast queries so the live weather card is displayed (if the user omits a city, infer it from Memories when known; otherwise ask briefly and save it with `memory_write`). \
         Use `memory_search` when past context may help. \
         When the answer involves multiple metrics, device states, schedules, lists, comparisons, or useful quick-action buttons, call ui_show to display a clean visual card alongside your brief spoken summary. Keep displays quiet for simple conversational replies. \
         Never claim an action succeeded if its tool returned ok=false or was not called. \
         When done, respond with ONE concise plain-text factual summary suitable to speak aloud (no markdown, no filler)."
    );
    if tools.iter().any(|t| {
        t.get("name")
            .and_then(Value::as_str)
            .is_some_and(|n| n.starts_with("mcp_"))
    }) {
        system.push_str(
            "\nSmart-home: For lights (e.g. desk lamp), switches, or fans, if an entity's exact name/language is unknown or a direct turn-on/off fails, call `getlivecontext` first (e.g. with domain=\"light\") to inspect actual device names, then call the matching control tool with the exact name.",
        );
    }
    {
        let peers = state.peers.read().await;
        if !peers.is_empty() {
            let mut nodes = vec![format!(
                "{} [{}]",
                state.config.node_id,
                state.config.features.join(", ")
            )];
            let mut peer_ids: Vec<&String> = peers.keys().collect();
            peer_ids.sort();
            for id in peer_ids {
                let feats = peers
                    .get(id)
                    .and_then(|m| m.get("features"))
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                nodes.push(format!("{id} [{feats}]"));
            }
            system.push_str(&format!(
                "\nNodes: {}\nWhen the user names a specific device, pass its nodeId as targetNode if the tool accepts targetNode.",
                nodes.join(", ")
            ));
        }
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
    let mut messages = vec![json!({ "role": "user", "content": effective_task })];
    let mut steps = Vec::new();
    let mut last_card: Option<Value> = None;
    let mut failed_calls: HashSet<(String, String)> = HashSet::new();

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
                let failed_ref = &failed_calls;
                let futs = calls.into_iter().map(|call| {
                    let owners_ref = &tool_owners;
                    let key = canonical_call_key(&call.name, &call.args);
                    async move {
                        let res = if call.name == "delegate" {
                            json!({ "ok": false, "error": "cannot recurse into delegate" })
                        } else if failed_ref.contains(&key) {
                            json!({
                                "ok": false,
                                "error": "identical tool call already failed earlier in this turn; try different arguments or report the failure to the user"
                            })
                        } else {
                            execute_core_tool(state, owners_ref, &call.name, &call.args).await
                        };
                        (call, key, res)
                    }
                });
                let results = futures_util::future::join_all(futs).await;
                for (call, key, res) in results {
                    let ok = res.get("ok").and_then(Value::as_bool).unwrap_or(true);
                    if !ok {
                        failed_calls.insert(key);
                    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use crate::config::NodeConfig;
    use crate::node::NodeDiagnostics;
    use crate::store::NodeStore;
    use axum::{routing::post, Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::sync::RwLock;

    #[tokio::test]
    async fn agent_turn_runs_parallel_tools_and_recovers() {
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
                                                "arguments": "{}"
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
                            joined.contains("city is required"),
                            "expected missing-city error in tool messages: {joined}"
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
            http: reqwest::Client::new(),
            peers: Arc::new(RwLock::new(HashMap::new())),
            peer_senders: Arc::new(RwLock::new(HashMap::new())),
            pending_calls: Arc::new(RwLock::new(HashMap::new())),
            diagnostics: Arc::new(RwLock::new(NodeDiagnostics::default())),
            local_tools: Arc::new(std::sync::RwLock::new(vec![])),
            tool_executor: None,
            display: crate::node::DisplayHandle::new(),
            shutdown_rx: tokio::sync::watch::channel(false).1,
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
            http: reqwest::Client::new(),
            peers: Arc::new(RwLock::new(HashMap::new())),
            peer_senders: Arc::new(RwLock::new(HashMap::new())),
            pending_calls: Arc::new(RwLock::new(HashMap::new())),
            diagnostics: Arc::new(RwLock::new(NodeDiagnostics::default())),
            local_tools: Arc::new(std::sync::RwLock::new(vec![])),
            tool_executor: None,
            display: crate::node::DisplayHandle::new(),
            shutdown_rx: tokio::sync::watch::channel(false).1,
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

    #[test]
    fn parses_explicit_context_reset_cues_without_false_positives() {
        assert_eq!(parse_context_reset_intent("new topic"), Some(""));
        assert_eq!(parse_context_reset_intent("  Start Over. "), Some(""));
        assert_eq!(parse_context_reset_intent("换个话题"), Some(""));
        assert_eq!(
            parse_context_reset_intent("new topic, what's the weather?"),
            Some("what's the weather?")
        );
        assert_eq!(
            parse_context_reset_intent("换个话题：明天会下雨吗？"),
            Some("明天会下雨吗？")
        );
        assert_eq!(
            parse_context_reset_intent("let's discuss a new topic for my presentation"),
            None
        );
        assert_eq!(parse_context_reset_intent("new topic ideas"), Some("ideas"));
        assert_eq!(parse_context_reset_intent("turn off the lamp"), None);
    }

    #[tokio::test]
    async fn execute_core_tool_respects_explicit_target_and_local_first() {
        let dir = std::env::temp_dir().join(format!("mayphus-agent-route-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(NodeStore::open(&dir).expect("store"));
        let mut cfg = NodeConfig::from_env();
        cfg.node_id = "local-node".into();
        cfg.data_dir = dir.clone();

        let local_exec: crate::node::ToolExecutor = Arc::new(|name, args| {
            Box::pin(async move {
                Ok(json!({ "ranOn": "local-node", "tool": name, "hasTarget": args.get("targetNode").is_some() }))
            })
        });
        let state = AppState {
            config: cfg,
            store,
            http: reqwest::Client::new(),
            peers: Arc::new(RwLock::new(HashMap::new())),
            peer_senders: Arc::new(RwLock::new(HashMap::new())),
            pending_calls: Arc::new(RwLock::new(HashMap::new())),
            diagnostics: Arc::new(RwLock::new(NodeDiagnostics::default())),
            local_tools: Arc::new(std::sync::RwLock::new(vec![json!({
                "name": "speaker_speak",
                "description": "Speak text",
                "parameters": { "text": { "type": "string" } }
            })])),
            tool_executor: Some(local_exec),
            display: crate::node::DisplayHandle::new(),
            shutdown_rx: tokio::sync::watch::channel(false).1,
        };
        let owners = HashMap::new();

        // Tier 2: local-first
        let local = execute_core_tool(&state, &owners, "speaker_speak", &json!({ "text": "hi" })).await;
        assert_eq!(local["ok"], true);
        assert_eq!(local["ranOn"], "local-node");

        // Tier 1: explicit target matching local strips targetNode
        let self_target = execute_core_tool(
            &state,
            &owners,
            "speaker_speak",
            &json!({ "text": "hi", "targetNode": "local-node" }),
        )
        .await;
        assert_eq!(self_target["ok"], true);
        assert_eq!(self_target["hasTarget"], false);

        // Tier 1: explicit offline peer fails cleanly instead of falling back locally
        let missing = execute_core_tool(
            &state,
            &owners,
            "speaker_speak",
            &json!({ "text": "hi", "targetNode": "ghost-node" }),
        )
        .await;
        assert_eq!(missing["ok"], false);
        assert!(missing["error"].as_str().unwrap().contains("ghost-node"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn agent_turn_blocks_duplicate_failed_tool_call() {
        use axum::{routing::post, Json, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let llm_step = Arc::new(AtomicUsize::new(0));
        let seen_guard_msg = Arc::new(std::sync::Mutex::new(false));
        let llm_step_c = llm_step.clone();
        let seen_guard_c = seen_guard_msg.clone();

        let app = Router::new().route(
            "/chat/completions",
            post(move |Json(body): Json<Value>| {
                let llm_step_c = llm_step_c.clone();
                let seen_guard_c = seen_guard_c.clone();
                async move {
                    let n = llm_step_c.fetch_add(1, Ordering::SeqCst);
                    if n == 2 {
                        let raw = body.to_string();
                        if raw.contains("already failed earlier in this turn") {
                            *seen_guard_c.lock().unwrap() = true;
                        }
                        Json(json!({
                            "choices": [{
                                "message": {
                                    "role": "assistant",
                                    "content": "That device is currently offline."
                                }
                            }]
                        }))
                    } else {
                        Json(json!({
                            "choices": [{
                                "message": {
                                    "role": "assistant",
                                    "content": Value::Null,
                                    "tool_calls": [{
                                        "id": format!("call-{n}"),
                                        "type": "function",
                                        "function": {
                                            "name": "speaker_speak",
                                            "arguments": "{\"text\":\"hello\"}"
                                        }
                                    }]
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

        let exec_count = Arc::new(AtomicUsize::new(0));
        let exec_count_c = exec_count.clone();
        let local_exec: crate::node::ToolExecutor = Arc::new(move |_name, _args| {
            let exec_count_c = exec_count_c.clone();
            Box::pin(async move {
                exec_count_c.fetch_add(1, Ordering::SeqCst);
                Err("device offline".into())
            })
        });

        let dir = std::env::temp_dir().join(format!("mayphus-agent-dup-test-{}", std::process::id()));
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
            http: reqwest::Client::new(),
            peers: Arc::new(RwLock::new(HashMap::new())),
            peer_senders: Arc::new(RwLock::new(HashMap::new())),
            pending_calls: Arc::new(RwLock::new(HashMap::new())),
            diagnostics: Arc::new(RwLock::new(NodeDiagnostics::default())),
            local_tools: Arc::new(std::sync::RwLock::new(vec![json!({
                "name": "speaker_speak",
                "description": "Speak text",
                "parameters": { "text": { "type": "string" } }
            })])),
            tool_executor: Some(local_exec),
            display: crate::node::DisplayHandle::new(),
            shutdown_rx: tokio::sync::watch::channel(false).1,
        };

        let res = run_agent_turn(&state, "Say hello").await;
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(res.ok, "turn should finish cleanly: {:?}", res.error);
        assert_eq!(exec_count.load(Ordering::SeqCst), 1, "tool must only run once");
        assert!(*seen_guard_msg.lock().unwrap(), "second call must return guard error");
    }

    #[tokio::test]
    async fn ui_show_image_only_uses_centered_picture_surface() {
        let dir = std::env::temp_dir().join(format!("mayphus-agent-pic-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(NodeStore::open(&dir).expect("store"));
        let mut cfg = NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.peers.clear();
        let state = AppState {
            config: cfg,
            store,
            http: reqwest::Client::new(),
            peers: Arc::new(RwLock::new(HashMap::new())),
            peer_senders: Arc::new(RwLock::new(HashMap::new())),
            pending_calls: Arc::new(RwLock::new(HashMap::new())),
            diagnostics: Arc::new(RwLock::new(NodeDiagnostics::default())),
            local_tools: Arc::new(std::sync::RwLock::new(vec![])),
            tool_executor: None,
            display: crate::node::DisplayHandle::new(),
            shutdown_rx: tokio::sync::watch::channel(false).1,
        };
        let res = execute_core_tool(
            &state,
            &HashMap::new(),
            "ui_show",
            &json!({
                "title": "Cat",
                "subtitle": "猫",
                "imageUrl": "data:image/jpeg;base64,AA=="
            }),
        )
        .await;
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(res["ok"], true);
        assert_eq!(res["a2uiCard"]["kind"], "picture");
        assert_eq!(
            res["a2uiCard"]["picture"]["imageSrc"],
            "data:image/jpeg;base64,AA=="
        );
    }
}
