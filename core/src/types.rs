use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TimerRecord {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub fire_at_ms: i64,
    pub duration_ms: i64,
    pub status: String,
    pub node_id: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadMessage {
    pub id: i64,
    pub thread_id: String,
    pub role: String,
    pub text: String,
    pub created_at_ms: i64,
}

pub fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) && end > 0 {
        end -= 1;
    }
    &s[..end]
}

pub fn truncate_chars_slice(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

pub fn truncate_chars_ellipsis(s: &str, max_chars: usize) -> String {
    let slice = truncate_chars_slice(s, max_chars);
    if slice.len() < s.len() {
        format!("{slice}...")
    } else {
        slice.to_string()
    }
}

pub fn lowercase_json_schema(schema: &Value) -> Value {
    match schema {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                if k == "type" {
                    if let Some(s) = v.as_str() {
                        out.insert(k.clone(), Value::String(s.to_ascii_lowercase()));
                        continue;
                    }
                }
                out.insert(k.clone(), lowercase_json_schema(v));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(lowercase_json_schema).collect()),
        other => other.clone(),
    }
}

pub fn to_gemini_tool_decls(decls: &[Value]) -> Vec<Value> {
    decls
        .iter()
        .filter_map(|d| {
            let name = d.get("name")?.as_str()?;
            let desc = d.get("description").and_then(Value::as_str).unwrap_or(name);
            let params = normalize_tool_schema(
                d.get("parameters")
                    .cloned()
                    .unwrap_or_else(|| json!({ "type": "object", "properties": {} })),
            );
            Some(json!({
                "name": name,
                "description": desc,
                "parameters": params
            }))
        })
        .collect()
}

pub fn to_openai_tool_decls(decls: &[Value]) -> Vec<Value> {
    decls
        .iter()
        .filter_map(|d| {
            let name = d.get("name")?.as_str()?;
            let desc = d.get("description").and_then(Value::as_str).unwrap_or(name);
            let params = d
                .get("parameters")
                .map(lowercase_json_schema)
                .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
            Some(json!({
                "type": "function",
                "function": {
                    "name": name,
                    "description": desc,
                    "parameters": params
                }
            }))
        })
        .collect()
}

pub fn builtin_agent_tool_decls() -> Vec<Value> {
    let chart_schema = json!({
        "type": "OBJECT",
        "description": "Optional deterministic SVG chart (2-16 numeric points). Always prefer this over hand-written SVG for line/bar charts.",
        "properties": {
            "type": { "type": "STRING", "description": "line (default) or bar" },
            "unit": { "type": "STRING", "description": "Optional short unit suffix, e.g. °C, W, %, ms" },
            "points": {
                "type": "ARRAY",
                "items": {
                    "type": "OBJECT",
                    "properties": {
                        "label": { "type": "STRING" },
                        "value": { "type": "NUMBER" }
                    },
                    "required": ["value"]
                }
            }
        },
        "required": ["points"]
    });
    let actions_schema = json!({
        "type": "ARRAY",
        "description": "Up to 3 safe quick-action buttons (name: 'agent', 'timer', 'dismiss', or a safe tool)",
        "items": {
            "type": "OBJECT",
            "properties": {
                "label": { "type": "STRING" },
                "variant": { "type": "STRING" },
                "name": { "type": "STRING" },
                "context": {
                    "type": "OBJECT",
                    "description": "Optional action arguments (e.g. task for agent, action/query/minutes for timer)",
                    "properties": {
                        "task": { "type": "STRING" },
                        "action": { "type": "STRING" },
                        "query": { "type": "STRING" },
                        "minutes": { "type": "INTEGER" }
                    }
                }
            },
            "required": ["label", "name"]
        }
    });
    vec![
        json!({
            "name": "memory_search",
            "description": "Search saved personal memories and earlier conversations using FTS/keywords.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "query": { "type": "STRING", "description": "Keyword or topic to recall" }
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "memory_write",
            "description": "Save a concise durable personal fact or preference about the user.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "note": { "type": "STRING", "description": "Concise durable fact" },
                    "tier": { "type": "STRING", "description": "Optional: preference, profile, or working" }
                },
                "required": ["note"]
            }
        }),
        json!({
            "name": "memory_forget",
            "description": "Forget outdated or incorrect personal memories matching query.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "query": { "type": "STRING", "description": "Exact text or keywords of memory to delete" }
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "ui_show",
            "description": "Render an adaptive visual card on connected displays (HDMI screen, Android, Web UI, ESP32). Supports auto split (visual + facts side-by-side on TV), focus, and board layouts; real photos via imageQuery; custom AI illustrations via imagePrompt; deterministic line/bar charts via chart; metrics, lists, progress bars, inline svg diagrams, and quick-action buttons. Do NOT call for trivial one-line answers.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "kind": { "type": "STRING", "description": "Short category label, e.g. home, status, schedule, list, summary, overview" },
                    "layout": { "type": "STRING", "description": "Optional layout: auto (default), focus, split (visual left + facts right on wide displays), board, or statement (Keynote large-type takeaway slide)" },
                    "eyebrow": { "type": "STRING", "description": "Optional small label above title" },
                    "hero": { "type": "STRING", "description": "Optional large primary readout" },
                    "title": { "type": "STRING", "description": "Card title" },
                    "subtitle": { "type": "STRING", "description": "Optional short subtitle" },
                    "body": { "type": "STRING", "description": "Optional short plain-text summary" },
                    "accent": { "type": "STRING", "description": "Optional #RRGGBB accent color" },
                    "metrics": {
                        "type": "ARRAY",
                        "description": "Up to 4 KPI tiles",
                        "items": {
                            "type": "OBJECT",
                            "properties": {
                                "value": { "type": "STRING" },
                                "label": { "type": "STRING" },
                                "color": { "type": "STRING" }
                            },
                            "required": ["value", "label"]
                        }
                    },
                    "items": {
                        "type": "ARRAY",
                        "description": "Up to 8 list rows",
                        "items": {
                            "type": "OBJECT",
                            "properties": {
                                "title": { "type": "STRING" },
                                "subtitle": { "type": "STRING" },
                                "trailing": { "type": "STRING" },
                                "badge": { "type": "STRING" },
                                "color": { "type": "STRING" }
                            },
                            "required": ["title"]
                        }
                    },
                    "progress": {
                        "type": "ARRAY",
                        "description": "Up to 4 progress bars (0-100)",
                        "items": {
                            "type": "OBJECT",
                            "properties": {
                                "label": { "type": "STRING" },
                                "value": { "type": "NUMBER" },
                                "color": { "type": "STRING" }
                            },
                            "required": ["label", "value"]
                        }
                    },
                    "badges": {
                        "type": "ARRAY",
                        "description": "Up to 6 short pill chips",
                        "items": { "type": "STRING" }
                    },
                    "imageQuery": {
                        "type": "STRING",
                        "description": "Optional English noun phrase to fetch a real photograph (e.g. 'Saturn', 'Golden Retriever', 'Pour-over coffee'). Combine with metrics/items/body for an adaptive split card."
                    },
                    "imagePrompt": {
                        "type": "STRING",
                        "description": "Optional English prompt to generate a custom AI illustration on a dark #000000-friendly background (use for creative, imaginary, story, or stylized scenes not found on Wikipedia)."
                    },
                    "chart": chart_schema,
                    "svg": {
                        "type": "STRING",
                        "description": "Optional minimal self-contained <svg> diagram on transparent/dark background"
                    },
                    "actions": actions_schema,
                    "ttlSecs": { "type": "INTEGER", "description": "Display duration in seconds (10-120, default 60)" }
                }
            }
        }),
        json!({
            "name": "persona",
            "description": format!(
                "Switch or tune the system-wide shared AI persona across all devices ({}), or list/inspect roles. Also tunes role parameters like TARS humor/honesty or Shaniu mode/mood.",
                crate::persona::persona_ids_summary()
            ),
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "action": { "type": "STRING", "description": "One of: set, get, list, tune" },
                    "role": { "type": "STRING", "description": "Role id or alias (e.g. default, shaniu, 傻妞, hal9000, tars, baymax, 大白)" },
                    "params": {
                        "type": "OBJECT",
                        "description": "Optional role parameters to update (e.g. {\"humor\":\"75\",\"honesty\":\"90\"} or {\"mode\":\"手机模式\",\"mood\":\"酷\"})"
                    }
                }
            }
        }),
    ]
}

pub fn url_encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn normalize_schema_type(ty: &Value) -> &'static str {
    let s = match ty {
        Value::String(s) => s.as_str(),
        Value::Array(arr) => arr
            .iter()
            .filter_map(|v| v.as_str())
            .find(|s| *s != "null")
            .unwrap_or("string"),
        _ => "string",
    };
    match s.to_ascii_lowercase().as_str() {
        "string" => "STRING",
        "integer" => "INTEGER",
        "number" => "NUMBER",
        "boolean" => "BOOLEAN",
        "array" => "ARRAY",
        "object" => "OBJECT",
        _ => "STRING",
    }
}

fn schema_branch_priority(branch: &Value) -> u8 {
    let ty = branch
        .get("type")
        .and_then(|v| match v {
            Value::String(s) => Some(s.as_str()),
            Value::Array(arr) => arr.iter().filter_map(Value::as_str).find(|s| *s != "null"),
            _ => None,
        })
        .map(|s| s.to_ascii_lowercase());
    match ty.as_deref() {
        Some("string") => 0,
        Some("integer") => 1,
        Some("number") => 2,
        Some("boolean") => 3,
        Some("array") => 4,
        Some("object") => 5,
        None if branch.get("enum").is_some() => 0,
        None if branch.get("items").is_some() => 4,
        None if branch.get("properties").is_some() => 5,
        _ => 6,
    }
}

fn is_null_schema_branch(branch: &Value) -> bool {
    branch
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("null"))
}

fn normalize_schema_node(node: &Value) -> Value {
    let Some(obj) = node.as_object() else {
        return json!({ "type": "STRING" });
    };
    let parent_desc = obj
        .get("description")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty());

    // Unwrap JSON Schema union nodes (e.g. Home Assistant Pydantic v2 `anyOf` / `oneOf`).
    if obj.get("type").is_none() {
        for union_key in ["anyOf", "oneOf"] {
            if let Some(branches) = obj.get(union_key).and_then(Value::as_array) {
                if let Some(chosen) = branches
                    .iter()
                    .filter(|b| !is_null_schema_branch(b))
                    .min_by_key(|b| schema_branch_priority(b))
                {
                    let mut normalized = normalize_schema_node(chosen);
                    if let Some(desc) = parent_desc {
                        if let Some(norm_obj) = normalized.as_object_mut() {
                            let has_desc = norm_obj
                                .get("description")
                                .and_then(Value::as_str)
                                .is_some_and(|s| !s.trim().is_empty());
                            if !has_desc {
                                norm_obj.insert("description".into(), json!(desc));
                            }
                        }
                    }
                    return normalized;
                }
            }
        }
    }

    let mut out = Map::new();
    let ty = if let Some(raw_ty) = obj.get("type") {
        normalize_schema_type(raw_ty)
    } else if obj.get("enum").is_some() {
        "STRING"
    } else if obj.get("items").is_some() {
        "ARRAY"
    } else if obj.get("properties").is_some() {
        "OBJECT"
    } else {
        "STRING"
    };
    out.insert("type".into(), json!(ty));
    if let Some(desc) = parent_desc {
        out.insert("description".into(), json!(desc));
    }
    if ty == "OBJECT" {
        if let Some(props) = obj.get("properties").and_then(|v| v.as_object()) {
            let mut clean_props = Map::new();
            for (k, v) in props {
                clean_props.insert(k.clone(), normalize_schema_node(v));
            }
            out.insert("properties".into(), Value::Object(clean_props));
        } else {
            out.insert("properties".into(), json!({}));
        }
        if let Some(req) = obj.get("required").and_then(|v| v.as_array()) {
            let clean_req: Vec<Value> = req
                .iter()
                .filter_map(|v| v.as_str().map(|s| json!(s)))
                .collect();
            if !clean_req.is_empty() {
                out.insert("required".into(), Value::Array(clean_req));
            }
        }
    } else if ty == "ARRAY" {
        let items = obj
            .get("items")
            .map(normalize_schema_node)
            .unwrap_or_else(|| json!({ "type": "STRING" }));
        out.insert("items".into(), items);
    }
    if let Some(en) = obj.get("enum").and_then(|v| v.as_array()) {
        let clean_en: Vec<Value> = en.iter().filter(|v| v.is_string()).cloned().collect();
        if !clean_en.is_empty() {
            out.insert("enum".into(), Value::Array(clean_en));
        }
    }
    Value::Object(out)
}

pub fn normalize_mcp_input_schema(input_schema: Option<&Value>) -> Value {
    match input_schema {
        Some(s) if s.is_object() => {
            let mut normalized = normalize_schema_node(s);
            if let Some(obj) = normalized.as_object_mut() {
                obj.insert("type".into(), json!("OBJECT"));
                if !obj.contains_key("properties") {
                    obj.insert("properties".into(), json!({}));
                }
            }
            normalized
        }
        _ => json!({ "type": "OBJECT", "properties": {} }),
    }
}

/// Normalize either a full JSON Schema (`{ type, properties, required }`) or a
/// flat shorthand map (`{ param: { type: "string" } }`) into Gemini-compatible schema.
pub fn normalize_tool_schema(raw: Value) -> Value {
    let is_json_schema = raw
        .get("properties")
        .map(|p| p.is_object())
        .unwrap_or(false);
    if is_json_schema {
        normalize_mcp_input_schema(Some(&raw))
    } else {
        normalize_mcp_input_schema(Some(&json!({
            "type": "object",
            "properties": raw
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gemini_tool_decls_normalize_array_items_and_strip_extra_fields() {
        let decls = vec![json!({
            "name": "camera_look",
            "description": "Look through a camera",
            "voice": true,
            "parameters": {
                "type": "object",
                "properties": {
                    "cropBox": { "type": "array", "description": "box" },
                    "typedBox": { "type": "array", "items": { "type": "number" } }
                }
            }
        })];
        let out = to_gemini_tool_decls(&decls);
        assert_eq!(out.len(), 1);
        assert!(out[0].get("voice").is_none());
        assert_eq!(out[0]["parameters"]["type"], "OBJECT");
        assert_eq!(out[0]["parameters"]["properties"]["cropBox"]["type"], "ARRAY");
        assert_eq!(
            out[0]["parameters"]["properties"]["cropBox"]["items"]["type"],
            "STRING"
        );
        assert_eq!(
            out[0]["parameters"]["properties"]["typedBox"]["items"]["type"],
            "NUMBER"
        );
    }
}
