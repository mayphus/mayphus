use crate::node::AppState;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

pub fn peer_tool_timeout(tool_name: &str) -> Duration {
    match tool_name {
        "media_play" | "photos_show" | "photos_control" => Duration::from_secs(30),
        _ => Duration::from_secs(15),
    }
}

pub fn tool_capability(tool_name: &str) -> Option<&'static str> {
    if tool_name.starts_with("display_") {
        Some("display")
    } else if tool_name.starts_with("media_") {
        Some("media")
    } else if tool_name.starts_with("speaker_") {
        Some("speaker")
    } else if tool_name.starts_with("led_") {
        Some("led")
    } else if tool_name.starts_with("camera_") {
        Some("camera")
    } else if tool_name.starts_with("photos_") {
        Some("photos")
    } else if tool_name.starts_with("mcp_") {
        Some("mcp")
    } else {
        None
    }
}

pub fn peer_has_feature(meta: &Value, feature: &str) -> bool {
    meta.get("features")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|f| f.as_str() == Some(feature)))
}

pub fn peer_has_tool(meta: &Value, tool_name: &str) -> bool {
    meta.get("tools")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|t| t.get("name").and_then(Value::as_str) == Some(tool_name)))
}

pub fn find_peers_with_feature(peers: &HashMap<String, Value>, feature: &str) -> Vec<String> {
    let mut ids: Vec<String> = peers
        .iter()
        .filter(|(_, meta)| peer_has_feature(meta, feature))
        .map(|(id, _)| id.clone())
        .collect();
    ids.sort();
    ids
}

pub fn find_peers_with_tool(peers: &HashMap<String, Value>, tool_name: &str) -> Vec<String> {
    let mut ids: Vec<String> = peers
        .iter()
        .filter(|(_, meta)| peer_has_tool(meta, tool_name))
        .map(|(id, _)| id.clone())
        .collect();
    ids.sort();
    ids
}

pub async fn find_tool_owner(state: &AppState, tool_name: &str) -> Option<String> {
    let peers = state.peers.read().await;
    find_tool_owner_in_map(&peers, tool_name, state.config.display_peer.as_deref())
}

pub(crate) fn find_tool_owner_in_map(
    peers: &HashMap<String, Value>,
    tool_name: &str,
    display_peer_env: Option<&str>,
) -> Option<String> {
    let cap = tool_capability(tool_name);
    let mut matches: Vec<(&str, bool, bool, bool)> = peers
        .iter()
        .filter_map(|(id, meta)| {
            let tool = meta
                .get("tools")
                .and_then(|v| v.as_array())?
                .iter()
                .find(|t| t.get("name").and_then(|n| n.as_str()) == Some(tool_name))?;
            let is_relayed = tool
                .get("relayed")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let lacks_feature = match cap {
                Some(c) if c != "mcp" => meta
                    .get("features")
                    .and_then(Value::as_array)
                    .filter(|arr| !arr.is_empty())
                    .map(|arr| !arr.iter().any(|f| f.as_str() == Some(c)))
                    .unwrap_or(false),
                _ => false,
            };
            let is_direct = meta.get("via").is_none() || meta.get("hubFor").is_some();
            Some((id.as_str(), is_relayed, lacks_feature, is_direct))
        })
        .collect();
    if matches.is_empty() {
        return None;
    }

    if cap == Some("display") {
        if let Some(pref) = display_peer_env.map(str::trim).filter(|s| !s.is_empty()) {
            if matches.iter().any(|(id, _, _, _)| *id == pref) {
                return Some(pref.to_string());
            }
        }
    }

    // Native owners always beat relayed copies; matching features beat non-matching;
    // then direct peers beat proxied peers, breaking remaining ties alphabetically.
    matches.sort_by_key(|(id, is_relayed, lacks_feature, is_direct)| {
        (*is_relayed, *lacks_feature, !*is_direct, *id)
    });
    matches.first().map(|(id, _, _, _)| (*id).to_string())
}

pub(super) fn find_direct_tool_owner_in_map(
    peers: &HashMap<String, Value>,
    tool_name: &str,
) -> Option<String> {
    let mut matches: Vec<&str> = peers
        .iter()
        .filter(|(_, meta)| {
            meta.get("via").is_none()
                && meta
                    .get("tools")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .any(|t| t.get("name").and_then(|n| n.as_str()) == Some(tool_name))
                    })
                    .unwrap_or(false)
        })
        .map(|(id, _)| id.as_str())
        .collect();
    matches.sort();
    matches.first().map(|s| (*s).to_string())
}

pub(super) fn collect_advertised_tools_from_maps(
    local_tools: &[Value],
    peers: &HashMap<String, Value>,
    exclude_peer_id: Option<&str>,
) -> Vec<Value> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for t in local_tools {
        if let Some(name) = t.get("name").and_then(|v| v.as_str()) {
            if seen.insert(name.to_string()) {
                out.push(t.clone());
            }
        }
    }
    let mut ids: Vec<&str> = peers
        .iter()
        .filter(|(id, meta)| meta.get("via").is_none() && exclude_peer_id != Some(id.as_str()))
        .map(|(id, _)| id.as_str())
        .collect();
    ids.sort();
    for id in ids {
        if let Some(tools) = peers
            .get(id)
            .and_then(|m| m.get("tools"))
            .and_then(|v| v.as_array())
        {
            for t in tools {
                let Some(name) = t.get("name").and_then(|v| v.as_str()) else {
                    continue;
                };
                // MCP tools belong strictly to the node hosting that MCP server.
                if name.starts_with("mcp_") {
                    continue;
                }
                // Never re-relay already-relayed tools to prevent bidirectional reflection.
                if t.get("relayed").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                if seen.insert(name.to_string()) {
                    let mut relayed = t.clone();
                    if let Some(obj) = relayed.as_object_mut() {
                        obj.insert("relayed".into(), json!(true));
                    }
                    out.push(relayed);
                }
            }
        }
    }
    out
}

pub(super) async fn collect_advertised_tools(state: &AppState, exclude_peer_id: Option<&str>) -> Vec<Value> {
    let local = state.local_tools_snapshot();
    let peers = state.peers.read().await;
    collect_advertised_tools_from_maps(&local, &peers, exclude_peer_id)
}
