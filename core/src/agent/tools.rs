use crate::mesh::{broadcast_and_sync, call_peer_tool, SyncKind};
use crate::node::AppState;
use crate::types::normalize_tool_schema;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

pub use crate::types::builtin_agent_tool_decls;
use crate::types::truncate_chars_ellipsis;

const MAX_DESC_CHARS: usize = 220;

pub async fn collect_peer_tool_owners(state: &AppState) -> HashMap<String, String> {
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
            crate::mesh::find_tool_owner_in_map(&peers, &name, state.config.display_peer.as_deref())
        {
            owners.insert(name, owner);
        }
    }
    owners
}

pub struct MeshToolFilter<'a> {
    pub dev_tools: bool,
    pub include_mcp: bool,
    pub max_direct_voice_mcp: usize,
    pub max_desc_chars: Option<usize>,
    pub inject_target_node: bool,
    pub exclude_names: &'a [&'a str],
}

pub struct CollectedMeshTools {
    pub decls: Vec<Value>,
    pub skipped_mcp_count: usize,
}

/// Collect deduplicated local and sorted-peer tool declarations using a unified filter policy.
pub async fn collect_mesh_tools(
    state: &AppState,
    initial_seen: &mut HashSet<String>,
    filter: &MeshToolFilter<'_>,
) -> CollectedMeshTools {
    let local_tools = state.local_tools_snapshot();
    let peers = state.peers.read().await;
    let mut peer_ids: Vec<&String> = peers.keys().collect();
    peer_ids.sort();

    let mut tool_node_counts: HashMap<String, usize> = HashMap::new();
    if filter.inject_target_node {
        for t in local_tools.iter() {
            if let Some(name) = t.get("name").and_then(Value::as_str) {
                *tool_node_counts.entry(name.to_string()).or_insert(0) += 1;
            }
        }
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
    }

    let mut decls = Vec::new();
    let mut direct_mcp_count = 0usize;
    let mut skipped_mcp_count = 0usize;

    let mut visit = |tools: &[Value]| {
        for t in tools {
            let Some(name) = t.get("name").and_then(Value::as_str) else {
                continue;
            };
            if filter.exclude_names.contains(&name) {
                continue;
            }
            let is_voice_hidden = t.get("voice").and_then(Value::as_bool) == Some(false);
            let is_dev_tool = t.get("dev").and_then(Value::as_bool) == Some(true);
            if is_voice_hidden && !(filter.dev_tools && is_dev_tool) {
                continue;
            }
            let is_direct_mcp = name.starts_with("mcp_")
                && t.get("directVoice").and_then(Value::as_bool) == Some(true)
                && direct_mcp_count < filter.max_direct_voice_mcp;
            if name.starts_with("mcp_") && !filter.include_mcp && !is_direct_mcp {
                skipped_mcp_count += 1;
                continue;
            }
            if !initial_seen.insert(name.to_string()) {
                continue;
            }
            if is_direct_mcp {
                direct_mcp_count += 1;
            }
            let raw_desc = t.get("description").and_then(Value::as_str).unwrap_or(name);
            let desc = match filter.max_desc_chars {
                Some(limit) => truncate_chars_ellipsis(raw_desc, limit),
                None => raw_desc.to_string(),
            };
            let mut schema = normalize_tool_schema(t.get("parameters").cloned().unwrap_or_else(|| json!({})));
            if filter.inject_target_node && tool_node_counts.get(name).copied().unwrap_or(0) >= 2 {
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
            decls.push(json!({ "name": name, "description": desc, "parameters": schema }));
        }
    };

    visit(&local_tools);
    for id in peer_ids {
        if let Some(tools) = peers.get(id).and_then(|m| m.get("tools")).and_then(Value::as_array) {
            visit(tools);
        }
    }

    CollectedMeshTools {
        decls,
        skipped_mcp_count,
    }
}

pub async fn build_agent_tools(state: &AppState) -> Vec<Value> {
    const EXCLUDED: &[&str] = &["delegate", "end_session", "voice_mode", "camera_capture"];
    let mut seen = HashSet::new();
    let collected = collect_mesh_tools(
        state,
        &mut seen,
        &MeshToolFilter {
            dev_tools: false,
            include_mcp: true,
            max_direct_voice_mcp: 0,
            max_desc_chars: Some(MAX_DESC_CHARS),
            inject_target_node: true,
            exclude_names: EXCLUDED,
        },
    )
    .await;
    let mut decls = collected.decls;

    for t in builtin_agent_tool_decls() {
        if let Some(name) = t.get("name").and_then(Value::as_str) {
            if !EXCLUDED.contains(&name) && seen.insert(name.to_string()) {
                decls.push(t);
            }
        }
    }

    for module in &state.modules {
        for mut t in module.tool_decls() {
            if let Some(name) = t.get("name").and_then(Value::as_str).map(String::from) {
                if !EXCLUDED.contains(&name.as_str()) && seen.insert(name) {
                    if let Some(obj) = t.as_object_mut() {
                        obj.remove("voice");
                    }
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

/// Unwrap the mesh `tool.result` envelope so remote tool outputs match local tool shape
/// and inner `ok: false` results are never masked by an outer transport `ok: true`.
pub(crate) fn unwrap_peer_tool_result(res: Value) -> Value {
    let outer_ok = res.get("ok").and_then(Value::as_bool);
    if let Some(output) = res.get("output").cloned() {
        if let Some(mut obj) = output.as_object().cloned() {
            let inner_ok = obj.get("ok").and_then(Value::as_bool);
            let eff_ok = !matches!((outer_ok, inner_ok), (Some(false), _) | (_, Some(false)));
            obj.insert("ok".into(), json!(eff_ok));
            return Value::Object(obj);
        }
    }
    res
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
            let param_map = args
                .get("params")
                .and_then(Value::as_object)
                .map(crate::persona::parse_param_patch)
                .unwrap_or_default();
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
            let uses_qwen = state.config.uses_qwen_voice();
            let default_voice = &state.config.voice;
            match action {
                "list" => {
                    let catalog = state.persona_catalog();
                    let (spec, active) = state.active_persona();
                    json!({
                        "ok": true,
                        "active": crate::persona::persona_active_json(&spec, &active, uses_qwen, default_voice),
                        "personas": crate::persona::persona_catalog_json(&catalog, uses_qwen, default_voice),
                    })
                }
                "get" | "status" => {
                    let (spec, active) = state.active_persona();
                    json!({
                        "ok": true,
                        "persona": crate::persona::persona_active_json(&spec, &active, uses_qwen, default_voice),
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
                                "persona": crate::persona::persona_active_json(&spec, &active, uses_qwen, default_voice),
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
            if let Some(module) = state.modules.iter().find(|m| m.handles(name)) {
                return module.execute(state, name, args).await;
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
                    return unwrap_peer_tool_result(
                        call_peer_tool(state, &peer_id, name, clean_args).await,
                    );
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
                return unwrap_peer_tool_result(
                    call_peer_tool(state, &owner, name, clean_args).await,
                );
            }
            json!({
                "ok": false,
                "error": format!("unknown tool '{name}'; use only tools listed in your schema")
            })
        }
    }
}

