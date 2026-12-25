use crate::mesh::{broadcast_and_sync, call_peer_tool, SyncKind};
use crate::node::AppState;
use crate::types::normalize_tool_schema;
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

    for skill in &state.skills {
        for t in skill.tool_decls() {
            if let Some(name) = t.get("name").and_then(Value::as_str) {
                if allowed(name) && seen.insert(name.to_string()) {
                    decls.push(t);
                }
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
        "ui_show" => state.ui.render_ui_show(state, args).await,
        "persona" => {
            let role = args
                .get("role")
                .or_else(|| args.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let mut param_map = std::collections::BTreeMap::new();
            if let Some(obj) = args.get("params").and_then(Value::as_object) {
                for (k, v) in obj {
                    let val_str = match v {
                        Value::String(s) => s.clone(),
                        Value::Number(n) => n.to_string(),
                        Value::Bool(b) => b.to_string(),
                        _ => continue,
                    };
                    param_map.insert(k.clone(), val_str);
                }
            }
            let raw_action = args
                .get("action")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            let action = match raw_action.as_deref() {
                Some(a) => a,
                None if role.is_some() => "set",
                None if !param_map.is_empty() => "tune",
                None => "get",
            };
            let format_persona = |spec: &crate::persona::PersonaSpec,
                                  active: &crate::persona::ActivePersona| {
                let voice = crate::persona::effective_voice(
                    spec,
                    state.config.uses_qwen_voice(),
                    &state.config.voice,
                );
                let eff_params = crate::persona::effective_params(spec, active);
                json!({
                    "id": spec.id,
                    "name": spec.name,
                    "voice": voice,
                    "accent": spec.accent,
                    "params": eff_params,
                    "updatedAtMs": active.updated_at_ms,
                })
            };
            match action {
                "list" => {
                    let catalog = state.persona_catalog();
                    let (spec, active) = state.active_persona();
                    let list: Vec<Value> = catalog
                        .iter()
                        .map(|p| {
                            json!({
                                "id": p.id,
                                "name": p.name,
                                "aliases": p.aliases,
                                "accent": p.accent,
                                "voice": crate::persona::effective_voice(
                                    p,
                                    state.config.uses_qwen_voice(),
                                    &state.config.voice
                                ),
                                "defaultParams": p.default_params,
                            })
                        })
                        .collect();
                    json!({
                        "ok": true,
                        "active": format_persona(&spec, &active),
                        "personas": list,
                    })
                }
                "get" | "status" => {
                    let (spec, active) = state.active_persona();
                    json!({
                        "ok": true,
                        "persona": format_persona(&spec, &active),
                    })
                }
                "set" | "switch" | "tune" | "reset" => {
                    let eff_role = if action == "reset" {
                        Some(crate::persona::DEFAULT_PERSONA_ID)
                    } else {
                        role
                    };
                    let reset_params = args.get("reset").and_then(Value::as_bool) == Some(true)
                        || action == "reset";
                    let patch_opt = if param_map.is_empty() {
                        None
                    } else {
                        Some(&param_map)
                    };
                    match state
                        .apply_persona_update(eff_role, patch_opt, reset_params)
                        .await
                    {
                        Ok((spec, active, changed)) => {
                            let directive =
                                crate::persona::render_persona_prompt_block(&spec, &active);
                            json!({
                                "ok": true,
                                "changed": changed,
                                "persona": format_persona(&spec, &active),
                                "greeting": spec.greeting,
                                "directive": directive,
                            })
                        }
                        Err(err) => json!({ "ok": false, "error": err }),
                    }
                }
                other => json!({
                    "ok": false,
                    "error": format!("unknown persona action '{other}' (use set, get, list, tune, reset)")
                }),
            }
        }
        _ => {
            if let Some(skill) = state.skills.iter().find(|s| s.handles(name)) {
                return skill.execute(state, name, args).await;
            }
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

