use crate::config::tz_offset_secs;
use crate::mcp::normalize_tool_schema;
use crate::mesh::{broadcast_and_sync, call_peer_tool, SyncKind};
use crate::node::{now_unix_ms, AppState};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

pub use crate::types::builtin_agent_tool_decls;
use crate::types::truncate_chars_ellipsis;

const MAX_DESC_CHARS: usize = 220;

pub async fn collect_peer_tool_owners(state: &AppState) -> HashMap<String, String> {
    let display_env = std::env::var("MAYPHUS_DISPLAY_PEER").ok();
    let peers = state.peers.read().await;
    let mut tool_names = HashSet::new();
    for meta in peers.values() {
        if let Some(tools) = meta.get("tools").and_then(Value::as_array) {
            for t in tools {
                if let Some(name) = t.get("name").and_then(Value::as_str) {
                    tool_names.insert(name.to_string());
                }
            }
        }
    }
    let mut owners = HashMap::new();
    for name in tool_names {
        if let Some(owner) =
            crate::mesh::find_tool_owner_in_map(&peers, &name, display_env.as_deref())
        {
            owners.insert(name, owner);
        }
    }
    owners
}

pub async fn build_agent_tools(state: &AppState) -> Vec<Value> {
    let allowed = |n: &str| {
        !matches!(n, "delegate" | "end_session" | "voice_mode" | "camera_look")
    };
    let local_tools = state.local_tools_snapshot();
    let mut tool_node_counts: HashMap<String, usize> = HashMap::new();
    for t in local_tools.iter() {
        if let Some(name) = t.get("name").and_then(Value::as_str) {
            *tool_node_counts.entry(name.to_string()).or_insert(0) += 1;
        }
    }
    let peers = state.peers.read().await;
    let mut peer_ids: Vec<&String> = peers.keys().collect();
    peer_ids.sort();
    for id in &peer_ids {
        let mut seen_on_peer = HashSet::new();
        if let Some(tools) = peers.get(*id).and_then(|m| m.get("tools")).and_then(Value::as_array) {
            for t in tools {
                if let Some(name) = t.get("name").and_then(Value::as_str) {
                    if seen_on_peer.insert(name) {
                        *tool_node_counts.entry(name.to_string()).or_insert(0) += 1;
                    }
                }
            }
        }
    }

    let maybe_add_target_node = |name: &str, mut schema: Value| -> Value {
        if tool_node_counts.get(name).copied().unwrap_or(0) >= 2 {
            if let Some(obj) = schema.as_object_mut() {
                let props = obj.entry("properties".to_string()).or_insert_with(|| json!({}));
                if let Some(props_obj) = props.as_object_mut() {
                    props_obj.entry("targetNode".to_string()).or_insert_with(|| {
                        json!({
                            "type": "STRING",
                            "description": "Optional target nodeId when multiple devices support this tool."
                        })
                    });
                }
            }
        }
        schema
    };

    let mut seen = HashSet::new();
    let mut decls = Vec::new();

    for t in local_tools.iter() {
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
        let schema = maybe_add_target_node(
            name,
            normalize_tool_schema(t.get("parameters").cloned().unwrap_or_else(|| json!({}))),
        );
        decls.push(json!({ "name": name, "description": desc, "parameters": schema }));
    }

    for id in peer_ids {
        let Some(tools) = peers.get(id).and_then(|m| m.get("tools")).and_then(Value::as_array) else {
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
            let schema = maybe_add_target_node(
                name,
                normalize_tool_schema(t.get("parameters").cloned().unwrap_or_else(|| json!({}))),
            );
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

    if !state.config.dashscope_api_key.trim().is_empty() && seen.insert("web_search".to_string()) {
        decls.push(crate::llm::web_search_tool_decl());
    }

    decls
}

pub async fn execute_core_tool(
    state: &AppState,
    tool_owners: &HashMap<String, String>,
    name: &str,
    args: &Value,
) -> Value {
    match name {
        "peer_list" => {
            let peers: Vec<Value> = state.peers.read().await.values().cloned().collect();
            json!({ "ok": true, "self": state.config.node_id, "peers": peers })
        }
        "timer" => execute_timer_tool(state, args),
        "weather" => {
            let Some(city) = args
                .get("city")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return json!({
                    "ok": false,
                    "error": "city is required; use city from memories or ask the user"
                });
            };
            match crate::weather::fetch_weather(&state.http, city).await {
                Ok(v) => v,
                Err(e) => json!({
                    "ok": false,
                    "error": format!("weather lookup failed for '{city}': {e}")
                }),
            }
        }
        "web_search" => {
            let query = args.get("query").and_then(Value::as_str).unwrap_or("").trim();
            if query.is_empty() {
                return json!({ "ok": false, "error": "query is required" });
            }
            match crate::llm::search_web_dashscope(
                &state.http,
                &state.config.dashscope_api_key,
                query,
            )
            .await
            {
                Ok(answer) => json!({ "ok": true, "query": query, "result": answer }),
                Err(e) => json!({ "ok": false, "error": format!("web search failed: {e}") }),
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
        "ui_show" => {
            let mut effective_args = args.clone();
            let has_img_url = effective_args
                .get("imageUrl")
                .and_then(Value::as_str)
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
            if !has_img_url {
                if let Some(q) = effective_args
                    .get("imageQuery")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                {
                    if let Ok(pic) =
                        crate::visuals::fetch_real_picture(&state.http, &state.config.data_dir, &q)
                            .await
                    {
                        if let Some(obj) = effective_args.as_object_mut() {
                            obj.insert("imageUrl".into(), json!(pic.image_src));
                        }
                    }
                }
            }
            let img_url = effective_args
                .get("imageUrl")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let has_rich_content = ["metrics", "items", "progress", "actions"]
                .iter()
                .any(|k| {
                    effective_args
                        .get(*k)
                        .and_then(Value::as_array)
                        .map(|a| !a.is_empty())
                        .unwrap_or(false)
                })
                || ["body", "svg"].iter().any(|k| {
                    effective_args
                        .get(*k)
                        .and_then(Value::as_str)
                        .map(|s| !s.trim().is_empty())
                        .unwrap_or(false)
                });
            if let (Some(url), false) = (img_url, has_rich_content) {
                let title = effective_args
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let subtitle = effective_args
                    .get("subtitle")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let accent = effective_args
                    .get("accent")
                    .and_then(Value::as_str)
                    .unwrap_or("#3B82F6");
                let ttl_secs = effective_args
                    .get("ttlSecs")
                    .and_then(Value::as_u64)
                    .unwrap_or(35);
                let alt = effective_args
                    .get("imageQuery")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(title);
                let card = crate::a2ui::build_picture_surface(
                    title,
                    subtitle,
                    Some(url),
                    alt,
                    accent,
                    ttl_secs,
                    None,
                );
                return json!({ "ok": true, "shown": true, "a2uiCard": card });
            }
            match crate::a2ui::build_dynamic_surface(&effective_args) {
                Ok(card) => json!({ "ok": true, "shown": true, "a2uiCard": card }),
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        _ => {
            let explicit_target = args
                .get("targetNode")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let stripped_args = if explicit_target.is_some() {
                args.as_object().map(|obj| {
                    let mut m = obj.clone();
                    m.remove("targetNode");
                    Value::Object(m)
                })
            } else {
                None
            };
            let clean_args = stripped_args.as_ref().unwrap_or(args);

            // Tier 1: explicit targetNode requested by user/agent.
            if let Some(target) = explicit_target {
                if target.eq_ignore_ascii_case(&state.config.node_id) {
                    return state
                        .invoke_tool(Some(&state.config.node_id), name, clean_args, None)
                        .await;
                }
                let resolved_peer = {
                    let peers = state.peers.read().await;
                    peers
                        .keys()
                        .find(|id| id.as_str() == target)
                        .or_else(|| peers.keys().find(|id| id.eq_ignore_ascii_case(target)))
                        .cloned()
                };
                if let Some(peer_id) = resolved_peer {
                    return call_peer_tool(state, &peer_id, name, clean_args).await;
                }
                return json!({
                    "ok": false,
                    "error": format!("targetNode '{target}' is not online")
                });
            }

            // Tier 2: local-first execution.
            if state.has_local_tool(name) {
                return state
                    .invoke_tool(Some(&state.config.node_id), name, clean_args, None)
                    .await;
            }

            // Tier 3: preferred / deterministic peer routing.
            let owner = tool_owners.get(name).cloned();
            let owner = match owner {
                Some(o) => Some(o),
                None => crate::mesh::find_tool_owner(state, name).await,
            };
            if let Some(owner) = owner {
                return call_peer_tool(state, &owner, name, clean_args).await;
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

